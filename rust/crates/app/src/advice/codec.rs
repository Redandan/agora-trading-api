//! JSON of the advice state, field for field as Jackson writes the Java records, so the
//! state file can be read by either implementation.

use agora_adapters::okx::as_text;
use agora_core::advice::{Advice, Economics, Leg, Market, PendingOrder, Policy};
use agora_core::dec::Dec;
use chrono::{DateTime, NaiveDateTime};
use serde_json::{json, Value};

use super::State;
use crate::text::{instant, num, opt_num};

fn moment(value: NaiveDateTime) -> Value {
    json!(instant(value.and_utc()))
}

pub fn market(m: &Market) -> Value {
    json!({
        "last": num(&m.last),
        "atr": num(&m.atr),
        "low24h": num(&m.low_24h),
        "high24h": num(&m.high_24h),
        "ema24": num(&m.ema_24),
        "ema72": num(&m.ema_72),
        "invalidateBelow": num(&m.invalidate_below),
        "invalidateAbove": num(&m.invalidate_above),
    })
}

pub fn advice(a: &Advice) -> Value {
    json!({
        "policyVersion": a.policy_version,
        "asOf": moment(a.as_of),
        "validUntil": moment(a.valid_until),
        "status": a.status,
        "regime": a.regime,
        "reason": a.reason,
        "market": a.market.as_ref().map(market),
        "eligibleBtc": num(&a.eligible_btc),
        "retainedBtc": num(&a.retained_btc),
        "policy": {
            "tradeFraction": num(&a.policy.trade_fraction),
            "cashShare": num(&a.policy.cash_share),
            "validMinutes": a.policy.valid_minutes,
        },
        "orders": a.orders.iter().map(|leg| json!({
            "side": leg.side,
            "price": num(&leg.price),
            "quantity": num(&leg.quantity),
            "condition": leg.condition,
        })).collect::<Vec<_>>(),
        "economics": a.economics.as_ref().map(|e| json!({
            "saleNetUsdt": num(&e.sale_net),
            "rebuyBudgetUsdt": num(&e.rebuy_budget),
            "retainedUsdt": num(&e.retained),
            "additionalBtc": num(&e.additional_btc),
            "cycleFeesUsdt": num(&e.cycle_fees),
            "salePnlBeforeHistoricalBuyFees": num(&e.sale_pnl_before_buy_fees),
        })),
        "inventoryKey": a.inventory_key,
        "existingOrders": a.existing_orders.iter().map(|o| json!({
            "id": o.id,
            "type": o.kind,
            "side": o.side,
            "price": opt_num(o.price.as_ref()),
            "remainingQuantity": num(&o.remaining_quantity),
            "state": o.state,
        })).collect::<Vec<_>>(),
    })
}

pub fn state(s: &State) -> Value {
    json!({
        "schema": s.schema,
        "revision": s.revision,
        "advice": advice(&s.advice),
        "change": s.change,
        "previousPlan": s.previous_plan,
        "deliveredRevision": s.delivered_revision,
        "pendingNotification": s.pending_notification,
        "deliveryStatus": s.delivery_status,
        "deliveredAdvice": s.delivered_advice.as_ref().map(advice),
    })
}

fn decimal(node: &Value) -> Option<Dec> {
    Dec::parse(&as_text(node))
}

fn text(node: &Value) -> Option<String> {
    node.as_str().map(str::to_string)
}

/// Jackson writes an `Instant` as ISO text, or as seconds when configured so.
fn read_moment(node: &Value) -> Option<NaiveDateTime> {
    Some(
        DateTime::parse_from_rfc3339(node.as_str()?)
            .ok()?
            .naive_utc(),
    )
}

fn read_market(n: &Value) -> Option<Market> {
    Some(Market {
        last: decimal(&n["last"])?,
        atr: decimal(&n["atr"])?,
        low_24h: decimal(&n["low24h"])?,
        high_24h: decimal(&n["high24h"])?,
        ema_24: decimal(&n["ema24"])?,
        ema_72: decimal(&n["ema72"])?,
        invalidate_below: decimal(&n["invalidateBelow"])?,
        invalidate_above: decimal(&n["invalidateAbove"])?,
    })
}

pub fn read_advice(n: &Value) -> Option<Advice> {
    let economics = match &n["economics"] {
        Value::Null => None,
        e => Some(Economics {
            sale_net: decimal(&e["saleNetUsdt"])?,
            rebuy_budget: decimal(&e["rebuyBudgetUsdt"])?,
            retained: decimal(&e["retainedUsdt"])?,
            additional_btc: decimal(&e["additionalBtc"])?,
            cycle_fees: decimal(&e["cycleFeesUsdt"])?,
            sale_pnl_before_buy_fees: decimal(&e["salePnlBeforeHistoricalBuyFees"])?,
        }),
    };
    let orders = n["orders"]
        .as_array()?
        .iter()
        .map(|leg| {
            Some(Leg {
                side: text(&leg["side"])?,
                price: decimal(&leg["price"])?,
                quantity: decimal(&leg["quantity"])?,
                condition: text(&leg["condition"])?,
            })
        })
        .collect::<Option<_>>()?;
    let existing_orders = n["existingOrders"]
        .as_array()?
        .iter()
        .map(|o| {
            Some(PendingOrder {
                id: text(&o["id"])?,
                kind: as_text(&o["type"]),
                side: text(&o["side"])?,
                price: decimal(&o["price"]),
                remaining_quantity: decimal(&o["remainingQuantity"])?,
                state: as_text(&o["state"]),
            })
        })
        .collect::<Option<_>>()?;
    Some(Advice {
        policy_version: text(&n["policyVersion"])?,
        as_of: read_moment(&n["asOf"])?,
        valid_until: read_moment(&n["validUntil"])?,
        status: text(&n["status"])?,
        regime: text(&n["regime"])?,
        reason: text(&n["reason"])?,
        market: match &n["market"] {
            Value::Null => None,
            m => Some(read_market(m)?),
        },
        eligible_btc: decimal(&n["eligibleBtc"])?,
        retained_btc: decimal(&n["retainedBtc"])?,
        policy: Policy {
            trade_fraction: decimal(&n["policy"]["tradeFraction"])?,
            cash_share: decimal(&n["policy"]["cashShare"])?,
            valid_minutes: n["policy"]["validMinutes"].as_i64()?,
        },
        orders,
        economics,
        inventory_key: text(&n["inventoryKey"])?,
        existing_orders,
    })
}

/// `None` for anything that is not a complete state; the caller must not overwrite it.
pub fn read_state(n: &Value) -> Option<State> {
    let state = State {
        schema: text(&n["schema"])?,
        revision: n["revision"].as_i64()?,
        advice: read_advice(&n["advice"])?,
        change: text(&n["change"])?,
        previous_plan: text(&n["previousPlan"])?,
        delivered_revision: n["deliveredRevision"].as_i64()?,
        pending_notification: n["pendingNotification"].as_bool()?,
        delivery_status: text(&n["deliveryStatus"])?,
        delivered_advice: match &n["deliveredAdvice"] {
            Value::Null => None,
            a => Some(read_advice(a)?),
        },
    };
    (state.schema == agora_core::advice::VERSION && state.revision >= 1).then_some(state)
}
