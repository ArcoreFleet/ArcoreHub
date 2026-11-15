use super::*;
use serde_json::json;
use std::sync::atomic::{AtomicU64, Ordering};

/// Test-only protector: reversible XOR, enough to prove seal/unseal plumbing.
struct XorProtector;

impl KeyProtector for XorProtector {
    fn seal(&self, key: &[u8]) -> io::Result<Vec<u8>> {
        Ok(key.iter().map(|b| b ^ 0x5A).collect())
    }
    fn unseal(&self, sealed: &[u8]) -> io::Result<Vec<u8>> {
        self.seal(sealed)
    }
}

struct TempRoot(PathBuf);

impl TempRoot {
    fn new() -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!(
            "arcore-storage-test-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&p).expect("temp root");
        Self(p)
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const D: Duration = Duration::from_secs(2);

fn store(root: &TempRoot) -> AppStore {
    AppStore::new(&root.0, Arc::new(XorProtector))
}

fn exec(
    store: &AppStore,
    app: &str,
    sql: &str,
    params: &[serde_json::Value],
) -> Result<ExecuteResult, StorageError> {
    store.db(app)?.lock().expect("lock").execute(sql, params, D)
}

fn query(
    store: &AppStore,
    app: &str,
    sql: &str,
    params: &[serde_json::Value],
) -> Result<QueryResult, StorageError> {
    store.db(app)?.lock().expect("lock").query(sql, params, D)
}

const NOTES: &str = "com.arcore.sample-notes";
const JOBS: &str = "com.arcore.sample-jobs";

#[test]
fn crud_round_trip_with_bound_parameters() {
    let root = TempRoot::new();
    let s = store(&root);
    exec(
        &s,
        NOTES,
        "CREATE TABLE notes(id INTEGER PRIMARY KEY, body TEXT NOT NULL, data BLOB)",
        &[],
    )
    .expect("create");
    let r = exec(
        &s,
        NOTES,
        "INSERT INTO notes(body, data) VALUES (?1, ?2)",
        &[
            json!("hello'); DROP TABLE notes;--"),
            json!({"$blob": "AAEC"}),
        ],
    )
    .expect("insert");
    assert_eq!(r.changes, 1);
    let q = query(&s, NOTES, "SELECT id, body, data FROM notes", &[]).expect("select");
    assert_eq!(q.columns, vec!["id", "body", "data"]);
    assert_eq!(
        q.rows,
        vec![vec![
            json!(1),
            json!("hello'); DROP TABLE notes;--"),
            json!({"$blob": "AAEC"})
        ]]
    );
    assert!(!q.truncated);
}

#[test]
fn apps_are_isolated_from_each_other() {
    let root = TempRoot::new();
    let s = store(&root);
    exec(&s, NOTES, "CREATE TABLE secrets(v TEXT)", &[]).expect("create");
    exec(&s, NOTES, "INSERT INTO secrets VALUES ('notes-only')", &[]).expect("insert");
    // The other app has its own empty database: the table does not exist there.
    assert!(matches!(
        query(&s, JOBS, "SELECT v FROM secrets", &[]),
        Err(StorageError::Sql(_))
    ));
    let notes_db = s
        .app_dir(NOTES)
        .expect("dir")
        .join("database")
        .join(DB_FILE);
    let path = notes_db.display().to_string().replace('\'', "''");
    // ATTACH of another app's file is impossible.
    let attach = exec(&s, JOBS, &format!("ATTACH DATABASE '{path}' AS other"), &[]);
    assert!(attach.is_err(), "{attach:?}");
}

#[test]
fn administrative_and_escape_statements_are_denied() {
    let root = TempRoot::new();
    let s = store(&root);
    exec(&s, NOTES, "CREATE TABLE t(v)", &[]).expect("create");
    for sql in [
        "PRAGMA rekey = 'x'",
        "PRAGMA key = 'x'",
        "PRAGMA journal_mode = DELETE",
        "PRAGMA writable_schema = ON",
        "BEGIN",
        "SAVEPOINT s1",
        "SELECT load_extension('evil')",
        "DELETE FROM sqlite_master",
        "CREATE VIRTUAL TABLE v USING fts5(x)",
    ] {
        let r = exec(&s, NOTES, sql, &[]);
        assert!(r.is_err(), "{sql} was allowed: {r:?}");
    }
    // Harmless introspection stays available.
    exec(&s, NOTES, "PRAGMA user_version = 3", &[]).expect("user_version write");
    let q = query(&s, NOTES, "PRAGMA user_version", &[]).expect("user_version read");
    assert_eq!(q.rows, vec![vec![json!(3)]]);
}

#[test]
fn one_statement_and_read_only_queries() {
    let root = TempRoot::new();
    let s = store(&root);
    exec(&s, NOTES, "CREATE TABLE t(v)", &[]).expect("create");
    assert!(matches!(
        exec(&s, NOTES, "INSERT INTO t VALUES (1); DROP TABLE t", &[]),
        Err(StorageError::Invalid(_))
    ));
    assert!(matches!(
        query(&s, NOTES, "INSERT INTO t VALUES (1)", &[]),
        Err(StorageError::Invalid(_))
    ));
}

#[test]
fn limits_are_enforced() {
    let root = TempRoot::new();
    let s = store(&root);
    exec(&s, NOTES, "CREATE TABLE t(v)", &[]).expect("create");
    let too_many: Vec<_> = (0..=MAX_PARAMS).map(|i| json!(i)).collect();
    assert!(matches!(
        exec(&s, NOTES, "INSERT INTO t VALUES (?)", &too_many),
        Err(StorageError::Limit(_))
    ));
    let long = format!("SELECT '{}'", "x".repeat(MAX_SQL_BYTES));
    assert!(matches!(
        query(&s, NOTES, &long, &[]),
        Err(StorageError::Limit(_))
    ));
    assert!(matches!(
        exec(&s, NOTES, "INSERT INTO t VALUES (?)", &[json!([1, 2])]),
        Err(StorageError::Invalid(_))
    ));

    exec(&s, NOTES, "WITH RECURSIVE c(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM c WHERE n < 1500) INSERT INTO t SELECT n FROM c", &[]).expect("bulk");
    let q = query(&s, NOTES, "SELECT v FROM t", &[]).expect("select");
    assert_eq!(q.rows.len(), MAX_ROWS);
    assert!(q.truncated);
}

#[test]
fn runaway_queries_hit_the_deadline() {
    let root = TempRoot::new();
    let s = store(&root);
    let db = s.db(NOTES).expect("db");
    let r = db.lock().expect("lock").query(
        "WITH RECURSIVE c(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM c) SELECT count(*) FROM c",
        &[],
        Duration::from_millis(50),
    );
    assert!(matches!(r, Err(StorageError::Deadline)), "{r:?}");
}

#[test]
fn data_persists_encrypted_across_reopen() {
    let root = TempRoot::new();
    {
        let s = store(&root);
        exec(&s, NOTES, "CREATE TABLE t(v TEXT)", &[]).expect("create");
        exec(
            &s,
            NOTES,
            "INSERT INTO t VALUES ('persisted plaintext marker')",
            &[],
        )
        .expect("insert");
        s.close_all();
    }
    let s = store(&root);
    let q = query(&s, NOTES, "SELECT v FROM t", &[]).expect("reopen");
    assert_eq!(q.rows, vec![vec![json!("persisted plaintext marker")]]);
    s.close_all();

    let dir = root.0.join("apps").join(NOTES).join("database");
    let raw = std::fs::read(dir.join(DB_FILE)).expect("db bytes");
    assert!(!raw.starts_with(b"SQLite format 3"));
    let wal = std::fs::read(dir.join(format!("{DB_FILE}-wal"))).unwrap_or_default();
    for bytes in [&raw, &wal] {
        assert!(
            !bytes.windows(13).any(|w| w == b"persisted pla"),
            "plaintext on disk"
        );
    }
    let sealed = std::fs::read(dir.join(KEY_FILE)).expect("key file");
    assert_eq!(sealed.len(), 32);
}

#[test]
fn missing_or_wrong_key_never_silently_recreates() {
    let root = TempRoot::new();
    {
        let s = store(&root);
        exec(&s, NOTES, "CREATE TABLE t(v)", &[]).expect("create");
        s.close_all();
    }
    let dir = root.0.join("apps").join(NOTES).join("database");
    std::fs::write(dir.join(KEY_FILE), [0u8; 32]).expect("corrupt key");
    assert!(matches!(
        store(&root).db(NOTES),
        Err(StorageError::WrongKey)
    ));
    std::fs::remove_file(dir.join(KEY_FILE)).expect("remove key");
    assert!(matches!(
        store(&root).db(NOTES),
        Err(StorageError::MissingKey)
    ));
}

#[test]
fn invalid_app_ids_cannot_escape_the_root() {
    let root = TempRoot::new();
    let s = store(&root);
    for id in [
        "..",
        "../x",
        "com/../../x",
        "C:\\x",
        "",
        "noperiod",
        "a..b",
        ".hidden.x",
    ] {
        assert!(matches!(s.db(id), Err(StorageError::InvalidApp)), "{id}");
    }
}

#[test]
fn internal_databases_allow_transactions_but_not_attach() {
    let root = TempRoot::new();
    let dir = root.0.join("runtime");
    let conn = open_internal(&dir, "jobs", &XorProtector).expect("open");
    conn.execute_batch("BEGIN; CREATE TABLE j(v); INSERT INTO j VALUES (1); COMMIT;")
        .expect("transaction");
    assert!(conn.execute_batch("ATTACH DATABASE 'x.db' AS x").is_err());
    drop(conn);
    let raw = std::fs::read(dir.join("jobs.db")).expect("db");
    assert!(!raw.starts_with(b"SQLite format 3"));
    assert!(open_internal(&dir, "../evil", &XorProtector).is_err());
    let again = open_internal(&dir, "jobs", &XorProtector).expect("reopen");
    let n: i64 = again
        .query_row("SELECT count(*) FROM j", [], |r| r.get(0))
        .expect("count");
    assert_eq!(n, 1);
}

#[test]
fn service_keys_are_stable_and_never_silently_replaced() {
    let root = TempRoot::new();
    let dir = root.0.join("service-key");
    let first = sealed_key(&dir, None, &XorProtector).expect("create");
    assert_eq!(first.len(), 32);
    assert_eq!(
        sealed_key(&dir, None, &XorProtector).expect("reload"),
        first
    );
    // The sealed file is not the raw key.
    let sealed = std::fs::read(dir.join("database.key")).expect("sealed");
    assert_ne!(sealed, first);

    // Losing the key file while the encrypted data still exists is an error, not a
    // fresh key that would orphan the data.
    let data = root.0.join("data.sqlite3");
    std::fs::write(&data, b"x").expect("data");
    std::fs::remove_file(dir.join("database.key")).expect("remove");
    assert!(matches!(
        sealed_key(&dir, Some(&data), &XorProtector),
        Err(StorageError::MissingKey)
    ));
}
