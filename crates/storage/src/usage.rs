//! Measuring how much space app data takes, split into database files and everything
//! else. Used by the Hub's Storage screen.
//!
//! Where an app's data lives (`<account>\apps\<app_id>\`):
//! - `database\`: Hub-managed databases, owned by the runtime (`AppStore`). The active
//!   generation is the app's database; other generations are retired copies.
//! - `service\`: files owned by the app's native service (its `data_dir`). A service
//!   may keep its own database file here; those are recognised by file type.
//! - `service-key\`: the sealed key for a service's encrypted database.
//!
//! Measuring never follows links: a junction or symlink inside app data cannot make the
//! total count (or walk) files elsewhere on the disk.

use serde::Serialize;
use std::path::Path;

/// Stop walking a folder after this many files. A runaway tree must not stall the
/// runtime; the result is marked `truncated` instead.
pub const MAX_ENTRIES: u64 = 2_000_000;

/// Bytes under a folder, split by whether a file is a database file.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Tally {
    pub database: u64,
    pub other: u64,
    pub files: u64,
    /// True when the walk stopped at [`MAX_ENTRIES`]; the sizes are then lower bounds.
    pub truncated: bool,
}

impl Tally {
    pub fn total(&self) -> u64 {
        self.database.saturating_add(self.other)
    }

    pub fn merge(&mut self, other: Tally) {
        self.database = self.database.saturating_add(other.database);
        self.other = self.other.saturating_add(other.other);
        self.files = self.files.saturating_add(other.files);
        self.truncated |= other.truncated;
    }
}

/// Whether a file name looks like a database file: SQLite files by their usual
/// extensions, including the `-wal`, `-shm` and `-journal` companions of an open
/// database. An encrypted database has no recognisable header, so the name is what
/// there is to go by.
pub fn is_database_file(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let base = ["-wal", "-shm", "-journal"]
        .iter()
        .find_map(|suffix| lower.strip_suffix(suffix))
        .unwrap_or(&lower);
    [".sqlite", ".sqlite3", ".db", ".db3", ".sdb"]
        .iter()
        .any(|ext| base.ends_with(ext))
}

#[cfg(windows)]
fn is_link(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const REPARSE_POINT: u32 = 0x400;
    meta.file_type().is_symlink() || meta.file_attributes() & REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_link(meta: &std::fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

/// Size of everything under `root`, classified by file name. A missing folder is empty.
/// Links are skipped, never followed.
pub fn tally_tree(root: &Path) -> Tally {
    let mut tally = Tally::default();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if is_link(&meta) {
                continue;
            }
            if meta.is_dir() {
                pending.push(entry.path());
                continue;
            }
            if tally.files >= MAX_ENTRIES {
                tally.truncated = true;
                return tally;
            }
            tally.files += 1;
            if is_database_file(&entry.file_name().to_string_lossy()) {
                tally.database = tally.database.saturating_add(meta.len());
            } else {
                tally.other = tally.other.saturating_add(meta.len());
            }
        }
    }
    tally
}

/// What one app's Hub-managed storage takes.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct StorageUsage {
    /// The active database: the selected generation plus the activation journal.
    pub database: u64,
    /// Copies kept from before a protection change or by an older install.
    pub previous_copies: u64,
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn database_files_are_recognised_by_name() {
        for name in [
            "arcoreestate.sqlite3",
            "data.db",
            "DATA.DB",
            "app.sqlite",
            "app.sqlite-wal",
            "app.sqlite-shm",
            "data.db-journal",
            "x.db3",
        ] {
            assert!(is_database_file(name), "{name}");
        }
        for name in [
            "tasks.json",
            "photo.png",
            "database.txt",
            "key.sealed",
            "notes.dbx",
            "-wal",
            "wal",
        ] {
            assert!(!is_database_file(name), "{name}");
        }
    }

    #[test]
    fn a_tree_is_split_into_database_and_other_and_a_missing_folder_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join("app.sqlite3"), vec![0u8; 1000]).unwrap();
        fs::write(root.join("app.sqlite3-wal"), vec![0u8; 200]).unwrap();
        fs::create_dir_all(root.join("media").join("2026")).unwrap();
        fs::write(
            root.join("media").join("2026").join("a.png"),
            vec![0u8; 300],
        )
        .unwrap();
        fs::write(root.join("notes.json"), vec![0u8; 40]).unwrap();
        let t = tally_tree(root);
        assert_eq!((t.database, t.other, t.files), (1200, 340, 4));
        assert_eq!(t.total(), 1540);
        assert!(!t.truncated);
        assert_eq!(tally_tree(&root.join("nope")), Tally::default());
        let mut sum = Tally::default();
        sum.merge(t);
        sum.merge(t);
        assert_eq!(sum.total(), 3080);
    }

    #[test]
    fn links_are_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("big.bin"), vec![0u8; 5000]).unwrap();
        fs::write(dir.path().join("own.txt"), vec![0u8; 10]).unwrap();
        // A directory junction needs no privilege on Windows; a symlink may.
        let link = dir.path().join("elsewhere");
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(outside.path())
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if !made {
            return; // Cannot create a link here; nothing to prove.
        }
        assert!(
            link.join("big.bin").exists(),
            "the junction really points outside"
        );
        let t = tally_tree(dir.path());
        assert_eq!(t.total(), 10, "the junction's target was not counted");
        // Removing the junction must not remove the target's files.
        fs::remove_dir(&link).unwrap();
        assert!(outside.path().join("big.bin").exists());
    }
}
