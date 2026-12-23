//! The writable connection pool. Reports use the read-only pool in `agora-adapters`;
//! only the order lanes take this one.

use agora_adapters::db::{self, DbError};
use chrono::NaiveDateTime;
use sqlx::mysql::MySqlPoolOptions;
use sqlx::MySqlPool;

#[derive(Clone)]
pub struct Store {
    pool: MySqlPool,
}

impl Store {
    /// Same URL forms as the Java datasource; sessions run in UTC.
    pub fn connect(
        url: &str,
        user: &str,
        password: &str,
        connections: u32,
    ) -> Result<Self, DbError> {
        let options = db::options(url, user, password)?;
        Ok(Store {
            pool: MySqlPoolOptions::new()
                .max_connections(connections)
                .connect_lazy_with(options),
        })
    }

    pub fn pool(&self) -> &MySqlPool {
        &self.pool
    }
}

/// Text MySQL accepts for a `datetime(6)` column.
pub fn stamp(value: NaiveDateTime) -> String {
    value.format("%Y-%m-%d %H:%M:%S%.6f").to_string()
}
