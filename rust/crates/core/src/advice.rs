//! BTC order advice (`BtcOrderAdviceEngine`, `BtcOrderAdviceFormatter` and the revision
//! rule of `BtcOrderAdviceService`). It only describes orders; nothing here can send one.

use chrono::{NaiveDateTime, TimeDelta, Timelike};

use crate::dec::{Dec, Rounding};

pub const VERSION: &str = "BTC_ORDER_ADVICE_V1";
pub const BARS: usize = 168;

#[derive(Clone, Debug)]
pub struct Bar {
    pub open_at: NaiveDateTime,
    pub open: Dec,
    pub high: Dec,
    pub low: Dec,
    pub close: Dec,
}

#[derive(Clone, Debug)]
pub struct PendingOrder {
    pub id: String,
    pub kind: String,
    pub side: String,
    pub price: Option<Dec>,
    pub remaining_quantity: Dec,
    pub state: String,
}

/// A record `toString`, which is part of the hashed inventory identity.
pub fn pending_text(orders: &[PendingOrder]) -> String {
    let items: Vec<String> = orders
        .iter()
        .map(|o| {
            format!(
                "PendingOrder[id={}, type={}, side={}, price={}, remainingQuantity={}, state={}]",
                o.id,
                o.kind,
                o.side,
                o.price
                    .as_ref()
                    .map_or_else(|| "null".to_string(), Dec::to_string),
                o.remaining_quantity,
                o.state
            )
        })
        .collect();
    format!("[{}]", items.join(", "))
}

#[derive(Clone, Debug)]
pub struct Input {
    pub as_of: NaiveDateTime,
    pub quote_at: NaiveDateTime,
    pub bid: Dec,
    pub ask: Dec,
    pub last: Dec,
    pub bars: Vec<Bar>,
    pub fee: Dec,
    pub min_quantity: Dec,
    pub quantity_step: Dec,
    pub price_tick: Dec,
    pub legacy_quantity: Dec,
    pub legacy_cost: Dec,
    pub available_btc: Dec,
    pub protected_btc: Dec,
    pub pending_orders: Vec<PendingOrder>,
    pub inventory_key: String,
    pub blockers: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct Policy {
    pub trade_fraction: Dec,
    pub cash_share: Dec,
    pub valid_minutes: i64,
}

#[derive(Clone, Debug)]
pub struct Market {
    pub last: Dec,
    pub atr: Dec,
    pub low_24h: Dec,
    pub high_24h: Dec,
    pub ema_24: Dec,
    pub ema_72: Dec,
    pub invalidate_below: Dec,
    pub invalidate_above: Dec,
}

#[derive(Clone, Debug)]
pub struct Leg {
    pub side: String,
    pub price: Dec,
    pub quantity: Dec,
    pub condition: String,
}

#[derive(Clone, Debug)]
pub struct Economics {
    pub sale_net: Dec,
    pub rebuy_budget: Dec,
    pub retained: Dec,
    pub additional_btc: Dec,
    pub cycle_fees: Dec,
    pub sale_pnl_before_buy_fees: Dec,
}

#[derive(Clone, Debug)]
pub struct Advice {
    pub policy_version: String,
    pub as_of: NaiveDateTime,
    pub valid_until: NaiveDateTime,
    pub status: String,
    pub regime: String,
    pub reason: String,
    pub market: Option<Market>,
    pub eligible_btc: Dec,
    pub retained_btc: Dec,
    pub policy: Policy,
    pub orders: Vec<Leg>,
    pub economics: Option<Economics>,
    pub inventory_key: String,
    pub existing_orders: Vec<PendingOrder>,
}

fn div16(a: &Dec, b: &Dec) -> Option<Dec> {
    a.div(b, 16, Rounding::HalfUp)
}

fn to_step(value: &Dec, step: &Dec, mode: Rounding) -> Option<Dec> {
    Some(value.div(step, 0, mode)?.mul(step))
}

fn ema(bars: &[Bar], period: i64) -> Option<Dec> {
    let alpha = div16(&Dec::int(2), &Dec::int(period + 1))?;
    let rest = Dec::int(1).sub(&alpha);
    let mut value = bars.first()?.close.clone();
    for bar in &bars[1..] {
        value = bar
            .close
            .mul(&alpha)
            .add(&value.mul(&rest))
            .set_scale(12, Rounding::HalfUp);
    }
    Some(value.set_scale(12, Rounding::HalfUp))
}

fn validate(input: &Input) -> Option<String> {
    if !input.blockers.is_empty() {
        return Some(input.blockers.join("；"));
    }
    if (input.as_of - input.quote_at).num_seconds() > 60
        || input.quote_at > input.as_of + TimeDelta::seconds(5)
    {
        return Some("即時報價已過期或時間不正確".into());
    }
    let positive = Dec::is_positive;
    if ![
        &input.last,
        &input.bid,
        &input.ask,
        &input.min_quantity,
        &input.quantity_step,
        &input.price_tick,
    ]
    .into_iter()
    .all(positive)
        || input.bid.compare(&input.ask).is_ge()
        || input.fee.signum() < 0
        || input.fee.compare(&Dec::lit("0.02")).is_ge()
    {
        return Some("報價、費率或交易規格不完整".into());
    }
    if [
        &input.legacy_quantity,
        &input.legacy_cost,
        &input.available_btc,
        &input.protected_btc,
    ]
    .iter()
    .any(|v| v.signum() < 0)
        || (input.legacy_quantity.signum() > 0 && input.legacy_cost.signum() <= 0)
    {
        return Some("持倉成本或可用量不完整".into());
    }
    if input.bars.len() != BARS {
        return Some("需要連續 168 根已收盤 OKX 小時線".into());
    }
    let hour = input
        .as_of
        .date()
        .and_hms_opt(input.as_of.hour(), 0, 0)
        .unwrap_or(input.as_of);
    let mut expected = hour - TimeDelta::hours(BARS as i64);
    for bar in &input.bars {
        if expected != bar.open_at
            || ![&bar.open, &bar.high, &bar.low, &bar.close]
                .into_iter()
                .all(positive)
            || bar.high.compare(bar.open.max(&bar.close)).is_lt()
            || bar.low.compare(bar.open.min(&bar.close)).is_gt()
        {
            return Some("小時線存在缺口、重複、未收盤或無效價格".into());
        }
        expected += TimeDelta::hours(1);
    }
    None
}

struct Outcome<'a> {
    input: &'a Input,
    policy: &'a Policy,
}

impl Outcome<'_> {
    fn advice(&self, status: &str, regime: &str, reason: &str, market: Option<Market>) -> Advice {
        Advice {
            policy_version: VERSION.into(),
            as_of: self.input.as_of,
            valid_until: self.input.as_of + TimeDelta::minutes(self.policy.valid_minutes),
            status: status.into(),
            regime: regime.into(),
            reason: reason.into(),
            market,
            eligible_btc: self.input.legacy_quantity.clone(),
            retained_btc: self.input.legacy_quantity.clone(),
            policy: self.policy.clone(),
            orders: Vec::new(),
            economics: None,
            inventory_key: self.input.inventory_key.clone(),
            existing_orders: self.input.pending_orders.clone(),
        }
    }
}

fn leg(side: &str, price: &Dec, quantity: Dec, condition: &str) -> Leg {
    Leg {
        side: side.into(),
        price: price.clone(),
        quantity,
        condition: condition.into(),
    }
}

/// `None` only when a divisor is zero, which validation rules out.
pub fn evaluate(input: &Input, policy: &Policy) -> Option<Advice> {
    let out = Outcome { input, policy };
    if let Some(invalid) = validate(input) {
        return Some(out.advice("DATA_UNAVAILABLE", "UNKNOWN", &invalid, None));
    }
    let bars = &input.bars;
    let mut atr = Dec::zero();
    for i in bars.len() - 14..bars.len() {
        let bar = &bars[i];
        let previous = &bars[i - 1].close;
        let range = bar.high.sub(&bar.low);
        let up = bar.high.sub(previous).abs();
        let down = bar.low.sub(previous).abs();
        atr = atr.add(range.max(&up).max(&down));
    }
    let atr = div16(&atr, &Dec::int(14))?;
    if atr.signum() == 0 {
        return Some(out.advice("WAIT", "RANGE", "波動不足，暫無可用價差", None));
    }
    let day = &bars[bars.len() - 24..];
    let low = day
        .iter()
        .map(|b| &b.low)
        .min_by(|a, b| a.compare(b))?
        .clone();
    // Java keeps the first of equal maxima, which matters for the printed scale.
    let high = day
        .iter()
        .map(|b| &b.high)
        .fold(None::<&Dec>, |best, v| Some(best.map_or(v, |b| b.max(v))))?
        .clone();
    let fast = ema(bars, 24)?;
    let slow = ema(bars, 72)?;
    let regime = if fast.sub(&slow).compare(&atr).is_gt() {
        "UPTREND"
    } else if slow.sub(&fast).compare(&atr).is_gt() {
        "DOWNTREND"
    } else {
        "RANGE"
    };
    let market = Market {
        last: input.last.clone(),
        atr: atr.clone(),
        low_24h: low.clone(),
        high_24h: high.clone(),
        ema_24: fast.clone(),
        ema_72: slow,
        invalidate_below: low.sub(&atr).max(&input.price_tick).clone(),
        invalidate_above: high.add(&atr),
    };
    let wait = |reason: &str| Some(out.advice("WAIT", regime, reason, Some(market.clone())));
    if div16(&input.ask.sub(&input.bid), &input.last)?
        .compare(&Dec::lit("0.002"))
        .is_gt()
    {
        return wait("買賣價差過大，暫不建立掛單計畫");
    }
    if input.last.compare(&market.invalidate_below).is_lt()
        || input.last.compare(&market.invalidate_above).is_gt()
    {
        return wait("即時價格已突破小時區間，等待新收盤資料確認");
    }
    if regime == "DOWNTREND" {
        return wait("下跌趨勢，暫停新增來回掛單；等待趨勢或區間重新成立");
    }
    let half = atr.mul(&Dec::lit("0.5"));
    let sell = high.max(&input.ask.add(&half)).clone();
    let buy = if regime == "UPTREND" {
        fast.min(&input.bid.sub(&atr)).clone()
    } else {
        low.min(&input.bid.sub(&half)).clone()
    };
    let sell = to_step(&sell, &input.price_tick, Rounding::Ceiling)?;
    let buy = to_step(&buy, &input.price_tick, Rounding::Floor)?;
    if buy.signum() <= 0 {
        return wait("有效買價不足");
    }
    if sell.compare(&market.invalidate_above).is_ge()
        || buy.compare(&market.invalidate_below).is_le()
    {
        return wait("掛價接近區間失效邊界，等待新收盤資料重算");
    }
    if !input.pending_orders.is_empty() {
        let mut advice = out.advice(
            "REVIEW_EXISTING_ORDERS",
            regime,
            "已有 BTC 掛單，先核對原單；以下為更新參考價，不能疊加下單",
            Some(market),
        );
        advice.orders = vec![
            leg("SELL", &sell, Dec::zero(), "REFERENCE_ONLY"),
            leg("BUY", &buy, Dec::zero(), "REFERENCE_ONLY"),
        ];
        return Some(advice);
    }
    let free = input
        .available_btc
        .sub(&input.protected_btc)
        .max(&Dec::zero())
        .min(&input.legacy_quantity)
        .clone();
    let wanted = input.legacy_quantity.mul(&policy.trade_fraction);
    let quantity = to_step(wanted.min(&free), &input.quantity_step, Rounding::Floor)?;
    if quantity.compare(&input.min_quantity).is_lt() {
        return wait("可用舊持倉不足最小下單量，保留原持倉");
    }
    let after_fee = Dec::int(1).sub(&input.fee);
    let sale_net = quantity.mul(&sell).mul(&after_fee);
    let replace_cost = div16(&quantity, &after_fee)?.mul(&buy);
    let surplus = sale_net.sub(&replace_cost);
    if surplus
        .compare(&quantity.mul(&sell).mul(&Dec::lit("0.002")))
        .is_le()
    {
        return wait("扣除雙邊費用後，價差不足 0.2% 緩衝");
    }
    let rebuy_budget = sale_net.sub(&surplus.mul(&policy.cash_share));
    let rebuy_quantity = to_step(
        &div16(&rebuy_budget, &buy)?,
        &input.quantity_step,
        Rounding::Floor,
    )?;
    let retained = sale_net.sub(&rebuy_quantity.mul(&buy));
    let gained = rebuy_quantity.mul(&after_fee).sub(&quantity);
    let sale_pnl = sale_net.sub(&quantity.mul(&div16(&input.legacy_cost, &input.legacy_quantity)?));
    if sale_pnl.signum() <= 0
        || gained.signum() <= 0
        || retained.signum() <= 0
        || rebuy_quantity.compare(&input.min_quantity).is_lt()
    {
        return wait("扣費或整手限制後不能同時保留現金與增加 BTC");
    }
    let economics = Economics {
        sale_net,
        rebuy_budget,
        retained,
        additional_btc: gained,
        cycle_fees: quantity
            .mul(&sell)
            .add(&rebuy_quantity.mul(&buy))
            .mul(&input.fee),
        sale_pnl_before_buy_fees: sale_pnl,
    };
    let reason = if regime == "UPTREND" {
        "上升趨勢：保留底倉，小部分在延伸價掛賣、回落後重新評估接回"
    } else {
        "區間市況：小部分在區間上緣掛賣，成交後重新評估下緣接回"
    };
    let mut advice = out.advice("PLAN", regime, reason, Some(market));
    advice.retained_btc = input.legacy_quantity.sub(&quantity);
    advice.orders = vec![
        leg("SELL", &sell, quantity, "MANUAL_LIMIT_ORDER"),
        leg(
            "BUY",
            &buy,
            rebuy_quantity,
            "ONLY_AFTER_SELL_FILL_AND_FRESH_REVIEW",
        ),
    ];
    advice.economics = Some(economics);
    Some(advice)
}

pub fn unavailable(now: NaiveDateTime, policy: &Policy, reason: &str) -> Advice {
    Advice {
        policy_version: VERSION.into(),
        as_of: now,
        valid_until: now + TimeDelta::seconds(300),
        status: "DATA_UNAVAILABLE".into(),
        regime: "UNKNOWN".into(),
        reason: reason.into(),
        market: None,
        eligible_btc: Dec::zero(),
        retained_btc: Dec::zero(),
        policy: policy.clone(),
        orders: Vec::new(),
        economics: None,
        inventory_key: "UNAVAILABLE".into(),
        existing_orders: Vec::new(),
    }
}

/// Why `next` replaces `old`, or `None` when nothing material changed.
pub fn change_reason(old: Option<&Advice>, next: &Advice) -> Option<&'static str> {
    let Some(old) = old else {
        return Some("INITIAL");
    };
    if old.status != next.status || old.reason != next.reason {
        return Some("STATUS_CHANGED");
    }
    // `BigDecimal#equals` also compares the scale.
    let same = |a: &Dec, b: &Dec| a.to_string() == b.to_string();
    if !same(&old.policy.trade_fraction, &next.policy.trade_fraction)
        || !same(&old.policy.cash_share, &next.policy.cash_share)
        || old.policy.valid_minutes != next.policy.valid_minutes
    {
        return Some("POLICY_CHANGED");
    }
    if old.inventory_key != next.inventory_key {
        return Some("ACCOUNT_OR_ORDERS_CHANGED");
    }
    if old.regime != next.regime {
        return Some("MARKET_REGIME_CHANGED");
    }
    if let (Some(before), Some(after)) = (&old.market, &next.market) {
        let quarter = Dec::lit("0.25");
        let threshold = before
            .atr
            .mul(&quarter)
            .max(&before.last.mul(&Dec::lit("0.0025")))
            .clone();
        if after.last.compare(&before.invalidate_below).is_lt()
            || after.last.compare(&before.invalidate_above).is_gt()
        {
            return Some("PRICE_INVALIDATED");
        }
        if after
            .atr
            .sub(&before.atr)
            .abs()
            .compare(&before.atr.mul(&quarter))
            .is_gt()
        {
            return Some("VOLATILITY_CHANGED");
        }
        if old.orders.len() != next.orders.len() {
            return Some("ORDER_PLAN_CHANGED");
        }
        for (a, b) in old.orders.iter().zip(&next.orders) {
            if (a.side == "SELL" && after.last.compare(&a.price).is_ge())
                || (a.side == "BUY" && after.last.compare(&a.price).is_le())
            {
                return Some("ORDER_PRICE_REACHED");
            }
            if a.quantity
                .sub(&b.quantity)
                .abs()
                .compare(&a.quantity.mul(&Dec::lit("0.05")))
                .is_gt()
                || a.price.sub(&b.price).abs().compare(&threshold).is_ge()
            {
                return Some("ORDER_LEVEL_CHANGED");
            }
        }
    }
    (next.as_of >= old.valid_until).then_some("VALIDITY_REFRESH")
}

fn price(value: &Dec) -> String {
    value
        .set_scale(2, Rounding::HalfUp)
        .strip_trailing_zeros()
        .to_plain_string()
}

fn money(value: &Dec) -> String {
    value
        .set_scale(6, Rounding::Down)
        .strip_trailing_zeros()
        .to_plain_string()
}

fn quantity(value: &Dec) -> String {
    value
        .set_scale(10, Rounding::Down)
        .strip_trailing_zeros()
        .to_plain_string()
}

fn taipei(utc: NaiveDateTime) -> String {
    (utc + TimeDelta::hours(8))
        .format("%m-%d %H:%M")
        .to_string()
}

pub fn order_summary(advice: &Advice) -> String {
    if advice.orders.is_empty() {
        return format!("暫無新增掛單：{}", advice.reason);
    }
    let legs: Vec<String> = advice
        .orders
        .iter()
        .map(|leg| {
            let verb = if leg.side == "SELL" {
                "賣出"
            } else {
                "成交後回補"
            };
            let size = if leg.quantity.signum() > 0 {
                format!(" × {} BTC", quantity(&leg.quantity))
            } else {
                "（僅供原單核對，無新增數量）".to_string()
            };
            format!("{verb} @ {}{size}", price(&leg.price))
        })
        .collect();
    legs.join("；")
}

fn change_label(change: &str) -> &'static str {
    match change {
        "STATUS_CHANGED" => "可用條件改變",
        "ACCOUNT_OR_ORDERS_CHANGED" => "持倉、掛單或費率變更",
        "MARKET_REGIME_CHANGED" => "市場趨勢改變",
        "PRICE_INVALIDATED" => "價格突破原有效區間",
        "VOLATILITY_CHANGED" => "波動明顯改變",
        "ORDER_LEVEL_CHANGED" | "ORDER_PLAN_CHANGED" => "掛單價量調整",
        "ORDER_PRICE_REACHED" => "已觸及原掛價，先確認是否成交",
        "VALIDITY_REFRESH" => "原建議到期，已重新核對",
        "POLICY_CHANGED" => "配置變更",
        _ => "初始建議",
    }
}

/// The advice as one chat message.
pub fn format(
    checked_at: NaiveDateTime,
    revision: i64,
    change: &str,
    previous_plan: &str,
    advice: &Advice,
    latest_market: Option<&Market>,
) -> String {
    let mut s = format!(
        "BTC 掛單建議 #{revision}｜{} 台北\n{}\n",
        taipei(checked_at),
        advice.reason
    );
    if revision > 1 {
        s += &format!(
            "更新：{}；取代上一版建議，已掛的單需另行核對。\n原建議：{previous_plan}\n",
            change_label(change)
        );
    }
    if let Some(m) = latest_market {
        s += &format!(
            "參考現價 {} USDT；24h 區間 {}–{}；小時 ATR14 {}\n",
            price(&m.last),
            price(&m.low_24h),
            price(&m.high_24h),
            price(&m.atr)
        );
    }
    if advice.status != "DATA_UNAVAILABLE" {
        s += &format!(
            "適用舊持倉 {} BTC；預計保留 {} BTC\n",
            quantity(&advice.eligible_btc),
            quantity(&advice.retained_btc)
        );
    } else {
        s += "可用持倉尚無法確認，請勿沿用舊版價量。\n";
    }
    let percent = |v: &Dec| price(&v.mul(&Dec::int(100)));
    s += &format!(
        "配置假設：最多使用舊持倉 {}%；來回淨價差的 {}% 留作 USDT。\n",
        percent(&advice.policy.trade_fraction),
        percent(&advice.policy.cash_share)
    );
    if !advice.orders.is_empty() {
        s += &order_summary(advice);
        s += "\n";
    }
    if let Some(e) = &advice.economics {
        s += &format!(
            "僅在兩邊完整成交的估算：保留 {} USDT，BTC 增加 {}；雙邊費用約 {} USDT。\n\
             賣出淨入帳 {} USDT（含本金）；回補預算上限 {} USDT。\n\
             買單須在賣出成交後，依實收款與最新行情重新確認；部分成交重算，不能現在同時掛兩邊。\n\
             舊買入費用尚未完整核對，以上不是歷史持倉的確切淨利。\n",
            money(&e.retained),
            quantity(&e.additional_btc),
            money(&e.cycle_fees),
            money(&e.sale_net),
            money(&e.rebuy_budget)
        );
    }
    if !advice.existing_orders.is_empty() {
        s += &format!("現有 BTC 掛單 {} 筆：", advice.existing_orders.len());
        for o in advice.existing_orders.iter().take(5) {
            s += &format!(
                "{} {} {} BTC @ {}；",
                o.id,
                o.side,
                quantity(&o.remaining_quantity),
                o.price.as_ref().map_or_else(|| "條件價".to_string(), price)
            );
        }
        s += "\n先核對原單歸屬，再決定是否調整；本系統不撤單。\n";
    }
    s += &format!(
        "有效至 {}；持倉／掛單／費率改變即需重算。",
        taipei(advice.valid_until)
    );
    if let Some(m) = advice.market.as_ref().filter(|_| !advice.orders.is_empty()) {
        s += &format!(
            "價格低於 {} 或高於 {} 時原計畫失效。",
            price(&m.invalidate_below),
            price(&m.invalidate_above)
        );
    }
    s += "\n只提供建議，未送出任何委託。可能賣出後續漲或買回後續跌；收益優勢尚待驗證。";
    s
}
