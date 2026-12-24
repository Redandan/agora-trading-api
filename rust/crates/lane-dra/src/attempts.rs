//! `BtcDraExecutionAttemptService`: narrow transactions over `bt_spot_execution_attempt`
//! and the DRA rows of `bt_live_signal`. No exchange call happens here, so no network
//! wait ever holds a row lock. Statements run in the order Hibernate issues them.

use agora_core::dec::Dec;
use agora_core::execution::{
    dra_buy_client_order_id, dra_sell_client_order_id, effective_buy_entry_price,
    position_quantity, reconciliation_delta, Cumulative,
};
use agora_core::lifecycle::{
    self, is_outstanding, realized_pnl_delta, required_exit_price, rounding_correction,
    state_from_provider, weighted_exit_price, FeeStatus, Side, State,
};
use agora_core::position::DRA_V1_POSITION_PREFIX;
use agora_core::time::NaiveDateTime;
use agora_trade::{stamp, Snapshot, Store, TradeResult};
use sqlx::mysql::MySqlRow;
use sqlx::MySqlConnection;

use crate::audit::LEDGER_STRATEGY_ID;
use crate::error::LaneError;
use crate::sql::{self, cut};

pub const POLICY_MODE: &str = "BTC_DAILY_REVERSAL_ACCUMULATION_V1";
const PROVIDER: &str = "OKX";

pub fn side_name(side: Side) -> &'static str {
    match side {
        Side::Buy => "BUY",
        Side::Sell => "SELL",
    }
}

pub fn fee_name(fee: FeeStatus) -> &'static str {
    match fee {
        FeeStatus::Pending => "PENDING",
        FeeStatus::Reconciled => "RECONCILED",
        FeeStatus::NotApplicable => "NOT_APPLICABLE",
    }
}

fn parse_state(name: &str) -> Result<State, LaneError> {
    [
        State::Reserved,
        State::Submitting,
        State::SubmissionUnknown,
        State::ProviderAccepted,
        State::ReconciledFilled,
        State::ReconciledPartial,
        State::Rejected,
    ]
    .into_iter()
    .find(|s| s.name() == name)
    .ok_or_else(|| LaneError::argument(format!("unknown attempt state {name}")))
}

#[derive(Clone, Debug, PartialEq)]
pub struct Attempt {
    pub id: i64,
    pub live_signal_id: i64,
    pub strategy_contract: String,
    pub side: Side,
    pub attempt_sequence: i64,
    pub trigger_bar_open_time: NaiveDateTime,
    pub client_order_id: String,
    pub provider_order_id: Option<String>,
    pub state: State,
    pub requested_quote_amount: Option<Dec>,
    pub requested_base_quantity: Option<Dec>,
    pub average_price: Option<Dec>,
    pub gross_fill_quantity: Option<Dec>,
    pub net_fill_quantity: Option<Dec>,
    pub gross_quote_amount: Option<Dec>,
    pub signed_fee_amount: Option<Dec>,
    pub fee_currency: Option<String>,
    pub fee_usdt: Option<Dec>,
    pub fee_status: FeeStatus,
    pub applied_fill_quantity: Dec,
    pub applied_gross_quote_amount: Dec,
    pub applied_fee_usdt: Dec,
    pub remaining_lot_quantity: Option<Dec>,
    pub provider_accepted_at: Option<NaiveDateTime>,
    pub reconciled_at: Option<NaiveDateTime>,
    pub last_reconciliation_error: Option<String>,
    pub provider_receipt_json: Option<String>,
    pub version: i64,
}

impl Attempt {
    pub fn outstanding(&self) -> bool {
        is_outstanding(
            self.state,
            self.fee_status,
            self.provider_order_id.is_some(),
        )
    }
}

const ATTEMPT_COLUMNS: &[&str] = &[
    "id",
    "live_signal_id",
    "strategy_contract",
    "side",
    "attempt_sequence",
    "trigger_bar_open_time",
    "client_order_id",
    "provider_order_id",
    "state",
    "requested_quote_amount",
    "requested_base_quantity",
    "average_price",
    "gross_fill_quantity",
    "net_fill_quantity",
    "gross_quote_amount",
    "signed_fee_amount",
    "fee_currency",
    "fee_usdt",
    "fee_reconciliation_status",
    "applied_fill_quantity",
    "applied_gross_quote_amount",
    "applied_fee_usdt",
    "remaining_lot_quantity",
    "provider_accepted_at",
    "reconciled_at",
    "last_reconciliation_error",
    "provider_receipt_json",
    "version",
];

fn select_attempt(clause: &str) -> String {
    format!(
        "SELECT {} FROM bt_spot_execution_attempt {clause}",
        sql::columns(ATTEMPT_COLUMNS)
    )
}

fn attempt_row(row: &MySqlRow) -> Result<Attempt, LaneError> {
    let amount =
        |column| -> Result<Dec, LaneError> { Ok(sql::dec(row, column)?.unwrap_or_else(Dec::zero)) };
    Ok(Attempt {
        id: sql::id(row, "id")?,
        live_signal_id: sql::id(row, "live_signal_id")?,
        strategy_contract: sql::required(row, "strategy_contract")?,
        side: if sql::required(row, "side")? == "BUY" {
            Side::Buy
        } else {
            Side::Sell
        },
        attempt_sequence: sql::id(row, "attempt_sequence")?,
        trigger_bar_open_time: sql::moment(row, "trigger_bar_open_time")?
            .ok_or_else(|| LaneError::state("attempt has no trigger bar"))?,
        client_order_id: sql::required(row, "client_order_id")?,
        provider_order_id: sql::text(row, "provider_order_id")?,
        state: parse_state(&sql::required(row, "state")?)?,
        requested_quote_amount: sql::dec(row, "requested_quote_amount")?,
        requested_base_quantity: sql::dec(row, "requested_base_quantity")?,
        average_price: sql::dec(row, "average_price")?,
        gross_fill_quantity: sql::dec(row, "gross_fill_quantity")?,
        net_fill_quantity: sql::dec(row, "net_fill_quantity")?,
        gross_quote_amount: sql::dec(row, "gross_quote_amount")?,
        signed_fee_amount: sql::dec(row, "signed_fee_amount")?,
        fee_currency: sql::text(row, "fee_currency")?,
        fee_usdt: sql::dec(row, "fee_usdt")?,
        fee_status: match sql::required(row, "fee_reconciliation_status")?.as_str() {
            "PENDING" => FeeStatus::Pending,
            "RECONCILED" => FeeStatus::Reconciled,
            _ => FeeStatus::NotApplicable,
        },
        applied_fill_quantity: amount("applied_fill_quantity")?,
        applied_gross_quote_amount: amount("applied_gross_quote_amount")?,
        applied_fee_usdt: amount("applied_fee_usdt")?,
        remaining_lot_quantity: sql::dec(row, "remaining_lot_quantity")?,
        provider_accepted_at: sql::moment(row, "provider_accepted_at")?,
        reconciled_at: sql::moment(row, "reconciled_at")?,
        last_reconciliation_error: sql::text(row, "last_reconciliation_error")?,
        provider_receipt_json: sql::text(row, "provider_receipt_json")?,
        version: sql::id(row, "version")?,
    })
}

fn text_of(value: &Option<Dec>) -> Option<String> {
    value.as_ref().map(Dec::to_plain_string)
}

async fn find_attempt(db: &mut MySqlConnection, id: i64, lock: bool) -> Result<Attempt, LaneError> {
    let clause = if lock {
        "WHERE id = ? FOR UPDATE"
    } else {
        "WHERE id = ?"
    };
    sqlx::query(&select_attempt(clause))
        .bind(id)
        .fetch_optional(db)
        .await?
        .as_ref()
        .map(attempt_row)
        .transpose()?
        .ok_or_else(|| LaneError::state("execution attempt not found"))
}

async fn lot_attempts(
    db: &mut MySqlConnection,
    lot: i64,
    side: Side,
) -> Result<Vec<Attempt>, LaneError> {
    sqlx::query(&select_attempt(
        "WHERE live_signal_id = ? AND side = ? ORDER BY attempt_sequence",
    ))
    .bind(lot)
    .bind(side_name(side))
    .fetch_all(db)
    .await?
    .iter()
    .map(attempt_row)
    .collect()
}

/// Hibernate writes a managed row only when a field changed, and then bumps its version.
async fn save_attempt(
    db: &mut MySqlConnection,
    loaded: &Attempt,
    changed: &mut Attempt,
    now: NaiveDateTime,
) -> Result<(), LaneError> {
    if loaded == changed {
        return Ok(());
    }
    changed.version = loaded.version + 1;
    let a = &*changed;
    let done = sqlx::query(
        "UPDATE bt_spot_execution_attempt SET provider_order_id = ?, state = ?, \
         average_price = ?, gross_fill_quantity = ?, net_fill_quantity = ?, \
         gross_quote_amount = ?, signed_fee_amount = ?, fee_currency = ?, fee_usdt = ?, \
         fee_reconciliation_status = ?, applied_fill_quantity = ?, \
         applied_gross_quote_amount = ?, applied_fee_usdt = ?, remaining_lot_quantity = ?, \
         provider_accepted_at = ?, reconciled_at = ?, last_reconciliation_error = ?, \
         provider_receipt_json = ?, version = ?, updated_at = ? WHERE id = ? AND version = ?",
    )
    .bind(a.provider_order_id.as_deref())
    .bind(a.state.name())
    .bind(text_of(&a.average_price))
    .bind(text_of(&a.gross_fill_quantity))
    .bind(text_of(&a.net_fill_quantity))
    .bind(text_of(&a.gross_quote_amount))
    .bind(text_of(&a.signed_fee_amount))
    .bind(a.fee_currency.as_deref())
    .bind(text_of(&a.fee_usdt))
    .bind(fee_name(a.fee_status))
    .bind(a.applied_fill_quantity.to_plain_string())
    .bind(a.applied_gross_quote_amount.to_plain_string())
    .bind(a.applied_fee_usdt.to_plain_string())
    .bind(text_of(&a.remaining_lot_quantity))
    .bind(a.provider_accepted_at.map(stamp))
    .bind(a.reconciled_at.map(stamp))
    .bind(a.last_reconciliation_error.as_deref())
    .bind(a.provider_receipt_json.as_deref())
    .bind(a.version)
    .bind(stamp(now))
    .bind(a.id)
    .bind(loaded.version)
    .execute(db)
    .await?;
    if done.rows_affected() != 1 {
        return Err(stale());
    }
    Ok(())
}

fn stale() -> LaneError {
    LaneError {
        class: "ObjectOptimisticLockingFailureException",
        message: "execution attempt changed concurrently".into(),
    }
}

/// The fields of a `bt_live_signal` row the ledger reads or writes.
#[derive(Clone, Debug)]
pub struct Lot {
    pub id: i64,
    pub strategy_id: i64,
    pub bar_open_time: NaiveDateTime,
    pub entry_price: Option<Dec>,
    pub suggested_tp: Option<Dec>,
    pub actual_entry_price: Option<Dec>,
    pub traded_qty: Option<Dec>,
    pub oco_qty: Option<Dec>,
    pub realized_pnl: Option<Dec>,
    pub auto_traded: Option<bool>,
    pub exchange_order_id: Option<String>,
    pub exit_price: Option<Dec>,
    pub exit_time: Option<NaiveDateTime>,
    pub exit_reason: Option<String>,
    pub filter_reason: Option<String>,
}

impl Lot {
    pub fn owned(&self) -> bool {
        self.filter_reason
            .as_deref()
            .is_some_and(|r| r.starts_with(DRA_V1_POSITION_PREFIX))
    }
}

pub fn select_lot(clause: &str) -> String {
    let columns = sql::columns(&[
        "id",
        "strategy_id",
        "bar_open_time",
        "entry_price",
        "suggested_tp",
        "actual_entry_price",
        "traded_qty",
        "oco_qty",
        "realized_pnl",
        "exchange_order_id",
        "exit_price",
        "exit_time",
        "exit_reason",
        "filter_reason",
    ]);
    format!(
        "SELECT {columns}, CAST(auto_traded+0 AS CHAR) AS auto_traded FROM bt_live_signal {clause}"
    )
}

pub fn lot_row(row: &MySqlRow) -> Result<Lot, LaneError> {
    Ok(Lot {
        id: sql::id(row, "id")?,
        strategy_id: sql::id(row, "strategy_id")?,
        bar_open_time: sql::moment(row, "bar_open_time")?
            .ok_or_else(|| LaneError::state("lot has no bar"))?,
        entry_price: sql::dec(row, "entry_price")?,
        suggested_tp: sql::dec(row, "suggested_tp")?,
        actual_entry_price: sql::dec(row, "actual_entry_price")?,
        traded_qty: sql::dec(row, "traded_qty")?,
        oco_qty: sql::dec(row, "oco_qty")?,
        realized_pnl: sql::dec(row, "realized_pnl")?,
        auto_traded: sql::integer(row, "auto_traded")?.map(|v| v != 0),
        exchange_order_id: sql::text(row, "exchange_order_id")?,
        exit_price: sql::dec(row, "exit_price")?,
        exit_time: sql::moment(row, "exit_time")?,
        exit_reason: sql::text(row, "exit_reason")?,
        filter_reason: sql::text(row, "filter_reason")?,
    })
}

async fn lock_lot(db: &mut MySqlConnection, id: i64, missing: &str) -> Result<Lot, LaneError> {
    sqlx::query(&select_lot("WHERE id = ? FOR UPDATE"))
        .bind(id)
        .fetch_optional(db)
        .await?
        .as_ref()
        .map(lot_row)
        .transpose()?
        .ok_or_else(|| LaneError::state(missing))
}

async fn save_lot(db: &mut MySqlConnection, lot: &Lot) -> Result<(), LaneError> {
    sqlx::query(
        "UPDATE bt_live_signal SET entry_price = ?, suggested_tp = ?, actual_entry_price = ?, \
         traded_qty = ?, oco_qty = ?, realized_pnl = ?, auto_traded = ?, exchange_order_id = ?, \
         exit_price = ?, exit_time = ?, exit_reason = ?, filter_reason = ? WHERE id = ?",
    )
    .bind(text_of(&lot.entry_price))
    .bind(text_of(&lot.suggested_tp))
    .bind(text_of(&lot.actual_entry_price))
    .bind(text_of(&lot.traded_qty))
    .bind(text_of(&lot.oco_qty))
    .bind(text_of(&lot.realized_pnl))
    .bind(lot.auto_traded)
    .bind(lot.exchange_order_id.as_deref())
    .bind(text_of(&lot.exit_price))
    .bind(lot.exit_time.map(stamp))
    .bind(lot.exit_reason.as_deref())
    .bind(lot.filter_reason.as_deref())
    .bind(lot.id)
    .execute(db)
    .await?;
    Ok(())
}

fn require_dra_row(lot: &Lot) -> Result<(), LaneError> {
    if lot.strategy_id != LEDGER_STRATEGY_ID || !lot.owned() {
        return Err(LaneError::state("row is not DRA-owned"));
    }
    Ok(())
}

fn positive(value: Option<&Dec>, field: &str) -> Result<Dec, LaneError> {
    value
        .filter(|v| v.is_positive())
        .cloned()
        .ok_or_else(|| LaneError::argument(format!("{field} must be positive")))
}

async fn owned_open_lot(db: &mut MySqlConnection, id: i64) -> Result<Lot, LaneError> {
    let lot = lock_lot(db, id, "DRA lot not found").await?;
    require_dra_row(&lot)?;
    if lot.auto_traded != Some(true) || lot.exit_time.is_some() || lot.filter_reason.is_none() {
        return Err(LaneError::state("row is not an open DRA-owned lot"));
    }
    positive(lot.traded_qty.as_ref(), "lot.tradedQty")?;
    Ok(lot)
}

struct NewAttempt<'a> {
    lot: &'a Lot,
    side: Side,
    sequence: i64,
    trigger: NaiveDateTime,
    client_order_id: String,
    quote: Option<&'a Dec>,
    base: Option<&'a Dec>,
}

async fn insert_attempt(
    db: &mut MySqlConnection,
    new: NewAttempt<'_>,
    now: NaiveDateTime,
) -> Result<Attempt, LaneError> {
    let at = stamp(now);
    let remaining = (new.side == Side::Sell)
        .then(|| new.lot.traded_qty.clone())
        .flatten();
    let id = sqlx::query(
        "INSERT INTO bt_spot_execution_attempt (live_signal_id, strategy_contract, side, \
         attempt_sequence, signal_bar_open_time, trigger_bar_open_time, client_order_id, provider, \
         state, requested_quote_amount, requested_base_quantity, fee_reconciliation_status, \
         applied_fill_quantity, applied_gross_quote_amount, applied_fee_usdt, \
         remaining_lot_quantity, version, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, 'RESERVED', ?, ?, 'PENDING', 0, 0, 0, ?, 0, ?, ?)",
    )
    .bind(new.lot.id)
    .bind(POLICY_MODE)
    .bind(side_name(new.side))
    .bind(new.sequence)
    .bind(stamp(new.lot.bar_open_time))
    .bind(stamp(new.trigger))
    .bind(&new.client_order_id)
    .bind(PROVIDER)
    .bind(new.quote.map(Dec::to_plain_string))
    .bind(new.base.map(Dec::to_plain_string))
    .bind(text_of(&remaining))
    .bind(&at)
    .bind(&at)
    .execute(&mut *db)
    .await?
    .last_insert_id();
    let mut attempt = find_attempt(db, id as i64, false).await?;
    // The caller sees the values it passed, not the column scale.
    attempt.requested_quote_amount = new.quote.cloned();
    attempt.requested_base_quantity = new.base.cloned();
    Ok(attempt)
}

pub async fn reserve_buy(
    store: &Store,
    lot_id: i64,
    trigger: NaiveDateTime,
    quote: &Dec,
    now: NaiveDateTime,
) -> Result<Attempt, LaneError> {
    let mut tx = store.pool().begin().await?;
    let lot = lock_lot(&mut tx, lot_id, "DRA buy reservation not found").await?;
    require_dra_row(&lot)?;
    if lot.auto_traded == Some(true) || lot.exit_time.is_some() {
        return Err(LaneError::state("DRA buy reservation is already terminal"));
    }
    positive(Some(quote), "requestedQuoteAmount")?;
    let existing = lot_attempts(&mut tx, lot_id, Side::Buy).await?;
    let attempt = match existing.into_iter().last() {
        Some(existing) => existing,
        None => {
            let new = NewAttempt {
                lot: &lot,
                side: Side::Buy,
                sequence: 1,
                trigger,
                client_order_id: dra_buy_client_order_id(lot.bar_open_time)?,
                quote: Some(quote),
                base: None,
            };
            insert_attempt(&mut tx, new, now).await?
        }
    };
    tx.commit().await?;
    Ok(attempt)
}

pub async fn reserve_sell(
    store: &Store,
    lot_id: i64,
    trigger: NaiveDateTime,
    quantity: &Dec,
    now: NaiveDateTime,
) -> Result<Attempt, LaneError> {
    let mut tx = store.pool().begin().await?;
    let lot = owned_open_lot(&mut tx, lot_id).await?;
    positive(Some(quantity), "requestedQuantity")?;
    let traded = lot.traded_qty.clone().unwrap_or_else(Dec::zero);
    if quantity.compare(&traded).is_gt() {
        return Err(LaneError::argument(
            "requestedQuantity exceeds DRA-owned lot",
        ));
    }
    let latest = lot_attempts(&mut tx, lot_id, Side::Sell).await?.pop();
    if let Some(latest) = &latest {
        if latest.outstanding()
            || latest.trigger_bar_open_time == trigger
            || latest.state == State::ReconciledFilled
        {
            tx.commit().await?;
            return Ok(latest.clone());
        }
    }
    require_receipt_owned_quantity(&mut tx, &lot, quantity).await?;
    let sequence = latest.map_or(0, |a| a.attempt_sequence) + 1;
    let new = NewAttempt {
        lot: &lot,
        side: Side::Sell,
        sequence,
        trigger,
        client_order_id: dra_sell_client_order_id(lot.bar_open_time, sequence as u32)?,
        quote: None,
        base: Some(quantity),
    };
    let attempt = insert_attempt(&mut tx, new, now).await?;
    tx.commit().await?;
    Ok(attempt)
}

/// Elects exactly one submitter across processes.
pub async fn claim_for_submission(
    store: &Store,
    id: i64,
    now: NaiveDateTime,
) -> Result<bool, LaneError> {
    let done = sqlx::query(
        "UPDATE bt_spot_execution_attempt SET state = 'SUBMITTING', submitted_at = ?, \
         updated_at = ?, version = version + 1 WHERE id = ? AND state = 'RESERVED'",
    )
    .bind(stamp(now))
    .bind(stamp(now))
    .bind(id)
    .execute(store.pool())
    .await?;
    Ok(done.rows_affected() == 1)
}

async fn note_error(
    store: &Store,
    id: i64,
    message: &str,
    unknown: bool,
    now: NaiveDateTime,
) -> Result<(), LaneError> {
    let mut tx = store.pool().begin().await?;
    let loaded = find_attempt(&mut tx, id, true).await?;
    let mut changed = loaded.clone();
    if unknown && changed.state == State::Submitting {
        changed.state = State::SubmissionUnknown;
    }
    changed.last_reconciliation_error = Some(cut(message, 500));
    save_attempt(&mut tx, &loaded, &mut changed, now).await?;
    tx.commit().await?;
    Ok(())
}

pub async fn mark_submission_unknown(
    store: &Store,
    id: i64,
    error: &str,
    now: NaiveDateTime,
) -> Result<(), LaneError> {
    note_error(store, id, error, true, now).await
}

pub async fn mark_lookup_blocked(
    store: &Store,
    id: i64,
    error: &str,
    now: NaiveDateTime,
) -> Result<(), LaneError> {
    note_error(store, id, error, false, now).await
}

pub async fn reject_stale_unsubmitted_buy(
    store: &Store,
    id: i64,
    reason: &str,
    now: NaiveDateTime,
) -> Result<(), LaneError> {
    let mut tx = store.pool().begin().await?;
    let preview = find_attempt(&mut tx, id, false).await?;
    let mut lot = lock_lot(
        &mut tx,
        preview.live_signal_id,
        "DRA buy reservation not found",
    )
    .await?;
    let loaded = lock_same(&mut tx, &preview).await?;
    if loaded.side != Side::Buy || loaded.state != State::Reserved {
        return Err(LaneError::state(
            "only a RESERVED BUY may expire unsubmitted",
        ));
    }
    require_dra_row(&lot)?;
    let mut attempt = loaded.clone();
    attempt.state = State::Rejected;
    attempt.fee_status = FeeStatus::NotApplicable;
    attempt.reconciled_at = Some(now);
    attempt.last_reconciliation_error = Some(cut(reason, 500));
    save_attempt(&mut tx, &loaded, &mut attempt, now).await?;
    lot.exit_time = Some(now);
    lot.exit_reason = Some("DRA_BUY_RESERVATION_EXPIRED".into());
    lot.filter_reason = Some(format!(
        "{DRA_V1_POSITION_PREFIX}BUY_RESERVATION_EXPIRED:CL={}",
        attempt.client_order_id
    ));
    save_lot(&mut tx, &lot).await?;
    tx.commit().await?;
    Ok(())
}

/// Locks the attempt after its lot. Hibernate refuses a row whose version moved since
/// the transaction first read it.
async fn lock_same(db: &mut MySqlConnection, preview: &Attempt) -> Result<Attempt, LaneError> {
    let locked = find_attempt(db, preview.id, true).await?;
    if locked.version != preview.version {
        return Err(stale());
    }
    if locked.live_signal_id != preview.live_signal_id {
        return Err(LaneError::state("execution attempt lot changed"));
    }
    Ok(locked)
}

/// The oldest DRA attempt of a side that still blocks further orders.
pub async fn find_outstanding(store: &Store, side: Side) -> Result<Option<Attempt>, LaneError> {
    let rows = sqlx::query(&select_attempt(
        "WHERE strategy_contract = ? AND side = ? ORDER BY bt_spot_execution_attempt.created_at, \
         bt_spot_execution_attempt.id",
    ))
    .bind(POLICY_MODE)
    .bind(side_name(side))
    .fetch_all(store.pool())
    .await?;
    for row in &rows {
        let attempt = attempt_row(row)?;
        if attempt.outstanding() {
            return Ok(Some(attempt));
        }
    }
    Ok(None)
}

/// `ProviderFillSnapshot`: a cumulative receipt.
#[derive(Clone, Debug)]
pub struct Fill {
    pub provider_order_id: String,
    pub provider_state: String,
    pub average_price: Option<Dec>,
    pub cumulative_gross: Dec,
    pub net_quantity: Dec,
    pub signed_fee: Option<Dec>,
    pub fee_currency: Option<String>,
    pub fee_usdt: Option<Dec>,
    pub receipt_json: Option<String>,
    pub provider_at: NaiveDateTime,
}

impl Fill {
    pub fn from_lookup(snapshot: &Snapshot, expected_side: &str) -> Result<Fill, LaneError> {
        if !expected_side.eq_ignore_ascii_case(&snapshot.side) {
            return Err(LaneError::state("DRA provider order side mismatch"));
        }
        Ok(Fill {
            provider_order_id: snapshot.provider_order_id.clone(),
            provider_state: snapshot.provider_state.clone(),
            average_price: snapshot.average_price.clone(),
            cumulative_gross: snapshot.cumulative_gross_quantity.clone(),
            net_quantity: snapshot.net_quantity.clone(),
            signed_fee: snapshot.signed_fee_amount.clone(),
            fee_currency: snapshot.fee_currency.clone(),
            fee_usdt: snapshot.fee_usdt.clone(),
            receipt_json: Some(snapshot.provider_receipt_json.clone()),
            provider_at: snapshot.provider_at,
        })
    }

    /// An order that certainly does not exist: it closes the attempt as rejected. The
    /// stand-in order id carries the client id because the column is unique.
    pub fn not_placed(reason: &str, client_order_id: &str, now: NaiveDateTime) -> Fill {
        Fill {
            provider_order_id: format!("NOT_PLACED-{reason}-{client_order_id}"),
            provider_state: "canceled".into(),
            average_price: None,
            cumulative_gross: Dec::zero(),
            net_quantity: Dec::zero(),
            signed_fee: None,
            fee_currency: None,
            fee_usdt: None,
            receipt_json: None,
            provider_at: now,
        }
    }

    /// The result of a filled market buy, with the receipt Jackson makes of it.
    pub fn from_trade(result: &TradeResult, now: NaiveDateTime) -> Fill {
        let receipt = sql::render(&sql::object([
            ("orderId", result.order_id.as_str().into()),
            ("avgPrice", sql::number(&result.avg_price)),
            ("qty", sql::number(&result.qty)),
            ("grossQty", sql::number(&result.gross_qty)),
            ("netQty", sql::number(&result.qty)),
            (
                "feeAmount",
                sql::optional_number(result.fee_amount.as_ref()),
            ),
            ("feeCurrency", result.fee_currency.clone().into()),
            ("feeUsdt", sql::optional_number(result.fee_usdt.as_ref())),
        ]));
        Fill {
            provider_order_id: result.order_id.clone(),
            provider_state: "filled".into(),
            average_price: Some(result.avg_price.clone()),
            cumulative_gross: if result.gross_qty.is_positive() {
                result.gross_qty.clone()
            } else {
                result.qty.clone()
            },
            net_quantity: result.qty.clone(),
            signed_fee: result.fee_amount.clone(),
            fee_currency: result.fee_currency.clone(),
            fee_usdt: result.fee_usdt.clone(),
            receipt_json: Some(receipt),
            provider_at: now,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Applied {
    pub state: State,
    pub fill_quantity: Dec,
    pub fee_usdt: Dec,
    pub realized_pnl_delta: Dec,
    pub remaining_lot_quantity: Dec,
    pub fee_status: FeeStatus,
}

fn non_negative(value: &Dec, field: &str) -> Result<Dec, LaneError> {
    if value.is_negative() {
        return Err(LaneError::argument(format!("{field} must not be negative")));
    }
    Ok(value.clone())
}

fn check_identity(attempt: &Attempt, fill: &Fill) -> Result<(), LaneError> {
    match &attempt.provider_order_id {
        Some(id) if *id != fill.provider_order_id => Err(LaneError::state(
            "provider order id changed for execution attempt",
        )),
        _ => Ok(()),
    }
}

/// Cumulative average price, gross quantity and gross quote.
fn gross_quote(fill: &Fill, filled: &Dec) -> Result<Dec, LaneError> {
    if filled.signum() == 0 {
        return Ok(Dec::zero());
    }
    Ok(positive(fill.average_price.as_ref(), "averagePrice")?.mul(filled))
}

/// What every receipt records on the attempt.
fn record_receipt(attempt: &mut Attempt, fill: &Fill, filled: &Dec, quote: &Dec, fee: &Dec) {
    attempt.provider_order_id = Some(fill.provider_order_id.clone());
    attempt.provider_accepted_at = attempt.provider_accepted_at.or(Some(fill.provider_at));
    attempt.average_price = fill.average_price.clone();
    attempt.gross_fill_quantity = Some(filled.clone());
    attempt.net_fill_quantity = Some(fill.net_quantity.clone());
    attempt.gross_quote_amount = Some(quote.clone());
    attempt.signed_fee_amount = fill.signed_fee.clone();
    attempt.fee_currency = fill.fee_currency.clone();
    attempt.fee_usdt = fill.fee_usdt.clone();
    attempt.fee_status = match &fill.fee_currency {
        Some(currency) if !currency.trim().is_empty() => FeeStatus::Reconciled,
        _ => FeeStatus::Pending,
    };
    attempt.applied_fill_quantity = filled.clone();
    attempt.applied_gross_quote_amount = quote.clone();
    attempt.applied_fee_usdt = fee.clone();
    attempt.provider_receipt_json = fill.receipt_json.clone();
    attempt.last_reconciliation_error = None;
}

fn finish(attempt: &mut Attempt, state: State, filled: &Dec, now: NaiveDateTime) {
    attempt.state = state;
    if state == State::Rejected && filled.signum() == 0 {
        attempt.fee_status = FeeStatus::NotApplicable;
    }
    if state.is_terminal() {
        attempt.reconciled_at = Some(now);
    }
}

pub async fn apply_buy(
    store: &Store,
    id: i64,
    fill: &Fill,
    now: NaiveDateTime,
) -> Result<Applied, LaneError> {
    let mut tx = store.pool().begin().await?;
    let preview = find_attempt(&mut tx, id, false).await?;
    let mut lot = lock_lot(&mut tx, preview.live_signal_id, "DRA buy lot not found").await?;
    let loaded = lock_same(&mut tx, &preview).await?;
    if loaded.side != Side::Buy {
        return Err(LaneError::state("DRA execution attempt is not BUY"));
    }
    check_identity(&loaded, fill)?;
    require_dra_row(&lot)?;
    // A cumulative BUY receipt cannot resurrect inventory already reserved or sold.
    if lot.exit_time.is_some() || !lot_attempts(&mut tx, lot.id, Side::Sell).await?.is_empty() {
        return Err(LaneError::state("DRA_BUY_RECEIPT_AFTER_SELL_OR_CLOSE"));
    }
    let gross = non_negative(&fill.cumulative_gross, "cumulativeGrossQuantity")?;
    let quote = gross_quote(fill, &gross)?;
    let fee = match &fill.fee_usdt {
        Some(value) => non_negative(value, "feeUsdt")?,
        None => Dec::zero(),
    };
    let net = non_negative(&fill.net_quantity, "netQuantity")?;
    let delta = gross.sub(&loaded.applied_fill_quantity);
    if delta.is_negative() {
        return Err(LaneError::argument(
            "provider cumulative buy fill moved backwards",
        ));
    }
    let fee_delta = fee.sub(&loaded.applied_fee_usdt);
    let state = state_from_provider(Side::Buy, &fill.provider_state, &gross, &Dec::zero())?;

    let mut attempt = loaded.clone();
    record_receipt(&mut attempt, fill, &gross, &quote, &fee);
    attempt.remaining_lot_quantity = Some(net.clone());
    finish(&mut attempt, state, &gross, now);
    save_attempt(&mut tx, &loaded, &mut attempt, now).await?;

    let filled = matches!(state, State::ReconciledFilled | State::ReconciledPartial);
    if filled && net.is_positive() {
        let average = positive(fill.average_price.as_ref(), "averagePrice")?;
        let entry = effective_buy_entry_price(
            &average,
            &gross,
            &net,
            Some(&fee),
            fill.fee_currency.as_deref(),
        )?;
        lot.suggested_tp = Some(required_exit_price(&entry));
        lot.entry_price = Some(entry);
        lot.actual_entry_price = Some(average);
        lot.traded_qty = Some(position_quantity(&net)?);
        lot.oco_qty = lot.traded_qty.clone();
        lot.auto_traded = Some(true);
        lot.exchange_order_id = Some(format!("OKX:{}", fill.provider_order_id));
        lot.filter_reason = Some(format!(
            "{DRA_V1_POSITION_PREFIX}OPEN:CL={}:ORDER={}",
            attempt.client_order_id, fill.provider_order_id
        ));
    } else if state == State::Rejected {
        lot.exit_time = Some(now);
        lot.exit_reason = Some("DRA_BUY_REJECTED".into());
        lot.filter_reason = Some(format!(
            "{DRA_V1_POSITION_PREFIX}BUY_REJECTED:CL={}",
            attempt.client_order_id
        ));
    }
    save_lot(&mut tx, &lot).await?;
    tx.commit().await?;
    Ok(Applied {
        state,
        fill_quantity: delta,
        fee_usdt: fee_delta,
        realized_pnl_delta: Dec::zero(),
        remaining_lot_quantity: net,
        fee_status: attempt.fee_status,
    })
}

pub async fn apply_sell(
    store: &Store,
    id: i64,
    fill: &Fill,
    now: NaiveDateTime,
) -> Result<Applied, LaneError> {
    let mut tx = store.pool().begin().await?;
    let preview = find_attempt(&mut tx, id, false).await?;
    let mut lot = lock_lot(&mut tx, preview.live_signal_id, "DRA lot not found").await?;
    let loaded = lock_same(&mut tx, &preview).await?;
    if loaded.side != Side::Sell {
        return Err(LaneError::state("DRA execution attempt is not SELL"));
    }
    require_dra_row(&lot)?;
    check_identity(&loaded, fill)?;
    let filled = non_negative(&fill.cumulative_gross, "cumulativeGrossQuantity")?;
    let quote = gross_quote(fill, &filled)?;
    let fee = match &fill.fee_usdt {
        Some(value) => non_negative(value, "feeUsdt")?,
        None => Dec::zero(),
    };
    let before = if lot.exit_time.is_none() {
        let traded = lot
            .traded_qty
            .as_ref()
            .ok_or_else(|| LaneError::argument("lot.tradedQty"))?;
        non_negative(traded, "lot.tradedQty")?
    } else {
        Dec::zero()
    };
    let delta = reconciliation_delta(
        &Cumulative {
            filled: filled.clone(),
            gross_quote: quote.clone(),
            fee_usdt: fee.clone(),
        },
        &Cumulative {
            filled: loaded.applied_fill_quantity.clone(),
            gross_quote: loaded.applied_gross_quote_amount.clone(),
            fee_usdt: loaded.applied_fee_usdt.clone(),
        },
        &before,
    )?;
    let entry = positive(lot.entry_price.as_ref(), "lot.entryPrice")?;
    let realized = realized_pnl_delta(&delta, &entry)?;
    lot.realized_pnl = Some(
        lot.realized_pnl
            .take()
            .unwrap_or_else(Dec::zero)
            .add(&realized),
    );
    let left = before.sub(&delta.fill_quantity);
    let remaining = if left.is_negative() {
        Dec::zero()
    } else {
        left
    };

    let state = state_from_provider(Side::Sell, &fill.provider_state, &filled, &remaining)?;
    let mut attempt = loaded.clone();
    record_receipt(&mut attempt, fill, &filled, &quote, &fee);
    attempt.remaining_lot_quantity = Some(remaining.clone());
    finish(&mut attempt, state, &filled, now);
    save_attempt(&mut tx, &loaded, &mut attempt, now).await?;

    if state == State::ReconciledFilled {
        // Hibernate hands back the managed instance of this attempt, unrounded.
        let (mut quantity, mut total) = (Dec::zero(), Dec::zero());
        for stored in lot_attempts(&mut tx, lot.id, Side::Sell).await? {
            let one = if stored.id == attempt.id {
                &attempt
            } else {
                &stored
            };
            quantity = quantity.add(&one.applied_fill_quantity);
            total = total.add(&one.applied_gross_quote_amount);
        }
        lot.exit_price = Some(weighted_exit_price(&total, &quantity)?);
        if lot.exit_time.is_none() {
            lot.exit_time = Some(now);
            lot.exit_reason = Some("DRA_AUTO_NET_PROFIT".into());
            lot.filter_reason = Some(format!(
                "{DRA_V1_POSITION_PREFIX}CLOSED:CL={}:ORDER={}",
                attempt.client_order_id, fill.provider_order_id
            ));
        }
    } else if delta.fill_quantity.is_positive() {
        lot.traded_qty = Some(remaining.clone());
        lot.oco_qty = Some(remaining.clone());
        lot.filter_reason = Some(format!(
            "{DRA_V1_POSITION_PREFIX}OPEN_PARTIAL:CL={}:ORDER={}",
            attempt.client_order_id, fill.provider_order_id
        ));
    }
    save_lot(&mut tx, &lot).await?;
    tx.commit().await?;
    Ok(Applied {
        state,
        fill_quantity: delta.fill_quantity,
        fee_usdt: delta.fee_usdt,
        realized_pnl_delta: realized,
        remaining_lot_quantity: remaining,
        fee_status: attempt.fee_status,
    })
}

fn reconciled_buy(buy: &Attempt) -> bool {
    buy.fee_status == FeeStatus::Reconciled
        && matches!(
            buy.state,
            State::ReconciledFilled | State::ReconciledPartial
        )
}

fn require_reconciled_buy(buy: &Attempt, lot: &Lot) -> Result<Dec, LaneError> {
    let owned = buy.side == Side::Buy
        && buy.strategy_contract == POLICY_MODE
        && buy.live_signal_id == lot.id
        && buy.provider_order_id.as_ref().is_some_and(|id| {
            lot.exchange_order_id.as_deref() == Some(format!("OKX:{id}").as_str())
        })
        && reconciled_buy(buy);
    if !owned {
        return Err(LaneError::state("DRA_BUY_OWNERSHIP_UNPROVEN"));
    }
    positive(buy.net_fill_quantity.as_ref(), "buy.netFillQuantity")
}

async fn require_receipt_owned_quantity(
    db: &mut MySqlConnection,
    lot: &Lot,
    requested: &Dec,
) -> Result<(), LaneError> {
    let buys = lot_attempts(db, lot.id, Side::Buy).await?;
    let [buy] = buys.as_slice() else {
        return Err(LaneError::state(
            "DRA_SELL_BUY_RECEIPT_MISSING_OR_AMBIGUOUS",
        ));
    };
    let net = require_reconciled_buy(buy, lot)?;
    let mut sold = Vec::new();
    for sell in lot_attempts(db, lot.id, Side::Sell).await? {
        if sell.strategy_contract != POLICY_MODE || sell.outstanding() {
            return Err(LaneError::state("DRA_SELL_OWNERSHIP_UNRESOLVED"));
        }
        sold.push(sell.applied_fill_quantity);
    }
    lifecycle::check_owned_sell_quantity(&net, &sold, requested).map_err(|e| LaneError::state(e.0))
}

/// An open lot whose stored quantity was rounded above what its buy delivered.
pub async fn find_quantity_correction(store: &Store) -> Result<Option<Attempt>, LaneError> {
    let mut tx = store.pool().begin().await?;
    let lots = sqlx::query(&select_lot(
        "WHERE strategy_id = ? AND auto_traded = 1 AND exit_time IS NULL",
    ))
    .bind(LEDGER_STRATEGY_ID)
    .fetch_all(&mut *tx)
    .await?;
    for row in &lots {
        let lot = lot_row(row)?;
        require_dra_row(&lot)?;
        let mut buys = lot_attempts(&mut tx, lot.id, Side::Buy).await?;
        if buys.len() != 1 || !lot_attempts(&mut tx, lot.id, Side::Sell).await?.is_empty() {
            continue;
        }
        let buy = buys.remove(0);
        let (true, Some(net), Some(traded)) = (
            reconciled_buy(&buy),
            &buy.net_fill_quantity,
            &lot.traded_qty,
        ) else {
            continue;
        };
        if traded.compare(&position_quantity(net)?).is_gt() {
            return Ok(Some(buy));
        }
    }
    Ok(None)
}

#[derive(Debug)]
pub struct Correction {
    pub lot_id: i64,
    pub previous: Dec,
    pub tradable: Dec,
    pub provider_net: Dec,
    pub dust: Dec,
}

fn same(a: Option<&Dec>, b: Option<&Dec>) -> bool {
    matches!((a, b), (Some(a), Some(b)) if a == b)
}

/// Repairs only the database rounding of a quantity, against a fresh matching receipt.
pub async fn correct_open_buy_quantity(
    store: &Store,
    id: i64,
    fresh: &Fill,
) -> Result<Option<Correction>, LaneError> {
    let mut tx = store.pool().begin().await?;
    let preview = find_attempt(&mut tx, id, false).await?;
    let mut lot = owned_open_lot(&mut tx, preview.live_signal_id).await?;
    let buy = lock_same(&mut tx, &preview).await?;
    let net = require_reconciled_buy(&buy, &lot)?;
    if !lot_attempts(&mut tx, lot.id, Side::Sell).await?.is_empty() {
        return Err(LaneError::state("DRA_QUANTITY_REPAIR_SELL_EXISTS"));
    }
    let fresh_state = state_from_provider(
        Side::Buy,
        &fresh.provider_state,
        &fresh.cumulative_gross,
        &Dec::zero(),
    )?;
    let matches = fresh_state == buy.state
        && buy.provider_order_id.as_deref() == Some(fresh.provider_order_id.as_str())
        && buy.fee_currency == fresh.fee_currency
        && same(
            buy.gross_fill_quantity.as_ref(),
            Some(&fresh.cumulative_gross),
        )
        && same(buy.net_fill_quantity.as_ref(), Some(&fresh.net_quantity))
        && same(buy.average_price.as_ref(), fresh.average_price.as_ref())
        && same(buy.signed_fee_amount.as_ref(), fresh.signed_fee.as_ref())
        && same(buy.fee_usdt.as_ref(), fresh.fee_usdt.as_ref());
    if !matches {
        return Err(LaneError::state("DRA_QUANTITY_REPAIR_RECEIPT_MISMATCH"));
    }
    let before = lot.traded_qty.clone().unwrap_or_else(Dec::zero);
    let not_rounding = || LaneError::state("DRA_QUANTITY_REPAIR_NOT_ROUNDING_ONLY");
    let oco = lot.oco_qty.clone().ok_or_else(not_rounding)?;
    let Some(safe) = rounding_correction(&before, &oco, &net).map_err(|_| not_rounding())? else {
        return Ok(None);
    };
    lot.traded_qty = Some(safe.clone());
    lot.oco_qty = Some(safe.clone());
    save_lot(&mut tx, &lot).await?;
    tx.commit().await?;
    Ok(Some(Correction {
        lot_id: lot.id,
        previous: before,
        dust: net.sub(&safe),
        tradable: safe,
        provider_net: net,
    }))
}
