//! The trading service: reports, advice, notifications and MCP on a read-only database
//! pool. Under `TRADING_EXECUTION=live` it also runs the order lanes (see [`live`]);
//! otherwise it places no order and writes nothing to the database.

mod advice;
mod config;
mod http;
mod live;
mod mcp;
mod notify;
mod paper;
mod report;
mod signals;
mod text;

use std::net::SocketAddr;
use std::sync::{Arc, OnceLock};

use agora_adapters::db::{self, Db};
use agora_adapters::okx::Okx;
use agora_core::advice::Policy;
use chrono::Utc;

pub struct App {
    pub config: config::Config,
    pub db: Db,
    pub okx: Okx,
    pub advice: advice::Service,
    pub signals: signals::Service,
    /// `None` when the outbox cannot be opened.
    pub notifier: Option<agora_notify::Notifier<notify::Sender>>,
    pub started_at: String,
    /// Set once, when the live lanes have started.
    pub execution: OnceLock<live::Health>,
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
    let notifier = notify::build(&config)?;
    // Beside the outbox: state this service writes that is not in the shared database.
    let paper = std::path::Path::new(&config.notify.outbox_file).with_file_name("usdt30-paper.tsv");
    let signals = signals::Service::new(config.signals_enabled, config.signals_url.clone(), paper);
    Ok(App {
        signals,
        notifier,
        db: database,
        okx,
        advice,
        execution: OnceLock::new(),
        started_at: text::instant(Utc::now()),
        config,
    })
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
    tokio::spawn(notify::run(app.clone()));
    // Loopback: the reverse proxy and the health checks are on this host.
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", app.config.port)).await?;
    tracing::info!("listening on {}", listener.local_addr()?);
    // Started only once the port is ours, so a failed start leaves nothing trading.
    let running = match &app.config.live {
        Some(settings) => {
            let running = live::start(settings.clone(), notify::alerts(app.clone())).await?;
            let _ = app.execution.set(running.health());
            tracing::warn!("[Execution] LIVE: this process places orders");
            Some(running)
        }
        None => {
            tracing::info!("[Execution] off: no order, no subscription, no database write");
            None
        }
    };
    let live = running.is_some();
    axum::serve(
        listener,
        http::router(app).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(stop_signal(live))
    .await?;
    if let Some(running) = running {
        running.shutdown().await;
    }
    Ok(())
}

/// Ctrl-C, and for a trading process also `SIGTERM`, so that an order in progress is
/// finished before it exits.
async fn stop_signal(live: bool) {
    #[cfg(unix)]
    if live {
        use tokio::signal::unix::{signal, SignalKind};
        if let Ok(mut terminate) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = terminate.recv() => {}
            }
            return;
        }
    }
    #[cfg(not(unix))]
    let _ = live;
    let _ = tokio::signal::ctrl_c().await;
}
