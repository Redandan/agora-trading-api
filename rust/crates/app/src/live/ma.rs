//! The moving average rule, live: hold BTC while the Binance daily close is above the
//! average of the last [`Config::days`] closes, itself included, and nothing otherwise.
//! Off unless `TRADING_BTC_MA_ENABLED` is set.
//!
//! Row markers, client order ids and reason codes keep the `MA150` name whatever the
//! length, so a position opened under one length is still found under another.
//!
//! One position at most, one `bt_live_signal` row each. A row is written before its
//! order, the order is posted once, and a lost answer is settled by looking the client
//! order id up: nothing is ever submitted again.

use agora_core::dec::{Dec, Rounding};
use agora_core::execution::effective_buy_entry_price;
use agora_notify::{render, Kind};
use agora_trade::{stamp, Broker, BrokerError, Lookup, Store};
use chrono::{NaiveDateTime, TimeDelta, Utc};

/// Like DRA's -10001: no `bt_strategy` row stands behind it.
pub const STRATEGY_ID: i64 = -10002;
const SYMBOL: &str = "BTCUSDT";
const PREFIX: &str = "LOCAL_TRADINGVIEW_BTC_BASE:MA150:";
/// OKX's smallest BTC order; less than this cannot be sold.
const DUST: &str = "0.00001";

#[derive(Clone, Debug)]
pub struct Config {
    pub enabled: bool,
    /// How many daily closes are averaged.
    pub days: usize,
    pub notional_usdt: Dec,
    pub max_signal_age_minutes: i64,
}

#[derive(Debug)]
pub struct Message {
    pub kind: Kind,
    pub key: String,
    pub text: String,
}

#[derive(Debug)]
struct Row {
    id: i64,
    state: String,
    client_id: String,
    entry: Dec,
    quantity: Dec,
    realized: Dec,
}

pub struct Lane<B> {
    store: Store,
    broker: B,
    config: Config,
    serial: tokio::sync::Mutex<()>,
}

fn blocked(days: usize, side: &str, code: &str) -> Message {
    blocked_message("MA150", days, side, code)
}

pub(super) fn blocked_message(lane: &str, days: usize, side: &str, code: &str) -> Message {
    Message {
        kind: Kind::OrderBlocked,
        key: format!("blocked:{lane}:{code}"),
        text: render::order_blocked(&format!("MA{days}"), side, code, Utc::now()),
    }
}

fn alert(days: usize, client_id: &str, what: &str) -> Message {
    Message {
        kind: Kind::TradeAlert,
        key: format!("ma150:{client_id}:{what}"),
        text: format!(
            "【MA{days} 訂單】{what}\n訂單編號：{client_id}\n處置：到 OKX 確認，系統不會重送"
        ),
    }
}

fn filled(client_id: &str, text: String) -> Message {
    Message {
        kind: Kind::TradeFill,
        key: format!("ma150:{client_id}:filled"),
        text,
    }
}

pub(super) fn database(error: impl std::fmt::Display) -> String {
    format!("database query failed: {error}")
}

pub(super) fn decimal(bytes: Option<Vec<u8>>) -> Option<Dec> {
    Dec::parse(&String::from_utf8_lossy(&bytes?))
}

/// `Some(true)` when the newest of `days` closes is above their average.
pub(super) fn above(closes: &[Dec], days: usize) -> Option<bool> {
    let newest = closes.first()?;
    if closes.len() != days {
        return None;
    }
    let sum = closes.iter().fold(Dec::zero(), |sum, c| sum.add(c));
    let days = Dec::int(i64::try_from(days).ok()?);
    Some(newest.mul(&days).compare(&sum).is_gt())
}

/// Newest first, and only an unbroken run of `days` days ending at `open`.
pub(super) async fn daily_closes(
    store: &Store,
    symbol: &str,
    open: NaiveDateTime,
    days: usize,
) -> Result<Option<Vec<Dec>>, String> {
    let back = i64::try_from(days.saturating_sub(1)).unwrap_or(0);
    let rows: Vec<(Vec<u8>,)> = sqlx::query_as(
        // The table has no unique key, so a day is counted once.
        "SELECT CAST(CAST(MAX(close_price) AS CHAR) AS BINARY) FROM md_kline \
         WHERE symbol = ? AND interval_code = '1d' AND source = 'binance' \
         AND open_time BETWEEN ? AND ? GROUP BY open_time ORDER BY open_time DESC",
    )
    .bind(symbol)
    .bind(stamp(open - TimeDelta::days(back)))
    .bind(stamp(open))
    .fetch_all(store.pool())
    .await
    .map_err(database)?;
    let closes: Vec<Dec> = rows
        .into_iter()
        .filter_map(|(close,)| decimal(Some(close)))
        .collect();
    Ok((closes.len() == days).then_some(closes))
}

type Stored = (
    i64,
    Option<Vec<u8>>,
    Option<Vec<u8>>,
    Option<Vec<u8>>,
    Option<Vec<u8>>,
);

impl<B: Broker> Lane<B> {
    pub fn new(store: Store, broker: B, config: Config) -> Self {
        Lane {
            store,
            broker,
            config,
            serial: tokio::sync::Mutex::new(()),
        }
    }

    async fn open_row(&self) -> Result<Option<Row>, String> {
        let found: Option<Stored> = sqlx::query_as(
            "SELECT id, CAST(filter_reason AS BINARY), \
             CAST(CAST(entry_price AS CHAR) AS BINARY), \
             CAST(CAST(traded_qty AS CHAR) AS BINARY), \
             CAST(CAST(realized_pnl AS CHAR) AS BINARY) FROM bt_live_signal \
             WHERE strategy_id = ? AND symbol = ? AND exit_time IS NULL ORDER BY id LIMIT 1",
        )
        .bind(STRATEGY_ID)
        .bind(SYMBOL)
        .fetch_optional(self.store.pool())
        .await
        .map_err(database)?;
        let Some((id, marker, entry, quantity, realized)) = found else {
            return Ok(None);
        };
        let marker = marker
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .unwrap_or_default();
        let mut parts = marker.strip_prefix(PREFIX).unwrap_or("").split(':');
        let state = parts.next().unwrap_or("").to_string();
        let client_id = parts
            .next()
            .and_then(|part| part.strip_prefix("CL="))
            .unwrap_or("")
            .to_string();
        if !["BUY_RESERVED", "OPEN", "SELL_RESERVED"].contains(&state.as_str()) {
            return Err(format!("unreadable MA150 row {id}"));
        }
        Ok(Some(Row {
            id,
            state,
            client_id,
            entry: decimal(entry).unwrap_or_else(Dec::zero),
            quantity: decimal(quantity).unwrap_or_else(Dec::zero),
            realized: decimal(realized).unwrap_or_else(Dec::zero),
        }))
    }

    async fn mark(&self, id: i64, state: &str, client_id: &str) -> Result<(), String> {
        sqlx::query("UPDATE bt_live_signal SET filter_reason = ? WHERE id = ?")
            .bind(format!("{PREFIX}{state}:CL={client_id}"))
            .bind(id)
            .execute(self.store.pool())
            .await
            .map_err(database)?;
        Ok(())
    }

    /// Ends a buy that bought nothing.
    async fn release(&self, id: i64, reason: &str) -> Result<(), String> {
        sqlx::query("UPDATE bt_live_signal SET exit_time = ?, exit_reason = ? WHERE id = ?")
            .bind(stamp(Utc::now().naive_utc()))
            .bind(reason)
            .bind(id)
            .execute(self.store.pool())
            .await
            .map_err(database)?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn bought(
        &self,
        row: &Row,
        order_id: &str,
        average: &Dec,
        gross: &Dec,
        net: &Dec,
        fee_usdt: Option<&Dec>,
        fee_currency: Option<&str>,
    ) -> Result<Message, String> {
        let owned = net.set_scale(8, Rounding::Down);
        let entry = effective_buy_entry_price(average, gross, &owned, fee_usdt, fee_currency)
            .map_err(|invalid| invalid.0.to_string())?;
        sqlx::query(
            "UPDATE bt_live_signal SET entry_price = ?, actual_entry_price = ?, \
             traded_qty = ?, auto_traded = b'1', exchange_order_id = ?, filter_reason = ? \
             WHERE id = ?",
        )
        .bind(entry.to_plain_string())
        .bind(average.to_plain_string())
        .bind(owned.to_plain_string())
        .bind(format!("OKX:{order_id}"))
        .bind(format!("{PREFIX}OPEN:CL={}", row.client_id))
        .bind(row.id)
        .execute(self.store.pool())
        .await
        .map_err(database)?;
        Ok(filled(
            &row.client_id,
            format!(
                "【MA{} 買進成交】\n價格：{}\n數量：{} BTC",
                self.config.days,
                average.to_plain_string(),
                owned.to_plain_string()
            ),
        ))
    }

    async fn sold(
        &self,
        row: &Row,
        average: &Dec,
        sold: &Dec,
        fee_usdt: Option<&Dec>,
    ) -> Result<Message, String> {
        let sold = sold.min(&row.quantity).clone();
        let value = average.mul(&sold);
        let fee = fee_usdt
            .cloned()
            .unwrap_or_else(|| value.mul(&Dec::lit("0.001")));
        let pnl = value
            .sub(&fee)
            .sub(&row.entry.mul(&sold))
            .set_scale(8, Rounding::HalfUp);
        let total = row.realized.add(&pnl);
        let left = row.quantity.sub(&sold);
        if left.compare(&Dec::lit(DUST)).is_lt() {
            sqlx::query(
                "UPDATE bt_live_signal SET realized_pnl = ?, exit_time = ?, exit_price = ?, \
                 exit_reason = 'MA150_BELOW_AVERAGE', filter_reason = ? WHERE id = ?",
            )
            .bind(total.to_plain_string())
            .bind(stamp(Utc::now().naive_utc()))
            .bind(average.to_plain_string())
            .bind(format!("{PREFIX}CLOSED:CL={}", row.client_id))
            .bind(row.id)
            .execute(self.store.pool())
            .await
            .map_err(database)?;
        } else {
            sqlx::query(
                "UPDATE bt_live_signal SET realized_pnl = ?, traded_qty = ?, \
                 filter_reason = ? WHERE id = ?",
            )
            .bind(total.to_plain_string())
            .bind(left.to_plain_string())
            .bind(format!("{PREFIX}OPEN:CL={}", row.client_id))
            .bind(row.id)
            .execute(self.store.pool())
            .await
            .map_err(database)?;
        }
        Ok(filled(
            &row.client_id,
            format!(
                "【MA{} 賣出成交】\n價格：{}\n數量：{} BTC\n損益：{} USDT",
                self.config.days,
                average.to_plain_string(),
                sold.to_plain_string(),
                pnl.to_plain_string()
            ),
        ))
    }

    /// Settles a reservation whose answer never came. `true` while one is still open.
    async fn settle(&self, messages: &mut Vec<Message>) -> Result<bool, String> {
        let Some(row) = self.open_row().await? else {
            return Ok(false);
        };
        if row.state == "OPEN" {
            return Ok(false);
        }
        let buy = row.state == "BUY_RESERVED";
        let lookup = self
            .broker
            .lookup(SYMBOL, &row.client_id)
            .await
            .map_err(|error| error.0)?;
        let receipt = match lookup {
            Lookup::Found(receipt)
                if ["filled", "canceled"].contains(&receipt.provider_state.as_str())
                    && receipt.client_order_id == row.client_id =>
            {
                receipt
            }
            _ => {
                messages.push(alert(self.config.days, &row.client_id, "送出結果還不確定"));
                return Ok(true);
            }
        };
        let gross = &receipt.cumulative_gross_quantity;
        if !gross.is_positive() {
            if buy {
                self.release(row.id, "MA150_BUY_UNFILLED").await?;
            } else {
                self.mark(row.id, "OPEN", &row.client_id).await?;
            }
            return Ok(false);
        }
        let Some(average) = &receipt.average_price else {
            messages.push(alert(self.config.days, &row.client_id, "成交紀錄缺少均價"));
            return Ok(true);
        };
        let message = if buy {
            self.bought(
                &row,
                &receipt.provider_order_id,
                average,
                gross,
                &receipt.net_quantity,
                receipt.fee_usdt.as_ref(),
                receipt.fee_currency.as_deref(),
            )
            .await?
        } else {
            self.sold(&row, average, gross, receipt.fee_usdt.as_ref())
                .await?
        };
        messages.push(message);
        Ok(false)
    }

    /// The periodic look at an order left open between daily bars.
    pub async fn reconcile(&self) -> Vec<Message> {
        let mut messages = Vec::new();
        if !self.config.enabled {
            return messages;
        }
        let _serial = self.serial.lock().await;
        if let Err(error) = self.settle(&mut messages).await {
            tracing::warn!("[MA150] reconciliation deferred: {error}");
        }
        messages
    }

    /// A closed Binance daily bar.
    pub async fn on_daily_bar(
        &self,
        open: NaiveDateTime,
        close: NaiveDateTime,
    ) -> Result<Vec<Message>, String> {
        let mut messages = Vec::new();
        if !self.config.enabled {
            return Ok(messages);
        }
        let _serial = self.serial.lock().await;
        if self.settle(&mut messages).await? {
            return Ok(messages);
        }
        let now = Utc::now().naive_utc();
        let age = (now - close).num_minutes();
        if close > now + TimeDelta::minutes(1) || age > self.config.max_signal_age_minutes {
            tracing::warn!("[MA150] bar not acted on, {age} minutes after its close");
            return Ok(messages);
        }
        let days = self.config.days;
        let closes = daily_closes(&self.store, SYMBOL, open, days).await?;
        let Some(hold) = closes.and_then(|closes| above(&closes, days)) else {
            messages.push(blocked(days, "判斷", "MA150_HISTORY_INCOMPLETE"));
            return Ok(messages);
        };
        let row = self.open_row().await?;
        tracing::info!(
            "[MA150] above the {days} day average: {hold}, holding: {}",
            row.is_some()
        );
        match row {
            None if hold => self.buy(open, &mut messages).await?,
            Some(row) if !hold => self.sell(row, open, &mut messages).await?,
            _ => {}
        }
        Ok(messages)
    }

    async fn buy(&self, open: NaiveDateTime, messages: &mut Vec<Message>) -> Result<(), String> {
        let notional = self.config.notional_usdt.set_scale(2, Rounding::HalfUp);
        let refuse = match self.broker.usdt_balance().await {
            Err(_) => Some("OKX_USDT_BALANCE_UNAVAILABLE"),
            Ok(available) if available.compare(&notional).is_lt() => {
                Some("INSUFFICIENT_AVAILABLE_USDT")
            }
            Ok(_) => None,
        };
        if let Some(code) = refuse {
            messages.push(blocked(self.config.days, "買進", code));
            return Ok(());
        }
        let client_id = format!("MA150B{}", open.format("%Y%m%d"));
        let now = stamp(Utc::now().naive_utc());
        // The unique bar key makes this the claim: one buy per bar.
        let done = sqlx::query(
            "INSERT INTO bt_live_signal (strategy_id, symbol, interval_code, bar_open_time, \
             entry_price, suggested_tp, score, nn_output, notified_at, auto_traded, \
             exchange_order_id, side, filter_reason, created_at, trailing_state) \
             VALUES (?,?,'1d',?,'0','0','0.0000','0.0000',?,b'0',?,'LONG',?,?,'ENTERED')",
        )
        .bind(STRATEGY_ID)
        .bind(SYMBOL)
        .bind(stamp(open))
        .bind(&now)
        .bind(format!("PENDING:{client_id}"))
        .bind(format!("{PREFIX}BUY_RESERVED:CL={client_id}"))
        .bind(&now)
        .execute(self.store.pool())
        .await
        .map_err(database)?;
        let id = i64::try_from(done.last_insert_id()).map_err(database)?;
        let row = Row {
            id,
            state: "BUY_RESERVED".into(),
            client_id: client_id.clone(),
            entry: Dec::zero(),
            quantity: Dec::zero(),
            realized: Dec::zero(),
        };
        match self
            .broker
            .market_buy(SYMBOL, notional.to_f64(), &client_id)
            .await
        {
            Ok(result) => messages.push(
                self.bought(
                    &row,
                    &result.order_id,
                    &result.avg_price,
                    &result.gross_qty,
                    &result.qty,
                    result.fee_usdt.as_ref(),
                    result.fee_currency.as_deref(),
                )
                .await?,
            ),
            Err(BrokerError(text, Some(_))) => {
                self.release(id, "MA150_BUY_REJECTED").await?;
                messages.push(alert(
                    self.config.days,
                    &client_id,
                    &format!("買單被拒：{text}"),
                ));
            }
            Err(BrokerError(text, None)) => {
                messages.push(alert(
                    self.config.days,
                    &client_id,
                    &format!("買單結果不明：{text}"),
                ));
            }
        }
        Ok(())
    }

    async fn sell(
        &self,
        row: Row,
        open: NaiveDateTime,
        messages: &mut Vec<Message>,
    ) -> Result<(), String> {
        let rules = self.broker.instrument_rules(SYMBOL).await;
        let Some((lot, minimum)) = rules.ok().and_then(|r| Some((r.lot_size?, r.min_size?))) else {
            messages.push(blocked(
                self.config.days,
                "出場",
                "EXIT_INSTRUMENT_RULES_UNAVAILABLE",
            ));
            return Ok(());
        };
        let quantity = row
            .quantity
            .div(&lot, 0, Rounding::Down)
            .map_or_else(Dec::zero, |lots| lots.mul(&lot).strip_trailing_zeros());
        if !quantity.is_positive() || quantity.compare(&minimum).is_lt() {
            messages.push(blocked(
                self.config.days,
                "出場",
                "OKX_MINIMUM_SIZE_NOT_MET",
            ));
            return Ok(());
        }
        let available = self
            .broker
            .spot_holdings()
            .await
            .map_err(|error| error.0)?
            .into_iter()
            .find(|holding| holding.ccy.eq_ignore_ascii_case("BTC"))
            .map_or_else(Dec::zero, |holding| holding.available);
        if available.compare(&quantity).is_lt() {
            messages.push(blocked(
                self.config.days,
                "出場",
                "STRATEGY_BTC_NOT_FULLY_AVAILABLE",
            ));
            return Ok(());
        }
        let client_id = format!("MA150S{}", open.format("%Y%m%d"));
        self.mark(row.id, "SELL_RESERVED", &client_id).await?;
        let row = Row {
            client_id: client_id.clone(),
            ..row
        };
        match self
            .broker
            .market_sell(SYMBOL, &quantity, Some(&client_id))
            .await
        {
            Ok(result) => messages.push(
                self.sold(
                    &row,
                    &result.avg_price,
                    &result.gross_qty,
                    result.fee_usdt.as_ref(),
                )
                .await?,
            ),
            Err(BrokerError(text, Some(_))) => {
                self.mark(row.id, "OPEN", &client_id).await?;
                messages.push(alert(
                    self.config.days,
                    &client_id,
                    &format!("賣單被拒：{text}"),
                ));
            }
            Err(BrokerError(text, None)) => {
                messages.push(alert(
                    self.config.days,
                    &client_id,
                    &format!("賣單結果不明：{text}"),
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use agora_trade::testkit::{fresh_database, FakeOkx, Fault};

    use super::*;

    const DAYS: usize = 150;

    #[test]
    fn the_newest_close_is_compared_with_the_average_of_all_of_them() {
        let mut closes = vec![Dec::int(100); DAYS];
        assert_eq!(above(&closes, DAYS), Some(false));
        closes[0] = Dec::int(101);
        assert_eq!(above(&closes, DAYS), Some(true));
        closes[0] = Dec::int(99);
        assert_eq!(above(&closes, DAYS), Some(false));
        closes.pop();
        assert_eq!(above(&closes, DAYS), None);
    }

    /// The bar that just closed, with 149 flat days before it.
    async fn bar(store: &Store, ago: i64, price: i64) -> (NaiveDateTime, NaiveDateTime) {
        // Whole days, as exchange bars are, so that every call writes the same series.
        let today = Utc::now().date_naive().and_hms_opt(0, 0, 0).unwrap();
        let open = today - TimeDelta::days(1 + ago);
        let close = open + TimeDelta::days(1);
        for day in 0..DAYS {
            let at = open - TimeDelta::days(i64::try_from(day).unwrap());
            let value = if day == 0 { price } else { 100_000 };
            // Only the newest day is rewritten; earlier ones keep what they closed at.
            let stored: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM md_kline WHERE symbol = 'BTCUSDT' AND open_time = ?",
            )
            .bind(stamp(at))
            .fetch_one(store.pool())
            .await
            .unwrap();
            if stored > 0 {
                continue;
            }
            sqlx::query(
                "INSERT INTO md_kline (symbol, interval_code, source, open_time, close_time, \
                 open_price, high_price, low_price, close_price, volume, created_at, \
                 updated_at) VALUES ('BTCUSDT','1d','binance',?,?,?,?,?,?,1,NOW(6),NOW(6))",
            )
            .bind(stamp(at))
            .bind(stamp(at + TimeDelta::days(1)))
            .bind(value)
            .bind(value)
            .bind(value)
            .bind(value)
            .execute(store.pool())
            .await
            .unwrap();
        }
        (open, close)
    }

    async fn lane(name: &str, enabled: bool) -> (Lane<agora_trade::OkxBroker>, FakeOkx, Store) {
        let store = fresh_database(name).await;
        let fake = FakeOkx::start().await;
        let config = Config {
            enabled,
            days: DAYS,
            notional_usdt: Dec::int(100),
            max_signal_age_minutes: 15,
        };
        (Lane::new(store.clone(), fake.broker(), config), fake, store)
    }

    fn kinds(messages: &[Message]) -> Vec<Kind> {
        messages.iter().map(|m| m.kind).collect()
    }

    async fn run(
        lane: &Lane<agora_trade::OkxBroker>,
        store: &Store,
        ago: i64,
        price: i64,
    ) -> Vec<Kind> {
        // Older test bars are "closed" long ago; only their place in the series matters.
        let (open, _) = bar(store, ago, price).await;
        let close = Utc::now().naive_utc() - TimeDelta::seconds(5);
        kinds(&lane.on_daily_bar(open, close).await.unwrap())
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs AGORA_TEST_MYSQL"]
    async fn it_buys_above_the_average_holds_and_sells_below() {
        let (lane, fake, store) = lane("ma_round", true).await;
        assert_eq!(run(&lane, &store, 2, 110_000).await, [Kind::TradeFill]);
        assert!(run(&lane, &store, 1, 120_000).await.is_empty());
        assert_eq!(run(&lane, &store, 0, 80_000).await, [Kind::TradeFill]);
        let posts = fake.state().posts.clone();
        assert_eq!(posts.len(), 2);
        assert_eq!(posts[0]["side"], "buy");
        assert_eq!(posts[0]["sz"], "100.00");
        assert_eq!(posts[1]["side"], "sell");
        assert!(lane.open_row().await.unwrap().is_none());
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs AGORA_TEST_MYSQL"]
    async fn only_the_configured_number_of_days_is_averaged() {
        let (mut lane, fake, store) = lane("ma_short", true).await;
        lane.config.days = 50;
        let (open, _) = bar(&store, 0, 100_000).await;
        // High closes older than 50 days hold the 150 day average above the newest one.
        sqlx::query("UPDATE md_kline SET close_price = 200000 WHERE open_time < ?")
            .bind(stamp(open - TimeDelta::days(49)))
            .execute(store.pool())
            .await
            .unwrap();
        sqlx::query("UPDATE md_kline SET close_price = 101000 WHERE open_time = ?")
            .bind(stamp(open))
            .execute(store.pool())
            .await
            .unwrap();
        let close = Utc::now().naive_utc() - TimeDelta::seconds(5);
        let messages = lane.on_daily_bar(open, close).await.unwrap();
        assert_eq!(kinds(&messages), [Kind::TradeFill]);
        assert!(messages[0].text.contains("MA50"));
        assert_eq!(fake.state().posts.len(), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs AGORA_TEST_MYSQL"]
    async fn switched_off_it_does_nothing() {
        let (lane, fake, store) = lane("ma_off", false).await;
        assert!(run(&lane, &store, 0, 110_000).await.is_empty());
        assert!(fake.state().posts.is_empty());
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs AGORA_TEST_MYSQL"]
    async fn a_lost_answer_is_looked_up_and_never_sent_again() {
        let (lane, fake, store) = lane("ma_lost", true).await;
        fake.state().faults.push_back(Fault::LostAfterAccept);
        assert_eq!(run(&lane, &store, 1, 110_000).await, [Kind::TradeAlert]);
        assert_eq!(kinds(&lane.reconcile().await), [Kind::TradeFill]);
        assert!(run(&lane, &store, 0, 120_000).await.is_empty());
        assert_eq!(fake.state().posts.len(), 1);
        assert_eq!(lane.open_row().await.unwrap().unwrap().state, "OPEN");
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs AGORA_TEST_MYSQL"]
    async fn a_refused_buy_leaves_nothing_held() {
        let (lane, fake, store) = lane("ma_refused", true).await;
        fake.state().usdt_available = Dec::int(5);
        assert_eq!(run(&lane, &store, 1, 110_000).await, [Kind::OrderBlocked]);
        assert!(fake.state().posts.is_empty());
        fake.state().usdt_available = Dec::int(1000);
        fake.state().faults.push_back(Fault::Reject("51008"));
        assert_eq!(run(&lane, &store, 0, 110_000).await, [Kind::TradeAlert]);
        assert!(lane.open_row().await.unwrap().is_none());
    }
}
