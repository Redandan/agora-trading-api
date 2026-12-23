use agora_adapters::db::DbError;
use agora_core::execution::Invalid;
use agora_trade::BrokerError;

/// The exception Java would raise. `class` is its simple name, which maintenance stores
/// in `last_reconciliation_error`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaneError {
    pub class: &'static str,
    pub message: String,
}

impl LaneError {
    pub(crate) fn state(message: impl Into<String>) -> Self {
        LaneError {
            class: "IllegalStateException",
            message: message.into(),
        }
    }

    pub(crate) fn argument(message: impl Into<String>) -> Self {
        LaneError {
            class: "IllegalArgumentException",
            message: message.into(),
        }
    }
}

impl std::fmt::Display for LaneError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.class, self.message)
    }
}

impl std::error::Error for LaneError {}

impl From<sqlx::Error> for LaneError {
    fn from(error: sqlx::Error) -> Self {
        let duplicate = error
            .as_database_error()
            .is_some_and(|e| e.is_unique_violation() || e.is_foreign_key_violation());
        LaneError {
            class: if duplicate {
                "DataIntegrityViolationException"
            } else {
                "DataAccessException"
            },
            message: error.to_string(),
        }
    }
}

impl From<DbError> for LaneError {
    fn from(error: DbError) -> Self {
        LaneError {
            class: "DataAccessException",
            message: error.to_string(),
        }
    }
}

impl From<Invalid> for LaneError {
    fn from(error: Invalid) -> Self {
        LaneError::argument(error.0)
    }
}

impl From<BrokerError> for LaneError {
    fn from(error: BrokerError) -> Self {
        // Java throws IllegalStateException for an unusable receipt and RuntimeException
        // for transport and API failures.
        let receipt =
            error.0.starts_with("OKX order lookup") || error.0.starts_with("OKX protected sell");
        LaneError {
            class: if receipt {
                "IllegalStateException"
            } else {
                "RuntimeException"
            },
            message: error.0,
        }
    }
}
