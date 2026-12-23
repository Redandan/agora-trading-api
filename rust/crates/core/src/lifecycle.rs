//! Attempt state and owned-quantity rules of DRA orders. In Java these are private parts
//! of `BtcDraExecutionAttemptService`; here they are pure so both the order flow and
//! reconciliation must go through them. Nothing here reads or writes a row.

use crate::dec::{Dec, Rounding};
use crate::dra;
use crate::execution::{position_quantity, Invalid, ReconciliationDelta};

/// `bt_spot_execution_attempt.state`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Reserved,
    Submitting,
    SubmissionUnknown,
    ProviderAccepted,
    ReconciledFilled,
    ReconciledPartial,
    Rejected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FeeStatus {
    Pending,
    Reconciled,
    NotApplicable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Buy,
    Sell,
}

impl State {
    pub fn name(self) -> &'static str {
        match self {
            Self::Reserved => "RESERVED",
            Self::Submitting => "SUBMITTING",
            Self::SubmissionUnknown => "SUBMISSION_UNKNOWN",
            Self::ProviderAccepted => "PROVIDER_ACCEPTED",
            Self::ReconciledFilled => "RECONCILED_FILLED",
            Self::ReconciledPartial => "RECONCILED_PARTIAL",
            Self::Rejected => "REJECTED",
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::ReconciledFilled | Self::ReconciledPartial | Self::Rejected
        )
    }

    /// An unknown submission can never go back to being submitted.
    pub fn can_transition(self, to: Self) -> bool {
        use State::*;
        match self {
            Reserved => to == Submitting,
            Submitting => matches!(to, SubmissionUnknown | ProviderAccepted | Rejected),
            SubmissionUnknown => matches!(to, ProviderAccepted | Rejected),
            ProviderAccepted => matches!(to, ReconciledFilled | ReconciledPartial),
            ReconciledFilled | ReconciledPartial | Rejected => false,
        }
    }
}

/// While an attempt is outstanding no further order may be created for the lot.
pub fn is_outstanding(state: State, fee: FeeStatus, has_provider_order_id: bool) -> bool {
    !state.is_terminal() || fee == FeeStatus::Pending && has_provider_order_id
}

/// Maps an OKX order state. An unknown state is an error, never "not filled".
pub fn state_from_provider(
    side: Side,
    provider_state: &str,
    cumulative_filled: &Dec,
    remaining_after: &Dec,
) -> Result<State, Invalid> {
    match provider_state.to_ascii_lowercase().as_str() {
        "filled" => Ok(
            if side == Side::Buy || !remaining_after.compare(&Dec::lit("0.00000001")).is_gt() {
                State::ReconciledFilled
            } else {
                State::ReconciledPartial
            },
        ),
        "canceled" | "mmp_canceled" => Ok(if cumulative_filled.is_positive() {
            State::ReconciledPartial
        } else {
            State::Rejected
        }),
        "live" | "partially_filled" => Ok(State::ProviderAccepted),
        _ => Err(Invalid("unsupported provider order state")),
    }
}

/// `suggested_tp` stored with a filled buy.
pub fn required_exit_price(effective_entry: &Dec) -> Dec {
    let after_costs = Dec::int(1)
        .sub(&dra::fee_rate())
        .mul(&Dec::int(1).sub(&dra::slippage_rate()));
    effective_entry
        .mul(&Dec::int(1).add(&dra::net_profit_trigger()))
        .div(&after_costs, 8, Rounding::HalfUp)
        .expect("constant cost factor is not zero")
}

/// Profit or loss added to the lot by one newly applied sell fill.
pub fn realized_pnl_delta(delta: &ReconciliationDelta, entry_price: &Dec) -> Result<Dec, Invalid> {
    if !entry_price.is_positive() {
        return Err(Invalid("lot.entryPrice must be positive"));
    }
    Ok(delta
        .gross_quote_amount
        .sub(&entry_price.mul(&delta.fill_quantity))
        .sub(&delta.fee_usdt)
        .set_scale(8, Rounding::HalfUp))
}

/// Exit price of a closed lot: the fill-weighted average of all its sells.
pub fn weighted_exit_price(applied_quote: &Dec, applied_quantity: &Dec) -> Result<Dec, Invalid> {
    if !applied_quantity.is_positive() {
        return Err(Invalid("weightedExitQuantity must be positive"));
    }
    applied_quote
        .div(applied_quantity, 8, Rounding::HalfUp)
        .ok_or(Invalid("weightedExitQuantity must be positive"))
}

/// A sell may only use what the lot's own buy receipt delivered, less what its earlier
/// sells consumed. Other BTC in the account never counts.
pub fn check_owned_sell_quantity(
    buy_net_quantity: &Dec,
    applied_sell_quantities: &[Dec],
    requested: &Dec,
) -> Result<(), Invalid> {
    if !buy_net_quantity.is_positive() {
        return Err(Invalid("buy.netFillQuantity must be positive"));
    }
    let mut remaining = buy_net_quantity.clone();
    for sold in applied_sell_quantities {
        if sold.is_negative() {
            return Err(Invalid("sell.appliedFillQuantity must not be negative"));
        }
        remaining = remaining.sub(sold);
    }
    if remaining.is_negative() || requested.compare(&position_quantity(&remaining)?).is_gt() {
        return Err(Invalid("DRA_SELL_EXCEEDS_PROVIDER_OWNED_QUANTITY"));
    }
    Ok(())
}

/// The only repair allowed on a stored quantity: the database rounded a buy's net
/// quantity up by less than one satoshi. `Ok(None)` means the row is already right.
pub fn rounding_correction(
    traded_quantity: &Dec,
    oco_quantity: &Dec,
    buy_net_quantity: &Dec,
) -> Result<Option<Dec>, Invalid> {
    let safe = position_quantity(buy_net_quantity)?;
    if *traded_quantity == safe && *oco_quantity == safe {
        return Ok(None);
    }
    let excess = traded_quantity.sub(&safe);
    if !safe.is_positive()
        || !excess.is_positive()
        || excess.compare(&Dec::lit("0.00000001")).is_gt()
        || traded_quantity != oco_quantity
        || *traded_quantity != buy_net_quantity.set_scale(8, Rounding::HalfUp)
    {
        return Err(Invalid("DRA_QUANTITY_REPAIR_NOT_ROUNDING_ONLY"));
    }
    Ok(Some(safe))
}
