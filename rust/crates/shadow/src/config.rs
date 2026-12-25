//! The lane settings, read from the same variables as the Java service so that a copy of
//! its environment (with a read-only database account and OKX key) is enough.

use agora_adapters::db::{self, Db};
use agora_core::dec::Dec;
use agora_core::risk::RiskMode;

pub struct Settings {
    pub db: Db,
    pub tv: agora_lane_509::Config,
    pub dra: agora_lane_dra::Config,
}

fn text(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.to_string())
}

fn flag(name: &str) -> bool {
    text(name, "false").trim().eq_ignore_ascii_case("true")
}

fn amount(name: &str, default: &str) -> Result<Dec, String> {
    Dec::parse(text(name, default).trim()).ok_or_else(|| format!("{name} is not a number"))
}

fn integer(name: &str, default: &str) -> Result<i64, String> {
    text(name, default)
        .trim()
        .parse()
        .map_err(|_| format!("{name} is not an integer"))
}

impl Settings {
    pub fn from_env() -> Result<Settings, String> {
        let options = db::options(
            &text("SPRING_DATASOURCE_URL", ""),
            &text("SPRING_DATASOURCE_USERNAME", ""),
            &text("SPRING_DATASOURCE_PASSWORD", ""),
        )
        .map_err(|error| error.to_string())?;
        let okx_enabled = flag("TRADING_OKX_ENABLED");
        let okx_credentials = [
            "TRADING_OKX_API_KEY",
            "TRADING_OKX_SECRET_KEY",
            "TRADING_OKX_PASSPHRASE",
        ]
        .iter()
        .all(|name| !text(name, "").trim().is_empty());
        let runtime_evidence = flag("TRADING_RUNTIME_EVIDENCE_ENABLED");

        let execution = text("TRADINGVIEW_LOCAL_EXECUTION_MODE", "BTC_BASE_PAPER");
        let tv = agora_lane_509::Config {
            enabled: flag("TRADINGVIEW_LOCAL_ENABLED"),
            strategy_id: integer("TRADINGVIEW_LOCAL_STRATEGY_ID", "485")?,
            allowed_symbols: text("TRADINGVIEW_LOCAL_ALLOWED_SYMBOLS", "BTCUSDT"),
            allowed_intervals: text("TRADINGVIEW_LOCAL_ALLOWED_INTERVALS", "1d"),
            allowed_sources: text("TRADINGVIEW_LOCAL_ALLOWED_SOURCES", "binance"),
            history_bars: integer("TRADINGVIEW_LOCAL_HISTORY_BARS", "320")?,
            catch_up_bars: integer("TRADINGVIEW_LOCAL_CATCH_UP_BARS", "3")?,
            default_notional_usdt: amount("TRADINGVIEW_LOCAL_DEFAULT_NOTIONAL_USDT", "10.0")?,
            max_notional_usdt: amount("TRADINGVIEW_LOCAL_MAX_NOTIONAL_USDT", "80.0")?,
            execution_mode: match execution.trim().to_ascii_uppercase().as_str() {
                "OFF" => agora_lane_509::ExecutionMode::Off,
                "BTC_BASE_PAPER" => agora_lane_509::ExecutionMode::BtcBasePaper,
                "BTC_BASE_LIVE" => agora_lane_509::ExecutionMode::BtcBaseLive,
                _ => return Err("TRADINGVIEW_LOCAL_EXECUTION_MODE is unknown".into()),
            },
            btc_base_max_exposure_usdt: amount(
                "TRADINGVIEW_LOCAL_BTC_BASE_MAX_EXPOSURE_USDT",
                "250.0",
            )?,
            live_max_signal_age_minutes: integer(
                "TRADINGVIEW_LOCAL_LIVE_MAX_SIGNAL_AGE_MINUTES",
                "15",
            )?,
            okx_enabled,
            okx_has_private_credentials: okx_credentials,
            runtime_evidence_enabled: runtime_evidence,
            ..agora_lane_509::Config::default()
        };
        let dra = agora_lane_dra::Config {
            mode: match text("TRADING_BTC_DRA_MODE", "OFF")
                .trim()
                .to_ascii_uppercase()
                .as_str()
            {
                "OFF" => agora_lane_dra::Mode::Off,
                "SHADOW" => agora_lane_dra::Mode::Shadow,
                "LIVE" => agora_lane_dra::Mode::Live,
                _ => return Err("TRADING_BTC_DRA_MODE must be OFF, SHADOW or LIVE".into()),
            },
            live_notional_usdt: amount("TRADING_BTC_DRA_LIVE_NOTIONAL_USDT", "30.00")?,
            max_live_exposure_usdt: amount("TRADING_BTC_DRA_MAX_LIVE_EXPOSURE_USDT", "30.00")?,
            live_max_signal_age_minutes: integer(
                "TRADING_BTC_DRA_LIVE_MAX_SIGNAL_AGE_MINUTES",
                "15",
            )?,
            risk_mode: RiskMode::parse(&text("TRADING_BTC_DRA_RISK_MODE", "AGGRESSIVE"))
                .map_err(|_| "TRADING_BTC_DRA_RISK_MODE must be AGGRESSIVE or CONSERVATIVE")?,
            runtime_evidence_enabled: runtime_evidence,
            okx_enabled,
            okx_private_credentials: okx_credentials,
            // The replay compares against the fixed profit exit.
            trailing_exit: false,
        };
        Ok(Settings {
            db: Db::connect(options, 2),
            tv,
            dra,
        })
    }
}
