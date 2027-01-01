//! Database error types for `w2g-db`.

use std::sync::{Mutex, MutexGuard};

/// Errors produced by opening, schema-gating, or querying the SQLite state database.
#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("{0}")]
    SchemaVersion(String),
    #[error("State database not found: {0}")]
    NotFound(String),
    #[error("{0}")]
    RecordNotFound(String),
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("Corrupt database state: {0}")]
    Corrupt(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Database handle lock poisoned")]
    LockPoisoned,
    #[error("{0}")]
    InvalidInput(String),
    #[error("{0}")]
    Runtime(String),
}

pub(crate) fn lock_db_mutex<T>(mutex: &Mutex<T>) -> Result<MutexGuard<'_, T>, DbError> {
    mutex.lock().map_err(|_poisoned| DbError::LockPoisoned)
}
