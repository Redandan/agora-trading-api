//! DRA risk mode and the fixed canary limits (`BtcDraRuntimeProperties`,
//! `BtcDraLiveExecutionService#exactCanaryConfiguration`).

use crate::dec::{Dec, Rounding};
use crate::dra;
use crate::execution::Invalid;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RiskMode {
    Aggressive,
    Conservative,
}

impl RiskMode {
    /// Exact names only. A blank or misspelled value must stop startup, never become
    /// the aggressive default.
    pub fn parse(value: &str) -> Result<Self, Invalid> {
        match value {
            "AGGRESSIVE" => Ok(Self::Aggressive),
            "CONSERVATIVE" => Ok(Self::Conservative),
            _ => Err(Invalid("riskMode must be AGGRESSIVE or CONSERVATIVE")),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Aggressive => "AGGRESSIVE",
            Self::Conservative => "CONSERVATIVE",
        }
    }

    /// Size of a new buy. Existing lots and exits are never resized.
    pub fn new_buy_notional(self, authorized_base: &Dec) -> Result<Dec, Invalid> {
        let fraction = Dec::lit(match self {
            Self::Aggressive => "1.00",
            Self::Conservative => "0.50",
        });
        let exact = authorized_base.mul(&fraction);
        let rounded = exact.set_scale(2, Rounding::Down);
        if rounded != exact {
            return Err(Invalid("new buy notional has more than two decimals"));
        }
        Ok(rounded)
    }
}

/// Buying is allowed only when both configured limits equal the authorized 30 USDT.
/// Profit exits of owned lots do not depend on this.
pub fn exact_canary_limits(live_notional: &Dec, max_live_exposure: &Dec) -> bool {
    *live_notional == dra::base_notional() && *max_live_exposure == dra::base_notional()
}
