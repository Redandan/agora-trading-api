//! Owner 509: the TradingView score-buy lane, as `LocalTradingViewSignalEvaluator`,
//! `TradingViewScoreBuyAutoExitLiveService` and `TradingViewLivePositionStore` run it.
//!
//! [`decide`] reads only. [`Lane::on_closed_bar`] acts on its result: database writes go
//! through [`Store`] and orders through [`Broker`], in the order Java makes them. Nothing
//! here sends a notification; the messages Java would send are returned.
//!
//! Java has no scheduled recovery for this lane: an unresolved reservation is looked up
//! only while a fresh closed bar is being handled, so there is no periodic entry point.

mod audit;
mod config;
mod decide;
mod evidence;
mod live;
mod messages;
mod rows;
mod text;

pub use agora_core::jmath::JavaExp;
pub use agora_trade::{Broker, Store};
pub use audit::AuditRecord;
pub use config::{Config, ExecutionMode};
pub use decide::{check_strategy, decide, BarDecision, Decision, LiveInput, SignalAudit};
pub use live::{Lane, Report};
pub use messages::{Alert, Level};

use agora_core::dec::Dec;
use chrono::NaiveDateTime;

/// A closed bar as `MdKline` carries it. Times are UTC.
#[derive(Clone, Debug)]
pub struct Bar {
    pub symbol: String,
    pub interval_code: String,
    pub source: String,
    pub open_time: NaiveDateTime,
    pub close_time: NaiveDateTime,
    pub high: Dec,
    pub low: Dec,
    pub close: Dec,
    pub volume: Dec,
}

/// What would be an exception in Java. The text is the exception message.
#[derive(Debug)]
pub enum Error {
    Db(sqlx::Error),
    Rule(String),
}

impl Error {
    pub(crate) fn rule(message: impl Into<String>) -> Self {
        Self::Rule(message.into())
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Db(error) => write!(f, "database query failed: {error}"),
            Self::Rule(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for Error {}

impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        Self::Db(error)
    }
}

impl From<agora_core::execution::Invalid> for Error {
    fn from(error: agora_core::execution::Invalid) -> Self {
        Self::rule(error.0)
    }
}

impl From<agora_trade::BrokerError> for Error {
    fn from(error: agora_trade::BrokerError) -> Self {
        Self::rule(error.0)
    }
}

/// `TradingViewScoreBuyAutoExitStrategyContract`.
pub(crate) mod contract {
    pub const KEY: &str = "TV_BTC_DAILY_SCORE_BUY_AUTO_EXIT_V2";
    pub const ENTRY_CONTRACT_KEY: &str = "TV_BTC_DAILY_ACCUMULATION_V1";
    pub const OWNER_ALIAS: &str = "509";
    pub const STRATEGY_ID: i64 = 485;
    pub const SYMBOL: &str = "BTCUSDT";
    pub const INTERVAL: &str = "1d";
    pub const SOURCE: &str = "binance";
    pub const NET_PROFIT_TRIGGER: &str = "0.0500";
    pub const PREFIX: &str = agora_core::position::TV509_POSITION_PREFIX;
}
