//! Collects the advice input (`BtcOrderAdviceSnapshotReader`): database rows and OKX reads.

use std::collections::BTreeMap;

use agora_adapters::db::Db;
use agora_adapters::okx::{as_text, Okx};
use agora_core::advice::{pending_text, Bar, Input, PendingOrder};
use agora_core::dec::Dec;
use agora_core::position::{Owner, BTC_BASE_PREFIX};
use chrono::{DateTime, NaiveDateTime, TimeDelta, Timelike};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::report::{is_short, marker};
use crate::text::now;

type Result<T> = std::result::Result<T, String>;

fn number(value: &Dec) -> String {
    value.strip_trailing_zeros().to_plain_string()
}

fn decimal(row: &Value, field: &str) -> Result<Dec> {
    let text = as_text(&row[field]);
    if text.trim().is_empty() {
        return Err(format!("Missing numeric input: {field}"));
    }
    Dec::parse(&text).ok_or_else(|| format!("Invalid numeric input: {field}"))
}

fn parse_orders(rows: &[Value], algo: bool) -> Result<Vec<PendingOrder>> {
    if rows.len() >= 100 {
        return Err("Pending order coverage incomplete".into());
    }
    rows.iter()
        .map(|row| {
            if as_text(&row["instId"]) != "BTC-USDT" {
                return Err("Wrong pending order symbol".into());
            }
            let id = as_text(&row[if algo { "algoId" } else { "ordId" }]);
            let side = as_text(&row["side"]);
            if side == "buy"
                && (as_text(&row["tgtCcy"]) == "quote_ccy" || as_text(&row["ordType"]) == "market")
            {
                return Err("Quote-sized pending buy requires manual review".into());
            }
            if id.is_empty()
                || !id.bytes().all(|b| b.is_ascii_digit())
                || !(side == "buy" || side == "sell")
            {
                return Err("Invalid pending order".into());
            }
            let mut quantity = decimal(row, "sz")?;
            if !algo {
                quantity = quantity.sub(&decimal(row, "accFillSz")?);
            }
            if quantity.signum() < 0 {
                return Err("Invalid pending quantity".into());
            }
            Ok(PendingOrder {
                id: format!("{}{id}", if algo { "algo:" } else { "order:" }),
                kind: as_text(&row["ordType"]),
                side,
                price: (!algo).then(|| decimal(row, "px")).transpose()?,
                remaining_quantity: quantity,
                state: as_text(&row["state"]),
            })
        })
        .collect()
}

fn hour_of(value: NaiveDateTime) -> NaiveDateTime {
    value
        .date()
        .and_hms_opt(value.hour(), 0, 0)
        .unwrap_or(value)
}

pub async fn read(db: &Db, okx: &Okx) -> Result<Input> {
    let started = now();
    let hour = hour_of(started);
    let failed = |error: &dyn std::fmt::Display| error.to_string();
    let raw = db
        .klines_between(
            "BTCUSDT",
            "1h",
            "okx",
            hour - TimeDelta::hours(168),
            hour - TimeDelta::hours(1),
        )
        .await
        .map_err(|e| failed(&e))?;
    let mut bars = Vec::new();
    let mut blockers: Vec<String> = Vec::new();
    for k in raw {
        let times = k.open_time.zip(k.close_time).filter(|(open, close)| {
            let end = *open + TimeDelta::hours(1);
            *close <= started && *close >= end - TimeDelta::seconds(1) && *close <= end
        });
        let exact = k.symbol == "BTCUSDT" && k.source == "okx" && k.interval_code == "1h";
        let Some((open_at, _)) = times.filter(|_| exact) else {
            blockers.push("行情來源或收盤時間不一致".into());
            continue;
        };
        bars.push(Bar {
            open_at,
            open: k.open,
            high: k.high,
            low: k.low,
            close: k.close,
        });
    }
    let mut all = BTreeMap::new();
    for lot in db.open_auto_traded().await.map_err(|e| failed(&e))? {
        all.insert(lot.id, lot);
    }
    for lot in db
        .open_with_marker(BTC_BASE_PREFIX)
        .await
        .map_err(|e| failed(&e))?
    {
        all.insert(lot.id, lot);
    }
    let (mut legacy, mut cost, mut protected) = (Dec::zero(), Dec::zero(), Dec::zero());
    let mut identities = Vec::new();
    for p in all.values() {
        if p.symbol != "BTCUSDT" || is_short(p) {
            continue;
        }
        let owner = marker(p);
        let quantity = p.traded_qty.as_ref().filter(|q| q.signum() > 0);
        let Some(quantity) = quantity
            .filter(|_| !owner.execution_unresolved() && owner.owner() != Owner::AdoptionPending)
        else {
            blockers.push("有尚未確認的 BTC 持倉，暫停新增建議".into());
            continue;
        };
        identities.push(format!(
            "{}:{}:{}:{}",
            p.id,
            number(quantity),
            p.filter_reason.as_deref().unwrap_or("null"),
            p.oco_order_list_id
                .map_or_else(|| "null".into(), |id| id.to_string())
        ));
        if owner.owner() == Owner::AdoptedFromOco
            && p.oco_order_list_id.is_none()
            && p.auto_traded == Some(true)
        {
            let entry = p.actual_entry_price.as_ref().or(p.entry_price.as_ref());
            let Some(entry) = entry.filter(|e| e.signum() > 0) else {
                blockers.push("舊持倉成本缺失".into());
                continue;
            };
            legacy = legacy.add(quantity);
            cost = cost.add(&quantity.mul(entry));
        } else {
            protected = protected.add(quantity);
        }
    }
    let mut pending = parse_orders(
        &okx.btc_pending_orders(None).await.map_err(|e| failed(&e))?,
        false,
    )?;
    for kind in ["oco", "conditional", "trigger", "move_order_stop"] {
        let rows = okx
            .btc_pending_orders(Some(kind))
            .await
            .map_err(|e| failed(&e))?;
        pending.extend(parse_orders(&rows, true)?);
    }
    pending.sort_by(|a, b| a.id.cmp(&b.id));
    let fee = okx
        .spot_taker_fee("BTCUSDT")
        .await
        .map_err(|e| failed(&e))?;
    let rules = okx.instruments("BTC-USDT").await.map_err(|e| failed(&e))?;
    let rules = &rules[0];
    if as_text(&rules["instId"]) != "BTC-USDT"
        || as_text(&rules["instType"]) != "SPOT"
        || as_text(&rules["state"]) != "live"
    {
        blockers.push("BTC 現貨交易規格或交易狀態無效".into());
    }
    let balances = okx.btc_balances().await.map_err(|e| failed(&e))?;
    let details = balances
        .first()
        .filter(|_| balances.len() == 1)
        .and_then(|b| b["details"].as_array())
        .ok_or("Account snapshot incomplete")?;
    let (mut available, mut cash) = (Dec::zero(), Dec::zero());
    let mut seen = false;
    for row in details.iter().filter(|r| as_text(&r["ccy"]) == "BTC") {
        if seen {
            return Err("Duplicate BTC balance".into());
        }
        seen = true;
        available = decimal(row, "availBal")?;
        cash = decimal(row, "cashBal")?;
        if available.signum() < 0 || cash.compare(&available).is_lt() {
            return Err("Invalid BTC balances".into());
        }
    }
    if cash
        .add(&Dec::lit("0.00000001"))
        .compare(&legacy.add(&protected))
        .is_lt()
    {
        blockers.push("交易所 BTC 與持倉紀錄不一致，需先確認成交或轉出，不能重複建議賣出".into());
    }
    let ticker = okx.ticker("BTCUSDT").await.map_err(|e| failed(&e))?;
    if as_text(&ticker["instId"]) != "BTC-USDT" {
        return Err("Wrong ticker venue/symbol".into());
    }
    if db.any_attempt_in_flight().await.map_err(|e| failed(&e))? {
        blockers.push("有交易所委託尚未完成對帳，暫停新增建議".into());
    }
    let finished = now();
    if finished > started + TimeDelta::seconds(30) || hour != hour_of(finished) {
        blockers.push("資料收集跨越有效時間，請重新查詢".into());
    }
    identities.sort();
    let identity = format!(
        "{}|{}|{}|{}|{}|{}|{}|{}|{}|{}",
        identities.join("|"),
        number(&legacy),
        number(&cost),
        number(&available),
        number(&cash),
        number(&fee),
        as_text(&rules["minSz"]),
        as_text(&rules["lotSz"]),
        as_text(&rules["tickSz"]),
        pending_text(&pending)
    );
    let inventory_key = Sha256::digest(identity.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let quote_at = as_text(&ticker["ts"])
        .parse()
        .ok()
        .and_then(DateTime::from_timestamp_millis)
        .ok_or("Missing numeric input: ts")?
        .naive_utc();
    Ok(Input {
        as_of: finished,
        quote_at,
        bid: decimal(&ticker, "bidPx")?,
        ask: decimal(&ticker, "askPx")?,
        last: decimal(&ticker, "last")?,
        bars,
        fee,
        min_quantity: decimal(rules, "minSz")?,
        quantity_step: decimal(rules, "lotSz")?,
        price_tick: decimal(rules, "tickSz")?,
        legacy_quantity: legacy,
        legacy_cost: cost,
        available_btc: available,
        protected_btc: protected,
        pending_orders: pending,
        inventory_key,
        blockers,
    })
}
