//! Which lane results become notices. Of these lanes, Java messages only about owner
//! 509 orders; the DRA notices are additions for what it only writes to the audit table.

use std::collections::BTreeMap;

use agora_adapters::db::Kline;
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

pub(super) fn owner_509(core: &Core, report: &agora_lane_509::Report) {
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
