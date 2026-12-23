//! Owner 509 signal: the online-learning network of `TradingViewScoreBuyModel` and the
//! entry rules of `ScoreBuyStrategy` in TradingView parity mode.

use crate::indicators;
use crate::jmath::JavaExp;
use crate::time::{NaiveDateTime, TimeDelta};
use std::collections::VecDeque;

const INPUT_COUNT: usize = 8;
const YEAR_LOOKBACK: usize = 252;
const LEARNING_RATE: f64 = 0.01;
const BUY_THRESHOLD: f64 = 0.8;
const RSI_OVERSOLD: f64 = 40.0;
const VOLUME_MULTIPLIER: f64 = 1.5;
const SHORT_LOOKBACK: usize = 20;
const POTENTIAL_LOOKBACK: usize = 63;

#[derive(Clone, Copy, Debug)]
pub struct Bar {
    pub open_time: NaiveDateTime,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub volume: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Intent {
    RelativeLow,
    PotentialLow,
    AiBuy,
}

impl Intent {
    pub fn reason(self) -> &'static str {
        match self {
            Self::RelativeLow => "TRADINGVIEW_RELATIVE_LOW",
            Self::PotentialLow => "TRADINGVIEW_POTENTIAL_LOW",
            Self::AiBuy => "TRADINGVIEW_AI_BUY_SIGNAL",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::RelativeLow => "相对低点买入",
            Self::PotentialLow => "潜在低点买入",
            Self::AiBuy => "AI买点买入",
        }
    }

    pub fn pine_quantity(self) -> u32 {
        match self {
            Self::RelativeLow => 1000,
            Self::PotentialLow => 2000,
            Self::AiBuy => 5000,
        }
    }
}

pub struct Series {
    pub rsi: Vec<f64>,
    pub boll_middle: Vec<f64>,
    pub boll_upper: Vec<f64>,
    pub boll_lower: Vec<f64>,
    pub volume_average: Vec<f64>,
    pub macd_line: Vec<f64>,
    pub macd_signal: Vec<f64>,
    pub nn_output: Vec<f64>,
    pub nn_input_sum: Vec<f64>,
    pub nn_weight: Vec<f64>,
    pub nn_bias: Vec<f64>,
}

/// Java `Math.min`, which propagates NaN; `f64::min` would silently drop it.
fn java_min(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else {
        a.min(b)
    }
}

/// Computes indicators and replays the network from the first bar. The result depends on
/// the whole history, so `bars` must start at the replay anchor.
pub fn series(bars: &[Bar], java: JavaExp) -> Series {
    let closes: Vec<f64> = bars.iter().map(|bar| bar.close).collect();
    let volumes: Vec<f64> = bars.iter().map(|bar| bar.volume).collect();
    let rsi = indicators::rsi(&closes, 14);
    let boll = indicators::bollinger(&closes, 20, 2.0);
    let volume_average = indicators::sma(&volumes, 20);
    let macd_line = indicators::macd_line(&closes, 12, 26);
    let macd_signal = indicators::macd_signal(&macd_line, 9);

    let size = bars.len();
    let mut nn_output = vec![f64::NAN; size];
    let mut nn_input_sum = vec![f64::NAN; size];
    let mut nn_weight = vec![f64::NAN; size];
    let mut nn_bias = vec![f64::NAN; size];

    let mut weights = [0.5_f64; INPUT_COUNT];
    let mut bias = 0.0_f64;
    let mut previous_close = f64::NAN;
    let mut previous_output = f64::NAN;
    let mut down_days = 0_u32;
    let mut year_high: VecDeque<usize> = VecDeque::new();

    for (i, bar) in bars.iter().enumerate() {
        while year_high
            .front()
            .is_some_and(|&front| front + YEAR_LOOKBACK < i + 1)
        {
            year_high.pop_front();
        }
        while year_high
            .back()
            .is_some_and(|&back| bars[back].high <= bar.high)
        {
            year_high.pop_back();
        }
        year_high.push_back(i);

        if i > 0 && bar.close < bars[i - 1].close {
            down_days += 1;
        } else {
            down_days = 0;
        }

        nn_weight[i] = weights[0];
        nn_bias[i] = bias;

        let available = [
            &rsi,
            &boll.upper,
            &boll.lower,
            &volume_average,
            &macd_line,
            &macd_signal,
        ]
        .iter()
        .all(|series| series[i].is_finite());
        if i >= YEAR_LOOKBACK && available {
            let previous = &bars[i - 1];
            let high = bars[year_high[0]].high;
            let price_change = (bar.close - previous.close) / previous.close * 100.0;
            let volume_change = (bar.volume - previous.volume) / previous.volume * 100.0;
            let inputs = [
                rsi[i] / 100.0,
                (bar.close - boll.lower[i]) / (boll.upper[i] - boll.lower[i]),
                bar.volume / volume_average[i],
                (macd_line[i] - macd_signal[i]) / bar.close * 100.0,
                f64::from(down_days.min(10)) / 10.0,
                java_min((high - bar.close) / high * 100.0, 50.0) / 50.0,
                java_min(price_change.abs(), 10.0) / 10.0,
                java_min(volume_change, 100.0) / 100.0,
            ];
            if inputs.iter().all(|input| input.is_finite()) {
                let mut sum = bias;
                for (input, weight) in inputs.iter().zip(&weights) {
                    sum += input * weight;
                }
                nn_input_sum[i] = sum;
                // The replaced JVM's own exp, bit for bit.
                nn_output[i] = 1.0 / (1.0 + java.exp(-sum));
            }
        }

        // The output above is computed first, then the previous prediction is trained on.
        if previous_close.is_finite() && previous_output.is_finite() {
            let actual = if bar.close > previous_close { 1.0 } else { 0.0 };
            let error = actual - previous_output;
            for weight in &mut weights {
                *weight += LEARNING_RATE * error * *weight;
            }
            bias += LEARNING_RATE * error;
        }
        previous_close = bar.close;
        previous_output = nn_output[i];
    }

    Series {
        rsi,
        boll_middle: boll.middle,
        boll_upper: boll.upper,
        boll_lower: boll.lower,
        volume_average,
        macd_line,
        macd_signal,
        nn_output,
        nn_input_sum,
        nn_weight,
        nn_bias,
    }
}

fn lowest(bars: &[Bar], start: usize, end: usize) -> f64 {
    bars[start..=end]
        .iter()
        .fold(f64::INFINITY, |low, bar| java_min(low, bar.low))
}

/// Entry intents of one bar, in Pine statement order. An empty result means HOLD.
/// A caller must discard them when [`has_complete_history`] is false.
pub fn intents(bars: &[Bar], series: &Series, index: usize) -> Vec<Intent> {
    if index < 1 || index >= bars.len() {
        return Vec::new();
    }
    let bar = &bars[index];
    let previous_short = lowest(bars, index.saturating_sub(SHORT_LOOKBACK), index - 1);
    let current_potential = lowest(bars, (index + 1).saturating_sub(POTENTIAL_LOOKBACK), index);
    let previous_potential = lowest(bars, index.saturating_sub(POTENTIAL_LOOKBACK), index - 1);
    let relative = bar.low <= previous_short && bar.close > previous_short;
    let potential = bar.low <= current_potential && bar.close > previous_potential;

    let (middle, lower) = (series.boll_middle[index], series.boll_lower[index]);
    let near_lower =
        middle.is_finite() && lower.is_finite() && bar.close < lower + (middle - lower) * 0.3;
    let average = series.volume_average[index];
    let volume_breakout = average.is_finite() && bar.volume > average * VOLUME_MULTIPLIER;
    let score = series.nn_output[index];
    let rsi = series.rsi[index];
    let ai = score.is_finite()
        && score > BUY_THRESHOLD
        && (relative || potential)
        && near_lower
        && rsi.is_finite()
        && rsi < RSI_OVERSOLD
        && volume_breakout;

    [
        (relative, Intent::RelativeLow),
        (potential, Intent::PotentialLow),
        (ai, Intent::AiBuy),
    ]
    .into_iter()
    .filter_map(|(active, intent)| active.then_some(intent))
    .collect()
}

/// The anchor bar must exist and every later bar must follow it by exactly one interval.
pub fn has_complete_history(
    open_times: &[NaiveDateTime],
    anchor: NaiveDateTime,
    interval: TimeDelta,
) -> bool {
    let Some(start) = open_times.iter().position(|&time| time == anchor) else {
        return false;
    };
    open_times[start..]
        .windows(2)
        .all(|pair| pair[0] + interval == pair[1])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::at;

    #[test]
    fn a_gap_or_a_missing_anchor_makes_history_incomplete() {
        let day = |d| at(2017, 8, d, 0).unwrap();
        let interval = TimeDelta::days(1);
        assert!(has_complete_history(
            &[day(17), day(18), day(19)],
            day(17),
            interval
        ));
        assert!(!has_complete_history(
            &[day(17), day(19)],
            day(17),
            interval
        ));
        assert!(!has_complete_history(
            &[day(18), day(19)],
            day(17),
            interval
        ));
        assert!(!has_complete_history(&[], day(17), interval));
    }
}
