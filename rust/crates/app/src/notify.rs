//! Wires the notifier into the service: the channel from the environment and the one loop
//! that refreshes the advice, watches the market data and delivers what is due.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use agora_notify::{
    render, Channel, Kind, Notice, Notifier, Outbox, Policy, SendOutcome, Telegram,
};
use chrono::{DateTime, FixedOffset, Timelike, Utc};
use serde_json::{json, Value};

use crate::config::{Config, NotifyConfig};
use crate::App;

const REFRESH: Duration = Duration::from_secs(300);
const TICK: Duration = Duration::from_secs(2);
/// An hourly bar is late once the next one should long have closed.
const STALE_AFTER_HOURS: i64 = 2;

pub enum Sender {
    Telegram(Telegram),
    Off,
}

impl Channel for Sender {
    async fn send(&self, text: &str) -> SendOutcome {
        match self {
            Sender::Telegram(telegram) => telegram.send(text).await,
            Sender::Off => SendOutcome::Rejected("no channel".into()),
        }
    }
}

fn policy(config: &Config) -> Result<Policy, String> {
    let settings: &NotifyConfig = &config.notify;
    let mut disabled = settings
        .disabled
        .iter()
        .map(|name| Kind::parse(name).ok_or_else(|| format!("unknown notification kind {name}")))
        .collect::<Result<std::collections::BTreeSet<_>, _>>()?;
    if !config.advice_notifications_enabled {
        disabled.insert(Kind::Advice);
    }
    Ok(Policy {
        channel_on: settings.telegram,
        disabled,
        muted: settings.muted,
    })
}

/// A wrong setting stops the start; an outbox that cannot be opened only loses
/// notifications, never the service.
pub fn build(config: &Config) -> Result<Option<Notifier<Sender>>, String> {
    let settings = &config.notify;
    let policy = policy(config)?;
    let channel = if settings.telegram {
        Sender::Telegram(Telegram::new(
            &settings.api_base_url,
            &settings.token,
            &settings.chat_id,
            Duration::from_secs(15),
        )?)
    } else {
        Sender::Off
    };
    let opened = Outbox::open(Path::new(&settings.outbox_file))
        .and_then(|outbox| Notifier::new(outbox, channel, policy, Utc::now()));
    Ok(opened
        .map_err(|error| tracing::error!("[Notify] disabled: {error}"))
        .ok())
}

/// The channel state for the internal report.
pub fn status(notifier: Option<&Notifier<Sender>>) -> Result<Value, String> {
    let Some(notifier) = notifier else {
        return Ok(json!({"channel": "UNAVAILABLE", "healthy": false}));
    };
    let now = Utc::now();
    let counts: serde_json::Map<String, Value> = notifier
        .outbox()
        .counts(now - chrono::Duration::hours(24))?
        .into_iter()
        .map(|(status, count)| (status, count.into()))
        .collect();
    let failures: Vec<Value> = notifier
        .outbox()
        .recent_failures(10)?
        .into_iter()
        .map(|r| {
            json!({
                "kind": r.kind.name(),
                "status": r.status.name(),
                "attempts": r.attempts,
                "error": r.detail,
                "updatedAt": r.updated_at.to_rfc3339(),
            })
        })
        .collect();
    Ok(json!({
        "channel": if notifier.policy().channel_on { "TELEGRAM" } else { "OFF" },
        "healthy": notifier.healthy(),
        "last24h": counts,
        "recentFailures": failures,
    }))
}

/// The live lanes' way into the outbox. The loop below delivers.
pub fn alerts(app: Arc<App>) -> crate::live::Alerts {
    Arc::new(move |notice: Notice| {
        tracing::warn!("[Notify] {} {}", notice.kind.name(), notice.dedupe_key);
        if let Some(notifier) = &app.notifier {
            log_failure("live notice", notifier.submit(&notice));
        }
    })
}

fn log_failure<T>(what: &str, result: Result<T, String>) {
    if let Err(error) = result {
        tracing::warn!("[Notify] {what}: {error}");
    }
}

async fn check_market(app: &App, notifier: &Notifier<Sender>, now: DateTime<Utc>) {
    let latest = app
        .db
        .latest_closed_kline("BTCUSDT", "1h", "okx", now.naive_utc())
        .await;
    let last_close = match latest {
        Ok(bar) => bar.and_then(|bar| bar.close_time).map(|t| t.and_utc()),
        Err(error) => {
            tracing::warn!("[Notify] market check unavailable: {error}");
            None
        }
    };
    if last_close.is_some_and(|at| now - at < chrono::Duration::hours(STALE_AFTER_HOURS)) {
        return;
    }
    let notice = Notice::new(
        Kind::MarketStale,
        "market-stale:okx:BTCUSDT:1h",
        render::market_stale("OKX BTCUSDT 1h", last_close, now),
        now,
    );
    log_failure("market notice", notifier.submit(&notice));
}

async fn daily_summary(app: &App, notifier: &Notifier<Sender>, now: DateTime<Utc>) {
    let taipei = now.with_timezone(&FixedOffset::east_opt(8 * 3600).expect("fixed offset"));
    if taipei.hour() < app.config.notify.daily_hour {
        return;
    }
    let key = format!("daily:{}", taipei.date_naive());
    if !matches!(notifier.outbox().latest(&key), Ok(None)) {
        return;
    }
    let situation = crate::http::current_situation(app).await;
    let counts = notifier
        .outbox()
        .counts(now - chrono::Duration::hours(24))
        .unwrap_or_default();
    let market = app.signals.summary(&app.db, now).await;
    let text = render::daily_summary(&situation, &market, &counts, now);
    log_failure(
        "daily summary",
        notifier.submit(&Notice::new(Kind::DailySummary, key, text, now)),
    );
}

async fn refresh(app: &App) {
    let notifier = app.notifier.as_ref();
    if app.config.advice_monitor_enabled {
        if let Some(notifier) = notifier {
            log_failure("advice delivery", app.advice.settle(notifier).await);
        }
        if let Err(error) = app.advice.current(&app.db, &app.okx).await {
            tracing::warn!("[BtcOrderAdvice] refresh unavailable: {error}");
        } else if let Some(notifier) = notifier {
            log_failure(
                "advice notice",
                app.advice.publish(notifier, Utc::now()).await,
            );
        }
    }
    let Some(notifier) = notifier else {
        return;
    };
    let now = Utc::now();
    check_market(app, notifier, now).await;
    app.signals.refresh(notifier, now).await;
    daily_summary(app, notifier, now).await;
    let keep = chrono::Duration::days(app.config.notify.retention_days);
    log_failure("retention", notifier.outbox().prune(now, keep));
}

/// Never touches trading: every failure here is only logged.
pub async fn run(app: Arc<App>) {
    if let Some(notifier) = &app.notifier {
        let policy = notifier.policy();
        let now = Utc::now();
        let text = render::startup(&app.config.git_commit, &policy.disabled, policy.muted, now);
        let key = format!("startup:{}", app.started_at);
        log_failure(
            "startup notice",
            notifier.submit(&Notice::new(Kind::Startup, key, text, now)),
        );
    }
    // The first refresh waits a minute, as `BtcOrderAdviceMonitor` does.
    let mut next_refresh = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        if tokio::time::Instant::now() >= next_refresh {
            refresh(&app).await;
            next_refresh = tokio::time::Instant::now() + REFRESH;
        }
        if let Some(notifier) = app.notifier.as_ref().filter(|n| n.policy().channel_on) {
            match notifier.dispatch_one(Utc::now()).await {
                Ok(Some(record)) if record.kind == Kind::Advice => {
                    log_failure("advice delivery", app.advice.settle(notifier).await);
                }
                Ok(_) => {}
                Err(error) => tracing::warn!("[Notify] dispatch: {error}"),
            }
        }
        tokio::time::sleep(TICK).await;
    }
}
