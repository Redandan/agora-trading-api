//! The live flow of the Java service: the kline subscriptions, `md_kline`, the order
//! lanes, the gap detector and the DRA receipt maintenance. Only
//! `TRADING_EXECUTION=live` starts any of it.

mod alerts;
mod gap;
mod lock;
pub mod ma;
mod performance;
pub mod short;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use agora_adapters::db::{self, Kline};
use agora_adapters::market::{self, ClosedBar, Subscription};
use agora_adapters::okx::{Okx, OkxConfig};
use agora_lane_dra::DraLane;
use agora_notify::{Kind, Notice};
use agora_trade::{stamp, Execution, OkxBroker, Store};
use chrono::{NaiveDateTime, Utc};
use tokio::sync::{mpsc, watch, Mutex, RwLock};

pub use lock::ExecutionLock;

/// `OcoPositionPollerScheduler`: 15 s after the start, then 10 minutes after each run.
const MAINTENANCE_DELAY: Duration = Duration::from_secs(15);
const MAINTENANCE_EVERY: Duration = Duration::from_secs(600);
const LOCK_CHECK: Duration = Duration::from_secs(5);
/// `spring.lifecycle.timeout-per-shutdown-phase`.
const DRAIN: Duration = Duration::from_secs(30);

/// Not `Debug`: it holds the keys.
#[derive(Clone)]
pub struct Settings {
    pub database_url: String,
    pub database_user: String,
    pub database_password: String,
    pub database_connections: u32,
    pub okx: OkxConfig,
    pub tv: agora_lane_509::Config,
    pub dra: agora_lane_dra::Config,
    pub ma: ma::Config,
    pub short: short::Config,
    /// The provider allowlist; empty allows every provider.
    pub providers: Vec<String>,
    pub donchian_feed: bool,
    pub gap_detector: bool,
    pub binance_ws_url: String,
    pub okx_ws_url: String,
    pub okx_public_url: String,
}

/// Where notices go. It must not block on the network.
pub type Alerts = Arc<dyn Fn(Notice) + Send + Sync>;

/// One series the strategy catalog asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Series {
    pub source: &'static str,
    pub symbol: &'static str,
    pub interval: &'static str,
}

const OWNER_509: Series = Series {
    source: "binance",
    symbol: "BTCUSDT",
    interval: "1d",
};
const HOURLY: Series = Series {
    source: "okx",
    symbol: "BTCUSDT",
    interval: "1h",
};

/// `WsSubscriptionResolver`: owner 509 is always LIVE in the catalog.
fn catalog_series(settings: &Settings) -> Vec<Series> {
    let mut series = vec![OWNER_509];
    if settings.dra.mode != agora_lane_dra::Mode::Off || settings.donchian_feed {
        series.push(HOURLY);
    }
    series
}

pub struct Core {
    store: Store,
    lock: Arc<ExecutionLock>,
    tv: Arc<agora_lane_509::Lane<OkxBroker>>,
    dra: Arc<DraLane<OkxBroker>>,
    ma: Arc<ma::Lane<OkxBroker>>,
    short: Arc<short::Lane>,
    settings: Settings,
    alerts: Alerts,
    /// Signed reads only; orders go through the lanes' brokers.
    account: Okx,
    account_failures: AtomicU32,
    balance_shortfalls: AtomicU32,
    /// Where newly inserted bars wait for their lanes, one queue per series.
    queues: HashMap<Series, mpsc::UnboundedSender<ClosedBar>>,
    /// Held for reading by work that may place an order.
    working: RwLock<()>,
    /// Subscriptions that Java would have given up.
    streams_down: Arc<AtomicUsize>,
    observing: Mutex<()>,
    http: reqwest::Client,
    stop: watch::Sender<bool>,
    /// The bars handed to the lanes, in order.
    #[cfg(test)]
    dispatched: std::sync::Mutex<Vec<(&'static str, chrono::NaiveDateTime)>>,
}

pub struct Live {
    pub core: Arc<Core>,
}

/// What `/actuator/health/execution` reads.
pub struct Health {
    lock: Arc<ExecutionLock>,
    streams_down: Arc<AtomicUsize>,
}

impl Health {
    pub fn is_up(&self) -> bool {
        self.lock.is_held() && self.streams_down.load(Ordering::Relaxed) == 0
    }
}

/// The existence check the stream services make before inserting.
async fn stored(store: &Store, bar: &ClosedBar) -> Result<bool, sqlx::Error> {
    let found: Option<i64> = sqlx::query_scalar(
        "SELECT CAST(1 AS SIGNED) FROM md_kline WHERE symbol = ? AND interval_code = ? \
         AND open_time = ? AND source = ? LIMIT 1",
    )
    .bind(&bar.symbol)
    .bind(&bar.interval)
    .bind(stamp(bar.open_time))
    .bind(bar.source)
    .fetch_optional(store.pool())
    .await?;
    Ok(found.is_some())
}

/// `INSERT IGNORE` of `MdKlineInsertHelper`. `true` only when this call wrote the row.
/// Every required column is named: under `IGNORE` a missing `datetime` would be stored as
/// a zero date, which Java cannot read.
async fn insert_bar(store: &Store, bar: &ClosedBar) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "INSERT IGNORE INTO md_kline (symbol, interval_code, open_time, close_time, \
         open_price, high_price, low_price, close_price, volume, source, created_at, \
         updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, NOW(6), NOW(6))",
    )
    .bind(&bar.symbol)
    .bind(&bar.interval)
    .bind(stamp(bar.open_time))
    .bind(stamp(bar.close_time))
    .bind(bar.open.to_plain_string())
    .bind(bar.high.to_plain_string())
    .bind(bar.low.to_plain_string())
    .bind(bar.close.to_plain_string())
    .bind(bar.volume.to_plain_string())
    .bind(bar.source)
    .execute(store.pool())
    .await?;
    Ok(done.rows_affected() > 0)
}

impl Core {
    fn alert(&self, kind: Kind, key: impl Into<String>, text: String) {
        (self.alerts)(Notice::new(kind, key, text, Utc::now()));
    }

    fn stopping(&self) -> bool {
        *self.stop.borrow()
    }

    /// A closed bar from a stream: stored, and queued for the lanes only if this process
    /// stored it. Without the lock nothing is written, so that the holder gets the bar.
    async fn ingest(&self, series: Series, bar: ClosedBar) {
        if !self.lock.held().await {
            tracing::warn!("[kline] dropped without the execution lock: {series:?}");
            return;
        }
        let inserted = match stored(&self.store, &bar).await {
            Ok(true) => Ok(false),
            Ok(false) => insert_bar(&self.store, &bar).await,
            Err(error) => Err(error),
        };
        match inserted {
            Ok(true) => self.queue(series, bar),
            Ok(false) => tracing::debug!("[kline] already stored: {series:?} {}", bar.open_time),
            Err(error) => tracing::error!(
                "[kline] insert failed {series:?} openTime={}: {error}",
                bar.open_time
            ),
        }
    }

    fn queue(&self, series: Series, bar: ClosedBar) {
        let sent = self
            .queues
            .get(&series)
            .is_some_and(|queue| queue.send(bar).is_ok());
        if !sent {
            tracing::error!("[kline] no lane queue for {series:?}");
        }
    }

    /// `KlineClosedEventListener`: owner 509 (order 100), then DRA (300), each failing on
    /// its own, then the performance observation.
    async fn dispatch(&self, bar: ClosedBar) {
        if !self.lock.held().await {
            tracing::warn!("[KlineDispatch] skipped without the execution lock");
            return;
        }
        #[cfg(test)]
        self.dispatched
            .lock()
            .unwrap()
            .push((bar.source, bar.open_time));
        tracing::info!(
            "[KlineDispatch] closed bar {}:{}@{} openTime={}",
            bar.source,
            bar.symbol,
            bar.interval,
            bar.open_time
        );
        let owner = agora_lane_509::Bar {
            symbol: bar.symbol.clone(),
            interval_code: bar.interval.clone(),
            source: bar.source.to_string(),
            open_time: bar.open_time,
            close_time: bar.close_time,
            high: bar.high.clone(),
            low: bar.low.clone(),
            close: bar.close.clone(),
            volume: bar.volume.clone(),
        };
        let lane = self.tv.clone();
        match tokio::spawn(async move { lane.on_closed_bar(&owner).await }).await {
            Ok(report) => alerts::owner_509(self, &report),
            Err(error) => alerts::lane_died(self, "tv509", &error.to_string()),
        }
        if bar.source == OWNER_509.source && bar.interval == OWNER_509.interval {
            self.daily_average(bar.open_time, bar.close_time).await;
        }
        if !self.lock.held().await {
            return;
        }
        let hourly = Kline {
            symbol: bar.symbol,
            interval_code: bar.interval,
            source: bar.source.to_string(),
            open_time: Some(bar.open_time),
            close_time: Some(bar.close_time),
            open: bar.open,
            high: bar.high,
            low: bar.low,
            close: bar.close,
        };
        let lane = self.dra.clone();
        let event = hourly.clone();
        match tokio::spawn(async move { lane.on_closed_bar(&event).await }).await {
            Ok(report) => alerts::dra(self, &hourly, &report).await,
            Err(error) => alerts::lane_died(self, "dra", &error.to_string()),
        }
        let _serial = self.observing.lock().await;
        performance::after_closed_bar(&self.store, &self.settings, &hourly, Utc::now().naive_utc())
            .await;
    }

    /// The moving average lanes, after owner 509 on the same daily bar: a short is covered
    /// before the long buys, and opened after the long has sold.
    async fn daily_average(&self, open: NaiveDateTime, close: NaiveDateTime) {
        self.daily_short(open, close, short::Step::Close).await;
        self.daily_long(open, close).await;
        self.daily_short(open, close, short::Step::Open).await;
    }

    async fn daily_short(&self, open: NaiveDateTime, close: NaiveDateTime, step: short::Step) {
        if !self.lock.held().await {
            return;
        }
        let lane = self.short.clone();
        match tokio::spawn(async move { lane.on_daily_bar(open, close, step).await }).await {
            Ok(Ok(messages)) => self.send(messages),
            Ok(Err(error)) => alerts::lane_died(self, "ma-short", &error),
            Err(error) => alerts::lane_died(self, "ma-short", &error.to_string()),
        }
    }

    async fn daily_long(&self, open: NaiveDateTime, close: NaiveDateTime) {
        if !self.lock.held().await {
            return;
        }
        let lane = self.ma.clone();
        match tokio::spawn(async move { lane.on_daily_bar(open, close).await }).await {
            Ok(Ok(messages)) => self.send(messages),
            Ok(Err(error)) => alerts::lane_died(self, "ma150", &error),
            Err(error) => alerts::lane_died(self, "ma150", &error.to_string()),
        }
    }

    fn send(&self, messages: Vec<ma::Message>) {
        for message in messages {
            self.alert(message.kind, message.key, message.text);
        }
    }

    async fn maintain(&self) {
        self.reconcile_receipts().await;
        // Outside the write lock below: a slow exchange must not hold up a bar.
        if !self.stopping() && self.lock.held().await {
            alerts::okx_account(self).await;
        }
        // Waits out any bar in progress, so that no order is between reserve and answer.
        let _quiet = self.working.write().await;
        if !self.stopping() && self.lock.held().await {
            self.send(self.ma.reconcile().await);
            self.send(self.short.reconcile().await);
            alerts::stuck_orders(self).await;
            alerts::stranded_lot(self).await;
            alerts::missed_daily_bar(self, Utc::now().naive_utc()).await;
        }
    }

    async fn reconcile_receipts(&self) {
        let _working = self.working.read().await;
        if self.stopping() || !self.lock.held().await {
            return;
        }
        tracing::info!("[DRA-Reconciliation] receipt maintenance");
        let lane = self.dra.clone();
        match tokio::spawn(async move { lane.maintain().await }).await {
            Ok(report) => alerts::maintenance(self, &report),
            Err(error) => alerts::lane_died(self, "dra", &error.to_string()),
        }
    }
}

/// Resolves once the service is stopping.
async fn stopped(mut stop: watch::Receiver<bool>) {
    let _ = stop.wait_for(|stop| *stop).await;
}

async fn work(core: Arc<Core>, mut bars: mpsc::UnboundedReceiver<ClosedBar>) {
    let stopping = stopped(core.stop.subscribe());
    tokio::pin!(stopping);
    loop {
        let bar = tokio::select! {
            biased;
            () = &mut stopping => return,
            bar = bars.recv() => bar,
        };
        let Some(bar) = bar else { return };
        let _working = core.working.read().await;
        if core.stopping() {
            return;
        }
        core.dispatch(bar).await;
    }
}

/// One subscription. Where Java gives it up, this one reports it, turns the execution
/// health down and keeps trying.
async fn feed(core: Arc<Core>, series: Series, subscription: Subscription) {
    let (sender, mut bars) = mpsc::channel(64);
    let (outage, mut state) = watch::channel(None);
    let client = tokio::spawn(market::run(subscription, sender, outage));
    let stopping = stopped(core.stop.subscribe());
    tokio::pin!(stopping);
    let mut down = false;
    loop {
        tokio::select! {
            biased;
            () = &mut stopping => {
                client.abort();
                return;
            }
            bar = bars.recv() => match bar {
                Some(bar) => core.ingest(series, bar).await,
                None => break,
            },
            Ok(()) = state.changed() => {
                let cause = state.borrow_and_update().clone();
                if cause.is_some() == down {
                    continue;
                }
                down = !down;
                match cause {
                    Some(cause) => {
                        core.streams_down.fetch_add(1, Ordering::Relaxed);
                        stream_down(&core, series, &cause);
                    }
                    None => {
                        core.streams_down.fetch_sub(1, Ordering::Relaxed);
                        tracing::warn!("[kline] stream is back {series:?}");
                    }
                }
            }
        }
    }
    // Only a panic ends the stream task; nothing will bring these bars again.
    if let Err(error) = client.await {
        if !down {
            core.streams_down.fetch_add(1, Ordering::Relaxed);
        }
        stream_down(&core, series, &error.to_string());
    }
}

fn stream_down(core: &Core, series: Series, cause: &str) {
    tracing::error!("[kline] stream is down {series:?}: {cause}");
    // The reasons Java gives.
    let reason = if series.source == "okx" {
        "max reconnect attempts reached"
    } else {
        "connection lost"
    };
    let text =
        agora_notify::render::stream_stopped(series.source, series.symbol, series.interval, reason);
    core.alert(
        Kind::StreamStopped,
        format!("stream-stopped:{}:{}", series.source, series.interval),
        format!("{text}\n系統持續重連中；恢復前 health/execution 回 503"),
    );
}

async fn maintenance_clock(core: Arc<Core>) {
    let stopping = stopped(core.stop.subscribe());
    tokio::pin!(stopping);
    let mut wait = MAINTENANCE_DELAY;
    loop {
        tokio::select! {
            () = &mut stopping => return,
            () = tokio::time::sleep(wait) => {}
        }
        core.maintain().await;
        wait = MAINTENANCE_EVERY;
    }
}

async fn gap_clock(core: Arc<Core>) {
    let stopping = stopped(core.stop.subscribe());
    tokio::pin!(stopping);
    loop {
        let now = Utc::now().naive_utc();
        let next = gap::next_run(now);
        let wait = (next - now).to_std().unwrap_or_default();
        tokio::select! {
            () = &mut stopping => return,
            () = tokio::time::sleep(wait) => {}
        }
        // The timer may end a moment before the minute it was set for.
        let now = Utc::now().naive_utc().max(next);
        if let Err(error) = gap::detect_and_backfill(&core, now).await {
            tracing::error!("[KlineGap] failed: {error}");
        }
    }
}

async fn lock_monitor(core: Arc<Core>) {
    let stopping = stopped(core.stop.subscribe());
    tokio::pin!(stopping);
    let mut alerted = false;
    loop {
        tokio::select! {
            () = &mut stopping => return,
            () = tokio::time::sleep(LOCK_CHECK) => {}
        }
        if core.lock.held().await {
            alerted = false;
            continue;
        }
        if !alerted {
            alerted = true;
            core.alert(
                Kind::ExecutionLockLost,
                "execution-lock",
                agora_notify::render::execution_lock_lost("MySQL advisory lock lost", Utc::now()),
            );
        }
        if core.lock.regain().await {
            tracing::warn!("[Execution] advisory lock regained");
            alerted = false;
        }
    }
}

/// Takes the advisory lock and starts every live task. An error leaves nothing running.
pub async fn start(settings: Settings, alerts: Alerts) -> Result<Live, String> {
    let options = db::options(
        &settings.database_url,
        &settings.database_user,
        &settings.database_password,
    )
    .map_err(|error| error.to_string())?;
    let store = Store::connect(
        &settings.database_url,
        &settings.database_user,
        &settings.database_password,
        settings.database_connections,
    )
    .map_err(|error| error.to_string())?;
    let broker = || {
        OkxBroker::new(Execution::Live, settings.okx.clone())
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "the live broker was not built".to_string())
    };
    let tv = agora_lane_509::Lane::new(store.clone(), broker()?, settings.tv.clone());
    let dra = DraLane::new(store.clone(), Some(broker()?), settings.dra.clone());
    let ma = ma::Lane::new(store.clone(), broker()?, settings.ma.clone());
    let short = short::Lane::new(store.clone(), broker()?, settings.short.clone());
    let account = Okx::new(settings.okx.clone()).map_err(|error| error.to_string())?;
    let http = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .read_timeout(Duration::from_secs(10))
        .build()
        .map_err(|error| error.to_string())?;
    // Before anything is taken over: a strategy row the lane cannot run stops the start,
    // not the daily close.
    agora_lane_509::check_strategy(store.pool(), &settings.tv)
        .await
        .map_err(|error| format!("owner 509 strategy check failed: {error}"))?;
    let lock = Arc::new(ExecutionLock::acquire(options).await?);

    let mut queues = HashMap::new();
    let mut receivers = Vec::new();
    for series in catalog_series(&settings) {
        let (sender, receiver) = mpsc::unbounded_channel();
        queues.insert(series, sender);
        receivers.push((series, receiver));
    }
    let core = Arc::new(Core {
        store,
        lock,
        tv: Arc::new(tv),
        dra: Arc::new(dra),
        ma: Arc::new(ma),
        short: Arc::new(short),
        settings,
        alerts,
        account,
        account_failures: AtomicU32::new(0),
        balance_shortfalls: AtomicU32::new(0),
        queues,
        working: RwLock::new(()),
        streams_down: Arc::default(),
        observing: Mutex::new(()),
        http,
        stop: watch::Sender::new(false),
        #[cfg(test)]
        dispatched: std::sync::Mutex::default(),
    });
    for (series, receiver) in receivers {
        tokio::spawn(work(core.clone(), receiver));
        let allowed = &core.settings.providers;
        if !allowed.is_empty() && !allowed.iter().any(|name| name == series.source) {
            tracing::warn!("[MarketWS] provider not enabled: {series:?}");
            continue;
        }
        let subscription = if series.source == "okx" {
            Subscription::okx(&core.settings.okx_ws_url, series.symbol, series.interval)
        } else {
            Subscription::binance(
                &core.settings.binance_ws_url,
                series.symbol,
                series.interval,
            )
        };
        tracing::info!("[MarketWS] subscribing {series:?}");
        tokio::spawn(feed(core.clone(), series, subscription));
    }
    tokio::spawn(lock_monitor(core.clone()));
    tokio::spawn(maintenance_clock(core.clone()));
    if core.settings.gap_detector {
        tokio::spawn(gap_clock(core.clone()));
    }
    Ok(Live { core })
}

impl Live {
    #[cfg(test)]
    pub fn lock(&self) -> Arc<ExecutionLock> {
        self.core.lock.clone()
    }

    pub fn health(&self) -> Health {
        Health {
            lock: self.core.lock.clone(),
            streams_down: self.core.streams_down.clone(),
        }
    }

    /// Stops the tasks and waits for work in progress, then gives the lock back.
    pub async fn shutdown(self) {
        self.core.stop.send_replace(true);
        match tokio::time::timeout(DRAIN, self.core.working.write()).await {
            Ok(_idle) => self.core.lock.release().await,
            // The lock goes when the process does.
            Err(_) => tracing::error!("[Execution] work still running at shutdown"),
        }
    }
}
