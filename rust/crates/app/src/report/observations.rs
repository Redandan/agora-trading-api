//! `STRATEGY_RUNTIME_OBSERVATIONS`: persisted evidence per evaluated lane
//! (`StrategyRuntimeObservationService`). It grants no execution authority.

use agora_adapters::db::{Db, DbError};
use agora_adapters::okx::as_text;
use agora_core::dec::Dec;
use agora_core::position::Owner;
use agora_core::time;
use chrono::{NaiveDateTime, TimeDelta, Timelike};
use serde_json::{json, Map, Value};

use super::catalog::{Definition, DEFINITIONS};
use super::{is_short, marker, DRA_CONTRACT, DRA_LEDGER_ID, TV_CONTRACT, TV_STRATEGY_ID};
use crate::config::Config;
use crate::text::{as_doubles, compact, divide, java_local, now, num, opt_num};

/// Why a lane could not be read; the Java exception class it stands for.
struct Failure(&'static str);

impl From<DbError> for Failure {
    fn from(error: DbError) -> Self {
        tracing::warn!("[observations] {error}");
        Self("DbError")
    }
}

fn document(text: Option<&str>) -> Result<Value, Failure> {
    let text = text.ok_or(Failure("IllegalArgumentException"))?;
    serde_json::from_str(text)
        .map(as_doubles)
        .map_err(|_| Failure("JsonParseException"))
}

fn or_else(node: &Value, fallback: Option<&str>) -> Value {
    if node.is_null() {
        json!(fallback)
    } else {
        json!(as_text(node))
    }
}

fn freshness(close: Option<NaiveDateTime>, interval: &str, now: NaiveDateTime) -> &'static str {
    let Some(close) = close else {
        return "MISSING_PROOF";
    };
    if close > now {
        return "INVALID_FUTURE_BAR";
    }
    let at = now - TimeDelta::minutes(2);
    let boundary = match interval {
        "1h" => at.date().and_hms_opt(at.hour(), 0, 0),
        "1d" => at.date().and_hms_opt(0, 0, 0),
        _ => return "MISSING_PROOF_UNSUPPORTED_INTERVAL",
    };
    // Binance closes at end-minus-1ms, OKX on the exclusive boundary.
    if boundary.is_some_and(|b| close + TimeDelta::milliseconds(1) < b) {
        "STALE"
    } else {
        "CURRENT"
    }
}

type Lane = Map<String, Value>;

fn put(lane: &mut Lane, key: &str, value: Value) {
    lane.insert(key.to_string(), value);
}

async fn tv_decision(db: &Db, lane: &mut Lane) -> Result<Option<NaiveDateTime>, Failure> {
    let Some(row) = db
        .latest_audit(TV_STRATEGY_ID, "BTCUSDT", "SIGNAL_EVAL")
        .await?
    else {
        put(lane, "decisionEvidenceStatus", json!("MISSING_PROOF"));
        return Ok(None);
    };
    let context = document(row.context_json.as_deref())?;
    if as_text(&context["source"]) != "LOCAL_TRADINGVIEW_PARITY" {
        put(
            lane,
            "decisionEvidenceStatus",
            json!("MISSING_PROOF_SOURCE_MISMATCH"),
        );
        return Ok(None);
    }
    put(lane, "decisionEvidenceStatus", json!("OBSERVED"));
    put(lane, "decisionEvidenceId", json!(row.id));
    put(
        lane,
        "decisionObservedAtUtc",
        json!(row.event_time.map(java_local)),
    );
    put(
        lane,
        "lastDecision",
        or_else(&context["decision"], Some("MISSING_PROOF")),
    );
    put(
        lane,
        "lastDecisionReason",
        or_else(&context["blockers"], row.reason.as_deref()),
    );
    Ok(row.bar_open_time)
}

/// The DRA execution contract of the configured allocation.
fn execution_contract(config: &Config) -> Value {
    let notional = config.dra_new_buy_notional();
    let trigger = Dec::lit("0.0500");
    json!({
        "profile": "DRA_NEW_BUY_RISK_MODE_V1",
        "signalSource": "VIRTUAL_ENTRY_QUEUED",
        "signalReferenceCapUsdt": num(&Dec::lit("250.00")),
        "liveNotionalUsdt": num(&notional),
        "maximumLiveLots": 1,
        "cooldownBasis": "VIRTUAL_QUEUED_SIGNAL_INCLUDING_LIVE_BLOCKED_SIGNALS",
        "liveExitBasis": "CURRENT_PROVIDER_QUOTE_ON_FRESH_CLOSED_HOURLY_EVALUATION",
        "referenceExitBasis": "CLOSED_BAR_TRIGGER_NEXT_OPEN_WITH_ONE_PERCENT_FLOOR",
        "sameEvaluationExitAndEntry": false,
        "referencePerformanceIsLivePerformance": false,
        "signalReferenceProfile": "DRA_V1_VIRTUAL250_SINGLE30_CURRENT_QUOTE",
        "riskMode": config.dra_risk_mode,
        "authorizedBaseNotionalUsdt": num(&config.dra_live_notional),
        "maxLiveExposureUsdt": num(&config.dra_max_exposure),
        "modeChangeScope": "NEW_BUYS_ONLY_EXISTING_LOTS_UNCHANGED",
        "lossAndDrawdownResponse": "OBSERVE_NO_AUTOMATIC_REBALANCE_OR_LOSS_EXIT",
        "holdingTimeLimit": "NONE_PROFIT_EXIT_MAY_TAKE_INDEFINITE_TIME",
        "profitExitNetReturn": num(&trigger),
        "profitExitIsExpectedReturn": false,
        "automaticRiskModeSwitch": false,
        "maximumLossGuarantee": false,
        "capitalRiskBasis": "SPOT_ALLOCATION_CAN_LOSE_ITS_FULL_COST",
        "riskBudgetScope": "DRA_ONLY_SHARED_ACROSS_BOTH_MODES_NOT_WHOLE_EXCHANGE_ACCOUNT",
        "liveExitProfile": "DRA_PROFIT_EXIT_IOC_V1",
        "exitOrderType": "IOC_LIMIT_WITH_FEE_AWARE_PRICE_FLOOR",
        "exitUnfilledResponse": "CANCEL_REMAINDER_REEVALUATE_NEXT_FRESH_HOURLY_BAR_NO_MARKET_FALLBACK",
        "exitEvaluationIntervalMinutes": 60,
        "intrahourProfitCaptureGuaranteed": false,
        "receiptMaintenance": "EXISTING_TEN_MINUTE_CLOCK_INDEPENDENT_OF_ENTRY_MODE_AND_BARS",
        "ownedQuantityProfile": "DRA_OWNED_QUANTITY_V1",
        "sellQuantityBasis": "FLOORED_POSITION_CAPPED_BY_RECONCILED_BUY_NET_MINUS_SELL_FILLS",
        "baseDustPolicy": "RETAIN_EXACT_PROVIDER_LEDGER_NO_TRANSFER_NO_FALSE_FULL_LIFECYCLE_CLAIM",
        "modeMeaning": "NEW_BUY_CAPITAL_ONLY_NOT_SIGNAL_QUALITY_OR_FREQUENCY",
        "newBuyProfitAtExitThresholdUsdt": num(&notional.mul(&trigger)),
        "profitCycleDuration": "UNKNOWN_MAY_NEVER_COMPLETE",
        "monthlyExpectedReturn": "MISSING_PROOF_NOT_INFERRED_FROM_EXIT_THRESHOLD",
        "singleLotOpportunityCost": "OPEN_LOT_BLOCKS_NEW_BUYS_VIRTUAL_SIGNALS_STILL_ADVANCE_COOLDOWN",
    })
}

async fn evidence_decision(
    db: &Db,
    config: &Config,
    d: &Definition,
    lane: &mut Lane,
) -> Result<Option<NaiveDateTime>, Failure> {
    let Some(row) = db.latest_evidence(d.key, d.symbol, d.interval).await? else {
        put(lane, "decisionEvidenceStatus", json!("MISSING_PROOF"));
        return Ok(None);
    };
    let features = document(row.features_snapshot_json.as_deref())?;
    let Some(fields) = features.as_object() else {
        return Err(Failure("IllegalArgumentException"));
    };
    if fields.contains_key("source") && as_text(&features["source"]) != d.source {
        put(
            lane,
            "decisionEvidenceStatus",
            json!("MISSING_PROOF_SOURCE_MISMATCH"),
        );
        return Ok(None);
    }
    let dra = d.key == DRA_CONTRACT;
    put(lane, "decisionEvidenceStatus", json!("OBSERVED"));
    put(lane, "decisionEvidenceId", json!(row.id));
    put(
        lane,
        "decisionObservedAtUtc",
        json!(row.evidence_time.map(java_local)),
    );
    put(lane, "lastDecision", json!(row.selected_action));
    let reason = match &row.terminal_blocker {
        Some(blocker) => json!(blocker),
        None => or_else(&features["signal"]["reason"], row.reason.as_deref()),
    };
    put(lane, "lastDecisionReason", reason);
    put(lane, "lastDecisionOrderSent", json!(row.order_sent));
    put(
        lane,
        "lastDecisionFeeStatus",
        or_else(&features["liveExecution"]["feeStatus"], Some("N/A")),
    );
    let signal: Map<String, Value> = [
        "ready",
        "dailyDecision",
        "entryEligible",
        "closeAboveEma",
        "emaRisingFiveDays",
        "momentumPositive",
        "dailyReversalConfirmed",
    ]
    .iter()
    .filter_map(|key| Some((key.to_string(), json!(features["signal"][*key].as_bool()?))))
    .collect();
    put(lane, "lastSignalConditions", Value::Object(signal));
    if dra {
        put(lane, "executionContract", execution_contract(config));
        let recorded = &features["executionContract"];
        if as_text(&recorded["profile"]) == "DRA_NEW_BUY_RISK_MODE_V1" {
            put(lane, "decisionExecutionContract", recorded.clone());
        } else {
            put(
                lane,
                "decisionRiskModeStatus",
                json!("MISSING_PROOF_LEGACY_CONTRACT"),
            );
        }
        let entry = &features["entryDecision"];
        if as_text(&entry["schema"]) == "DRA_ENTRY_DECISION_V1"
            && as_text(&entry["profile"]) == "DRA_V1_VIRTUAL250_SINGLE30_CURRENT_QUOTE"
            && as_text(&features["barOpenTime"]) == as_text(&entry["barOpenUtc"])
            && entry["queuedCandidate"].is_boolean()
            && entry["stage"].is_string()
        {
            put(lane, "entryDecision", entry.clone());
        } else {
            put(
                lane,
                "entryDecisionStatus",
                json!("MISSING_PROOF_LEGACY_OR_INVALID_ENTRY_DECISION"),
            );
        }
    }
    let bar = match &features["barOpenTime"] {
        Value::Null => None,
        node => Some(time::parse(&as_text(node)).ok_or(Failure("DateTimeParseException"))?),
    };
    if dra {
        let evaluation = db
            .latest_audit(DRA_LEDGER_ID, d.symbol, "SPOT_ENTRY_EVAL_V1")
            .await?;
        if let Some(evaluation) = evaluation.filter(|e| bar.is_some() && e.bar_open_time == bar) {
            let context = document(evaluation.context_json.as_deref())?;
            if as_text(&context["schema"]) == "SPOT_ENTRY_EVAL_V1"
                && as_text(&context["owner"]) == "DRA_V1"
                && context["candidate"].is_boolean()
                && context["disposition"].is_string()
            {
                put(lane, "lastLiveEntryEvaluation", context);
            }
        }
        if !lane.contains_key("lastLiveEntryEvaluation") {
            put(
                lane,
                "lastLiveEntryEvaluationStatus",
                json!("MISSING_PROOF_NO_MATCHING_BAR_EXECUTION_EVIDENCE"),
            );
        }
    }
    Ok(bar)
}

async fn inventory(
    db: &Db,
    config: &Config,
    d: &Definition,
    now: NaiveDateTime,
    lane: &mut Lane,
) -> Result<(), Failure> {
    let dra = d.key == DRA_CONTRACT;
    let wanted = if dra { Owner::DraV1 } else { Owner::Tv509 };
    let lots: Vec<_> = db
        .open_auto_traded()
        .await?
        .into_iter()
        .filter(|p| p.symbol == d.symbol && !is_short(p) && marker(p).owner() == wanted)
        .collect();
    put(lane, "openOwnedLots", json!(lots.len()));
    let positive = |v: &Option<Dec>| v.as_ref().is_some_and(|v| v.signum() > 0);
    let complete = lots
        .iter()
        .all(|p| positive(&p.traded_qty) && positive(&p.entry_price));
    let cap = if dra {
        &config.dra_max_exposure
    } else {
        &config.tv_max_exposure
    };
    put(lane, "configuredExposureCapUsdt", num(cap));
    if complete {
        let cost = lots.iter().fold(Dec::zero(), |sum, p| {
            match (&p.entry_price, &p.traded_qty) {
                (Some(price), Some(quantity)) => sum.add(&price.mul(quantity)),
                _ => sum,
            }
        });
        put(lane, "recordedOpenCostUsdt", num(&cost));
        let used = (cap.signum() > 0).then(|| divide(&cost, cap, 8)).flatten();
        put(lane, "currentCapitalUtilization", opt_num(used.as_ref()));
    }
    put(
        lane,
        "openCostEvidenceStatus",
        json!(if complete {
            "RECORDED_COST_NOT_FEE_EXACT"
        } else {
            "MISSING_PROOF"
        }),
    );
    let oldest = lots
        .iter()
        .filter_map(|p| p.created_at)
        .min()
        .map(|created| (now - created).num_hours().max(0));
    put(lane, "oldestOpenRecordAgeHours", json!(oldest));
    put(
        lane,
        "holdingAgeBasis",
        json!("DATABASE_RECORD_CREATION_NOT_PROVIDER_FILL_TIME"),
    );
    put(
        lane,
        "blockedEntryCount",
        json!("MISSING_PROOF_NO_COMPLETE_SIGNAL_LEDGER"),
    );
    put(
        lane,
        "forwardEntryEvidence",
        json!("getOpenSpotPositions:FORWARD_SPOT_PERFORMANCE"),
    );
    if dra {
        put(
            lane,
            "pendingFeeAttempts",
            json!(db.pending_fee_count(d.key).await?),
        );
        if let Some(oldest) = db.oldest_pending_fee(d.key).await? {
            put(lane, "oldestPendingFeeAttemptId", json!(oldest.id));
            put(
                lane,
                "oldestPendingFeeAttemptCreatedUtc",
                json!(oldest.created_at.map(java_local)),
            );
        }
    } else {
        put(
            lane,
            "pendingFeeAttempts",
            json!("MISSING_PROOF_NO_PROVIDER_ATTEMPT_LEDGER"),
        );
    }
    Ok(())
}

/// `BtcDraPositionReviewPolicy`: a description of the open lot, never a sell authority.
fn position_review(lane: &Lane) -> Value {
    let lots = lane.get("openOwnedLots").and_then(Value::as_i64);
    let fees = lane.get("pendingFeeAttempts").and_then(Value::as_i64);
    let is_true = |node: Option<&Value>| node.and_then(Value::as_bool) == Some(true);
    let text = |key: &str| lane.get(key).and_then(Value::as_str);
    let status = match (lots, fees) {
        (Some(lots), Some(fees)) => {
            let signal = lane.get("lastSignalConditions").and_then(Value::as_object);
            let conditions = ["closeAboveEma", "emaRisingFiveDays", "momentumPositive"];
            if fees > 0 {
                "REVIEW_ACCOUNTING_PENDING"
            } else if lots == 0 {
                "NO_OPEN_DRA_POSITION"
            } else if lots != 1
                || text("openCostEvidenceStatus") != Some("RECORDED_COST_NOT_FEE_EXACT")
            {
                "REVIEW_INVENTORY_INCOMPLETE"
            } else if text("marketDataStatus") != Some("CURRENT")
                || !is_true(lane.get("decisionMatchesLatestClosedBar"))
            {
                "REVIEW_STALE_OR_UNMATCHED_EVIDENCE"
            } else if let Some(signal) = signal.filter(|s| is_true(s.get("ready"))) {
                if !is_true(signal.get("dailyDecision")) {
                    "WAIT_FOR_CONFIRMED_DAILY_REVIEW"
                } else if !conditions
                    .iter()
                    .all(|k| signal.get(*k).is_some_and(Value::is_boolean))
                {
                    "MISSING_PROOF_DAILY_CONDITIONS"
                } else if conditions.iter().all(|k| is_true(signal.get(*k))) {
                    "ENTRY_CONDITIONS_STILL_PRESENT"
                } else {
                    "ENTRY_CONDITIONS_CHANGED_REVIEW_ONLY"
                }
            } else {
                "MISSING_PROOF_SIGNAL_NOT_READY"
            }
        }
        _ => "MISSING_PROOF_INVENTORY_OR_FEES",
    };
    json!({
        "schema": "DRA_POSITION_REVIEW_V1",
        "positionAction": "KEEP_EXISTING_RULES",
        "riskSellAuthorized": false,
        "highConfidenceStatus": "NO_VALIDATED_RISK_EXIT_RULE",
        "requirementsForFutureRiskExit": [
            "VERSIONED_ACCEPTED_RULE",
            "FRESH_SOURCE_MATCHED_EVIDENCE",
            "RECONCILED_OWNED_QUANTITY_AND_COST",
            "PREDECLARED_CONFIRMATION_AND_CONFLICT_RULES",
        ],
        "evidenceStatus": status,
        "holdingAgeAction": "OBSERVE_ONLY_NO_TIME_EXIT",
    })
}

async fn fill(
    db: &Db,
    config: &Config,
    d: &Definition,
    now: NaiveDateTime,
    lane: &mut Lane,
) -> Result<(), Failure> {
    let latest = db
        .latest_closed_kline(d.symbol, d.interval, d.source, now)
        .await?;
    let close = latest.as_ref().and_then(|k| k.close_time);
    put(lane, "latestClosedBarUtc", json!(close.map(java_local)));
    put(
        lane,
        "marketDataStatus",
        json!(freshness(close, d.interval, now)),
    );
    let decision = if d.key == TV_CONTRACT {
        tv_decision(db, lane).await?
    } else {
        evidence_decision(db, config, d, lane).await?
    };
    put(lane, "decisionBarOpenUtc", json!(decision.map(java_local)));
    let matches = decision.is_some() && latest.and_then(|k| k.open_time) == decision;
    put(lane, "decisionMatchesLatestClosedBar", json!(matches));
    if d.mode == "LIVE" {
        inventory(db, config, d, now, lane).await?;
    }
    if d.key == DRA_CONTRACT {
        let review = position_review(lane);
        put(lane, "positionReview", review);
    }
    Ok(())
}

pub async fn report(db: &Db, config: &Config) -> String {
    let at = now();
    let mut lanes = Vec::new();
    // Definitions are already in key order; archived lanes are not evaluated.
    for d in DEFINITIONS.iter().filter(|d| d.mode != "ARCHIVED") {
        let mut lane = Lane::new();
        put(
            &mut lane,
            "contract",
            json!(format!("{}@v{}", d.key, d.version)),
        );
        put(&mut lane, "source", json!(d.source));
        put(&mut lane, "interval", json!(d.interval));
        let failure = fill(db, config, d, at, &mut lane).await.err();
        match &failure {
            None => put(&mut lane, "observationStatus", json!("AVAILABLE")),
            Some(Failure(kind)) => {
                put(&mut lane, "observationStatus", json!("UNAVAILABLE"));
                put(&mut lane, "errorType", json!(kind));
            }
        }
        lanes.push(Value::Object(lane));
        // One failed read is enough; do not multiply timeouts per strategy.
        if failure.is_some() {
            break;
        }
    }
    let body = json!({
        "asOfUtc": java_local(at),
        "scope": "PERSISTED_EVIDENCE_ONLY_NOT_EXECUTION_AUTHORITY",
        "unreportedStrategies": "NOT_QUERIED_IF_EARLIER_READ_FAILED",
        "strategies": lanes,
    });
    format!("STRATEGY_RUNTIME_OBSERVATIONS\n{}", compact(&body))
}
