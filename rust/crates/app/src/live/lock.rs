//! One trading process per database: a MySQL advisory lock on a connection of its own.
//! It cannot stop the Java service, which does not take it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use sqlx::mysql::{MySqlConnectOptions, MySqlConnection};
use sqlx::Connection as _;
use tokio::sync::Mutex;

const TIMEOUT: Duration = Duration::from_secs(10);
/// Lock names are server wide, so the database is part of it.
const NAME: &str = "CONCAT('agora-exec:', LEFT(DATABASE(), 50))";

pub struct ExecutionLock {
    options: MySqlConnectOptions,
    /// `None` once the lock is lost; dropping the connection releases it.
    connection: Mutex<Option<MySqlConnection>>,
    held: AtomicBool,
}

async fn number(connection: &mut MySqlConnection, sql: &str) -> Result<i64, String> {
    let query = sqlx::query_scalar::<_, Option<i64>>(sql).fetch_one(connection);
    tokio::time::timeout(TIMEOUT, query)
        .await
        .map_err(|_| "timed out".to_string())?
        .map(Option::unwrap_or_default)
        .map_err(|error| error.to_string())
}

/// `Ok(None)` when another session holds the lock.
async fn take(options: &MySqlConnectOptions) -> Result<Option<MySqlConnection>, String> {
    let mut connection = tokio::time::timeout(TIMEOUT, MySqlConnection::connect_with(options))
        .await
        .map_err(|_| "timed out".to_string())?
        .map_err(|error| error.to_string())?;
    let sql = format!("SELECT CAST(GET_LOCK({NAME}, 0) AS SIGNED)");
    Ok((number(&mut connection, &sql).await? == 1).then_some(connection))
}

impl ExecutionLock {
    pub async fn acquire(options: MySqlConnectOptions) -> Result<Self, String> {
        let connection = take(&options)
            .await
            .map_err(|error| format!("execution lock unavailable: {error}"))?
            .ok_or("another process holds the execution lock")?;
        Ok(ExecutionLock {
            options,
            connection: Mutex::new(Some(connection)),
            held: AtomicBool::new(true),
        })
    }

    /// The last answer, without asking the server.
    pub fn is_held(&self) -> bool {
        self.held.load(Ordering::SeqCst)
    }

    /// Asks the server now. Any doubt counts as lost.
    pub async fn held(&self) -> bool {
        let mut slot = self.connection.lock().await;
        let Some(connection) = slot.as_mut() else {
            return false;
        };
        let sql = format!("SELECT CAST(IS_USED_LOCK({NAME}) = CONNECTION_ID() AS SIGNED)");
        match number(connection, &sql).await {
            Ok(1) => return true,
            Ok(_) => tracing::error!("[Execution] advisory lock no longer held"),
            Err(error) => tracing::error!("[Execution] advisory lock check failed: {error}"),
        }
        self.held.store(false, Ordering::SeqCst);
        *slot = None;
        false
    }

    /// Takes the lock again after a loss, if nobody else has it.
    pub async fn regain(&self) -> bool {
        let mut slot = self.connection.lock().await;
        if slot.is_none() {
            match take(&self.options).await {
                Ok(connection) => *slot = connection,
                Err(error) => tracing::warn!("[Execution] advisory lock unavailable: {error}"),
            }
        }
        self.held.store(slot.is_some(), Ordering::SeqCst);
        slot.is_some()
    }

    pub async fn release(&self) {
        let connection = self.connection.lock().await.take();
        self.held.store(false, Ordering::SeqCst);
        if let Some(connection) = connection {
            let _ = tokio::time::timeout(TIMEOUT, connection.close()).await;
        }
    }
}
