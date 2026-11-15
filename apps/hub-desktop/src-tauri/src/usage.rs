//! Space used by Hub apps, for the Storage card (`storage.usage` in the runtime).
//!
//! Measuring walks every app's folders, so it uses its own short-lived connection like
//! the recovery screens do: a slow walk can never hold up the Hub's shared connection
//! that every window uses. It only reads, so repeating it is always safe.

use crate::describe;
use arcore_hub_runtime::client::connect_or_start;
use arcore_windows_platform::PeerPolicy;
use serde_json::{Value, json};
use std::time::Duration;

/// Hub window only (capabilities/hub.json). `fresh` skips the runtime's 20-second cache.
#[tauri::command]
pub async fn storage_usage(fresh: Option<bool>) -> Result<Value, String> {
    let policy = PeerPolicy::siblings_of_current_exe().map_err(|e| e.to_string())?;
    let mut client = connect_or_start(&policy, "arcore-hub-usage")
        .await
        .map_err(|e| describe(&e))?;
    client
        .request_with_deadline(
            "storage.usage",
            json!({ "fresh": fresh.unwrap_or(false) }),
            Duration::from_secs(30),
        )
        .await
        .map_err(|e| e.to_string())
}
