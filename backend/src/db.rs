use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Serialize, de::DeserializeOwned};

/// Times are stored as epoch timestamps; columns hold serialized text.
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS kv (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS admin_sessions (token_hash TEXT PRIMARY KEY, expires_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS schedules (
    id INTEGER PRIMARY KEY,
    key TEXT NOT NULL UNIQUE,
    name TEXT NOT NULL,
    task_type TEXT NOT NULL,
    module TEXT NOT NULL,
    params TEXT NOT NULL,
    trigger TEXT NOT NULL,
    version INTEGER NOT NULL DEFAULT 1,
    status TEXT NOT NULL,
    next_run_at INTEGER,
    last_result_status TEXT,
    last_result_summary TEXT,
    blocking_reason TEXT,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS schedules_due ON schedules (status, next_run_at);
CREATE TABLE IF NOT EXISTS executions (
    id INTEGER PRIMARY KEY,
    schedule_id INTEGER NOT NULL REFERENCES schedules (id) ON DELETE CASCADE,
    schedule_version INTEGER NOT NULL,
    task_type TEXT NOT NULL,
    module TEXT NOT NULL,
    status TEXT NOT NULL,
    stage TEXT NOT NULL DEFAULT '',
    data TEXT NOT NULL DEFAULT '{}',
    retry_count INTEGER NOT NULL DEFAULT 0,
    scheduled_for INTEGER NOT NULL,
    deadline_at INTEGER,
    started_at INTEGER,
    finished_at INTEGER,
    retry_at INTEGER,
    wait_reason TEXT,
    result_summary TEXT,
    error_message TEXT
);
CREATE INDEX IF NOT EXISTS executions_due ON executions (status, retry_at);
CREATE INDEX IF NOT EXISTS executions_schedule ON executions (schedule_id);
CREATE TABLE IF NOT EXISTS notifications (
    id INTEGER PRIMARY KEY,
    key TEXT NOT NULL UNIQUE,
    event_type TEXT NOT NULL,
    module TEXT NOT NULL,
    execution_id INTEGER,
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    status TEXT NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    send_at INTEGER,
    expires_at INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    last_attempt_at INTEGER,
    last_error TEXT
);
CREATE INDEX IF NOT EXISTS notifications_due ON notifications (status, send_at);
CREATE TABLE IF NOT EXISTS notification_rules (
    id INTEGER PRIMARY KEY,
    event_type TEXT NOT NULL,
    module TEXT NOT NULL,
    enabled INTEGER NOT NULL,
    advance INTEGER NOT NULL,
    UNIQUE (event_type, module)
);
";

pub struct Db(Mutex<Connection>);

impl Db {
    pub fn open(path: &Path) -> rusqlite::Result<Self> {
        let conn = Connection::open(path)?;
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON; PRAGMA busy_timeout=5000;")?;
        conn.execute_batch(SCHEMA)?;
        Ok(Self(Mutex::new(conn)))
    }

    /// One shared connection; callers must not hold the guard across `.await`.
    pub fn conn(&self) -> MutexGuard<'_, Connection> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn get<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
        get(&self.conn(), key)
    }

    pub fn put<T: Serialize>(&self, key: &str, value: &T) -> rusqlite::Result<()> {
        put(&self.conn(), key, value)
    }

    pub fn delete(&self, key: &str) -> rusqlite::Result<()> {
        delete(&self.conn(), key)
    }
}

pub fn get<T: DeserializeOwned>(c: &Connection, key: &str) -> Option<T> {
    let raw: Option<String> =
        c.query_row("SELECT value FROM kv WHERE key = ?", [key], |r| r.get(0)).optional().unwrap_or_else(|e| {
            tracing::error!("kv read {key}: {e}");
            None
        });
    serde_json::from_str(&raw?).inspect_err(|e| tracing::warn!("kv decode {key}: {e}")).ok()
}

pub fn put<T: Serialize>(c: &Connection, key: &str, value: &T) -> rusqlite::Result<()> {
    let json = serde_json::to_string(value).expect("serializable value");
    c.execute(
        "INSERT INTO kv (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value = ?2",
        params![key, json],
    )?;
    Ok(())
}

pub fn delete(c: &Connection, key: &str) -> rusqlite::Result<()> {
    c.execute("DELETE FROM kv WHERE key = ?", [key])?;
    Ok(())
}
