//! Market observations for a person to read: where USDT supply is going and where BTC
//! closes against its averages. Nothing here reaches a lane or places an order.

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use agora_adapters::db::Db;
use agora_notify::{render, Kind, Notice, Notifier};
use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::notify::Sender;
use crate::paper;

/// The source publishes one point a day.
const REFRESH_HOURS: i64 = 6;
/// Older than this, the newest point says nothing about now.
const STALE_SECONDS: i64 = 2 * DAY;
const DAY: i64 = 86_400;
/// Percent. Over 2026–2027 each was crossed in about a dozen weeks or fewer.
const ONE_DAY_ALERT: f64 = 0.5;
const SEVEN_DAY_ALERT: f64 = 1.5;
const SHORT_AVERAGE: usize = 50;
const LONG_AVERAGE: usize = 200;

/// USDT in circulation at the start of a day, oldest first.
pub type Supply = Vec<(i64, f64)>;

#[derive(Clone, Default)]
struct Reading {
    fetched: Option<DateTime<Utc>>,
    supply: Supply,
}

pub struct Service {
    enabled: bool,
    base_url: String,
    paper_file: PathBuf,
    reading: Mutex<Reading>,
}

/// The percentage change over `days`, only when both days are in the series.
pub fn change(supply: &[(i64, f64)], days: i64) -> Option<f64> {
    let (at, latest) = *supply.last()?;
    let (_, before) = *supply.iter().rev().find(|(t, _)| *t == at - days * DAY)?;
    (before > 0.0).then(|| (latest / before - 1.0) * 100.0)
}

/// `closes` are daily, oldest first. `None` until there are enough of them.
pub fn trend(closes: &[f64]) -> Option<String> {
    if closes.len() < LONG_AVERAGE {
        return None;
    }
    let last = *closes.last()?;
    let average = |days: usize| closes[closes.len() - days..].iter().sum::<f64>() / days as f64;
    let (short, long) = (average(SHORT_AVERAGE), average(LONG_AVERAGE));
    let label = if last > short && last > long {
        "偏多"
    } else if last < short && last < long {
        "偏空"
    } else {
        "方向不明"
    };
    let off = |average: f64| (last / average - 1.0) * 100.0;
    Some(format!(
        "BTC {label}（距 50 日均線 {:+.1}%、200 日 {:+.1}%）",
        off(short),
        off(long)
    ))
}

pub fn parse(body: &Value) -> Result<Supply, String> {
    let rows = body.as_array().ok_or("unexpected stablecoin response")?;
    let mut supply: Supply = rows
        .iter()
        .filter_map(|row| {
            let at = row["date"]
                .as_str()
                .and_then(|text| text.parse().ok())
                .or_else(|| row["date"].as_i64())?;
            let amount = row["totalCirculating"]["peggedUSD"].as_f64()?;
            (amount > 0.0).then_some((at, amount))
        })
        .collect();
    supply.sort_by_key(|(at, _)| *at);
    if supply.is_empty() {
        return Err("no stablecoin supply in the response".into());
    }
    Ok(supply)
}

fn fresh(supply: &[(i64, f64)], now: DateTime<Utc>) -> bool {
    supply
        .last()
        .is_some_and(|(at, _)| now.timestamp() - at < STALE_SECONDS)
}

/// The difference in amount over `days`, only when both days are in the series.
fn moved(supply: &[(i64, f64)], days: i64) -> Option<f64> {
    let (at, latest) = *supply.last()?;
    let (_, before) = *supply.iter().rev().find(|(t, _)| *t == at - days * DAY)?;
    Some(latest - before)
}

/// The daily summary's line: whether supply grew or shrank, and by how much.
fn flow_line(supply: &[(i64, f64)], now: DateTime<Utc>) -> String {
    if !fresh(supply, now) {
        return "USDT 流通量：沒有最新資料".into();
    }
    let part = |days: i64| match moved(supply, days).map(|amount| amount / 1e8) {
        // Under half of the last digit shown.
        Some(amount) if amount.abs() < 0.05 => "持平".to_string(),
        Some(amount) if amount > 0.0 => format!("增加 {amount:.1} 億"),
        Some(amount) => format!("減少 {:.1} 億", -amount),
        None => "無資料".to_string(),
    };
    format!("USDT 昨日{}、7 日{}", part(1), part(7))
}

/// The figures under a large-move notice.
fn supply_line(supply: &[(i64, f64)], now: DateTime<Utc>) -> String {
    if !fresh(supply, now) {
        return "USDT 流通量：沒有最新資料".into();
    }
    let part = |days: i64| match change(supply, days) {
        Some(value) => format!("{days} 日 {value:+.2}%"),
        None => format!("{days} 日 無資料"),
    };
    let amount = supply.last().map_or(0.0, |(_, amount)| *amount);
    format!(
        "USDT 流通量：{:.1} 億（{}、{}、{}）",
        amount / 1e8,
        part(1),
        part(7),
        part(30)
    )
}

/// The moves large enough to be told at once: the dedupe key and what was seen.
fn moves(supply: &[(i64, f64)], now: DateTime<Utc>) -> Vec<(String, String)> {
    if !fresh(supply, now) {
        return Vec::new();
    }
    [(1, ONE_DAY_ALERT), (7, SEVEN_DAY_ALERT)]
        .into_iter()
        .filter_map(|(days, limit)| {
            let value = change(supply, days).filter(|value| value.abs() >= limit)?;
            let (way, word) = if value > 0.0 {
                ("up", "增加")
            } else {
                ("down", "減少")
            };
            Some((
                format!("stablecoin:{way}:{days}d"),
                format!("USDT 流通量 {days} 日{word} {:.2}%", value.abs()),
            ))
        })
        .collect()
}

impl Service {
    pub fn new(enabled: bool, base_url: String, paper_file: PathBuf) -> Self {
        Service {
            enabled,
            base_url,
            paper_file,
            reading: Mutex::default(),
        }
    }

    fn reading(&self) -> Reading {
        self.reading
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    async fn fetch(&self) -> Result<Supply, String> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|error| error.to_string())?;
        let url = format!("{}/stablecoincharts/all?stablecoin=1", self.base_url);
        let body = client
            .get(url)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|error| error.to_string())?
            .text()
            .await
            .map_err(|error| error.to_string())?;
        parse(&serde_json::from_str(&body).map_err(|error| error.to_string())?)
    }

    /// Reads the supply when the last reading is old and reports a large move. A failure
    /// keeps the previous reading and is tried again at the next round.
    pub async fn refresh(&self, notifier: &Notifier<Sender>, now: DateTime<Utc>) {
        if !self.enabled {
            return;
        }
        let due = self
            .reading()
            .fetched
            .is_none_or(|at| now - at >= chrono::Duration::hours(REFRESH_HOURS));
        if !due {
            return;
        }
        let supply = match self.fetch().await {
            Ok(supply) => supply,
            Err(error) => {
                tracing::warn!("[Signals] stablecoin supply unavailable: {error}");
                return;
            }
        };
        for (key, seen) in moves(&supply, now) {
            let text = render::stablecoin_flow(&seen, &supply_line(&supply, now), now);
            let notice = Notice::new(Kind::StablecoinFlow, key, text, now);
            if let Err(error) = notifier.submit(&notice) {
                tracing::warn!("[Signals] notice: {error}");
            }
        }
        *self
            .reading
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Reading {
            fetched: Some(now),
            supply,
        };
    }

    /// The lines of the daily summary; none while the signals are off.
    pub async fn summary(&self, db: &Db, now: DateTime<Utc>) -> Vec<String> {
        if !self.enabled {
            return Vec::new();
        }
        let from = now - chrono::Duration::days(LONG_AVERAGE as i64 + 30);
        let bars = db
            .klines_between(
                "BTCUSDT",
                "1d",
                "binance",
                from.naive_utc(),
                now.naive_utc(),
            )
            .await;
        let mut newest = None;
        let closes: Vec<f64> = match bars {
            Ok(bars) => bars
                .iter()
                // Today's bar has not closed.
                .filter(|bar| bar.close_time.is_some_and(|at| at <= now.naive_utc()))
                .filter_map(|bar| {
                    let close = bar.close.to_plain_string().parse().ok()?;
                    newest = bar.close_time.map(|at| (at, close));
                    Some(close)
                })
                .collect(),
            Err(error) => {
                tracing::warn!("[Signals] daily bars unavailable: {error}");
                Vec::new()
            }
        };
        let trend = trend(&closes).unwrap_or_else(|| "BTC 日線趨勢：資料不足".into());
        let supply = self.reading().supply;
        // The newest closed daily bar, unless the backfill has fallen behind.
        let price = newest
            .filter(|(at, _)| now.naive_utc() - *at < chrono::Duration::days(1))
            .map(|(_, close)| close);
        let month = change(&supply, paper::DAYS).filter(|_| fresh(&supply, now));
        let today = now.date_naive();
        let usdt = paper::line(&self.paper_file, paper::USDT_RULE, today, month, price);
        let average = paper::line(
            &self.paper_file.with_file_name("ma150-paper.tsv"),
            paper::AVERAGE_RULE,
            today,
            paper::above_average(&closes, paper::AVERAGE_DAYS).filter(|_| price.is_some()),
            price,
        );
        let long_short = paper::line(
            &self.paper_file.with_file_name("ma50ls-paper.tsv"),
            paper::LONG_SHORT_RULE,
            today,
            paper::above_average(&closes, paper::SHORT_AVERAGE_DAYS).filter(|_| price.is_some()),
            price,
        );
        vec![trend, flow_line(&supply, now), usdt, average, long_short]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn series(amounts: &[f64]) -> Supply {
        amounts
            .iter()
            .enumerate()
            .map(|(day, amount)| (day as i64 * DAY, *amount))
            .collect()
    }

    fn at(day: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(day * DAY + 3600, 0).unwrap()
    }

    #[test]
    fn only_large_and_recent_moves_are_told() {
        let quiet = series(&[100.0; 8]);
        assert!(moves(&quiet, at(7)).is_empty());
        let mut amounts = [100.0; 8];
        amounts[7] = 98.0;
        let fall = series(&amounts);
        let keys: Vec<_> = moves(&fall, at(7)).into_iter().map(|m| m.0).collect();
        assert_eq!(keys, ["stablecoin:down:1d", "stablecoin:down:7d"]);
        assert!(moves(&fall, at(10)).is_empty());
        // A gap in the series gives no change rather than a wrong one.
        assert_eq!(change(&[(0, 100.0), (3 * DAY, 90.0)], 1), None);
    }

    #[test]
    fn the_summary_says_which_way_and_how_much() {
        let mut amounts = [1000e8; 8];
        amounts[6] = 1001e8;
        amounts[7] = 999.6e8;
        assert_eq!(
            flow_line(&series(&amounts), at(7)),
            "USDT 昨日減少 1.4 億、7 日減少 0.4 億"
        );
        assert_eq!(
            flow_line(&series(&[1000e8, 1002e8]), at(1)),
            "USDT 昨日增加 2.0 億、7 日無資料"
        );
        assert_eq!(
            flow_line(&series(&[1000e8; 8]), at(7)),
            "USDT 昨日持平、7 日持平"
        );
        assert!(flow_line(&series(&amounts), at(10)).contains("沒有最新資料"));
    }

    #[test]
    fn the_response_is_read() {
        let body = serde_json::json!([
            {"date": "86400", "totalCirculating": {"peggedUSD": 2.0}},
            {"date": "0", "totalCirculating": {"peggedUSD": 1.0}},
        ]);
        assert_eq!(parse(&body).unwrap(), [(0, 1.0), (DAY, 2.0)]);
        assert!(parse(&serde_json::json!({})).is_err());
    }

    #[test]
    fn the_trend_needs_both_averages() {
        assert_eq!(trend(&[1.0; 199]), None);
        let rising: Vec<f64> = (1..=200).map(f64::from).collect();
        assert!(trend(&rising).unwrap().contains("偏多"));
        let falling: Vec<f64> = rising.iter().rev().copied().collect();
        assert!(trend(&falling).unwrap().contains("偏空"));
    }
}
