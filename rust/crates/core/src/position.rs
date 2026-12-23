//! Meaning of the persisted `filter_reason` marker of a BTC position
//! (`BtcBasePositionStatePolicy`). Java writes these rows today, so the text is a
//! contract.

pub const BTC_BASE_PREFIX: &str = "LOCAL_TRADINGVIEW_BTC_BASE:";
pub const ADOPTION_PENDING_PREFIX: &str = "LOCAL_TRADINGVIEW_BTC_BASE:ADOPTION_PENDING:V1:OCO=";
pub const ADOPTED_FROM_OCO_PREFIX: &str = "LOCAL_TRADINGVIEW_BTC_BASE:ADOPTED_FROM_OCO:V1:OCO=";
pub const TV509_POSITION_PREFIX: &str = "LOCAL_TRADINGVIEW_BTC_BASE:TV509:";
pub const DRA_V1_POSITION_PREFIX: &str = "LOCAL_TRADINGVIEW_BTC_BASE:DRA_V1:";

/// The columns of `bt_live_signal` that decide ownership.
#[derive(Clone, Copy, Debug)]
pub struct Position<'a> {
    pub filter_reason: Option<&'a str>,
    pub auto_traded: Option<bool>,
    pub exited: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Owner {
    Tv509,
    DraV1,
    AdoptionPending,
    AdoptedFromOco,
    NativeBtcBase,
    Unattributed,
}

impl<'a> Position<'a> {
    pub fn owner(&self) -> Owner {
        let reason = self.filter_reason.unwrap_or("");
        [
            (ADOPTION_PENDING_PREFIX, Owner::AdoptionPending),
            (ADOPTED_FROM_OCO_PREFIX, Owner::AdoptedFromOco),
            (TV509_POSITION_PREFIX, Owner::Tv509),
            (DRA_V1_POSITION_PREFIX, Owner::DraV1),
            (BTC_BASE_PREFIX, Owner::NativeBtcBase),
        ]
        .into_iter()
        .find(|(prefix, _)| reason.starts_with(prefix))
        .map_or(Owner::Unattributed, |(_, owner)| owner)
    }

    pub fn management_state(&self) -> &'static str {
        match self.owner() {
            Owner::Tv509 => "TV509_OWNED",
            Owner::DraV1 => "DRA_V1_OWNED",
            Owner::AdoptionPending => "ADOPTION_PENDING",
            Owner::AdoptedFromOco => "ADOPTED_FROM_OCO",
            Owner::NativeBtcBase => "NATIVE_BTC_BASE",
            Owner::Unattributed => "NONE",
        }
    }

    pub fn economic_owner(&self) -> &'static str {
        match self.owner() {
            Owner::Tv509 => "TV509",
            Owner::DraV1 => "DRA_V1",
            Owner::AdoptionPending | Owner::AdoptedFromOco => "LEGACY_BTC_BASE",
            Owner::NativeBtcBase => "BTC_BASE_OTHER",
            Owner::Unattributed => "UNATTRIBUTED",
        }
    }

    pub fn automatic_exit_policy(&self) -> &'static str {
        if self.execution_unresolved() {
            return "WAIT_FOR_EXECUTION_RECONCILIATION";
        }
        match self.owner() {
            Owner::Tv509 | Owner::DraV1 => "PER_LOT_NET_PROFIT_TARGET",
            Owner::Unattributed => "UNKNOWN",
            _ => "NONE",
        }
    }

    /// Ownership is not evidence that an exchange submission has settled.
    pub fn execution_unresolved(&self) -> bool {
        let prefix = match self.owner() {
            Owner::Tv509 => TV509_POSITION_PREFIX,
            Owner::DraV1 => DRA_V1_POSITION_PREFIX,
            _ => return false,
        };
        if self.exited {
            return false;
        }
        if self.auto_traded != Some(true) {
            return true;
        }
        let rest = self
            .filter_reason
            .and_then(|reason| reason.strip_prefix(prefix))
            .unwrap_or("");
        !matches!(rest.split(':').next(), Some("OPEN" | "OPEN_PARTIAL"))
    }
}
