//! Writes and reads the DRA JSON exactly as the Java `ObjectMapper` does. The state text
//! is persisted and hashed, so property order, number text and time format are fixed.

use super::{
    ClosePoint, DailyEmaPoint, Event, EventType, Lot, Signal, State, StepResult,
    ENTRY_COOLDOWN_DAYS,
};
use crate::dec::Dec;
use crate::time::{java_json, parse, NaiveDateTime, TimeDelta};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

struct Object(String);

impl Object {
    fn new() -> Self {
        Self(String::from("{"))
    }

    fn raw(mut self, name: &str, value: &str) -> Self {
        if self.0.len() > 1 {
            self.0.push(',');
        }
        self.0.push('"');
        self.0.push_str(name);
        self.0.push_str("\":");
        self.0.push_str(value);
        self
    }

    fn text(self, name: &str, value: &str) -> Self {
        let quoted = Value::from(value).to_string();
        self.raw(name, &quoted)
    }

    fn number(self, name: &str, value: &Dec) -> Self {
        self.raw(name, &value.to_string())
    }

    fn optional_number(self, name: &str, value: Option<&Dec>) -> Self {
        match value {
            Some(value) => self.number(name, value),
            None => self.raw(name, "null"),
        }
    }

    fn integer(self, name: &str, value: i32) -> Self {
        self.raw(name, &value.to_string())
    }

    fn flag(self, name: &str, value: bool) -> Self {
        self.raw(name, if value { "true" } else { "false" })
    }

    fn time(self, name: &str, value: NaiveDateTime) -> Self {
        self.text(name, &java_json(value))
    }

    fn optional_time(self, name: &str, value: Option<NaiveDateTime>) -> Self {
        match value {
            Some(value) => self.time(name, value),
            None => self.raw(name, "null"),
        }
    }

    fn end(mut self) -> String {
        self.0.push('}');
        self.0
    }
}

fn array<T>(items: &[T], write: impl Fn(&T) -> String) -> String {
    format!(
        "[{}]",
        items.iter().map(write).collect::<Vec<_>>().join(",")
    )
}

fn lot_json(lot: &Lot) -> String {
    Object::new()
        .text("lotId", &lot.lot_id)
        .time("signalBarOpenTime", lot.signal_bar_open_time)
        .time("buyFillBarOpenTime", lot.buy_fill_bar_open_time)
        .number("grossBuyNotionalUsdt", &lot.gross_buy_notional_usdt)
        .number("buyFillPrice", &lot.buy_fill_price)
        .number("quantity", &lot.quantity)
        .text("entryReason", &lot.entry_reason)
        .optional_time("exitQueuedAtBarOpenTime", lot.exit_queued_at_bar_open_time)
        .end()
}

pub fn state_json(state: &State) -> String {
    let closes = array(&state.close_history, |point| {
        Object::new()
            .time("openTime", point.open_time)
            .number("closePrice", &point.close_price)
            .end()
    });
    let emas = array(&state.daily_ema_history, |point| {
        Object::new()
            .time("closeBarOpenTime", point.close_bar_open_time)
            .number("ema20", &point.ema20)
            .end()
    });
    Object::new()
        .text("schemaVersion", &state.schema_version)
        .optional_time(
            "lastProcessedBarOpenTime",
            state.last_processed_bar_open_time,
        )
        .raw("closeHistory", &closes)
        .raw("dailyEmaHistory", &emas)
        .optional_number("dailyEma20", state.daily_ema20.as_ref())
        .optional_time("armedAt", state.armed_at)
        .optional_time("armExpiresAt", state.arm_expires_at)
        .optional_time(
            "lastEntrySignalBarOpenTime",
            state.last_entry_signal_bar_open_time,
        )
        .optional_time(
            "pendingSignalBarOpenTime",
            state.pending_signal_bar_open_time,
        )
        .number("pendingBuyNotionalUsdt", &state.pending_buy_notional_usdt)
        .text("pendingReason", &state.pending_reason)
        .raw("openLots", &array(&state.open_lots, lot_json))
        .number("totalBuyNotionalUsdt", &state.total_buy_notional_usdt)
        .number("totalSellProceedsUsdt", &state.total_sell_proceeds_usdt)
        .number("realizedPnlUsdt", &state.realized_pnl_usdt)
        .number("totalFeesUsdt", &state.total_fees_usdt)
        .number("openCostUsdt", &state.open_cost_usdt)
        .number("inventoryQty", &state.inventory_qty)
        .number("inventoryValueUsdt", &state.inventory_value_usdt)
        .number("unrealizedPnlUsdt", &state.unrealized_pnl_usdt)
        .number("totalPnlUsdt", &state.total_pnl_usdt)
        .integer("buyFillCount", state.buy_fill_count)
        .integer("sellFillCount", state.sell_fill_count)
        .integer("winningExitCount", state.winning_exit_count)
        .integer("deferredExitCount", state.deferred_exit_count)
        .integer("queuedEntryCount", state.queued_entry_count)
        .integer("blockedEntryCount", state.blocked_entry_count)
        .integer("armCount", state.arm_count)
        .integer("expiredArmCount", state.expired_arm_count)
        .number("maxOpenCostUsdt", &state.max_open_cost_usdt)
        .number("maxOpenCapitalLossPct", &state.max_open_capital_loss_pct)
        .number("peakVirtualEquityUsdt", &state.peak_virtual_equity_usdt)
        .number("maxVirtualDrawdownPct", &state.max_virtual_drawdown_pct)
        .end()
}

/// Lower-case hex SHA-256 of the canonical state text.
pub fn state_sha256(canonical_json: &str) -> String {
    Sha256::digest(canonical_json.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub fn signal_json(signal: &Signal) -> String {
    Object::new()
        .flag("ready", signal.ready)
        .flag("dailyDecision", signal.daily_decision)
        .number("momentum24h", &signal.momentum24h)
        .optional_number("dailyEma20", signal.daily_ema20.as_ref())
        .optional_number(
            "dailyEma20FiveDaysAgo",
            signal.daily_ema20_five_days_ago.as_ref(),
        )
        .flag("closeAboveEma", signal.close_above_ema)
        .flag("emaRisingFiveDays", signal.ema_rising_five_days)
        .flag("momentumPositive", signal.momentum_positive)
        .flag("dailyReversalConfirmed", signal.daily_reversal_confirmed)
        .flag("entryEligible", signal.entry_eligible)
        .optional_time("armedAt", signal.armed_at)
        .optional_time("armExpiresAt", signal.arm_expires_at)
        .text("reason", &signal.reason)
        .end()
}

pub fn events_json(events: &[Event]) -> String {
    array(events, |event| {
        Object::new()
            .text("eventType", event.event_type.name())
            .time("eventBarOpenTime", event.event_bar_open_time)
            .time("signalBarOpenTime", event.signal_bar_open_time)
            .text("lotId", &event.lot_id)
            .number("notionalUsdt", &event.notional_usdt)
            .number("fillPrice", &event.fill_price)
            .number("fillQty", &event.fill_qty)
            .number("feeUsdt", &event.fee_usdt)
            .number("netPnlUsdt", &event.net_pnl_usdt)
            .number("netReturn", &event.net_return)
            .text("reason", &event.reason)
            .end()
    })
}

/// A persisted state that cannot be restored. Nothing may be defaulted: a guessed value
/// would change how much is bought or sold.
#[derive(Debug, PartialEq, Eq)]
pub struct RestoreError(pub String);

impl std::fmt::Display for RestoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "cannot restore DRA state: {}", self.0)
    }
}

impl std::error::Error for RestoreError {}

struct Fields<'a>(&'a Map<String, Value>);

impl<'a> Fields<'a> {
    fn of(value: &'a Value) -> Result<Self, RestoreError> {
        value
            .as_object()
            .map(Fields)
            .ok_or_else(|| RestoreError("expected an object".into()))
    }

    fn get(&self, name: &str) -> Result<&'a Value, RestoreError> {
        self.0
            .get(name)
            .ok_or_else(|| RestoreError(format!("missing {name}")))
    }

    fn bad(name: &str) -> RestoreError {
        RestoreError(format!("invalid {name}"))
    }

    fn text(&self, name: &str) -> Result<String, RestoreError> {
        self.get(name)?
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| Self::bad(name))
    }

    fn integer(&self, name: &str) -> Result<i32, RestoreError> {
        self.get(name)?
            .as_i64()
            .and_then(|value| i32::try_from(value).ok())
            .ok_or_else(|| Self::bad(name))
    }

    fn optional_number(&self, name: &str) -> Result<Option<Dec>, RestoreError> {
        match self.get(name)? {
            Value::Null => Ok(None),
            Value::Number(number) => Dec::parse(&number.to_string())
                .map(Some)
                .ok_or_else(|| Self::bad(name)),
            _ => Err(Self::bad(name)),
        }
    }

    fn number(&self, name: &str) -> Result<Dec, RestoreError> {
        self.optional_number(name)?.ok_or_else(|| Self::bad(name))
    }

    fn optional_time(&self, name: &str) -> Result<Option<NaiveDateTime>, RestoreError> {
        match self.get(name)? {
            Value::Null => Ok(None),
            Value::String(text) => parse(text).map(Some).ok_or_else(|| Self::bad(name)),
            _ => Err(Self::bad(name)),
        }
    }

    fn time(&self, name: &str) -> Result<NaiveDateTime, RestoreError> {
        self.optional_time(name)?.ok_or_else(|| Self::bad(name))
    }

    fn list<T>(
        &self,
        name: &str,
        read: impl Fn(Fields<'a>) -> Result<T, RestoreError>,
    ) -> Result<Vec<T>, RestoreError> {
        self.get(name)?
            .as_array()
            .ok_or_else(|| Self::bad(name))?
            .iter()
            .map(|item| read(Fields::of(item)?))
            .collect()
    }
}

pub fn from_json(text: &str) -> Result<State, RestoreError> {
    let value: Value =
        serde_json::from_str(text).map_err(|error| RestoreError(error.to_string()))?;
    let f = Fields::of(&value)?;
    Ok(State {
        schema_version: f.text("schemaVersion")?,
        last_processed_bar_open_time: f.optional_time("lastProcessedBarOpenTime")?,
        close_history: f.list("closeHistory", |p| {
            Ok(ClosePoint {
                open_time: p.time("openTime")?,
                close_price: p.number("closePrice")?,
            })
        })?,
        daily_ema_history: f.list("dailyEmaHistory", |p| {
            Ok(DailyEmaPoint {
                close_bar_open_time: p.time("closeBarOpenTime")?,
                ema20: p.number("ema20")?,
            })
        })?,
        daily_ema20: f.optional_number("dailyEma20")?,
        armed_at: f.optional_time("armedAt")?,
        arm_expires_at: f.optional_time("armExpiresAt")?,
        last_entry_signal_bar_open_time: f.optional_time("lastEntrySignalBarOpenTime")?,
        pending_signal_bar_open_time: f.optional_time("pendingSignalBarOpenTime")?,
        pending_buy_notional_usdt: f.number("pendingBuyNotionalUsdt")?,
        pending_reason: f.text("pendingReason")?,
        open_lots: f.list("openLots", |l| {
            Ok(Lot {
                lot_id: l.text("lotId")?,
                signal_bar_open_time: l.time("signalBarOpenTime")?,
                buy_fill_bar_open_time: l.time("buyFillBarOpenTime")?,
                gross_buy_notional_usdt: l.number("grossBuyNotionalUsdt")?,
                buy_fill_price: l.number("buyFillPrice")?,
                quantity: l.number("quantity")?,
                entry_reason: l.text("entryReason")?,
                exit_queued_at_bar_open_time: l.optional_time("exitQueuedAtBarOpenTime")?,
            })
        })?,
        total_buy_notional_usdt: f.number("totalBuyNotionalUsdt")?,
        total_sell_proceeds_usdt: f.number("totalSellProceedsUsdt")?,
        realized_pnl_usdt: f.number("realizedPnlUsdt")?,
        total_fees_usdt: f.number("totalFeesUsdt")?,
        open_cost_usdt: f.number("openCostUsdt")?,
        inventory_qty: f.number("inventoryQty")?,
        inventory_value_usdt: f.number("inventoryValueUsdt")?,
        unrealized_pnl_usdt: f.number("unrealizedPnlUsdt")?,
        total_pnl_usdt: f.number("totalPnlUsdt")?,
        buy_fill_count: f.integer("buyFillCount")?,
        sell_fill_count: f.integer("sellFillCount")?,
        winning_exit_count: f.integer("winningExitCount")?,
        deferred_exit_count: f.integer("deferredExitCount")?,
        queued_entry_count: f.integer("queuedEntryCount")?,
        blocked_entry_count: f.integer("blockedEntryCount")?,
        arm_count: f.integer("armCount")?,
        expired_arm_count: f.integer("expiredArmCount")?,
        max_open_cost_usdt: f.number("maxOpenCostUsdt")?,
        max_open_capital_loss_pct: f.number("maxOpenCapitalLossPct")?,
        peak_virtual_equity_usdt: f.number("peakVirtualEquityUsdt")?,
        max_virtual_drawdown_pct: f.number("maxVirtualDrawdownPct")?,
    })
}

/// Why the evaluated bar did or did not queue an entry (`DRA_ENTRY_DECISION_V1`). It
/// describes the bar; it is not permission to submit an order.
pub fn entry_stage(
    step: &StepResult,
    bar_open: NaiveDateTime,
    bootstrap: bool,
    catch_up: bool,
) -> &'static str {
    let has = |kind| step.events.iter().any(|event| event.event_type == kind);
    let cooldown_until = step
        .state
        .last_entry_signal_bar_open_time
        .map(|last| last + TimeDelta::days(ENTRY_COOLDOWN_DAYS));
    if bootstrap {
        "BOOTSTRAP_NO_LIVE_EXECUTION"
    } else if catch_up {
        "CATCH_UP_NO_LIVE_EXECUTION"
    } else if has(EventType::VirtualEntryQueued) {
        "QUEUED_AWAITING_LIVE_GATES"
    } else if has(EventType::VirtualEntryBlocked) {
        "VIRTUAL_REFERENCE_CAPACITY_BLOCKED"
    } else if !step.signal.ready {
        "INDICATORS_NOT_READY"
    } else if !step.signal.daily_decision {
        "WAITING_FOR_UTC_DAILY_CLOSE"
    } else if !step.signal.daily_reversal_confirmed {
        "DAILY_CONDITIONS_NOT_MET"
    } else if cooldown_until.is_some_and(|until| bar_open < until) {
        "VIRTUAL_SIGNAL_COOLDOWN"
    } else if step.state.armed_at == Some(bar_open) {
        "REARMED_WAITING_FOR_LATER_DAILY_CLOSE"
    } else {
        "NO_QUEUED_ENTRY"
    }
}
