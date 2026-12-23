//! The read-only reports behind the MCP tools and the internal report endpoints.

pub mod account;
pub mod catalog;
pub mod grid;
pub mod ledger;
pub mod observations;
pub mod performance;
pub mod positions;
pub mod situation;

use agora_adapters::db::LiveSignal;
use agora_core::position::Position;

/// The ledger strategy id DRA evidence is recorded under.
pub const DRA_LEDGER_ID: i64 = -10001;
/// The database strategy that owner 509 runs as.
pub const TV_STRATEGY_ID: i64 = 485;
pub const DRA_CONTRACT: &str = "BTC_DAILY_REVERSAL_ACCUMULATION_V1";
pub const TV_CONTRACT: &str = "TV_BTC_DAILY_SCORE_BUY_AUTO_EXIT_V2";

pub fn marker(lot: &LiveSignal) -> Position<'_> {
    Position {
        filter_reason: lot.filter_reason.as_deref(),
        auto_traded: lot.auto_traded,
        exited: lot.exit_time.is_some(),
    }
}

pub fn is_short(lot: &LiveSignal) -> bool {
    lot.side.as_deref() == Some("SHORT")
}
