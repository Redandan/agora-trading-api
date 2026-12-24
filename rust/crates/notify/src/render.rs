//! One pure layout per kind: a heading, facts as bullets and the time with its zone.

use std::collections::BTreeSet;

use chrono::{DateTime, FixedOffset, Utc};

use crate::{Kind, Severity};

/// Taiwan has no daylight saving.
pub fn taipei(at: DateTime<Utc>) -> String {
    let zone = FixedOffset::east_opt(8 * 3600).expect("fixed offset");
    at.with_timezone(&zone)
        .format("%Y-%m-%d %H:%M（台灣時間）")
        .to_string()
}

fn layout(kind: Kind, title: &str, lines: &[String], at: DateTime<Utc>) -> String {
    let mark = match kind.severity() {
        Severity::Info => "",
        Severity::Warning => "【注意】",
        Severity::Critical => "【緊急】",
    };
    let body: String = lines.iter().map(|line| format!("• {line}\n")).collect();
    format!("{mark}{title}\n{body}更新：{}", taipei(at))
}

pub fn startup(version: &str, disabled: &BTreeSet<Kind>, muted: bool, at: DateTime<Utc>) -> String {
    let mut lines = vec![format!("版本：{version}")];
    lines.extend(Kind::ALL.iter().map(|kind| {
        let state = if disabled.contains(kind) {
            "關"
        } else if muted && kind.severity() != Severity::Critical {
            "靜音"
        } else {
            "開"
        };
        format!("{}：{state}", kind.name())
    }));
    layout(Kind::Startup, "交易服務已啟動", &lines, at)
}

/// `counts` are the outbox totals of the last 24 hours.
pub fn daily_summary(
    situation: &str,
    market: &[String],
    counts: &[(String, i64)],
    at: DateTime<Utc>,
) -> String {
    let count = |name: &str| {
        counts
            .iter()
            .find(|(status, _)| status == name)
            .map_or(0, |(_, n)| *n)
    };
    let mut lines = vec![format!(
        "過去 24 小時通知：送出 {}、抑制 {}、失敗 {}、結果不明 {}",
        count("SENT"),
        count("SUPPRESSED"),
        count("FAILED"),
        count("UNKNOWN")
    )];
    lines.extend_from_slice(market);
    let tail = layout(Kind::DailySummary, "每日摘要", &lines, at);
    // The notification counts matter most, so only the overview is cut.
    let room = crate::MESSAGE_LIMIT.saturating_sub(tail.chars().count() + 8);
    let overview: String = if situation.chars().count() > room {
        situation
            .chars()
            .take(room.saturating_sub(1))
            .chain(['…'])
            .collect()
    } else {
        situation.to_string()
    };
    format!("{tail}\n\n{overview}")
}

pub fn stablecoin_flow(seen: &str, detail: &str, at: DateTime<Utc>) -> String {
    let lines = [
        seen.to_string(),
        detail.to_string(),
        "僅供觀察，不影響下單，也不是買賣建議".into(),
    ];
    layout(Kind::StablecoinFlow, "穩定幣流向", &lines, at)
}

pub fn market_stale(source: &str, last_close: Option<DateTime<Utc>>, at: DateTime<Utc>) -> String {
    let lines = [
        format!("來源：{source}"),
        format!(
            "最後收盤 K 線：{}",
            last_close.map_or_else(|| "讀不到".into(), taipei)
        ),
        "處置：檢查行情寫入與連線".into(),
    ];
    layout(Kind::MarketStale, "行情停滯", &lines, at)
}

pub fn history_incomplete(source: &str, detail: &str, at: DateTime<Utc>) -> String {
    let lines = [format!("來源：{source}"), format!("缺漏：{detail}")];
    layout(Kind::HistoryIncomplete, "歷史資料不完整", &lines, at)
}

pub fn strategy_error(strategy: &str, error: &str, at: DateTime<Utc>) -> String {
    let lines = [format!("策略：{strategy}"), format!("錯誤：{error}")];
    layout(Kind::StrategyError, "策略評估失敗", &lines, at)
}

pub fn dra_state_restore_failed(error: &str, at: DateTime<Utc>) -> String {
    let lines = [
        format!("錯誤：{error}"),
        "處置：DRA 不會繼續，需人工查核".into(),
    ];
    layout(Kind::DraStateRestoreFailed, "DRA 狀態還原失敗", &lines, at)
}

pub fn dra_order_unresolved(client_order_id: &str, detail: &str, at: DateTime<Utc>) -> String {
    let lines = [
        format!("clOrdId：{client_order_id}"),
        format!("狀態：{detail}"),
        "處置：先到 OKX 查清楚，不要重送".into(),
    ];
    layout(Kind::DraOrderUnresolved, "DRA 訂單結果未確認", &lines, at)
}

pub fn dra_order_rejected(client_order_id: &str, detail: &str, at: DateTime<Utc>) -> String {
    let lines = [
        format!("clOrdId：{client_order_id}"),
        format!("狀態：{detail}"),
        "處置：確定沒有成立訂單，保留已解除；查明拒絕原因".into(),
    ];
    layout(Kind::DraOrderUnresolved, "DRA 訂單未成立", &lines, at)
}

pub fn stranded_lot(lot: i64, quantity: &str, at: DateTime<Utc>) -> String {
    let lines = [
        format!("部位列：{lot}"),
        format!("剩餘數量：{quantity} BTC（低於交易所最小下單量）"),
        "影響：DRA 不會賣出它，也不會再買進".into(),
        "處置：見部署手冊「賣不掉的零頭」".into(),
    ];
    layout(Kind::OrderStuck, "DRA 零頭部位，需人工處理", &lines, at)
}

pub fn daily_bar_missed(day: &str, at: DateTime<Utc>) -> String {
    let lines = [
        format!("日線：{day}（UTC）"),
        "影響：509 這一天沒有評估，不買也不出場；不會補下單".into(),
        "處置：需要的話人工確認當天是否應出場".into(),
    ];
    layout(Kind::DailyBarMissed, "509 漏掉一根日線", &lines, at)
}

pub fn order_stuck(owner: &str, lot: i64, client_order_id: &str, at: DateTime<Utc>) -> String {
    let lines = [
        format!("策略：{owner}"),
        format!("部位列：{lot}"),
        format!("clOrdId：{client_order_id}"),
        "影響：此策略暫停新的買進（與出場），直到解除".into(),
        "處置：先到 OKX 用 clOrdId 查清楚，不要重送；步驟見部署手冊「卡住的訂單」".into(),
    ];
    layout(Kind::OrderStuck, "訂單結果未確認，需人工處理", &lines, at)
}

/// `side` is 買進 or 出場; `code` is the blocker the lane recorded.
pub fn order_blocked(owner: &str, side: &str, code: &str, at: DateTime<Utc>) -> String {
    let lines = [
        format!("策略：{owner}"),
        format!("原因：{code}"),
        format!("影響：這次沒有{side}，沒有送出訂單；下一根 K 線會再評估"),
        "處置：依原因檢查 OKX 餘額、API key 與交易所狀態".into(),
    ];
    layout(Kind::OrderBlocked, &format!("{side}被擋下"), &lines, at)
}

pub fn limit_reached(owner: &str, code: &str, at: DateTime<Utc>) -> String {
    let lines = [
        format!("策略：{owner}"),
        format!("原因：{code}"),
        "影響：已達曝險上限，出場前不會再買進（正常限制，不是故障）".into(),
    ];
    layout(Kind::LimitReached, "已達曝險上限", &lines, at)
}

pub fn okx_account_unavailable(failures: u32, error: &str, at: DateTime<Utc>) -> String {
    let lines = [
        format!("狀態：OKX 私有唯讀查詢連續失敗 {failures} 次"),
        format!("錯誤：{error}"),
        "影響：讀不到帳戶時不會買進，出場也可能送不出去".into(),
        "處置：檢查 API key 是否失效、權限或 IP 限制，以及 OKX 狀態".into(),
    ];
    layout(Kind::OkxAccountUnavailable, "OKX 帳戶讀取失敗", &lines, at)
}

pub fn btc_balance_short(booked: &str, held: &str, at: DateTime<Utc>) -> String {
    let lines = [
        format!("帳上未平倉：{booked} BTC"),
        format!("OKX 交易帳戶：{held} BTC"),
        "影響：出場時可能賣不出去".into(),
        "處置：確認是否有人工賣出、劃轉到資金帳戶或理財，並核對帳本".into(),
    ];
    layout(Kind::BtcBalanceShort, "BTC 餘額少於帳上持倉", &lines, at)
}

/// `MarketDataTelegramAlertFormatter.wsStopped`, word for word.
pub fn stream_stopped(provider: &str, symbol: &str, interval: &str, reason: &str) -> String {
    let display = match provider {
        "binance" => "Binance",
        "okx" => "OKX",
        other => other,
    };
    format!(
        "【資料來源告警】\n🚫 {display} K 線資料流停止\n\
         標的：{symbol} {interval}；市場：SPOT；來源：{display}\n原因：{reason}\n\
         影響：該來源 K 線可能暫停更新\n處置：檢查 WS 狀態/重連，不是交易指令\n\
         標籤：MARKET_DATA / CHECK"
    )
}

/// The `KlineGapDetector` message, without the HTML bold tags.
pub fn gap_backfill(total: usize, series: &[String]) -> String {
    format!(
        "🔧 Kline 缺口自動補齊 (⚠️ 缺口偏大)\ntotalFilled={total}\n{}",
        series.join("\n")
    )
}

pub fn execution_lock_lost(detail: &str, at: DateTime<Utc>) -> String {
    let lines = [
        format!("狀態：{detail}"),
        "處置：下單工作已暫停，取回鎖後才會恢復；確認沒有第二個程序".into(),
    ];
    layout(Kind::ExecutionLockLost, "失去執行鎖", &lines, at)
}
