//! Recovery operations use a dedicated connection and are never automatically
//! retried: a lost reply can follow a successful activation. Reload status instead.
use crate::describe;
use arcore_hub_runtime::client::connect_or_start;
use arcore_windows_platform::PeerPolicy;
use serde_json::Value;
use tauri_plugin_dialog::DialogExt;

#[tauri::command]
pub async fn protection_request(
    window: tauri::WebviewWindow,
    action: String,
    payload: Value,
) -> Result<Value, String> {
    if window.label() != "main" {
        return Err("Only Hub settings may manage recovery.".into());
    }
    if !matches!(
        action.as_str(),
        "status" | "begin" | "cancel" | "enable" | "standard" | "recover" | "cleanup"
    ) {
        return Err("Unknown protection action.".into());
    }
    if payload.to_string().len() > 4096 {
        return Err("Protection request is too large.".into());
    }
    let policy = PeerPolicy::siblings_of_current_exe().map_err(|e| e.to_string())?;
    let mut client = connect_or_start(&policy, "arcore-hub-recovery")
        .await
        .map_err(|e| describe(&e))?;
    client.request_with_deadline(&format!("protection.{action}"),payload,std::time::Duration::from_secs(120))
        .await.map_err(|e| format!("{e}. If the connection was interrupted, reload protection settings before trying again."))
}

#[tauri::command]
pub async fn save_recovery_key(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    recovery_key: String,
) -> Result<bool, String> {
    if window.label() != "main" {
        return Err("Only Hub settings may save a recovery key.".into());
    }
    let key = arcore_storage::recovery::RecoveryKey::parse(&recovery_key)
        .map_err(|_| "Invalid recovery key.")?;
    tauri::async_runtime::spawn_blocking(move || {
        let Some(path) = app.dialog().file().set_title("Save your recovery key separately from your backups")
            .set_file_name("ArcoreHub-recovery-key.txt").blocking_save_file() else { return Ok(false); };
        let path = path.into_path().map_err(|_| "Choose a local file.")?;
        // Never overwrite an existing key file, even if the system dialog accepted
        // overwrite: an older backup may still depend on that older key.
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new().create_new(true).write(true).open(path)
            .map_err(|_| "Could not create the file. Choose a new filename; existing key files are never overwritten.")?;
        file.write_all(key.export().as_bytes()).map_err(|_| "Could not save the recovery key.")?;
        file.sync_all().map_err(|_| "Could not flush the recovery key to disk.")?;
        Ok(true)
    }).await.map_err(|_| "Recovery key save failed.".to_string())?
}
