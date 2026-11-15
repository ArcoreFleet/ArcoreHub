//! Persistent job journal. Every state change is a conditional update
//! (`WHERE state = <expected>`), so concurrent actors cannot apply an illegal or
//! stale transition.

use crate::model::{JobRecord, JobState};
use rusqlite::{Connection, OptionalExtension, Row, params};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum JournalError {
    #[error("journal sql error: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("journal lock poisoned")]
    Poisoned,
    #[error("illegal transition {from} -> {to}")]
    IllegalTransition { from: JobState, to: JobState },
    #[error("corrupt job record: {0}")]
    Corrupt(String),
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or_default()
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS jobs (
    id              TEXT PRIMARY KEY,
    app_id          TEXT NOT NULL,
    job_type        TEXT NOT NULL,
    params          TEXT NOT NULL,
    idempotency_key TEXT,
    state           TEXT NOT NULL,
    attempt         INTEGER NOT NULL DEFAULT 0,
    progress        REAL NOT NULL DEFAULT 0,
    message         TEXT,
    result          TEXT,
    error           TEXT,
    checkpoint      TEXT,
    created_at      INTEGER NOT NULL,
    updated_at      INTEGER NOT NULL,
    UNIQUE (app_id, idempotency_key)
);
CREATE INDEX IF NOT EXISTS jobs_by_state ON jobs(state, created_at);
CREATE INDEX IF NOT EXISTS jobs_by_app ON jobs(app_id, created_at);
PRAGMA user_version = 1;
";

const COLUMNS: &str = "id, app_id, job_type, params, idempotency_key, state, attempt, progress, message, result, error, checkpoint, created_at, updated_at";

pub struct Journal {
    conn: Mutex<Connection>,
}

fn json_col(row: &Row<'_>, idx: usize) -> rusqlite::Result<Option<serde_json::Value>> {
    let raw: Option<String> = row.get(idx)?;
    Ok(raw.and_then(|s| serde_json::from_str(&s).ok()))
}

fn record(row: &Row<'_>) -> rusqlite::Result<JobRecord> {
    let state: String = row.get(5)?;
    Ok(JobRecord {
        id: row.get(0)?,
        app_id: row.get(1)?,
        job_type: row.get(2)?,
        params: json_col(row, 3)?.unwrap_or(serde_json::Value::Null),
        idempotency_key: row.get(4)?,
        state: JobState::parse(&state).ok_or_else(|| {
            rusqlite::Error::FromSqlConversionFailure(
                5,
                rusqlite::types::Type::Text,
                format!("unknown state {state}").into(),
            )
        })?,
        attempt: row.get(6)?,
        progress: row.get(7)?,
        message: row.get(8)?,
        result: json_col(row, 9)?,
        error: row.get(10)?,
        checkpoint: json_col(row, 11)?,
        created_at: row.get(12)?,
        updated_at: row.get(13)?,
    })
}

/// Fields written alongside a state transition.
#[derive(Debug, Default, Clone)]
pub struct TransitionFields {
    pub message: Option<String>,
    pub result: Option<serde_json::Value>,
    pub error: Option<String>,
    pub increment_attempt: bool,
    pub progress: Option<f64>,
}

impl Journal {
    pub fn open(conn: Connection) -> Result<Self, JournalError> {
        conn.execute_batch(SCHEMA)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn with<T>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T, JournalError>,
    ) -> Result<T, JournalError> {
        let conn = self.conn.lock().map_err(|_| JournalError::Poisoned)?;
        f(&conn)
    }

    pub fn insert(&self, rec: &JobRecord) -> Result<(), JournalError> {
        self.with(|c| {
            c.execute(
                &format!("INSERT INTO jobs ({COLUMNS}) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)"),
                params![
                    rec.id,
                    rec.app_id,
                    rec.job_type,
                    rec.params.to_string(),
                    rec.idempotency_key,
                    rec.state.as_str(),
                    rec.attempt,
                    rec.progress,
                    rec.message,
                    rec.result.as_ref().map(ToString::to_string),
                    rec.error,
                    rec.checkpoint.as_ref().map(ToString::to_string),
                    rec.created_at,
                    rec.updated_at,
                ],
            )?;
            Ok(())
        })
    }

    pub fn get(&self, id: &str) -> Result<Option<JobRecord>, JournalError> {
        self.with(|c| {
            Ok(c.query_row(
                &format!("SELECT {COLUMNS} FROM jobs WHERE id = ?1"),
                [id],
                record,
            )
            .optional()?)
        })
    }

    pub fn find_idempotent(
        &self,
        app_id: &str,
        key: &str,
    ) -> Result<Option<JobRecord>, JournalError> {
        self.with(|c| {
            Ok(c.query_row(
                &format!("SELECT {COLUMNS} FROM jobs WHERE app_id = ?1 AND idempotency_key = ?2"),
                params![app_id, key],
                record,
            )
            .optional()?)
        })
    }

    /// Most recent jobs for one app, newest first.
    pub fn list_for_app(&self, app_id: &str, limit: u32) -> Result<Vec<JobRecord>, JournalError> {
        self.with(|c| {
            let mut stmt = c.prepare(&format!(
                "SELECT {COLUMNS} FROM jobs WHERE app_id = ?1 ORDER BY created_at DESC, rowid DESC LIMIT ?2"
            ))?;
            let rows = stmt.query_map(params![app_id, limit], record)?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
    }

    pub fn list_in_state(&self, state: JobState) -> Result<Vec<JobRecord>, JournalError> {
        self.with(|c| {
            let mut stmt = c.prepare(&format!(
                "SELECT {COLUMNS} FROM jobs WHERE state = ?1 ORDER BY created_at, rowid"
            ))?;
            let rows = stmt.query_map([state.as_str()], record)?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
    }

    pub fn count_active(&self) -> Result<usize, JournalError> {
        self.with(|c| {
            let n: i64 = c.query_row(
                "SELECT count(*) FROM jobs WHERE state IN ('queued', 'running')",
                [],
                |r| r.get(0),
            )?;
            Ok(usize::try_from(n).unwrap_or(usize::MAX))
        })
    }

    /// Queued or running jobs of one app.
    pub fn count_active_for(&self, app_id: &str) -> Result<usize, JournalError> {
        self.with(|c| {
            let n: i64 = c.query_row(
                "SELECT count(*) FROM jobs WHERE app_id = ?1 AND state IN ('queued', 'running')",
                [app_id],
                |r| r.get(0),
            )?;
            Ok(usize::try_from(n).unwrap_or(usize::MAX))
        })
    }

    /// Apply `from -> to` only if the job is still in `from`. Returns whether it applied.
    pub fn transition(
        &self,
        id: &str,
        from: JobState,
        to: JobState,
        fields: TransitionFields,
    ) -> Result<bool, JournalError> {
        if !from.can_transition_to(to) {
            return Err(JournalError::IllegalTransition { from, to });
        }
        self.with(|c| {
            let n = c.execute(
                "UPDATE jobs SET
                    state = ?3,
                    message = COALESCE(?4, message),
                    result = COALESCE(?5, result),
                    error = ?6,
                    attempt = attempt + ?7,
                    progress = COALESCE(?8, progress),
                    updated_at = ?9
                 WHERE id = ?1 AND state = ?2",
                params![
                    id,
                    from.as_str(),
                    to.as_str(),
                    fields.message,
                    fields.result.as_ref().map(ToString::to_string),
                    fields.error,
                    i64::from(fields.increment_attempt),
                    fields.progress,
                    now_ms(),
                ],
            )?;
            Ok(n == 1)
        })
    }

    /// Progress and checkpoints are written only while the job is running.
    pub fn report(
        &self,
        id: &str,
        progress: Option<f64>,
        message: Option<&str>,
        checkpoint: Option<&serde_json::Value>,
    ) -> Result<bool, JournalError> {
        self.with(|c| {
            let n = c.execute(
                "UPDATE jobs SET
                    progress = COALESCE(?2, progress),
                    message = COALESCE(?3, message),
                    checkpoint = COALESCE(?4, checkpoint),
                    updated_at = ?5
                 WHERE id = ?1 AND state = 'running'",
                params![
                    id,
                    progress.map(|p| p.clamp(0.0, 1.0)),
                    message,
                    checkpoint.map(ToString::to_string),
                    now_ms()
                ],
            )?;
            Ok(n == 1)
        })
    }
}
