//! The environment variables the Java service reads, with the same names and defaults.

use std::env;

use agora_adapters::okx::OkxConfig;
use agora_core::dec::{Dec, Rounding};
use agora_core::risk::{exact_canary_limits, RiskMode};

use crate::live;

#[derive(Clone)]
pub struct Config {
    pub port: u16,
    pub git_commit: String,
    pub database_url: String,
    pub database_user: String,
    pub database_password: String,
    pub database_connections: u32,
    pub mcp_dev_key: String,
    pub mcp_ops_key: String,
    pub internal_api_key: String,
    pub okx: OkxConfig,
    pub dra_mode: String,
    pub dra_risk_mode: String,
    pub dra_live_notional: Dec,
    pub dra_max_exposure: Dec,
    pub tv_enabled: bool,
    pub tv_strategy_id: i64,
    pub tv_execution_mode: String,
    pub tv_default_notional: Dec,
    pub tv_max_notional: Dec,
    pub tv_max_exposure: Dec,
    pub tv_max_signal_age_minutes: i64,
    pub advice_monitor_enabled: bool,
    pub advice_notifications_enabled: bool,
    pub advice_trade_fraction: Dec,
    pub advice_cash_share: Dec,
    pub advice_valid_minutes: i64,
    pub advice_state_file: String,
    pub cors_origins: Vec<String>,
    pub signals_enabled: bool,
    pub signals_url: String,
    pub notify: NotifyConfig,
    /// `Some` only under `TRADING_EXECUTION=live`.
    pub live: Option<live::Settings>,
}

/// Not `Debug`: it holds the bot token.
#[derive(Clone)]
pub struct NotifyConfig {
    /// Nothing is sent unless this says `telegram`; a token alone is not enough.
    pub telegram: bool,
    pub token: String,
    pub chat_id: String,
    pub api_base_url: String,
    pub disabled: Vec<String>,
    pub muted: bool,
    pub outbox_file: String,
    pub retention_days: i64,
    /// Hour of the day, Taiwan time.
    pub daily_hour: u32,
}

/// A set variable wins even when empty, as a Spring placeholder does.
fn var(name: &str, default: &str) -> String {
    env::var(name).unwrap_or_else(|_| default.to_string())
}

fn flag(name: &str) -> Result<bool, String> {
    match var(name, "false").trim().to_ascii_lowercase().as_str() {
        "true" | "on" | "yes" | "1" => Ok(true),
        "false" | "off" | "no" | "0" | "" => Ok(false),
        _ => Err(format!("{name} must be true or false")),
    }
}

fn decimal(name: &str, default: &str) -> Result<Dec, String> {
    Dec::parse(var(name, default).trim()).ok_or_else(|| format!("{name} must be a number"))
}

fn integer<T: std::str::FromStr>(name: &str, default: &str) -> Result<T, String> {
    var(name, default)
        .trim()
        .parse()
        .map_err(|_| format!("{name} must be a whole number"))
}

fn choice(name: &str, default: &str, allowed: &[&str]) -> Result<String, String> {
    let value = var(name, default).trim().to_ascii_uppercase();
    allowed
        .contains(&value.as_str())
        .then_some(value)
        .ok_or_else(|| format!("{name} must be one of {allowed:?}"))
}

impl Config {
    pub fn from_env() -> Result<Self, String> {
        let shared_mcp = var("TRADING_MCP_KEY", "");
        let home = env::var("HOME")
            .or_else(|_| env::var("USERPROFILE"))
            .unwrap_or_else(|_| ".".into());
        let mut config = Self {
            port: integer("PORT", "8084")?,
            git_commit: var("APP_GIT_COMMIT", "unknown"),
            database_url: var("SPRING_DATASOURCE_URL", ""),
            database_user: var("SPRING_DATASOURCE_USERNAME", ""),
            database_password: var("SPRING_DATASOURCE_PASSWORD", ""),
            database_connections: integer("TRADING_DB_MAX_CONNECTIONS", "10")?,
            mcp_dev_key: var("MCP_API_KEY", &shared_mcp),
            mcp_ops_key: var("MCP_OPS_KEY", &shared_mcp),
            internal_api_key: var(
                "TRADING_INTERNAL_API_KEY",
                &var("AGORA_MARKET_INTERNAL_API_KEY", ""),
            ),
            okx: OkxConfig {
                enabled: flag("TRADING_OKX_ENABLED")?,
                api_key: var("TRADING_OKX_API_KEY", ""),
                secret_key: var("TRADING_OKX_SECRET_KEY", ""),
                passphrase: var("TRADING_OKX_PASSPHRASE", ""),
                base_url: var("TRADING_OKX_BASE_URL", "https://www.okx.com"),
            },
            dra_mode: choice("TRADING_BTC_DRA_MODE", "OFF", &["OFF", "SHADOW", "LIVE"])?,
            dra_risk_mode: var("TRADING_BTC_DRA_RISK_MODE", "AGGRESSIVE"),
            dra_live_notional: decimal("TRADING_BTC_DRA_LIVE_NOTIONAL_USDT", "30.00")?,
            dra_max_exposure: decimal("TRADING_BTC_DRA_MAX_LIVE_EXPOSURE_USDT", "30.00")?,
            tv_enabled: flag("TRADINGVIEW_LOCAL_ENABLED")?,
            tv_strategy_id: integer("TRADINGVIEW_LOCAL_STRATEGY_ID", "485")?,
            tv_execution_mode: choice(
                "TRADINGVIEW_LOCAL_EXECUTION_MODE",
                "BTC_BASE_PAPER",
                &["OFF", "BTC_BASE_PAPER", "BTC_BASE_LIVE"],
            )?,
            tv_default_notional: decimal("TRADINGVIEW_LOCAL_DEFAULT_NOTIONAL_USDT", "10.0")?,
            tv_max_notional: decimal("TRADINGVIEW_LOCAL_MAX_NOTIONAL_USDT", "80.0")?,
            tv_max_exposure: decimal("TRADINGVIEW_LOCAL_BTC_BASE_MAX_EXPOSURE_USDT", "250.0")?,
            tv_max_signal_age_minutes: integer(
                "TRADINGVIEW_LOCAL_LIVE_MAX_SIGNAL_AGE_MINUTES",
                "15",
            )?,
            advice_monitor_enabled: flag("TRADING_BTC_ORDER_ADVICE_MONITOR_ENABLED")?,
            advice_notifications_enabled: flag("TRADING_BTC_ORDER_ADVICE_NOTIFICATIONS_ENABLED")?,
            advice_trade_fraction: decimal("TRADING_BTC_ORDER_ADVICE_TRADE_FRACTION", "0.25")?,
            advice_cash_share: decimal("TRADING_BTC_ORDER_ADVICE_CASH_SHARE", "0.5")?,
            advice_valid_minutes: integer("TRADING_BTC_ORDER_ADVICE_VALID_MINUTES", "60")?,
            advice_state_file: var(
                "TRADING_BTC_ORDER_ADVICE_STATE_FILE",
                &format!("{home}/.agora-state/btc-order-advice-v1.json"),
            ),
            signals_enabled: flag("TRADING_MARKET_SIGNALS_ENABLED")?,
            signals_url: var("TRADING_STABLECOIN_URL", "https://stablecoins.llama.fi"),
            cors_origins: var(
                "TRADING_CORS_ALLOWED_ORIGINS",
                "http://localhost:*,http://127.0.0.1:*",
            )
            .split(',')
            .map(|origin| origin.trim().to_string())
            .filter(|origin| !origin.is_empty())
            .collect(),
            notify: NotifyConfig {
                telegram: choice("TRADING_NOTIFY_CHANNEL", "OFF", &["OFF", "TELEGRAM"])?
                    == "TELEGRAM",
                token: var("TELEGRAM_BOT_TOKEN", ""),
                chat_id: var("TELEGRAM_BOT_CHANNEL_ID", &var("TELEGRAM_CHANNEL_ID", "")),
                api_base_url: var("TELEGRAM_API_BASE_URL", "https://api.telegram.org"),
                disabled: var("TRADING_NOTIFY_DISABLED_KINDS", "")
                    .split(',')
                    .map(|name| name.trim().to_ascii_uppercase())
                    .filter(|name| !name.is_empty())
                    .collect(),
                muted: flag("TRADING_NOTIFY_MUTE")?,
                outbox_file: var(
                    "TRADING_NOTIFY_OUTBOX_FILE",
                    &format!("{home}/.agora-state/notifications.sqlite"),
                ),
                retention_days: integer("TRADING_NOTIFY_RETENTION_DAYS", "365")?,
                daily_hour: integer("TRADING_NOTIFY_DAILY_HOUR", "9")?,
            },
            live: None,
        };
        let risk = RiskMode::parse(&config.dra_risk_mode)
            .map_err(|_| "TRADING_BTC_DRA_RISK_MODE must be AGGRESSIVE or CONSERVATIVE")?;
        risk.new_buy_notional(&config.dra_live_notional)
            .map_err(|_| "TRADING_BTC_DRA_LIVE_NOTIONAL_USDT cannot be sized to cents")?;
        let one = Dec::int(1);
        let fraction = |value: &Dec| value.signum() > 0 && value.compare(&one).is_lt();
        if !fraction(&config.advice_trade_fraction)
            || !fraction(&config.advice_cash_share)
            || !(5..=120).contains(&config.advice_valid_minutes)
        {
            return Err("Invalid advice policy".into());
        }
        config.live = match var("TRADING_EXECUTION", "off").trim() {
            "off" => None,
            "live" => Some(config.live_settings()?),
            _ => return Err("TRADING_EXECUTION must be off or live".into()),
        };
        Ok(config)
    }

    /// What only the live lanes read, with the Java names and defaults. Live refuses to
    /// start when something it cannot trade without is missing.
    fn live_settings(&self) -> Result<live::Settings, String> {
        let required = |name: &str| {
            Some(var(name, ""))
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(|| format!("TRADING_EXECUTION=live requires {name}"))
        };
        for name in [
            "SPRING_DATASOURCE_URL",
            "SPRING_DATASOURCE_USERNAME",
            "TRADING_OKX_API_KEY",
            "TRADING_OKX_SECRET_KEY",
            "TRADING_OKX_PASSPHRASE",
        ] {
            required(name)?;
        }
        if !self.okx.enabled {
            return Err("TRADING_EXECUTION=live requires TRADING_OKX_ENABLED=true".into());
        }
        // Java trades only on bars its own subscriptions bring in.
        if !flag("MARKET_WS_AUTO_SUBSCRIBE_ENABLED")? {
            return Err(
                "TRADING_EXECUTION=live requires MARKET_WS_AUTO_SUBSCRIBE_ENABLED=true".into(),
            );
        }
        let url = |name: &str, default: &str| {
            let value = var(name, default).trim().to_string();
            if value.is_empty() {
                default.to_string()
            } else {
                value
            }
        };
        let evidence = flag("TRADING_RUNTIME_EVIDENCE_ENABLED")?;
        let credentials = self.okx.has_private_credentials();
        let tv = agora_lane_509::Config {
            enabled: self.tv_enabled,
            strategy_id: self.tv_strategy_id,
            allowed_symbols: var("TRADINGVIEW_LOCAL_ALLOWED_SYMBOLS", "BTCUSDT"),
            allowed_intervals: var("TRADINGVIEW_LOCAL_ALLOWED_INTERVALS", "1d"),
            allowed_sources: var("TRADINGVIEW_LOCAL_ALLOWED_SOURCES", "binance"),
            history_bars: integer("TRADINGVIEW_LOCAL_HISTORY_BARS", "320")?,
            catch_up_bars: integer("TRADINGVIEW_LOCAL_CATCH_UP_BARS", "3")?,
            default_notional_usdt: self.tv_default_notional.clone(),
            max_notional_usdt: self.tv_max_notional.clone(),
            execution_mode: match self.tv_execution_mode.as_str() {
                "BTC_BASE_LIVE" => agora_lane_509::ExecutionMode::BtcBaseLive,
                "BTC_BASE_PAPER" => agora_lane_509::ExecutionMode::BtcBasePaper,
                _ => agora_lane_509::ExecutionMode::Off,
            },
            btc_base_max_exposure_usdt: self.tv_max_exposure.clone(),
            live_max_signal_age_minutes: self.tv_max_signal_age_minutes,
            okx_enabled: self.okx.enabled,
            okx_has_private_credentials: credentials,
            runtime_evidence_enabled: evidence,
            ..agora_lane_509::Config::default()
        };
        let dra = agora_lane_dra::Config {
            mode: match self.dra_mode.as_str() {
                "LIVE" => agora_lane_dra::Mode::Live,
                "SHADOW" => agora_lane_dra::Mode::Shadow,
                _ => agora_lane_dra::Mode::Off,
            },
            live_notional_usdt: self.dra_live_notional.clone(),
            max_live_exposure_usdt: self.dra_max_exposure.clone(),
            live_max_signal_age_minutes: integer(
                "TRADING_BTC_DRA_LIVE_MAX_SIGNAL_AGE_MINUTES",
                "15",
            )?,
            risk_mode: RiskMode::parse(&self.dra_risk_mode)
                .map_err(|_| "TRADING_BTC_DRA_RISK_MODE must be AGGRESSIVE or CONSERVATIVE")?,
            runtime_evidence_enabled: evidence,
            okx_enabled: self.okx.enabled,
            okx_private_credentials: credentials,
            trailing_exit: flag("TRADING_BTC_DRA_TRAILING_EXIT_ENABLED")?,
        };
        if dra.mode != agora_lane_dra::Mode::Off && !evidence {
            tracing::warn!(
                "[Execution] TRADING_RUNTIME_EVIDENCE_ENABLED is off: the DRA lane ignores every bar"
            );
        }
        if flag("TRADING_OCO_POLLER_ENABLED")? {
            tracing::warn!("[Execution] the OCO poller is not part of this build");
        }
        let providers: Vec<String> = var("MARKET_WS_AUTO_SUBSCRIBE_PROVIDERS", "")
            .split(',')
            .map(|name| name.trim().to_ascii_lowercase())
            .filter(|name| !name.is_empty())
            .collect();
        let donchian = choice(
            "TRADING_BTC_DONCHIAN_SHADOW_MODE",
            "OFF",
            &["OFF", "SHADOW"],
        )?;
        let ma = live::ma::Config {
            enabled: flag("TRADING_BTC_MA_ENABLED")?,
            days: integer("TRADING_BTC_MA_DAYS", "150")?,
            notional_usdt: decimal("TRADING_BTC_MA_NOTIONAL_USDT", "100")?,
            max_signal_age_minutes: self.tv_max_signal_age_minutes,
        };
        // 150 days is what the runtime keeps backfilled.
        if !(20..=150).contains(&ma.days) {
            return Err("TRADING_BTC_MA_DAYS must be between 20 and 150".into());
        }
        if ma.notional_usdt.compare(&Dec::int(10)).is_lt()
            || ma.notional_usdt.compare(&Dec::int(500)).is_gt()
        {
            return Err("TRADING_BTC_MA_NOTIONAL_USDT must be between 10 and 500".into());
        }
        let short = live::short::Config {
            enabled: flag("TRADING_BTC_MA_SHORT_ENABLED")?,
            notional_usdt: decimal("TRADING_BTC_MA_SHORT_NOTIONAL_USDT", "100")?,
            days: ma.days,
            max_signal_age_minutes: ma.max_signal_age_minutes,
        };
        if short.notional_usdt.compare(&Dec::int(10)).is_lt()
            || short.notional_usdt.compare(&Dec::int(500)).is_gt()
        {
            return Err("TRADING_BTC_MA_SHORT_NOTIONAL_USDT must be between 10 and 500".into());
        }
        Ok(live::Settings {
            database_url: self.database_url.clone(),
            database_user: self.database_user.clone(),
            database_password: self.database_password.clone(),
            database_connections: self.database_connections,
            okx: self.okx.clone(),
            tv,
            dra,
            ma,
            short,
            providers,
            // The Donchian lane is not ported, but its subscription still fills md_kline.
            donchian_feed: donchian == "SHADOW",
            gap_detector: flag("META_CONTROL_HOURLY_ORCHESTRATOR_ENABLED")?,
            binance_ws_url: url(
                "MARKET_BINANCE_SPOT_WS_BASE_URL",
                agora_adapters::market::BINANCE_SPOT_WS,
            ),
            okx_ws_url: url(
                "TRADING_OKX_WS_URL",
                agora_adapters::market::OKX_BUSINESS_WS,
            ),
            okx_public_url: url("TRADING_OKX_PUBLIC_BASE_URL", "https://www.okx.com"),
        })
    }

    /// The notional of the next DRA buy under the configured risk mode, at two decimals.
    pub fn dra_new_buy_notional(&self) -> Dec {
        RiskMode::parse(&self.dra_risk_mode)
            .ok()
            .and_then(|mode| mode.new_buy_notional(&self.dra_live_notional).ok())
            .unwrap_or_else(|| self.dra_live_notional.set_scale(2, Rounding::HalfUp))
    }

    fn okx_ready(&self) -> bool {
        self.okx.enabled && self.okx.has_private_credentials()
    }

    /// The `*Armed` flags describe the configuration, as in Java. Orders are only placed
    /// when `TRADING_EXECUTION=live` as well.
    pub fn tv_execution_armed(&self) -> bool {
        self.tv_enabled && self.tv_execution_mode == "BTC_BASE_LIVE" && self.okx_ready()
    }

    pub fn dra_profit_exit_armed(&self) -> bool {
        self.dra_mode == "LIVE" && self.okx_ready()
    }

    pub fn dra_execution_armed(&self) -> bool {
        self.dra_profit_exit_armed()
            && exact_canary_limits(&self.dra_live_notional, &self.dra_max_exposure)
    }
}
