//! `getStrategyRuntimeCatalog` and `getOwner509RuntimeStatus`.

use agora_adapters::db::{Db, Strategy};

use super::{observations, TV_CONTRACT, TV_STRATEGY_ID};
use crate::config::Config;

/// The registered strategy lanes, in key order.
pub struct Definition {
    pub key: &'static str,
    pub version: u32,
    pub mode: &'static str,
    pub symbol: &'static str,
    pub interval: &'static str,
    pub source: &'static str,
}

const fn lane(
    key: &'static str,
    version: u32,
    mode: &'static str,
    interval: &'static str,
    source: &'static str,
) -> Definition {
    Definition {
        key,
        version,
        mode,
        symbol: "BTCUSDT",
        interval,
        source,
    }
}

pub const DEFINITIONS: [Definition; 4] = [
    lane(super::DRA_CONTRACT, 1, "LIVE", "1h", "okx"),
    lane("BTC_DONCHIAN_20D_10D_V1", 1, "SHADOW", "1h", "okx"),
    lane(
        "TV_BTC_DAILY_ACCUMULATION_V1",
        1,
        "ARCHIVED",
        "1d",
        "binance",
    ),
    lane(TV_CONTRACT, 2, "LIVE", "1d", "binance"),
];

fn safe(value: Option<&str>) -> &str {
    value.filter(|v| !v.trim().is_empty()).unwrap_or("N/A")
}

fn inventory_line(strategy: &Strategy) -> String {
    let (mode, key) = if strategy.id == TV_STRATEGY_ID {
        ("LIVE", format!("{TV_CONTRACT}@v2"))
    } else {
        (
            "ARCHIVED",
            format!("ARCHIVED_DB_STRATEGY_{}@v1", strategy.id),
        )
    };
    format!(
        "- databaseId={} name={} databaseEnabled={} runtimeMode={mode} runtimeKey={key}\n",
        strategy.id,
        safe(strategy.name.as_deref()),
        strategy.enabled == Some(true),
    )
}

pub async fn catalog(db: &Db, config: &Config) -> String {
    let mut out = String::from("STRATEGY_RUNTIME_CATALOG\n");
    for d in &DEFINITIONS {
        out.push_str(&format!(
            "- {}@v{} mode={} symbol={} interval={} source={} exchangeOrderAllowed={}\n",
            d.key,
            d.version,
            d.mode,
            d.symbol,
            d.interval,
            d.source,
            d.mode == "LIVE"
        ));
    }
    out.push_str("databaseInventory:\n");
    match db.strategies().await {
        Ok(rows) => rows
            .iter()
            .for_each(|row| out.push_str(&inventory_line(row))),
        Err(error) => {
            tracing::warn!("[catalog] {error}");
            out.push_str("- unavailable: DbError\n");
        }
    }
    out.push_str(&format!(
        "draConfiguredMode={}\ndraLiveNotionalUsdt={}\ndraRiskMode={}\n\
         draRiskProfile=DRA_NEW_BUY_RISK_MODE_V1\n\
         draRiskModeScope=NEW_BUYS_ONLY_EXISTING_LOTS_UNCHANGED\n\
         draRiskResponse=OBSERVE_NO_AUTOMATIC_REBALANCE_OR_LOSS_EXIT\n\
         draExitProfile=DRA_PROFIT_EXIT_IOC_V1\n\
         draReceiptMaintenance=INDEPENDENT_TEN_MINUTE_LOOKUP_ONLY\n\
         draOwnedQuantityProfile=DRA_OWNED_QUANTITY_V1\n\
         draMaxLiveExposureUsdt={}\ndraExecutionArmed={}\ndraProfitExitArmed={}\n\
         owner509ExecutionArmed={}\nexchangeOrderAuthorized={}\n",
        config.dra_mode,
        config.dra_new_buy_notional(),
        config.dra_risk_mode,
        config.dra_max_exposure,
        config.dra_execution_armed(),
        config.dra_profit_exit_armed(),
        config.tv_execution_armed(),
        config.tv_execution_armed() || config.dra_profit_exit_armed(),
    ));
    out.push_str(&observations::report(db, config).await);
    out.push('\n');
    out
}

pub fn owner_509(config: &Config) -> String {
    let armed = config.tv_execution_armed();
    format!(
        "OWNER_509_RUNTIME_STATUS\ncontract={TV_CONTRACT}@v2\n\
         entryContract=TV_BTC_DAILY_ACCUMULATION_V1\nownerAlias=509\n\
         databaseStrategyId={TV_STRATEGY_ID}\nmode=LIVE\nsymbol=BTCUSDT\ninterval=1d\n\
         source=binance\nconfiguredEnabled={}\nconfiguredExecutionMode={}\n\
         configuredStrategyId={}\nbaseNotionalUsdt={}\nmaxOrderNotionalUsdt={}\n\
         maxExposureUsdt={}\nliveMaxSignalAgeMinutes={}\nexitPolicy=PER_LOT_NET_PROFIT_TARGET\n\
         netProfitTrigger=0.0500\nminRealizedNetProfit=0.0100\nokxTradingEnabled={}\n\
         okxPrivateCredentialsConfigured={}\nexchangeOrderAuthorized={armed}\n\
         executionArmed={armed}\n",
        config.tv_enabled,
        config.tv_execution_mode,
        config.tv_strategy_id,
        config.tv_default_notional,
        config.tv_max_notional,
        config.tv_max_exposure,
        config.tv_max_signal_age_minutes,
        config.okx.enabled,
        config.okx.has_private_credentials(),
    )
}
