//! `DecisionAuditWriter` and the evidence sidecar it triggers. Writing never fails the
//! caller: Java runs it on its own thread and swallows every error.
//!
//! The sidecar (`RuntimeDecisionEvidenceService#applyAudit`) scores, classifies and
//! previews an audit. A DRA context carries none of the inputs those rules look for, so
//! the score, policy and preview are the same for every DRA audit and are written out
//! here rather than ported as general rules.

use agora_core::dra;
use agora_core::time::NaiveDateTime;
use agora_trade::{stamp, Store};
use serde_json::{json, Map, Value};

use crate::error::LaneError;
use crate::sql::{ellipsis, object, render};
use crate::{Context, LaneEvent};

pub const LEDGER_STRATEGY_ID: i64 = -10001;

pub struct NewAudit {
    pub event_type: &'static str,
    pub outcome: &'static str,
    pub interval: Option<&'static str>,
    pub bar_open_time: Option<NaiveDateTime>,
    pub blocker: Option<String>,
    pub reason: Option<String>,
    pub context: Map<String, Value>,
    pub live_signal_id: Option<i64>,
}

impl NewAudit {
    fn new(event_type: &'static str, outcome: &'static str, context: Map<String, Value>) -> Self {
        NewAudit {
            event_type,
            outcome,
            interval: None,
            bar_open_time: None,
            blocker: None,
            reason: None,
            context,
            live_signal_id: None,
        }
    }

    pub fn entry_skip(
        bar_open_time: Option<NaiveDateTime>,
        blocker: String,
        reason: &str,
        context: Map<String, Value>,
        live_signal_id: Option<i64>,
    ) -> Self {
        NewAudit {
            interval: Some(dra::INTERVAL),
            bar_open_time,
            blocker: Some(blocker),
            reason: Some(reason.to_string()),
            live_signal_id,
            ..Self::new("ENTRY_SKIP", "BLOCKED", context)
        }
    }

    pub fn auto_trade_ok(live_signal_id: i64, context: Map<String, Value>) -> Self {
        NewAudit {
            live_signal_id: Some(live_signal_id),
            ..Self::new("AUTOTRADE_OK", "PASS", context)
        }
    }

    pub fn auto_trade_fail(reason: &str, context: Map<String, Value>) -> Self {
        NewAudit {
            reason: Some(reason.to_string()),
            ..Self::new("AUTOTRADE_FAIL", "ERROR", context)
        }
    }

    pub fn exit(live_signal_id: i64, reason: &str, context: Map<String, Value>) -> Self {
        NewAudit {
            reason: Some(reason.to_string()),
            live_signal_id: Some(live_signal_id),
            ..Self::new("EXIT", "INFO", context)
        }
    }

    pub fn quantity_correction(live_signal_id: i64, context: Map<String, Value>) -> Self {
        NewAudit {
            reason: Some("DRA_PROVIDER_PROVEN_ROUNDING_CORRECTION".to_string()),
            live_signal_id: Some(live_signal_id),
            ..Self::new("SPOT_QUANTITY_RECONCILED", "INFO", context)
        }
    }
}

pub async fn write<B>(context: &Context<B>, events: &mut Vec<LaneEvent>, audit: NewAudit) {
    let sidecar = context.config.runtime_evidence_enabled;
    record(context, events, audit, sidecar).await;
}

/// `SPOT_ENTRY_EVAL_V1` is saved directly, without a sidecar.
pub async fn write_entry_evaluation<B>(
    context: &Context<B>,
    events: &mut Vec<LaneEvent>,
    bar_open_time: NaiveDateTime,
    values: Map<String, Value>,
) {
    let audit = NewAudit {
        interval: Some(dra::INTERVAL),
        bar_open_time: Some(bar_open_time),
        reason: Some("FORWARD_ENTRY_EVALUATION".to_string()),
        ..NewAudit::new("SPOT_ENTRY_EVAL_V1", "INFO", values)
    };
    record(context, events, audit, false).await;
}

async fn record<B>(
    context: &Context<B>,
    events: &mut Vec<LaneEvent>,
    mut audit: NewAudit,
    sidecar: bool,
) {
    audit.reason = audit.reason.map(|reason| ellipsis(&reason, 500));
    let context_json = (!audit.context.is_empty()).then(|| render(&audit.context));
    events.push(LaneEvent {
        event_type: audit.event_type.to_string(),
        outcome: audit.outcome.to_string(),
        blocker: audit.blocker.clone(),
        reason: audit.reason.clone(),
        live_signal_id: audit.live_signal_id,
        context_json: context_json.clone(),
    });
    let now = context.now();
    let id = match insert(&context.store, &audit, context_json.as_deref(), now).await {
        Ok(id) => id,
        Err(error) => {
            tracing::warn!(
                "[DecisionAudit] write failed: event={} {error}",
                audit.event_type
            );
            return;
        }
    };
    if sidecar {
        if let Err(error) = evidence(&context.store, id, &audit, context_json.as_deref(), now).await
        {
            tracing::warn!("[RuntimeEvidence] write failed: decisionId={id} {error}");
        }
    }
}

async fn insert(
    store: &Store,
    audit: &NewAudit,
    context_json: Option<&str>,
    now: NaiveDateTime,
) -> Result<u64, LaneError> {
    let done = sqlx::query(
        "INSERT INTO bt_decision_audit (event_time, strategy_id, symbol, interval_code, \
         bar_open_time, event_type, outcome, blocker, reason, context_json, live_signal_id) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(stamp(now))
    .bind(LEDGER_STRATEGY_ID)
    .bind(dra::SYMBOL)
    .bind(audit.interval)
    .bind(audit.bar_open_time.map(stamp))
    .bind(audit.event_type)
    .bind(audit.outcome)
    .bind(audit.blocker.as_deref())
    .bind(audit.reason.as_deref())
    .bind(context_json)
    .bind(audit.live_signal_id)
    .execute(store.pool())
    .await?;
    Ok(done.last_insert_id())
}

fn as_text(value: Option<&Value>) -> Option<String> {
    let text = match value? {
        Value::String(text) => text.clone(),
        Value::Null => return None,
        other => other.to_string(),
    };
    (!text.trim().is_empty()).then_some(text)
}

fn selected_action(audit: &NewAudit) -> &'static str {
    match (audit.event_type, audit.outcome) {
        ("ENTRY_SKIP", _) | (_, "BLOCKED") => "BLOCK",
        ("AUTOTRADE_OK", _) => "EXECUTED_EXISTING_AUTOTRADE",
        ("AUTOTRADE_FAIL", _) | (_, "ERROR") => "ERROR",
        ("EXIT", _) => "EXIT_RECORDED",
        _ => "AUDIT_ONLY",
    }
}

async fn evidence(
    store: &Store,
    decision_id: u64,
    audit: &NewAudit,
    context_json: Option<&str>,
    now: NaiveDateTime,
) -> Result<(), LaneError> {
    let values = &audit.context;
    let side = as_text(values.get("side"));
    let blocker = audit.blocker.as_deref();
    let reason = audit.reason.as_deref();
    let blocker_reason = match (blocker, reason) {
        (None, None) => None,
        (None, Some(reason)) => Some(ellipsis(reason, 255)),
        (Some(blocker), reason) => Some(match reason.filter(|r| !r.trim().is_empty()) {
            None => ellipsis(blocker, 255),
            Some(reason) => ellipsis(&format!("{blocker}: {reason}"), 255),
        }),
    };
    let terminal = blocker
        .filter(|b| !b.trim().is_empty() && audit.event_type == "ENTRY_SKIP")
        .map(|b| ellipsis(b, 128));
    let selected = selected_action(audit);
    let order_sent = values
        .get("orderSent")
        .and_then(Value::as_bool)
        .unwrap_or(audit.event_type == "AUTOTRADE_OK");
    let execution_mode =
        as_text(values.get("executionMode")).unwrap_or_else(|| "NOT_EVALUATED".to_string());

    let tqs = json!({
        "version": "v0", "status": "DRY_RUN_SCORE", "qualityScore": 35,
        "tqsBand": "PROBE_DRY_RUN", "recommendedAction": "PROBE_DRY_RUN", "policy": "NOTIFY_ONLY",
        "scoreBreakdown": [
            {"name": "base", "delta": 50, "reason": "base dry-run candidate score"},
            {"name": "missing EV", "delta": -10, "reason": "EV pass evidence missing"},
            {"name": "missing ML/TQS feature", "delta": -5,
             "reason": "ML/TQS feature evidence incomplete"},
        ],
    });
    let not_evaluated = json!({"status": "NOT_EVALUATED"});
    let inputs = object([
        ("version", json!("v0")),
        ("autonomousExecutionEnabled", json!(false)),
        ("probePositionExecutorEnabled", json!(false)),
        ("eventType", json!(audit.event_type)),
        ("outcome", json!(audit.outcome)),
        ("blocker", json!(blocker)),
        ("terminalBlocker", json!(terminal)),
        ("freshnessState", json!("NOT_EVALUATED")),
        ("tqs", tqs.clone()),
        ("ev", not_evaluated.clone()),
        ("risk", not_evaluated.clone()),
        ("duplicateBar", json!(false)),
        ("dataFreshnessHardFail", json!(false)),
        ("exposureCapHit", json!(false)),
        ("dailyBreaker", json!(false)),
        ("eventRiskBlocked", json!(false)),
        ("ocoCapable", json!(false)),
        ("ocoHealthy", json!(true)),
        ("strategyNotifyOnly", json!(false)),
        ("strategyAllowlisted", json!(false)),
        (
            "orderSent",
            json!(order_sent && values.contains_key("orderSent")),
        ),
        ("qualityScore", json!(35)),
        ("tqsBand", json!("PROBE_DRY_RUN")),
        ("evPass", json!(false)),
    ]);
    let preview = object([
        ("version", json!("v0")),
        ("mode", json!("DRY_RUN_ONLY")),
        ("symbol", json!(dra::SYMBOL)),
        ("strategyId", json!(LEDGER_STRATEGY_ID)),
        (
            "side",
            json!(side
                .as_deref()
                .map_or_else(|| "LONG".to_string(), |s| s.trim().to_uppercase())),
        ),
        ("policyMode", json!("READ_ONLY")),
        ("qualityScore", json!(35)),
        ("tqsBand", json!("PROBE_DRY_RUN")),
        ("expectedR", json!(0.0)),
        ("autonomousExecutionEnabled", json!(false)),
        ("probePositionExecutorEnabled", json!(false)),
        ("orderSent", json!(false)),
        ("writesRuntimeEvidence", json!(false)),
        ("telegramSent", json!(false)),
        ("status", json!("SUPPRESSED")),
        ("probeNotionalUsdt", json!(0)),
        ("executionPreview", json!("NO_EXECUTION_PREVIEW")),
        ("entryPlan", json!({"status": "NOT_CREATED"})),
        ("ocoPlan", json!({"status": "NOT_CREATED"})),
        ("maxLossUsdt", json!(0)),
        ("estimatedRiskReward", json!(0)),
        ("capitalCapCheck", json!("UNKNOWN_AVAILABLE_USDT")),
        (
            "executionSuppressionReason",
            json!("OCO-capable path is not proven"),
        ),
    ]);

    let at = stamp(now);
    sqlx::query(
        "INSERT INTO bt_runtime_decision_evidence (decision_id, evidence_time, symbol, side, \
         strategy_id, interval_code, live_signal_id, signal_source, features_snapshot_json, \
         freshness_state, blocker_reason, tqs_json, policy_mode, policy_reason, \
         policy_inputs_json, selected_action, reason, exposure_snapshot_json, final_outcome, \
         decision, warnings_json, terminal_blocker, ev_result_json, tqs_result_json, \
         risk_gate_result_json, execution_preview_json, execution_mode, order_sent, \
         suppression_reason, intent_created, oco_plan_created, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 'NOT_EVALUATED', ?, ?, 'READ_ONLY', ?, ?, ?, ?, \
         '{\"status\":\"NOT_CAPTURED\"}', 'PENDING', ?, '{\"status\":\"NONE\"}', ?, \
         '{\"status\":\"NOT_EVALUATED\"}', ?, '{\"status\":\"NOT_EVALUATED\"}', ?, ?, ?, ?, 0, 0, \
         ?, ?)",
    )
    .bind(decision_id)
    .bind(&at)
    .bind(dra::SYMBOL)
    .bind(side)
    .bind(LEDGER_STRATEGY_ID)
    .bind(audit.interval)
    .bind(audit.live_signal_id)
    .bind(audit.event_type)
    .bind(context_json)
    .bind(blocker_reason)
    .bind(tqs.to_string())
    .bind("OCO-capable healthy protection path is not proven.")
    .bind(render(&inputs))
    .bind(selected)
    .bind(reason)
    .bind(selected)
    .bind(terminal.as_deref())
    .bind(tqs.to_string())
    .bind(render(&preview))
    .bind(execution_mode)
    .bind(order_sent)
    .bind(terminal.as_deref())
    .bind(&at)
    .bind(&at)
    .execute(store.pool())
    .await?;
    Ok(())
}
