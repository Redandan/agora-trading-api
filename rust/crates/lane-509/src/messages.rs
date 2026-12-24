//! The order plan of a bar (`TradingViewAccumulationOrderPlanner`) and the messages Java
//! sends about orders (`TradingViewTradeMessageFormatter`).

use agora_core::dec::{Dec, Rounding};
use agora_core::execution::{accumulation_plan, AccumulationPlan};
use agora_core::owner509::Intent;
use chrono::{NaiveDateTime, TimeDelta};

use crate::config::Config;
use crate::rows::Fill;
use crate::text::{money, plain, truncate};
use crate::{contract, Error};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Critical,
    Info,
}

/// What Java passes to `NotificationPort.alert`, under the source `TradingView509Live`.
#[derive(Clone, Debug)]
pub struct Alert {
    pub level: Level,
    pub message: String,
}

pub(crate) struct Plan {
    pub total: AccumulationPlan,
    /// Weight and notional per intent. Java's weight keeps one decimal (`1.0`).
    pub intents: Vec<(Dec, Dec)>,
}

pub(crate) fn plan(intents: &[Intent], config: &Config) -> Result<Plan, Error> {
    let quantities: Vec<_> = intents
        .iter()
        .map(|intent| (intent.reason(), intent.pine_quantity()))
        .collect();
    let base = &config.default_notional_usdt;
    let total = accumulation_plan(&quantities, base, &config.max_notional_usdt)?;
    let intents = intents
        .iter()
        .map(|intent| {
            let weight =
                Dec::int(i64::from(intent.pine_quantity() / 1000)).set_scale(1, Rounding::Down);
            let requested = base.mul(&weight).set_scale(2, Rounding::HalfUp);
            (weight, requested)
        })
        .collect();
    Ok(Plan { total, intents })
}

fn action(side: &str) -> &'static str {
    if side == "SELL" {
        "賣出"
    } else {
        "買入"
    }
}

fn safe(value: &str) -> String {
    if value.trim().is_empty() {
        return "未提供".into();
    }
    truncate(&value.replace(['\n', '\r'], " "), 240)
}

pub(crate) fn not_submitted(side: &str, error: &str) -> String {
    format!(
        "【{}未送出｜509 策略】\n狀態：送出前記錄失敗，本次未送出訂單\n\
         處理：請檢查系統紀錄，確認原因後再處理\n錯誤摘要：{}",
        action(side),
        safe(error)
    )
}

/// Java keeps such a reservation as unconfirmed.
pub(crate) fn rejected(side: &str, client_id: &str, error: &str) -> String {
    format!(
        "【{}未成立｜509 策略】\n狀態：確定沒有成立訂單（交易所拒絕或未連上）\n\
         系統處理：已解除保留；本根 K 線不重送\n追蹤編號：{client_id}\n錯誤摘要：{}",
        action(side),
        safe(error)
    )
}

pub(crate) fn unconfirmed(side: &str, client_id: &str, error: &str) -> String {
    format!(
        "【{}狀態待確認｜509 策略】\n狀態：尚未確認交易所是否接受或成交\n\
         系統處理：保留訂單紀錄，自動重送已停用\n請勿重複送單，先核對原訂單狀態\n\
         追蹤編號：{client_id}\n錯誤摘要：{}",
        action(side),
        safe(error)
    )
}

pub(crate) fn reconciliation_pending(
    side: &str,
    order_id: &str,
    client_id: &str,
    error: &str,
) -> String {
    format!(
        "【{}回報待核對｜509 策略】\n狀態：已取得成交回報，持倉或憑證尚未完成核對\n\
         處理：先核對原訂單，請勿重複送單\n訂單編號：{order_id}\n追蹤編號：{client_id}\n\
         錯誤摘要：{}",
        action(side),
        safe(error)
    )
}

fn confirmed_currency(fill: &Fill) -> Option<(&Dec, &str)> {
    let currency = fill.fee_currency.as_deref()?;
    let amount = fill.fee_amount.as_ref()?;
    (!currency.trim().is_empty()).then_some((amount, currency))
}

pub(crate) fn sell_filled(fill: &Fill, sold: &Dec, requested: &Dec, pnl: &Dec) -> String {
    let price = fill.avg_price.as_ref();
    let mut out = format!(
        "【BTC 賣出成交｜509 策略】\n平台：OKX 現貨\n成交均價：{} USDT/BTC\n賣出數量：{} BTC\n\
         成交金額（未扣費）：{} USDT\n本次已記錄損益：{}{} USDT",
        price.map_or("待確認".into(), |price| money(price, 2)),
        plain(sold),
        price.map_or("待確認".into(), |price| money(&price.mul(sold), 4)),
        if pnl.is_positive() { "+" } else { "" },
        money(pnl, 4),
    );
    match confirmed_currency(fill) {
        Some((amount, currency)) => {
            out += if amount.is_positive() {
                "\n賣出返佣："
            } else {
                "\n賣出手續費："
            };
            out += &format!("{} {currency}", plain(&amount.abs()));
        }
        None => out += "\n賣出手續費：待交易所確認",
    }
    out += "\n\n賣出原因：送單前預估淨報酬達策略出場門檻\
            \n損益依據：本次成交收入減已記錄成本；完整淨利以費用核對結果為準";
    if sold.compare(requested).is_lt() {
        out += "\n成交狀態：部分成交，剩餘持倉保留";
    }
    out + "\n訂單編號：" + &fill.order_id
}

pub(crate) fn buy_filled(
    close_time: NaiveDateTime,
    intents: &[Intent],
    plan: &Plan,
    fill: &Fill,
) -> String {
    let mut reasons: Vec<&str> = Vec::new();
    for intent in intents {
        let reason = match intent {
            Intent::RelativeLow => "下探近 20 日低點後收回",
            Intent::PotentialLow => "觸及近 63 日低點，收盤高於此前低點",
            Intent::AiBuy => "綜合買點條件成立",
        };
        if !reasons.contains(&reason) {
            reasons.push(reason);
        }
    }
    let confirmed = confirmed_currency(fill);
    let mut out = format!(
        "【BTC 買入成交｜509 策略】\n平台：OKX 現貨\n買入預算：{} USDT（權重 {}）\n\
         成交均價：{} USDT/BTC{}{} BTC",
        money(&plan.total.requested_notional_usdt, 2),
        plain(&plan.total.aggregate_weight),
        fill.avg_price
            .as_ref()
            .map_or_else(String::new, |p| money(p, 2)),
        if confirmed.is_some() {
            "\n實收數量："
        } else {
            "\n暫估淨數量："
        },
        plain(&fill.qty),
    );
    match confirmed {
        Some((amount, currency)) => {
            out += if amount.is_positive() {
                "\n買入返佣："
            } else {
                "\n買入手續費："
            };
            out += &format!("{} {currency}", plain(&amount.abs()));
            if let Some(usdt) = &fill.fee_usdt {
                if !currency.eq_ignore_ascii_case("USDT") {
                    out += &format!("（約 {} USDT）", money(&usdt.abs(), 4));
                }
            }
        }
        None => out += "\n買入手續費：待交易所確認，淨數量可能調整",
    }
    let taipei = close_time + TimeDelta::hours(8);
    let trigger = Dec::lit(contract::NET_PROFIT_TRIGGER).mul(&Dec::int(100));
    format!(
        "{out}\n\n買入原因：{}\n訊號來源：Binance 日線（已收盤）\n訊號收盤：{}（台灣時間）\
         \n\n後續管理：每日收盤後評估，預估淨報酬達 {}% 時嘗試賣出\n\
         策略設定：無自動止損或最長持倉期限\n訂單編號：{}",
        reasons.join("；"),
        taipei.format("%Y-%m-%d %H:%M"),
        plain(&trigger),
        fill.order_id,
    )
}
