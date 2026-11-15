//! Per-app encrypted storage (STO-01 to STO-04).
//!
//! The runtime is the only owner of these databases. Each app gets its own SQLCipher
//! database and its own random 256-bit key; the key is sealed with a [`KeyProtector`]
//! (DPAPI in production) and never leaves the runtime.
//!
//! Spoke-facing connections are hardened:
//! - `ATTACH` is impossible (`SQLITE_LIMIT_ATTACHED = 0`) and also denied by the
//!   authorizer, so a spoke can never reach another database file.
//! - Extension loading stays disabled (rusqlite default).
//! - The authorizer denies administrative pragmas (including `writable_schema`, so
//!   schema tables stay read-only), raw transactions, and virtual tables.
//! - One statement per call, bound parameters only, bounded SQL length, parameter count,
//!   result rows, and a per-call deadline.

pub mod activation;
pub mod recovery;
pub mod update;
pub mod usage;
mod value;

use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use rusqlite::limits::Limit;
use rusqlite::{Connection, OpenFlags};
use serde::Serialize;
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use thiserror::Error;

pub use value::{from_sql, to_sql};

pub const MAX_SQL_BYTES: usize = 64 * 1024;
pub const MAX_PARAMS: usize = 100;
pub const MAX_ROWS: usize = 1000;
/// Approximate cap on encoded result size, below the IPC message limit.
pub const MAX_RESULT_BYTES: usize = 768 * 1024;
const KEY_FILE: &str = "key.sealed";
const DB_FILE: &str = "data.db";

/// Seals and unseals database keys. Production uses Windows DPAPI.
pub trait KeyProtector: Send + Sync {
    fn seal(&self, key: &[u8]) -> io::Result<Vec<u8>>;
    fn unseal(&self, sealed: &[u8]) -> io::Result<Vec<u8>>;
}

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("invalid app id")]
    InvalidApp,
    #[error("storage key unavailable: {0}")]
    Key(String),
    #[error("database exists but its key is missing; refusing to create a new key")]
    MissingKey,
    #[error("database could not be decrypted with its key")]
    WrongKey,
    #[error("operation not permitted: {0}")]
    Denied(String),
    #[error("limit exceeded: {0}")]
    Limit(String),
    #[error("invalid argument: {0}")]
    Invalid(String),
    #[error("deadline exceeded")]
    Deadline,
    #[error("sql error: {0}")]
    Sql(String),
    #[error("io error: {0}")]
    Io(#[from] io::Error),
}

impl From<rusqlite::Error> for StorageError {
    fn from(e: rusqlite::Error) -> Self {
        match &e {
            rusqlite::Error::SqliteFailure(f, _)
                if f.code == rusqlite::ErrorCode::OperationInterrupted =>
            {
                StorageError::Deadline
            }
            rusqlite::Error::SqliteFailure(f, _)
                if f.code == rusqlite::ErrorCode::AuthorizationForStatementDenied =>
            {
                StorageError::Denied("statement denied by storage policy".into())
            }
            rusqlite::Error::MultipleStatement => {
                StorageError::Invalid("exactly one SQL statement is allowed per call".into())
            }
            _ => StorageError::Sql(e.to_string()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct QueryResult {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<serde_json::Value>>,
    /// True when more rows matched than were returned.
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExecuteResult {
    pub changes: u64,
    pub last_insert_rowid: i64,
}

fn valid_app_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id.contains('.')
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
        && !id.starts_with('.')
        && !id.contains("..")
}

/// Root of one account's app storage: `<root>/apps/<app_id>/database/`.
pub struct AppStore {
    standard_default: bool,
    root: PathBuf,
    protector: Arc<dyn KeyProtector>,
    open: Mutex<HashMap<String, Arc<Mutex<AppDb>>>>,
}

impl AppStore {
    pub fn new(root: impl Into<PathBuf>, protector: Arc<dyn KeyProtector>) -> Self {
        Self {
            standard_default: false,
            root: root.into(),
            protector,
            open: Mutex::new(HashMap::new()),
        }
    }

    /// User app policy: new databases use standard storage; legacy encrypted files
    /// retain their mode. Runtime credentials/internal journals use separate APIs.
    pub fn standard_by_default(root: impl Into<PathBuf>, protector: Arc<dyn KeyProtector>) -> Self {
        let mut store = Self::new(root, protector);
        store.standard_default = true;
        store
    }

    pub fn app_dir(&self, app_id: &str) -> Result<PathBuf, StorageError> {
        if !valid_app_id(app_id) {
            return Err(StorageError::InvalidApp);
        }
        Ok(self.root.join("apps").join(app_id))
    }

    /// Open (or create) the app's database. Connections are cached; the runtime owns them.
    pub fn db(&self, app_id: &str) -> Result<Arc<Mutex<AppDb>>, StorageError> {
        let mut open = self
            .open
            .lock()
            .map_err(|_| StorageError::Sql("storage lock poisoned".into()))?;
        if let Some(db) = open.get(app_id) {
            return Ok(db.clone());
        }
        let dir = self.app_dir(app_id)?.join("database");
        let db = Arc::new(Mutex::new(activation::open_active(
            &dir,
            self.protector.as_ref(),
            self.standard_default,
        )?));
        open.insert(app_id.to_owned(), db.clone());
        Ok(db)
    }

    /// Drop cached connections (for tests and orderly shutdown).
    pub fn close_all(&self) {
        if let Ok(mut open) = self.open.lock() {
            open.clear();
        }
    }
}

/// Load, or create on first use, a 256-bit key sealed in `<dir>/database.key`.
///
/// Used for spoke services' own databases: the runtime hands the key to the service
/// at start (`service.init`) and keeps the sealed copy outside the service's folder.
/// A lost key file is never silently replaced while `guard_file` exists, so data
/// encrypted under the old key is not orphaned by a new key.
pub fn sealed_key(
    dir: &Path,
    guard_file: Option<&Path>,
    protector: &dyn KeyProtector,
) -> Result<Vec<u8>, StorageError> {
    std::fs::create_dir_all(dir)?;
    load_or_create_key_guarded(dir, "database.key", guard_file, protector)
}

fn load_or_create_key(
    dir: &Path,
    key_file: &str,
    db_file: &str,
    protector: &dyn KeyProtector,
) -> Result<Vec<u8>, StorageError> {
    load_or_create_key_guarded(dir, key_file, Some(&dir.join(db_file)), protector)
}

fn load_or_create_key_guarded(
    dir: &Path,
    key_file: &str,
    guard_file: Option<&Path>,
    protector: &dyn KeyProtector,
) -> Result<Vec<u8>, StorageError> {
    let key_path = dir.join(key_file);
    match std::fs::read(&key_path) {
        Ok(sealed) => {
            let key = protector
                .unseal(&sealed)
                .map_err(|e| StorageError::Key(e.to_string()))?;
            if key.len() != 32 {
                return Err(StorageError::Key("sealed key has wrong length".into()));
            }
            Ok(key)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if guard_file.is_some_and(Path::exists) {
                return Err(StorageError::MissingKey);
            }
            let mut key = vec![0u8; 32];
            getrandom::fill(&mut key).map_err(|e| StorageError::Key(e.to_string()))?;
            let sealed = protector
                .seal(&key)
                .map_err(|e| StorageError::Key(e.to_string()))?;
            // Write-then-rename so a crash never leaves a truncated key file.
            let tmp = dir.join(format!("{key_file}.tmp"));
            std::fs::write(&tmp, &sealed)?;
            std::fs::rename(&tmp, &key_path)?;
            Ok(key)
        }
        Err(e) => Err(e.into()),
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02X}")).collect()
}

/// Open `<dir>/<db_file>` encrypted with the key sealed in `<dir>/<key_file>`,
/// creating both if neither exists. Never creates a new key for an existing database.
fn open_keyed(
    dir: &Path,
    db_file: &str,
    key_file: &str,
    protector: &dyn KeyProtector,
) -> Result<Connection, StorageError> {
    std::fs::create_dir_all(dir)?;
    let key = load_or_create_key(dir, key_file, db_file, protector)?;
    let conn = Connection::open_with_flags(
        dir.join(db_file),
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    // Keep SQLCipher's own diagnostics (including wrong-key messages) off stderr;
    // failures surface as structured errors instead (OBS-01).
    let _ = conn.execute_batch("PRAGMA cipher_log_level = NONE;");
    conn.execute_batch(&format!("PRAGMA key = \"x'{}'\";", hex(&key)))?;
    if conn
        .query_row("SELECT count(*) FROM sqlite_master", [], |r| {
            r.get::<_, i64>(0)
        })
        .is_err()
    {
        return Err(StorageError::WrongKey);
    }
    conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA journal_mode = WAL;")?;
    conn.busy_timeout(Duration::from_secs(2))?;
    conn.set_limit(Limit::SQLITE_LIMIT_ATTACHED, 0)?;
    Ok(conn)
}

/// Open a runtime-internal encrypted database, e.g. the job journal. Unlike spoke
/// databases it has no authorizer: only trusted runtime code issues its SQL, and it
/// may use transactions. ATTACH remains impossible.
pub fn open_internal(
    dir: &Path,
    name: &str,
    protector: &dyn KeyProtector,
) -> Result<Connection, StorageError> {
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_lowercase() || b == b'-') {
        return Err(StorageError::Invalid("internal database name".into()));
    }
    open_keyed(
        dir,
        &format!("{name}.db"),
        &format!("{name}.key.sealed"),
        protector,
    )
}

fn spoke_authorizer(ctx: AuthContext<'_>) -> Authorization {
    match ctx.action {
        AuthAction::Attach { .. }
        | AuthAction::Detach { .. }
        | AuthAction::Transaction { .. }
        | AuthAction::Savepoint { .. }
        | AuthAction::CreateVtable { .. }
        | AuthAction::DropVtable { .. } => Authorization::Deny,
        AuthAction::Pragma { pragma_name, .. } => match pragma_name {
            "user_version" | "table_info" | "table_list" | "index_list" | "foreign_key_list" => {
                Authorization::Allow
            }
            _ => Authorization::Deny,
        },
        // Direct writes to sqlite_master are refused by SQLite itself unless
        // `writable_schema` is on, and that pragma is denied above. DDL legitimately
        // reports internal schema writes here, so no table-name rule is needed.
        AuthAction::Function {
            function_name: "load_extension" | "sqlcipher_export" | "readfile" | "writefile" | "edit",
        } => Authorization::Deny,
        _ => Authorization::Allow,
    }
}

/// One app's database connection.
pub struct AppDb {
    conn: Connection,
}

impl AppDb {
    fn open(dir: &Path, protector: &dyn KeyProtector) -> Result<Self, StorageError> {
        let conn = open_keyed(dir, DB_FILE, KEY_FILE, protector)?;
        Self::harden(conn)
    }

    fn harden(conn: Connection) -> Result<Self, StorageError> {
        conn.set_limit(
            Limit::SQLITE_LIMIT_SQL_LENGTH,
            i32::try_from(MAX_SQL_BYTES).unwrap_or(i32::MAX),
        )?;
        conn.set_limit(
            Limit::SQLITE_LIMIT_VARIABLE_NUMBER,
            i32::try_from(MAX_PARAMS).unwrap_or(i32::MAX),
        )?;
        conn.set_limit(Limit::SQLITE_LIMIT_LENGTH, 1024 * 1024)?;
        conn.authorizer(Some(spoke_authorizer));
        Ok(Self { conn })
    }

    fn check(sql: &str, params: &[serde_json::Value]) -> Result<(), StorageError> {
        if sql.len() > MAX_SQL_BYTES {
            return Err(StorageError::Limit(format!(
                "SQL longer than {MAX_SQL_BYTES} bytes"
            )));
        }
        if params.len() > MAX_PARAMS {
            return Err(StorageError::Limit(format!(
                "more than {MAX_PARAMS} parameters"
            )));
        }
        Ok(())
    }

    fn with_deadline<T>(
        &self,
        deadline: Duration,
        f: impl FnOnce(&Connection) -> Result<T, StorageError>,
    ) -> Result<T, StorageError> {
        let until = Instant::now() + deadline;
        self.conn
            .progress_handler(1000, Some(move || Instant::now() > until));
        let out = f(&self.conn);
        self.conn.progress_handler(1000, None::<fn() -> bool>);
        out
    }

    /// Run one read-only statement and return its rows.
    pub fn query(
        &self,
        sql: &str,
        params: &[serde_json::Value],
        deadline: Duration,
    ) -> Result<QueryResult, StorageError> {
        Self::check(sql, params)?;
        let bound = params.iter().map(to_sql).collect::<Result<Vec<_>, _>>()?;
        self.with_deadline(deadline, |conn| {
            let mut stmt = conn.prepare(sql)?;
            if !stmt.readonly() {
                return Err(StorageError::Invalid(
                    "storage.query accepts read-only statements; use storage.execute".into(),
                ));
            }
            let columns: Vec<String> = stmt
                .column_names()
                .iter()
                .map(|c| (*c).to_owned())
                .collect();
            let mut rows = stmt.query(rusqlite::params_from_iter(bound.iter()))?;
            let mut out = Vec::new();
            let mut bytes = 0usize;
            let mut truncated = false;
            while let Some(row) = rows.next()? {
                if out.len() == MAX_ROWS || bytes > MAX_RESULT_BYTES {
                    truncated = true;
                    break;
                }
                let mut vals = Vec::with_capacity(columns.len());
                for i in 0..columns.len() {
                    let v = from_sql(row.get_ref(i)?);
                    bytes += v.to_string().len();
                    vals.push(v);
                }
                out.push(vals);
            }
            Ok(QueryResult {
                columns,
                rows: out,
                truncated,
            })
        })
    }

    /// Run one statement that may modify data or schema.
    pub fn execute(
        &self,
        sql: &str,
        params: &[serde_json::Value],
        deadline: Duration,
    ) -> Result<ExecuteResult, StorageError> {
        Self::check(sql, params)?;
        let bound = params.iter().map(to_sql).collect::<Result<Vec<_>, _>>()?;
        self.with_deadline(deadline, |conn| {
            let mut stmt = conn.prepare(sql)?;
            let changes = stmt.execute(rusqlite::params_from_iter(bound.iter()))?;
            Ok(ExecuteResult {
                changes: changes as u64,
                last_insert_rowid: conn.last_insert_rowid(),
            })
        })
    }
}

#[cfg(test)]
mod tests;
