//! Durable generation selection. A FULL-synchronous SQLite transaction selects
//! database generation + package digest + encryption mode together. Old generations
//! are never automatically restored or deleted. Only the runtime coordinator calls
//! this API, after draining writers and authenticating the target package.
use crate::recovery::{RecoveryEnvelope, RecoveryKey};
use crate::update::{self, Migration, SourceProtection, TargetProtection};
use crate::{AppDb, AppStore, DB_FILE, KEY_FILE, KeyProtector, StorageError};
use rusqlite::{Connection, OptionalExtension};
use serde::Serialize;
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
};
use zeroize::Zeroizing;

#[derive(Clone, Serialize)]
pub struct ActiveGeneration {
    pub generation: String,
    pub encrypted: bool,
    pub package_digest: Option<String>,
    pub recovery_available: bool,
}

/// Package verification and maintenance admission are the caller's responsibility.
pub struct ActivationPlan<'a> {
    pub expected_generation: &'a str,
    pub package_digest: &'a str,
    pub protection: TargetProtection<'a>,
    pub migrations: &'a [Migration<'a>],
}

fn fail(message: &str) -> StorageError {
    StorageError::Invalid(message.into())
}

fn registry(dir: &Path) -> Result<Connection, StorageError> {
    fs::create_dir_all(dir)?;
    let path = dir.join("activation.sqlite");
    let existing = path.exists();
    let c = Connection::open(path)?;
    c.execute_batch("PRAGMA journal_mode=DELETE; PRAGMA synchronous=FULL;")?;
    if !existing {
        c.execute_batch("BEGIN IMMEDIATE;
        CREATE TABLE IF NOT EXISTS generations(id TEXT PRIMARY KEY, package TEXT NOT NULL, encrypted INTEGER NOT NULL, previous TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS active(singleton INTEGER PRIMARY KEY CHECK(singleton=1), generation TEXT NOT NULL REFERENCES generations(id));
        COMMIT;")?;
    }
    c.execute_batch("PRAGMA foreign_keys=ON;")?;
    Ok(c)
}

fn selected(c: &Connection) -> Result<Option<(String, String, bool)>, StorageError> {
    Ok(c.query_row("SELECT a.generation,g.package,g.encrypted FROM active a JOIN generations g ON g.id=a.generation WHERE singleton=1", [], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?)
}

fn generation_dir(root: &Path, id: &str) -> Result<PathBuf, StorageError> {
    if id == "legacy" {
        return Ok(root.into());
    }
    if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(fail("invalid active generation"));
    }
    Ok(root.join("generations").join(id))
}

fn current(root: &Path) -> Result<ActiveGeneration, StorageError> {
    if !root.join("activation.sqlite").exists() && root.join("generations").exists() {
        return Err(fail("activation journal is missing; recovery required"));
    }
    let record = if root.join("activation.sqlite").exists() {
        let c = registry(root)?;
        let record = selected(&c)?;
        let count: i64 = c.query_row("SELECT count(*) FROM generations", [], |r| r.get(0))?;
        let pointers: i64 = c.query_row("SELECT count(*) FROM active", [], |r| r.get(0))?;
        if record.is_none() && (count != 0 || pointers != 0) {
            return Err(fail("activation record missing; recovery required"));
        }
        record
    } else {
        None
    };
    let (generation, package_digest, encrypted) = match record {
        Some((id, package, encrypted)) => (
            id,
            if package.is_empty() {
                None
            } else {
                Some(package)
            },
            encrypted,
        ),
        None => ("legacy".into(), None, true),
    };
    let dir = generation_dir(root, &generation)?;
    if generation != "legacy" && !dir.join(DB_FILE).is_file() {
        return Err(fail(
            "active database is missing; refusing fallback to old data",
        ));
    }
    Ok(ActiveGeneration {
        generation,
        encrypted,
        package_digest,
        recovery_available: dir.join("recovery.json").is_file(),
    })
}

fn load_key(dir: &Path, protector: &dyn KeyProtector) -> Result<Zeroizing<[u8; 32]>, StorageError> {
    let sealed = fs::read(dir.join(KEY_FILE)).map_err(|_| StorageError::MissingKey)?;
    let bytes = Zeroizing::new(
        protector
            .unseal(&sealed)
            .map_err(|_| StorageError::Key("local key unavailable; use recovery key".into()))?,
    );
    Ok(Zeroizing::new(
        bytes
            .as_slice()
            .try_into()
            .map_err(|_| StorageError::WrongKey)?,
    ))
}

pub(crate) fn open_active(
    root: &Path,
    protector: &dyn KeyProtector,
    standard_default: bool,
) -> Result<AppDb, StorageError> {
    let mut active = current(root)?;
    if active.generation == "legacy"
        && standard_default
        && !root.join(DB_FILE).exists()
        && !root.join(KEY_FILE).exists()
    {
        let mut journal = registry(root)?;
        let mut random = [0; 16];
        getrandom::fill(&mut random).map_err(|_| fail("random unavailable"))?;
        let id = crate::hex(&random).to_lowercase();
        let dir = generation_dir(root, &id)?;
        fs::create_dir_all(&dir)?;
        let c = Connection::open(dir.join(DB_FILE))?;
        c.execute_batch("PRAGMA synchronous=FULL; PRAGMA user_version=0;")?;
        drop(c);
        OpenOptions::new()
            .write(true)
            .open(dir.join(DB_FILE))?
            .sync_all()?;
        let tx = journal.transaction()?;
        tx.execute("INSERT INTO generations VALUES(?1,'',0,'legacy')", [&id])?;
        tx.execute("INSERT INTO active VALUES(1,?1)", [&id])?;
        tx.commit()?;
        active = current(root)?;
    }
    if active.generation == "legacy" {
        return AppDb::open(root, protector);
    }
    let dir = generation_dir(root, &active.generation)?;
    let key = if active.encrypted {
        Some(load_key(&dir, protector)?)
    } else {
        None
    };
    let c = update::open_existing(&dir.join(DB_FILE), key.as_deref())?;
    c.execute_batch("PRAGMA journal_mode=WAL;")?;
    c.busy_timeout(std::time::Duration::from_secs(2))?;
    c.set_limit(rusqlite::limits::Limit::SQLITE_LIMIT_ATTACHED, 0)?;
    AppDb::harden(c)
}

fn durable_new(path: &Path, bytes: &[u8]) -> Result<(), StorageError> {
    let mut file = OpenOptions::new().create_new(true).write(true).open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

impl AppStore {
    pub fn protection_status(&self, app: &str) -> Result<ActiveGeneration, StorageError> {
        let dir = self.app_dir(app)?.join("database");
        let mut status = current(&dir)?;
        if self.standard_default
            && status.generation == "legacy"
            && !dir.join(DB_FILE).exists()
            && !dir.join(KEY_FILE).exists()
        {
            status.encrypted = false;
        }
        Ok(status)
    }

    /// Fail closed when code and data selections disagree. No implicit rollback.
    pub fn check_package(&self, app: &str, digest: &str) -> Result<(), StorageError> {
        if self
            .protection_status(app)?
            .package_digest
            .as_deref()
            .is_some_and(|d| d != digest)
        {
            return Err(fail(
                "installed package does not match active data generation",
            ));
        }
        Ok(())
    }

    /// Caller must authenticate package/migrations and validate app semantics. The
    /// desktop currently invokes this only for same-package protection conversions.
    pub fn activate(
        &self,
        app: &str,
        expected_generation: &str,
        package_digest: &str,
        protection: TargetProtection<'_>,
        migrations: &[Migration<'_>],
    ) -> Result<ActiveGeneration, StorageError> {
        if !migrations.is_empty() {
            return Err(fail("schema updates require an application validator"));
        }
        self.check_package(app, package_digest)?;
        self.activate_validated(
            app,
            ActivationPlan {
                expected_generation,
                package_digest,
                protection,
                migrations,
            },
            |_| Ok(()),
        )
    }

    pub fn activate_validated(
        &self,
        app: &str,
        plan: ActivationPlan<'_>,
        validate: impl FnOnce(&Connection) -> Result<(), StorageError>,
    ) -> Result<ActiveGeneration, StorageError> {
        self.activate_with_checkpoint(app, plan, validate, |_| Ok(()))
    }

    fn activate_with_checkpoint(
        &self,
        app: &str,
        plan: ActivationPlan<'_>,
        validate: impl FnOnce(&Connection) -> Result<(), StorageError>,
        checkpoint: impl Fn(&str) -> Result<(), StorageError>,
    ) -> Result<ActiveGeneration, StorageError> {
        let ActivationPlan {
            expected_generation,
            package_digest,
            protection,
            migrations,
        } = plan;
        if !package_digest.strip_prefix("sha256:").is_some_and(|d| {
            d.len() == 64
                && d.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        }) {
            return Err(fail("invalid authenticated package digest"));
        }
        let mut cache = self
            .open
            .lock()
            .map_err(|_| fail("storage lock unavailable"))?;
        if cache.get(app).is_some_and(|db| Arc::strong_count(db) != 1) {
            return Err(fail("app storage is busy; retry after requests finish"));
        }
        cache.remove(app); // Closes the last runtime-owned connection before snapshot.
        let root = self.app_dir(app)?.join("database");
        let before = current(&root)?;
        if before.generation != expected_generation {
            return Err(fail("storage changed; reload protection settings"));
        }
        if before.generation == "legacy" && !root.join(DB_FILE).exists() {
            drop(AppDb::open(&root, self.protector.as_ref())?);
        }
        let source_dir = generation_dir(&root, &before.generation)?;
        let key = if before.encrypted {
            Some(load_key(&source_dir, self.protector.as_ref())?)
        } else {
            None
        };
        let source_protection = match key.as_deref() {
            Some(k) => SourceProtection::Encrypted(k),
            None => SourceProtection::Standard,
        };
        let mut random = [0; 16];
        getrandom::fill(&mut random).map_err(|_| fail("random generation unavailable"))?;
        let id = crate::hex(&random).to_lowercase();
        let dir = generation_dir(&root, &id)?;
        let mut journal = registry(&root)?;
        fs::create_dir_all(root.join("generations"))?;
        let prepared = update::prepare(
            &source_dir.join(DB_FILE),
            source_protection,
            &dir,
            protection,
            migrations,
            validate,
        )?;
        checkpoint("snapshot")?;
        // The candidate cannot become active before its local key is durable.
        if let TargetProtection::Encrypted(c) = protection {
            durable_new(
                &dir.join(KEY_FILE),
                &c.seal_locally(self.protector.as_ref())?,
            )?;
        }
        checkpoint("key")?;
        let tx = journal.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let selected_id = selected(&tx)?
            .map(|r| r.0)
            .unwrap_or_else(|| "legacy".into());
        if selected_id != before.generation {
            return Err(fail("another update already activated"));
        }
        tx.execute(
            "INSERT INTO generations(id,package,encrypted,previous) VALUES(?1,?2,?3,?4)",
            rusqlite::params![
                id,
                package_digest,
                prepared.report.encrypted,
                before.generation
            ],
        )?;
        tx.execute("INSERT INTO active(singleton,generation) VALUES(1,?1) ON CONFLICT(singleton) DO UPDATE SET generation=excluded.generation", [&id])?;
        checkpoint("before_commit")?;
        tx.commit()?; // The only activation point. Never restore the old pointer on error.
        checkpoint("after_commit")?;
        drop(prepared);
        current(&root)
    }

    /// Restore access to the selected generation on this device, without restoring
    /// an older database. Wrong keys are tested against actual data before resealing.
    pub fn recover_access(
        &self,
        app: &str,
        context: &str,
        recovery_code: &str,
    ) -> Result<(), StorageError> {
        let mut cache = self
            .open
            .lock()
            .map_err(|_| fail("storage lock unavailable"))?;
        if cache.get(app).is_some_and(|db| Arc::strong_count(db) != 1) {
            return Err(fail("app storage is busy"));
        }
        cache.remove(app);
        let root = self.app_dir(app)?.join("database");
        let active = current(&root)?;
        if !active.encrypted {
            return Err(fail("database is not encrypted"));
        }
        let dir = generation_dir(&root, &active.generation)?;
        let path = dir.join("recovery.json");
        if fs::metadata(&path)?.len() > 8192 {
            return Err(fail("recovery metadata too large"));
        }
        let envelope: RecoveryEnvelope = serde_json::from_slice(&fs::read(path)?)
            .map_err(|_| fail("invalid recovery metadata"))?;
        let bytes = envelope.unwrap(&RecoveryKey::parse(recovery_code)?, context)?;
        let key: &[u8; 32] = bytes
            .as_slice()
            .try_into()
            .map_err(|_| StorageError::WrongKey)?;
        let c = update::open_existing(&dir.join(DB_FILE), Some(key))?;
        update::verify(&c, true)?;
        drop(c);
        let sealed = self.protector.seal(key)?;
        let mut random = [0; 16];
        getrandom::fill(&mut random).map_err(|_| fail("random unavailable"))?;
        let tmp = dir.join(format!("key-{}.tmp", crate::hex(&random)));
        durable_new(&tmp, &sealed)?;
        fs::rename(tmp, dir.join(KEY_FILE))?;
        Ok(())
    }
}

/// A database copy that is not the active one: left behind by an earlier protection
/// change (the previous generation is always kept), by an older install's files, or by a
/// failed attempt. Only the user can decide to delete these; nothing removes them
/// automatically.
#[derive(Clone, Serialize)]
pub struct RetiredCopy {
    /// Generation id, or `legacy` for the files of an older install.
    pub id: String,
    /// Whether the copy is encrypted (its key or recovery data is beside it). An
    /// unencrypted copy can be read by anyone who obtains the file.
    pub encrypted: bool,
    pub bytes: u64,
}

#[derive(Clone, Default, Serialize)]
pub struct RetiredSummary {
    pub copies: Vec<RetiredCopy>,
    pub plaintext: usize,
    pub encrypted: usize,
    pub bytes: u64,
}

impl RetiredSummary {
    fn of(mut copies: Vec<RetiredCopy>) -> Self {
        copies.sort_by(|a, b| a.id.cmp(&b.id));
        Self {
            plaintext: copies.iter().filter(|c| !c.encrypted).count(),
            encrypted: copies.iter().filter(|c| c.encrypted).count(),
            bytes: copies.iter().map(|c| c.bytes).sum(),
            copies,
        }
    }
}

/// Which retired copies to delete.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CleanupScope {
    /// Only copies that are not encrypted (the default: they are the exposure).
    Plaintext,
    /// Every retired copy. Encrypted ones can no longer be restored afterwards.
    All,
}

impl CleanupScope {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "plaintext" => Some(Self::Plaintext),
            "all" => Some(Self::All),
            _ => None,
        }
    }
}

const LEGACY_FILES: [&str; 4] = ["data.db", "key.sealed", "data.db-wal", "data.db-shm"];

fn is_generation_id(name: &str) -> bool {
    name.len() == 32 && name.bytes().all(|b| b.is_ascii_hexdigit())
}

fn file_bytes(path: &Path) -> u64 {
    fs::metadata(path).map_or(0, |m| m.len())
}

fn dir_bytes(path: &Path) -> u64 {
    crate::usage::tally_tree(path).total()
}

/// Every copy under `root` other than the `active` generation.
fn retired_in(root: &Path, active: &str) -> Vec<RetiredCopy> {
    let mut out = Vec::new();
    if let Ok(entries) = fs::read_dir(root.join("generations")) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = entry.path();
            if name != active && is_generation_id(&name) && path.is_dir() {
                out.push(RetiredCopy {
                    encrypted: path.join(KEY_FILE).is_file()
                        || path.join("recovery.json").is_file(),
                    bytes: dir_bytes(&path),
                    id: name,
                });
            }
        }
    }
    if active != "legacy" && root.join(DB_FILE).is_file() {
        out.push(RetiredCopy {
            id: "legacy".into(),
            encrypted: root.join(KEY_FILE).is_file(),
            bytes: LEGACY_FILES.iter().map(|f| file_bytes(&root.join(f))).sum(),
        });
    }
    out
}

/// Best effort: overwrite an unencrypted database with zeros before deleting it, so
/// the bytes are not left behind in the freed space. SSD wear levelling and file
/// system snapshots can still keep copies; this is a courtesy, not a guarantee.
fn overwrite_with_zeros(path: &Path) {
    use std::io::Write;
    let Ok(len) = fs::metadata(path).map(|m| m.len()) else {
        return;
    };
    let Ok(mut file) = OpenOptions::new().write(true).open(path) else {
        return;
    };
    let zeros = [0u8; 64 * 1024];
    let mut left = len;
    while left > 0 {
        let n = usize::try_from(left.min(zeros.len() as u64)).unwrap_or(zeros.len());
        if file.write_all(&zeros[..n]).is_err() {
            return;
        }
        left -= n as u64;
    }
    let _ = file.sync_all();
}

impl AppStore {
    /// How much space this app's Hub-managed storage takes: the active database, and
    /// separately the retired copies (see [`AppStore::retired_copies`]).
    pub fn usage(&self, app: &str) -> Result<crate::usage::StorageUsage, StorageError> {
        let root = self.app_dir(app)?.join("database");
        if !root.exists() {
            return Ok(crate::usage::StorageUsage::default());
        }
        let everything = crate::usage::tally_tree(&root).total();
        let retired = self.retired_copies(app)?.bytes;
        Ok(crate::usage::StorageUsage {
            database: everything.saturating_sub(retired),
            previous_copies: retired,
        })
    }

    /// Copies of this app's database that are not the active one.
    pub fn retired_copies(&self, app: &str) -> Result<RetiredSummary, StorageError> {
        let root = self.app_dir(app)?.join("database");
        if !root.exists() {
            return Ok(RetiredSummary::default());
        }
        let active = current(&root)?.generation;
        Ok(RetiredSummary::of(retired_in(&root, &active)))
    }

    /// Permanently delete retired copies. The caller passes the generation it was
    /// shown as active; if storage has changed since, nothing is deleted. The active
    /// generation is never touched, whatever the scope. Returns what was removed.
    pub fn remove_retired(
        &self,
        app: &str,
        expected_generation: &str,
        scope: CleanupScope,
    ) -> Result<RetiredSummary, StorageError> {
        // Holding the connection cache blocks a concurrent activation or first open.
        let cache = self
            .open
            .lock()
            .map_err(|_| fail("storage lock unavailable"))?;
        let root = self.app_dir(app)?.join("database");
        let active = current(&root)?.generation;
        if active != expected_generation {
            return Err(fail("storage changed; reload protection settings"));
        }
        let targets: Vec<RetiredCopy> = retired_in(&root, &active)
            .into_iter()
            .filter(|c| scope == CleanupScope::All || !c.encrypted)
            .collect();
        for copy in &targets {
            if copy.id == "legacy" {
                if !copy.encrypted {
                    overwrite_with_zeros(&root.join(DB_FILE));
                }
                for file in LEGACY_FILES {
                    match fs::remove_file(root.join(file)) {
                        Ok(()) => {}
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                        Err(e) => return Err(e.into()),
                    }
                }
            } else {
                let dir = generation_dir(&root, &copy.id)?;
                if !copy.encrypted
                    && let Ok(entries) = fs::read_dir(&dir)
                {
                    for entry in entries.flatten() {
                        overwrite_with_zeros(&entry.path());
                    }
                }
                fs::remove_dir_all(&dir)?;
            }
        }
        // Forget the removed generations in the journal. The active one is never listed
        // in `targets`, and the statement refuses to drop it as well.
        if root.join("activation.sqlite").exists() {
            let journal = registry(&root)?;
            for copy in targets.iter().filter(|c| c.id != "legacy") {
                journal.execute(
                    "DELETE FROM generations WHERE id = ?1 AND id NOT IN (SELECT generation FROM active)",
                    [&copy.id],
                )?;
            }
        }
        drop(cache);
        if current(&root)?.generation != active {
            return Err(fail("active generation changed during cleanup"));
        }
        Ok(RetiredSummary::of(targets))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::recovery::PendingEncryption;
    use std::{io, time::Duration};
    const APP: &str = "com.arcore.notes";
    const DIGEST: &str = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const CONTEXT: &str = "authority/account/com.arcore.notes/database";
    struct Protector(u8);
    impl KeyProtector for Protector {
        fn seal(&self, key: &[u8]) -> io::Result<Vec<u8>> {
            Ok(key.iter().map(|b| b ^ self.0).collect())
        }
        fn unseal(&self, key: &[u8]) -> io::Result<Vec<u8>> {
            self.seal(key)
        }
    }
    fn store(path: &Path, key: u8) -> AppStore {
        AppStore::new(path, Arc::new(Protector(key)))
    }
    fn seed(s: &AppStore) {
        let db = s.db(APP).unwrap();
        let db = db.lock().unwrap();
        db.execute("CREATE TABLE notes(body TEXT)", &[], Duration::from_secs(2))
            .unwrap();
        db.execute(
            "INSERT INTO notes VALUES('before')",
            &[],
            Duration::from_secs(2),
        )
        .unwrap();
    }
    #[test]
    fn standard_default_preserves_legacy_and_corrupt_journal_fails_closed() {
        let root = tempfile::tempdir().unwrap();
        let standard = AppStore::standard_by_default(root.path(), Arc::new(Protector(1)));
        seed(&standard);
        assert!(!standard.protection_status(APP).unwrap().encrypted);
        drop(standard);
        let base = root.path().join("apps").join(APP).join("database");
        fs::write(base.join("activation.sqlite"), b"").unwrap();
        assert!(store(root.path(), 1).db(APP).is_err());

        let legacy = tempfile::tempdir().unwrap();
        let old = store(legacy.path(), 1);
        seed(&old);
        drop(old);
        let upgraded = AppStore::standard_by_default(legacy.path(), Arc::new(Protector(1)));
        assert!(upgraded.protection_status(APP).unwrap().encrypted);
        assert_eq!(count(&upgraded), 1);
    }
    #[test]
    fn schema_and_package_activate_together_only_after_application_validation() {
        use sha2::{Digest, Sha256};
        let root = tempfile::tempdir().unwrap();
        let s = store(root.path(), 1);
        seed(&s);
        let sql = "ALTER TABLE notes ADD COLUMN title TEXT";
        let checksum = format!("{:x}", Sha256::digest(sql.as_bytes()));
        let migrations = [Migration {
            from: 0,
            to: 1,
            sql,
            sha256: &checksum,
        }];
        let plan = || ActivationPlan {
            expected_generation: "legacy",
            package_digest: DIGEST,
            protection: TargetProtection::Standard,
            migrations: &migrations,
        };
        assert!(
            s.activate_validated(APP, plan(), |_| Err(fail("app health failed")))
                .is_err()
        );
        assert_eq!(s.protection_status(APP).unwrap().generation, "legacy");
        let active = s
            .activate_validated(APP, plan(), |c| {
                c.prepare("SELECT title FROM notes")?;
                let count: i64 = c.query_row("SELECT count(*) FROM notes", [], |r| r.get(0))?;
                if count == 1 {
                    Ok(())
                } else {
                    Err(fail("records lost"))
                }
            })
            .unwrap();
        assert_eq!(active.package_digest.as_deref(), Some(DIGEST));
        assert_eq!(count(&s), 1);
        assert_eq!(
            s.db(APP)
                .unwrap()
                .lock()
                .unwrap()
                .query("PRAGMA user_version", &[], Duration::from_secs(1))
                .unwrap()
                .rows[0][0],
            1
        );
    }
    fn count(s: &AppStore) -> usize {
        s.db(APP)
            .unwrap()
            .lock()
            .unwrap()
            .query("SELECT body FROM notes", &[], Duration::from_secs(2))
            .unwrap()
            .rows
            .len()
    }
    #[test]
    fn activation_preserves_data_and_recovery_reseals_on_new_device() {
        let root = tempfile::tempdir().unwrap();
        let s = store(root.path(), 1);
        seed(&s);
        let pending = PendingEncryption::new(CONTEXT).unwrap();
        let code = pending.recovery_key();
        let confirmed = pending.confirm(&code, true).unwrap();
        let active = s
            .activate(
                APP,
                "legacy",
                DIGEST,
                TargetProtection::Encrypted(&confirmed),
                &[],
            )
            .unwrap();
        assert!(active.encrypted && active.recovery_available);
        assert_eq!(count(&s), 1);
        drop(s);
        let other = store(root.path(), 2);
        assert!(other.db(APP).is_err());
        assert!(other.recover_access(APP, CONTEXT, "wrong").is_err());
        other.recover_access(APP, CONTEXT, &code).unwrap();
        assert_eq!(count(&other), 1);
        let plain = other
            .activate(
                APP,
                &active.generation,
                DIGEST,
                TargetProtection::Standard,
                &[],
            )
            .unwrap();
        assert!(!plain.encrypted);
        other
            .db(APP)
            .unwrap()
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO notes VALUES('after')",
                &[],
                Duration::from_secs(2),
            )
            .unwrap();
        drop(other);
        let reopened = store(root.path(), 3);
        assert_eq!(count(&reopened), 2);
        assert!(
            reopened
                .activate(APP, "legacy", DIGEST, TargetProtection::Standard, &[])
                .is_err()
        );
        assert!(reopened.check_package(APP, "different").is_err());
        assert!(
            root.path()
                .join("apps")
                .join(APP)
                .join("database/data.db")
                .exists()
        );
    }
    #[test]
    fn outstanding_handles_block_activation_and_missing_active_never_falls_back() {
        let root = tempfile::tempdir().unwrap();
        let s = store(root.path(), 1);
        seed(&s);
        let handle = s.db(APP).unwrap();
        assert!(
            s.activate(APP, "legacy", DIGEST, TargetProtection::Standard, &[])
                .is_err()
        );
        drop(handle);
        let active = s
            .activate(APP, "legacy", DIGEST, TargetProtection::Standard, &[])
            .unwrap();
        drop(s);
        let base = root.path().join("apps").join(APP).join("database");
        fs::remove_file(
            generation_dir(&base, &active.generation)
                .unwrap()
                .join(DB_FILE),
        )
        .unwrap();
        assert!(store(root.path(), 1).db(APP).is_err());
    }
    #[test]
    fn activation_crash_child() {
        let Ok(path) = std::env::var("ARCORE_ACTIVATION_TEST_ROOT") else {
            return;
        };
        let step = std::env::var("ARCORE_ACTIVATION_TEST_STEP").unwrap();
        let s = store(Path::new(&path), 1);
        let result = s.activate_with_checkpoint(
            APP,
            ActivationPlan {
                expected_generation: "legacy",
                package_digest: DIGEST,
                protection: TargetProtection::Standard,
                migrations: &[],
            },
            |_| Ok(()),
            |at| {
                if at == step {
                    std::process::exit(71);
                }
                Ok(())
            },
        );
        assert!(result.is_ok());
        panic!("crash point was not reached");
    }
    #[test]
    fn abrupt_process_exit_before_and_after_commit_selects_one_generation() {
        for step in ["snapshot", "key", "before_commit", "after_commit"] {
            let root = tempfile::tempdir().unwrap();
            let s = store(root.path(), 1);
            seed(&s);
            drop(s);
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "activation::tests::activation_crash_child",
                    "--nocapture",
                ])
                .env("ARCORE_ACTIVATION_TEST_ROOT", root.path())
                .env("ARCORE_ACTIVATION_TEST_STEP", step)
                .output()
                .unwrap();
            assert_eq!(
                child.status.code(),
                Some(71),
                "{step}: {}",
                String::from_utf8_lossy(&child.stderr)
            );
            let reopened = store(root.path(), 1);
            let active = reopened.protection_status(APP).unwrap();
            assert_eq!(
                active.generation == "legacy",
                step != "after_commit",
                "{step}"
            );
            assert_eq!(count(&reopened), 1);
        }
    }
    fn encrypt(s: &AppStore, from: &str) -> String {
        let pending = PendingEncryption::new(CONTEXT).unwrap();
        let code = pending.recovery_key();
        let confirmed = pending.confirm(&code, true).unwrap();
        s.activate(
            APP,
            from,
            DIGEST,
            TargetProtection::Encrypted(&confirmed),
            &[],
        )
        .unwrap()
        .generation
    }
    #[test]
    fn cleanup_removes_only_retired_copies_and_never_the_active_one() {
        let root = tempfile::tempdir().unwrap();
        let s = AppStore::standard_by_default(root.path(), Arc::new(Protector(1)));
        seed(&s); // The first generation is unencrypted and active.
        let g1 = s.protection_status(APP).unwrap().generation;
        let g2 = encrypt(&s, &g1);
        let gens = root
            .path()
            .join("apps")
            .join(APP)
            .join("database/generations");

        let shown = s.retired_copies(APP).unwrap();
        assert_eq!((shown.plaintext, shown.encrypted), (1, 0));
        assert!(shown.bytes > 0);
        // A stale view of which generation is active deletes nothing.
        assert!(s.remove_retired(APP, &g1, CleanupScope::Plaintext).is_err());
        assert!(gens.join(&g1).exists());

        let removed = s.remove_retired(APP, &g2, CleanupScope::Plaintext).unwrap();
        assert_eq!(removed.plaintext, 1);
        assert!(!gens.join(&g1).exists(), "the unencrypted copy is gone");
        assert!(gens.join(&g2).exists(), "the active generation stays");
        assert_eq!(count(&s), 1);

        // Back to standard storage: the plaintext scope keeps the encrypted copy,
        // the all scope removes it, and the active generation always survives.
        let g3 = s
            .activate(APP, &g2, DIGEST, TargetProtection::Standard, &[])
            .unwrap()
            .generation;
        let none = s.remove_retired(APP, &g3, CleanupScope::Plaintext).unwrap();
        assert!(none.copies.is_empty());
        assert!(gens.join(&g2).exists());
        let all = s.remove_retired(APP, &g3, CleanupScope::All).unwrap();
        assert_eq!((all.plaintext, all.encrypted), (0, 1));
        assert!(!gens.join(&g2).exists() && gens.join(&g3).exists());
        assert!(s.retired_copies(APP).unwrap().copies.is_empty());
        assert_eq!(count(&s), 1);
        drop(s);
        let reopened = AppStore::standard_by_default(root.path(), Arc::new(Protector(1)));
        assert_eq!(count(&reopened), 1, "data survives cleanup and a restart");
    }
    #[test]
    fn cleanup_handles_an_older_installs_legacy_files_and_stray_candidates() {
        let root = tempfile::tempdir().unwrap();
        let s = store(root.path(), 1);
        seed(&s); // Legacy encrypted files at the top of the database folder.
        let active = encrypt(&s, "legacy");
        let base = root.path().join("apps").join(APP).join("database");
        // A failed candidate left in the generations folder, with unencrypted data.
        let stray = base.join("generations").join("0".repeat(32));
        fs::create_dir_all(&stray).unwrap();
        fs::write(stray.join("data.db"), b"plain rows").unwrap();

        let shown = s.retired_copies(APP).unwrap();
        assert_eq!((shown.plaintext, shown.encrypted), (1, 1));
        let first = s
            .remove_retired(APP, &active, CleanupScope::Plaintext)
            .unwrap();
        assert_eq!(first.copies.len(), 1);
        assert!(!stray.exists());
        assert!(
            base.join("data.db").exists(),
            "encrypted legacy kept by default"
        );
        s.remove_retired(APP, &active, CleanupScope::All).unwrap();
        assert!(!base.join("data.db").exists() && !base.join("key.sealed").exists());
        assert_eq!(count(&s), 1);
        assert!(s.retired_copies(APP).unwrap().copies.is_empty());
    }
}
