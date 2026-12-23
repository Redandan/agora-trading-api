//! Reads bars and Java's rows, and runs the lanes' decision functions.

use std::collections::HashMap;

use agora_adapters::db::Kline;
use agora_adapters::market::ClosedBar;
use agora_core::dec::Dec;
use chrono::{NaiveDateTime, TimeDelta, Utc};
use serde_json::Value;
use sqlx::Row as _;

use crate::compare::JavaBar;
use crate::config::Settings;
use crate::record::{Record, Row};

/// One of the two series the lanes trade.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Series {
    /// Owner 509: Binance daily bars.
    Daily,
    /// DRA: OKX hourly bars.
    Hourly,
}

impl Series {
    pub const ALL: [Series; 2] = [Series::Daily, Series::Hourly];

    pub fn lane(self) -> &'static str {
        match self {
            Series::Daily => "509",
            Series::Hourly => "dra",
        }
    }

    fn key(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Series::Daily => ("BTCUSDT", "1d", "binance"),
            Series::Hourly => ("BTCUSDT", "1h", "okx"),
        }
    }
}

/// Closed bars seen on our own subscription, keyed by lane and open time.
pub type Streamed = HashMap<(&'static str, NaiveDateTime), ClosedBar>;

/// A stored bar.
#[derive(Clone, Debug)]
pub struct Stored {
    pub bar: Kline,
    pub volume: Dec,
}

pub(crate) fn stamp(value: NaiveDateTime) -> String {
    value.format("%Y-%m-%d %H:%M:%S%.6f").to_string()
}

fn moment(text: Option<String>) -> Option<NaiveDateTime> {
    NaiveDateTime::parse_from_str(&text?, "%Y-%m-%d %H:%M:%S%.f").ok()
}

/// Casts may arrive flagged as binary, so read the bytes.
fn column(row: &sqlx::mysql::MySqlRow, name: &str) -> Result<Option<String>, String> {
    let bytes: Option<Vec<u8>> = row.try_get_unchecked(name).map_err(|e| e.to_string())?;
    Ok(bytes.map(|bytes| String::from_utf8_lossy(&bytes).into_owned()))
}

/// Closed bars of a series opening in `[from, to]`, oldest first.
pub async fn stored_bars(
    settings: &Settings,
    series: Series,
    from: NaiveDateTime,
    to: NaiveDateTime,
) -> Result<Vec<Stored>, String> {
    let (symbol, interval, source) = series.key();
    let rows = sqlx::query(
        "SELECT CAST(open_time AS CHAR) AS open_time, CAST(close_time AS CHAR) AS close_time, \
         CAST(open_price AS CHAR) AS open_price, CAST(high_price AS CHAR) AS high_price, \
         CAST(low_price AS CHAR) AS low_price, CAST(close_price AS CHAR) AS close_price, \
         CAST(volume AS CHAR) AS volume FROM md_kline WHERE symbol = ? AND interval_code = ? \
         AND source = ? AND md_kline.open_time BETWEEN ? AND ? AND md_kline.close_time <= ? \
         ORDER BY md_kline.open_time",
    )
    .bind(symbol)
    .bind(interval)
    .bind(source)
    .bind(stamp(from))
    .bind(stamp(to))
    .bind(stamp(Utc::now().naive_utc()))
    .fetch_all(settings.db.pool())
    .await
    .map_err(|e| e.to_string())?;
    rows.iter()
        .map(|row| {
            let price = |name: &str| {
                column(row, name)?
                    .and_then(|text| Dec::parse(&text))
                    .ok_or_else(|| format!("md_kline {name} is unreadable"))
            };
            Ok(Stored {
                bar: Kline {
                    symbol: symbol.into(),
                    interval_code: interval.into(),
                    source: source.into(),
                    open_time: moment(column(row, "open_time")?),
                    close_time: moment(column(row, "close_time")?),
                    open: price("open_price")?,
                    high: price("high_price")?,
                    low: price("low_price")?,
                    close: price("close_price")?,
                },
                volume: price("volume")?,
            })
        })
        .collect()
}

fn java_types(series: Series) -> (&'static str, &'static str) {
    match series {
        Series::Daily => ("SIGNAL_EVAL", "SIGNAL_EVAL"),
        Series::Hourly => ("BTC_DRA_RUNTIME", "BTC_DRA_BLOCKED"),
    }
}

/// Java's rows for one bar, and when it wrote the first of them.
pub async fn java_bar(
    settings: &Settings,
    series: Series,
    open_time: NaiveDateTime,
) -> Result<(JavaBar, Option<NaiveDateTime>), String> {
    let (symbol, interval, _) = series.key();
    let (first, second) = java_types(series);
    // 509 rows carry the strategy; DRA rows do not.
    let strategy = (series == Series::Daily).then_some(settings.tv.strategy_id);
    let rows = sqlx::query(
        "SELECT CAST(event_time AS CHAR) AS event_time, CAST(event_type AS CHAR) AS event_type, \
         CAST(outcome AS CHAR) AS outcome, CAST(blocker AS CHAR) AS blocker, \
         CAST(reason AS CHAR) AS reason, CAST(context_json AS CHAR) AS context_json \
         FROM bt_decision_audit WHERE symbol = ? AND interval_code = ? AND bar_open_time = ? \
         AND event_type IN (?, ?) AND (? IS NULL OR strategy_id = ?) ORDER BY id",
    )
    .bind(symbol)
    .bind(interval)
    .bind(stamp(open_time))
    .bind(first)
    .bind(second)
    .bind(strategy)
    .bind(strategy)
    .fetch_all(settings.db.pool())
    .await
    .map_err(|e| e.to_string())?;
    let mut java = JavaBar::default();
    let mut written = None;
    for row in &rows {
        written = written.or(moment(column(row, "event_time")?));
        java.rows.push(Row {
            event_type: column(row, "event_type")?.unwrap_or_default(),
            outcome: column(row, "outcome")?.unwrap_or_default(),
            blocker: column(row, "blocker")?,
            reason: column(row, "reason")?,
            context: context(column(row, "context_json")?.as_deref()),
        });
    }
    if series == Series::Hourly {
        let snapshot = sqlx::query(
            "SELECT CAST(e.features_snapshot_json AS CHAR) AS snapshot \
             FROM bt_runtime_decision_evidence e JOIN bt_decision_audit a ON a.id = e.decision_id \
             WHERE a.symbol = ? AND a.interval_code = ? AND a.bar_open_time = ? \
             AND e.policy_mode = 'BTC_DAILY_REVERSAL_ACCUMULATION_V1' ORDER BY e.id DESC LIMIT 1",
        )
        .bind(symbol)
        .bind(interval)
        .bind(stamp(open_time))
        .fetch_optional(settings.db.pool())
        .await
        .map_err(|e| e.to_string())?;
        if let Some(row) = snapshot {
            java.state_sha256 = context(column(&row, "snapshot")?.as_deref())["stateAfterSha256"]
                .as_str()
                .map(str::to_string);
        }
    }
    Ok((java, written))
}

fn context(json: Option<&str>) -> Value {
    json.and_then(|text| serde_json::from_str(text).ok())
        .unwrap_or(Value::Null)
}

fn streamed_notes(series: Series, stored: &Stored, streamed: &Streamed) -> Vec<String> {
    let Some(open_time) = stored.bar.open_time else {
        return Vec::new();
    };
    let Some(seen) = streamed.get(&(series.lane(), open_time)) else {
        return Vec::new();
    };
    let bar = &stored.bar;
    [
        ("open", &seen.open, &bar.open),
        ("high", &seen.high, &bar.high),
        ("low", &seen.low, &bar.low),
        ("close", &seen.close, &bar.close),
    ]
    .into_iter()
    .filter(|(_, stream, table)| !stream.compare(table).is_eq())
    .map(|(name, stream, table)| {
        format!(
            "streamed {name} {} differs from stored {}",
            stream.to_plain_string(),
            table.to_plain_string()
        )
    })
    .collect()
}

/// What Rust would have written for one stored bar, one record per bar it covers (a DRA
/// catch-up covers several).
pub async fn shadow_bar(
    settings: &Settings,
    series: Series,
    stored: &Stored,
    streamed: &Streamed,
) -> Vec<Record> {
    let Some(open_time) = stored.bar.open_time else {
        return Vec::new();
    };
    let (symbol, interval, source) = series.key();
    let mut record = Record {
        lane: series.lane().into(),
        strategy_id: (series == Series::Daily).then_some(settings.tv.strategy_id),
        symbol: symbol.into(),
        interval: interval.into(),
        bar_open_time: open_time,
        recorded_at: Utc::now().naive_utc(),
        skipped: None,
        error: None,
        input_notes: streamed_notes(series, stored, streamed),
        rows: Vec::new(),
        state_sha256: None,
    };
    let close_time = stored.bar.close_time.unwrap_or(open_time);
    match series {
        Series::Daily => {
            let bar = agora_lane_509::Bar {
                symbol: symbol.into(),
                interval_code: interval.into(),
                source: source.into(),
                open_time,
                close_time,
                high: stored.bar.high.clone(),
                low: stored.bar.low.clone(),
                close: stored.bar.close.clone(),
                volume: stored.volume.clone(),
            };
            match agora_lane_509::decide(settings.db.pool(), &settings.tv, &bar).await {
                Ok(decision) => {
                    record.skipped = decision.skipped.map(str::to_string);
                    record.error = decision.audit_error;
                    record.rows = decision
                        .audits
                        .into_iter()
                        .filter(|audit| audit.record.bar_open_time == Some(open_time))
                        .map(|audit| {
                            let row = audit.record;
                            Row {
                                event_type: row.event_type.into(),
                                outcome: row.outcome.into(),
                                blocker: row.blocker.clone(),
                                reason: row.stored_reason(),
                                context: context(row.context_json().as_deref()),
                            }
                        })
                        .collect();
                }
                Err(error) => record.error = Some(error.to_string()),
            }
            vec![record]
        }
        Series::Hourly => {
            // Java's own write time where it has one, otherwise just after the close.
            let now = match java_bar(settings, series, open_time).await {
                Ok((_, written)) => written,
                Err(_) => None,
            }
            .unwrap_or(close_time + TimeDelta::seconds(5));
            let plan = agora_lane_dra::replan_closed_bar(
                settings.db.pool(),
                &settings.dra,
                &stored.bar,
                now,
            )
            .await;
            let plan = match plan {
                Ok(plan) => plan,
                Err(error) => {
                    record.error = Some(format!("{}: {}", error.class, error.message));
                    return vec![record];
                }
            };
            if plan.records.is_empty() {
                record.skipped = Some("NOTHING_TO_WRITE".into());
                return vec![record];
            }
            let mut records: Vec<Record> = Vec::new();
            for planned in plan.records {
                if records.last().map(|r| r.bar_open_time) != Some(planned.bar_open_time) {
                    records.push(Record {
                        bar_open_time: planned.bar_open_time,
                        ..record.clone()
                    });
                }
                let last = records.last_mut().expect("pushed above");
                last.rows.push(Row {
                    event_type: planned.event_type.into(),
                    outcome: planned.outcome.into(),
                    blocker: planned.blocker,
                    reason: Some(planned.audit_reason),
                    context: context(Some(&planned.context_json)),
                });
                last.state_sha256 = planned.state_sha256;
            }
            records
        }
    }
}
