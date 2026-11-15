//! Offline candidate preparation. This module NEVER replaces a live database.
//! The coordinator must drain services/jobs before calling it. A SQLite writer lock
//! is held on the source until the returned candidate is dropped. Activation of the
//! package + data generation is a separate, not-yet-implemented durable operation.
use crate::recovery::ConfirmedEncryption;
use crate::{StorageError, hex};
use rusqlite::{
    Connection, OpenFlags,
    hooks::{AuthAction, AuthContext, Authorization},
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};

/// Source encryption is explicit; never infer plaintext after a decryption failure.
pub enum SourceProtection<'a> {
    Standard,
    Encrypted(&'a [u8; 32]),
}
/// Enabling encryption requires successful recovery confirmation first.
#[derive(Clone, Copy)]
pub enum TargetProtection<'a> {
    Standard,
    Encrypted(&'a ConfirmedEncryption),
}

pub struct Migration<'a> {
    pub from: u32,
    pub to: u32,
    pub sql: &'a str,
    /// Expected checksum from authenticated release metadata, not computed at download time.
    pub sha256: &'a str,
}

#[derive(Serialize)]
pub struct CandidateReport {
    pub schema: u32,
    pub encrypted: bool,
    pub migrations: Vec<String>,
}

/// Owns the source writer lock. No activation or live-file replacement API is exposed.
pub struct PreparedCandidate {
    _source: Connection,
    pub directory: PathBuf,
    pub report: CandidateReport,
}

fn invalid(message: &str) -> StorageError {
    StorageError::Invalid(message.into())
}

pub(crate) fn open_existing(
    path: &Path,
    key: Option<&[u8; 32]>,
) -> Result<Connection, StorageError> {
    let c = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    c.execute_batch("PRAGMA cipher_log_level = NONE;")?;
    if let Some(key) = key {
        c.execute_batch(&format!("PRAGMA key = \"x'{}'\"", hex(key)))?;
    }
    c.query_row("SELECT count(*) FROM sqlite_master", [], |r| {
        r.get::<_, i64>(0)
    })?;
    c.execute_batch("PRAGMA foreign_keys=ON; PRAGMA synchronous=FULL;")?;
    Ok(c)
}

pub(crate) fn verify(c: &Connection, encrypted: bool) -> Result<(), StorageError> {
    let integrity: String = c.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
    if integrity != "ok" {
        return Err(invalid("database integrity check failed"));
    }
    if c.prepare("PRAGMA foreign_key_check")?
        .query([])?
        .next()?
        .is_some()
    {
        return Err(invalid("database foreign key check failed"));
    }
    if encrypted
        && c.prepare("PRAGMA cipher_integrity_check")?
            .query([])?
            .next()?
            .is_some()
    {
        return Err(invalid("encrypted page integrity check failed"));
    }
    Ok(())
}

fn write_new(path: &Path, data: &[u8]) -> Result<(), StorageError> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(data)?;
    file.sync_all()?;
    Ok(())
}

fn migration_authorizer(ctx: AuthContext<'_>) -> Authorization {
    match ctx.action {
        AuthAction::Transaction { .. }
        | AuthAction::Savepoint { .. }
        | AuthAction::Attach { .. }
        | AuthAction::Detach { .. }
        | AuthAction::Pragma { .. } => Authorization::Deny,
        _ => Authorization::Allow,
    }
}

/// Snapshot the WAL-aware source, optionally convert encryption, and migrate only the
/// candidate. `candidate_dir` must not exist. Failed candidates are retained for
/// diagnostics and are never eligible for activation (no ready.json).
/// `validate` must be a trusted, read-only application validator without external effects.
pub fn prepare(
    source_path: &Path,
    source_protection: SourceProtection<'_>,
    candidate_dir: &Path,
    target_protection: TargetProtection<'_>,
    migrations: &[Migration<'_>],
    validate: impl FnOnce(&Connection) -> Result<(), StorageError>,
) -> Result<PreparedCandidate, StorageError> {
    let source_key = match source_protection {
        SourceProtection::Standard => None,
        SourceProtection::Encrypted(k) => Some(k),
    };
    let target_key = match target_protection {
        TargetProtection::Standard => None,
        TargetProtection::Encrypted(c) => Some(c.database_key()),
    };
    let source = open_existing(source_path, source_key)?;
    source.execute_batch("BEGIN IMMEDIATE")?;
    verify(&source, source_key.is_some())?;
    let original_schema: u32 = source.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    let mut schema = original_schema;
    for migration in migrations {
        if migration.from != schema
            || migration.to
                != schema
                    .checked_add(1)
                    .ok_or_else(|| invalid("schema overflow"))?
        {
            return Err(invalid("migration chain is not contiguous"));
        }
        if format!("{:x}", Sha256::digest(migration.sql.as_bytes())) != migration.sha256 {
            return Err(invalid("migration checksum mismatch"));
        }
        schema = migration.to;
    }
    fs::create_dir(candidate_dir)?;
    let path = candidate_dir.join("data.db");
    write_new(&path, &[])?;
    let filename = path
        .to_str()
        .ok_or_else(|| invalid("database path must be Unicode"))?;
    let key = zeroize::Zeroizing::new(
        target_key
            .map(|k| format!("x'{}'", hex(k)))
            .unwrap_or_default(),
    );
    source.execute(
        "ATTACH DATABASE ?1 AS candidate KEY ?2",
        [filename, key.as_str()],
    )?;
    source.query_row("SELECT sqlcipher_export('candidate')", [], |_| Ok(()))?;
    source.execute_batch(&format!(
        "PRAGMA candidate.user_version = {original_schema}"
    ))?;
    // Commit the consistent export. Reacquire the lock and detect any intervening
    // writer: candidates are invalid if the source changed between these operations.
    let before: i64 = source.query_row("PRAGMA data_version", [], |r| r.get(0))?;
    source.execute_batch("COMMIT; DETACH DATABASE candidate; BEGIN IMMEDIATE;")?;
    let after: i64 = source.query_row("PRAGMA data_version", [], |r| r.get(0))?;
    if before != after {
        return Err(invalid(
            "source changed during snapshot; retry after draining writers",
        ));
    }
    let mut candidate = open_existing(&path, target_key)?;
    verify(&candidate, target_key.is_some())?;
    let tx = candidate.transaction()?;
    tx.execute_batch("CREATE TABLE IF NOT EXISTS _arcore_migrations (version INTEGER PRIMARY KEY, sha256 TEXT NOT NULL);")?;
    for migration in migrations {
        tx.authorizer(Some(migration_authorizer));
        let result = tx.execute_batch(migration.sql);
        tx.authorizer(None::<fn(AuthContext<'_>) -> Authorization>);
        result?;
        tx.execute(
            "INSERT INTO _arcore_migrations(version,sha256) VALUES (?1,?2)",
            rusqlite::params![migration.to, migration.sha256],
        )?;
        tx.pragma_update(None, "user_version", migration.to)?;
    }
    verify(&tx, target_key.is_some())?;
    tx.execute_batch("PRAGMA query_only=ON")?;
    validate(&tx)?;
    tx.commit()?;
    drop(candidate);
    // Reopen and validate durable bytes, not just the connection's page cache.
    verify(&open_existing(&path, target_key)?, target_key.is_some())?;
    OpenOptions::new().write(true).open(&path)?.sync_all()?;
    if let TargetProtection::Encrypted(confirmed) = target_protection {
        let envelope = serde_json::to_vec(&confirmed.envelope)
            .map_err(|_| invalid("recovery metadata serialization failed"))?;
        write_new(&candidate_dir.join("recovery.json"), &envelope)?;
    }
    let report = CandidateReport {
        schema,
        encrypted: target_key.is_some(),
        migrations: migrations.iter().map(|m| m.sha256.to_owned()).collect(),
    };
    write_new(
        &candidate_dir.join("ready.json"),
        &serde_json::to_vec(&report).map_err(|_| invalid("report serialization failed"))?,
    )?;
    Ok(PreparedCandidate {
        _source: source,
        directory: candidate_dir.into(),
        report,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::recovery::{PendingEncryption, RecoveryEnvelope, RecoveryKey};
    fn fixture(dir: &Path) -> PathBuf {
        let path = dir.join("source.db");
        let c = Connection::open(&path).unwrap();
        c.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE notes(id INTEGER PRIMARY KEY, body TEXT); INSERT INTO notes VALUES(1,'preserve me');").unwrap();
        path
    }
    #[test]
    fn snapshot_includes_committed_wal_and_refuses_transaction_escape() {
        let root = tempfile::tempdir().unwrap();
        let source = fixture(root.path());
        let writer = Connection::open(&source).unwrap();
        writer
            .execute_batch("PRAGMA wal_autocheckpoint=0; INSERT INTO notes VALUES(2,'in WAL');")
            .unwrap();
        assert!(source.with_extension("db-wal").exists());
        let prepared = prepare(
            &source,
            SourceProtection::Standard,
            &root.path().join("wal-copy"),
            TargetProtection::Standard,
            &[],
            |c| {
                let count: i64 = c.query_row("SELECT count(*) FROM notes", [], |r| r.get(0))?;
                if count == 2 {
                    Ok(())
                } else {
                    Err(invalid("WAL record lost"))
                }
            },
        )
        .unwrap();
        drop(prepared);
        let sql = "DELETE FROM notes; COMMIT;";
        let checksum = format!("{:x}", Sha256::digest(sql.as_bytes()));
        let target = root.path().join("escape");
        assert!(
            prepare(
                &source,
                SourceProtection::Standard,
                &target,
                TargetProtection::Standard,
                &[Migration {
                    from: 0,
                    to: 1,
                    sql,
                    sha256: &checksum
                }],
                |_| Ok(())
            )
            .is_err()
        );
        assert!(!target.join("ready.json").exists());
        let candidate = Connection::open(target.join("data.db")).unwrap();
        assert_eq!(
            candidate
                .query_row("SELECT count(*) FROM notes", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            2
        );
    }
    #[test]
    fn encrypt_recover_on_another_device_then_decrypt_without_losing_records() {
        let root = tempfile::tempdir().unwrap();
        let source = fixture(root.path());
        let pending = PendingEncryption::new("a/u/app/db").unwrap();
        let code = pending.recovery_key();
        let confirmed = pending.confirm(&code, true).unwrap();
        let target = root.path().join("encrypted");
        let prepared = prepare(
            &source,
            SourceProtection::Standard,
            &target,
            TargetProtection::Encrypted(&confirmed),
            &[],
            |_| Ok(()),
        )
        .unwrap();
        assert!(prepared.report.encrypted);
        drop(prepared);
        assert!(
            !fs::read(target.join("data.db"))
                .unwrap()
                .windows(11)
                .any(|w| w == b"preserve me")
        );
        let envelope: RecoveryEnvelope =
            serde_json::from_slice(&fs::read(target.join("recovery.json")).unwrap()).unwrap();
        let recovered = envelope
            .unwrap(&RecoveryKey::parse(&code).unwrap(), "a/u/app/db")
            .unwrap();
        let key: &[u8; 32] = recovered.as_slice().try_into().unwrap();
        let plain = root.path().join("standard");
        let prepared = prepare(
            &target.join("data.db"),
            SourceProtection::Encrypted(key),
            &plain,
            TargetProtection::Standard,
            &[],
            |_| Ok(()),
        )
        .unwrap();
        drop(prepared);
        let c = Connection::open(plain.join("data.db")).unwrap();
        assert_eq!(
            c.query_row("SELECT body FROM notes", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "preserve me"
        );
    }
    #[test]
    fn failed_migration_and_validation_leave_source_unchanged() {
        let root = tempfile::tempdir().unwrap();
        let source = fixture(root.path());
        let sql = "DELETE FROM notes; CREATE TABLE broken(;";
        let checksum = format!("{:x}", Sha256::digest(sql.as_bytes()));
        let migrations = [Migration {
            from: 0,
            to: 1,
            sql,
            sha256: &checksum,
        }];
        let target = root.path().join("failed");
        assert!(
            prepare(
                &source,
                SourceProtection::Standard,
                &target,
                TargetProtection::Standard,
                &migrations,
                |_| Ok(())
            )
            .is_err()
        );
        assert!(!target.join("ready.json").exists());
        let c = Connection::open(&source).unwrap();
        assert_eq!(
            c.query_row("SELECT count(*) FROM notes", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert!(
            prepare(
                &source,
                SourceProtection::Standard,
                &root.path().join("invalid"),
                TargetProtection::Standard,
                &[],
                |_| Err(invalid("app invariant failed"))
            )
            .is_err()
        );
    }
    #[test]
    fn migrations_are_checksummed_and_candidate_holds_writer_lock() {
        let root = tempfile::tempdir().unwrap();
        let source = fixture(root.path());
        let sql = "ALTER TABLE notes ADD COLUMN title TEXT;";
        let checksum = format!("{:x}", Sha256::digest(sql.as_bytes()));
        let migrations = [Migration {
            from: 0,
            to: 1,
            sql,
            sha256: &checksum,
        }];
        let prepared = prepare(
            &source,
            SourceProtection::Standard,
            &root.path().join("ok"),
            TargetProtection::Standard,
            &migrations,
            |_| Ok(()),
        )
        .unwrap();
        let other = Connection::open(&source).unwrap();
        other.busy_timeout(std::time::Duration::ZERO).unwrap();
        assert!(
            other
                .execute("INSERT INTO notes VALUES(2,'blocked')", [])
                .is_err()
        );
        assert_eq!(prepared.report.schema, 1);
        drop(prepared);
        other
            .execute("INSERT INTO notes VALUES(2,'allowed')", [])
            .unwrap();
        let wrong = [Migration {
            from: 0,
            to: 1,
            sql,
            sha256: "bad",
        }];
        assert!(
            prepare(
                &source,
                SourceProtection::Standard,
                &root.path().join("bad"),
                TargetProtection::Standard,
                &wrong,
                |_| Ok(())
            )
            .is_err()
        );
    }
}
