//! The Server card: which authority this Hub is enrolled with (TRUST-02, SRV-11 first
//! part). Hub windows only.
//!
//! Profiles reach the runtime only from a file the user chose in the Hub window, or
//! one Windows opened ArcoreHub with (the future `.arcoreprofile` file association),
//! and only after the user confirms the preview. The runtime verifies everything; this
//! module only relays.

use crate::Runtime;
use serde_json::{Value, json};
use std::sync::Mutex;

const MAX_PROFILE_BYTES: u64 = 64 * 1024;

/// A profile ArcoreHub was started with (`ArcoreHub.exe <file>.arcoreprofile`),
/// waiting for the Hub window to show its confirmation.
#[derive(Default)]
pub struct PendingProfile(Mutex<Option<String>>);

impl PendingProfile {
    /// Read a profile path from the command line, if one was given.
    pub fn from_args() -> Self {
        let text = std::env::args()
            .skip(1)
            .find(|a| a.to_ascii_lowercase().ends_with(".arcoreprofile"))
            .and_then(|path| {
                let meta = std::fs::metadata(&path).ok()?;
                (meta.is_file() && meta.len() <= MAX_PROFILE_BYTES)
                    .then(|| std::fs::read_to_string(&path).ok())
                    .flatten()
            });
        Self(Mutex::new(text))
    }
}

fn check_size(profile: &str) -> Result<(), String> {
    if profile.len() as u64 > MAX_PROFILE_BYTES {
        return Err("That file is too large to be an ArcoreHub profile.".into());
    }
    Ok(())
}

#[tauri::command]
pub async fn authority_status(rt: tauri::State<'_, Runtime>) -> Result<Value, String> {
    rt.call("authority.status", Value::Null).await
}

#[tauri::command]
pub async fn authority_preview(
    rt: tauri::State<'_, Runtime>,
    profile: String,
) -> Result<Value, String> {
    check_size(&profile)?;
    rt.call("authority.preview", json!({ "profile": profile }))
        .await
}

#[tauri::command]
pub async fn authority_import(
    rt: tauri::State<'_, Runtime>,
    profile: String,
    replace: bool,
) -> Result<Value, String> {
    check_size(&profile)?;
    rt.call(
        "authority.import",
        json!({ "profile": profile, "replace": replace }),
    )
    .await
}

#[tauri::command]
pub async fn authority_check(rt: tauri::State<'_, Runtime>) -> Result<Value, String> {
    rt.call("authority.check", Value::Null).await
}

#[tauri::command]
pub async fn authority_refresh(rt: tauri::State<'_, Runtime>) -> Result<Value, String> {
    rt.call("authority.refresh", Value::Null).await
}

#[tauri::command]
pub async fn authority_remove(rt: tauri::State<'_, Runtime>) -> Result<Value, String> {
    rt.call("authority.remove", Value::Null).await
}

/// The profile ArcoreHub was started with, handed over once.
#[tauri::command]
pub fn pending_profile(pending: tauri::State<'_, PendingProfile>) -> Option<String> {
    pending.0.lock().ok().and_then(|mut p| p.take())
}
