//! `RuntimeDecisionEvidenceService#applyAudit`: the sidecar row in
//! `bt_runtime_decision_evidence` that `DecisionAuditWriter.save` adds to an audit row
//! when `trading.runtime-evidence.enabled` is true. A failed write is logged and changes
//! nothing else.
//!
//! This lane's audits never carry `ocoCapable` or `ocoPlanCreated`, so the autopilot
//! policy stops at its OCO check and the execution preview is always suppressed. The
//! rules behind that check are not ported.

use agora_core::dec::Dec;
use serde_json::{json, Map, Number, Value};
use sqlx::MySqlPool;

use crate::audit::AuditRecord;
use crate::text::{truncate, Context};

/// `substring(0, max - 3) + "..."`.
pub(crate) fn ellipsis(value: &str, max: usize) -> String {
    if value.encode_utf16().count() <= max {
        value.to_string()
    } else {
        format!("{}...", truncate(value, max - 3))
    }
}

/// Jackson's `readTree` holds every number with a fraction or exponent as a `double`.
fn doubles(value: &Value) -> Value {
    match value {
        Value::Number(number) => {
            let text = number.to_string();
            match text.parse::<f64>().ok().and_then(Number::from_f64) {
                Some(double) if text.contains(['.', 'e', 'E']) => Value::Number(double),
                _ => value.clone(),
            }
        }
        Value::Array(items) => items.iter().map(doubles).collect(),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, value)| (key.clone(), doubles(value)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// `JsonNode.asText()` of a present, non-null node.
fn as_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        Value::Bool(flag) => flag.to_string(),
        _ => String::new(),
    }
}

fn first_text(context: &Context, keys: &[&str]) -> Option<String> {
    keys.iter()
        .filter_map(|key| context.get(*key))
        .map(as_text)
        .find(|text| !text.trim().is_empty())
}

fn first_double(context: &Context, keys: &[&str]) -> Option<f64> {
    keys.iter()
        .filter_map(|key| context.get(*key))
        .find_map(|value| match value {
            Value::Number(number) => number.as_f64(),
            Value::String(text) => text.trim().parse().ok(),
            _ => None,
        })
}

fn first_decimal(context: &Context, keys: &[&str]) -> Option<Dec> {
    keys.iter()
        .filter_map(|key| context.get(*key))
        .find_map(|value| match value {
            Value::Number(number) => Dec::parse(&number.to_string()),
            Value::String(text) => Dec::parse(text),
            _ => None,
        })
}

fn first_boolean(context: &Context, keys: &[&str]) -> Option<bool> {
    keys.iter()
        .filter_map(|key| context.get(*key))
        .find_map(|value| match value {
            Value::Bool(flag) => Some(*flag),
            Value::String(text) if text.eq_ignore_ascii_case("true") || text == "1" => Some(true),
            Value::String(text) if text.eq_ignore_ascii_case("false") || text == "0" => Some(false),
            _ => None,
        })
}

fn is_true(context: &Context, key: &str) -> bool {
    first_boolean(context, &[key]) == Some(true)
}

/// The `bool` helpers of the policy and the scorer, which trim text first.
fn flag(context: &Context, key: &str) -> bool {
    context.get(key).is_some_and(|value| {
        let text = as_text(value);
        text.trim().eq_ignore_ascii_case("true") || text.trim() == "1"
    })
}

fn contains(value: Option<&str>, needle: &str) -> bool {
    value.is_some_and(|value| value.to_lowercase().contains(&needle.to_lowercase()))
}

fn copy(context: &Context, keys: &[&str]) -> Context {
    keys.iter()
        .filter_map(|key| Some((key.to_string(), context.get(*key)?.clone())))
        .collect()
}

fn or_status(mut map: Context, status: &str) -> Context {
    if map.is_empty() {
        map.insert("status".into(), status.into());
    }
    map
}

fn blank(value: Option<&str>) -> bool {
    value.is_none_or(|value| value.trim().is_empty())
}

fn terminal_blocker(record: &AuditRecord, reason: &str, context: &Context) -> Option<String> {
    if let Some(explicit) = first_text(context, &["terminalBlocker", "terminal_blocker"]) {
        return (!explicit.eq_ignore_ascii_case("NONE")).then_some(explicit);
    }
    let blocker = record.blocker.as_deref()?;
    if blocker.trim().is_empty() {
        return None;
    }
    let mode = first_text(context, &["fearGreedFilterState", "fearGreedFilterMode"]);
    let warning_only = (blocker.eq_ignore_ascii_case("FearGreedWarnOnlyDryRun")
        || reason.contains("FearGreedFilterWarnOnly")
        || reason.contains("FearGreed WARN_ONLY")
        || mode.is_some_and(|mode| mode.eq_ignore_ascii_case("WARN_ONLY")))
        && !is_true(context, "fearGreedHardBlock");
    let terminal = matches!(record.event_type, "FILTER_BLOCK" | "ENTRY_SKIP");
    (!warning_only && terminal).then(|| ellipsis(blocker, 128))
}

fn selected_action(record: &AuditRecord, context: &Context) -> String {
    if let Some(explicit) = first_text(context, &["selectedAction", "selected_action"]) {
        return explicit;
    }
    let (event, outcome) = (record.event_type, record.outcome);
    if matches!(event, "FILTER_BLOCK" | "ENTRY_SKIP") || outcome == "BLOCKED" {
        "BLOCK"
    } else if event == "AUTOTRADE_OK" {
        "EXECUTED_EXISTING_AUTOTRADE"
    } else if event == "AUTOTRADE_FAIL" || outcome == "ERROR" {
        "ERROR"
    } else if event == "EXIT" {
        "EXIT_RECORDED"
    } else if event == "EXIT_ADJUST" {
        "RISK_REVIEW_RECORDED"
    } else if event == "SIGNAL_EVAL" {
        let side = first_text(context, &["side", "direction", "signalSide"]).unwrap_or_default();
        match side.to_uppercase().as_str() {
            "BUY" | "LONG" => "SIGNAL_EVAL_BUY",
            "SELL" | "SHORT" => "SIGNAL_EVAL_SELL",
            "HOLD" | "WAIT" => "WAIT",
            _ => "EVALUATED_ONLY",
        }
    } else {
        "AUDIT_ONLY"
    }
    .to_string()
}

/// `canonicalExecutionMode`. Java hashes names over 32 characters; this lane writes none.
fn execution_mode(context: &Context) -> String {
    let Some(explicit) = first_text(context, &["executionMode", "execution_mode"]) else {
        let shadow = is_true(context, "notify_only") || is_true(context, "dry_run");
        return if shadow { "SHADOW" } else { "NOT_EVALUATED" }.to_string();
    };
    let upper = explicit.trim().to_uppercase();
    let normalized = upper
        .split(|c: char| !c.is_ascii_uppercase() && !c.is_ascii_digit())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("_");
    match normalized.as_str() {
        "" => "NOT_EVALUATED".to_string(),
        "LOCAL_TRADINGVIEW_PARITY_EVALUATION" => "LOCAL_TV_PARITY_EVAL".to_string(),
        "LOCAL_TRADINGVIEW_PARITY_EXECUTION" => "LOCAL_TV_PARITY_EXEC".to_string(),
        _ => normalized,
    }
}

/// `TradeQualityEngine.scoreJsonV0`. `context` already holds the audit's own columns.
fn trade_quality(context: &Context, terminal: Option<&str>) -> Value {
    let text = |keys: &[&str]| first_text(context, keys);
    let result = |score: i32, band: &str, policy: &str, breakdown: Vec<Value>| {
        json!({
            "version": "v0", "status": "DRY_RUN_SCORE", "qualityScore": score, "tqsBand": band,
            "recommendedAction": band, "policy": policy, "scoreBreakdown": breakdown,
        })
    };
    let part = |name: &str, delta: i32, reason: &str| json!({"name": name, "delta": delta, "reason": reason});
    let block = |name: &str, reason: &str| {
        result(0, "BLOCK", "DRY_RUN_ONLY", vec![part(name, -50, reason)])
    };
    if contains(terminal, "DataFreshnessGuard")
        || contains(
            text(&["freshnessState", "dataFreshnessState"]).as_deref(),
            "DATA_FRESHNESS",
        )
    {
        return block("DataFreshness hard fail", "terminal safety block");
    }
    if contains(terminal, "DuplicateBar") {
        return block(
            "DuplicateBar terminal block",
            "same strategy/symbol/interval/bar already processed",
        );
    }
    if contains(terminal, "ExposureOptimizer")
        || contains(text(&["riskGateResult"]).as_deref(), "EXPOSURE_ABOVE_CAP")
    {
        return block("Exposure above cap", "exposure safety block");
    }

    let mut score = 50;
    let mut breakdown = vec![part("base", 50, "base dry-run candidate score")];
    let mut apply = |delta: i32, name: &str, reason: &str| {
        score += delta;
        breakdown.push(part(name, delta, reason));
    };
    if text(&["ev_reason"]).is_some_and(|r| r.eq_ignore_ascii_case("pass"))
        || flag(context, "candidateContinuedToEv")
    {
        apply(10, "ExpectedValueGate pass", "candidate continued to EV");
    } else {
        apply(-10, "missing EV", "EV pass evidence missing");
    }
    if flag(context, "strategyAllowlisted") || flag(context, "strategyAllowlistedForTinyLive") {
        apply(
            5,
            "strategy allowlisted",
            "strategy is in controlled rollout allowlist",
        );
    }
    if flag(context, "ocoCapable") || flag(context, "ocoPlanCreated") {
        apply(5, "OCO-capable path", "TP/SL/OCO plan evidence present");
    }
    if flag(context, "fearGreedWarning")
        || text(&["fearGreedFilterState", "fearGreedFilterMode"])
            .is_some_and(|mode| mode.eq_ignore_ascii_case("WARN_ONLY"))
    {
        apply(
            -10,
            "FearGreed warning",
            "warning-only penalty, not terminal blocker",
        );
    }
    let has_feature = ["score", "nnOutput", "qualityScore"]
        .iter()
        .any(|key| context.get(*key).is_some_and(|value| !value.is_null()));
    if !flag(context, "mlFeatureAvailable") && !has_feature {
        apply(
            -5,
            "missing ML/TQS feature",
            "ML/TQS feature evidence incomplete",
        );
    }
    let bounded = score.clamp(0, 100);
    let band = match bounded {
        ..=24 => "BLOCK",
        25..=49 => "PROBE_DRY_RUN",
        50..=69 => "SMALL_DRY_RUN",
        _ => "CAPPED_SMALL_DRY_RUN",
    };
    result(bounded, band, "NOTIFY_ONLY", breakdown)
}

/// The columns derived from an audit row, apart from its id and time.
struct Evidence {
    symbol: Option<String>,
    side: Option<String>,
    signal_source: String,
    features: Option<String>,
    freshness: String,
    blocker_reason: Option<String>,
    tqs: String,
    policy_mode: String,
    policy_reason: String,
    policy_inputs: String,
    selected_action: String,
    reason: Option<String>,
    exposure: String,
    oco_order_list_id: Option<String>,
    final_outcome: String,
    score: Option<f64>,
    threshold: Option<f64>,
    decision: String,
    warnings: String,
    terminal_blocker: Option<String>,
    fear_greed_mode: Option<String>,
    ev_result: String,
    risk_result: String,
    preview: String,
    execution_mode: String,
    order_sent: bool,
    suppression_reason: Option<String>,
    intent_created: bool,
    oco_plan_created: bool,
}

fn apply_audit(record: &AuditRecord) -> Evidence {
    let context = match doubles(&Value::Object(record.context.clone())) {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    let context = &context;
    let reason = record.stored_reason();
    let reason_text = reason.as_deref().unwrap_or_default();
    let blocker = record.blocker.as_deref();

    let symbol = (!record.symbol.trim().is_empty()).then(|| record.symbol.trim().to_uppercase());
    let side = first_text(context, &["side", "direction", "signalSide"]);
    let freshness = first_text(
        context,
        &["freshnessState", "dataFreshnessState", "freshness_state"],
    )
    .unwrap_or_else(|| {
        if blocker.is_some_and(|b| b.eq_ignore_ascii_case("DataFreshnessGuard")) {
            "BLOCKED_BY_DATA_FRESHNESS_GUARD".into()
        } else {
            "NOT_EVALUATED".into()
        }
    });
    let blocker_reason = match (blocker, reason.as_deref()) {
        (None, None) => None,
        (None, Some(reason)) => Some(ellipsis(reason, 255)),
        (Some(blocker), reason) => Some(match reason.filter(|r| !blank(Some(r))) {
            None => ellipsis(blocker, 255),
            Some(reason) => ellipsis(&format!("{blocker}: {reason}"), 255),
        }),
    };
    let terminal = terminal_blocker(record, reason_text, context);
    let selected = selected_action(record, context);

    let mut scored = context.clone();
    for (key, value) in [
        ("eventType", Some(record.event_type)),
        ("outcome", Some(record.outcome)),
        ("blocker", blocker),
        ("reason", reason.as_deref()),
    ] {
        let entry = scored.entry(key.to_string()).or_insert(Value::Null);
        if entry.is_null() {
            *entry = value.into();
        }
    }
    let tqs = trade_quality(&scored, terminal.as_deref().or(blocker));

    let warnings = or_status(
        copy(
            context,
            &[
                "fearGreedWarning",
                "fearGreedFilterState",
                "fearGreedCondition",
                "warnings",
                "candidateContinuedToEv",
                "candidateContinuedToTqs",
            ],
        ),
        "NONE",
    );
    let ev = or_status(
        copy(
            context,
            &[
                "expected_r",
                "min_expected_r",
                "ev_reason",
                "gate_enabled",
                "candidateContinuedToEv",
            ],
        ),
        "NOT_EVALUATED",
    );
    let mut risk = copy(
        context,
        &[
            "riskGateResult",
            "exposureBefore",
            "exposureAfter",
            "actualExposure",
            "actualExposurePct",
            "eventRiskLevel",
            "dailyLossGuard",
        ],
    );
    if let Some(blocker) = blocker.filter(|b| {
        [
            "DailyLossGuard",
            "EventRiskControl",
            "ExposureOptimizer",
            "EntryDedup",
        ]
        .iter()
        .any(|risk| b.eq_ignore_ascii_case(risk))
    }) {
        risk.insert("blocker".into(), blocker.into());
        risk.insert(
            "reason".into(),
            if blank(Some(reason_text)) {
                "".into()
            } else {
                reason_text.into()
            },
        );
    }
    let risk = Value::Object(or_status(risk, "NOT_EVALUATED")).to_string();
    let exposure = or_status(
        copy(
            context,
            &[
                "capital",
                "capitalUsdt",
                "actualExposure",
                "actualExposureUsdt",
                "actualExposurePct",
                "actualExposureCapPct",
                "openMaxLoss",
                "openMaxLossUsdt",
                "openMaxLossCapUsdt",
                "candidateMaxLossUsdt",
                "maxLossIfWrongUsdt",
                "projectedOpenMaxLossUsdt",
                "maxLossCapRemainingUsdt",
                "maxLossSnapshot",
                "freeUsdt",
                "exposureBefore",
                "exposureAfter",
                "dailyCapScope",
                "dailyCapUsed",
                "dailyCapLimit",
                "dailyCapRemaining",
                "dailyCapCountSinceUtc",
                "shadowDailyCapUsed",
                "shadowDailyCapLimit",
                "shadowDailyCapRemaining",
                "dailyCapSnapshot",
            ],
        ),
        "NOT_CAPTURED",
    );

    let explicit_order_sent = first_boolean(context, &["orderSent", "order_sent"]);
    let suppression_reason = first_text(context, &["suppressionReason", "suppression_reason"])
        .or_else(|| is_true(context, "notify_only").then(|| "SHADOW_MODE".into()))
        .or_else(|| is_true(context, "dry_run").then(|| "DRY_RUN_ONLY".into()))
        .or_else(|| terminal.clone());

    // `AutopilotPolicyService.decide`, up to its OCO check.
    let ev = Value::Object(ev);
    let ev_text = ev.to_string();
    let terminal_ref = terminal.as_deref();
    let duplicate = contains(terminal_ref, "DuplicateBar") || contains(blocker, "DuplicateBar");
    let stale = contains(terminal_ref, "DataFreshnessGuard")
        || contains(Some(&freshness), "DATA_FRESHNESS");
    let exposure_cap =
        contains(terminal_ref, "ExposureOptimizer") || contains(Some(&risk), "EXPOSURE_ABOVE_CAP");
    let daily = contains(terminal_ref, "DailyLossGuard") || contains(blocker, "DailyLossGuard");
    let event_risk =
        contains(terminal_ref, "EventRiskControl") || contains(blocker, "EventRiskControl");
    let oco_healthy =
        !contains(Some(&risk), "OCO_SYNC_ERROR") && !contains(Some(&risk), "OCO_MISSING");
    let score = tqs["qualityScore"].as_i64().unwrap_or(0);
    let band = tqs["tqsBand"].as_str().unwrap_or_default().to_string();
    let ev_pass = ev["ev_reason"]
        .as_str()
        .is_some_and(|r| r.eq_ignore_ascii_case("pass"))
        || flag(context, "candidateContinuedToEv");
    let inputs = json!({
        "version": "v0",
        "autonomousExecutionEnabled": false,
        "probePositionExecutorEnabled": false,
        "eventType": record.event_type,
        "outcome": record.outcome,
        "blocker": blocker,
        "terminalBlocker": terminal,
        "freshnessState": freshness,
        "tqs": tqs,
        "ev": ev,
        "risk": serde_json::from_str::<Value>(&risk).unwrap_or(Value::Null),
        "duplicateBar": duplicate,
        "dataFreshnessHardFail": stale,
        "exposureCapHit": exposure_cap,
        "dailyBreaker": daily,
        "eventRiskBlocked": event_risk,
        "ocoCapable": false,
        "ocoHealthy": oco_healthy,
        "strategyNotifyOnly": flag(context, "notify_only")
            || context.get("executionMode").map(as_text)
                .is_some_and(|mode| mode.eq_ignore_ascii_case("SHADOW")),
        "strategyAllowlisted": flag(context, "strategyAllowlisted")
            || flag(context, "strategyAllowlistedForTinyLive"),
        "orderSent": flag(context, "orderSent"),
        "qualityScore": score,
        "tqsBand": band,
        "evPass": ev_pass,
    });
    let (computed_mode, computed_reason) = if daily {
        (
            "HALT_TRADING",
            "Daily breaker is active; dry-run policy halts entries.",
        )
    } else if stale {
        ("BLOCK", "DataFreshness hard fail blocks candidate.")
    } else if duplicate {
        (
            "BLOCK",
            "DuplicateBar remains a terminal duplicate-candidate block.",
        )
    } else if exposure_cap {
        ("BLOCK", "Exposure cap/risk gate blocks new entry.")
    } else if event_risk {
        (
            "ALLOW_RISK_REDUCING_ONLY",
            "Event risk blocks additive entries; only risk-reducing actions allowed.",
        )
    } else {
        (
            "READ_ONLY",
            "OCO-capable healthy protection path is not proven.",
        )
    };
    let policy_mode = first_text(context, &["runtimeEvidencePolicyMode"])
        .unwrap_or_else(|| computed_mode.to_string());
    let policy_reason = first_text(context, &["runtimeEvidencePolicyReason"])
        .unwrap_or_else(|| computed_reason.to_string());

    // `ProbePositionExecutorDryRunService`, the suppressed preview.
    let preview_exposure = contains(Some(&risk), "EXPOSURE_ABOVE_CAP");
    let preview_daily = contains(Some(&risk), "DailyLossGuard")
        || contains(blocker_reason.as_deref(), "DailyLossGuard");
    let preview_duplicate = contains(terminal_ref, "DuplicateBar")
        || contains(blocker_reason.as_deref(), "DuplicateBar");
    let mode = policy_mode.trim().to_uppercase();
    let suppression = if preview_duplicate {
        "duplicate bar terminal blocker"
    } else if stale {
        "data freshness hard fail"
    } else if preview_daily {
        "daily breaker active"
    } else if preview_exposure {
        "exposure cap hit"
    } else if mode == "BLOCK" {
        "policy BLOCK"
    } else if !oco_healthy {
        "OCO health is not clean"
    } else {
        "OCO-capable path is not proven"
    };
    let capital = if preview_exposure {
        "BLOCKED_EXPOSURE_CAP"
    } else {
        match first_decimal(context, &["availableUsdt", "freeUsdt"]) {
            None => "UNKNOWN_AVAILABLE_USDT",
            Some(usdt) if usdt.is_negative() => "BLOCKED_INSUFFICIENT_USDT",
            Some(_) => "PASS",
        }
    };
    let preview = json!({
        "version": "v0",
        "mode": "DRY_RUN_ONLY",
        "symbol": symbol.clone().unwrap_or_else(|| "BTCUSDT".into()),
        "strategyId": record.strategy_id.unwrap_or(574),
        "side": side.as_deref().map_or_else(|| "LONG".into(), |s| s.trim().to_uppercase()),
        "policyMode": mode,
        "qualityScore": score,
        "tqsBand": band,
        "expectedR": first_double(ev.as_object().unwrap_or(&Map::new()), &["expected_r"])
            .unwrap_or(0.0),
        "autonomousExecutionEnabled": false,
        "probePositionExecutorEnabled": false,
        "orderSent": false,
        "writesRuntimeEvidence": false,
        "telegramSent": false,
        "status": "SUPPRESSED",
        "probeNotionalUsdt": 0,
        "executionPreview": "NO_EXECUTION_PREVIEW",
        "entryPlan": {"status": "NOT_CREATED"},
        "ocoPlan": {"status": "NOT_CREATED"},
        "maxLossUsdt": 0,
        "estimatedRiskReward": 0,
        "capitalCapCheck": capital,
        "executionSuppressionReason": suppression,
    });

    Evidence {
        signal_source: first_text(context, &["signalSource", "source"])
            .unwrap_or_else(|| record.event_type.to_string()),
        features: (!context.is_empty()).then(|| Value::Object(context.clone()).to_string()),
        tqs: tqs.to_string(),
        policy_reason: ellipsis(&policy_reason, 500),
        policy_inputs: inputs.to_string(),
        oco_order_list_id: first_text(context, &["ocoOrderListId", "ocoAlgoId", "oco_algo_id"]),
        final_outcome: first_text(context, &["finalOutcome"]).unwrap_or_else(|| "PENDING".into()),
        score: first_double(context, &["score", "nnOutput", "qualityScore"]),
        threshold: first_double(
            context,
            &[
                "threshold",
                "min_expected_r",
                "buyThreshold",
                "activationThreshold",
            ],
        ),
        decision: first_text(context, &["decision", "ev_reason", "selectedAction"])
            .unwrap_or_else(|| selected.clone()),
        warnings: Value::Object(warnings).to_string(),
        fear_greed_mode: first_text(
            context,
            &[
                "fearGreedFilterMode",
                "fearGreedRequestedMode",
                "fearGreedFilterState",
            ],
        ),
        ev_result: ev_text,
        risk_result: risk,
        preview: preview.to_string(),
        execution_mode: execution_mode(context),
        order_sent: explicit_order_sent.unwrap_or(record.event_type == "AUTOTRADE_OK"),
        intent_created: is_true(context, "intentCreated"),
        oco_plan_created: is_true(context, "ocoPlanCreated"),
        exposure: Value::Object(exposure).to_string(),
        selected_action: selected,
        terminal_blocker: terminal,
        suppression_reason,
        policy_mode,
        blocker_reason,
        reason: reason.map(|reason| ellipsis(&reason, 500)),
        freshness,
        side,
        symbol,
    }
}

/// Adds the sidecar of the audit row `decision_id`, written at `at`.
pub(crate) async fn write(pool: &MySqlPool, decision_id: u64, at: &str, record: &AuditRecord) {
    let row = apply_audit(record);
    let result = sqlx::query(
        "INSERT INTO bt_runtime_decision_evidence (decision_id, evidence_time, symbol, side, \
         strategy_id, interval_code, live_signal_id, signal_source, features_snapshot_json, \
         freshness_state, blocker_reason, tqs_json, policy_mode, policy_reason, \
         policy_inputs_json, selected_action, reason, exposure_snapshot_json, oco_order_list_id, \
         final_outcome, score, threshold_value, decision, warnings_json, terminal_blocker, \
         fear_greed_mode, ev_result_json, tqs_result_json, risk_gate_result_json, \
         execution_preview_json, execution_mode, order_sent, suppression_reason, intent_created, \
         oco_plan_created, created_at, updated_at) \
         VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
    )
    .bind(decision_id)
    .bind(at)
    .bind(row.symbol)
    .bind(row.side)
    .bind(record.strategy_id)
    .bind(&record.interval_code)
    .bind(record.live_signal_id)
    .bind(row.signal_source)
    .bind(row.features)
    .bind(row.freshness)
    .bind(row.blocker_reason)
    .bind(&row.tqs)
    .bind(row.policy_mode)
    .bind(row.policy_reason)
    .bind(row.policy_inputs)
    .bind(row.selected_action)
    .bind(row.reason)
    .bind(row.exposure)
    .bind(row.oco_order_list_id)
    .bind(row.final_outcome)
    .bind(row.score)
    .bind(row.threshold)
    .bind(row.decision)
    .bind(row.warnings)
    .bind(row.terminal_blocker)
    .bind(row.fear_greed_mode)
    .bind(row.ev_result)
    .bind(&row.tqs)
    .bind(row.risk_result)
    .bind(row.preview)
    .bind(row.execution_mode)
    .bind(row.order_sent)
    .bind(row.suppression_reason)
    .bind(row.intent_created)
    .bind(row.oco_plan_created)
    .bind(at)
    .bind(at)
    .execute(pool)
    .await;
    if let Err(error) = result {
        tracing::warn!(decision_id, %error, "[RuntimeEvidence] write failed");
    }
}
