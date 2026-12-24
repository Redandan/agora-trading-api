//! The local SQLite record of every notice and what happened to it.

use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use chrono::{DateTime, Duration, Utc};
use rusqlite::{params, Connection, OptionalExtension, Row};

use crate::{Kind, Notice};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Queued,
    Sending,
    Retrying,
    Sent,
    Suppressed,
    Failed,
    Unknown,
}

impl Status {
    const ALL: [Status; 7] = [
        Status::Queued,
        Status::Sending,
        Status::Retrying,
        Status::Sent,
        Status::Suppressed,
        Status::Failed,
        Status::Unknown,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Status::Queued => "QUEUED",
            Status::Sending => "SENDING",
            Status::Retrying => "RETRYING",
            Status::Sent => "SENT",
            Status::Suppressed => "SUPPRESSED",
            Status::Failed => "FAILED",
            Status::Unknown => "UNKNOWN",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Record {
    pub id: i64,
    pub kind: Kind,
    pub dedupe_key: String,
    pub text: String,
    pub status: Status,
    /// Why it was suppressed, or the last error.
    pub detail: Option<String>,
    pub message_id: Option<i64>,
    pub attempts: u32,
    pub possibly_duplicate: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub expires_at: Option<DateTime<Utc>>,
    pub payload: Option<String>,
}

const COLUMNS: &str = "id, kind, dedupe_key, text, status, detail, message_id, attempts, \
                       possibly_duplicate, created_at, updated_at, expires_at, payload";

pub struct Outbox {
    connection: Mutex<Connection>,
}

fn time(millis: i64) -> DateTime<Utc> {
    DateTime::from_timestamp_millis(millis).unwrap_or_default()
}

fn record(row: &Row<'_>) -> rusqlite::Result<Record> {
    let kind: String = row.get(1)?;
    let status: String = row.get(4)?;
    Ok(Record {
        id: row.get(0)?,
        kind: Kind::parse(&kind).ok_or(rusqlite::Error::InvalidQuery)?,
        dedupe_key: row.get(2)?,
        text: row.get(3)?,
        status: Status::ALL
            .into_iter()
            .find(|s| s.name() == status)
            .ok_or(rusqlite::Error::InvalidQuery)?,
        detail: row.get(5)?,
        message_id: row.get(6)?,
        attempts: row.get(7)?,
        possibly_duplicate: row.get(8)?,
        created_at: time(row.get(9)?),
        updated_at: time(row.get(10)?),
        expires_at: row.get::<_, Option<i64>>(11)?.map(time),
        payload: row.get(12)?,
    })
}

fn failed(error: rusqlite::Error) -> String {
    format!("notification outbox: {error}")
}

impl Outbox {
    pub fn open(path: &Path) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("notification outbox: {e}"))?;
        }
        Self::prepare(Connection::open(path).map_err(failed)?)
    }

    pub fn in_memory() -> Result<Self, String> {
        Self::prepare(Connection::open_in_memory().map_err(failed)?)
    }

    fn prepare(connection: Connection) -> Result<Self, String> {
        connection
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS notice (
                   id INTEGER PRIMARY KEY AUTOINCREMENT,
                   kind TEXT NOT NULL,
                   dedupe_key TEXT NOT NULL,
                   group_name TEXT,
                   text TEXT NOT NULL,
                   status TEXT NOT NULL,
                   detail TEXT,
                   message_id INTEGER,
                   attempts INTEGER NOT NULL DEFAULT 0,
                   possibly_duplicate INTEGER NOT NULL DEFAULT 0,
                   created_at INTEGER NOT NULL,
                   updated_at INTEGER NOT NULL,
                   next_at INTEGER NOT NULL,
                   expires_at INTEGER,
                   payload TEXT
                 );
                 CREATE INDEX IF NOT EXISTS notice_key ON notice(dedupe_key);
                 CREATE INDEX IF NOT EXISTS notice_status ON notice(status, next_at);",
            )
            .map_err(failed)?;
        Ok(Outbox {
            connection: Mutex::new(connection),
        })
    }

    fn connection(&self) -> MutexGuard<'_, Connection> {
        // A panic while holding the lock cannot leave SQLite half written.
        self.connection
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn select(&self, clause: &str, values: &[&dyn rusqlite::ToSql]) -> Result<Vec<Record>, String> {
        let connection = self.connection();
        let mut statement = connection
            .prepare(&format!("SELECT {COLUMNS} FROM notice {clause}"))
            .map_err(failed)?;
        let rows = statement.query_map(values, record).map_err(failed)?;
        rows.collect::<Result<_, _>>().map_err(failed)
    }

    fn execute(&self, sql: &str, values: &[&dyn rusqlite::ToSql]) -> Result<(), String> {
        self.connection().execute(sql, values).map_err(failed)?;
        Ok(())
    }

    pub(crate) fn insert(
        &self,
        notice: &Notice,
        status: Status,
        detail: Option<&str>,
    ) -> Result<Record, String> {
        let created = notice.created_at.timestamp_millis();
        let id = {
            let connection = self.connection();
            connection
                .execute(
                    "INSERT INTO notice (kind, dedupe_key, group_name, text, status, detail,
                       created_at, updated_at, next_at, expires_at, payload)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7, ?7, ?8, ?9)",
                    params![
                        notice.kind.name(),
                        notice.dedupe_key,
                        notice.group,
                        notice.text,
                        status.name(),
                        detail,
                        created,
                        notice.expires_at.map(|t| t.timestamp_millis()),
                        notice.payload,
                    ],
                )
                .map_err(failed)?;
            connection.last_insert_rowid()
        };
        self.get(id)
    }

    pub fn get(&self, id: i64) -> Result<Record, String> {
        self.select("WHERE id = ?1", params![id])?
            .pop()
            .ok_or_else(|| "notification outbox: row is missing".to_string())
    }

    /// The newest row of one event.
    pub fn latest(&self, key: &str) -> Result<Option<Record>, String> {
        Ok(self
            .select(
                "WHERE dedupe_key = ?1 ORDER BY id DESC LIMIT 1",
                params![key],
            )?
            .pop())
    }

    /// The newest notice of a group that did, or may have, reached the reader.
    pub fn last_delivered(&self, group: &str) -> Result<Option<Record>, String> {
        Ok(self
            .select(
                "WHERE group_name = ?1 AND status IN ('SENT', 'UNKNOWN') ORDER BY id DESC LIMIT 1",
                params![group],
            )?
            .pop())
    }

    pub fn all(&self) -> Result<Vec<Record>, String> {
        self.select("ORDER BY id", &[])
    }

    pub(crate) fn in_status(&self, status: &str) -> Result<Vec<Record>, String> {
        self.select("WHERE status = ?1 ORDER BY id", params![status])
    }

    pub(crate) fn due(&self, now: DateTime<Utc>) -> Result<Option<Record>, String> {
        Ok(self
            .select(
                "WHERE status IN ('QUEUED', 'RETRYING') AND next_at <= ?1
                 ORDER BY kind IN ('DRA_STATE_RESTORE_FAILED', 'DRA_ORDER_UNRESOLVED',
                                   'TRADE_ALERT', 'EXECUTION_LOCK_LOST') DESC, id LIMIT 1",
                params![now.timestamp_millis()],
            )?
            .pop())
    }

    pub(crate) fn supersede(&self, group: &str, now: DateTime<Utc>) -> Result<(), String> {
        self.execute(
            "UPDATE notice SET status = 'SUPPRESSED', detail = 'SUPERSEDED', updated_at = ?2
             WHERE group_name = ?1 AND status IN ('QUEUED', 'RETRYING')",
            params![group, now.timestamp_millis()],
        )
    }

    pub(crate) fn sending(&self, id: i64, now: DateTime<Utc>) -> Result<(), String> {
        self.execute(
            "UPDATE notice SET status = 'SENDING', attempts = attempts + 1, updated_at = ?2
             WHERE id = ?1",
            params![id, now.timestamp_millis()],
        )
    }

    pub(crate) fn finish(
        &self,
        id: i64,
        status: Status,
        detail: Option<&str>,
        message_id: Option<i64>,
        now: DateTime<Utc>,
    ) -> Result<(), String> {
        self.execute(
            "UPDATE notice SET status = ?2, detail = ?3, message_id = ?4, updated_at = ?5
             WHERE id = ?1",
            params![
                id,
                status.name(),
                detail,
                message_id,
                now.timestamp_millis()
            ],
        )
    }

    pub(crate) fn retry(
        &self,
        id: i64,
        error: &str,
        next: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> Result<(), String> {
        self.execute(
            "UPDATE notice SET status = 'RETRYING', detail = ?2, next_at = ?3, updated_at = ?4
             WHERE id = ?1",
            params![id, error, next.timestamp_millis(), now.timestamp_millis()],
        )
    }

    pub(crate) fn retry_as_duplicate(
        &self,
        id: i64,
        error: &str,
        next: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> Result<(), String> {
        self.execute(
            "UPDATE notice SET possibly_duplicate = 1 WHERE id = ?1",
            params![id],
        )?;
        self.retry(id, error, next, now)
    }

    /// How many notices ended in each status since `from`.
    pub fn counts(&self, from: DateTime<Utc>) -> Result<Vec<(String, i64)>, String> {
        let connection = self.connection();
        let mut statement = connection
            .prepare(
                "SELECT status, COUNT(*) FROM notice WHERE updated_at >= ?1
                 GROUP BY status ORDER BY status",
            )
            .map_err(failed)?;
        let rows = statement
            .query_map(params![from.timestamp_millis()], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .map_err(failed)?;
        rows.collect::<Result<_, _>>().map_err(failed)
    }

    pub fn recent_failures(&self, limit: u32) -> Result<Vec<Record>, String> {
        self.select(
            "WHERE status IN ('FAILED', 'UNKNOWN', 'RETRYING') ORDER BY updated_at DESC, id DESC
             LIMIT ?1",
            params![limit],
        )
    }

    pub(crate) fn last_delivery_ok(&self) -> Result<bool, String> {
        let latest: Option<String> = self
            .connection()
            .query_row(
                "SELECT status FROM notice WHERE status IN ('SENT', 'FAILED', 'UNKNOWN', 'RETRYING')
                   AND attempts > 0 ORDER BY updated_at DESC, id DESC LIMIT 1",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(failed)?;
        Ok(latest.is_none_or(|status| status == "SENT"))
    }

    /// Forgets finished rows older than the retention period.
    pub fn prune(&self, now: DateTime<Utc>, keep: Duration) -> Result<(), String> {
        self.execute(
            "DELETE FROM notice WHERE updated_at < ?1
             AND status NOT IN ('QUEUED', 'SENDING', 'RETRYING')",
            params![(now - keep).timestamp_millis()],
        )
    }
}
