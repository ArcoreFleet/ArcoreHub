//! Alerts for the user: things that need attention but are not tied to the window the
//! user is looking at, such as an unencrypted copy of their data left on the PC after
//! encryption was turned on, a runtime that cannot be reached, or an app that failed to
//! open. Later producers (new updates to an app's sources, background job failures)
//! add alerts through [`Notifications::push`].
//!
//! An alert has a `key`. Pushing the same key again updates that alert instead of adding
//! another, and resolving the key removes it, so a condition that persists shows once and
//! one that clears goes away by itself. Alerts are kept in the Hub's own non-sensitive
//! settings folder; they never contain secrets, only titles and counts.

use crate::Runtime;
use arcore_hub_runtime::channel;
use arcore_windows_platform::local_app_data;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_ITEMS: usize = 100;
const MAX_KEY: usize = 128;
const MAX_TITLE: usize = 160;
const MAX_BODY: usize = 1000;
const LEVELS: [&str; 3] = ["info", "warning", "error"];

/// What the alert's button does. `storage` opens the app's Storage & recovery screen.
#[derive(Clone, Serialize, Deserialize)]
pub struct Action {
    pub kind: String,
    pub label: String,
    #[serde(default)]
    pub app_id: String,
    #[serde(default)]
    pub app_name: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Notification {
    pub id: u64,
    pub key: String,
    pub level: String,
    pub title: String,
    pub body: String,
    pub created_at: i64,
    pub read: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<Action>,
}

pub struct Notifications {
    path: Option<PathBuf>,
    items: Mutex<Vec<Notification>>,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn clip(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

impl Notifications {
    pub fn load() -> Self {
        let path = local_app_data().ok().map(|d| {
            d.join("Arcore")
                .join(channel())
                .join("hub")
                .join("notifications.json")
        });
        let items = path
            .as_ref()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Self {
            path,
            items: Mutex::new(items),
        }
    }

    fn save(&self, items: &[Notification]) {
        let Some(path) = &self.path else { return };
        let write = || -> std::io::Result<()> {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let tmp = path.with_extension("json.tmp");
            std::fs::write(
                &tmp,
                serde_json::to_vec_pretty(items).map_err(std::io::Error::other)?,
            )?;
            std::fs::rename(&tmp, path)
        };
        // Alerts are a convenience; failing to remember one must never break the Hub.
        if let Err(e) = write() {
            eprintln!("arcore-hub event=notifications_save_failed error={e}");
        }
    }

    /// Run `f` on the list under the lock, then persist it.
    fn with<T>(&self, f: impl FnOnce(&mut Vec<Notification>) -> T) -> Result<T, String> {
        let mut items = self.items.lock().map_err(|_| "alerts unavailable")?;
        let out = f(&mut items);
        self.save(&items);
        Ok(out)
    }

    /// Add an alert, or update the one with the same `key`. An update that changes what
    /// the alert is about (its level or title) marks it unread again. A change to the body
    /// alone, such as a size that shifted a little, is shown but does not: that would make
    /// the badge reappear right after the user opened the bell.
    pub fn push(
        &self,
        key: &str,
        level: &str,
        title: &str,
        body: &str,
        action: Option<Action>,
    ) -> Result<(), String> {
        if key.is_empty() || key.len() > MAX_KEY || !LEVELS.contains(&level) {
            return Err("invalid alert".into());
        }
        let (title, body) = (clip(title, MAX_TITLE), clip(body, MAX_BODY));
        self.with(|items| {
            if let Some(n) = items.iter_mut().find(|n| n.key == key) {
                if n.level != level || n.title != title {
                    n.read = false;
                }
                n.level = level.to_owned();
                n.title = title;
                n.body = body;
                n.action = action;
                return;
            }
            let id = items.iter().map(|n| n.id).max().unwrap_or(0) + 1;
            items.insert(
                0,
                Notification {
                    id,
                    key: key.to_owned(),
                    level: level.to_owned(),
                    title,
                    body,
                    created_at: now_ms(),
                    read: false,
                    action,
                },
            );
            items.truncate(MAX_ITEMS);
        })
    }

    /// Remove the alert with this key: the condition it described has cleared.
    pub fn resolve(&self, key: &str) -> Result<(), String> {
        self.with(|items| items.retain(|n| n.key != key))
    }

    pub fn snapshot(&self) -> Value {
        let items = self.items.lock().map(|i| i.clone()).unwrap_or_default();
        let unread = items.iter().filter(|n| !n.read).count();
        json!({ "items": items, "unread": unread })
    }
}

fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

#[tauri::command]
pub fn notifications_list(store: tauri::State<'_, Notifications>) -> Value {
    store.snapshot()
}

#[tauri::command]
pub fn notifications_read_all(store: tauri::State<'_, Notifications>) -> Result<Value, String> {
    store.with(|items| items.iter_mut().for_each(|n| n.read = true))?;
    Ok(store.snapshot())
}

#[tauri::command]
pub fn notifications_dismiss(
    store: tauri::State<'_, Notifications>,
    id: u64,
) -> Result<Value, String> {
    store.with(|items| items.retain(|n| n.id != id))?;
    Ok(store.snapshot())
}

#[tauri::command]
pub fn notifications_clear(store: tauri::State<'_, Notifications>) -> Result<Value, String> {
    store.with(Vec::clear)?;
    Ok(store.snapshot())
}

/// Hub window only: report something that went wrong while the user was doing something.
#[tauri::command]
pub fn notifications_push(
    store: tauri::State<'_, Notifications>,
    key: String,
    level: String,
    title: String,
    body: String,
) -> Result<Value, String> {
    store.push(&key, &level, &title, &body, None)?;
    Ok(store.snapshot())
}

#[tauri::command]
pub fn notifications_resolve(
    store: tauri::State<'_, Notifications>,
    key: String,
) -> Result<Value, String> {
    store.resolve(&key)?;
    Ok(store.snapshot())
}

/// Check the conditions that raise alerts and update the list: today, old copies of an
/// app's database left on disk. Cheap (the runtime only lists folders), so the Hub window
/// calls it when it opens, after storage changes, and once a minute while visible.
#[tauri::command]
pub async fn refresh_alerts(
    rt: tauri::State<'_, Runtime>,
    store: tauri::State<'_, Notifications>,
) -> Result<Value, String> {
    let retired = rt.call("storage.retired", Value::Null).await?;
    let installed = rt.call("spokes.list", Value::Null).await?;
    let name_of = |id: &str| {
        installed
            .as_array()
            .and_then(|a| a.iter().find(|s| s["app_id"] == id))
            .and_then(|s| s["name"].as_str())
            .unwrap_or(id)
            .to_owned()
    };
    for entry in retired.as_array().into_iter().flatten() {
        let Some(app_id) = entry["app_id"].as_str() else {
            continue;
        };
        let key = format!("retired:{app_id}");
        let plain = entry["retired"]["plaintext"].as_u64().unwrap_or(0);
        if plain == 0 {
            store.resolve(&key)?;
            continue;
        }
        let name = name_of(app_id);
        let bytes: u64 = entry["retired"]["copies"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|c| c["encrypted"] == false)
            .filter_map(|c| c["bytes"].as_u64())
            .sum();
        store.push(
            &key,
            "warning",
            &format!(
                "{name}: {plain} unencrypted cop{} of your data still on this PC",
                if plain == 1 { "y" } else { "ies" }
            ),
            &format!(
                "{} kept from before encryption was turned on. Anyone who obtains these \
                 files can read them. Once you have checked that your encrypted data is \
                 complete, delete them in Storage & recovery.",
                human_bytes(bytes)
            ),
            Some(Action {
                kind: "storage".into(),
                label: "Review".into(),
                app_id: app_id.to_owned(),
                app_name: name,
            }),
        )?;
    }
    Ok(store.snapshot())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn store() -> Notifications {
        Notifications {
            path: None,
            items: Mutex::new(Vec::new()),
        }
    }

    #[test]
    fn the_same_key_updates_one_alert_and_resolving_removes_it() {
        let n = store();
        n.push("retired:a", "warning", "Old copy", "1 copy", None)
            .unwrap();
        n.read_all();
        n.push("retired:a", "warning", "Old copy", "1 copy", None)
            .unwrap();
        assert_eq!(n.snapshot()["items"].as_array().unwrap().len(), 1);
        assert_eq!(
            n.snapshot()["unread"],
            0,
            "an identical push does not nag again"
        );
        // A body that shifted (a size) is shown, but the user is not told again.
        n.push("retired:a", "warning", "Old copy", "2 KB", None)
            .unwrap();
        assert_eq!(n.snapshot()["items"].as_array().unwrap().len(), 1);
        assert_eq!(n.snapshot()["items"][0]["body"], "2 KB");
        assert_eq!(n.snapshot()["unread"], 0, "a body-only change stays read");
        // A different subject (the count in the title, or the level) is new news.
        n.push("retired:a", "warning", "2 old copies", "2 KB", None)
            .unwrap();
        assert_eq!(n.snapshot()["unread"], 1, "a changed title is unread again");
        n.read_all();
        n.push("retired:a", "error", "2 old copies", "2 KB", None)
            .unwrap();
        assert_eq!(n.snapshot()["unread"], 1, "a changed level is unread again");
        n.push("other", "error", "Failed", "x", None).unwrap();
        assert_eq!(n.snapshot()["items"][0]["key"], "other", "newest first");
        n.resolve("retired:a").unwrap();
        assert_eq!(n.snapshot()["items"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn invalid_alerts_are_refused_and_the_list_is_bounded() {
        let n = store();
        assert!(n.push("", "info", "t", "b", None).is_err());
        assert!(n.push("k", "fatal", "t", "b", None).is_err());
        assert!(
            n.push(&"k".repeat(MAX_KEY + 1), "info", "t", "b", None)
                .is_err()
        );
        for i in 0..MAX_ITEMS + 20 {
            n.push(&format!("k{i}"), "info", "t", "b", None).unwrap();
        }
        assert_eq!(n.snapshot()["items"].as_array().unwrap().len(), MAX_ITEMS);
        n.push("long", "info", &"t".repeat(5000), &"b".repeat(5000), None)
            .unwrap();
        let first = &n.snapshot()["items"][0];
        assert_eq!(first["title"].as_str().unwrap().chars().count(), MAX_TITLE);
        assert_eq!(first["body"].as_str().unwrap().chars().count(), MAX_BODY);
    }

    #[test]
    fn sizes_read_naturally() {
        assert_eq!(human_bytes(0), "0 B");
        assert_eq!(human_bytes(2048), "2.0 KB");
        assert_eq!(human_bytes(5 * 1024 * 1024), "5.0 MB");
    }

    impl Notifications {
        fn read_all(&self) {
            self.with(|items| items.iter_mut().for_each(|n| n.read = true))
                .unwrap();
        }
    }
}
