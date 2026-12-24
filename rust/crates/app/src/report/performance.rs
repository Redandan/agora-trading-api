//! `FORWARD_SPOT_PERFORMANCE` (`SpotPerformanceReportService`).

use std::collections::{BTreeMap, BTreeSet};

use agora_adapters::db::{Audit, Db, DbError};
use agora_adapters::okx::as_text;
use agora_core::dec::Dec;
use chrono::{NaiveDateTime, TimeDelta, Timelike};
use serde_json::{json, Map, Value};

use super::{DRA_LEDGER_ID, TV_STRATEGY_ID};
use crate::text::{as_big_decimals, compact, divide, java_local, now, opt_num};

const LIMIT: u32 = 2000;
const EVENT: &str = "SPOT_PERFORMANCE_V1";
const BASIS: &str = "RECORDED_COST_UNVERIFIED_FEES_EXCLUDES_EXIT_COST";

fn strategy_id(owner: &str) -> i64 {
    if owner == "DRA_V1" {
        DRA_LEDGER_ID
    } else {
        TV_STRATEGY_ID
    }
}

fn context(row: &Audit) -> Option<Value> {
    serde_json::from_str::<Value>(row.context_json.as_deref()?)
        .ok()
        .filter(|node| !node.is_null())
}

fn decimal(node: &Value) -> Option<Dec> {
    node.is_number()
        .then(|| Dec::parse(&as_text(node)))
        .flatten()
}

fn blocked(id: i64, rows: &[Audit]) -> Value {
    let mut bars = BTreeSet::new();
    let mut reasons: BTreeMap<String, BTreeSet<NaiveDateTime>> = BTreeMap::new();
    let mut invalid = 0;
    for row in rows.iter().filter(|r| r.strategy_id == Some(id)) {
        let Some(node) = context(row) else {
            invalid += 1;
            continue;
        };
        let truthy = |key: &str| node[key].as_bool() == Some(true);
        let Some(bar) = row.bar_open_time else {
            continue;
        };
        if as_text(&node["entryEvidenceSchema"]) != "LIVE_ENTRY_V1"
            || !truthy("entryCandidate")
            || !truthy("freshSignal")
        {
            continue;
        }
        let reason = row.reason.clone().unwrap_or_else(|| "UNKNOWN".into());
        if reason.contains("DUPLICATE") || reason.contains("ALREADY_RESERVED") {
            continue;
        }
        bars.insert(bar);
        reasons.entry(reason).or_default().insert(bar);
    }
    let counts: Map<String, Value> = reasons
        .into_iter()
        .map(|(reason, bars)| (reason, json!(bars.len())))
        .collect();
    json!({
        "observedDistinctBlockedSignalBars": bars.len(),
        "reasonCounts": counts,
        "invalidRows": invalid,
        "coverage": "OBSERVED_LOWER_BOUND_NOT_COMPLETE_OPPORTUNITY_LEDGER",
    })
}

fn summarize(owner: &str, rows: &[Audit], blocks: &[Audit], now: NaiveDateTime) -> Value {
    let id = strategy_id(owner);
    let mut samples: BTreeMap<NaiveDateTime, Value> = BTreeMap::new();
    let mut complete = rows.len() < LIMIT as usize;
    let (mut duplicates, mut invalid) = (0, 0);
    for row in rows.iter().filter(|r| r.strategy_id == Some(id)) {
        let valid = context(row).zip(row.bar_open_time).filter(|(node, bar)| {
            let mark = *bar + TimeDelta::hours(1);
            as_text(&node["owner"]) == owner
                && as_text(&node["schema"]) == EVENT
                && java_local(mark) == as_text(&node["markTimeUtc"])
                && mark <= now
                && bar.minute() == 0
                && bar.second() == 0
        });
        match valid {
            None => {
                invalid += 1;
                complete = false;
            }
            Some((node, bar)) => {
                if let std::collections::btree_map::Entry::Vacant(e) = samples.entry(bar) {
                    e.insert(node);
                } else {
                    duplicates += 1;
                    complete = false;
                }
            }
        }
    }
    let mut missing_hours = 0;
    let mut previous: Option<NaiveDateTime> = None;
    let (mut capital, mut peak): (Option<Dec>, Option<Dec>) = (None, None);
    let (mut drawdown, mut drawdown_usdt, mut utilization) =
        (Dec::zero(), Dec::zero(), Dec::zero());
    for (bar, node) in &samples {
        if let Some(previous) = previous {
            let hours = (*bar - previous).num_hours();
            if hours != 1 {
                complete = false;
                missing_hours += (hours - 1).max(0);
            }
        }
        previous = Some(*bar);
        let fields = (
            decimal(&node["referenceCapitalUsdt"]),
            decimal(&node["referenceEquityUsdt"]),
            decimal(&node["capitalUtilization"]),
        );
        let (Some(reference), Some(equity), Some(used)) = fields else {
            complete = false;
            continue;
        };
        if as_text(&node["status"]) != "OBSERVED" || as_text(&node["basis"]) != BASIS {
            complete = false;
            continue;
        }
        let base = capital.get_or_insert_with(|| reference.clone());
        if base.compare(&reference).is_ne() || reference.signum() <= 0 || equity.signum() <= 0 {
            complete = false;
            continue;
        }
        let top = match &peak {
            None => equity.clone(),
            Some(peak) => peak.max(&equity).clone(),
        };
        let drop = top.sub(&equity);
        drawdown_usdt = drawdown_usdt.max(&drop).clone();
        if let Some(ratio) = divide(&drop, &top, 12) {
            drawdown = drawdown.max(&ratio).clone();
        }
        peak = Some(top);
        utilization = utilization.add(&used);
    }
    let mut out = Map::new();
    let mut put = |key: &str, value: Value| out.insert(key.to_string(), value);
    put("owner", json!(owner));
    put("sampleCount", json!(samples.len()));
    put("duplicateSamples", json!(duplicates));
    put("invalidSamples", json!(invalid));
    put("missingBeforeFirstSample", json!("NOT_BACKFILLED"));
    put("missingHoursWithinObservedWindow", json!(missing_hours));
    if let (Some((first, _)), Some((last, latest))) =
        (samples.first_key_value(), samples.last_key_value())
    {
        put("firstBarOpenUtc", json!(java_local(*first)));
        put("lastBarOpenUtc", json!(java_local(*last)));
        put("latest", as_big_decimals(latest.clone()));
        let stale = now > *last + TimeDelta::hours(2) + TimeDelta::minutes(2);
        put(
            "latestStatus",
            json!(if stale { "STALE" } else { "CURRENT" }),
        );
    }
    let eligible = complete && samples.len() >= 2;
    put(
        "seriesStatus",
        json!(if samples.is_empty() {
            "MISSING_PROOF_NO_FORWARD_SAMPLES"
        } else if eligible {
            "COMPLETE_OBSERVED_WINDOW"
        } else {
            "MISSING_PROOF_GAP_DUPLICATE_BASIS_OR_SAMPLE_COUNT"
        }),
    );
    let mean = divide(&utilization, &Dec::int(samples.len() as i64), 12);
    put(
        "sampledMaximumDrawdownRatio",
        opt_num(eligible.then_some(&drawdown)),
    );
    put(
        "sampledMaximumDrawdownUsdt",
        opt_num(eligible.then_some(&drawdown_usdt)),
    );
    put(
        "meanHourlyCapitalUtilization",
        opt_num(mean.as_ref().filter(|_| eligible)),
    );
    put("blockedEntryEvidence", blocked(id, blocks));
    Value::Object(out)
}

fn entry_evaluations(owner: &str, rows: &[Audit]) -> Value {
    let id = strategy_id(owner);
    let dra = owner == "DRA_V1";
    let mut unique: BTreeMap<NaiveDateTime, Value> = BTreeMap::new();
    let (mut invalid, mut duplicate) = (0, 0);
    for row in rows.iter().filter(|r| r.strategy_id == Some(id)) {
        let valid = context(row).zip(row.bar_open_time).filter(|(node, _)| {
            as_text(&node["owner"]) == owner
                && as_text(&node["schema"]) == "SPOT_ENTRY_EVAL_V1"
                && node["candidate"].is_boolean()
                && !as_text(&node["disposition"]).trim().is_empty()
        });
        match valid {
            None => invalid += 1,
            Some((node, bar)) => {
                if let std::collections::btree_map::Entry::Vacant(e) = unique.entry(bar) {
                    e.insert(node);
                } else {
                    duplicate += 1;
                }
            }
        }
    }
    let (mut candidates, mut handled, mut deferred, mut blocked, mut unconfirmed) = (0, 0, 0, 0, 0);
    let mut missing = 0;
    let mut previous: Option<NaiveDateTime> = None;
    for (bar, node) in &unique {
        if let Some(previous) = previous {
            let expected = if dra { 1 } else { 24 };
            let hours = (*bar - previous).num_hours();
            if hours != expected {
                missing += (hours / expected - 1).max(1);
            }
        }
        previous = Some(*bar);
        if node["candidate"].as_bool() != Some(true) {
            continue;
        }
        candidates += 1;
        let disposition = as_text(&node["disposition"]);
        if disposition == "BUY_PATH_HANDLED" {
            handled += 1;
        } else if disposition.starts_with("DEFERRED_") {
            deferred += 1;
        } else if (disposition.starts_with("BLOCKED:") || disposition.starts_with("SCOPE_BLOCKED:"))
            && !disposition.contains("DUPLICATE")
        {
            blocked += 1;
        } else {
            unconfirmed += 1;
        }
    }
    let count = |value: i32| {
        if duplicate == 0 {
            json!(value)
        } else {
            Value::Null
        }
    };
    let coverage = if unique.is_empty() {
        "MISSING_PROOF_NO_FORWARD_EVALUATIONS"
    } else if i64::from(invalid + duplicate + unconfirmed) + missing > 0
        || rows.len() == LIMIT as usize
    {
        "INCOMPLETE_OBSERVED_WINDOW"
    } else {
        "CONTIGUOUS_OBSERVED_WINDOW_ONLY"
    };
    json!({
        "owner": owner,
        "candidateBasis": if dra { "VIRTUAL_ENTRY_QUEUED" } else { "FROZEN_WEIGHTED_BUY_INTENTS" },
        "observedEvaluationBars": unique.len(),
        "candidateBars": count(candidates),
        "buyPathHandledBars": count(handled),
        "deferredCandidateBars": count(deferred),
        "explicitBlockedCandidateBars": count(blocked),
        "unconfirmedCandidateBars": count(unconfirmed),
        "missingEvaluationsWithinObservedWindow": missing,
        "invalidRows": invalid,
        "duplicateRows": duplicate,
        "firstBarOpenUtc": unique.first_key_value().map(|(bar, _)| java_local(*bar)),
        "lastBarOpenUtc": unique.last_key_value().map(|(bar, _)| java_local(*bar)),
        "coverage": coverage,
        "foregonePnl": "MISSING_PROOF_NOT_A_COUNTERFACTUAL_PROFIT_ESTIMATE",
    })
}

async fn build(db: &Db) -> Result<String, DbError> {
    let at = now();
    let window = |event| db.audit_window(at - TimeDelta::days(30), at, "BTCUSDT", event, LIMIT);
    let rows = window(EVENT).await?;
    let blocks = window("ENTRY_SKIP").await?;
    let evaluations = window("SPOT_ENTRY_EVAL_V1").await?;
    let truncated = [&rows, &blocks, &evaluations]
        .iter()
        .any(|list| list.len() == LIMIT as usize);
    let report = json!({
        "asOfUtc": java_local(at),
        "requestedWindowDays": 30,
        "windowTruncated": truncated,
        "basis": BASIS,
        "scope": "STRATEGY_RECORDED_LEDGER_EXCLUDES_GRID_LEGACY_MANUAL_BALANCES",
        "drawdownBasis": "OBSERVED_HOURLY_REFERENCE_EQUITY_NOT_FEE_EXACT_ACCOUNT_DRAWDOWN",
        "strategies": [
            summarize("DRA_V1", &rows, &blocks, at),
            summarize("TV509", &rows, &blocks, at),
        ],
        "entryEvaluations": [
            entry_evaluations("DRA_V1", &evaluations),
            entry_evaluations("TV509", &evaluations),
        ],
    });
    Ok(format!("FORWARD_SPOT_PERFORMANCE\n{}", compact(&report)))
}

/// Never fails: the other reports embed it and must survive its errors.
pub async fn report(db: &Db) -> String {
    build(db).await.unwrap_or_else(|error| {
        tracing::warn!("[performance] {error}");
        "FORWARD_SPOT_PERFORMANCE\nstatus=UNAVAILABLE errorType=DbError".to_string()
    })
}
