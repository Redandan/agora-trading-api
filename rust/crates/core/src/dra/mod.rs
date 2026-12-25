//! BTC Daily Reversal Accumulation V1: the pure engine (`BtcDraShadowEngine`), the
//! bootstrap entry replayer and the policy constants. No I/O and no clock.

mod json;

pub use json::{
    entry_stage, events_json, from_json, signal_json, state_json, state_sha256, RestoreError,
};

use crate::dec::{Dec, Rounding};
use crate::time::{java_local, NaiveDateTime, TimeDelta};
use chrono::Timelike;

pub const STATE_SCHEMA_VERSION: &str = "BTC_DRA_RUNTIME_STATE_V1";
pub const SYMBOL: &str = "BTCUSDT";
pub const INTERVAL: &str = "1h";
pub const SOURCE: &str = "okx";
pub const EMA_SLOPE_LOOKBACK_DAYS: usize = 5;
pub const MOMENTUM_LOOKBACK_HOURS: usize = 24;
pub const ENTRY_COOLDOWN_DAYS: i64 = 7;
pub const ARM_EXPIRY_DAYS: i64 = 30;
pub const REQUIRED_CLOSE_POINTS: usize = MOMENTUM_LOOKBACK_HOURS + 1;
pub const REQUIRED_DAILY_EMA_POINTS: usize = EMA_SLOPE_LOOKBACK_DAYS + 1;
pub const BOOTSTRAP_HISTORY_HOURS: usize = 24 * 90;
pub const MAX_CATCH_UP_BARS: usize = 24 * 30;

const DAILY_EMA_PERIOD_DAYS: i64 = 20;
const QUANTITY_SCALE: i64 = 12;
const MONEY_SCALE: i64 = 8;
const RETURN_SCALE: i64 = 8;

pub fn base_notional() -> Dec {
    Dec::lit("30.00")
}
pub fn max_open_cost() -> Dec {
    Dec::lit("250.00")
}
pub fn fee_rate() -> Dec {
    Dec::lit("0.0010")
}
pub fn slippage_rate() -> Dec {
    Dec::lit("0.0005")
}
pub fn net_profit_trigger() -> Dec {
    Dec::lit("0.0500")
}
pub fn min_realized_net_profit() -> Dec {
    Dec::lit("0.0100")
}
/// Trailing exit: sell once the price is this far under its peak since the buy.
pub fn trailing_fall() -> Dec {
    Dec::lit("0.10")
}
/// Trailing exit: also sell once the net return is back down to this, so that the order
/// still clears [`min_realized_net_profit`].
pub fn trailing_exit_net() -> Dec {
    Dec::lit("0.0200")
}

#[derive(Clone, Debug)]
pub struct Bar {
    pub symbol: String,
    pub interval: String,
    pub source: String,
    pub open_time: NaiveDateTime,
    pub close_time: NaiveDateTime,
    pub open: Dec,
    pub close: Dec,
}

#[derive(Clone, Debug)]
pub struct ClosePoint {
    pub open_time: NaiveDateTime,
    pub close_price: Dec,
}

#[derive(Clone, Debug)]
pub struct DailyEmaPoint {
    pub close_bar_open_time: NaiveDateTime,
    pub ema20: Dec,
}

#[derive(Clone, Debug)]
pub struct Lot {
    pub lot_id: String,
    pub signal_bar_open_time: NaiveDateTime,
    pub buy_fill_bar_open_time: NaiveDateTime,
    pub gross_buy_notional_usdt: Dec,
    pub buy_fill_price: Dec,
    pub quantity: Dec,
    pub entry_reason: String,
    pub exit_queued_at_bar_open_time: Option<NaiveDateTime>,
}

/// Field order is the serialization order, which the state hash depends on.
#[derive(Clone, Debug)]
pub struct State {
    pub schema_version: String,
    pub last_processed_bar_open_time: Option<NaiveDateTime>,
    pub close_history: Vec<ClosePoint>,
    pub daily_ema_history: Vec<DailyEmaPoint>,
    pub daily_ema20: Option<Dec>,
    pub armed_at: Option<NaiveDateTime>,
    pub arm_expires_at: Option<NaiveDateTime>,
    pub last_entry_signal_bar_open_time: Option<NaiveDateTime>,
    pub pending_signal_bar_open_time: Option<NaiveDateTime>,
    pub pending_buy_notional_usdt: Dec,
    pub pending_reason: String,
    pub open_lots: Vec<Lot>,
    pub total_buy_notional_usdt: Dec,
    pub total_sell_proceeds_usdt: Dec,
    pub realized_pnl_usdt: Dec,
    pub total_fees_usdt: Dec,
    pub open_cost_usdt: Dec,
    pub inventory_qty: Dec,
    pub inventory_value_usdt: Dec,
    pub unrealized_pnl_usdt: Dec,
    pub total_pnl_usdt: Dec,
    pub buy_fill_count: i32,
    pub sell_fill_count: i32,
    pub winning_exit_count: i32,
    pub deferred_exit_count: i32,
    pub queued_entry_count: i32,
    pub blocked_entry_count: i32,
    pub arm_count: i32,
    pub expired_arm_count: i32,
    pub max_open_cost_usdt: Dec,
    pub max_open_capital_loss_pct: Dec,
    pub peak_virtual_equity_usdt: Dec,
    pub max_virtual_drawdown_pct: Dec,
}

#[derive(Clone, Debug)]
pub struct Signal {
    pub ready: bool,
    pub daily_decision: bool,
    pub momentum24h: Dec,
    pub daily_ema20: Option<Dec>,
    pub daily_ema20_five_days_ago: Option<Dec>,
    pub close_above_ema: bool,
    pub ema_rising_five_days: bool,
    pub momentum_positive: bool,
    pub daily_reversal_confirmed: bool,
    pub entry_eligible: bool,
    pub armed_at: Option<NaiveDateTime>,
    pub arm_expires_at: Option<NaiveDateTime>,
    pub reason: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventType {
    VirtualExitDeferred,
    VirtualSellFill,
    VirtualBuyFill,
    VirtualExitQueued,
    ArmExpired,
    VirtualEntryBlocked,
    VirtualEntryQueued,
    Armed,
}

impl EventType {
    pub fn name(self) -> &'static str {
        match self {
            Self::VirtualExitDeferred => "VIRTUAL_EXIT_DEFERRED",
            Self::VirtualSellFill => "VIRTUAL_SELL_FILL",
            Self::VirtualBuyFill => "VIRTUAL_BUY_FILL",
            Self::VirtualExitQueued => "VIRTUAL_EXIT_QUEUED",
            Self::ArmExpired => "DRA_ARM_EXPIRED",
            Self::VirtualEntryBlocked => "VIRTUAL_ENTRY_BLOCKED",
            Self::VirtualEntryQueued => "VIRTUAL_ENTRY_QUEUED",
            Self::Armed => "DRA_ARMED",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Event {
    pub event_type: EventType,
    pub event_bar_open_time: NaiveDateTime,
    pub signal_bar_open_time: NaiveDateTime,
    pub lot_id: String,
    pub notional_usdt: Dec,
    pub fill_price: Dec,
    pub fill_qty: Dec,
    pub fee_usdt: Dec,
    pub net_pnl_usdt: Dec,
    pub net_return: Dec,
    pub reason: String,
}

impl Event {
    /// An event that carries no amounts.
    fn lifecycle(
        event_type: EventType,
        bar: NaiveDateTime,
        signal: NaiveDateTime,
        reason: &str,
    ) -> Self {
        Self {
            event_type,
            event_bar_open_time: bar,
            signal_bar_open_time: signal,
            lot_id: String::new(),
            notional_usdt: Dec::zero(),
            fill_price: Dec::zero(),
            fill_qty: Dec::zero(),
            fee_usdt: Dec::zero(),
            net_pnl_usdt: Dec::zero(),
            net_return: Dec::zero(),
            reason: reason.to_string(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct StepResult {
    pub state: State,
    pub signal: Signal,
    pub events: Vec<Event>,
}

/// The input or persisted state cannot be trusted. The code is the Java exception message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DataQuality(pub &'static str);

impl std::fmt::Display for DataQuality {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for DataQuality {}

pub fn initial_state() -> State {
    let zero = Dec::zero;
    State {
        schema_version: STATE_SCHEMA_VERSION.to_string(),
        last_processed_bar_open_time: None,
        close_history: Vec::new(),
        daily_ema_history: Vec::new(),
        daily_ema20: None,
        armed_at: None,
        arm_expires_at: None,
        last_entry_signal_bar_open_time: None,
        pending_signal_bar_open_time: None,
        pending_buy_notional_usdt: zero(),
        pending_reason: String::new(),
        open_lots: Vec::new(),
        total_buy_notional_usdt: zero(),
        total_sell_proceeds_usdt: zero(),
        realized_pnl_usdt: zero(),
        total_fees_usdt: zero(),
        open_cost_usdt: zero(),
        inventory_qty: zero(),
        inventory_value_usdt: zero(),
        unrealized_pnl_usdt: zero(),
        total_pnl_usdt: zero(),
        buy_fill_count: 0,
        sell_fill_count: 0,
        winning_exit_count: 0,
        deferred_exit_count: 0,
        queued_entry_count: 0,
        blocked_entry_count: 0,
        arm_count: 0,
        expired_arm_count: 0,
        max_open_cost_usdt: zero(),
        max_open_capital_loss_pct: zero(),
        peak_virtual_equity_usdt: max_open_cost(),
        max_virtual_drawdown_pct: zero(),
    }
}

/// Advances indicators during bootstrap without creating virtual positions or arming.
pub fn warmup(previous: &State, bar: &Bar) -> Result<StepResult, DataQuality> {
    advance(previous, bar, false)
}

/// Advances one closed hourly bar with virtual trading enabled.
pub fn step(previous: &State, bar: &Bar) -> Result<StepResult, DataQuality> {
    advance(previous, bar, true)
}

fn money(value: &Dec) -> Dec {
    value.set_scale(MONEY_SCALE, Rounding::HalfUp)
}

fn adverse_buy_price(price: &Dec) -> Dec {
    money(&price.mul(&Dec::int(1).add(&slippage_rate())))
}

fn adverse_sell_price(price: &Dec) -> Dec {
    money(&price.mul(&Dec::int(1).sub(&slippage_rate())))
}

fn estimated_net_sell_proceeds(quantity: &Dec, reference_price: &Dec) -> Dec {
    let gross = money(&quantity.mul(&adverse_sell_price(reference_price)));
    money(&gross.sub(&money(&gross.mul(&fee_rate()))))
}

fn ratio(numerator: &Dec, denominator: &Dec) -> Dec {
    numerator
        .div(denominator, RETURN_SCALE, Rounding::HalfUp)
        .expect("denominator checked by the caller")
}

fn return_on_cost(value: &Dec, cost: &Dec) -> Dec {
    if cost.is_positive() {
        ratio(&value.sub(cost), cost)
    } else {
        Dec::zero()
    }
}

fn lot_id(signal_bar_open_time: NaiveDateTime) -> String {
    format!("DRA-V1-{}", java_local(signal_bar_open_time))
}

fn advance(state: &State, bar: &Bar, trading: bool) -> Result<StepResult, DataQuality> {
    validate(state, bar)?;

    let mut events = Vec::new();
    let mut lots: Vec<Lot> = Vec::new();
    let mut total_buy_notional = state.total_buy_notional_usdt.clone();
    let mut total_sell_proceeds = state.total_sell_proceeds_usdt.clone();
    let mut realized_pnl = state.realized_pnl_usdt.clone();
    let mut total_fees = state.total_fees_usdt.clone();
    let mut buy_fill_count = state.buy_fill_count;
    let mut sell_fill_count = state.sell_fill_count;
    let mut winning_exit_count = state.winning_exit_count;
    let mut deferred_exit_count = state.deferred_exit_count;

    // 1. Exits queued on the previous close fill at this open.
    for lot in &state.open_lots {
        if !trading || lot.exit_queued_at_bar_open_time.is_none() {
            lots.push(lot.clone());
            continue;
        }
        let sell_price = adverse_sell_price(&bar.open);
        let gross = money(&lot.quantity.mul(&sell_price));
        let fee = money(&gross.mul(&fee_rate()));
        let net = gross.sub(&fee);
        let pnl = money(&net.sub(&lot.gross_buy_notional_usdt));
        let realized_return = return_on_cost(&net, &lot.gross_buy_notional_usdt);
        let deferred = realized_return.compare(&min_realized_net_profit()).is_lt();
        let event = Event {
            event_type: if deferred {
                EventType::VirtualExitDeferred
            } else {
                EventType::VirtualSellFill
            },
            event_bar_open_time: bar.open_time,
            signal_bar_open_time: lot.signal_bar_open_time,
            lot_id: lot.lot_id.clone(),
            notional_usdt: if deferred {
                Dec::zero()
            } else {
                lot.gross_buy_notional_usdt.clone()
            },
            fill_price: sell_price,
            fill_qty: lot.quantity.clone(),
            fee_usdt: if deferred { Dec::zero() } else { fee.clone() },
            net_pnl_usdt: pnl.clone(),
            net_return: realized_return,
            reason: if deferred {
                "NEXT_OPEN_BELOW_NET_PROFIT_FLOOR"
            } else {
                "NEXT_1H_OPEN_NET_PROFIT_CONFIRMED"
            }
            .to_string(),
        };
        events.push(event);
        if deferred {
            deferred_exit_count += 1;
            lots.push(Lot {
                exit_queued_at_bar_open_time: None,
                ..lot.clone()
            });
            continue;
        }
        total_sell_proceeds = total_sell_proceeds.add(&net);
        realized_pnl = realized_pnl.add(&pnl);
        total_fees = total_fees.add(&fee);
        sell_fill_count += 1;
        if pnl.is_positive() {
            winning_exit_count += 1;
        }
    }

    // 2. A pending buy fills at this open.
    let mut pending_signal_time = state.pending_signal_bar_open_time;
    let mut pending_notional = state.pending_buy_notional_usdt.clone();
    let mut pending_reason = state.pending_reason.clone();
    if trading && pending_notional.is_positive() {
        let signal_time = pending_signal_time.ok_or(DataQuality("PENDING_BUY_TIME_INVALID"))?;
        let buy_price = adverse_buy_price(&bar.open);
        let buy_fee = money(&pending_notional.mul(&fee_rate()));
        let quantity = pending_notional
            .sub(&buy_fee)
            .div(&buy_price, QUANTITY_SCALE, Rounding::Down)
            .filter(Dec::is_positive)
            .ok_or(DataQuality("BUY_FILL_QUANTITY_NOT_POSITIVE"))?;
        let id = lot_id(signal_time);
        lots.push(Lot {
            lot_id: id.clone(),
            signal_bar_open_time: signal_time,
            buy_fill_bar_open_time: bar.open_time,
            gross_buy_notional_usdt: pending_notional.clone(),
            buy_fill_price: buy_price.clone(),
            quantity: quantity.clone(),
            entry_reason: pending_reason.clone(),
            exit_queued_at_bar_open_time: None,
        });
        total_buy_notional = total_buy_notional.add(&pending_notional);
        total_fees = total_fees.add(&buy_fee);
        buy_fill_count += 1;
        events.push(Event {
            lot_id: id,
            notional_usdt: pending_notional.clone(),
            fill_price: buy_price,
            fill_qty: quantity,
            fee_usdt: buy_fee,
            ..Event::lifecycle(
                EventType::VirtualBuyFill,
                bar.open_time,
                signal_time,
                "NEXT_1H_OPEN",
            )
        });
        pending_signal_time = None;
        pending_notional = Dec::zero();
        pending_reason = String::new();
    }

    // 3. Indicators and the signal of this close.
    let mut close_history = state.close_history.clone();
    close_history.push(ClosePoint {
        open_time: bar.open_time,
        close_price: bar.close.clone(),
    });
    let excess = close_history.len().saturating_sub(REQUIRED_CLOSE_POINTS);
    close_history.drain(..excess);

    let mut ema_history = state.daily_ema_history.clone();
    let mut ema = state.daily_ema20.clone();
    if bar.open_time.hour() == 23 {
        let next = next_daily_ema(ema.as_ref(), &bar.close);
        ema_history.push(DailyEmaPoint {
            close_bar_open_time: bar.open_time,
            ema20: next.clone(),
        });
        let excess = ema_history.len().saturating_sub(REQUIRED_DAILY_EMA_POINTS);
        ema_history.drain(..excess);
        ema = Some(next);
    }
    let mut signal = signal(&close_history, &ema_history, ema.as_ref(), state, bar)?;

    // 4. Queue exits whose net return at this close reaches the trigger.
    if trading {
        for lot in &mut lots {
            if lot.exit_queued_at_bar_open_time.is_some() {
                continue;
            }
            let net = estimated_net_sell_proceeds(&lot.quantity, &bar.close);
            let net_return = return_on_cost(&net, &lot.gross_buy_notional_usdt);
            if net_return.compare(&net_profit_trigger()).is_lt() {
                continue;
            }
            lot.exit_queued_at_bar_open_time = Some(bar.open_time);
            events.push(Event {
                lot_id: lot.lot_id.clone(),
                notional_usdt: lot.gross_buy_notional_usdt.clone(),
                fill_price: adverse_sell_price(&bar.close),
                fill_qty: lot.quantity.clone(),
                net_pnl_usdt: net.sub(&lot.gross_buy_notional_usdt),
                net_return,
                ..Event::lifecycle(
                    EventType::VirtualExitQueued,
                    bar.open_time,
                    lot.signal_bar_open_time,
                    "CLOSE_NET_RETURN_AT_LEAST_5_PERCENT",
                )
            });
        }
    }

    // 5-7. Arm lifecycle: expiry, confirmation, re-arm after cooldown.
    let mut armed_at = if trading { state.armed_at } else { None };
    let mut arm_expires_at = if trading { state.arm_expires_at } else { None };
    let mut last_entry_signal = if trading {
        state.last_entry_signal_bar_open_time
    } else {
        None
    };
    let mut queued_entry_count = state.queued_entry_count;
    let mut blocked_entry_count = state.blocked_entry_count;
    let mut arm_count = state.arm_count;
    let mut expired_arm_count = state.expired_arm_count;

    if let (Some(armed), Some(expires)) = (armed_at, arm_expires_at) {
        if bar.open_time >= expires {
            events.push(Event::lifecycle(
                EventType::ArmExpired,
                bar.open_time,
                armed,
                "NO_DAILY_REVERSAL_CONFIRMATION_WITHIN_30_DAYS",
            ));
            armed_at = None;
            arm_expires_at = None;
            expired_arm_count += 1;
        }
    }

    let confirmation_eligible =
        armed_at.is_some_and(|armed| bar.open_time > armed) && signal.daily_reversal_confirmed;
    if confirmation_eligible {
        let open_cost = lots.iter().fold(Dec::zero(), |sum, lot| {
            sum.add(&lot.gross_buy_notional_usdt)
        });
        let blocked = open_cost
            .add(&base_notional())
            .compare(&max_open_cost())
            .is_gt();
        let (event_type, reason) = if blocked {
            blocked_entry_count += 1;
            (
                EventType::VirtualEntryBlocked,
                "MAX_OPEN_COST_EXCEEDED".to_string(),
            )
        } else {
            pending_signal_time = Some(bar.open_time);
            pending_notional = base_notional();
            pending_reason = signal.reason.clone();
            last_entry_signal = Some(bar.open_time);
            queued_entry_count += 1;
            (EventType::VirtualEntryQueued, signal.reason.clone())
        };
        events.push(Event {
            lot_id: lot_id(bar.open_time),
            notional_usdt: base_notional(),
            ..Event::lifecycle(event_type, bar.open_time, bar.open_time, &reason)
        });
        armed_at = None;
        arm_expires_at = None;
    }

    let cooled_down = last_entry_signal
        .is_none_or(|last| bar.open_time >= last + TimeDelta::days(ENTRY_COOLDOWN_DAYS));
    if trading && armed_at.is_none() && cooled_down {
        armed_at = Some(bar.open_time);
        arm_expires_at = Some(bar.open_time + TimeDelta::days(ARM_EXPIRY_DAYS));
        arm_count += 1;
        events.push(Event::lifecycle(
            EventType::Armed,
            bar.open_time,
            bar.open_time,
            "WAITING_FOR_DAILY_EMA20_REVERSAL_CONFIRMATION",
        ));
    }

    // Metrics of the virtual book at this close.
    let mut open_cost = Dec::zero();
    let mut quantity = Dec::zero();
    let mut value = Dec::zero();
    for lot in &lots {
        open_cost = open_cost.add(&lot.gross_buy_notional_usdt);
        quantity = quantity.add(&lot.quantity);
        value = value.add(&estimated_net_sell_proceeds(&lot.quantity, &bar.close));
    }
    let unrealized = money(&value.sub(&open_cost));
    let open_return = if open_cost.is_positive() {
        ratio(&unrealized, &open_cost)
    } else {
        Dec::zero()
    };
    let open_cost = money(&open_cost);
    let total_pnl = money(&realized_pnl.add(&unrealized));
    let open_loss = if open_return.is_negative() {
        open_return.abs()
    } else {
        Dec::zero()
    };
    let equity = money(&max_open_cost().add(&total_pnl));
    let peak = state.peak_virtual_equity_usdt.max(&equity).clone();
    let drawdown = if peak.is_positive() {
        ratio(&peak.sub(&equity), &peak)
    } else {
        Dec::zero()
    };

    let next = State {
        schema_version: STATE_SCHEMA_VERSION.to_string(),
        last_processed_bar_open_time: Some(bar.open_time),
        close_history,
        daily_ema_history: ema_history,
        daily_ema20: ema,
        armed_at,
        arm_expires_at,
        last_entry_signal_bar_open_time: last_entry_signal,
        pending_signal_bar_open_time: pending_signal_time,
        pending_buy_notional_usdt: pending_notional,
        pending_reason,
        open_lots: lots,
        total_buy_notional_usdt: money(&total_buy_notional),
        total_sell_proceeds_usdt: money(&total_sell_proceeds),
        realized_pnl_usdt: money(&realized_pnl),
        total_fees_usdt: money(&total_fees),
        max_open_cost_usdt: state.max_open_cost_usdt.max(&open_cost).clone(),
        open_cost_usdt: open_cost,
        inventory_qty: quantity.set_scale(QUANTITY_SCALE, Rounding::Down),
        inventory_value_usdt: money(&value),
        unrealized_pnl_usdt: unrealized,
        total_pnl_usdt: total_pnl,
        buy_fill_count,
        sell_fill_count,
        winning_exit_count,
        deferred_exit_count,
        queued_entry_count,
        blocked_entry_count,
        arm_count,
        expired_arm_count,
        max_open_capital_loss_pct: state.max_open_capital_loss_pct.max(&open_loss).clone(),
        peak_virtual_equity_usdt: peak,
        max_virtual_drawdown_pct: state.max_virtual_drawdown_pct.max(&drawdown).clone(),
    };
    signal.entry_eligible = confirmation_eligible;
    Ok(StepResult {
        state: next,
        signal,
        events,
    })
}

fn next_daily_ema(previous: Option<&Dec>, close: &Dec) -> Dec {
    let Some(previous) = previous else {
        return money(close);
    };
    let alpha = Dec::int(2)
        .div(&Dec::int(DAILY_EMA_PERIOD_DAYS + 1), 16, Rounding::HalfUp)
        .expect("non-zero divisor");
    money(
        &close
            .mul(&alpha)
            .add(&previous.mul(&Dec::int(1).sub(&alpha))),
    )
}

fn signal(
    closes: &[ClosePoint],
    ema_history: &[DailyEmaPoint],
    ema: Option<&Dec>,
    state: &State,
    bar: &Bar,
) -> Result<Signal, DataQuality> {
    let daily_decision = bar.open_time.hour() == 23;
    let mut signal = Signal {
        ready: false,
        daily_decision,
        momentum24h: Dec::zero(),
        daily_ema20: ema.cloned(),
        daily_ema20_five_days_ago: None,
        close_above_ema: false,
        ema_rising_five_days: false,
        momentum_positive: false,
        daily_reversal_confirmed: false,
        entry_eligible: state.armed_at.is_some(),
        armed_at: state.armed_at,
        arm_expires_at: state.arm_expires_at,
        reason: "INSUFFICIENT_DAILY_REVERSAL_HISTORY".to_string(),
    };
    let (Some(ema), true, true) = (
        ema,
        closes.len() >= REQUIRED_CLOSE_POINTS,
        ema_history.len() >= REQUIRED_DAILY_EMA_POINTS,
    ) else {
        return Ok(signal);
    };
    let close = &closes[closes.len() - 1].close_price;
    let day_ago = &closes[closes.len() - 1 - MOMENTUM_LOOKBACK_HOURS].close_price;
    let momentum = close
        .sub(day_ago)
        .div(day_ago, RETURN_SCALE, Rounding::HalfUp)
        .ok_or(DataQuality("BAR_PRICE_INVALID"))?;
    let five_days_ago = &ema_history[ema_history.len() - 1 - EMA_SLOPE_LOOKBACK_DAYS].ema20;
    signal.ready = true;
    signal.close_above_ema = close.compare(ema).is_gt();
    signal.ema_rising_five_days = ema.compare(five_days_ago).is_gt();
    signal.momentum_positive = momentum.is_positive();
    signal.daily_reversal_confirmed = daily_decision
        && signal.close_above_ema
        && signal.ema_rising_five_days
        && signal.momentum_positive;
    signal.reason = format!(
        "dailyDecision={daily_decision} momentum24h={} close={} dailyEma20={} dailyEma20FiveDaysAgo={} \
         closeAboveEma={} emaRisingFiveDays={}",
        momentum.to_plain_string(),
        close.to_plain_string(),
        ema.to_plain_string(),
        five_days_ago.to_plain_string(),
        signal.close_above_ema,
        signal.ema_rising_five_days,
    );
    signal.momentum24h = momentum;
    signal.daily_ema20_five_days_ago = Some(five_days_ago.clone());
    Ok(signal)
}

fn validate(state: &State, bar: &Bar) -> Result<(), DataQuality> {
    let fail = |code| Err(DataQuality(code));
    if state.schema_version != STATE_SCHEMA_VERSION {
        return fail("STATE_SCHEMA_VERSION_INVALID");
    }
    if bar.open_time + TimeDelta::hours(1) != bar.close_time {
        return fail("BAR_NOT_EXACT_1H");
    }
    let symbol = bar.symbol.to_uppercase().replace(['-', '/', '_'], "");
    if symbol != SYMBOL
        || !bar.interval.eq_ignore_ascii_case(INTERVAL)
        || !bar.source.eq_ignore_ascii_case(SOURCE)
    {
        return fail("BAR_SCOPE_MISMATCH");
    }
    if !bar.open.is_positive() || !bar.close.is_positive() {
        return fail("BAR_PRICE_INVALID");
    }
    if state
        .last_processed_bar_open_time
        .is_some_and(|last| last + TimeDelta::hours(1) != bar.open_time)
    {
        return fail("HOURLY_BAR_SEQUENCE_GAP");
    }
    if state.close_history.len() > REQUIRED_CLOSE_POINTS
        || state.daily_ema_history.len() > REQUIRED_DAILY_EMA_POINTS
    {
        return fail("STATE_HISTORY_TOO_LARGE");
    }
    if state
        .close_history
        .last()
        .is_some_and(|point| Some(point.open_time) != state.last_processed_bar_open_time)
    {
        return fail("STATE_HISTORY_TIME_MISMATCH");
    }
    if state.armed_at.is_some() != state.arm_expires_at.is_some() {
        return fail("ARM_STATE_INCOMPLETE");
    }
    if state.pending_buy_notional_usdt.is_positive()
        && state
            .pending_signal_bar_open_time
            .is_none_or(|time| time >= bar.open_time)
    {
        return fail("PENDING_BUY_TIME_INVALID");
    }
    Ok(())
}

/// The entry lifecycle observed during bootstrap, without any buy, lot or order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EntryState {
    /// Start and expiry of the current arm.
    pub arm: Option<(NaiveDateTime, NaiveDateTime)>,
    pub last_entry_signal_bar_open_time: Option<NaiveDateTime>,
    pub observed_signal_count: i32,
    pub arm_count: i32,
    pub expired_arm_count: i32,
}

#[derive(Clone, Debug)]
pub struct EntryStep {
    pub state: EntryState,
    pub signal_observed: bool,
    pub arm_created: bool,
    pub arm_expired: bool,
}

/// `BtcDraBootstrapEntryStateReplayer#observe`.
pub fn observe_entry(
    previous: &EntryState,
    bar_open_time: NaiveDateTime,
    confirmed: bool,
) -> EntryStep {
    let mut state = previous.clone();
    let mut step = (false, false, false);
    if state
        .arm
        .is_some_and(|(_, expires)| bar_open_time >= expires)
    {
        state.arm = None;
        state.expired_arm_count += 1;
        step.2 = true;
    }
    if state.arm.is_some_and(|(armed, _)| bar_open_time > armed) && confirmed {
        state.last_entry_signal_bar_open_time = Some(bar_open_time);
        state.arm = None;
        state.observed_signal_count += 1;
        step.0 = true;
    }
    let cooled_down = state
        .last_entry_signal_bar_open_time
        .is_none_or(|last| bar_open_time >= last + TimeDelta::days(ENTRY_COOLDOWN_DAYS));
    if state.arm.is_none() && cooled_down {
        state.arm = Some((
            bar_open_time,
            bar_open_time + TimeDelta::days(ARM_EXPIRY_DAYS),
        ));
        state.arm_count += 1;
        step.1 = true;
    }
    EntryStep {
        state,
        signal_observed: step.0,
        arm_created: step.1,
        arm_expired: step.2,
    }
}

/// Carries the bootstrap entry lifecycle into the first genuine step.
pub fn seed_bootstrap_entry_state(
    state: &State,
    replayed: &EntryState,
) -> Result<State, DataQuality> {
    let invalid = DataQuality("BOOTSTRAP_ENTRY_SEED_STATE_INVALID");
    let last = state.last_processed_bar_open_time.ok_or(invalid)?;
    if state.pending_signal_bar_open_time.is_some()
        || state.pending_buy_notional_usdt.is_positive()
        || !state.open_lots.is_empty()
        || replayed.arm.is_some_and(|(armed, _)| armed > last)
        || replayed
            .last_entry_signal_bar_open_time
            .is_some_and(|time| time > last)
    {
        return Err(invalid);
    }
    Ok(State {
        armed_at: replayed.arm.map(|arm| arm.0),
        arm_expires_at: replayed.arm.map(|arm| arm.1),
        last_entry_signal_bar_open_time: replayed.last_entry_signal_bar_open_time,
        arm_count: replayed.arm_count,
        expired_arm_count: replayed.expired_arm_count,
        ..state.clone()
    })
}
