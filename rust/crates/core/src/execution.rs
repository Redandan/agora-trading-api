//! Arithmetic and invariants of spot order sizing, pricing and reconciliation. Every
//! function here is side effect free; none of them can submit anything.

use crate::dec::{Dec, Rounding};
use crate::dra;
use crate::lifecycle::Side;
use crate::time::NaiveDateTime;

/// A value that must never happen. Callers must stop rather than substitute a default.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Invalid(pub &'static str);

impl std::fmt::Display for Invalid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for Invalid {}

fn ensure(condition: bool, message: &'static str) -> Result<(), Invalid> {
    if condition {
        Ok(())
    } else {
        Err(Invalid(message))
    }
}

fn non_negative(value: &Dec) -> Result<(), Invalid> {
    ensure(!value.is_negative(), "value must not be negative")
}

/// OKX accepts up to 32 ASCII letters and digits.
fn checked_client_order_id(id: String) -> Result<String, Invalid> {
    ensure(
        !id.is_empty() && id.len() <= 32 && id.bytes().all(|b| b.is_ascii_alphanumeric()),
        "client order id is outside OKX constraints",
    )?;
    Ok(id)
}

fn client_time(time: NaiveDateTime) -> String {
    time.format("%Y%m%d%H%M%S").to_string()
}

pub fn dra_buy_client_order_id(signal_bar_open_time: NaiveDateTime) -> Result<String, Invalid> {
    checked_client_order_id(format!("DRA1B{}", client_time(signal_bar_open_time)))
}

/// The first sell keeps the plain id; a proven partial fill adds `A002`, `A003`...
pub fn dra_sell_client_order_id(
    original_signal_bar_open_time: NaiveDateTime,
    attempt_sequence: u32,
) -> Result<String, Invalid> {
    ensure(attempt_sequence > 0, "attemptSequence must be positive")?;
    let base = format!("DRA1S{}", client_time(original_signal_bar_open_time));
    checked_client_order_id(if attempt_sequence == 1 {
        base
    } else {
        format!("{base}A{attempt_sequence:03}")
    })
}

/// Owner 509 ids are one per side and daily bar.
pub fn tv509_client_order_id(side: Side, bar_open_time: NaiveDateTime) -> Result<String, Invalid> {
    let side = match side {
        Side::Buy => "B",
        Side::Sell => "S",
    };
    checked_client_order_id(format!("TV509{side}{}", client_time(bar_open_time)))
}

/// The part of the provider's cumulative fill not yet applied to the lot.
pub fn unapplied_fill_delta(
    provider_cumulative: &Dec,
    already_applied: &Dec,
    remaining: &Dec,
) -> Result<Dec, Invalid> {
    non_negative(provider_cumulative)?;
    non_negative(already_applied)?;
    non_negative(remaining)?;
    let delta = provider_cumulative.sub(already_applied);
    Ok(if delta.is_positive() {
        delta.min(remaining).clone()
    } else {
        Dec::zero()
    })
}

#[derive(Clone, Debug)]
pub struct Cumulative {
    pub filled: Dec,
    pub gross_quote: Dec,
    pub fee_usdt: Dec,
}

#[derive(Clone, Debug)]
pub struct ReconciliationDelta {
    pub fill_quantity: Dec,
    pub gross_quote_amount: Dec,
    pub fee_usdt: Dec,
}

/// Exact cumulative deltas. Fails instead of consuming more than the owned lot.
pub fn reconciliation_delta(
    provider: &Cumulative,
    applied: &Cumulative,
    remaining: &Dec,
) -> Result<ReconciliationDelta, Invalid> {
    for value in [
        &provider.filled,
        &provider.gross_quote,
        &provider.fee_usdt,
        &applied.filled,
        &applied.gross_quote,
        &applied.fee_usdt,
        remaining,
    ] {
        non_negative(value)?;
    }
    let fill = provider.filled.sub(&applied.filled);
    ensure(
        !fill.is_negative(),
        "provider cumulative fill moved backwards",
    )?;
    ensure(
        !fill.compare(remaining).is_gt(),
        "provider cumulative fill exceeds owned lot",
    )?;
    Ok(ReconciliationDelta {
        fill_quantity: fill,
        gross_quote_amount: provider.gross_quote.sub(&applied.gross_quote),
        fee_usdt: provider.fee_usdt.sub(&applied.fee_usdt),
    })
}

/// Base quantity actually received by a buy. `signed_fee` is negative for a charge.
pub fn buy_net_quantity(
    gross: &Dec,
    signed_fee: Option<&Dec>,
    fee_currency: Option<&str>,
    base_currency: &str,
    unknown_fee_buffer_rate: &Dec,
) -> Result<Dec, Invalid> {
    non_negative(gross)?;
    let fee = signed_fee.cloned().unwrap_or_else(Dec::zero);
    let currency = fee_currency.unwrap_or("").trim_matches(|c: char| c <= ' ');
    if !currency.is_empty() {
        if !base_currency.eq_ignore_ascii_case(currency) {
            return Ok(gross.clone());
        }
        let net = gross
            .add(&fee)
            .set_scale(gross.scale().max(fee.scale()), Rounding::Down);
        ensure(net.is_positive(), "base fee consumes entire buy quantity")?;
        return Ok(net);
    }
    non_negative(unknown_fee_buffer_rate)?;
    ensure(
        unknown_fee_buffer_rate.compare(&Dec::int(1)).is_lt(),
        "unknown fee buffer must be below one",
    )?;
    Ok(gross
        .mul(&Dec::int(1).sub(unknown_fee_buffer_rate))
        .set_scale(gross.scale().max(8), Rounding::Down))
}

/// Positions keep eight decimals; rounding must never create BTC that is not owned.
pub fn position_quantity(net: &Dec) -> Result<Dec, Invalid> {
    non_negative(net)?;
    Ok(net.set_scale(8, Rounding::Down))
}

pub fn effective_buy_entry_price(
    average_price: &Dec,
    gross: &Dec,
    net: &Dec,
    fee_usdt: Option<&Dec>,
    fee_currency: Option<&str>,
) -> Result<Dec, Invalid> {
    non_negative(gross)?;
    non_negative(net)?;
    ensure(
        average_price.is_positive(),
        "buy price and net quantity must be positive",
    )?;
    let mut cost = average_price.mul(gross);
    if fee_currency.is_some_and(|c| c.eq_ignore_ascii_case("USDT")) {
        cost = cost.add(&fee_usdt.cloned().unwrap_or_else(Dec::zero));
    }
    cost.div(net, 8, Rounding::HalfUp)
        .ok_or(Invalid("buy price and net quantity must be positive"))
}

/// Net return of selling now, after slippage and the sell fee. -1 when there is no cost.
pub fn estimated_net_return(quantity: &Dec, effective_entry: &Dec, current_price: &Dec) -> Dec {
    let sell_price = current_price.mul(&Dec::int(1).sub(&dra::slippage_rate()));
    let net = sell_price
        .mul(quantity)
        .mul(&Dec::int(1).sub(&dra::fee_rate()));
    let cost = effective_entry.mul(quantity);
    if !cost.is_positive() {
        return Dec::int(-1);
    }
    net.sub(&cost)
        .div(&cost, 12, Rounding::HalfUp)
        .expect("cost is positive")
}

/// Lowest limit price of a profit exit, rounded up to the tick. Never a loss exit.
pub fn minimum_sell_price(
    effective_entry: &Dec,
    tick_size: &Dec,
    taker_fee_rate: &Dec,
) -> Result<Dec, Invalid> {
    minimum_sell_price_for(
        effective_entry,
        tick_size,
        taker_fee_rate,
        &dra::net_profit_trigger(),
    )
}

/// Whether the trailing exit sells now. It starts once the net return at the peak reached
/// the profit trigger, then sells on a fall from that peak or on the way back to
/// [`dra::trailing_exit_net`].
pub fn trailing_exit_due(quantity: &Dec, effective_entry: &Dec, price: &Dec, peak: &Dec) -> bool {
    let at = |value: &Dec| estimated_net_return(quantity, effective_entry, value);
    if at(peak).compare(&dra::net_profit_trigger()).is_lt() {
        return false;
    }
    let fallen = peak.mul(&Dec::int(1).sub(&dra::trailing_fall()));
    price.compare(&fallen).is_le() || at(price).compare(&dra::trailing_exit_net()).is_le()
}

/// [`minimum_sell_price`] for another net return than the profit trigger.
pub fn minimum_sell_price_for(
    effective_entry: &Dec,
    tick_size: &Dec,
    taker_fee_rate: &Dec,
    net_return: &Dec,
) -> Result<Dec, Invalid> {
    let invalid = "INVALID_PROFIT_PRICE_INPUT";
    ensure(
        effective_entry.is_positive()
            && tick_size.is_positive()
            && !taker_fee_rate.is_negative()
            && taker_fee_rate.compare(&Dec::int(1)).is_lt(),
        invalid,
    )?;
    let fee_floor = dra::fee_rate();
    let fee = taker_fee_rate.max(&fee_floor);
    let denominator = Dec::int(1)
        .sub(fee)
        .mul(&Dec::int(1).sub(&dra::slippage_rate()))
        .mul(tick_size);
    let ticks = effective_entry
        .mul(&Dec::int(1).add(net_return))
        .div(&denominator, 0, Rounding::Ceiling)
        .ok_or(Invalid(invalid))?;
    Ok(ticks.mul(tick_size))
}

#[derive(Clone, Debug)]
pub struct AccumulationPlan {
    pub aggregate_weight: Dec,
    pub requested_notional_usdt: Dec,
    pub within_order_cap: bool,
    pub aggregate_reasons: String,
}

/// Turns the Pine quantities of one bar into spot notional. 1000/2000/5000 are relative
/// weights 1/2/5, never BTC quantities.
pub fn accumulation_plan(
    intents: &[(&str, u32)],
    base_notional_usdt: &Dec,
    max_order_notional_usdt: &Dec,
) -> Result<AccumulationPlan, Invalid> {
    ensure(
        !intents.is_empty(),
        "at least one TradingView order intent is required",
    )?;
    ensure(
        base_notional_usdt.is_positive(),
        "baseNotionalUsdt must be positive",
    )?;
    ensure(
        max_order_notional_usdt.is_positive(),
        "maxOrderNotionalUsdt must be positive",
    )?;
    let mut weight = Dec::zero();
    for &(_, quantity) in intents {
        ensure(
            quantity >= 1000 && quantity % 1000 == 0,
            "TradingView Pine quantity must be a positive multiple of 1000",
        )?;
        weight = weight.add(&Dec::int(i64::from(quantity / 1000)));
    }
    let requested = base_notional_usdt
        .mul(&weight)
        .set_scale(2, Rounding::HalfUp);
    Ok(AccumulationPlan {
        aggregate_weight: weight.strip_trailing_zeros(),
        within_order_cap: !requested.compare(max_order_notional_usdt).is_gt(),
        requested_notional_usdt: requested,
        aggregate_reasons: intents
            .iter()
            .map(|intent| intent.0)
            .collect::<Vec<_>>()
            .join(","),
    })
}
