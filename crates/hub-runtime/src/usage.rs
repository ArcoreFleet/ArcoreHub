//! Space used by Hub apps, for the Hub's Storage screen (`storage.usage`).
//!
//! Every app has one folder, `<account>\apps\<app_id>\`, whose subfolders say what is in
//! them (see `arcore_storage::usage`), and one browser-data folder beside the account,
//! `webview\<app_id>`. Each app's space is reported in four parts that add up to its
//! total:
//!
//! - **database**: the Hub-managed active database, the database files a native service
//!   keeps in its own folder (recognised by file type), and the sealed database key;
//! - **previous copies**: databases kept from before a protection change (these can be
//!   deleted from Storage & recovery);
//! - **files**: everything else the app stores (media, documents, snapshots, ...);
//! - **cache**: the app window's browser data.
//!
//! Apps that are no longer installed but still have data on disk are listed too, so the
//! total is what the Hub's apps really take.

use crate::catalog::Catalog;
use arcore_storage::AppStore;
use arcore_storage::usage::tally_tree;
use arcore_windows_platform::disk_space;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Default)]
struct AppUsage {
    name: Option<String>,
    installed: bool,
    database: u64,
    previous_copies: u64,
    files: u64,
    cache: u64,
    truncated: bool,
}

impl AppUsage {
    fn total(&self) -> u64 {
        self.database
            .saturating_add(self.previous_copies)
            .saturating_add(self.files)
            .saturating_add(self.cache)
    }
}

/// A real folder, not a link to somewhere else.
fn real_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
}

fn measure_app(store: &AppStore, app_id: &str, dir: &Path, into: &mut AppUsage) {
    let Ok(children) = std::fs::read_dir(dir) else {
        return;
    };
    for child in children.flatten() {
        let name = child.file_name().to_string_lossy().into_owned();
        let path = child.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        match (name.as_str(), meta.is_dir()) {
            ("database", true) => match store.usage(app_id) {
                Ok(u) => {
                    into.database = into.database.saturating_add(u.database);
                    into.previous_copies = into.previous_copies.saturating_add(u.previous_copies);
                }
                // An id the Hub would not create: count what is there, as files.
                Err(_) => into.files = into.files.saturating_add(tally_tree(&path).total()),
            },
            ("service", true) => {
                let t = tally_tree(&path);
                into.database = into.database.saturating_add(t.database);
                into.files = into.files.saturating_add(t.other);
                into.truncated |= t.truncated;
            }
            ("service-key", true) => {
                into.database = into.database.saturating_add(tally_tree(&path).total());
            }
            (_, true) => {
                let t = tally_tree(&path);
                into.files = into.files.saturating_add(t.total());
                into.truncated |= t.truncated;
            }
            (_, false) => into.files = into.files.saturating_add(meta.len()),
        }
    }
}

/// The report: per-app breakdown, totals, and the disk's free space.
pub fn report(
    catalog: &Catalog,
    store: &AppStore,
    account_root: &Path,
    webview_root: &Path,
) -> Value {
    let mut apps: BTreeMap<String, AppUsage> = BTreeMap::new();
    for spoke in catalog.iter() {
        let entry = apps.entry(spoke.manifest.app_id.clone()).or_default();
        entry.installed = true;
        entry.name = Some(spoke.manifest.display.name.clone());
    }
    if let Ok(dirs) = std::fs::read_dir(account_root.join("apps")) {
        for dir in dirs.flatten() {
            if !real_dir(&dir.path()) {
                continue;
            }
            let id = dir.file_name().to_string_lossy().into_owned();
            measure_app(store, &id, &dir.path(), apps.entry(id.clone()).or_default());
        }
    }
    if let Ok(dirs) = std::fs::read_dir(webview_root) {
        for dir in dirs.flatten() {
            if !real_dir(&dir.path()) {
                continue;
            }
            let id = dir.file_name().to_string_lossy().into_owned();
            let t = tally_tree(&dir.path());
            let entry = apps.entry(id).or_default();
            entry.cache = entry.cache.saturating_add(t.total());
            entry.truncated |= t.truncated;
        }
    }

    let (mut database, mut previous, mut files, mut cache, mut truncated) =
        (0u64, 0u64, 0u64, 0u64, false);
    let rows: Vec<Value> = apps
        .iter()
        .map(|(id, a)| {
            database = database.saturating_add(a.database);
            previous = previous.saturating_add(a.previous_copies);
            files = files.saturating_add(a.files);
            cache = cache.saturating_add(a.cache);
            truncated |= a.truncated;
            json!({
                "app_id": id,
                "name": a.name,
                "installed": a.installed,
                "database": a.database,
                "previous_copies": a.previous_copies,
                "files": a.files,
                "cache": a.cache,
                "total": a.total(),
            })
        })
        .collect();
    let total = database
        .saturating_add(previous)
        .saturating_add(files)
        .saturating_add(cache);
    let disk = disk_space(account_root)
        .ok()
        .map(|d| json!({ "available": d.available, "total": d.total, "free": d.free }));
    json!({
        "apps": rows,
        "totals": {
            "database": database,
            "previous_copies": previous,
            "files": files,
            "cache": cache,
            "total": total,
        },
        "disk": disk,
        "truncated": truncated,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use arcore_storage::KeyProtector;
    use std::fs;
    use std::sync::Arc;

    struct Plain;
    impl KeyProtector for Plain {
        fn seal(&self, key: &[u8]) -> std::io::Result<Vec<u8>> {
            Ok(key.to_vec())
        }
        fn unseal(&self, key: &[u8]) -> std::io::Result<Vec<u8>> {
            Ok(key.to_vec())
        }
    }

    fn write(path: &Path, bytes: usize) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, vec![7u8; bytes]).unwrap();
    }

    #[test]
    fn each_apps_space_splits_into_parts_that_add_up_and_orphans_are_listed() {
        let root = tempfile::tempdir().unwrap();
        let account = root.path().join("account");
        let webview = root.path().join("webview");
        let app = account.join("apps").join("com.example.estate");
        write(&app.join("database").join("data.db"), 1000); // Hub-managed database
        write(&app.join("service").join("estate.sqlite3"), 500); // service's own database
        write(&app.join("service").join("estate.sqlite3-wal"), 50);
        write(&app.join("service").join("media").join("photo.png"), 300);
        write(&app.join("service-key").join("database.key"), 32);
        write(&app.join("stray.bin"), 8);
        write(
            &webview
                .join("com.example.estate")
                .join("Cache")
                .join("c.bin"),
            200,
        );
        // Data of an app that is no longer installed, and a webview folder with no data.
        write(
            &account
                .join("apps")
                .join("com.example.gone")
                .join("service")
                .join("x.json"),
            40,
        );
        write(&webview.join("com.example.browseronly").join("b.bin"), 5);

        let store = AppStore::new(&account, Arc::new(Plain));
        let v = report(&Catalog::default(), &store, &account, &webview);

        let by_id = |id: &str| {
            v["apps"]
                .as_array()
                .unwrap()
                .iter()
                .find(|a| a["app_id"] == id)
                .unwrap()
                .clone()
        };
        let estate = by_id("com.example.estate");
        assert_eq!(estate["database"], 1000 + 500 + 50 + 32);
        assert_eq!(estate["previous_copies"], 0);
        assert_eq!(estate["files"], 300 + 8);
        assert_eq!(estate["cache"], 200);
        assert_eq!(estate["total"], 1582 + 308 + 200);
        assert_eq!(estate["installed"], false, "not in the empty test catalog");
        assert_eq!(by_id("com.example.gone")["files"], 40);
        assert_eq!(by_id("com.example.browseronly")["cache"], 5);

        let t = &v["totals"];
        let parts: u64 = ["database", "previous_copies", "files", "cache"]
            .iter()
            .map(|k| t[k].as_u64().unwrap())
            .sum();
        assert_eq!(t["total"].as_u64().unwrap(), parts);
        assert_eq!(t["total"], 1582 + 308 + 200 + 40 + 5);
        assert!(v["disk"]["total"].as_u64().unwrap() >= v["disk"]["free"].as_u64().unwrap());
        assert_eq!(v["truncated"], false);
        // An empty install reports zeros, not an error.
        let empty = report(
            &Catalog::default(),
            &store,
            &root.path().join("none"),
            &root.path().join("none2"),
        );
        assert_eq!(empty["totals"]["total"], 0);
        assert_eq!(empty["apps"].as_array().unwrap().len(), 0);
    }
}
