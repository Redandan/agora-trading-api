use agora_core::dec::Dec;
use agora_core::jmath::JavaExp;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExecutionMode {
    Off,
    /// Java never evaluates this mode: the runtime catalog declares the lane LIVE.
    BtcBasePaper,
    BtcBaseLive,
}

impl ExecutionMode {
    pub fn name(self) -> &'static str {
        match self {
            Self::Off => "OFF",
            Self::BtcBasePaper => "BTC_BASE_PAPER",
            Self::BtcBaseLive => "BTC_BASE_LIVE",
        }
    }
}

/// `trading.tradingview.local.*` and the two OKX facts the scope check reads.
#[derive(Clone, Debug)]
pub struct Config {
    pub enabled: bool,
    pub strategy_id: i64,
    pub allowed_symbols: String,
    pub allowed_intervals: String,
    pub allowed_sources: String,
    /// Only used for series other than BTCUSDT 1d binance.
    pub history_bars: i64,
    pub catch_up_bars: i64,
    /// The scale reaches the audit rows: pass the configured text, not a number.
    pub default_notional_usdt: Dec,
    pub max_notional_usdt: Dec,
    pub execution_mode: ExecutionMode,
    pub btc_base_max_exposure_usdt: Dec,
    pub live_max_signal_age_minutes: i64,
    /// `trading.okx.enabled`
    pub okx_enabled: bool,
    pub okx_has_private_credentials: bool,
    /// `trading.runtime-evidence.enabled`
    pub runtime_evidence_enabled: bool,
    /// Which JVM `Math.exp` to reproduce.
    pub java_exp: JavaExp,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: false,
            strategy_id: 485,
            allowed_symbols: "BTCUSDT".into(),
            allowed_intervals: "1d".into(),
            allowed_sources: "binance".into(),
            history_bars: 320,
            catch_up_bars: 3,
            default_notional_usdt: Dec::lit("10.0"),
            max_notional_usdt: Dec::lit("80.0"),
            execution_mode: ExecutionMode::BtcBasePaper,
            btc_base_max_exposure_usdt: Dec::lit("250.0"),
            live_max_signal_age_minutes: 15,
            okx_enabled: false,
            okx_has_private_credentials: false,
            runtime_evidence_enabled: false,
            java_exp: JavaExp::PRODUCTION,
        }
    }
}

impl Config {
    /// `effectiveExecutionLiveOrderEnabled`, which is also when the evaluator runs at all.
    pub fn live(&self) -> bool {
        self.enabled && self.execution_mode == ExecutionMode::BtcBaseLive
    }
}
