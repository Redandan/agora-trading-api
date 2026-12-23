//! `getOpenSpotPositions` and `getExecutionSafetyStatus` (`ExecutionSafetyMcpTools`).

use std::collections::{BTreeMap, HashMap, HashSet};

use agora_adapters::db::{Db, DbError, LiveSignal};
use agora_adapters::okx::{as_text, Okx};
use agora_core::dec::Dec;
use agora_core::position::BTC_BASE_PREFIX;
use chrono::Utc;
use serde_json::Value;

use super::{is_short, ledger, marker, performance};
use crate::text::{divide, instant, plain};

/// Auto-traded open rows, then unresolved BTC-base rows that are not auto-traded yet.
async fn inventory(db: &Db) -> Result<Vec<LiveSignal>, DbError> {
    let mut rows = db.open_auto_traded().await?;
    let mut seen: HashSet<i64> = rows.iter().map(|lot| lot.id).collect();
    for lot in db.open_with_marker(BTC_BASE_PREFIX).await? {
        if marker(&lot).execution_unresolved() && seen.insert(lot.id) {
            rows.push(lot);
        }
    }
    Ok(rows)
}

pub async fn open_positions(db: &Db, okx: &Okx) -> Result<String, DbError> {
    let positions: Vec<LiveSignal> = inventory(db)
        .await?
        .into_iter()
        .filter(|lot| !is_short(lot))
        .collect();
    let mut out = String::from("OPEN_SPOT_POSITIONS\n");
    if positions.is_empty() {
        out.push_str(&format!(
            "count=0\n\n{}\n\n{}",
            ledger::report(db).await?,
            performance::report(db).await
        ));
        return Ok(out);
    }
    let mut marks: HashMap<String, Option<Dec>> = HashMap::new();
    let (mut total_cost, mut total_value, mut total_pnl) = (Dec::zero(), Dec::zero(), Dec::zero());
    let mut priced = 0;
    for lot in &positions {
        let quantity = lot.traded_qty.as_ref();
        let entry = lot.actual_entry_price.as_ref().or(lot.entry_price.as_ref());
        let owner = marker(lot);
        let unresolved = owner.execution_unresolved();
        let mark = if unresolved {
            None
        } else {
            if !marks.contains_key(&lot.symbol) {
                let price = okx.last_price(&lot.symbol).await.filter(|p| p.signum() > 0);
                marks.insert(lot.symbol.clone(), price);
            }
            marks[&lot.symbol].clone()
        };
        let product = |a: Option<&Dec>, b: Option<&Dec>| Some(a?.mul(b?));
        let cost = product(entry, quantity);
        let value = product(mark.as_ref(), quantity);
        let pnl = value.as_ref().zip(cost.as_ref()).map(|(v, c)| v.sub(c));
        let ratio = pnl
            .as_ref()
            .zip(cost.as_ref())
            .and_then(|(p, c)| divide(p, c, 8));
        out.push_str(&format!(
            "- id={} strategyId={} symbol={} qty={} entry={} ocoAlgoId={} managementState={} automaticExitPolicy={} executionUnresolved={} mark={} entryCost={} markedValue={} grossUnrealizedPnl={} grossUnrealizedReturn={}\n",
            lot.id,
            lot.strategy_id,
            lot.symbol,
            plain(quantity),
            plain(entry),
            lot.oco_order_list_id.map_or_else(|| "null".into(), |id| id.to_string()),
            owner.management_state(),
            owner.automatic_exit_policy(),
            unresolved,
            plain(mark.as_ref()),
            plain(cost.as_ref()),
            plain(value.as_ref()),
            plain(pnl.as_ref()),
            plain(ratio.as_ref()),
        ));
        if let (Some(cost), Some(value), Some(pnl)) = (cost, value, pnl) {
            total_cost = total_cost.add(&cost);
            total_value = total_value.add(&value);
            total_pnl = total_pnl.add(&pnl);
            priced += 1;
        }
    }
    out.push_str(&format!(
        "count={} pricedCount={priced} valuationComplete={}\npricedEntryCost={} pricedMarkedValue={} pricedGrossUnrealizedPnl={} pricedGrossUnrealizedReturn={}\nprofitBasis=GROSS_MARK_TO_MARKET_EXCLUDES_ENTRY_AND_EXIT_FEES\nasOf={}\n\n{}\n\n{}",
        positions.len(),
        priced == positions.len(),
        plain(Some(&total_cost)),
        plain(Some(&total_value)),
        plain(Some(&total_pnl)),
        plain(divide(&total_pnl, &total_cost, 8).as_ref()),
        instant(Utc::now()),
        ledger::report(db).await?,
        performance::report(db).await,
    ));
    Ok(out)
}

/// What `OcoOrderStateInspector` concludes about one spot OCO.
struct Inspection {
    state: String,
    query_complete: bool,
    active: bool,
    filled: bool,
    errors: Vec<String>,
}

fn failed(state: &str, error: String) -> Inspection {
    Inspection {
        state: state.into(),
        query_complete: false,
        active: false,
        filled: false,
        errors: vec![error],
    }
}

fn normalized(state: &str) -> String {
    match state.trim() {
        "" => "unknown".into(),
        value => value.to_ascii_lowercase(),
    }
}

fn short_message(message: &str) -> String {
    message.chars().take(160).collect()
}

async fn inspect(okx: &Okx, symbol: &str, algo_id: i64) -> Inspection {
    if symbol.trim().is_empty() {
        return failed("missing", "INVALID_OCO_REFERENCE".into());
    }
    let parent = match okx.algo_order(symbol, algo_id).await {
        Ok(parent) => parent,
        Err(error) => {
            return failed(
                "query_failed",
                format!("PARENT_QUERY_FAILED:{}", short_message(&error.0)),
            )
        }
    };
    if !parent.is_object() {
        return failed("missing", "PARENT_NOT_FOUND".into());
    }
    let positive = |node: &Value| Dec::parse(&as_text(node)).filter(|v| v.signum() > 0);
    let parent_state = normalized(&as_text(&parent["state"]));
    let mut children = BTreeMap::new();
    if let Some(ids) = parent["ordIdList"].as_array() {
        for (position, id) in ids.iter().enumerate() {
            let id = as_text(id).trim().to_string();
            if !id.is_empty() && !children.values().any(|known| *known == id) {
                children.insert(position, id);
            }
        }
    }
    let instrument = agora_adapters::okx::instrument_id(symbol);
    let mut errors = Vec::new();
    let mut child_filled = false;
    for child_id in children.values() {
        match okx.order(&instrument, child_id).await {
            Ok(child) if child.is_object() => {
                child_filled |= normalized(&as_text(&child["state"])) == "filled";
            }
            Ok(_) => errors.push(format!("CHILD_NOT_FOUND:{child_id}")),
            Err(error) => errors.push(format!(
                "CHILD_QUERY_FAILED:{child_id}:{}",
                short_message(&error.0)
            )),
        }
    }
    let filled = parent_state == "filled"
        || child_filled
        || (parent_state == "canceled" && positive(&parent["avgPx"]).is_some());
    let query_complete = errors.is_empty();
    let active = !filled
        && query_complete
        && ["live", "effective", "partially_effective", "pause"].contains(&parent_state.as_str());
    let state = if filled {
        "filled".into()
    } else {
        parent_state
    };
    Inspection {
        state,
        query_complete,
        active,
        filled,
        errors,
    }
}

pub async fn execution_safety(db: &Db, okx: &Okx) -> Result<String, DbError> {
    let positions = inventory(db).await?;
    if positions.is_empty() {
        return Ok("OCO_EXECUTION_SAFETY\nopenPositions=0\nstatus=OK".into());
    }
    let mut out = String::from("OCO_EXECUTION_SAFETY\n");
    let (mut protected, mut intentional, mut issues) = (0, 0, 0);
    for lot in &positions {
        out.push_str(&format!(
            "- id={} symbol={} side={}",
            lot.id,
            lot.symbol,
            lot.side.as_deref().unwrap_or("null")
        ));
        let owner = marker(lot);
        if owner.execution_unresolved() {
            out.push_str(" state=EXECUTION_RECONCILIATION_REQUIRED\n");
            issues += 1;
            continue;
        }
        let Some(algo_id) = lot.oco_order_list_id else {
            if lot
                .filter_reason
                .as_deref()
                .is_some_and(|reason| reason.starts_with(BTC_BASE_PREFIX))
            {
                out.push_str(" state=INTENTIONAL_BTC_BASE_NO_OCO");
                intentional += 1;
            } else {
                out.push_str(" state=UNPROTECTED");
                issues += 1;
            }
            out.push('\n');
            continue;
        };
        if is_short(lot) {
            // No swap position can be opened or read by this service any more.
            out.push_str(" state=QUERY_FAILED error=UnsupportedSwapPosition\n");
            issues += 1;
            continue;
        }
        let inspection = inspect(okx, &lot.symbol, algo_id).await;
        out.push_str(&format!(
            " algoId={algo_id} state={} active={} filled={} queryComplete={}",
            inspection.state, inspection.active, inspection.filled, inspection.query_complete
        ));
        if inspection.active {
            protected += 1;
        } else {
            issues += 1;
        }
        if !inspection.errors.is_empty() {
            out.push_str(&format!(" errors={}", inspection.errors.join(",")));
        }
        out.push('\n');
    }
    out.push_str(&format!(
        "protected={protected} intentionalNoOco={intentional} issues={issues}\nstatus={}",
        if issues == 0 { "OK" } else { "REVIEW" }
    ));
    Ok(out)
}
