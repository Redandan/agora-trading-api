//! Historical test of one kind of rule: hold BTC after USDT supply has grown over some
//! days, hold nothing after it has shrunk. Reads saved public data and places no order.
//! The supply is read as the source reports it today, which may differ from what could be
//! seen at the time.

use crate::Result;
use chrono::{DateTime, Datelike, NaiveDate, TimeDelta};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt::Write;

/// Supply is dated by the day it opens; a price is a day's close.
pub type Series = BTreeMap<NaiveDate, f64>;

#[derive(Clone, Copy, Debug)]
pub struct Rule {
    pub days: i64,
    /// Percent of growth over `days` above which the rule buys.
    pub buy: f64,
    /// Percent of shrinkage below which it sells. In between it keeps its position.
    pub sell: f64,
    /// Fee and slippage per change of position, as a fraction.
    pub cost: f64,
    /// Days between the supply's date and acting on it.
    pub lag: usize,
    /// Percent below the highest close held at which to sell, until the supply rule has
    /// turned off and on again. 0 turns it off.
    pub stop: f64,
    /// Hold only while the close is above its average over this many days. 0 turns it off.
    pub trend: usize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Outcome {
    pub return_pct: f64,
    pub drawdown_pct: f64,
    /// Share of days in BTC.
    pub exposure: f64,
    pub changes: u32,
}

fn day_of(seconds: i64) -> Option<NaiveDate> {
    Some(DateTime::from_timestamp(seconds, 0)?.date_naive())
}

fn number(value: &Value) -> Option<f64> {
    let number = value
        .as_f64()
        .or_else(|| value.as_str().and_then(|text| text.parse().ok()))?;
    (number > 0.0).then_some(number)
}

/// The DefiLlama `stablecoincharts/all` response.
pub fn parse_supply(text: &str) -> Result<Series> {
    let rows: Vec<Value> = serde_json::from_str(text).map_err(|error| error.to_string())?;
    let supply: Series = rows
        .iter()
        .filter_map(|row| {
            let seconds = row["date"]
                .as_i64()
                .or_else(|| row["date"].as_str()?.parse().ok())?;
            Some((
                day_of(seconds)?,
                number(&row["totalCirculating"]["peggedUSD"])?,
            ))
        })
        .collect();
    if supply.is_empty() {
        return Err("DATA_REJECT: no supply".into());
    }
    Ok(supply)
}

/// One or more Binance `klines` responses of daily bars, one after another.
pub fn parse_closes(text: &str) -> Result<Series> {
    let mut closes = Series::new();
    for page in serde_json::Deserializer::from_str(text).into_iter::<Vec<Vec<Value>>>() {
        for bar in page.map_err(|error| error.to_string())? {
            let day = bar
                .first()
                .and_then(Value::as_i64)
                .and_then(|at| day_of(at / 1000));
            match (day, bar.get(4).and_then(number)) {
                (Some(day), Some(close)) => closes.insert(day, close),
                _ => return Err("DATA_REJECT: unreadable bar".into()),
            };
        }
    }
    if closes.len() < 2 {
        return Err("DATA_REJECT: fewer than two daily closes".into());
    }
    Ok(closes)
}

fn change(supply: &Series, day: NaiveDate, days: i64) -> Option<f64> {
    let before = supply.get(&day.checked_sub_signed(TimeDelta::days(days))?)?;
    Some((supply.get(&day)? / before - 1.0) * 100.0)
}

/// Whether the rule is in BTC after each day's supply is known.
fn positions(rule: &Rule, supply: &Series, days: &[NaiveDate]) -> Vec<bool> {
    let mut invested = false;
    days.iter()
        .map(|day| {
            if let Some(change) = change(supply, *day, rule.days) {
                if change > rule.buy {
                    invested = true;
                } else if change < -rule.sell {
                    invested = false;
                }
            }
            invested
        })
        .collect()
}

/// `weight(i)` is the share held from the close of `days[i]` to the next close.
fn simulate(
    days: &[(NaiveDate, f64)],
    from: NaiveDate,
    to: NaiveDate,
    cost: f64,
    weight: impl Fn(usize) -> f64,
) -> Outcome {
    let (mut equity, mut peak, mut drawdown) = (1.0_f64, 1.0_f64, 0.0_f64);
    let (mut previous, mut changes, mut held, mut count) = (0.0, 0, 0.0, 0_u32);
    for i in 0..days.len().saturating_sub(1) {
        if days[i].0 < from || days[i + 1].0 > to {
            continue;
        }
        let share = weight(i);
        if cost > 0.0 && share != previous {
            equity *= 1.0 - cost;
            changes += 1;
        }
        previous = share;
        equity *= 1.0 + share * (days[i + 1].1 / days[i].1 - 1.0);
        held += share;
        count += 1;
        peak = peak.max(equity);
        drawdown = drawdown.max(1.0 - equity / peak);
    }
    Outcome {
        return_pct: (equity - 1.0) * 100.0,
        drawdown_pct: drawdown * 100.0,
        exposure: held / f64::from(count.max(1)),
        changes,
    }
}

pub struct Data {
    days: Vec<(NaiveDate, f64)>,
    /// Every close, also before the first supply: an average needs the days before.
    history: Vec<f64>,
    supply: Series,
}

impl Data {
    /// Starts at the first day with a close and a supply.
    pub fn new(supply: Series, closes: Series) -> Result<Data> {
        let first = *supply.keys().next().ok_or("DATA_REJECT: no supply")?;
        let history = closes.values().copied().collect();
        let days: Vec<_> = closes
            .into_iter()
            .filter(|(day, _)| *day >= first)
            .collect();
        if days.len() < 2 {
            return Err("DATA_REJECT: prices and supply do not overlap".into());
        }
        Ok(Data {
            days,
            history,
            supply,
        })
    }

    pub fn span(&self) -> (NaiveDate, NaiveDate) {
        (self.days[0].0, self.days[self.days.len() - 1].0)
    }

    /// Whether the close of `days[i]` is above its average, which includes that close.
    fn above_average(&self, i: usize, length: usize) -> bool {
        let end = self.history.len() - self.days.len() + i + 1;
        end.checked_sub(length).is_some_and(|start| {
            let average = self.history[start..end].iter().sum::<f64>() / length as f64;
            self.days[i].1 > average
        })
    }

    fn weights(&self, rule: &Rule) -> Vec<f64> {
        let dates: Vec<_> = self.days.iter().map(|(day, _)| *day).collect();
        let positions = positions(rule, &self.supply, &dates);
        let (mut high, mut stopped) = (0.0_f64, false);
        (0..dates.len())
            .map(|i| {
                let signal = i.checked_sub(rule.lag).is_some_and(|j| positions[j]);
                stopped &= signal;
                let close = self.days[i].1;
                let trending = rule.trend == 0 || self.above_average(i, rule.trend);
                if !signal || !trending || stopped {
                    high = 0.0;
                    return 0.0;
                }
                high = high.max(close);
                stopped = rule.stop > 0.0 && close < high * (1.0 - rule.stop / 100.0);
                if stopped {
                    0.0
                } else {
                    1.0
                }
            })
            .collect()
    }

    pub fn rule(&self, rule: &Rule, from: NaiveDate, to: NaiveDate) -> Outcome {
        let weights = self.weights(rule);
        simulate(&self.days, from, to, rule.cost, |i| weights[i])
    }

    /// A constant share of BTC, rebalanced daily without cost: 1.0 is plain holding.
    pub fn hold(&self, share: f64, from: NaiveDate, to: NaiveDate) -> Outcome {
        simulate(&self.days, from, to, 0.0, |_| share)
    }
}

fn row(label: &str, outcome: Outcome) -> String {
    format!(
        "  {label:<22} return {:>+8.0}%  drawdown {:>3.0}%  in BTC {:>3.0}%  changes {}\n",
        outcome.return_pct,
        outcome.drawdown_pct,
        outcome.exposure * 100.0,
        outcome.changes
    )
}

/// The whole report. `split` separates the days a parameter may be chosen on from the days
/// it is checked on.
pub fn report(data: &Data, rule: Rule, from: NaiveDate, to: NaiveDate, split: NaiveDate) -> String {
    let mut out = format!(
        "USDT supply rule: {} days, buy above {:+}%, sell below -{}%, cost {} per change, lag {}\n",
        rule.days, rule.buy, rule.sell, rule.cost, rule.lag
    );
    let controlled = rule.stop > 0.0 || rule.trend > 0;
    if controlled {
        let _ = writeln!(
            out,
            "drawdown control: stop {}%, above {} day average (0 = off)",
            rule.stop, rule.trend
        );
    }
    let mut periods = vec![("whole", from, to)];
    if from < split && split < to {
        periods.push(("before split", from, split));
        periods.push(("after split", split, to));
    }
    for (name, start, end) in periods {
        let tested = data.rule(&rule, start, end);
        let _ = writeln!(out, "\n{name}: {start} .. {end}");
        out += &row("rule", tested);
        if controlled {
            let plain = Rule {
                stop: 0.0,
                trend: 0,
                ..rule
            };
            out += &row("without control", data.rule(&plain, start, end));
        }
        out += &row("hold", data.hold(1.0, start, end));
        out += &row(
            "hold at same exposure",
            data.hold(tested.exposure, start, end),
        );
    }
    out += "\nnearby windows (a good rule does not depend on one of them)\n";
    for offset in [-5, -2, 0, 2, 5] {
        let near = Rule {
            days: rule.days + offset,
            ..rule
        };
        if near.days > 0 {
            out += &row(&format!("{} days", near.days), data.rule(&near, from, to));
        }
    }
    out += "\nby year: rule, hold\n";
    for year in from.year()..=to.year() {
        // A year runs from the previous year's last close to its own.
        let start = NaiveDate::from_ymd_opt(year - 1, 12, 31).map_or(from, |day| day.max(from));
        let end = NaiveDate::from_ymd_opt(year, 12, 31).map_or(to, |day| day.min(to));
        let _ = writeln!(
            out,
            "  {year}  {:>+6.0}%  {:>+6.0}%",
            data.rule(&rule, start, end).return_pct,
            data.hold(1.0, start, end).return_pct
        );
    }
    let last = data.weights(&Rule { lag: 0, ..rule }).pop();
    let _ = writeln!(
        out,
        "\nposition after the last day: {}",
        if last == Some(1.0) { "in BTC" } else { "out" }
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2027, 1, day).unwrap()
    }

    fn data() -> Data {
        let series =
            |values: &[f64]| -> Series { (1..).map(day).zip(values.iter().copied()).collect() };
        // Supply grows on days 2 and 3, shrinks on day 4.
        Data::new(
            series(&[100.0, 101.0, 102.0, 101.0, 101.0]),
            series(&[10.0, 10.0, 12.0, 15.0, 9.0]),
        )
        .unwrap()
    }

    const RULE: Rule = Rule {
        days: 1,
        buy: 0.0,
        sell: 0.0,
        cost: 0.0,
        lag: 0,
        stop: 0.0,
        trend: 0,
    };

    #[test]
    fn a_position_earns_from_the_day_it_is_known() {
        let data = data();
        // Bought at the close of day 2, sold at the close of day 4: 10 -> 15.
        let outcome = data.rule(&RULE, day(1), day(5));
        assert!((outcome.return_pct - 50.0).abs() < 1e-9);
        assert_eq!(outcome.exposure, 0.5);
        // A day later: 12 -> 9.
        let late = data.rule(&Rule { lag: 1, ..RULE }, day(1), day(5));
        assert!((late.return_pct - -25.0).abs() < 1e-9);
        assert!((data.hold(1.0, day(1), day(5)).return_pct - -10.0).abs() < 1e-9);
    }

    #[test]
    fn each_change_of_position_costs() {
        let costly = data().rule(&Rule { cost: 0.1, ..RULE }, day(1), day(5));
        assert_eq!(costly.changes, 2);
        assert!((costly.return_pct - (1.5 * 0.9 * 0.9 - 1.0) * 100.0).abs() < 1e-9);
    }

    #[test]
    fn a_band_keeps_the_position() {
        let outcome = data().rule(&Rule { sell: 5.0, ..RULE }, day(1), day(5));
        assert!((outcome.return_pct - -10.0).abs() < 1e-9);
    }

    #[test]
    fn a_stop_waits_for_the_next_signal() {
        let series =
            |values: &[f64]| -> Series { (1..).map(day).zip(values.iter().copied()).collect() };
        // Supply keeps growing, so after the fall on day 3 the rule stays out.
        let data = Data::new(
            series(&[100.0, 101.0, 102.0, 103.0, 104.0]),
            series(&[10.0, 10.0, 8.0, 9.0, 12.0]),
        )
        .unwrap();
        let stopped = data.rule(&Rule { stop: 10.0, ..RULE }, day(1), day(5));
        assert!((stopped.return_pct - -20.0).abs() < 1e-9);
        assert_eq!(stopped.exposure, 0.25);
    }

    #[test]
    fn an_average_uses_only_past_closes() {
        // Above the 2 day average only where the close rose: days 3 and 4.
        let outcome = data().rule(&Rule { trend: 2, ..RULE }, day(1), day(5));
        assert!((outcome.return_pct - 25.0).abs() < 1e-9);
        assert_eq!(outcome.exposure, 0.25);
    }

    #[test]
    fn saved_responses_are_read() {
        let supply =
            parse_supply(r#"[{"date":"86400","totalCirculating":{"peggedUSD":2.5}}]"#).unwrap();
        assert_eq!(supply.values().copied().collect::<Vec<_>>(), [2.5]);
        let closes = parse_closes(
            r#"[[0,"1","1","1","3.0","9"]]
               [[86400000,"1","1","1","4.0","9"]]"#,
        )
        .unwrap();
        assert_eq!(closes.values().copied().collect::<Vec<_>>(), [3.0, 4.0]);
        assert!(parse_closes(r#"{"msg":"rate limit"}"#).is_err());
    }
}
