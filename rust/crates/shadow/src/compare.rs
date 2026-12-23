//! Matches the shadow file against what Java wrote for the same bars, and counts the
//! consecutive days without a difference.

use std::collections::{BTreeMap, BTreeSet};

use chrono::NaiveDate;
use serde_json::Value;

use crate::record::{Record, Row};

/// What Java stored for one bar.
#[derive(Clone, Debug, Default)]
pub struct JavaBar {
    pub rows: Vec<Row>,
    pub state_sha256: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Difference {
    pub lane: String,
    pub bar: String,
    pub what: String,
}

#[derive(Clone, Debug, Default)]
pub struct Summary {
    pub bars: usize,
    pub differences: Vec<Difference>,
    /// Longest run of calendar days that all had bars and no difference.
    pub clean_days: usize,
    /// DRA state hashes on consecutive days differed at least once in the clean bars.
    pub dra_crossed_a_day: bool,
}

impl Summary {
    /// The P4 completion condition of the rewrite plan.
    pub fn meets_p4(&self) -> bool {
        self.clean_days >= 14 && self.dra_crossed_a_day
    }
}

/// MySQL keeps a JSON column's decimals as doubles (`91700.00000000` reads back as
/// `91700.0`), so numbers are compared as doubles.
fn same_json(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(a), Value::Number(b)) => {
            a == b || a.as_f64().is_some() && a.as_f64() == b.as_f64()
        }
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same_json(a, b))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(key, a)| b.get(key).is_some_and(|b| same_json(a, b)))
        }
        _ => a == b,
    }
}

fn same_row(a: &Row, b: &Row) -> bool {
    a.event_type == b.event_type
        && a.outcome == b.outcome
        && a.blocker == b.blocker
        && a.reason == b.reason
        && same_json(&a.context, &b.context)
}

fn describe(row: &Row) -> String {
    format!("{} {}", row.event_type, row.outcome)
}

/// The differences for one bar. Java may have stored the same row more than once after a
/// restart; repeats are not differences.
pub fn differences(shadow: &Record, java: &JavaBar) -> Vec<String> {
    let mut found = Vec::new();
    if let Some(error) = &shadow.error {
        found.push(format!("shadow failed: {error}"));
    }
    found.extend(shadow.input_notes.iter().cloned());
    for row in &shadow.rows {
        if java.rows.iter().any(|other| same_row(row, other)) {
            continue;
        }
        let near = java
            .rows
            .iter()
            .find(|other| other.event_type == row.event_type);
        found.push(match near {
            None => format!("Java has no {}", describe(row)),
            Some(other) => format!(
                "{} differs: rust={} {:?} {:?} {} java={} {:?} {:?} {}",
                row.event_type,
                row.outcome,
                row.blocker,
                row.reason,
                row.context,
                other.outcome,
                other.blocker,
                other.reason,
                other.context
            ),
        });
    }
    for row in &java.rows {
        let covered = shadow
            .rows
            .iter()
            .any(|other| other.event_type == row.event_type);
        if !covered {
            found.push(format!("only Java has {}", describe(row)));
        }
    }
    if shadow.lane == "dra" && shadow.state_sha256 != java.state_sha256 {
        found.push(format!(
            "state hash differs: rust={:?} java={:?}",
            shadow.state_sha256, java.state_sha256
        ));
    }
    found
}

pub fn summarize(bars: &[(Record, JavaBar)]) -> Summary {
    let mut summary = Summary::default();
    let mut days: BTreeMap<NaiveDate, bool> = BTreeMap::new();
    let mut states: BTreeMap<NaiveDate, BTreeSet<&str>> = BTreeMap::new();
    for (shadow, java) in bars {
        summary.bars += 1;
        let found = differences(shadow, java);
        let day = shadow.bar_open_time.date();
        let clean = days.entry(day).or_insert(true);
        *clean &= found.is_empty();
        if shadow.lane == "dra" && found.is_empty() {
            if let Some(hash) = &shadow.state_sha256 {
                states.entry(day).or_default().insert(hash);
            }
        }
        summary
            .differences
            .extend(found.into_iter().map(|what| Difference {
                lane: shadow.lane.clone(),
                bar: shadow.bar_open_time.to_string(),
                what,
            }));
    }
    let mut run = 0;
    let mut previous: Option<NaiveDate> = None;
    for (day, clean) in &days {
        let follows = previous.and_then(|p| p.succ_opt()) == Some(*day);
        run = match (*clean, follows) {
            (false, _) => 0,
            (true, true) => run + 1,
            (true, false) => 1,
        };
        summary.clean_days = summary.clean_days.max(run);
        previous = Some(*day);
    }
    summary.dra_crossed_a_day = states.iter().any(|(day, hashes)| {
        day.succ_opt()
            .and_then(|next| states.get(&next))
            .is_some_and(|next| next != hashes)
    });
    summary
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn record(day: u32, lane: &str, hash: &str) -> (Record, JavaBar) {
        let row = Row {
            event_type: "SIGNAL_EVAL".into(),
            outcome: "HOLD".into(),
            blocker: None,
            reason: Some("r".into()),
            context: json!({"a": 1.5, "b": "x"}),
        };
        let at = NaiveDate::from_ymd_opt(2027, 1, day)
            .and_then(|d| d.and_hms_opt(0, 0, 0))
            .expect("date");
        let shadow = Record {
            lane: lane.into(),
            strategy_id: Some(1),
            symbol: "BTCUSDT".into(),
            interval: "1d".into(),
            bar_open_time: at,
            recorded_at: at,
            skipped: None,
            error: None,
            input_notes: Vec::new(),
            rows: vec![row.clone()],
            state_sha256: (lane == "dra").then(|| hash.to_string()),
        };
        let java = JavaBar {
            // Stored twice after a restart, keys in another order.
            rows: vec![
                Row {
                    context: serde_json::from_str(r#"{"b":"x","a":1.5}"#).expect("json"),
                    ..row.clone()
                },
                row,
            ],
            state_sha256: shadow.state_sha256.clone(),
        };
        (shadow, java)
    }

    #[test]
    fn fourteen_clean_days_with_a_state_change_meet_p4() {
        let bars: Vec<_> = (1..=14)
            .map(|day| record(day, "dra", if day < 7 { "a" } else { "b" }))
            .collect();
        let summary = summarize(&bars);
        assert_eq!(summary.differences, Vec::new());
        assert_eq!(summary.clean_days, 14);
        assert!(summary.meets_p4());
    }

    #[test]
    fn a_difference_or_a_missing_day_restarts_the_count() {
        let mut bars: Vec<_> = (1..=14).map(|day| record(day, "509", "")).collect();
        bars[7].1.rows.clear();
        let summary = summarize(&bars);
        assert_eq!(summary.clean_days, 7);
        assert_eq!(summary.differences.len(), 1);
        assert!(!summary.meets_p4());

        bars.remove(7);
        assert_eq!(summarize(&bars).clean_days, 7);
    }

    #[test]
    fn numbers_match_as_mysql_returns_them() {
        let parse = |text: &str| serde_json::from_str::<Value>(text).expect("json");
        assert!(same_json(&parse("[91700.00000000]"), &parse("[91700.0]")));
        assert!(!same_json(&parse("[91700.1]"), &parse("[91700.0]")));
    }

    #[test]
    fn a_line_survives_the_round_trip() {
        let (shadow, _) = record(1, "dra", "a");
        assert_eq!(Record::from_line(&shadow.to_line()), Some(shadow));
    }
}
