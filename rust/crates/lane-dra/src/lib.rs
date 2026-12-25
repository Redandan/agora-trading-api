//! The DRA lane (`BTC_DAILY_REVERSAL_ACCUMULATION_V1`): hourly evaluation, the bounded
//! live buy, the profit-only exit, receipt maintenance and the attempt ledger.
//!
//! It follows the Java services write for write and call for call, including behaviour
//! that looks wrong. Nothing here sends a notification: what Java audits is returned to
//! the caller as [`LaneEvent`]s.

mod attempts;
mod audit;
mod error;
mod live;
mod reconcile;
mod runtime;
mod sql;

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use agora_adapters::db::Kline;
use agora_core::dec::Dec;
use agora_core::dra;
use agora_core::execution::Invalid;
use agora_core::risk::{exact_canary_limits, RiskMode};
use agora_core::time::NaiveDateTime;
use agora_trade::{Broker, Store};

pub use audit::LEDGER_STRATEGY_ID;
pub use error::LaneError;
pub use runtime::{plan_closed_bar, replan_closed_bar, Observation, PlannedRecord, RuntimePlan};

/// `trading.btc-dra.mode`
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Off,
    Shadow,
    Live,
}

#[derive(Clone, Debug)]
pub struct Config {
    /// `trading.btc-dra.mode`
    pub mode: Mode,
    /// `trading.btc-dra.live-notional-usdt`
    pub live_notional_usdt: Dec,
    /// `trading.btc-dra.max-live-exposure-usdt`
    pub max_live_exposure_usdt: Dec,
    /// `trading.btc-dra.live-max-signal-age-minutes`
    pub live_max_signal_age_minutes: i64,
    /// `trading.btc-dra.risk-mode`
    pub risk_mode: RiskMode,
    /// `trading.btc-dra.trailing-exit-enabled`: after the profit trigger, hold until the
    /// price falls from its peak instead of selling at once.
    pub trailing_exit: bool,
    /// `trading.runtime-evidence.enabled`
    pub runtime_evidence_enabled: bool,
    /// `trading.okx.enabled`
    pub okx_enabled: bool,
    /// Whether the OKX key, secret and passphrase are all configured.
    pub okx_private_credentials: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            mode: Mode::Off,
            live_notional_usdt: Dec::lit("30.00"),
            max_live_exposure_usdt: Dec::lit("30.00"),
            live_max_signal_age_minutes: 15,
            risk_mode: RiskMode::Aggressive,
            trailing_exit: false,
            runtime_evidence_enabled: false,
            okx_enabled: false,
            okx_private_credentials: false,
        }
    }
}

impl Config {
    pub(crate) fn evaluation_enabled(&self) -> bool {
        matches!(self.mode, Mode::Shadow | Mode::Live)
    }

    pub(crate) fn live_order_enabled(&self) -> bool {
        self.mode == Mode::Live
    }

    pub(crate) fn new_buy_notional(&self) -> Result<Dec, Invalid> {
        self.risk_mode.new_buy_notional(&self.live_notional_usdt)
    }

    pub(crate) fn exact_canary(&self) -> bool {
        exact_canary_limits(&self.live_notional_usdt, &self.max_live_exposure_usdt)
    }
}

/// One audit row the lane wrote (or tried to write), for the caller to report.
#[derive(Clone, Debug)]
pub struct LaneEvent {
    pub event_type: String,
    pub outcome: String,
    pub blocker: Option<String>,
    pub reason: Option<String>,
    pub live_signal_id: Option<i64>,
    pub context_json: Option<String>,
}

/// What one delivery of a closed bar did.
#[derive(Debug, Default)]
pub struct BarReport {
    /// The committed observation of this bar, if the runtime lane produced one.
    pub observation: Option<Observation>,
    /// `disposition` of the live adapter; `None` when it did not run.
    pub disposition: Option<String>,
    pub events: Vec<LaneEvent>,
    /// Where Java would have thrown. Rows committed before it stay committed.
    pub error: Option<LaneError>,
    /// An open lot whose exit could not be judged for lack of a price; no audit row
    /// records it.
    pub exit_price_unavailable: bool,
}

#[derive(Debug, Default)]
pub struct MaintenanceReport {
    pub events: Vec<LaneEvent>,
    /// Failures Java only logs.
    pub errors: Vec<LaneError>,
}

pub type Clock = Arc<dyn Fn() -> NaiveDateTime + Send + Sync>;

pub(crate) struct Context<B> {
    pub store: Store,
    pub broker: Option<B>,
    pub config: Config,
    pub clock: Clock,
}

impl<B> Context<B> {
    pub fn now(&self) -> NaiveDateTime {
        (self.clock)()
    }
}

/// The lane of one process. `broker` is `None` when the process may not trade; then no
/// order is ever looked up or posted.
pub struct DraLane<B: Broker> {
    context: Context<B>,
    evaluating: Mutex<HashSet<String>>,
    live: tokio::sync::Mutex<()>,
    maintenance: tokio::sync::Mutex<()>,
}

impl<B: Broker> DraLane<B> {
    pub fn new(store: Store, broker: Option<B>, config: Config) -> Self {
        Self::with_clock(
            store,
            broker,
            config,
            Arc::new(|| chrono::Utc::now().naive_utc()),
        )
    }

    /// `clock` returns UTC. Tests use it to place bars.
    pub fn with_clock(store: Store, broker: Option<B>, config: Config, clock: Clock) -> Self {
        DraLane {
            context: Context {
                store,
                broker,
                config,
                clock,
            },
            evaluating: Mutex::default(),
            live: tokio::sync::Mutex::new(()),
            maintenance: tokio::sync::Mutex::new(()),
        }
    }

    /// `BtcDraRuntimeStrategy#onClosedBar`: commits state and evidence, then lets the
    /// live adapter act on what was committed.
    pub async fn on_closed_bar(&self, bar: &Kline) -> BarReport {
        let mut report = BarReport::default();
        match self.evaluate_runtime(bar).await {
            Ok(observation) => report.observation = observation,
            Err(error) => {
                report.error = Some(error);
                return report;
            }
        }
        let Some(observation) = report.observation.as_ref() else {
            return report;
        };
        if !self.context.config.live_order_enabled() {
            return report;
        }
        let _serial = self.live.lock().await;
        let (disposition, error) = live::evaluate(
            &self.context,
            observation,
            &mut report.events,
            &mut report.exit_price_unavailable,
        )
        .await;
        report.disposition = Some(disposition);
        report.error = error;
        report
    }

    /// Where the next catch-up starts from, so that its history can be filled.
    pub async fn last_processed_bar(&self) -> Result<Option<NaiveDateTime>, LaneError> {
        if !self.context.config.runtime_evidence_enabled {
            return Ok(None);
        }
        let mut db = self.context.store.pool().acquire().await?;
        runtime::last_processed(&mut db, &self.context.config).await
    }

    /// `(lot, quantity)` of an open lot the exchange would refuse to sell as too small.
    /// Nothing closes it, and it keeps the lane from buying.
    pub async fn stranded_lot(&self) -> Option<(i64, String)> {
        live::stranded_lot(&self.context).await
    }

    /// The ten minute maintenance clock: receipts only, never a new order.
    pub async fn maintain(&self) -> MaintenanceReport {
        let _serial = self.maintenance.lock().await;
        reconcile::run(&self.context).await
    }

    async fn evaluate_runtime(&self, bar: &Kline) -> Result<Option<Observation>, LaneError> {
        let Some(open_time) = bar.open_time else {
            return Ok(None);
        };
        let key = format!(
            "{}|{}|{}|{open_time}",
            dra::SOURCE,
            dra::SYMBOL,
            dra::INTERVAL
        );
        let inserted = self
            .evaluating
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(key.clone());
        if !inserted {
            return Ok(None);
        }
        let _release = Release(&self.evaluating, key);
        let context = &self.context;
        runtime::evaluate(&context.store, &context.config, bar, context.now()).await
    }
}

struct Release<'a>(&'a Mutex<HashSet<String>>, String);

impl Drop for Release<'_> {
    fn drop(&mut self) {
        self.0
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&self.1);
    }
}
