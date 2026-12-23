//! The read-only half of the trading service: reports, advice and MCP. It places no order
//! and writes nothing to the database.

mod advice;
mod config;
mod http;
mod mcp;
mod report;
mod text;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use agora_adapters::db::{self, Db};
use agora_adapters::okx::Okx;
use agora_core::advice::Policy;
use chrono::Utc;

pub struct App {
    pub config: config::Config,
    pub db: Db,
    pub okx: Okx,
    pub advice: advice::Service,
    pub started_at: String,
}

fn build() -> Result<App, String> {
    let config = config::Config::from_env()?;
    let options = db::options(
        &config.database_url,
        &config.database_user,
        &config.database_password,
    )
    .map_err(|error| error.to_string())?;
    let database = Db::connect(options, config.database_connections);
    let okx = Okx::new(config.okx.clone()).map_err(|error| error.to_string())?;
    let advice = advice::Service::new(advice::Settings {
        policy: Policy {
            trade_fraction: config.advice_trade_fraction.clone(),
            cash_share: config.advice_cash_share.clone(),
            valid_minutes: config.advice_valid_minutes,
        },
        state_file: config.advice_state_file.clone(),
        monitor_enabled: config.advice_monitor_enabled,
        notifications_enabled: config.advice_notifications_enabled,
    });
    Ok(App {
        db: database,
        okx,
        advice,
        started_at: text::instant(Utc::now()),
        config,
    })
}

/// Refreshes the advice state every five minutes, as `BtcOrderAdviceMonitor` does.
async fn monitor(app: Arc<App>) {
    tokio::time::sleep(Duration::from_secs(60)).await;
    loop {
        if let Err(error) = app.advice.current(&app.db, &app.okx).await {
            tracing::warn!("[BtcOrderAdvice] refresh unavailable: {error}");
        }
        tokio::time::sleep(Duration::from_secs(300)).await;
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,sqlx=warn".into()),
        )
        .init();
    let app = Arc::new(build()?);
    if app.config.advice_monitor_enabled {
        if app.config.advice_notifications_enabled {
            tracing::warn!("[BtcOrderAdvice] notifications are not ported; nothing will be sent");
        }
        tokio::spawn(monitor(app.clone()));
    }
    let listener = tokio::net::TcpListener::bind(("0.0.0.0", app.config.port)).await?;
    tracing::info!("listening on {}", listener.local_addr()?);
    axum::serve(
        listener,
        http::router(app).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async {
        let _ = tokio::signal::ctrl_c().await;
    })
    .await?;
    Ok(())
}
