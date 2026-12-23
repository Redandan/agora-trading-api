//! The realized spot PnL ledger (`SpotEconomicLedgerService` and its evidence policy).

use std::collections::{BTreeMap, HashSet};

use agora_adapters::db::{Attempt, Audit, Db, DbError, LiveSignal};
use agora_adapters::okx::as_text;
use agora_core::dec::Dec;
use chrono::Utc;
use serde_json::Value;

use super::{is_short, marker, DRA_CONTRACT, TV_STRATEGY_ID};
use crate::text::{instant, now, plain};

const RECEIPT_SCHEMA: &str = "SPOT_FILL_V1";

/// `SpotFillReceiptEvidence.near`.
fn near(a: Option<&Dec>, b: Option<&Dec>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.sub(b).abs().compare(&Dec::lit("0.000000000001")).is_le(),
        _ => false,
    }
}

#[derive(Clone)]
struct CashFlow {
    order_id: String,
    buy: bool,
    quantity: Dec,
    cash: Dec,
    fee: Dec,
}

#[allow(clippy::too_many_arguments)]
fn cash_flow(
    order_id: &str,
    side: &str,
    price: Option<&Dec>,
    gross: Option<&Dec>,
    net: Option<&Dec>,
    signed_fee: Option<&Dec>,
    currency: Option<&str>,
    fee_usdt: Option<&Dec>,
    allocated: Option<&Dec>,
) -> Result<CashFlow, &'static str> {
    let positive = |v: Option<&Dec>| v.filter(|v| v.signum() > 0).cloned();
    let (Some(price), Some(gross), Some(net), Some(allocated)) = (
        positive(price),
        positive(gross),
        positive(net),
        positive(allocated),
    ) else {
        return Err("MISSING_PROVIDER_FILL_FIELDS");
    };
    if order_id.trim().is_empty() || !(side == "BUY" || side == "SELL") {
        return Err("MISSING_PROVIDER_FILL_FIELDS");
    }
    let (Some(signed_fee), Some(fee_usdt), Some(currency @ ("BTC" | "USDT"))) =
        (signed_fee, fee_usdt, currency)
    else {
        return Err("FEE_RECONCILIATION_INCOMPLETE");
    };
    if signed_fee.signum() > 0 || fee_usdt.signum() < 0 {
        return Err("FEE_RECONCILIATION_INCOMPLETE");
    }
    let buy = side == "BUY";
    if !buy && currency != "USDT" {
        return Err("UNSUPPORTED_SELL_FEE_CURRENCY");
    }
    let base = currency == "BTC";
    let fee = signed_fee.abs();
    // The OKX adapter states a base fee in USDT at eight decimals.
    let expected_usdt = if base {
        fee.mul(&price)
            .set_scale(8, agora_core::dec::Rounding::HalfUp)
    } else {
        fee.clone()
    };
    let expected_net = if buy && base {
        gross.sub(&fee)
    } else {
        gross.clone()
    };
    if !near(Some(&expected_usdt), Some(fee_usdt)) || !near(Some(&expected_net), Some(&net)) {
        return Err("PROVIDER_FEE_OR_NET_QUANTITY_MISMATCH");
    }
    let total = if buy { &net } else { &gross };
    if allocated.compare(total).is_gt() || buy && !near(Some(&allocated), Some(&net)) {
        return Err("INVALID_FILL_ALLOCATION");
    }
    let ratio = allocated
        .div(total, 24, agora_core::dec::Rounding::HalfUp)
        .ok_or("INVALID_FILL_ALLOCATION")?;
    let quote = price.mul(&gross);
    // A base fee on a buy lowers the BTC received, so it is already in the cost.
    let cash = if buy {
        quote.add(&if base { Dec::zero() } else { fee })
    } else {
        quote.sub(&fee).mul(&ratio)
    };
    Ok(CashFlow {
        order_id: order_id.to_string(),
        buy,
        quantity: allocated,
        cash,
        fee: fee_usdt.mul(&ratio),
    })
}

fn receipt(node: &Value) -> Result<CashFlow, &'static str> {
    if as_text(&node["schema"]) != RECEIPT_SCHEMA || as_text(&node["provider"]) != "OKX" {
        return Err("MISSING_RECEIPT_SCHEMA");
    }
    // Java reads a number written as text too.
    let decimal = |key: &str| {
        (node[key].is_number() || node[key].is_string())
            .then(|| Dec::parse(&as_text(&node[key])))
            .flatten()
    };
    let text = |key: &str| node[key].as_str();
    cash_flow(
        &as_text(&node["providerOrderId"]),
        text("side").unwrap_or(""),
        decimal("averagePrice").as_ref(),
        decimal("grossQuantity").as_ref(),
        decimal("netQuantity").as_ref(),
        decimal("signedFee").as_ref(),
        text("feeCurrency"),
        decimal("feeUsdt").as_ref(),
        decimal("allocatedQuantity").as_ref(),
    )
}

struct Proven {
    fee: Dec,
    net_pnl: Dec,
    cost: Dec,
    proceeds: Dec,
    receipts: usize,
}

fn lifecycle(flows: Vec<CashFlow>, identical_duplicates_allowed: bool) -> Result<Proven, String> {
    let mut unique: Vec<CashFlow> = Vec::new();
    for flow in flows {
        match unique.iter().find(|old| old.order_id == flow.order_id) {
            None => unique.push(flow),
            Some(old) => {
                let same = old.buy == flow.buy
                    && near(Some(&old.quantity), Some(&flow.quantity))
                    && near(Some(&old.cash), Some(&flow.cash))
                    && near(Some(&old.fee), Some(&flow.fee));
                if !identical_duplicates_allowed || !same {
                    return Err("DUPLICATE_OR_CONFLICTING_PROVIDER_ORDER".into());
                }
            }
        }
    }
    let zero = Dec::zero;
    let (mut bought, mut sold, mut cost, mut proceeds, mut fees) =
        (zero(), zero(), zero(), zero(), zero());
    for flow in &unique {
        if flow.buy {
            bought = bought.add(&flow.quantity);
            cost = cost.add(&flow.cash);
        } else {
            sold = sold.add(&flow.quantity);
            proceeds = proceeds.add(&flow.cash);
        }
        fees = fees.add(&flow.fee);
    }
    if bought.signum() == 0 {
        return Err("MISSING_BUY_ATTEMPT".into());
    }
    if sold.signum() == 0 {
        return Err("MISSING_SELL_ATTEMPT".into());
    }
    if !near(Some(&bought), Some(&sold)) {
        return Err(format!(
            "UNRECONCILED_BASE_QUANTITY_OR_DUST:residualBtc={}",
            bought.sub(&sold).strip_trailing_zeros().to_plain_string()
        ));
    }
    Ok(Proven {
        fee: fees,
        net_pnl: proceeds.sub(&cost),
        cost,
        proceeds,
        receipts: unique.len(),
    })
}

fn dra_lifecycle(buys: &[Attempt], sells: &[Attempt]) -> Result<Proven, String> {
    if buys.is_empty() {
        return Err("MISSING_BUY_ATTEMPT".into());
    }
    if sells.is_empty() {
        return Err("MISSING_SELL_ATTEMPT".into());
    }
    let all = || buys.iter().chain(sells);
    let terminal = ["RECONCILED_FILLED", "RECONCILED_PARTIAL", "REJECTED"];
    if all().any(|a| !terminal.contains(&a.state.as_str())) {
        return Err("NON_TERMINAL_ATTEMPT".into());
    }
    let applied = |a: &Attempt| a.applied_fill_quantity.as_ref().map(Dec::signum);
    if all().any(|a| a.state == "REJECTED" && applied(a).is_some_and(|s| s != 0)) {
        return Err("REJECTED_ATTEMPT_HAS_APPLIED_FILL".into());
    }
    if all().any(|a| a.state != "REJECTED" && applied(a).is_none_or(|s| s <= 0)) {
        return Err("RECONCILED_ATTEMPT_WITHOUT_APPLIED_FILL".into());
    }
    let filled = |a: &&Attempt| applied(a).is_some_and(|s| s > 0);
    let filled_buys: Vec<&Attempt> = buys.iter().filter(filled).collect();
    let filled_sells: Vec<&Attempt> = sells.iter().filter(filled).collect();
    if filled_buys.is_empty() {
        return Err("MISSING_APPLIED_BUY_FILL".into());
    }
    if filled_sells.is_empty() {
        return Err("MISSING_APPLIED_SELL_FILL".into());
    }
    let lot = filled_buys[0].live_signal_id;
    let tagged = filled_buys
        .into_iter()
        .map(|a| (a, "BUY"))
        .chain(filled_sells.into_iter().map(|a| (a, "SELL")))
        .collect::<Vec<_>>();
    if tagged.iter().any(|(a, _)| {
        a.fee_reconciliation_status.as_deref() != Some("RECONCILED")
            || a.applied_fee_usdt
                .as_ref()
                .is_none_or(|fee| fee.signum() < 0)
    }) {
        return Err("FEE_RECONCILIATION_INCOMPLETE".into());
    }
    let mut flows = Vec::new();
    for (a, expected_side) in tagged {
        let value = a
            .average_price
            .as_ref()
            .zip(a.gross_fill_quantity.as_ref())
            .map(|(price, quantity)| price.mul(quantity));
        if lot.is_none()
            || a.live_signal_id != lot
            || a.strategy_contract.as_deref() != Some(DRA_CONTRACT)
            || a.provider.as_deref() != Some("OKX")
            || a.side != expected_side
            || a.provider_receipt_json
                .as_deref()
                .is_none_or(|r| r.trim().is_empty())
            || !near(
                a.gross_fill_quantity.as_ref(),
                a.applied_fill_quantity.as_ref(),
            )
            || !near(
                a.gross_quote_amount.as_ref(),
                a.applied_gross_quote_amount.as_ref(),
            )
            || !near(a.fee_usdt.as_ref(), a.applied_fee_usdt.as_ref())
            || !near(value.as_ref(), a.gross_quote_amount.as_ref())
        {
            return Err("PROVIDER_APPLIED_FIELDS_MISMATCH".into());
        }
        let allocated = if a.side == "BUY" {
            a.net_fill_quantity.as_ref()
        } else {
            a.gross_fill_quantity.as_ref()
        };
        flows.push(cash_flow(
            a.provider_order_id.as_deref().unwrap_or(""),
            &a.side,
            a.average_price.as_ref(),
            a.gross_fill_quantity.as_ref(),
            a.net_fill_quantity.as_ref(),
            a.signed_fee_amount.as_ref(),
            a.fee_currency.as_deref(),
            a.fee_usdt.as_ref(),
            allocated,
        )?);
    }
    lifecycle(flows, false)
}

fn context(row: &Audit) -> Option<Value> {
    serde_json::from_str(row.context_json.as_deref()?).ok()
}

/// Jackson node equality for flat receipts: decimals compare by value.
fn same_receipt(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(_), Value::Number(_)) => Dec::parse(&as_text(a)) == Dec::parse(&as_text(b)),
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len()
                && x.iter()
                    .all(|(key, value)| y.get(key).is_some_and(|other| same_receipt(value, other)))
        }
        _ => a == b,
    }
}

/// Provider receipts split across lots must account for each order exactly.
fn tv_lifecycle(lot_id: i64, all_rows: &[Audit]) -> Result<Proven, String> {
    let invalid = || "INVALID_OR_INCOMPLETE_FILL_RECEIPT".to_string();
    let receipts = || {
        all_rows
            .iter()
            .filter(|row| row.event_type == RECEIPT_SCHEMA)
    };
    let mut flows = Vec::new();
    let mut relevant: Vec<String> = Vec::new();
    for row in receipts().filter(|row| row.live_signal_id == Some(lot_id)) {
        let node = context(row).ok_or_else(invalid)?;
        relevant.push(as_text(&node["providerOrderId"]));
        flows.push(receipt(&node).map_err(|_| invalid())?);
    }
    let proven = lifecycle(flows, true).map_err(|reason| {
        if reason.starts_with("UNRECONCILED")
            || reason.starts_with("DUPLICATE")
            || reason.starts_with("MISSING_")
        {
            reason
        } else {
            invalid()
        }
    })?;
    let global = || "INVALID_GLOBAL_ALLOCATION_EVIDENCE".to_string();
    let mut common: BTreeMap<String, Value> = BTreeMap::new();
    let mut allocated: BTreeMap<String, Dec> = BTreeMap::new();
    let mut unique: BTreeMap<(String, i64), Value> = BTreeMap::new();
    for row in receipts() {
        let node = context(row).ok_or_else(global)?;
        let order = as_text(&node["providerOrderId"]);
        if !relevant.contains(&order) {
            continue;
        }
        let Some(owner) = row.live_signal_id else {
            return Err("MISSING_ALLOCATION_OWNER".into());
        };
        let flow = receipt(&node).map_err(|_| global())?;
        if let Some(old) = unique.get(&(order.clone(), owner)) {
            if !same_receipt(old, &node) {
                return Err("CONFLICTING_LOT_ALLOCATION".into());
            }
            continue;
        }
        unique.insert((order.clone(), owner), node.clone());
        let mut provider_fields = node;
        if let Some(map) = provider_fields.as_object_mut() {
            map.remove("allocatedQuantity");
        }
        match common.get(&order) {
            Some(prior) if !same_receipt(prior, &provider_fields) => {
                return Err("CONFLICTING_PROVIDER_RECEIPT".into())
            }
            Some(_) => {}
            None => {
                common.insert(order.clone(), provider_fields);
            }
        }
        let total = allocated.entry(order).or_insert_with(Dec::zero);
        *total = total.add(&flow.quantity);
    }
    for order in relevant.iter().collect::<HashSet<_>>() {
        let node = common.get(order).ok_or_else(global)?;
        let field = if as_text(&node["side"]) == "BUY" {
            "netQuantity"
        } else {
            "grossQuantity"
        };
        let quantity = Dec::parse(&as_text(&node[field]));
        if !near(quantity.as_ref(), allocated.get(order)) {
            return Err("INCOMPLETE_OR_EXCESS_PROVIDER_ORDER_ALLOCATION".into());
        }
    }
    Ok(proven)
}

struct Lot {
    id: i64,
    owner: &'static str,
    recorded: Option<Dec>,
    basis: String,
    /// Fee, net PnL, cash cost and net proceeds, when the provider receipts prove them.
    exact: Option<Proven>,
}

async fn evidence(db: &Db, lot: &LiveSignal, tv_receipts: &[Audit]) -> Result<Lot, DbError> {
    let owner = marker(lot).economic_owner();
    let result = match owner {
        "DRA_V1" => dra_lifecycle(
            &db.attempts(lot.id, "BUY").await?,
            &db.attempts(lot.id, "SELL").await?,
        ),
        "TV509" => tv_lifecycle(lot.id, tv_receipts),
        other => {
            let basis = match other {
                "LEGACY_BTC_BASE" | "BTC_BASE_OTHER" => "GROSS_RECORDED_EXCLUDES_FEES",
                _ => "UNKNOWN_PNL_BASIS",
            };
            return Ok(Lot {
                id: lot.id,
                owner,
                recorded: lot.realized_pnl.clone(),
                basis: basis.into(),
                exact: None,
            });
        }
    };
    let (basis, exact) = match result {
        Err(reason) => (reason, None),
        Ok(proven) => match &lot.realized_pnl {
            None => ("MISSING_RECORDED_PNL".to_string(), None),
            Some(recorded) => {
                let tolerance =
                    Dec::lit("0.00000001").mul(&Dec::int(proven.receipts.max(1) as i64));
                if recorded
                    .sub(&proven.net_pnl)
                    .abs()
                    .compare(&tolerance)
                    .is_le()
                {
                    ("EXACT_NET_PROVIDER_RECONCILED".to_string(), Some(proven))
                } else {
                    ("RECORDED_PROVIDER_PNL_MISMATCH".to_string(), None)
                }
            }
        },
    };
    Ok(Lot {
        id: lot.id,
        owner,
        recorded: lot.realized_pnl.clone(),
        basis,
        exact,
    })
}

struct Bucket {
    closed: usize,
    recorded_lots: usize,
    exact_lots: usize,
    recorded: Dec,
    exact: Dec,
    fees: Dec,
    bases: Vec<String>,
}

impl Bucket {
    fn of<'a>(lots: impl Iterator<Item = &'a Lot>) -> Self {
        let mut bucket = Self {
            closed: 0,
            recorded_lots: 0,
            exact_lots: 0,
            recorded: Dec::zero(),
            exact: Dec::zero(),
            fees: Dec::zero(),
            bases: Vec::new(),
        };
        for lot in lots {
            bucket.closed += 1;
            if !bucket.bases.contains(&lot.basis) {
                bucket.bases.push(lot.basis.clone());
            }
            if let Some(recorded) = &lot.recorded {
                bucket.recorded_lots += 1;
                bucket.recorded = bucket.recorded.add(recorded);
            }
            if let Some(proven) = &lot.exact {
                bucket.exact_lots += 1;
                bucket.exact = bucket.exact.add(&proven.net_pnl);
                bucket.fees = bucket.fees.add(&proven.fee);
            }
        }
        bucket
    }

    fn line(&self) -> String {
        let recorded = if self.recorded_lots == 0 {
            "N/A".to_string()
        } else if self.bases.len() > 1 {
            "NOT_COMPARABLE_MIXED_BASIS".to_string()
        } else {
            plain(Some(&self.recorded))
        };
        let exact = |value: &Dec| plain((self.exact_lots > 0).then_some(value));
        format!(
            "closedLots={} recordedPnlLots={} recordedRealizedPnl={recorded} exactNetLots={} exactNetRealizedPnl={} exactLifecycleFees={} basis={}",
            self.closed,
            self.recorded_lots,
            self.exact_lots,
            exact(&self.exact),
            exact(&self.fees),
            if self.bases.is_empty() { "NONE".to_string() } else { self.bases.join(",") },
        )
    }
}

fn window(out: &mut String, name: &str, lots: &[&Lot]) {
    out.push_str(&format!("{name}:\n"));
    let mut owners = vec![
        "DRA_V1",
        "TV509",
        "LEGACY_BTC_BASE",
        "BTC_BASE_OTHER",
        "UNATTRIBUTED",
    ];
    for lot in lots {
        if !owners.contains(&lot.owner) {
            owners.push(lot.owner);
        }
    }
    let mut wrote = false;
    for owner in owners {
        let bucket = Bucket::of(lots.iter().filter(|l| l.owner == owner).copied());
        if bucket.closed > 0 {
            wrote = true;
            out.push_str(&format!("- owner={owner} {}\n", bucket.line()));
        }
    }
    if !wrote {
        out.push_str("- none\n");
    }
    let total = Bucket::of(lots.iter().copied());
    let complete = total.exact_lots == total.closed;
    let scope = if total.closed == 0 {
        "NO_CLOSED_LOTS"
    } else if complete {
        "ALL_CLOSED_LOTS"
    } else {
        "VERIFIED_SUBSET_ONLY"
    };
    let comparable = plain((total.closed > 0 && complete).then_some(&total.exact));
    let status = if total.closed == 0 {
        "NO_CLOSED_LOTS"
    } else if complete {
        "EXACT_NET_COMPLETE"
    } else {
        "MISSING_PROOF_MIXED_OR_INCOMPLETE_BASIS"
    };
    out.push_str(&format!(
        "{name}Summary {} exactCoverage={}/{} exactNetScope={scope} comparableRealizedNetPnl={comparable} comparisonStatus={status}\n",
        total.line(),
        total.exact_lots,
        total.closed,
    ));
}

pub async fn report(db: &Db) -> Result<String, DbError> {
    let day_start = now().date().and_time(chrono::NaiveTime::MIN);
    let receipts = db.audits_of_type(RECEIPT_SCHEMA, TV_STRATEGY_ID).await?;
    let mut closed: Vec<LiveSignal> = db
        .closed_auto_traded()
        .await?
        .into_iter()
        .filter(|lot| !is_short(lot))
        .collect();
    closed.sort_by_key(|lot| (lot.exit_time, lot.id));
    let mut lots = Vec::new();
    let mut today = Vec::new();
    for lot in &closed {
        today.push(lot.exit_time.is_some_and(|at| at >= day_start));
        lots.push(evidence(db, lot, &receipts).await?);
    }
    let daily: Vec<&Lot> = lots
        .iter()
        .zip(&today)
        .filter(|(_, t)| **t)
        .map(|(l, _)| l)
        .collect();
    let cumulative: Vec<&Lot> = lots.iter().collect();
    let mut out = format!("REALIZED_SPOT_PNL_LEDGER\ndayUtc={}\n", day_start.date());
    window(&mut out, "daily", &daily);
    window(&mut out, "cumulative", &cumulative);
    out.push_str("providerCashFlows (latest 50 verified lots):\n");
    for (lot, proven) in cumulative
        .iter()
        .rev()
        .filter_map(|lot| Some((lot, lot.exact.as_ref()?)))
        .take(50)
    {
        out.push_str(&format!(
            "- liveSignalId={} owner={} cashCostUsdt={} netProceedsUsdt={} providerNetPnl={} recordedPnlDelta={}\n",
            lot.id,
            lot.owner,
            plain(Some(&proven.cost)),
            plain(Some(&proven.proceeds)),
            plain(Some(&proven.net_pnl)),
            plain(lot.recorded.as_ref().map(|r| r.sub(&proven.net_pnl)).as_ref()),
        ));
    }
    out.push_str("evidenceGaps (latest 50 incomplete lots):\n");
    for lot in cumulative
        .iter()
        .rev()
        .filter(|lot| lot.exact.is_none())
        .take(50)
    {
        out.push_str(&format!(
            "- liveSignalId={} owner={} reason={}\n",
            lot.id, lot.owner, lot.basis
        ));
    }
    out.push_str(&format!(
        "maximumDrawdown=MISSING_PROOF_NO_MARK_TO_MARKET_EQUITY_SERIES\nmaximumDrawdownScope=FEE_EXACT_ACCOUNT_EQUITY;forwardRecordedSeries=SEE_FORWARD_SPOT_PERFORMANCE\ncomparableTotalPnl=MISSING_PROOF_OPEN_FEES_AND_GRID_LIFECYCLE_NOT_UNIFIED\nrecordedPnlWarning=NOT_COMPARABLE_ACROSS_MIXED_BASIS\nasOf={}",
        instant(Utc::now())
    ));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn receipt_row(
        id: i64,
        side: &str,
        gross: &str,
        net: &str,
        fee: &str,
        currency: &str,
    ) -> Audit {
        let price = if side == "BUY" { "100000" } else { "110000" };
        let fee_usdt = if currency == "BTC" { "0.03000000" } else { fee };
        let allocated = if side == "BUY" { net } else { gross };
        Audit {
            id,
            strategy_id: Some(TV_STRATEGY_ID),
            live_signal_id: Some(1),
            event_type: RECEIPT_SCHEMA.into(),
            reason: None,
            bar_open_time: None,
            event_time: None,
            context_json: Some(format!(
                r#"{{"schema":"SPOT_FILL_V1","provider":"OKX","side":"{side}",
                "providerOrderId":"{id}","averagePrice":{price},"grossQuantity":{gross},
                "netQuantity":{net},"signedFee":-{fee},"feeCurrency":"{currency}",
                "feeUsdt":{fee_usdt},"allocatedQuantity":{allocated}}}"#
            )),
        }
    }

    fn sold(quantity: &str) -> Result<Proven, String> {
        tv_lifecycle(
            1,
            &[
                receipt_row(1, "BUY", "0.0003", "0.0002997", "0.0000003", "BTC"),
                receipt_row(2, "SELL", quantity, quantity, "0.03", "USDT"),
            ],
        )
    }

    /// `SpotFillReceiptEvidence.near` allows 1e-12. A few satoshi-thousandths left over are
    /// not reconciled, although they are below one satoshi.
    #[test]
    fn a_residual_below_one_satoshi_is_not_reconciled_as_in_java() {
        assert_eq!(
            sold("0.00029969613").err().unwrap(),
            "UNRECONCILED_BASE_QUANTITY_OR_DUST:residualBtc=0.00000000387"
        );
        assert!(sold("0.0002997").is_ok());
        assert!(sold("0.000299699999").is_ok());
        assert!(sold("0.000299699998").is_err());
    }

    /// Java computes the base fee in USDT at eight decimals before comparing it.
    #[test]
    fn a_base_fee_is_rounded_to_eight_decimals_before_it_is_compared() {
        let flow = |fee_usdt: &str| {
            let lit = Dec::lit;
            cash_flow(
                "1",
                "BUY",
                Some(&lit("64123.4")),
                Some(&lit("0.0003")),
                Some(&lit("0.000299699877")),
                Some(&lit("-0.000000300123")),
                Some("BTC"),
                Some(&lit(fee_usdt)),
                Some(&lit("0.000299699877")),
            )
            .map(|_| ())
        };
        assert_eq!(flow("0.01924491"), Ok(()));
        assert_eq!(
            flow("0.01924490"),
            Err("PROVIDER_FEE_OR_NET_QUANTITY_MISMATCH")
        );
    }
}
