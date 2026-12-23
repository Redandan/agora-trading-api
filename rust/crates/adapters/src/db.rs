//! Read access to the shared MySQL schema.
//!
//! Every session is switched to `READ ONLY` on connect, so a write fails in the server even
//! if one were ever issued by mistake. Decimals and timestamps are read as text and parsed
//! here, which keeps the column scale exactly as Java sees it.

use std::str::FromStr;
use std::time::Duration;

use agora_core::dec::Dec;
use agora_core::time;
use chrono::NaiveDateTime;
use sqlx::mysql::{MySqlConnectOptions, MySqlPoolOptions, MySqlRow};
use sqlx::{Executor, MySqlPool, Row};

#[derive(Debug)]
pub enum DbError {
    Config(String),
    Query(sqlx::Error),
    Decode(&'static str),
}

impl std::fmt::Display for DbError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Config(message) => write!(f, "database configuration: {message}"),
            Self::Query(error) => write!(f, "database query failed: {error}"),
            Self::Decode(column) => write!(f, "unreadable column {column}"),
        }
    }
}

impl std::error::Error for DbError {}

impl From<sqlx::Error> for DbError {
    fn from(error: sqlx::Error) -> Self {
        Self::Query(error)
    }
}

pub type Result<T> = std::result::Result<T, DbError>;

/// Connection settings from the same variables the Java service reads.
pub fn options(url: &str, user: &str, password: &str) -> Result<MySqlConnectOptions> {
    let rest = url.strip_prefix("jdbc:").unwrap_or(url);
    let rest = rest
        .strip_prefix("mysql://")
        .ok_or_else(|| DbError::Config("expected a mysql URL".into()))?;
    // JDBC query parameters have no meaning here; TLS is negotiated as the server offers it.
    let (location, _) = rest.split_once('?').unwrap_or((rest, ""));
    let mut options = MySqlConnectOptions::from_str(&format!("mysql://{location}"))
        .map_err(|error| DbError::Config(error.to_string()))?
        .username(user)
        .timezone(Some(String::from("+00:00")));
    if !password.is_empty() {
        options = options.password(password);
    }
    Ok(options)
}

#[derive(Clone, Debug)]
pub struct LiveSignal {
    pub id: i64,
    pub strategy_id: i64,
    pub symbol: String,
    pub side: Option<String>,
    pub traded_qty: Option<Dec>,
    pub entry_price: Option<Dec>,
    pub actual_entry_price: Option<Dec>,
    pub oco_order_list_id: Option<i64>,
    pub auto_traded: Option<bool>,
    pub filter_reason: Option<String>,
    pub exit_time: Option<NaiveDateTime>,
    pub realized_pnl: Option<Dec>,
    pub created_at: Option<NaiveDateTime>,
}

#[derive(Clone, Debug)]
pub struct Attempt {
    pub id: i64,
    pub live_signal_id: Option<i64>,
    pub side: String,
    pub state: String,
    pub strategy_contract: Option<String>,
    pub provider: Option<String>,
    pub provider_order_id: Option<String>,
    pub fee_reconciliation_status: Option<String>,
    pub provider_receipt_json: Option<String>,
    pub average_price: Option<Dec>,
    pub gross_fill_quantity: Option<Dec>,
    pub net_fill_quantity: Option<Dec>,
    pub gross_quote_amount: Option<Dec>,
    pub signed_fee_amount: Option<Dec>,
    pub fee_currency: Option<String>,
    pub fee_usdt: Option<Dec>,
    pub applied_fill_quantity: Option<Dec>,
    pub applied_gross_quote_amount: Option<Dec>,
    pub applied_fee_usdt: Option<Dec>,
    pub created_at: Option<NaiveDateTime>,
}

#[derive(Clone, Debug)]
pub struct Audit {
    pub id: i64,
    pub strategy_id: Option<i64>,
    pub live_signal_id: Option<i64>,
    pub event_type: String,
    pub reason: Option<String>,
    pub bar_open_time: Option<NaiveDateTime>,
    pub event_time: Option<NaiveDateTime>,
    pub context_json: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Evidence {
    pub id: i64,
    pub evidence_time: Option<NaiveDateTime>,
    pub selected_action: Option<String>,
    pub terminal_blocker: Option<String>,
    pub reason: Option<String>,
    pub order_sent: Option<bool>,
    pub features_snapshot_json: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Kline {
    pub symbol: String,
    pub interval_code: String,
    pub source: String,
    pub open_time: Option<NaiveDateTime>,
    pub close_time: Option<NaiveDateTime>,
    pub open: Dec,
    pub high: Dec,
    pub low: Dec,
    pub close: Dec,
}

#[derive(Clone, Debug)]
pub struct Strategy {
    pub id: i64,
    pub name: Option<String>,
    pub enabled: Option<bool>,
    pub strategy_type: Option<String>,
    pub symbols: Option<String>,
    pub kline_source: Option<String>,
}

fn text(row: &MySqlRow, column: &'static str) -> Result<Option<String>> {
    // Text columns and casts may arrive flagged as binary, depending on the collation.
    let bytes: Option<Vec<u8>> = row
        .try_get_unchecked(column)
        .map_err(|_| DbError::Decode(column))?;
    bytes
        .map(|value| String::from_utf8(value).map_err(|_| DbError::Decode(column)))
        .transpose()
}

fn required(row: &MySqlRow, column: &'static str) -> Result<String> {
    text(row, column)?.ok_or(DbError::Decode(column))
}

fn dec(row: &MySqlRow, column: &'static str) -> Result<Option<Dec>> {
    text(row, column)?
        .map(|value| Dec::parse(&value).ok_or(DbError::Decode(column)))
        .transpose()
}

fn number(row: &MySqlRow, column: &'static str) -> Result<Option<i64>> {
    text(row, column)?
        .map(|value| value.parse().map_err(|_| DbError::Decode(column)))
        .transpose()
}

fn flag(row: &MySqlRow, column: &'static str) -> Result<Option<bool>> {
    Ok(number(row, column)?.map(|value| value != 0))
}

fn moment(row: &MySqlRow, column: &'static str) -> Result<Option<NaiveDateTime>> {
    text(row, column)?
        .map(|value| {
            NaiveDateTime::parse_from_str(&value, "%Y-%m-%d %H:%M:%S%.f")
                .map_err(|_| DbError::Decode(column))
        })
        .transpose()
}

/// A column read as text under its own name.
macro_rules! t {
    ($column:literal) => {
        concat!("CAST(", $column, " AS CHAR) AS ", $column)
    };
}
/// A `bit(1)` read as `0` or `1`.
macro_rules! b {
    ($column:literal) => {
        concat!("CAST(", $column, "+0 AS CHAR) AS ", $column)
    };
}

const LIVE_SIGNAL: &str = concat!(
    "SELECT ",
    t!("id"),
    ",",
    t!("strategy_id"),
    ",",
    t!("symbol"),
    ",",
    t!("side"),
    ",",
    t!("traded_qty"),
    ",",
    t!("entry_price"),
    ",",
    t!("actual_entry_price"),
    ",",
    t!("oco_order_list_id"),
    ",",
    b!("auto_traded"),
    ",",
    t!("filter_reason"),
    ",",
    t!("exit_time"),
    ",",
    t!("realized_pnl"),
    ",",
    t!("created_at"),
    " FROM bt_live_signal "
);

const ATTEMPT: &str = concat!(
    "SELECT ",
    t!("id"),
    ",",
    t!("live_signal_id"),
    ",",
    t!("side"),
    ",",
    t!("state"),
    ",",
    t!("strategy_contract"),
    ",",
    t!("provider"),
    ",",
    t!("provider_order_id"),
    ",",
    t!("fee_reconciliation_status"),
    ",",
    t!("provider_receipt_json"),
    ",",
    t!("average_price"),
    ",",
    t!("gross_fill_quantity"),
    ",",
    t!("net_fill_quantity"),
    ",",
    t!("gross_quote_amount"),
    ",",
    t!("signed_fee_amount"),
    ",",
    t!("fee_currency"),
    ",",
    t!("fee_usdt"),
    ",",
    t!("applied_fill_quantity"),
    ",",
    t!("applied_gross_quote_amount"),
    ",",
    t!("applied_fee_usdt"),
    ",",
    t!("created_at"),
    " FROM bt_spot_execution_attempt "
);

const AUDIT: &str = concat!(
    "SELECT ",
    t!("id"),
    ",",
    t!("strategy_id"),
    ",",
    t!("live_signal_id"),
    ",",
    t!("event_type"),
    ",",
    t!("reason"),
    ",",
    t!("bar_open_time"),
    ",",
    t!("event_time"),
    ",",
    t!("context_json"),
    " FROM bt_decision_audit "
);

const KLINE: &str = concat!(
    // The shared server may route scans to HeatWave; the Java queries opt out the same way.
    "SELECT /*+ SET_VAR(use_secondary_engine=OFF) */ ",
    t!("symbol"),
    ",",
    t!("interval_code"),
    ",",
    t!("source"),
    ",",
    t!("open_time"),
    ",",
    t!("close_time"),
    ",",
    t!("open_price"),
    ",",
    t!("high_price"),
    ",",
    t!("low_price"),
    ",",
    t!("close_price"),
    " FROM md_kline "
);

fn live_signal(row: &MySqlRow) -> Result<LiveSignal> {
    Ok(LiveSignal {
        id: number(row, "id")?.ok_or(DbError::Decode("id"))?,
        strategy_id: number(row, "strategy_id")?.ok_or(DbError::Decode("strategy_id"))?,
        symbol: required(row, "symbol")?,
        side: text(row, "side")?,
        traded_qty: dec(row, "traded_qty")?,
        entry_price: dec(row, "entry_price")?,
        actual_entry_price: dec(row, "actual_entry_price")?,
        oco_order_list_id: number(row, "oco_order_list_id")?,
        auto_traded: flag(row, "auto_traded")?,
        filter_reason: text(row, "filter_reason")?,
        exit_time: moment(row, "exit_time")?,
        realized_pnl: dec(row, "realized_pnl")?,
        created_at: moment(row, "created_at")?,
    })
}

fn attempt(row: &MySqlRow) -> Result<Attempt> {
    Ok(Attempt {
        id: number(row, "id")?.ok_or(DbError::Decode("id"))?,
        live_signal_id: number(row, "live_signal_id")?,
        side: required(row, "side")?,
        state: required(row, "state")?,
        strategy_contract: text(row, "strategy_contract")?,
        provider: text(row, "provider")?,
        provider_order_id: text(row, "provider_order_id")?,
        fee_reconciliation_status: text(row, "fee_reconciliation_status")?,
        provider_receipt_json: text(row, "provider_receipt_json")?,
        average_price: dec(row, "average_price")?,
        gross_fill_quantity: dec(row, "gross_fill_quantity")?,
        net_fill_quantity: dec(row, "net_fill_quantity")?,
        gross_quote_amount: dec(row, "gross_quote_amount")?,
        signed_fee_amount: dec(row, "signed_fee_amount")?,
        fee_currency: text(row, "fee_currency")?,
        fee_usdt: dec(row, "fee_usdt")?,
        applied_fill_quantity: dec(row, "applied_fill_quantity")?,
        applied_gross_quote_amount: dec(row, "applied_gross_quote_amount")?,
        applied_fee_usdt: dec(row, "applied_fee_usdt")?,
        created_at: moment(row, "created_at")?,
    })
}

fn audit(row: &MySqlRow) -> Result<Audit> {
    Ok(Audit {
        id: number(row, "id")?.ok_or(DbError::Decode("id"))?,
        strategy_id: number(row, "strategy_id")?,
        live_signal_id: number(row, "live_signal_id")?,
        event_type: required(row, "event_type")?,
        reason: text(row, "reason")?,
        bar_open_time: moment(row, "bar_open_time")?,
        event_time: moment(row, "event_time")?,
        context_json: text(row, "context_json")?,
    })
}

fn kline(row: &MySqlRow) -> Result<Kline> {
    let price = |column| dec(row, column)?.ok_or(DbError::Decode(column));
    Ok(Kline {
        symbol: required(row, "symbol")?,
        interval_code: required(row, "interval_code")?,
        source: required(row, "source")?,
        open_time: moment(row, "open_time")?,
        close_time: moment(row, "close_time")?,
        open: price("open_price")?,
        high: price("high_price")?,
        low: price("low_price")?,
        close: price("close_price")?,
    })
}

fn stamp(value: NaiveDateTime) -> String {
    value.format("%Y-%m-%d %H:%M:%S%.6f").to_string()
}

#[derive(Clone)]
pub struct Db {
    pool: MySqlPool,
}

impl Db {
    /// Connects lazily: the process can start and report itself down while the database is.
    pub fn connect(options: MySqlConnectOptions, connections: u32) -> Self {
        let pool = MySqlPoolOptions::new()
            .max_connections(connections)
            .acquire_timeout(Duration::from_secs(10))
            .after_connect(|connection, _| {
                Box::pin(async move {
                    connection
                        .execute("SET SESSION TRANSACTION READ ONLY")
                        .await?;
                    Ok(())
                })
            })
            .connect_lazy_with(options);
        Self { pool }
    }

    /// For the lanes' decision functions; every session on it is read-only.
    pub fn pool(&self) -> &MySqlPool {
        &self.pool
    }

    pub async fn ping(&self) -> Result<()> {
        sqlx::query("SELECT 1").execute(&self.pool).await?;
        Ok(())
    }

    async fn signals(&self, clause: &str, argument: Option<&str>) -> Result<Vec<LiveSignal>> {
        let sql = format!("{LIVE_SIGNAL}{clause} ORDER BY bt_live_signal.id");
        let mut query = sqlx::query(&sql);
        if let Some(value) = argument {
            query = query.bind(value);
        }
        query
            .fetch_all(&self.pool)
            .await?
            .iter()
            .map(live_signal)
            .collect()
    }

    pub async fn open_auto_traded(&self) -> Result<Vec<LiveSignal>> {
        self.signals("WHERE auto_traded = 1 AND exit_time IS NULL", None)
            .await
    }

    /// Open rows whose marker starts with `prefix`, compared literally.
    pub async fn open_with_marker(&self, prefix: &str) -> Result<Vec<LiveSignal>> {
        let pattern = format!(
            "{}%",
            prefix
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_")
        );
        self.signals(
            "WHERE exit_time IS NULL AND filter_reason LIKE ?",
            Some(&pattern),
        )
        .await
    }

    pub async fn closed_auto_traded(&self) -> Result<Vec<LiveSignal>> {
        self.signals("WHERE auto_traded = 1 AND exit_time IS NOT NULL", None)
            .await
    }

    pub async fn attempts(&self, live_signal_id: i64, side: &str) -> Result<Vec<Attempt>> {
        let sql =
            format!("{ATTEMPT}WHERE live_signal_id = ? AND side = ? ORDER BY attempt_sequence");
        sqlx::query(&sql)
            .bind(live_signal_id)
            .bind(side)
            .fetch_all(&self.pool)
            .await?
            .iter()
            .map(attempt)
            .collect()
    }

    pub async fn pending_fee_count(&self, contract: &str) -> Result<i64> {
        let row = sqlx::query(
            "SELECT COUNT(*) FROM bt_spot_execution_attempt \
             WHERE strategy_contract = ? AND fee_reconciliation_status = 'PENDING'",
        )
        .bind(contract)
        .fetch_one(&self.pool)
        .await?;
        Ok(row.try_get(0)?)
    }

    pub async fn oldest_pending_fee(&self, contract: &str) -> Result<Option<Attempt>> {
        let sql = format!(
            "{ATTEMPT}WHERE strategy_contract = ? AND fee_reconciliation_status = 'PENDING' \
             ORDER BY bt_spot_execution_attempt.created_at, bt_spot_execution_attempt.id LIMIT 1"
        );
        sqlx::query(&sql)
            .bind(contract)
            .fetch_optional(&self.pool)
            .await?
            .as_ref()
            .map(attempt)
            .transpose()
    }

    /// Whether any order is still unresolved at the exchange.
    pub async fn any_attempt_in_flight(&self) -> Result<bool> {
        let row = sqlx::query(
            "SELECT EXISTS(SELECT 1 FROM bt_spot_execution_attempt WHERE state IN \
             ('RESERVED','SUBMITTING','SUBMISSION_UNKNOWN','PROVIDER_ACCEPTED'))",
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(row.try_get::<i64, _>(0)? != 0)
    }

    pub async fn audits_of_type(&self, event_type: &str, strategy_id: i64) -> Result<Vec<Audit>> {
        let sql = format!(
            "{AUDIT}WHERE event_type = ? AND strategy_id = ? ORDER BY bt_decision_audit.id"
        );
        sqlx::query(&sql)
            .bind(event_type)
            .bind(strategy_id)
            .fetch_all(&self.pool)
            .await?
            .iter()
            .map(audit)
            .collect()
    }

    pub async fn latest_audit(
        &self,
        strategy_id: i64,
        symbol: &str,
        event_type: &str,
    ) -> Result<Option<Audit>> {
        let sql = format!(
            "{AUDIT}WHERE strategy_id = ? AND symbol = ? AND event_type = ? \
             ORDER BY bt_decision_audit.event_time DESC, bt_decision_audit.id DESC LIMIT 1"
        );
        sqlx::query(&sql)
            .bind(strategy_id)
            .bind(symbol)
            .bind(event_type)
            .fetch_optional(&self.pool)
            .await?
            .as_ref()
            .map(audit)
            .transpose()
    }

    /// Newest first, as the Java window query returns them.
    pub async fn audit_window(
        &self,
        since: NaiveDateTime,
        until: NaiveDateTime,
        symbol: &str,
        event_type: &str,
        limit: u32,
    ) -> Result<Vec<Audit>> {
        let sql = format!(
            "{AUDIT}WHERE event_time >= ? AND event_time <= ? AND symbol = ? AND event_type = ? \
             ORDER BY bt_decision_audit.event_time DESC LIMIT ?"
        );
        sqlx::query(&sql)
            .bind(stamp(since))
            .bind(stamp(until))
            .bind(symbol)
            .bind(event_type)
            .bind(limit)
            .fetch_all(&self.pool)
            .await?
            .iter()
            .map(audit)
            .collect()
    }

    pub async fn latest_evidence(
        &self,
        policy_mode: &str,
        symbol: &str,
        interval: &str,
    ) -> Result<Option<Evidence>> {
        let sql = concat!(
            "SELECT ",
            t!("id"),
            ",",
            t!("evidence_time"),
            ",",
            t!("selected_action"),
            ",",
            t!("terminal_blocker"),
            ",",
            t!("reason"),
            ",",
            b!("order_sent"),
            ",",
            t!("features_snapshot_json"),
            " FROM bt_runtime_decision_evidence \
             WHERE policy_mode = ? AND symbol = ? AND interval_code = ? \
             ORDER BY bt_runtime_decision_evidence.id DESC LIMIT 1"
        );
        sqlx::query(sql)
            .bind(policy_mode)
            .bind(symbol)
            .bind(interval)
            .fetch_optional(&self.pool)
            .await?
            .map(|row| {
                Ok(Evidence {
                    id: number(&row, "id")?.ok_or(DbError::Decode("id"))?,
                    evidence_time: moment(&row, "evidence_time")?,
                    selected_action: text(&row, "selected_action")?,
                    terminal_blocker: text(&row, "terminal_blocker")?,
                    reason: text(&row, "reason")?,
                    order_sent: flag(&row, "order_sent")?,
                    features_snapshot_json: text(&row, "features_snapshot_json")?,
                })
            })
            .transpose()
    }

    pub async fn latest_closed_kline(
        &self,
        symbol: &str,
        interval: &str,
        source: &str,
        now: NaiveDateTime,
    ) -> Result<Option<Kline>> {
        let sql = format!(
            "{KLINE}WHERE symbol = ? AND interval_code = ? AND source = ? AND close_time <= ? \
             ORDER BY md_kline.open_time DESC LIMIT 1"
        );
        sqlx::query(&sql)
            .bind(symbol)
            .bind(interval)
            .bind(source)
            .bind(stamp(now))
            .fetch_optional(&self.pool)
            .await?
            .as_ref()
            .map(kline)
            .transpose()
    }

    /// Both ends inclusive, oldest first.
    pub async fn klines_between(
        &self,
        symbol: &str,
        interval: &str,
        source: &str,
        from: NaiveDateTime,
        to: NaiveDateTime,
    ) -> Result<Vec<Kline>> {
        let sql = format!(
            "{KLINE}WHERE symbol = ? AND interval_code = ? AND source = ? \
             AND open_time BETWEEN ? AND ? ORDER BY md_kline.open_time"
        );
        sqlx::query(&sql)
            .bind(symbol)
            .bind(interval)
            .bind(source)
            .bind(stamp(from))
            .bind(stamp(to))
            .fetch_all(&self.pool)
            .await?
            .iter()
            .map(kline)
            .collect()
    }

    pub async fn strategies(&self) -> Result<Vec<Strategy>> {
        let sql = concat!(
            "SELECT ",
            t!("id"),
            ",",
            t!("name"),
            ",",
            b!("enabled"),
            ",",
            t!("strategy_type"),
            ",",
            t!("symbols"),
            ",",
            t!("kline_source"),
            " FROM bt_strategy ORDER BY bt_strategy.id"
        );
        sqlx::query(sql)
            .fetch_all(&self.pool)
            .await?
            .iter()
            .map(|row| {
                Ok(Strategy {
                    id: number(row, "id")?.ok_or(DbError::Decode("id"))?,
                    name: text(row, "name")?,
                    enabled: flag(row, "enabled")?,
                    strategy_type: text(row, "strategy_type")?,
                    symbols: text(row, "symbols")?,
                    kline_source: text(row, "kline_source")?,
                })
            })
            .collect()
    }
}

/// Java `LocalDateTime#toString`, including fractions when the column carries them.
pub fn java_local(value: NaiveDateTime) -> String {
    let nanos = value.and_utc().timestamp_subsec_nanos();
    if nanos == 0 {
        return time::java_local(value);
    }
    let base = value.format("%Y-%m-%dT%H:%M:%S").to_string();
    let (digits, value) = if nanos.is_multiple_of(1_000_000) {
        (3, nanos / 1_000_000)
    } else if nanos.is_multiple_of(1_000) {
        (6, nanos / 1_000)
    } else {
        (9, nanos)
    };
    format!("{base}.{value:0digits$}")
}
