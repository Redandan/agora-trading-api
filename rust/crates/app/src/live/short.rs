//! The other half of the moving average rule: short `BTC-USDT-SWAP` while the daily close is
//! not above the average the long lane ([`super::ma`]) buys on. Isolated margin, 1x. Off
//! unless `TRADING_BTC_MA_SHORT_ENABLED` is set.
//!
//! Switching it off stops new shorts only: one already open is still closed when the close
//! gets above the average.
//!
//! As in the long lane, a row is written before its order, the order is posted once, and a
//! lost answer is settled by looking the client order id up. Funding fees are not in
//! `realized_pnl`; OKX's bill has them.

use std::time::Duration;

use agora_core::dec::{Dec, Rounding};
use agora_notify::Kind;
use agora_trade::{stamp, Broker, BrokerError, OkxBroker, Store, SwapOrder};
use chrono::{NaiveDateTime, TimeDelta, Utc};

use super::ma::{above, blocked_message, daily_closes, database, decimal, Message};

pub const STRATEGY_ID: i64 = -10003;
const SYMBOL: &str = "BTCUSDT";
const PREFIX: &str = "LOCAL_MA_SHORT:";
/// Looks for the fill this many times before leaving it to the next maintenance run.
const FILL_LOOKS: u32 = 6;

#[derive(Clone, Debug)]
pub struct Config {
    pub enabled: bool,
    /// The value of the position, which at 1x is also its margin.
    pub notional_usdt: Dec,
    /// The long lane's.
    pub days: usize,
    pub max_signal_age_minutes: i64,
}

/// Which part of a bar's work to do: closing runs before the long lane buys and opening
/// after it has sold, so that both can use the same USDT.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Close,
    Open,
}

#[derive(Debug)]
struct Row {
    id: i64,
    /// `SELL_RESERVED` while opening, `BUY_RESERVED` while closing, else `OPEN`.
    state: String,
    client_id: String,
    entry: Dec,
    /// BTC.
    quantity: Dec,
    realized: Dec,
}

type Stored = (
    i64,
    Option<Vec<u8>>,
    Option<Vec<u8>>,
    Option<Vec<u8>>,
    Option<Vec<u8>>,
);

pub struct Lane {
    store: Store,
    broker: OkxBroker,
    config: Config,
    serial: tokio::sync::Mutex<()>,
    look_wait: Duration,
}

fn alert(client_id: &str, what: &str) -> Message {
    Message {
        kind: Kind::TradeAlert,
        key: format!("mashort:{client_id}:{what}"),
        text: format!("【做空訂單】{what}\n訂單編號：{client_id}\n處置：到 OKX 確認，系統不會重送"),
    }
}

fn filled(client_id: &str, text: String) -> Message {
    Message {
        kind: Kind::TradeFill,
        key: format!("mashort:{client_id}:filled"),
        text,
    }
}

impl Lane {
    pub fn new(store: Store, broker: OkxBroker, config: Config) -> Self {
        Lane {
            store,
            broker,
            config,
            serial: tokio::sync::Mutex::new(()),
            look_wait: Duration::from_millis(500),
        }
    }

    fn blocked(&self, side: &str, code: &str) -> Message {
        blocked_message("做空", self.config.days, side, code)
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
        if !["SELL_RESERVED", "OPEN", "BUY_RESERVED"].contains(&state.as_str()) {
            return Err(format!("unreadable short row {id}"));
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

    /// Ends a row without a closing fill.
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

    async fn opened(&self, row: &Row, order: &SwapOrder, average: &Dec) -> Result<Message, String> {
        let rules = self.broker.swap_rules().await.map_err(|e| e.0)?;
        let quantity = order
            .filled
            .mul(&rules.contract_value)
            .set_scale(8, Rounding::Down);
        let fee = order
            .fee_usdt
            .clone()
            .unwrap_or_else(|| average.mul(&quantity).mul(&Dec::lit("0.0005")));
        // A short sells, so its fee lowers the price it is measured from.
        let entry = average.sub(
            &fee.div(&quantity, 8, Rounding::HalfUp)
                .ok_or("short filled nothing")?,
        );
        sqlx::query(
            "UPDATE bt_live_signal SET entry_price = ?, actual_entry_price = ?, \
             traded_qty = ?, auto_traded = b'1', exchange_order_id = ?, filter_reason = ? \
             WHERE id = ?",
        )
        .bind(entry.to_plain_string())
        .bind(average.to_plain_string())
        .bind(quantity.to_plain_string())
        .bind(format!("OKX:{}", order.order_id))
        .bind(format!("{PREFIX}OPEN:CL={}", row.client_id))
        .bind(row.id)
        .execute(self.store.pool())
        .await
        .map_err(database)?;
        Ok(filled(
            &row.client_id,
            format!(
                "【MA{} 做空開倉】\n價格：{}\n數量：{} BTC",
                self.config.days,
                average.to_plain_string(),
                quantity.to_plain_string()
            ),
        ))
    }

    async fn closed(&self, row: &Row, order: &SwapOrder, average: &Dec) -> Result<Message, String> {
        let rules = self.broker.swap_rules().await.map_err(|e| e.0)?;
        let bought = order
            .filled
            .mul(&rules.contract_value)
            .set_scale(8, Rounding::Down)
            .min(&row.quantity)
            .clone();
        let fee = order
            .fee_usdt
            .clone()
            .unwrap_or_else(|| average.mul(&bought).mul(&Dec::lit("0.0005")));
        let pnl = row
            .entry
            .sub(average)
            .mul(&bought)
            .sub(&fee)
            .set_scale(8, Rounding::HalfUp);
        let total = row.realized.add(&pnl);
        let left = row.quantity.sub(&bought);
        if !left.is_positive() {
            sqlx::query(
                "UPDATE bt_live_signal SET realized_pnl = ?, exit_time = ?, exit_price = ?, \
                 exit_reason = 'MA_SHORT_ABOVE_AVERAGE', filter_reason = ? WHERE id = ?",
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
                "【MA{} 做空平倉】\n價格：{}\n數量：{} BTC\n損益（不含資金費）：{} USDT",
                self.config.days,
                average.to_plain_string(),
                bought.to_plain_string(),
                pnl.to_plain_string()
            ),
        ))
    }

    /// Settles a reservation from what OKX says about its order. `true` while it is open.
    async fn settle(&self, messages: &mut Vec<Message>) -> Result<bool, String> {
        let Some(row) = self.open_row().await? else {
            return Ok(false);
        };
        if row.state == "OPEN" {
            return Ok(false);
        }
        let opening = row.state == "SELL_RESERVED";
        let mut order = None;
        for _ in 0..FILL_LOOKS {
            tokio::time::sleep(self.look_wait).await;
            order = self
                .broker
                .swap_order(&row.client_id)
                .await
                .map_err(|e| e.0)?
                .filter(|order| ["filled", "canceled"].contains(&order.state.as_str()));
            if order.is_some() {
                break;
            }
        }
        let Some(order) = order else {
            messages.push(alert(&row.client_id, "送出結果還不確定"));
            return Ok(true);
        };
        if !order.filled.is_positive() {
            if opening {
                self.release(row.id, "MA_SHORT_UNFILLED").await?;
            } else {
                self.mark(row.id, "OPEN", &row.client_id).await?;
            }
            return Ok(false);
        }
        let Some(average) = order.average_price.clone() else {
            messages.push(alert(&row.client_id, "成交紀錄缺少均價"));
            return Ok(true);
        };
        messages.push(if opening {
            self.opened(&row, &order, &average).await?
        } else {
            self.closed(&row, &order, &average).await?
        });
        Ok(false)
    }

    /// A short that OKX no longer holds, closed by hand or liquidated, ends its row.
    async fn gone(&self, row: &Row, messages: &mut Vec<Message>) -> Result<bool, String> {
        let position = self.broker.swap_position().await.map_err(|e| e.0)?;
        if position.signum() < 0 {
            return Ok(false);
        }
        self.release(row.id, "MA_SHORT_POSITION_GONE").await?;
        messages.push(alert(
            &row.client_id,
            "OKX 已沒有這筆空單（手動平倉或被強平），損益請看 OKX 帳單",
        ));
        Ok(true)
    }

    /// The periodic look: an unsettled order, or a position that disappeared. With no open
    /// row it asks OKX nothing.
    pub async fn reconcile(&self) -> Vec<Message> {
        let mut messages = Vec::new();
        let _serial = self.serial.lock().await;
        let looked = async {
            if self.settle(&mut messages).await? {
                return Ok(());
            }
            if let Some(row) = self.open_row().await? {
                self.gone(&row, &mut messages).await?;
            }
            Ok::<_, String>(())
        }
        .await;
        if let Err(error) = looked {
            tracing::warn!("[MA-SHORT] reconciliation deferred: {error}");
        }
        messages
    }

    /// A closed Binance daily bar.
    pub async fn on_daily_bar(
        &self,
        open: NaiveDateTime,
        close: NaiveDateTime,
        step: Step,
    ) -> Result<Vec<Message>, String> {
        let mut messages = Vec::new();
        let _serial = self.serial.lock().await;
        let held = self.open_row().await?.is_some();
        if !(held || (self.config.enabled && step == Step::Open)) {
            return Ok(messages);
        }
        if self.settle(&mut messages).await? {
            return Ok(messages);
        }
        let now = Utc::now().naive_utc();
        let age = (now - close).num_minutes();
        if close > now + TimeDelta::minutes(1) || age > self.config.max_signal_age_minutes {
            tracing::warn!("[MA-SHORT] bar not acted on, {age} minutes after its close");
            return Ok(messages);
        }
        let days = self.config.days;
        let closes = daily_closes(&self.store, SYMBOL, open, days).await?;
        let Some(long) = closes.and_then(|closes| above(&closes, days)) else {
            messages.push(self.blocked("判斷", "MA_SHORT_HISTORY_INCOMPLETE"));
            return Ok(messages);
        };
        let row = self.open_row().await?;
        tracing::info!(
            "[MA-SHORT] {step:?}: above the {days} day average: {long}, short: {}",
            row.is_some()
        );
        match (step, row) {
            (Step::Close, Some(row)) if long => self.close(row, open, &mut messages).await?,
            (Step::Open, None) if !long && self.config.enabled => {
                self.open(open, &mut messages).await?;
            }
            _ => {}
        }
        Ok(messages)
    }

    /// Contracts worth the notional, or why not.
    async fn sized(&self) -> Result<Result<Dec, &'static str>, String> {
        if let Some(code) = self.broker.swap_account_refusal().await.map_err(|e| e.0)? {
            return Ok(Err(code));
        }
        // A position already there is someone else's; net mode would mix the two.
        let position = self.broker.swap_position().await.map_err(|e| e.0)?;
        if position.signum() != 0 {
            return Ok(Err("SWAP_POSITION_ALREADY_OPEN"));
        }
        // The margin plus room for the fee and a price that moved.
        let needed = self.config.notional_usdt.mul(&Dec::lit("1.01"));
        if self
            .broker
            .usdt_balance()
            .await
            .map_err(|e| e.0)?
            .compare(&needed)
            .is_lt()
        {
            return Ok(Err("INSUFFICIENT_AVAILABLE_USDT"));
        }
        let rules = self.broker.swap_rules().await.map_err(|e| e.0)?;
        let Some(price) = self.broker.last_price(SYMBOL).await else {
            return Ok(Err("OKX_PRICE_UNAVAILABLE"));
        };
        let lot_value = price.mul(&rules.contract_value).mul(&rules.lot_size);
        let contracts = self
            .config
            .notional_usdt
            .div(&lot_value, 0, Rounding::Down)
            .map_or_else(Dec::zero, |lots| {
                lots.mul(&rules.lot_size).strip_trailing_zeros()
            });
        if !contracts.is_positive() || contracts.compare(&rules.min_size).is_lt() {
            return Ok(Err("OKX_MINIMUM_SIZE_NOT_MET"));
        }
        Ok(Ok(contracts))
    }

    async fn open(&self, bar: NaiveDateTime, messages: &mut Vec<Message>) -> Result<(), String> {
        let contracts = match self.sized().await? {
            Ok(contracts) => contracts,
            Err(code) => {
                messages.push(self.blocked("開倉", code));
                return Ok(());
            }
        };
        self.broker.swap_set_leverage().await.map_err(|e| e.0)?;
        let client_id = format!("MASHORTO{}", bar.format("%Y%m%d"));
        let now = stamp(Utc::now().naive_utc());
        // The unique bar key makes this the claim: one short per bar.
        let done = sqlx::query(
            "INSERT INTO bt_live_signal (strategy_id, symbol, interval_code, bar_open_time, \
             entry_price, suggested_tp, score, nn_output, notified_at, auto_traded, \
             exchange_order_id, side, filter_reason, created_at, trailing_state) \
             VALUES (?,?,'1d',?,'0','0','0.0000','0.0000',?,b'0',?,'SHORT',?,?,'ENTERED')",
        )
        .bind(STRATEGY_ID)
        .bind(SYMBOL)
        .bind(stamp(bar))
        .bind(&now)
        .bind(format!("PENDING:{client_id}"))
        .bind(format!("{PREFIX}SELL_RESERVED:CL={client_id}"))
        .bind(&now)
        .execute(self.store.pool())
        .await
        .map_err(database)?;
        let id = i64::try_from(done.last_insert_id()).map_err(database)?;
        match self
            .broker
            .swap_market(false, &contracts, false, &client_id)
            .await
        {
            Err(BrokerError(text, Some(_))) => {
                self.release(id, "MA_SHORT_REJECTED").await?;
                messages.push(alert(&client_id, &format!("開倉被拒：{text}")));
                return Ok(());
            }
            // Whatever the answer, the lookup decides.
            Err(BrokerError(text, None)) => {
                tracing::warn!("[MA-SHORT] open answer unknown: {text}");
            }
            Ok(()) => {}
        }
        self.settle(messages).await?;
        Ok(())
    }

    async fn close(
        &self,
        row: Row,
        bar: NaiveDateTime,
        messages: &mut Vec<Message>,
    ) -> Result<(), String> {
        if self.gone(&row, messages).await? {
            return Ok(());
        }
        let rules = self.broker.swap_rules().await.map_err(|e| e.0)?;
        let contracts = row
            .quantity
            .div(
                &rules.contract_value.mul(&rules.lot_size),
                0,
                Rounding::Down,
            )
            .map_or_else(Dec::zero, |lots| {
                lots.mul(&rules.lot_size).strip_trailing_zeros()
            });
        if !contracts.is_positive() {
            messages.push(self.blocked("平倉", "OKX_MINIMUM_SIZE_NOT_MET"));
            return Ok(());
        }
        let client_id = format!("MASHORTC{}", bar.format("%Y%m%d"));
        self.mark(row.id, "BUY_RESERVED", &client_id).await?;
        match self
            .broker
            .swap_market(true, &contracts, true, &client_id)
            .await
        {
            Err(BrokerError(text, Some(_))) => {
                self.mark(row.id, "OPEN", &client_id).await?;
                messages.push(alert(&client_id, &format!("平倉被拒：{text}")));
                return Ok(());
            }
            Err(BrokerError(text, None)) => {
                tracing::warn!("[MA-SHORT] close answer unknown: {text}");
            }
            Ok(()) => {}
        }
        self.settle(messages).await?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "short_tests.rs"]
mod tests;
