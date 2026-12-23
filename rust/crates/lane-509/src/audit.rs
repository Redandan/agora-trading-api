//! `DecisionAuditWriter`: the rows this lane adds to `bt_decision_audit`. A failed write
//! is logged and never changes what the lane does.
//! With `runtime_evidence` set, rows that Java saves through `DecisionAuditWriter.save`
//! also get their sidecar.

use agora_trade::stamp;
use chrono::{NaiveDateTime, Utc};
use sqlx::MySqlPool;

use crate::evidence;
use crate::text::{truncate, Context};

/// Every column of a row except `id` and `event_time`.
#[derive(Clone, Debug)]
pub struct AuditRecord {
    pub event_type: &'static str,
    pub outcome: &'static str,
    pub strategy_id: Option<i64>,
    pub symbol: String,
    pub interval_code: Option<String>,
    pub bar_open_time: Option<NaiveDateTime>,
    pub blocker: Option<String>,
    pub reason: Option<String>,
    pub context: Context,
    pub live_signal_id: Option<i64>,
}

impl AuditRecord {
    pub(crate) fn stored_reason(&self) -> Option<String> {
        self.reason.as_ref().map(|reason| {
            if reason.encode_utf16().count() <= 500 {
                reason.clone()
            } else {
                format!("{}...", truncate(reason, 497))
            }
        })
    }

    pub(crate) fn context_json(&self) -> Option<String> {
        if self.context.is_empty() {
            return None;
        }
        serde_json::to_string(&self.context).ok()
    }
}

/// The id of the new row, or `None` when it could not be written.
pub(crate) async fn write(
    pool: &MySqlPool,
    record: &AuditRecord,
    runtime_evidence: bool,
) -> Option<u64> {
    let at = stamp(Utc::now().naive_utc());
    let result = sqlx::query(
        "INSERT INTO bt_decision_audit (event_time, strategy_id, symbol, interval_code, \
         bar_open_time, event_type, outcome, blocker, reason, context_json, live_signal_id) \
         VALUES (?,?,?,?,?,?,?,?,?,?,?)",
    )
    .bind(&at)
    .bind(record.strategy_id)
    .bind(&record.symbol)
    .bind(&record.interval_code)
    .bind(record.bar_open_time.map(stamp))
    .bind(record.event_type)
    .bind(record.outcome)
    .bind(&record.blocker)
    .bind(record.stored_reason())
    .bind(record.context_json())
    .bind(record.live_signal_id)
    .execute(pool)
    .await;
    match result {
        Ok(done) => {
            let id = done.last_insert_id();
            // These two are saved by the repository directly, without a sidecar.
            let direct = matches!(record.event_type, "SPOT_ENTRY_EVAL_V1" | "SPOT_FILL_V1");
            if runtime_evidence && !direct {
                evidence::write(pool, id, &at, record).await;
            }
            Some(id)
        }
        Err(error) => {
            tracing::warn!(event = record.event_type, %error, "[DecisionAudit] write failed");
            None
        }
    }
}
