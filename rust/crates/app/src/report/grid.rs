//! The two read-only OKX native grid tools (`OkxNativeGridMcpTools`).

use std::collections::{BTreeMap, BTreeSet, HashSet};

use agora_adapters::okx::{as_text, Okx, OkxError};
use agora_core::dec::Dec;
use chrono::{DateTime, Utc};
use serde_json::{json, Map, Value};

use crate::text::{divide, instant, num, pretty};

type Result<T> = std::result::Result<T, OkxError>;

const MAX_TICKER_AGE_MS: i64 = 60_000;
const MAX_FUTURE_SKEW_MS: i64 = 5_000;
const FILL_PAGE_LIMIT: u32 = 100;
const MAX_FILL_PAGES: usize = 100;
const MAX_SUB_ORDER_PAGES: usize = 10;

fn set(object: &mut Map<String, Value>, key: &str, value: Value) {
    object.insert(key.to_string(), value);
}

fn array(value: Value) -> Vec<Value> {
    match value {
        Value::Array(items) => items,
        _ => Vec::new(),
    }
}

fn decimal(node: &Value) -> Option<Dec> {
    Dec::parse(&as_text(node))
}

fn positive(node: &Value) -> Option<Dec> {
    decimal(node).filter(|v| v.signum() > 0)
}

fn is_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

/// OKX ids are decimal integers that fit comfortably in `u128`.
fn numeric_id(text: &str) -> Option<u128> {
    is_digits(text).then(|| text.parse().ok()).flatten()
}

/// `NativeSpotGridRangeObservation`.
fn observe(bot: &Value, ticker: Option<&Value>, at: DateTime<Utc>) -> Value {
    let mut out = Map::new();
    let instrument = as_text(&bot["instId"]);
    for (key, value) in [
        ("schema", json!("OKX_SPOT_GRID_RANGE_V1")),
        ("algoId", json!(as_text(&bot["algoId"]))),
        ("instId", json!(instrument)),
        ("providerState", json!(as_text(&bot["state"]))),
        ("observedAtUtc", json!(instant(at))),
        ("maximumTickerAgeMs", json!(MAX_TICKER_AGE_MS)),
        ("rangeStatus", json!("MISSING_PROOF")),
        ("outOfRange", Value::Null),
        ("deviationFromNearestBoundaryPercent", Value::Null),
        ("operatorReviewRequired", json!(true)),
        ("automaticAdjustmentAllowed", json!(false)),
    ] {
        set(&mut out, key, value);
    }
    let missing = |mut out: Map<String, Value>, reason: &str| {
        set(&mut out, "reason", json!(reason));
        Value::Object(out)
    };
    let range = positive(&bot["minPx"]).zip(positive(&bot["maxPx"]));
    let Some((lower, upper)) = range.filter(|(low, high)| low.compare(high).is_lt()) else {
        return missing(out, "INVALID_PROVIDER_RANGE");
    };
    set(&mut out, "lowerPrice", num(&lower));
    set(&mut out, "upperPrice", num(&upper));
    let Some(ticker) = ticker.filter(|t| !t.is_null()) else {
        return missing(out, "TICKER_UNAVAILABLE");
    };
    if instrument.trim().is_empty()
        || instrument != as_text(&ticker["instId"])
        || as_text(&ticker["instType"]) != "SPOT"
    {
        return missing(out, "TICKER_INSTRUMENT_MISMATCH");
    }
    let Some(price) = positive(&ticker["last"]) else {
        return missing(out, "INVALID_TICKER_PRICE");
    };
    set(&mut out, "lastPrice", num(&price));
    let timestamp = as_text(&ticker["ts"])
        .parse::<i64>()
        .ok()
        .filter(|t| *t > 0)
        .and_then(|t| Some((t, DateTime::from_timestamp_millis(t)?)));
    let Some((millis, moment)) = timestamp else {
        return missing(out, "INVALID_TICKER_TIMESTAMP");
    };
    set(&mut out, "tickerTimestampUtc", json!(instant(moment)));
    let age = at.timestamp_millis() - millis;
    set(&mut out, "tickerAgeMs", json!(age));
    if age < -MAX_FUTURE_SKEW_MS {
        return missing(out, "FUTURE_TICKER_TIMESTAMP");
    }
    if age > MAX_TICKER_AGE_MS {
        return missing(out, "STALE_TICKER");
    }
    let above = price.compare(&upper).is_gt();
    let below = price.compare(&lower).is_lt();
    let percent =
        |distance: Dec, boundary: &Dec| divide(&distance.mul(&Dec::int(100)), boundary, 8);
    let deviation = if above {
        percent(price.sub(&upper), &upper)
    } else if below {
        percent(lower.sub(&price), &lower)
    } else {
        Some(Dec::zero())
    };
    let status = if above {
        "ABOVE_RANGE"
    } else if below {
        "BELOW_RANGE"
    } else {
        "WITHIN_RANGE"
    };
    set(&mut out, "rangeStatus", json!(status));
    set(&mut out, "outOfRange", json!(above || below));
    set(
        &mut out,
        "deviationFromNearestBoundaryPercent",
        deviation.as_ref().map_or(Value::Null, num),
    );
    set(&mut out, "operatorReviewRequired", json!(above || below));
    let reason = if above || below {
        "PRICE_OUTSIDE_CONFIGURED_GRID"
    } else {
        "PRICE_WITHIN_CONFIGURED_GRID"
    };
    missing(out, reason)
}

async fn ticker(okx: &Okx, instrument: &str) -> Option<Value> {
    okx.ticker(instrument).await.ok()
}

pub async fn status(okx: &Okx, include_history: bool) -> Result<String> {
    let mut report = Map::new();
    for (key, value) in [
        ("tool", json!("getOkxNativeSpotGridStatus")),
        (
            "boundary",
            json!("READ_ONLY_OKX_NATIVE_SPOT_GRID_NO_BOT_MUTATION"),
        ),
        ("migrationTarget", json!("OKX_NATIVE_SPOT_GRID")),
        ("customGridCreateResumeDeprecated", json!(true)),
        ("nativeGridCreateAllowed", json!(false)),
        ("nativeGridStopAllowed", json!(false)),
        ("orderSent", json!(false)),
    ] {
        set(&mut report, key, value);
    }
    let active = array(okx.grid_orders(false).await?);
    set(&mut report, "active", Value::Array(active.clone()));
    set(&mut report, "activeCount", json!(active.len()));
    let mut tickers: BTreeMap<String, Option<Value>> = BTreeMap::new();
    let mut observations = Vec::new();
    for bot in &active {
        let instrument = as_text(&bot["instId"]);
        if !tickers.contains_key(&instrument) {
            let snapshot = ticker(okx, &instrument).await;
            tickers.insert(instrument.clone(), snapshot);
        }
        observations.push(observe(bot, tickers[&instrument].as_ref(), Utc::now()));
    }
    let outside = observations
        .iter()
        .filter(|o| o["outOfRange"] == json!(true))
        .count();
    let unknown = observations
        .iter()
        .filter(|o| o["rangeStatus"] == "MISSING_PROOF")
        .count();
    set(&mut report, "rangeObservations", Value::Array(observations));
    set(&mut report, "outOfRangeCount", json!(outside));
    set(&mut report, "rangeMissingProofCount", json!(unknown));
    if include_history {
        let history = array(okx.grid_orders(true).await?);
        let count = history.len();
        set(&mut report, "history", Value::Array(history));
        set(&mut report, "historyCount", json!(count));
    }
    Ok(pretty(&Value::Object(report)))
}

struct Inventory {
    orders: Vec<Value>,
    pages: usize,
    complete: bool,
    reason: String,
}

/// `NativeSpotGridSubOrderInventory`: every page must advance and belong to this bot.
async fn sub_orders(okx: &Okx, algo_id: &str, live: bool, expected: Option<usize>) -> Inventory {
    let mut orders = Vec::new();
    let mut seen = HashSet::new();
    let mut cursor: Option<u128> = None;
    let done = |orders, pages, complete, reason: &str| Inventory {
        orders,
        pages,
        complete,
        reason: reason.to_string(),
    };
    for page_number in 1..=MAX_SUB_ORDER_PAGES {
        let after = cursor.map(|c| c.to_string());
        let page = match okx.grid_sub_orders(algo_id, live, after.as_deref()).await {
            Ok(page) => page,
            Err(error) => {
                let code = error
                    .0
                    .strip_prefix("OKX API error [code=")
                    .and_then(|rest| rest.split_once(']'))
                    .map(|(code, _)| code)
                    .filter(|code| is_digits(code));
                let reason = code.map_or_else(
                    || "SUB_ORDER_PAGE_UNAVAILABLE".to_string(),
                    |code| format!("SUB_ORDER_PROVIDER_ERROR_{code}"),
                );
                return done(orders, page_number, false, &reason);
            }
        };
        let Value::Array(page) = page else {
            return done(orders, page_number, false, "INVALID_SUB_ORDER_PAGE");
        };
        if page.is_empty() {
            if expected.is_some_and(|count| count != orders.len()) {
                return done(orders, page_number, false, "LIVE_DETAIL_COUNT_MISMATCH");
            }
            return done(orders, page_number, true, "EXHAUSTED");
        }
        let mut oldest: Option<u128> = None;
        for order in page {
            let id = as_text(&order["ordId"]);
            let valid = numeric_id(&id).filter(|numeric| {
                *numeric > 0
                    && seen.insert(id.clone())
                    && cursor.is_none_or(|c| *numeric < c)
                    && as_text(&order["algoId"]) == algo_id
                    && as_text(&order["instId"]) == "BTC-USDT"
                    && (!live
                        || ["live", "partially_filled", "cancelling"]
                            .contains(&as_text(&order["state"]).as_str()))
            });
            let Some(numeric) = valid else {
                return done(
                    orders,
                    page_number,
                    false,
                    "INVALID_OR_NON_ADVANCING_SUB_ORDER_PAGE",
                );
            };
            orders.push(order);
            oldest = Some(oldest.map_or(numeric, |o| o.min(numeric)));
        }
        if let Some(count) = expected {
            if orders.len() > count {
                return done(orders, page_number, false, "LIVE_DETAIL_COUNT_MISMATCH");
            }
            if orders.len() == count {
                return done(orders, page_number, true, "LIVE_DETAIL_COUNT_MATCHED");
            }
        }
        cursor = oldest;
    }
    done(
        orders,
        MAX_SUB_ORDER_PAGES,
        false,
        "SUB_ORDER_PAGE_LIMIT_REACHED",
    )
}

fn proven_single_fill(
    detail: &Value,
    order_id: &str,
    trades: &mut HashSet<String>,
) -> Option<Value> {
    if as_text(&detail["ordId"]) != order_id
        || !as_text(&detail["state"]).eq_ignore_ascii_case("filled")
    {
        return None;
    }
    let trade = as_text(&detail["tradeId"]);
    let side = as_text(&detail["side"]).to_ascii_lowercase();
    if trade.trim().is_empty()
        || !(side == "buy" || side == "sell")
        || as_text(&detail["feeCcy"]).trim().is_empty()
        || !is_digits(&as_text(&detail["fillTime"]))
    {
        return None;
    }
    let size = positive(&detail["fillSz"])?;
    let accumulated = positive(&detail["accFillSz"])?;
    let price = positive(&detail["fillPx"])?;
    let average = positive(&detail["avgPx"])?;
    decimal(&detail["fee"])?;
    if size.compare(&accumulated).is_ne()
        || price.compare(&average).is_ne()
        || !trades.insert(trade)
    {
        return None;
    }
    let mut receipt = detail.clone();
    receipt.as_object_mut()?.insert(
        "evidenceSource".into(),
        json!("ORDER_DETAIL_PROVEN_SINGLE_FILL"),
    );
    Some(receipt)
}

struct Fills {
    rows: Vec<Value>,
    pages: usize,
    fallbacks: usize,
    complete: bool,
}

async fn fill_history(okx: &Okx, order_ids: &BTreeSet<String>) -> Result<Fills> {
    let mut out = Fills {
        rows: Vec::new(),
        pages: 0,
        fallbacks: 0,
        complete: true,
    };
    let mut bills = HashSet::new();
    let mut trades = HashSet::new();
    for order_id in order_ids {
        let mut cursor: Option<String> = None;
        let mut order_complete = false;
        let mut cursors = HashSet::new();
        for _ in 0..MAX_FILL_PAGES {
            if !cursors.insert(cursor.clone()) {
                out.complete = false;
                break;
            }
            let response = okx
                .fill_history_page("BTC-USDT", order_id, FILL_PAGE_LIMIT, cursor.as_deref())
                .await?;
            out.pages += 1;
            let data = response["data"].as_array();
            let Some(data) = data.filter(|_| as_text(&response["code"]) == "0") else {
                out.complete = false;
                break;
            };
            if data.is_empty() {
                if cursor.is_some() {
                    order_complete = true;
                } else {
                    let detail = okx.order("BTC-USDT", order_id).await?;
                    if let Some(fill) = proven_single_fill(&detail, order_id, &mut trades) {
                        out.rows.push(fill);
                        out.fallbacks += 1;
                        order_complete = true;
                    }
                }
                break;
            }
            let requested = cursor.as_deref().and_then(numeric_id);
            let mut prior: Option<u128> = None;
            let mut next = None;
            let mut valid = requested.is_some() || cursor.is_none();
            for fill in data {
                let bill = as_text(&fill["billId"]);
                let trade = as_text(&fill["tradeId"]);
                let numeric = numeric_id(&bill);
                let accepted = numeric.filter(|n| {
                    as_text(&fill["ordId"]) == *order_id
                        && !trade.trim().is_empty()
                        && bills.insert(bill.clone())
                        && trades.insert(trade.clone())
                        && requested.is_none_or(|c| *n < c)
                        && prior.is_none_or(|p| *n < p)
                });
                if accepted.is_none() {
                    valid = false;
                    break;
                }
                prior = accepted;
                next = Some(bill);
                out.rows.push(fill.clone());
            }
            if !valid || next.is_none() || next == cursor {
                out.complete = false;
                break;
            }
            cursor = next;
        }
        if !order_complete {
            out.complete = false;
        }
    }
    Ok(out)
}

/// Signed base and quote flow of the bot's fills; `false` when any field is unusable.
fn cash_flow(fills: &[Value]) -> (Dec, Dec, bool) {
    let (mut base, mut quote, mut complete) = (Dec::zero(), Dec::zero(), true);
    for fill in fills {
        let parsed = (
            positive(&fill["fillPx"]),
            positive(&fill["fillSz"]),
            decimal(&fill["fee"]),
        );
        let (Some(price), Some(quantity), Some(fee)) = parsed else {
            complete = false;
            continue;
        };
        match as_text(&fill["side"]).to_ascii_uppercase().as_str() {
            "BUY" => {
                base = base.add(&quantity);
                quote = quote.sub(&price.mul(&quantity));
            }
            "SELL" => {
                base = base.sub(&quantity);
                quote = quote.add(&price.mul(&quantity));
            }
            _ => complete = false,
        }
        match as_text(&fill["feeCcy"]).to_ascii_uppercase().as_str() {
            "BTC" => base = base.add(&fee),
            "USDT" => quote = quote.add(&fee),
            _ => complete = false,
        }
    }
    (base, quote, complete)
}

fn find<'a>(bots: &'a [Value], algo_id: &str) -> Option<&'a Value> {
    bots.iter().find(|bot| as_text(&bot["algoId"]) == algo_id)
}

/// `algo_id` must already be digits only.
pub async fn evidence(okx: &Okx, algo_id: &str) -> Result<String> {
    let mut blockers: Vec<&str> = Vec::new();
    let active = array(okx.grid_orders(false).await?);
    let history = array(okx.grid_orders(true).await?);
    let active_bot = find(&active, algo_id);
    let history_bot = find(&history, algo_id);
    let terminal = active_bot.is_none() && history_bot.is_some();
    let detail = array(okx.grid_details(algo_id).await?);

    let mut report = Map::new();
    let mut put = |key: &str, value: Value| set(&mut report, key, value);
    put("tool", json!("getOkxNativeSpotGridAcceptanceEvidence"));
    put(
        "boundary",
        json!("READ_ONLY_NATIVE_GRID_EXACT_EVIDENCE_NO_MUTATION"),
    );
    put("algoId", json!(algo_id));
    put("instrument", json!("BTC-USDT"));
    put("orderSent", json!(false));
    put("botMutation", json!(false));
    put("databaseMutation", json!(false));
    // Keeps its place; filled in once every check has run.
    put("blockers", Value::Null);
    let lifecycle = if active_bot.is_some() {
        "ACTIVE"
    } else if history_bot.is_some() {
        "HISTORY_TERMINAL"
    } else {
        "NOT_FOUND"
    };
    put("providerLifecycle", json!(lifecycle));
    put("terminalProviderStateProven", json!(terminal));
    if let Some(bot) = active_bot {
        put("activeBot", bot.clone());
    }
    if let Some(bot) = history_bot {
        put("historyBot", bot.clone());
    }
    if active_bot.is_none() && history_bot.is_none() {
        blockers.push("PROVIDER_BOT_NOT_FOUND");
    }
    put("providerDetail", Value::Array(detail.clone()));
    if detail.is_empty() {
        blockers.push("PROVIDER_BOT_DETAIL_MISSING");
    }
    if let Some(bot) = active_bot.or_else(|| find(&detail, algo_id)) {
        let snapshot = ticker(okx, &as_text(&bot["instId"])).await;
        put(
            "rangeObservation",
            observe(bot, snapshot.as_ref(), Utc::now()),
        );
    }
    let filled = sub_orders(okx, algo_id, false, None).await;
    let expected = find(&detail, algo_id)
        .filter(|bot| as_text(&bot["instId"]) == "BTC-USDT" && as_text(&bot["state"]) == "running")
        .map(|bot| as_text(&bot["activeOrdNum"]))
        .filter(|count| is_digits(count))
        .and_then(|count| count.parse().ok());
    let live = sub_orders(okx, algo_id, true, expected).await;
    put("filledSubOrderPageCount", json!(filled.pages));
    put("liveSubOrderPageCount", json!(live.pages));
    put("filledSubOrderInventoryComplete", json!(filled.complete));
    put("liveSubOrderInventoryComplete", json!(live.complete));
    put("filledSubOrderInventoryReason", json!(filled.reason));
    put("liveSubOrderInventoryReason", json!(live.reason));
    put(
        "noLiveSubOrdersProven",
        json!(live.complete && live.orders.is_empty()),
    );
    if !filled.complete {
        blockers.push("FILLED_SUB_ORDER_INVENTORY_INCOMPLETE");
    }
    if !live.complete {
        blockers.push("LIVE_SUB_ORDER_INVENTORY_INCOMPLETE");
    }
    put("filledSubOrders", Value::Array(filled.orders.clone()));
    put("liveSubOrders", Value::Array(live.orders.clone()));
    put("filledSubOrderCount", json!(filled.orders.len()));
    put("liveSubOrderCount", json!(live.orders.len()));
    if !live.orders.is_empty() {
        blockers.push("LIVE_SUB_ORDERS_REMAIN");
    }
    let mut groups: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut order_ids = BTreeSet::new();
    for order in &filled.orders {
        let id = as_text(&order["ordId"]);
        if !id.trim().is_empty() {
            order_ids.insert(id);
        }
        let group = as_text(&order["groupId"]);
        let side = as_text(&order["side"]).to_ascii_uppercase();
        if !group.trim().is_empty() && (side == "BUY" || side == "SELL") {
            groups.entry(group).or_default().insert(side);
        }
    }
    let pairs = groups.values().filter(|sides| sides.len() == 2).count();
    put("completedProviderGroupPairCount", json!(pairs));
    if pairs < 1 {
        blockers.push("NO_COMPLETED_PROVIDER_BUY_SELL_GROUP_PAIR");
    }
    let fills = fill_history(okx, &order_ids).await?;
    put("fillHistoryPageCount", json!(fills.pages));
    put("fillHistoryTotalCount", json!(fills.rows.len()));
    put("orderDetailSingleFillFallbackCount", json!(fills.fallbacks));
    put("fillHistoryCoverageComplete", json!(fills.complete));
    if !fills.complete {
        blockers.push("FILL_HISTORY_PAGINATION_INCOMPLETE");
    }
    let bot_fills: Vec<Value> = fills
        .rows
        .iter()
        .filter(|fill| {
            as_text(&fill["algoId"]) == algo_id || order_ids.contains(&as_text(&fill["ordId"]))
        })
        .cloned()
        .collect();
    let covered: BTreeSet<String> = bot_fills
        .iter()
        .map(|fill| as_text(&fill["ordId"]))
        .filter(|id| order_ids.contains(id))
        .collect();
    let all_covered = covered.len() == order_ids.len();
    let (base, quote, fees_complete) = cash_flow(&bot_fills);
    put("providerFills", Value::Array(bot_fills.clone()));
    put("providerFillCount", json!(bot_fills.len()));
    put("signedFeeCoverageComplete", json!(fees_complete));
    put("filledSubOrderFillCoverageComplete", json!(all_covered));
    put("netBaseFlowBtc", num(&base));
    put("signedFeeNetQuoteCashFlowUsdt", num(&quote));
    let coverage = if filled.complete && fills.complete && all_covered && fees_complete {
        "FETCHED_BOT_SUB_ORDER_FILLS"
    } else {
        "PARTIAL_FETCHED_FILLS_ONLY"
    };
    put("cashFlowCoverage", json!(coverage));
    put("baseFlowIsCurrentHolding", json!(false));
    if bot_fills.is_empty() {
        blockers.push("NO_PROVIDER_FILLS_BOUND_TO_BOT");
    }
    if !all_covered {
        blockers.push("SUB_ORDER_FILL_COVERAGE_INCOMPLETE");
    }
    if !fees_complete {
        blockers.push("SIGNED_FEE_OR_FILL_FIELDS_INCOMPLETE");
    }
    let instruments = okx.instruments("BTC-USDT").await?;
    if instruments[0].is_null() {
        return Err(OkxError("OKX instrument not found: BTC-USDT".into()));
    }
    let lot = decimal(&instruments[0]["lotSz"]);
    put("providerLotSizeBtc", lot.as_ref().map_or(Value::Null, num));
    let within = lot.is_some_and(|lot| base.abs().compare(&lot).is_le());
    put("baseResidualWithinOneLot", json!(within));
    if !within {
        blockers.push("BASE_RESIDUAL_EXCEEDS_ONE_LOT");
    }
    if !terminal {
        blockers.push("BOT_NOT_TERMINAL_IN_PROVIDER_HISTORY");
    }
    let exact = terminal
        && live.orders.is_empty()
        && pairs >= 1
        && filled.complete
        && live.complete
        && fills.complete
        && !bot_fills.is_empty()
        && all_covered
        && fees_complete
        && within
        && blockers.is_empty();
    put("exactNetPnlProven", json!(exact));
    if exact {
        put("exactNetPnlUsdt", num(&quote));
    }
    put("functionalAcceptance", json!("NOT_YET_PROVEN"));
    put(
        "functionalAcceptanceReason",
        json!("This receipt proves provider trade economics only; an active bot is not exact-net performance evidence."),
    );
    put("blockers", json!(blockers));
    Ok(pretty(&Value::Object(report)))
}
