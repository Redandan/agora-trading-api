//! One line of the shadow result file: what Rust would have written for a closed bar.

use chrono::NaiveDateTime;
use serde_json::{json, Value};

/// A `bt_decision_audit` row Rust would have written.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub event_type: String,
    pub outcome: String,
    pub blocker: Option<String>,
    pub reason: Option<String>,
    pub context: Value,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    /// `509` or `dra`.
    pub lane: String,
    pub strategy_id: Option<i64>,
    pub symbol: String,
    pub interval: String,
    pub bar_open_time: NaiveDateTime,
    pub recorded_at: NaiveDateTime,
    /// Why nothing was evaluated.
    pub skipped: Option<String>,
    pub error: Option<String>,
    /// Differences between the streamed bar and the stored one.
    pub input_notes: Vec<String>,
    pub rows: Vec<Row>,
    /// DRA only: the state hash after this bar.
    pub state_sha256: Option<String>,
}

const TIME: &str = "%Y-%m-%dT%H:%M:%S%.f";

impl Record {
    pub fn to_line(&self) -> String {
        let rows: Vec<Value> = self
            .rows
            .iter()
            .map(|row| {
                json!({"eventType": row.event_type, "outcome": row.outcome,
                       "blocker": row.blocker, "reason": row.reason, "context": row.context})
            })
            .collect();
        json!({
            "lane": self.lane,
            "strategyId": self.strategy_id,
            "symbol": self.symbol,
            "interval": self.interval,
            "barOpenTime": self.bar_open_time.format(TIME).to_string(),
            "recordedAt": self.recorded_at.format(TIME).to_string(),
            "skipped": self.skipped,
            "error": self.error,
            "inputNotes": self.input_notes,
            "stateSha256": self.state_sha256,
            "rows": rows,
        })
        .to_string()
    }

    pub fn from_line(line: &str) -> Option<Record> {
        let value: Value = serde_json::from_str(line).ok()?;
        let text = |node: &Value| node.as_str().map(str::to_string);
        let time = |node: &Value| NaiveDateTime::parse_from_str(node.as_str()?, TIME).ok();
        Some(Record {
            lane: text(&value["lane"])?,
            strategy_id: value["strategyId"].as_i64(),
            symbol: text(&value["symbol"])?,
            interval: text(&value["interval"])?,
            bar_open_time: time(&value["barOpenTime"])?,
            recorded_at: time(&value["recordedAt"])?,
            skipped: text(&value["skipped"]),
            error: text(&value["error"]),
            input_notes: value["inputNotes"]
                .as_array()?
                .iter()
                .filter_map(text)
                .collect(),
            state_sha256: text(&value["stateSha256"]),
            rows: value["rows"]
                .as_array()?
                .iter()
                .map(|row| {
                    Some(Row {
                        event_type: text(&row["eventType"])?,
                        outcome: text(&row["outcome"])?,
                        blocker: text(&row["blocker"]),
                        reason: text(&row["reason"]),
                        context: row["context"].clone(),
                    })
                })
                .collect::<Option<Vec<_>>>()?,
        })
    }
}
