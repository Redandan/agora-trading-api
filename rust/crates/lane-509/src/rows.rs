//! Position rows of `bt_live_signal`: the reservation before a buy and, as
//! `TradingViewLivePositionStore`, the atomic bookkeeping around orders. No exchange calls.

use agora_core::dec::{Dec, Rounding};
use agora_core::execution::effective_buy_entry_price;
use agora_core::position::Position;
use agora_trade::stamp;
use chrono::{NaiveDateTime, Utc};
use sqlx::mysql::MySqlRow;
use sqlx::{MySql, MySqlPool, Transaction};

use crate::decide::column;
use crate::text::truncate;
use crate::{contract, Error};

#[derive(Clone, Debug)]
pub(crate) struct Lot {
    pub id: i64,
    pub strategy_id: i64,
    pub symbol: String,
    pub interval_code: String,
    pub side: Option<String>,
    pub entry_price: Option<Dec>,
    pub traded_qty: Option<Dec>,
    pub realized_pnl: Option<Dec>,
    pub auto_traded: Option<bool>,
    pub filter_reason: Option<String>,
    pub exit_time: Option<String>,
    pub oco_order_list_id: Option<String>,
}

/// A provider fill, as `TradeResult` carries it.
#[derive(Clone, Debug)]
pub(crate) struct Fill {
    pub order_id: String,
    pub avg_price: Option<Dec>,
    pub gross: Dec,
    pub qty: Dec,
    pub fee_amount: Option<Dec>,
    pub fee_currency: Option<String>,
    pub fee_usdt: Option<Dec>,
}

/// Lot id and quantity of each lot a fill was applied to.
#[derive(Clone, Debug, Default)]
pub(crate) struct Applied {
    pub realized_pnl: Option<Dec>,
    pub allocations: Vec<(i64, Dec)>,
}

pub(crate) fn positive(value: Option<&Dec>) -> bool {
    value.is_some_and(Dec::is_positive)
}

impl Lot {
    pub fn marker(&self) -> &str {
        self.filter_reason.as_deref().unwrap_or("")
    }

    pub fn is_tv509(&self) -> bool {
        self.marker().starts_with(contract::PREFIX)
    }

    pub fn unresolved(&self) -> bool {
        Position {
            filter_reason: self.filter_reason.as_deref(),
            auto_traded: self.auto_traded,
            exited: self.exit_time.is_some(),
        }
        .execution_unresolved()
    }

    fn state(&self) -> &str {
        self.marker().strip_prefix(contract::PREFIX).unwrap_or("")
    }

    pub fn pending_v2(&self) -> bool {
        self.exit_time.is_none()
            && (self.state().starts_with("BUY_RESERVED:V=2:")
                || self.state().starts_with("SELL_RESERVED:V=2:"))
    }

    pub fn buy_reserved(&self) -> bool {
        self.state().starts_with("BUY_RESERVED:")
    }

    pub fn open(&self) -> bool {
        self.exit_time.is_none()
            && self.auto_traded == Some(true)
            && (self.state().starts_with("OPEN:") || self.state().starts_with("OPEN_PARTIAL:"))
    }

    pub fn client_id(&self) -> Option<&str> {
        if !self.is_tv509() {
            return None;
        }
        field(self.marker(), "CL")
    }
}

fn field<'a>(marker: &'a str, name: &str) -> Option<&'a str> {
    marker
        .split(':')
        .find_map(|segment| segment.strip_prefix(name)?.strip_prefix('='))
}

macro_rules! select {
    ($tail:literal) => {
        concat!(
            "SELECT CAST(id AS CHAR) AS id, CAST(strategy_id AS CHAR) AS strategy_id, ",
            "CAST(symbol AS CHAR) AS symbol, CAST(interval_code AS CHAR) AS interval_code, ",
            "CAST(side AS CHAR) AS side, CAST(entry_price AS CHAR) AS entry_price, ",
            "CAST(traded_qty AS CHAR) AS traded_qty, ",
            "CAST(realized_pnl AS CHAR) AS realized_pnl, ",
            "CAST(auto_traded+0 AS CHAR) AS auto_traded, ",
            "CAST(filter_reason AS CHAR) AS filter_reason, ",
            "CAST(exit_time AS CHAR) AS exit_time, ",
            "CAST(oco_order_list_id AS CHAR) AS oco_order_list_id FROM bt_live_signal ",
            $tail
        )
    };
}

fn lot(row: &MySqlRow) -> Result<Lot, Error> {
    let required =
        |name| column(row, name)?.ok_or_else(|| Error::rule(format!("unreadable column {name}")));
    let decimal = |name| {
        column(row, name)?
            .map(|value| {
                Dec::parse(&value).ok_or_else(|| Error::rule(format!("unreadable column {name}")))
            })
            .transpose()
    };
    let integer = |name| {
        required(name)?
            .parse::<i64>()
            .map_err(|_| Error::rule(format!("unreadable column {name}")))
    };
    Ok(Lot {
        id: integer("id")?,
        strategy_id: integer("strategy_id")?,
        symbol: required("symbol")?,
        interval_code: required("interval_code")?,
        side: column(row, "side")?,
        entry_price: decimal("entry_price")?,
        traded_qty: decimal("traded_qty")?,
        realized_pnl: decimal("realized_pnl")?,
        auto_traded: column(row, "auto_traded")?.map(|value| value != "0"),
        filter_reason: column(row, "filter_reason")?,
        exit_time: column(row, "exit_time")?,
        oco_order_list_id: column(row, "oco_order_list_id")?,
    })
}

/// Open, notified TV509 rows of the daily series (`strategyOwnedRows`).
pub(crate) async fn owned(pool: &MySqlPool, strategy_id: i64) -> Result<Vec<Lot>, Error> {
    let rows = sqlx::query(select!(
        "WHERE strategy_id = ? AND symbol = ? AND interval_code = ? AND exit_time IS NULL \
         AND notified_at IS NOT NULL ORDER BY bar_open_time, bt_live_signal.id"
    ))
    .bind(strategy_id)
    .bind(contract::SYMBOL)
    .bind(contract::INTERVAL)
    .fetch_all(pool)
    .await?;
    let mut lots = rows.iter().map(lot).collect::<Result<Vec<_>, _>>()?;
    lots.retain(Lot::is_tv509);
    Ok(lots)
}

const ALL: &str = select!("WHERE strategy_id = ? AND symbol = ? ORDER BY bt_live_signal.id");

/// Every row of the strategy, open or closed.
pub(crate) async fn all(pool: &MySqlPool, strategy_id: i64) -> Result<Vec<Lot>, Error> {
    sqlx::query(ALL)
        .bind(strategy_id)
        .bind(contract::SYMBOL)
        .fetch_all(pool)
        .await?
        .iter()
        .map(lot)
        .collect()
}

async fn all_in(tx: &mut Transaction<'_, MySql>, strategy_id: i64) -> Result<Vec<Lot>, Error> {
    sqlx::query(ALL)
        .bind(strategy_id)
        .bind(contract::SYMBOL)
        .fetch_all(&mut **tx)
        .await?
        .iter()
        .map(lot)
        .collect()
}

pub(crate) async fn bar_reserved(
    pool: &MySqlPool,
    strategy_id: i64,
    bar_open_time: NaiveDateTime,
) -> Result<bool, Error> {
    let found = sqlx::query(
        "SELECT id FROM bt_live_signal WHERE strategy_id = ? AND symbol = ? \
         AND interval_code = ? AND bar_open_time = ?",
    )
    .bind(strategy_id)
    .bind(contract::SYMBOL)
    .bind(contract::INTERVAL)
    .bind(stamp(bar_open_time))
    .fetch_all(pool)
    .await?;
    Ok(!found.is_empty())
}

pub(crate) struct Reservation<'a> {
    pub strategy_id: i64,
    pub bar_open_time: NaiveDateTime,
    pub close: &'a Dec,
    pub client_id: &'a str,
    pub weight: &'a str,
    pub reasons: &'a str,
}

/// `requiredExitPrice`, with the 0.10% estimated sell fee.
pub(crate) fn exit_price(entry: &Dec) -> Dec {
    if !entry.is_positive() {
        return entry.clone();
    }
    entry
        .mul(&Dec::int(1).add(&Dec::lit(contract::NET_PROFIT_TRIGGER)))
        .div(&Dec::lit("0.9990"), 8, Rounding::HalfUp)
        .unwrap_or_else(Dec::zero)
}

/// The unique bar key makes this the claim: only one caller gets a row for a bar.
pub(crate) async fn reserve_buy(pool: &MySqlPool, new: Reservation<'_>) -> Result<i64, Error> {
    let now = stamp(Utc::now().naive_utc());
    let marker = truncate(
        &format!(
            "{}BUY_RESERVED:V=2:CL={}:WEIGHT={}:REASONS={}",
            contract::PREFIX,
            new.client_id,
            new.weight,
            new.reasons
        ),
        500,
    );
    let done = sqlx::query(
        "INSERT INTO bt_live_signal (strategy_id, symbol, interval_code, bar_open_time, \
         entry_price, suggested_tp, score, nn_output, notified_at, auto_traded, \
         exchange_order_id, side, filter_reason, created_at, trailing_state) \
         VALUES (?,?,?,?,?,?,'0.0000','0.0000',?,b'0',?,'LONG',?,?,'ENTERED')",
    )
    .bind(new.strategy_id)
    .bind(contract::SYMBOL)
    .bind(contract::INTERVAL)
    .bind(stamp(new.bar_open_time))
    .bind(new.close.to_plain_string())
    .bind(exit_price(new.close).to_plain_string())
    .bind(&now)
    .bind(truncate(&format!("PENDING:{}", new.client_id), 50))
    .bind(marker)
    .bind(&now)
    .execute(pool)
    .await?;
    i64::try_from(done.last_insert_id()).map_err(|_| Error::rule("row id out of range"))
}

/// The row lock that serializes this strategy across processes.
async fn lock_strategy(tx: &mut Transaction<'_, MySql>, id: i64) -> Result<(), Error> {
    if id != contract::STRATEGY_ID {
        return Err(Error::rule("TV509_STRATEGY_SCOPE_MISMATCH"));
    }
    sqlx::query("SELECT id FROM bt_strategy WHERE id = ? FOR UPDATE")
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or_else(|| Error::rule("No value present"))?;
    Ok(())
}

async fn locked(tx: &mut Transaction<'_, MySql>, id: i64) -> Result<Lot, Error> {
    let row = sqlx::query(select!("WHERE id = ? FOR UPDATE"))
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or_else(|| Error::rule("No value present"))?;
    lot(&row)
}

fn require_owner(lot: &Lot, strategy_id: i64) -> Result<(), Error> {
    if !lot.is_tv509()
        || lot.strategy_id != strategy_id
        || lot.symbol != contract::SYMBOL
        || lot.interval_code != contract::INTERVAL
        || lot.side.as_deref() != Some("LONG")
        || lot.oco_order_list_id.is_some()
    {
        return Err(Error::rule("TV509_POSITION_SCOPE_MISMATCH"));
    }
    Ok(())
}

fn total<'a>(lots: impl Iterator<Item = &'a Lot>) -> Dec {
    lots.filter_map(|lot| lot.traded_qty.as_ref())
        .fold(Dec::zero(), |sum, quantity| sum.add(quantity))
}

async fn set_marker(tx: &mut Transaction<'_, MySql>, id: i64, marker: &str) -> Result<(), Error> {
    sqlx::query("UPDATE bt_live_signal SET filter_reason = ? WHERE id = ?")
        .bind(marker)
        .bind(id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Marks every lot of a sell before it is submitted, or none.
pub(crate) async fn reserve_sell(
    pool: &MySqlPool,
    strategy_id: i64,
    expected: &[Lot],
    client_id: &str,
    requested: &Dec,
) -> Result<(), Error> {
    let mut tx = pool.begin().await?;
    lock_strategy(&mut tx, strategy_id).await?;
    if all_in(&mut tx, strategy_id)
        .await?
        .iter()
        .any(|lot| lot.client_id() == Some(client_id))
    {
        return Err(Error::rule("TV509_SELL_BAR_ALREADY_RESERVED"));
    }
    let mut ordered: Vec<&Lot> = expected.iter().collect();
    ordered.sort_by_key(|lot| lot.id);
    let mut lots = Vec::new();
    for before in ordered {
        let lot = locked(&mut tx, before.id).await?;
        require_owner(&lot, strategy_id)?;
        let same = |a: &Option<Dec>, b: &Option<Dec>| a.is_some() && a == b;
        if !lot.open()
            || !same(&lot.traded_qty, &before.traded_qty)
            || !same(&lot.entry_price, &before.entry_price)
        {
            return Err(Error::rule("TV509_LOT_CHANGED_BEFORE_RESERVATION"));
        }
        lots.push(lot);
    }
    if lots.is_empty() || !requested.is_positive() || requested.compare(&total(lots.iter())).is_gt()
    {
        return Err(Error::rule("TV509_INVALID_SELL_RESERVATION"));
    }
    let marker = format!(
        "{}SELL_RESERVED:V=2:CL={client_id}:N={}:Q={}",
        contract::PREFIX,
        lots.len(),
        requested.to_plain_string()
    );
    for lot in &lots {
        set_marker(&mut tx, lot.id, &marker).await?;
    }
    tx.commit().await?;
    Ok(())
}

pub(crate) struct CashFlow {
    pub cash: Dec,
}

/// `SpotFillReceiptEvidence.calculate`: rejects a fill whose fee is not proven.
pub(crate) fn cash_flow(fill: &Fill, buy: bool, allocated: &Dec) -> Result<CashFlow, Error> {
    let price = fill.avg_price.as_ref().filter(|price| price.is_positive());
    let (Some(price), false) = (
        price,
        fill.order_id.trim().is_empty()
            || !fill.gross.is_positive()
            || !fill.qty.is_positive()
            || !allocated.is_positive(),
    ) else {
        return Err(Error::rule("MISSING_PROVIDER_FILL_FIELDS"));
    };
    let currency = fill.fee_currency.as_deref().unwrap_or("");
    let (Some(signed), Some(fee_usdt)) = (&fill.fee_amount, &fill.fee_usdt) else {
        return Err(Error::rule("FEE_RECONCILIATION_INCOMPLETE"));
    };
    if signed.is_positive() || fee_usdt.is_negative() || !(currency == "BTC" || currency == "USDT")
    {
        return Err(Error::rule("FEE_RECONCILIATION_INCOMPLETE"));
    }
    if !buy && currency != "USDT" {
        return Err(Error::rule("UNSUPPORTED_SELL_FEE_CURRENCY"));
    }
    let fee = Dec::zero().sub(signed);
    let base = currency == "BTC";
    let expected_usdt = if base {
        fee.mul(price).set_scale(8, Rounding::HalfUp)
    } else {
        fee.clone()
    };
    let expected_net = if buy && base {
        fill.gross.sub(&fee)
    } else {
        fill.gross.clone()
    };
    let near = |a: &Dec, b: &Dec| !a.sub(b).abs().compare(&Dec::lit("0.000000000001")).is_gt();
    if !near(&expected_usdt, fee_usdt) || !near(&expected_net, &fill.qty) {
        return Err(Error::rule("PROVIDER_FEE_OR_NET_QUANTITY_MISMATCH"));
    }
    let all = if buy { &fill.qty } else { &fill.gross };
    if allocated.compare(all).is_gt() || buy && !near(allocated, &fill.qty) {
        return Err(Error::rule("INVALID_FILL_ALLOCATION"));
    }
    let gross_quote = price.mul(&fill.gross);
    let cash = if buy {
        gross_quote.add(&if currency == "USDT" { fee } else { Dec::zero() })
    } else {
        let ratio = allocated
            .div(all, 24, Rounding::HalfUp)
            .ok_or_else(|| Error::rule("INVALID_FILL_ALLOCATION"))?;
        gross_quote.sub(&fee).mul(&ratio)
    };
    Ok(CashFlow { cash })
}

/// Applies a sell to its reserved lots at once. A replay finds no reservation and does
/// nothing.
pub(crate) async fn apply_sell(
    pool: &MySqlPool,
    strategy_id: i64,
    client_id: &str,
    fill: &Fill,
    filled_at: NaiveDateTime,
) -> Result<Applied, Error> {
    let mut tx = pool.begin().await?;
    lock_strategy(&mut tx, strategy_id).await?;
    let rows = all_in(&mut tx, strategy_id).await?;
    let mut group = Vec::new();
    for row in rows.iter().filter(|lot| lot.client_id() == Some(client_id)) {
        group.push(locked(&mut tx, row.id).await?);
    }
    if group.is_empty() {
        return Err(Error::rule("TV509_SELL_RESERVATION_MISSING"));
    }
    if !group.iter().any(Lot::pending_v2) {
        return Ok(Applied::default());
    }
    if !group.iter().all(Lot::pending_v2) {
        return Err(Error::rule("TV509_MIXED_SELL_RESERVATION"));
    }
    let marker = group[0].marker().to_string();
    let count = field(&marker, "N").and_then(|value| value.parse::<usize>().ok());
    if count != Some(group.len()) || group.iter().any(|lot| lot.marker() != marker) {
        return Err(Error::rule("TV509_INCOMPLETE_SELL_GROUP"));
    }
    let requested = field(&marker, "Q")
        .and_then(Dec::parse)
        .ok_or_else(|| Error::rule("TV509_INCOMPLETE_SELL_GROUP"))?;
    let sold = fill.gross.clone();
    if sold.is_negative() || sold.compare(&requested).is_gt() {
        return Err(Error::rule("TV509_SELL_FILL_EXCEEDS_RESERVATION"));
    }
    for lot in &group {
        require_owner(lot, strategy_id)?;
        if lot.exit_time.is_some()
            || lot.auto_traded != Some(true)
            || !positive(lot.traded_qty.as_ref())
            || !positive(lot.entry_price.as_ref())
        {
            return Err(Error::rule("TV509_INVALID_RESERVED_LOT"));
        }
    }
    if sold.compare(&total(group.iter())).is_gt() {
        return Err(Error::rule("TV509_SELL_FILL_EXCEEDS_OWNERSHIP"));
    }
    if sold.is_positive() {
        cash_flow(fill, false, &sold)?;
    }
    let mut remaining = sold;
    let mut pnl_total = Dec::zero();
    let mut allocations = Vec::new();
    for lot in &group {
        let (Some(quantity), Some(entry)) = (&lot.traded_qty, &lot.entry_price) else {
            return Err(Error::rule("TV509_INVALID_RESERVED_LOT"));
        };
        let allocated = quantity.min(&remaining).clone();
        let suffix = |state: &str| {
            format!(
                "{}{state}:CL={client_id}:ORDER={}",
                contract::PREFIX,
                fill.order_id
            )
        };
        if allocated.signum() == 0 {
            set_marker(&mut tx, lot.id, &suffix("OPEN")).await?;
            continue;
        }
        let pnl = cash_flow(fill, false, &allocated)?
            .cash
            .sub(&entry.mul(&allocated))
            .set_scale(8, Rounding::HalfUp);
        let realized = lot.realized_pnl.clone().unwrap_or_else(Dec::zero).add(&pnl);
        let residual = quantity.sub(&allocated);
        remaining = remaining.sub(&allocated);
        pnl_total = pnl_total.add(&pnl);
        if residual.signum() == 0 {
            sqlx::query(
                "UPDATE bt_live_signal SET realized_pnl = ?, exit_time = ?, exit_price = ?, \
                 exit_reason = 'TV509_AUTO_NET_PROFIT', filter_reason = ? WHERE id = ?",
            )
            .bind(realized.to_plain_string())
            .bind(stamp(filled_at))
            .bind(fill.avg_price.as_ref().map(Dec::to_plain_string))
            .bind(suffix("CLOSED"))
            .bind(lot.id)
            .execute(&mut *tx)
            .await?;
        } else {
            sqlx::query(
                "UPDATE bt_live_signal SET realized_pnl = ?, traded_qty = ?, oco_qty = ?, \
                 filter_reason = ? WHERE id = ?",
            )
            .bind(realized.to_plain_string())
            .bind(residual.to_plain_string())
            .bind(residual.to_plain_string())
            .bind(suffix("OPEN_PARTIAL"))
            .bind(lot.id)
            .execute(&mut *tx)
            .await?;
        }
        allocations.push((lot.id, allocated));
    }
    if remaining.signum() != 0 {
        return Err(Error::rule("TV509_UNALLOCATED_SELL_FILL"));
    }
    tx.commit().await?;
    Ok(Applied {
        realized_pnl: Some(pnl_total),
        allocations,
    })
}

pub(crate) async fn apply_buy(
    pool: &MySqlPool,
    strategy_id: i64,
    lot_id: i64,
    client_id: &str,
    fill: &Fill,
    filled_at: NaiveDateTime,
) -> Result<Applied, Error> {
    let mut tx = pool.begin().await?;
    lock_strategy(&mut tx, strategy_id).await?;
    let lot = locked(&mut tx, lot_id).await?;
    require_owner(&lot, strategy_id)?;
    if lot.client_id() != Some(client_id) {
        return Err(Error::rule("TV509_BUY_CLIENT_ID_MISMATCH"));
    }
    if !lot.pending_v2() {
        return Ok(Applied::default());
    }
    if !lot.buy_reserved() {
        return Err(Error::rule("TV509_NOT_BUY_RESERVATION"));
    }
    let suffix = |state: &str| {
        format!(
            "{}{state}:CL={client_id}:ORDER={}",
            contract::PREFIX,
            fill.order_id
        )
    };
    if fill.gross.signum() == 0 {
        sqlx::query(
            "UPDATE bt_live_signal SET exit_time = ?, \
             exit_reason = 'TV509_BUY_CANCELED_UNFILLED', filter_reason = ? WHERE id = ?",
        )
        .bind(stamp(filled_at))
        .bind(suffix("BUY_REJECTED"))
        .bind(lot_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        return Ok(Applied::default());
    }
    cash_flow(fill, true, &fill.qty)?;
    // The columns hold eight decimals; rounding up would borrow another owner's BTC.
    let owned = fill.qty.set_scale(8, Rounding::Down);
    if !owned.is_positive() {
        return Err(Error::rule("TV509_NET_QUANTITY_BELOW_STORAGE_PRECISION"));
    }
    let average = fill
        .avg_price
        .as_ref()
        .ok_or_else(|| Error::rule("MISSING_PROVIDER_FILL_FIELDS"))?;
    let effective = effective_buy_entry_price(
        average,
        &fill.gross,
        &owned,
        fill.fee_usdt.as_ref(),
        fill.fee_currency.as_deref(),
    )?;
    let target = effective
        .mul(&Dec::int(1).add(&Dec::lit(contract::NET_PROFIT_TRIGGER)))
        .div(&Dec::lit("0.999"), 8, Rounding::HalfUp)
        .unwrap_or_else(Dec::zero);
    sqlx::query(
        "UPDATE bt_live_signal SET entry_price = ?, actual_entry_price = ?, suggested_tp = ?, \
         traded_qty = ?, oco_qty = ?, auto_traded = b'1', exchange_order_id = ?, \
         filter_reason = ? WHERE id = ?",
    )
    .bind(effective.to_plain_string())
    .bind(average.to_plain_string())
    .bind(target.to_plain_string())
    .bind(owned.to_plain_string())
    .bind(owned.to_plain_string())
    .bind(format!("OKX:{}", fill.order_id))
    .bind(suffix("OPEN"))
    .bind(lot_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Applied {
        realized_pnl: Some(Dec::zero()),
        allocations: vec![(lot_id, fill.qty.clone())],
    })
}
