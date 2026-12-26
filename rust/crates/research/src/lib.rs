//! Offline DRA V1 research replays over a sealed hourly TSV. They replace the Java
//! `BtcDraResearchCli`, `BtcDraEconomicLedgerParityCli` and `BtcDraLiveContractReplayCli`.
//! All strategy arithmetic comes from `agora_core`; this crate only reads input, keeps
//! the research ledgers and computes statistics.

pub mod contract;
pub mod ledger;
pub mod parity;
pub mod usdt;

use agora_core::dec::{Dec, Rounding};
use agora_core::dra::{self, Bar, Event, EventType, State};
use agora_core::time::{self, NaiveDateTime, TimeDelta};
use serde_json::{json, Map, Number, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub const AUTHORIZATION: &str = "RESEARCH_ONLY_NOT_SHADOW_PAPER_OR_LIVE";
pub const ENGINE: &str = "agora_core::dra";
pub const POLICY: &str = "BTC_DAILY_REVERSAL_ACCUMULATION_V1";
pub const FROZEN_SHA256: &str = "e436a5a2b093365886464dd3e471cc5cd55c54bd2c06ceaa898ac218c45436dd";
pub const FROZEN_ROWS: usize = 52_608;
const WARMUP_DAYS: i64 = 90;

pub type Result<T> = std::result::Result<T, String>;
pub type Window = (NaiveDateTime, NaiveDateTime);

pub fn date(year: i32, month: u32, day: u32) -> NaiveDateTime {
    time::at(year, month, day, 0).expect("a calendar date")
}

pub fn frozen_windows() -> [(&'static str, Window); 2] {
    [
        ("design", (date(2019, 1, 1), date(2023, 1, 1))),
        ("validation", (date(2023, 1, 1), date(2025, 1, 1))),
    ]
}

pub fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// `open_time close_time open high low close volume`, tab separated, one bar per line.
/// The same value checks as the Java loaders; continuity is checked by the callers.
pub fn parse_bars(bytes: &[u8]) -> Result<Vec<Bar>> {
    let text = std::str::from_utf8(bytes).map_err(|_| "DATA_REJECT: input is not UTF-8")?;
    let mut bars = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let invalid = || format!("DATA_REJECT: invalid row {}", index + 1);
        let fields: Vec<&str> = line.split('\t').collect();
        let [open_time, close_time, open, high, low, close, volume] = fields[..] else {
            return Err(format!(
                "DATA_REJECT: row {} has {} fields",
                index + 1,
                fields.len()
            ));
        };
        let open_time = time::parse(open_time).ok_or_else(invalid)?;
        let close_time = time::parse(close_time).ok_or_else(invalid)?;
        let number = |text: &str| Dec::parse(text).ok_or_else(invalid);
        let (open, high, low, close, volume) = (
            number(open)?,
            number(high)?,
            number(low)?,
            number(close)?,
            number(volume)?,
        );
        let below = |a: &Dec, b: &Dec| a.compare(b).is_lt();
        if open_time + TimeDelta::hours(1) != close_time
            || !open.is_positive()
            || !high.is_positive()
            || !low.is_positive()
            || !close.is_positive()
            || volume.is_negative()
            || below(&high, open.max(&close))
            || below(open.min(&close), &low)
            || below(&high, &low)
        {
            return Err(invalid());
        }
        bars.push(Bar {
            symbol: dra::SYMBOL.into(),
            interval: dra::INTERVAL.into(),
            source: dra::SOURCE.into(),
            open_time,
            close_time,
            open,
            close,
        });
    }
    if bars.is_empty() {
        return Err("DATA_REJECT: empty input".into());
    }
    Ok(bars)
}

/// Java `BigDecimal#setScale(8, HALF_UP)`.
pub(crate) fn money(value: &Dec) -> Dec {
    value.set_scale(8, Rounding::HalfUp)
}

/// A JSON number with exactly the decimal digits of `value`.
pub(crate) fn number(value: &Dec) -> Value {
    Value::Number(
        value
            .to_plain_string()
            .parse::<Number>()
            .expect("decimal text is a JSON number"),
    )
}

/// Linear interpolation between order statistics, unrounded.
pub(crate) fn percentile(values: &[f64], fraction: f64) -> Option<f64> {
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let index = (sorted.len().checked_sub(1)?) as f64 * fraction;
    let low = index as usize;
    let high = (low + 1).min(sorted.len() - 1);
    Some(sorted[low] + (sorted[high] - sorted[low]) * (index - low as f64))
}

/// `BigDecimal.valueOf(value).setScale(2, HALF_UP).doubleValue()`.
fn round_two(value: f64) -> f64 {
    Dec::parse(&value.to_string())
        .expect("a finite number")
        .set_scale(2, Rounding::HalfUp)
        .to_f64()
}

/// The frozen summary the sealed Java runs compare against.
#[derive(Debug, PartialEq)]
pub struct Checkpoint {
    pub realized_usdt: String,
    pub unrealized_usdt: String,
    pub total_pnl_usdt: String,
    pub max_drawdown_pct: String,
    pub median_hold_hours: Option<f64>,
    pub p90_hold_hours: Option<f64>,
    pub buy_count: i32,
    pub sell_count: i32,
    pub open_lots: usize,
    pub blocked_entries: i32,
    pub avg_utilization_pct: String,
    pub turnover_usdt: String,
}

type CheckpointText<'a> = ([&'a str; 4], [f64; 2], [i32; 2], usize, i32, [&'a str; 2]);

impl Checkpoint {
    fn frozen(v: CheckpointText) -> Self {
        let (money, hold, counts, open_lots, blocked_entries, tail) = v;
        Self {
            realized_usdt: money[0].into(),
            unrealized_usdt: money[1].into(),
            total_pnl_usdt: money[2].into(),
            max_drawdown_pct: money[3].into(),
            median_hold_hours: Some(hold[0]),
            p90_hold_hours: Some(hold[1]),
            buy_count: counts[0],
            sell_count: counts[1],
            open_lots,
            blocked_entries,
            avg_utilization_pct: tail[0].into(),
            turnover_usdt: tail[1].into(),
        }
    }

    /// The expected design and validation summaries of the frozen input.
    pub fn expected(window: &str) -> Self {
        Self::frozen(if window == "design" {
            (
                ["169.89846767", "-79.12049441", "90.77797326", "29.530448"],
                [126.0, 1818.6],
                [100, 95],
                5,
                3,
                ["34.364819", "3019.89846767"],
            )
        } else {
            (
                ["89.41118307", "-3.20820121", "86.20298186", "7.121498"],
                [182.5, 1418.3],
                [51, 50],
                1,
                0,
                ["21.632695", "1589.41118307"],
            )
        })
    }

    pub fn object(&self) -> Value {
        json!({
            "realizedUsdt": self.realized_usdt,
            "unrealizedUsdt": self.unrealized_usdt,
            "totalPnlUsdt": self.total_pnl_usdt,
            "maxDrawdownPct": self.max_drawdown_pct,
            "medianHoldHours": self.median_hold_hours,
            "p90HoldHours": self.p90_hold_hours,
            "buyCount": self.buy_count,
            "sellCount": self.sell_count,
            "openLots": self.open_lots,
            "blockedEntries": self.blocked_entries,
            "avgUtilizationPct": self.avg_utilization_pct,
            "turnoverUsdt": self.turnover_usdt,
        })
    }

    pub fn list(&self) -> Value {
        json!([
            self.realized_usdt,
            self.unrealized_usdt,
            self.total_pnl_usdt,
            self.max_drawdown_pct,
            self.median_hold_hours,
            self.p90_hold_hours,
            self.buy_count,
            self.sell_count,
            self.open_lots,
            self.blocked_entries,
            self.avg_utilization_pct,
            self.turnover_usdt,
        ])
    }
}

/// One frozen window: 90 days of warm-up, then virtual trading. `observe` sees every
/// trading step.
pub(crate) struct Replay {
    pub state: State,
    pub checkpoint: Checkpoint,
    pub event_counts: BTreeMap<&'static str, i32>,
}

impl Replay {
    pub fn counts(&self) -> Value {
        Value::Object(
            self.event_counts
                .iter()
                .map(|(name, count)| (name.to_string(), json!(count)))
                .collect::<Map<_, _>>(),
        )
    }
}

pub(crate) fn replay(
    bars: &[Bar],
    (start, end): Window,
    mut observe: impl FnMut(&State, &[Event]),
) -> Result<Replay> {
    let warmup_start = start - TimeDelta::days(WARMUP_DAYS);
    let mut state = dra::initial_state();
    let mut event_counts = BTreeMap::new();
    let mut buy_times: BTreeMap<String, NaiveDateTime> = BTreeMap::new();
    let mut hold_hours = Vec::new();
    let mut utilization = Dec::zero();
    let mut points = 0i64;
    let cap = dra::max_open_cost();

    for bar in bars
        .iter()
        .filter(|bar| bar.open_time >= warmup_start && bar.open_time < end)
    {
        let trading = bar.open_time >= start;
        let step = if trading {
            dra::step(&state, bar)
        } else {
            dra::warmup(&state, bar)
        }
        .map_err(|error| error.to_string())?;
        if trading {
            for event in &step.events {
                *event_counts.entry(event.event_type.name()).or_insert(0) += 1;
                if event.event_type == EventType::VirtualBuyFill {
                    buy_times.insert(event.lot_id.clone(), event.event_bar_open_time);
                } else if event.event_type == EventType::VirtualSellFill {
                    let bought = buy_times.remove(&event.lot_id).ok_or_else(|| {
                        format!("sell event has no matching buy: {}", event.lot_id)
                    })?;
                    hold_hours.push((event.event_bar_open_time - bought).num_hours() as f64);
                }
            }
            observe(&step.state, &step.events);
            utilization = utilization.add(
                &step
                    .state
                    .open_cost_usdt
                    .div(&cap, 16, Rounding::HalfUp)
                    .expect("a positive cap"),
            );
            points += 1;
        }
        state = step.state;
    }
    if points == 0 {
        return Err("DATA_REJECT: no trading bars in window".into());
    }
    if buy_times.len() != state.open_lots.len() {
        return Err("open lot/fill ledger mismatch".into());
    }
    let pct = |value: &Dec| {
        value
            .mul(&Dec::int(100))
            .set_scale(6, Rounding::HalfUp)
            .to_plain_string()
    };
    let average = utilization
        .div(&Dec::int(points), 16, Rounding::HalfUp)
        .expect("points is positive");
    let text = |value: &Dec| money(value).to_plain_string();
    let checkpoint = Checkpoint {
        realized_usdt: text(&state.realized_pnl_usdt),
        unrealized_usdt: text(&state.unrealized_pnl_usdt),
        total_pnl_usdt: text(&state.total_pnl_usdt),
        max_drawdown_pct: pct(&state.max_virtual_drawdown_pct),
        median_hold_hours: percentile(&hold_hours, 0.5).map(round_two),
        p90_hold_hours: percentile(&hold_hours, 0.9).map(round_two),
        buy_count: state.buy_fill_count,
        sell_count: state.sell_fill_count,
        open_lots: state.open_lots.len(),
        blocked_entries: state.blocked_entry_count,
        avg_utilization_pct: pct(&average),
        turnover_usdt: text(&state.total_sell_proceeds_usdt),
    };
    Ok(Replay {
        state,
        checkpoint,
        event_counts,
    })
}

/// The Java loaders of the parity and ledger tools: unbroken hourly sequence, nothing
/// after the selection cutoff.
pub fn check_sequence(bars: &[Bar], cutoff: NaiveDateTime) -> Result<()> {
    for pair in bars.windows(2) {
        if pair[0].open_time + TimeDelta::hours(1) != pair[1].open_time {
            return Err(format!(
                "DATA_REJECT: hourly gap before {}",
                pair[1].open_time
            ));
        }
    }
    if bars.last().is_some_and(|bar| bar.close_time > cutoff) {
        return Err("DATA_REJECT: input crosses frozen selection cutoff".into());
    }
    Ok(())
}

/// The sealed input every command requires.
pub fn load_frozen(bytes: &[u8]) -> Result<Vec<Bar>> {
    let hash = sha256(bytes);
    if hash != FROZEN_SHA256 {
        return Err(format!("DATA_REJECT: unexpected input sha256 {hash}"));
    }
    let bars = parse_bars(bytes)?;
    if bars.len() != FROZEN_ROWS {
        return Err(format!(
            "DATA_REJECT: expected {FROZEN_ROWS} rows but found {}",
            bars.len()
        ));
    }
    Ok(bars)
}
