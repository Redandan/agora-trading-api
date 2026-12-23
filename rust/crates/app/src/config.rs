//! The environment variables the Java service reads, with the same names and defaults.

use std::env;

use agora_adapters::okx::OkxConfig;
use agora_core::dec::{Dec, Rounding};
use agora_core::risk::{exact_canary_limits, RiskMode};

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
    pub notify: NotifyConfig,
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
        let config = Self {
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
        Ok(config)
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

    /// The `*Armed` flags describe the configuration the Java service would trade under.
    /// This build contains no order code, whatever they say.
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
