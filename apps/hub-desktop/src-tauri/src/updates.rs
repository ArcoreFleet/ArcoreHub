//! Non-secret user preferences only. Selecting a channel never activates a package.
use arcore_protocol::updates::ReleaseChannel;
use arcore_windows_platform::local_app_data;
use serde_json::{Value, json};
use std::{collections::BTreeMap, io::Write, path::PathBuf, sync::Mutex};

#[derive(Default)]
pub struct Preferences(Mutex<()>);

fn path() -> Result<PathBuf, String> {
    Ok(local_app_data()
        .map_err(|e| e.to_string())?
        .join("Arcore")
        .join(arcore_hub_runtime::channel())
        .join("hub")
        .join("release-channels.json"))
}
fn read(path: &std::path::Path) -> Result<BTreeMap<String, ReleaseChannel>, String> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|_| "Release preferences are damaged; keep the file for recovery.".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(e) => Err(e.to_string()),
    }
}

#[tauri::command]
pub fn release_preferences(preferences: tauri::State<'_, Preferences>) -> Result<Value, String> {
    let _guard = preferences
        .0
        .lock()
        .map_err(|_| "preferences unavailable")?;
    Ok(json!(read(&path()?)?))
}

#[tauri::command]
pub async fn set_release_channel(
    preferences: tauri::State<'_, Preferences>,
    rt: tauri::State<'_, crate::Runtime>,
    app_id: String,
    channel: ReleaseChannel,
) -> Result<(), String> {
    let installed = rt.call("spokes.list", Value::Null).await?;
    if !installed.as_array().is_some_and(|items| {
        items
            .iter()
            .any(|s| s["app_id"].as_str() == Some(app_id.as_str()))
    }) {
        return Err("Select an installed app.".into());
    }
    let _guard = preferences
        .0
        .lock()
        .map_err(|_| "preferences unavailable")?;
    let path = path()?;
    let mut values = read(&path)?;
    values.insert(app_id, channel);
    let parent = path.parent().ok_or("settings directory unavailable")?;
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let temporary = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&temporary)
        .map_err(|e| e.to_string())?;
    file.write_all(&serde_json::to_vec_pretty(&values).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    file.sync_all().map_err(|e| e.to_string())?;
    drop(file);
    std::fs::rename(temporary, path).map_err(|e| e.to_string())
}
