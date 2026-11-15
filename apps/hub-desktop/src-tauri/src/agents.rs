//! Agent (MCP) controls in the portal: approval requests, the activity log with
//! Undo, remembered grants, and client setup (MCP-04..06). Hub windows only.
//!
//! The runtime decides and records; these commands only relay the user's answers.
//! A watcher shows the portal on its Agents tab whenever a new approval request
//! arrives, so a waiting agent is never left unanswered without the user seeing it.

use crate::Runtime;
use crate::portal::PORTAL_LABEL;
use arcore_hub_runtime::MCP_EXE;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::time::Duration;
use tauri::{AppHandle, Manager};

const WATCH_EVERY: Duration = Duration::from_millis(1500);
const DECISIONS: &[&str] = &["allow_once", "allow_always", "deny", "deny_always"];

#[tauri::command]
pub async fn mcp_pending(rt: tauri::State<'_, Runtime>) -> Result<Value, String> {
    rt.call("mcp.pending", Value::Null).await
}

#[tauri::command]
pub async fn mcp_decide(
    rt: tauri::State<'_, Runtime>,
    id: u64,
    decision: String,
) -> Result<Value, String> {
    if !DECISIONS.contains(&decision.as_str()) {
        return Err("unknown decision".into());
    }
    rt.call("mcp.decide", json!({ "id": id, "decision": decision }))
        .await
}

#[tauri::command]
pub async fn mcp_activity(rt: tauri::State<'_, Runtime>) -> Result<Value, String> {
    rt.call("mcp.activity", json!({ "limit": 100 })).await
}

#[tauri::command]
pub async fn mcp_undo(rt: tauri::State<'_, Runtime>, call_id: i64) -> Result<Value, String> {
    rt.call("mcp.undo", json!({ "call_id": call_id })).await
}

#[tauri::command]
pub async fn mcp_grants(rt: tauri::State<'_, Runtime>) -> Result<Value, String> {
    rt.call("mcp.grants", Value::Null).await
}

#[tauri::command]
pub async fn mcp_revoke(rt: tauri::State<'_, Runtime>, tool: String) -> Result<Value, String> {
    rt.call("mcp.revoke", json!({ "tool": tool })).await
}

/// Where the MCP bridge lives and how to register it with a client.
#[tauri::command]
pub fn mcp_setup() -> Result<Value, String> {
    let exe = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .parent()
        .ok_or("no install folder")?
        .join(MCP_EXE);
    let path = exe.display().to_string();
    let config = json!({ "mcpServers": { "arcorehub": { "command": path, "args": [] } } });
    Ok(json!({
        "path": path,
        "installed": exe.is_file(),
        "config": serde_json::to_string_pretty(&config).unwrap_or_default(),
        "claude_code": format!("claude mcp add arcorehub -- \"{path}\""),
    }))
}

/// Show the portal on its Agents tab when an approval request appears.
pub fn watch(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let mut seen = BTreeSet::new();
        loop {
            tokio::time::sleep(WATCH_EVERY).await;
            let pending = match app
                .state::<Runtime>()
                .call("mcp.pending", Value::Null)
                .await
            {
                Ok(v) => v,
                Err(_) => continue,
            };
            let ids: BTreeSet<u64> = pending
                .as_array()
                .map(|a| a.iter().filter_map(|p| p["id"].as_u64()).collect())
                .unwrap_or_default();
            let fresh = ids.difference(&seen).next().is_some();
            seen = ids;
            if fresh && let Some(w) = app.get_webview_window(PORTAL_LABEL) {
                let _ = w.center();
                let _ = w.show();
                let _ = w.set_focus();
                let _ = w.eval("window.dispatchEvent(new Event('portal-approval'))");
            }
        }
    });
}
