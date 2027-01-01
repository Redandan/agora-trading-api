//! Which lane results become notices. Of these lanes, Java messages only about owner
//! 509 orders; the DRA notices are additions for what it only writes to the audit table.

use std::collections::BTreeMap;
use std::sync::atomic::Ordering;

use agora_adapters::db::Kline;
use agora_core::dec::Dec;
use agora_core::position::Position;
use agora_lane_dra::{BarReport, LaneEvent, MaintenanceReport};
use agora_notify::{render, Kind};
use agora_trade::stamp;
use chrono::{NaiveDateTime, NaiveTime, TimeDelta, Utc};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::Core;

/// `TelegramServiceImpl.normalizeTradingMessage` for the owner 509 messages: one that the
/// classifier takes for an actionable trade gets an action and a tag line.
pub(super) fn java_text(message: &str) -> String {
    let text = message.to_lowercase();
    let any = |words: &[&str]| words.iter().any(|word| text.contains(word));
    let read_only = any(&[
        "review_only",
        "read_only",
        "shadow_info",
        "read-only",
        "非交易指令",
        "不是 buy/sell",
        "不是買入/賣出指令",
        "僅觀察，不影響實際下單",
        "僅觀察，不影響實際策略",
        "不是買賣指令",
    ]);
    let actionable = any(&[
        "買入訊號",
        "買入信號",
        "sell signal",
        "buy signal",
        "autotrade",
        "auto trade",
        "自動下單",
        "下單",
        "oco",
        "daily loss",
        "熔斷",
        "止盈",
        "止損",
        "grid #",
        "grid#",
    ]);
    if read_only || !actionable {
        return message.to_string();
    }
    let mut out = message.trim().to_string();
    if !out.starts_with('【') {
        out = format!("【交易保護】\n{out}");
    }
    if !out.contains("處置：") {
        out += "\n處置：需要檢查";
    }
    if !out.contains("標籤：") {
        out += "\n標籤：交易提醒 / 需檢查";
    }
    out
}

pub(super) fn lane_died(core: &Core, lane: &str, error: &str) {
    tracing::error!("[KlineDispatch] lane {lane} failed: {error}");
    core.alert(
        Kind::StrategyError,
        format!("strategy-error:{lane}"),
        render::strategy_error(lane, error, Utc::now()),
    );
}

/// One notice per owner and cause; the kind's cooldown keeps a lasting cause quiet.
fn blocked(core: &Core, owner: &str, side: &str, code: &str) {
    // What follows a colon is free error text, which would make every notice new.
    let cause = code.split(':').next().unwrap_or(code);
    let (kind, text) = if cause.starts_with("STRATEGY_EXPOSURE_CAP_") {
        let text = render::limit_reached(owner, code, Utc::now());
        (Kind::LimitReached, text)
    } else {
        let text = render::order_blocked(owner, side, code, Utc::now());
        (Kind::OrderBlocked, text)
    };
    core.alert(kind, format!("blocked:{owner}:{cause}"), text);
}

/// What owner 509 only writes to the audit table when it does not order.
fn blocked_509(core: &Core, report: &agora_lane_509::Report) {
    for (_, record) in &report.audits {
        let decision = record.context.get("decision").and_then(Value::as_str);
        let (side, code) = match (record.event_type, decision) {
            ("ENTRY_SKIP", Some("BUY")) => ("買進", record.blocker.as_deref()),
            ("ENTRY_SKIP", Some("SELL")) => ("出場", record.blocker.as_deref()),
            ("AUTOTRADE_FAIL", Some("SELL")) => (
                "出場",
                record
                    .reason
                    .as_deref()
                    .filter(|r| *r == "EXIT_INSTRUMENT_RULES_UNAVAILABLE"),
            ),
            _ => continue,
        };
        let Some(code) = code else {
            continue;
        };
        // A redelivered bar is normal, and a stuck reservation has its own notice.
        if code.starts_with("DUPLICATE_BAR") || code == "UNRESOLVED_509_ORDER_RESERVATION" {
            continue;
        }
        blocked(core, "509", side, code);
    }
    if let Some(code) = report.exit_skipped {
        blocked(core, "509", "出場", code);
    }
}

/// The DRA checks that leave a lot unsold. A lot below the minimum size is reported by
/// `stranded_lot`, and unconfirmed orders by `unresolved`.
const DRA_EXIT_BLOCKERS: [&str; 9] = [
    "DRA_SINGLE_LOT_INVARIANT_BROKEN",
    "DRA_OPEN_LOT_ACCOUNTING_INCOMPLETE",
    "DRA_EXIT_INSTRUMENT_RULES_UNAVAILABLE",
    "DRA_EXIT_PRICE_PROTECTION_UNAVAILABLE",
    "DRA_EXIT_BTC_BALANCE_UNAVAILABLE",
    "DRA_OWNED_BTC_NOT_FULLY_AVAILABLE",
    "DRA_SELL_ATTEMPT_RESERVATION_FAILED",
    "DRA_RESERVED_SELL_QUANTITY_MISMATCH",
    "DRA_SELL_EVIDENCE_RESERVATION_FAILED",
];

fn blocked_dra(core: &Core, report: &BarReport) {
    for event in &report.events {
        let code = [&event.blocker, &event.reason]
            .into_iter()
            .flatten()
            .find(|code| DRA_EXIT_BLOCKERS.contains(&code.as_str()));
        if let Some(code) = code {
            blocked(core, "DRA", "出場", code);
        }
    }
    if report.exit_price_unavailable {
        blocked(core, "DRA", "出場", "DRA_EXIT_PRICE_UNAVAILABLE");
    }
}

pub(super) fn owner_509(core: &Core, report: &agora_lane_509::Report) {
    blocked_509(core, report);
    for alert in &report.alerts {
        let kind = match alert.level {
            agora_lane_509::Level::Critical => Kind::TradeAlert,
            agora_lane_509::Level::Info => Kind::TradeFill,
        };
        let key = format!("tv509:{:x}", Sha256::digest(alert.message.as_bytes()));
        core.alert(kind, key, java_text(&alert.message));
    }
    if let Some(error) = &report.error {
        lane_died(core, "tv509", error);
    }
    let incomplete = report.decision.live.as_ref().is_some_and(|live| {
        live.details.get("tradingview_history_complete") == Some(&Value::Bool(false))
    });
    if incomplete {
        core.alert(
            Kind::HistoryIncomplete,
            "history-incomplete:tv509",
            render::history_incomplete(
                "Binance BTCUSDT 1d",
                "509 重播歷史不完整，不會下單",
                Utc::now(),
            ),
        );
    }
}

fn unresolved(core: &Core, events: &[LaneEvent]) {
    for event in events {
        let code = [&event.reason, &event.blocker]
            .into_iter()
            .flatten()
            .find(|code| code.contains("UNRESOLVED") || code.contains("SUBMISSION_REJECTED"));
        let Some(code) = code else {
            continue;
        };
        let context: Value = event
            .context_json
            .as_deref()
            .and_then(|json| serde_json::from_str(json).ok())
            .unwrap_or_default();
        let order = context["clientOrderId"].as_str().unwrap_or("未知");
        let text = if code.contains("SUBMISSION_REJECTED") {
            render::dra_order_rejected(order, code, Utc::now())
        } else {
            render::dra_order_unresolved(order, code, Utc::now())
        };
        core.alert(
            Kind::DraOrderUnresolved,
            format!("dra-unresolved:{code}:{order}"),
            text,
        );
    }
}

pub(super) fn maintenance(core: &Core, report: &MaintenanceReport) {
    unresolved(core, &report.events);
    for error in &report.errors {
        tracing::warn!("[DRA-Reconciliation] {error}");
    }
}

/// A lot too small to sell stays open and keeps the DRA lane from buying.
pub(super) async fn stranded_lot(core: &Core) {
    let Some((lot, quantity)) = core.dra.stranded_lot().await else {
        return;
    };
    core.alert(
        Kind::OrderStuck,
        format!("stranded-lot:{lot}"),
        render::stranded_lot(lot, &quantity, Utc::now()),
    );
}

/// Consecutive failed reads before anybody is told: twenty to thirty minutes of failure.
const ACCOUNT_FAILURES: u32 = 3;

/// A signed read, so that a key OKX no longer accepts is noticed before an order needs
/// it. It proves reading only, not the right to trade.
pub(super) async fn okx_account(core: &Core) {
    if !core.settings.okx.enabled {
        return;
    }
    let error = match core.account.trading_holdings().await {
        Ok(holdings) => {
            core.account_failures.store(0, Ordering::Relaxed);
            // `cash` counts what resting orders have frozen; the coins are still there.
            let held = holdings
                .into_iter()
                .find(|holding| holding.ccy.eq_ignore_ascii_case("BTC"))
                .map_or_else(Dec::zero, |holding| holding.cash);
            btc_balance(core, &held).await;
            return;
        }
        Err(error) => error.to_string(),
    };
    let failures = core.account_failures.fetch_add(1, Ordering::Relaxed) + 1;
    tracing::warn!("[OKX] account read failed {failures} times: {error}");
    if failures >= ACCOUNT_FAILURES {
        core.alert(
            Kind::OkxAccountUnavailable,
            "okx-account",
            render::okx_account_unavailable(failures, &error, Utc::now()),
        );
    }
}

/// Consecutive shortfalls before anybody is told: a fill being written down while the
/// balance is read looks like one once.
const SHORTFALLS: u32 = 2;

/// Every lane sells out of one BTC balance, and so can a person. Lots still waiting for
/// their order to settle are left out; `stuck_orders` reports those.
async fn btc_balance(core: &Core, held: &Dec) {
    let booked = match booked_btc(core).await {
        Ok(booked) => booked,
        Err(error) => {
            tracing::warn!("[Notify] BTC balance check unavailable: {error}");
            return;
        }
    };
    if held.compare(&booked).is_ge() {
        core.balance_shortfalls.store(0, Ordering::Relaxed);
        return;
    }
    let shortfalls = core.balance_shortfalls.fetch_add(1, Ordering::Relaxed) + 1;
    tracing::warn!("[OKX] BTC balance is below the open lots, {shortfalls} times");
    if shortfalls >= SHORTFALLS {
        core.alert(
            Kind::BtcBalanceShort,
            "btc-balance",
            render::btc_balance_short(
                &booked.to_plain_string(),
                &held.to_plain_string(),
                Utc::now(),
            ),
        );
    }
}

/// The BTC of every open lot that was really bought, whichever strategy bought it.
async fn booked_btc(core: &Core) -> Result<Dec, sqlx::Error> {
    let lots: Vec<(Option<Vec<u8>>, Vec<u8>)> = sqlx::query_as(
        "SELECT CAST(filter_reason AS BINARY), CAST(CAST(traded_qty AS CHAR) AS BINARY) \
         FROM bt_live_signal WHERE symbol = 'BTCUSDT' AND exit_time IS NULL \
         AND auto_traded = 1 AND traded_qty IS NOT NULL \
         AND (side IS NULL OR side <> 'SHORT')",
    )
    .fetch_all(core.store.pool())
    .await?;
    let mut booked = Dec::zero();
    for (reason, quantity) in lots {
        let reason = reason.map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
        let position = Position {
            filter_reason: reason.as_deref(),
            auto_traded: Some(true),
            exited: false,
        };
        if position.execution_unresolved() {
            continue;
        }
        let text = String::from_utf8_lossy(&quantity);
        let quantity = Dec::parse(&text)
            .ok_or_else(|| sqlx::Error::Decode(format!("traded_qty {text}").into()))?;
        booked = booked.add(&quantity);
    }
    Ok(booked)
}

/// Owner 509 acts only when the daily bar arrives, so a bar nobody received is a day it
/// skipped. It is not made up.
pub(super) async fn missed_daily_bar(core: &Core, now: NaiveDateTime) {
    // The bar of yesterday is due at midnight; allow it half an hour.
    let yesterday = (now - TimeDelta::minutes(30)).date() - TimeDelta::days(1);
    if !core.settings.tv.live() {
        return;
    }
    let open = stamp(yesterday.and_time(NaiveTime::MIN));
    let found: Result<(i64, i64), sqlx::Error> = sqlx::query_as(
        "SELECT CAST(COALESCE(SUM(open_time = ?), 0) AS SIGNED), \
         CAST(COALESCE(SUM(open_time < ?), 0) AS SIGNED) FROM md_kline \
         WHERE symbol = 'BTCUSDT' AND interval_code = '1d' AND source = 'binance'",
    )
    .bind(&open)
    .bind(&open)
    .fetch_one(core.store.pool())
    .await;
    match found {
        // With no earlier bar at all, the series is only starting.
        Ok((0, earlier)) if earlier > 0 => core.alert(
            Kind::DailyBarMissed,
            format!("daily-bar-missed:{yesterday}"),
            render::daily_bar_missed(&yesterday.to_string(), Utc::now()),
        ),
        Ok(_) => {}
        Err(error) => tracing::warn!("[Notify] daily bar check unavailable: {error}"),
    }
}

/// Reservations no bar has settled, from the rows themselves, so that one left by a crash
/// or an earlier run is reported too. The caller keeps the lanes idle meanwhile.
pub(super) async fn stuck_orders(core: &Core) {
    match stuck(core).await {
        Ok(found) => {
            for ((owner, lot), order) in found {
                core.alert(
                    Kind::OrderStuck,
                    format!("order-stuck:{lot}"),
                    render::order_stuck(owner, lot, &order, Utc::now()),
                );
            }
        }
        Err(error) => tracing::warn!("[Notify] stuck order check unavailable: {error}"),
    }
}

/// Id, strategy, marker, `auto_traded`.
type LotRow = (i64, i64, Option<Vec<u8>>, Option<i64>);

/// `(owner, lot) -> client order id`.
async fn stuck(core: &Core) -> Result<BTreeMap<(&'static str, i64), String>, sqlx::Error> {
    let text = |bytes: Vec<u8>| String::from_utf8_lossy(&bytes).into_owned();
    let mut found = BTreeMap::new();
    let attempts: Vec<(i64, Vec<u8>)> = sqlx::query_as(
        "SELECT live_signal_id, CAST(client_order_id AS BINARY) FROM bt_spot_execution_attempt \
         WHERE strategy_contract = 'BTC_DAILY_REVERSAL_ACCUMULATION_V1' \
         AND state IN ('SUBMITTING', 'SUBMISSION_UNKNOWN', 'PROVIDER_ACCEPTED')",
    )
    .fetch_all(core.store.pool())
    .await?;
    for (lot, order) in attempts {
        found.insert(("DRA", lot), text(order));
    }
    // A filled order whose fee never arrived holds back the exit just as well.
    let unpaid: Vec<(i64, Vec<u8>)> = sqlx::query_as(
        "SELECT live_signal_id, CAST(client_order_id AS BINARY) FROM bt_spot_execution_attempt \
         WHERE strategy_contract = 'BTC_DAILY_REVERSAL_ACCUMULATION_V1' \
         AND state IN ('RECONCILED_FILLED', 'RECONCILED_PARTIAL') \
         AND fee_reconciliation_status = 'PENDING' AND created_at < ?",
    )
    .bind(stamp((Utc::now() - TimeDelta::minutes(30)).naive_utc()))
    .fetch_all(core.store.pool())
    .await?;
    for (lot, order) in unpaid {
        found.insert(("DRA 手續費未確認", lot), text(order));
    }
    let lots: Vec<LotRow> = sqlx::query_as(
        "SELECT id, strategy_id, CAST(filter_reason AS BINARY), CAST(auto_traded + 0 AS SIGNED) \
         FROM bt_live_signal WHERE symbol = 'BTCUSDT' AND exit_time IS NULL \
         AND notified_at IS NOT NULL AND strategy_id IN (?, ?)",
    )
    .bind(core.settings.tv.strategy_id)
    .bind(agora_lane_dra::LEDGER_STRATEGY_ID)
    .fetch_all(core.store.pool())
    .await?;
    for (lot, strategy, reason, traded) in lots {
        let reason = reason.map(text);
        let position = Position {
            filter_reason: reason.as_deref(),
            auto_traded: traded.map(|value| value != 0),
            exited: false,
        };
        if !position.execution_unresolved() {
            continue;
        }
        let owner = if strategy == agora_lane_dra::LEDGER_STRATEGY_ID {
            "DRA"
        } else {
            "509"
        };
        let order = reason
            .as_deref()
            .and_then(|reason| reason.split(':').find_map(|part| part.strip_prefix("CL=")))
            .unwrap_or("未知");
        found
            .entry((owner, lot))
            .or_insert_with(|| order.to_string());
    }
    Ok(found)
}

/// A blocked bar is only visible in the row the lane wrote for it.
async fn blocker(core: &Core, bar: &Kline) -> Result<Option<String>, sqlx::Error> {
    let Some(open_time) = bar.open_time else {
        return Ok(None);
    };
    let found: Option<Option<Vec<u8>>> = sqlx::query_scalar(
        "SELECT CAST(blocker AS BINARY) FROM bt_decision_audit \
         WHERE event_type = 'BTC_DRA_BLOCKED' AND symbol = 'BTCUSDT' AND interval_code = '1h' \
         AND bar_open_time = ? ORDER BY id DESC LIMIT 1",
    )
    .bind(stamp(open_time))
    .fetch_optional(core.store.pool())
    .await?;
    Ok(found
        .flatten()
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned()))
}

pub(super) async fn dra(core: &Core, bar: &Kline, report: &BarReport) {
    unresolved(core, &report.events);
    blocked_dra(core, report);
    if let Some(error) = &report.error {
        lane_died(core, "dra", &error.to_string());
        return;
    }
    let evaluated = core.settings.dra.mode != agora_lane_dra::Mode::Off
        && bar.source == "okx"
        && bar.interval_code == "1h";
    if !evaluated || report.observation.is_some() {
        return;
    }
    match blocker(core, bar).await {
        Ok(Some(code)) if code.contains("STATE_RESTORE_FAILED") => core.alert(
            Kind::DraStateRestoreFailed,
            "dra-state-restore",
            render::dra_state_restore_failed(&code, Utc::now()),
        ),
        Ok(Some(code)) if code.contains("HISTORY_INCOMPLETE") => core.alert(
            Kind::HistoryIncomplete,
            "history-incomplete:dra",
            render::history_incomplete("OKX BTCUSDT 1h", &code, Utc::now()),
        ),
        Ok(Some(code)) if code != "EVENT_NOT_PROVEN_CLOSED" => {
            lane_died(core, "dra", &format!("K 線被擋下，不出場也不買進：{code}"))
        }
        Ok(_) => {}
        Err(error) => tracing::warn!("[Notify] DRA block check unavailable: {error}"),
    }
}
