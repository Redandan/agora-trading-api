//! `BtcDraLiveContractReplayCli`: the current LIVE contract (virtual 250 USDT signal,
//! one 30 USDT lot) replayed on history. The next hourly open stands in for the ticker.

use crate::{money, number, percentile, Result, Window};
use agora_core::dec::{Dec, Rounding};
use agora_core::dra::{self, Bar, Event, EventType, StepResult};
use agora_core::execution::estimated_net_return;
use agora_core::time::{self, NaiveDateTime, TimeDelta};
use chrono::Timelike;
use serde_json::{json, Map, Value};

fn capital() -> Dec {
    Dec::lit("30.00")
}

fn entry_event(step: &StepResult) -> Option<&Event> {
    step.events
        .iter()
        .find(|event| event.event_type == EventType::VirtualEntryQueued)
}

fn buy_quantity(price: &Dec) -> Dec {
    let cash = capital().sub(&money(&capital().mul(&dra::fee_rate())));
    let filled = money(&price.mul(&Dec::int(1).add(&dra::slippage_rate())));
    cash.div(&filled, 8, Rounding::Down)
        .expect("a positive price")
}

fn net_value(quantity: &Dec, price: &Dec) -> Dec {
    let sold = money(&price.mul(&Dec::int(1).sub(&dra::slippage_rate())));
    let gross = money(&quantity.mul(&sold));
    money(&gross.sub(&money(&gross.mul(&dra::fee_rate()))))
}

fn hours(from: NaiveDateTime, to: NaiveDateTime) -> f64 {
    (to - from).num_seconds() as f64 / 3600.0
}

struct Held {
    quantity: Dec,
    effective_entry: Dec,
    bought: NaiveDateTime,
    signal: NaiveDateTime,
}

struct Path {
    peak: Dec,
    drawdown: Dec,
    last: Dec,
    prior_day: f64,
    daily: Vec<f64>,
}

/// `java.util.stream.DoubleStream#sum`: compensated, so the order of additions and the
/// low bits match the recorded Java results.
fn compensated_sum(values: impl Iterator<Item = f64>) -> f64 {
    let (mut high, mut low, mut simple) = (0.0f64, 0.0f64, 0.0f64);
    for value in values {
        let adjusted = value - low;
        let next = high + adjusted;
        low = (next - high) - adjusted;
        high = next;
        simple += value;
    }
    let sum = high - low;
    if sum.is_nan() && simple.is_infinite() {
        simple
    } else {
        sum
    }
}

impl Path {
    fn new() -> Self {
        Self {
            peak: capital(),
            drawdown: Dec::zero(),
            last: capital(),
            prior_day: capital().to_f64(),
            daily: Vec::new(),
        }
    }

    fn observe(&mut self, bar: &Bar, equity: Dec) {
        self.peak = self.peak.max(&equity).clone();
        let fall = self
            .peak
            .sub(&equity)
            .div(&self.peak, 16, Rounding::HalfUp)
            .expect("a positive peak");
        self.drawdown = self.drawdown.max(&fall).clone();
        if bar.open_time.hour() == 23 {
            self.daily.push(equity.to_f64() / self.prior_day - 1.0);
            self.prior_day = equity.to_f64();
        }
        self.last = equity;
    }

    fn report(&self, (start, end): Window) -> Result<Value> {
        let count = self.daily.len() as f64;
        if self.daily.is_empty() {
            return Err("DATA_REJECT: no complete day in window".into());
        }
        let mean = compensated_sum(self.daily.iter().copied()) / count;
        let variance =
            compensated_sum(self.daily.iter().map(|x| (x - mean).powi(2))) / (count - 1.0);
        let downside = compensated_sum(self.daily.iter().map(|x| x.min(0.0).powi(2))) / count;
        let years = (end - start).num_hours() as f64 / (365.25 * 24.0);
        let cagr = (self.last.to_f64() / capital().to_f64()).powf(1.0 / years) - 1.0;
        let annual = |spread: f64| (spread != 0.0).then(|| mean / spread.sqrt() * 365.0f64.sqrt());
        Ok(json!({
            "endingEquityUsdt": number(&self.last),
            "totalPnlUsdt": number(&money(&self.last.sub(&capital()))),
            "maximumDrawdownPct": number(&self.drawdown.mul(&Dec::int(100)).set_scale(6, Rounding::HalfUp)),
            "cagrPct": cagr * 100.0,
            "dailySharpeRf0": annual(variance),
            "dailySortinoTarget0": annual(downside),
            "calmar": (self.drawdown.signum() != 0).then(|| cagr / self.drawdown.to_f64()),
        }))
    }
}

pub fn replay(bars: &[Bar], range: Window) -> Result<Value> {
    let (start, end) = range;
    let history = dra::BOOTSTRAP_HISTORY_HOURS as i64 - 1;
    let warmup_start = start - TimeDelta::hours(history);
    let engine = |error: dra::DataQuality| error.to_string();

    let warmup: Vec<&Bar> = bars
        .iter()
        .filter(|bar| bar.open_time >= warmup_start && bar.open_time < start)
        .collect();
    if warmup.len() as i64 != history {
        return Err("BOOTSTRAP_HISTORY_INCOMPLETE".into());
    }
    let mut state = dra::initial_state();
    let mut entry = dra::EntryState::default();
    for bar in warmup {
        let step = dra::warmup(&state, bar).map_err(engine)?;
        entry =
            dra::observe_entry(&entry, bar.open_time, step.signal.daily_reversal_confirmed).state;
        state = step.state;
    }
    state = dra::seed_bootstrap_entry_state(&state, &entry).map_err(engine)?;

    let trading: Vec<&Bar> = bars
        .iter()
        .filter(|bar| bar.open_time >= start && bar.open_time < end)
        .collect();
    if trading.is_empty() || trading.len() as i64 != (end - start).num_hours() {
        return Err("TRADING_WINDOW_INCOMPLETE".into());
    }

    let mut pending: Option<StepResult> = None;
    let mut pending_bootstrap = false;
    let mut lot: Option<Held> = None;
    let mut cash = capital();
    let mut realized = Dec::zero();
    let passive = buy_quantity(&trading[0].open);
    let (mut strategy, mut hold) = (Path::new(), Path::new());
    let (mut ledger, mut signals) = (Vec::new(), Vec::new());
    let mut ledger_total = Dec::zero();
    let mut holds = Vec::new();
    let [mut buys, mut sells, mut occupied, mut blocked] = [0i64; 4];
    let [mut deferred, mut suppressed, mut cooling, mut queued] = [0i64; 4];

    for (index, bar) in trading.iter().enumerate() {
        if let Some(step) = &pending {
            let candidate = entry_event(step);
            queued += i64::from(candidate.is_some());
            let mut sold = false;
            let mut disposition = "NO_QUEUED_ENTRY";
            if pending_bootstrap {
                suppressed += i64::from(candidate.is_some());
                disposition = "BOOTSTRAP_NO_LIVE_EXECUTION";
            } else {
                let profitable = lot.as_ref().is_some_and(|held| {
                    estimated_net_return(&held.quantity, &held.effective_entry, &bar.open)
                        .compare(&dra::net_profit_trigger())
                        .is_ge()
                });
                if let Some(held) = lot.take_if(|_| profitable) {
                    let proceeds = net_value(&held.quantity, &bar.open);
                    let pnl = money(&proceeds.sub(&capital()));
                    cash = money(&cash.add(&proceeds));
                    realized = money(&realized.add(&pnl));
                    ledger_total = ledger_total.add(&pnl);
                    sells += 1;
                    sold = true;
                    let age = hours(held.bought, bar.open_time);
                    holds.push(age);
                    ledger.push(json!({
                        "status": "CLOSED",
                        "signalBarUtc": time::java_local(held.signal),
                        "entryFillUtc": time::java_local(held.bought),
                        "exitFillUtc": time::java_local(bar.open_time),
                        "quantity": number(&held.quantity),
                        "costUsdt": number(&capital()),
                        "pnlUsdt": number(&pnl),
                        "holdHours": age,
                    }));
                }
                if let Some(event) = candidate {
                    if sold {
                        deferred += 1;
                        disposition = "DEFERRED_EXIT_HANDLING";
                    } else if lot.is_some() {
                        blocked += 1;
                        disposition = "BLOCKED:DRA_SINGLE_LOT_ALREADY_OPEN";
                    } else {
                        if cash.compare(&capital()).is_lt() {
                            return Err("CASH_INVARIANT".into());
                        }
                        let quantity = buy_quantity(&bar.open);
                        lot = Some(Held {
                            effective_entry: capital()
                                .div(&quantity, 8, Rounding::HalfUp)
                                .expect("a positive quantity"),
                            quantity,
                            bought: bar.open_time,
                            signal: event.signal_bar_open_time,
                        });
                        cash = money(&cash.sub(&capital()));
                        buys += 1;
                        disposition = "BUY_PROXY_FILLED";
                    }
                }
            }
            if candidate.is_some() {
                let last = step
                    .state
                    .last_processed_bar_open_time
                    .ok_or("state has no processed bar")?;
                signals.push(json!({
                    "signalBarUtc": time::java_local(last),
                    "evaluationProxyUtc": time::java_local(bar.open_time),
                    "disposition": disposition,
                }));
            }
        }
        occupied += i64::from(lot.is_some());
        let value = lot
            .as_ref()
            .map_or_else(Dec::zero, |held| net_value(&held.quantity, &bar.close));
        let equity = money(&cash.add(&value));
        if cash.is_negative() || buys - sells != i64::from(lot.is_some()) {
            return Err("SINGLE_LOT_LEDGER_INVARIANT".into());
        }
        strategy.observe(bar, equity);
        hold.observe(bar, net_value(&passive, &bar.close));
        let step = dra::step(&state, bar).map_err(engine)?;
        state = step.state.clone();
        pending_bootstrap = index == 0;
        if step.signal.daily_reversal_confirmed
            && !step.signal.entry_eligible
            && state.last_entry_signal_bar_open_time.is_some_and(|last| {
                bar.open_time < last + TimeDelta::days(dra::ENTRY_COOLDOWN_DAYS)
            })
        {
            cooling += 1;
        }
        pending = Some(step);
    }

    let last_close = &trading[trading.len() - 1].close;
    let unrealized = lot.as_ref().map_or_else(Dec::zero, |held| {
        money(&net_value(&held.quantity, last_close).sub(&capital()))
    });
    if let Some(held) = &lot {
        ledger_total = ledger_total.add(&unrealized);
        ledger.push(json!({
            "status": "OPEN_CENSORED_AT_END",
            "signalBarUtc": time::java_local(held.signal),
            "entryFillUtc": time::java_local(held.bought),
            "quantity": number(&held.quantity),
            "costUsdt": number(&capital()),
            "pnlUsdt": number(&unrealized),
            "holdHours": (end - held.bought).num_hours(),
        }));
    }
    if ledger_total.compare(&realized.add(&unrealized)).is_ne()
        || strategy.last.sub(&capital()).compare(&ledger_total).is_ne()
    {
        return Err("PNL_RECONCILIATION_FAILED".into());
    }

    let utilization = Dec::int(occupied)
        .mul(&Dec::int(100))
        .div(&Dec::int(trading.len() as i64), 6, Rounding::HalfUp)
        .expect("trading bars");
    let mut result = Map::new();
    let mut put = |key: &str, value: Value| {
        result.insert(key.to_string(), value);
    };
    put("startUtc", json!(time::java_local(start)));
    put("endExclusiveUtc", json!(time::java_local(end)));
    put("dra", strategy.report(range)?);
    put("btcBuyHold", hold.report(range)?);
    put(
        "cash",
        json!({
            "initialUsdt": number(&capital()),
            "endingUsdt": number(&capital()),
            "totalPnlUsdt": 0,
            "maximumDrawdownPct": 0,
        }),
    );
    put("realizedUsdt", number(&realized));
    put("unrealizedUsdt", number(&unrealized));
    put("buys", json!(buys));
    put("sells", json!(sells));
    put("openLots", json!(buys - sells));
    put("virtualQueuedSignalsEvaluated", json!(queued));
    put("singleLotBlockedSignals", json!(blocked));
    put("exitHandlingDeferredSignals", json!(deferred));
    put("bootstrapSuppressedSignals", json!(suppressed));
    put("confirmedDailyBarsInsideVirtualCooldown", json!(cooling));
    put(
        "terminalQueuedSignalNotExecutedOutsideWindow",
        json!(pending.as_ref().and_then(entry_event).is_some()),
    );
    put("utilizationPctInitialCapital", number(&utilization));
    put("medianCompletedHoldHours", json!(percentile(&holds, 0.5)));
    put("p90CompletedHoldHours", json!(percentile(&holds, 0.9)));
    put(
        "terminalOpenAgeHours",
        json!(lot.as_ref().map(|held| (end - held.bought).num_hours())),
    );
    put("tradeLedger", Value::Array(ledger));
    put("signalLedger", Value::Array(signals));
    put("ledgerAndSingleLotChecks", json!("PASS"));
    Ok(Value::Object(result))
}

/// The five calendar years and the validation span of the frozen diagnostic.
pub fn frozen_windows() -> Vec<(String, Window)> {
    let mut windows: Vec<(String, Window)> = (2020..=2024)
        .map(|year| {
            (
                year.to_string(),
                (crate::date(year, 1, 1), crate::date(year + 1, 1, 1)),
            )
        })
        .collect();
    windows.push((
        "validation".into(),
        (crate::date(2023, 1, 1), crate::date(2025, 1, 1)),
    ));
    windows
}

/// The loader's lattice and span checks, on top of the common value checks.
pub fn check_frozen_span(bars: &[Bar]) -> Result<()> {
    if bars
        .windows(2)
        .any(|pair| pair[0].close_time != pair[1].open_time)
    {
        return Err("HOURLY_LATTICE_REJECT".into());
    }
    if bars
        .first()
        .is_none_or(|bar| bar.open_time != crate::date(2019, 1, 1))
        || bars
            .last()
            .is_none_or(|bar| bar.close_time != crate::date(2025, 1, 1))
    {
        return Err("WINDOW_REJECT".into());
    }
    Ok(())
}

fn description() -> Value {
    json!({
        "profile": "DRA_V1_VIRTUAL250_SINGLE30_CURRENT_QUOTE",
        "signalSource": "VIRTUAL_ENTRY_QUEUED",
        "signalReferenceCapUsdt": number(&dra::max_open_cost()),
        "liveNotionalUsdt": number(&dra::base_notional()),
        "maximumLiveLots": 1,
        "cooldownBasis": "VIRTUAL_QUEUED_SIGNAL_INCLUDING_LIVE_BLOCKED_SIGNALS",
        "liveExitBasis": "CURRENT_PROVIDER_QUOTE_ON_FRESH_CLOSED_HOURLY_EVALUATION",
        "referenceExitBasis": "CLOSED_BAR_TRIGGER_NEXT_OPEN_WITH_ONE_PERCENT_FLOOR",
        "sameEvaluationExitAndEntry": false,
        "referencePerformanceIsLivePerformance": false,
    })
}

pub fn report(bars: &[Bar], windows: &[(String, Window)], input_sha256: &str) -> Result<Value> {
    let mut reports = Map::new();
    for (name, range) in windows {
        reports.insert(name.clone(), replay(bars, *range)?);
    }
    Ok(json!({
        "schema": "DRA_CURRENT_CONTRACT_HISTORICAL_DIAGNOSTIC_V1",
        "status": "REPORTED_NOT_ACTIVATED",
        "candidateVariants": 0,
        "oosOpened": false,
        "inputSha256": input_sha256,
        "inputRows": bars.len(),
        "executionContract": description(),
        "priceBasis": "NEXT_HOURLY_OPEN_PROXY_FOR_UNAVAILABLE_EVALUATION_TIME_TICKER",
        "accounting": "30_USDT_INCLUSIVE_BUY_FEE_FIXED_LOT_PROFITS_HELD_CASH_QUANTITY_FLOORED_8DP",
        "actualLiveFillParity": "MISSING_PROOF_NO_HISTORICAL_TICKER_RECEIPTS_OR_OUTAGE_SEQUENCE",
        "limitations": [
            "Already-seen 2020-2024 historical diagnosis, not clean OOS or a return forecast",
            "No actual latency, outage, provider rejection, partial fill, fee delay, min-size or quantity-step reconstruction",
            "2019-start runtime replay unavailable: sealed input lacks the required 90-day bootstrap history",
            "Independent reset per window; annual PnL cannot be added to obtain a continuous strategy result",
            "Cash benchmark has zero yield; custody and currency risks are outside this USDT comparison",
        ],
        "windows": reports,
    }))
}
