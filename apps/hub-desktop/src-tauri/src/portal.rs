//! The portal: a small trusted Hub window for moving between apps (PRT-01..03).
//!
//! It lists installed apps with live state, opens or focuses one or several at once,
//! closes app windows, and keeps named groups of apps. It opens from a system-wide
//! shortcut, the tray icon, or the Hub window, and hides again when it loses focus.
//! It never shows spoke content and holds only Hub permissions (capabilities/hub.json).

use crate::{Runtime, Spokes, open_spoke_inner};
use arcore_hub_runtime::channel;
use arcore_windows_platform::local_app_data;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder, WindowEvent};
use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Modifiers, Shortcut, ShortcutState};

pub const PORTAL_LABEL: &str = "portal";
const MAX_GROUPS: usize = 32;
const MAX_GROUP_APPS: usize = 16;

/// Shortcut candidates, in order of preference. The first one Windows lets us
/// register opens the portal; another program may already own a combination.
fn candidates() -> [(Shortcut, &'static str); 2] {
    [
        (
            Shortcut::new(Some(Modifiers::CONTROL | Modifiers::ALT), Code::Space),
            "Ctrl+Alt+Space",
        ),
        (
            Shortcut::new(Some(Modifiers::CONTROL | Modifiers::ALT), Code::KeyH),
            "Ctrl+Alt+H",
        ),
    ]
}

/// The registered portal shortcut, or why none could be registered.
pub struct ShortcutStatus(Mutex<Result<&'static str, String>>);

impl Default for ShortcutStatus {
    fn default() -> Self {
        Self(Mutex::new(Err("not registered yet".into())))
    }
}

/// Named app groups, kept in the Hub's own (non-sensitive) settings folder.
pub struct Groups {
    path: Option<PathBuf>,
    map: Mutex<BTreeMap<String, Vec<String>>>,
}

impl Groups {
    pub fn load() -> Self {
        let path = local_app_data().ok().map(|d| {
            d.join("Arcore")
                .join(channel())
                .join("hub")
                .join("groups.json")
        });
        let map = path
            .as_ref()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Self {
            path,
            map: Mutex::new(map),
        }
    }

    fn save(&self, map: &BTreeMap<String, Vec<String>>) -> Result<(), String> {
        let Some(path) = &self.path else {
            return Err("no settings folder".into());
        };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let tmp = path.with_extension("json.tmp");
        let bytes = serde_json::to_vec_pretty(map).map_err(|e| e.to_string())?;
        std::fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, path).map_err(|e| e.to_string())
    }
}

/// Create the hidden portal window, the tray icon, and the shortcut.
pub fn setup(app: &tauri::App) -> tauri::Result<()> {
    let portal =
        WebviewWindowBuilder::new(app, PORTAL_LABEL, WebviewUrl::App("portal.html".into()))
            .title("ArcoreHub portal")
            .inner_size(540.0, 620.0)
            .resizable(false)
            .decorations(false)
            .always_on_top(true)
            .skip_taskbar(true)
            .visible(false)
            .center()
            .build()?;
    let handle = portal.clone();
    portal.on_window_event(move |e| {
        if matches!(e, WindowEvent::Focused(false)) {
            let _ = handle.hide();
        }
    });

    let wanted: Vec<Shortcut> = candidates().iter().map(|(s, _)| *s).collect();
    app.handle().plugin(
        tauri_plugin_global_shortcut::Builder::new()
            .with_handler(move |app, sc, event| {
                if wanted.contains(sc) && event.state() == ShortcutState::Pressed {
                    toggle_portal(app);
                }
            })
            .build(),
    )?;
    let mut status = Err(String::new());
    let mut taken = Vec::new();
    for (sc, text) in candidates() {
        match app.global_shortcut().register(sc) {
            Ok(()) => {
                status = Ok(text);
                break;
            }
            Err(_) => taken.push(text),
        }
    }
    if status.is_err() {
        status = Err(format!(
            "{} are used by other programs; open the portal from the tray icon instead.",
            taken.join(" and ")
        ));
    }
    let key = status.as_ref().ok().copied();
    if let Ok(mut s) = app.state::<ShortcutStatus>().0.lock() {
        *s = status;
    }

    let open = MenuItem::with_id(app, "portal", "Open portal", true, key)?;
    let show = MenuItem::with_id(app, "hub", "Show ArcoreHub", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit ArcoreHub", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open, &show, &quit])?;
    let mut tray = TrayIconBuilder::with_id("arcore-hub")
        .tooltip(key.map_or_else(
            || "ArcoreHub".to_owned(),
            |k| format!("ArcoreHub · {k} opens the portal"),
        ))
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "portal" => toggle_portal(app),
            "hub" => show_main(app),
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                toggle_portal(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;

    Ok(())
}

pub fn toggle_portal(app: &AppHandle) {
    let Some(w) = app.get_webview_window(PORTAL_LABEL) else {
        return;
    };
    if w.is_visible().unwrap_or(false) {
        let _ = w.hide();
    } else {
        let _ = w.center();
        let _ = w.show();
        let _ = w.set_focus();
        let _ = w.eval("window.dispatchEvent(new Event('portal-shown'))");
    }
}

pub fn show_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

/// Installed apps with live state: window open, service running, active jobs.
#[tauri::command]
pub async fn hub_state(
    rt: tauri::State<'_, Runtime>,
    spokes: tauri::State<'_, Spokes>,
) -> Result<Value, String> {
    let list = rt.call("spokes.list", Value::Null).await?;
    let live = rt.call("apps.state", Value::Null).await?;
    let open = spokes.open_apps();
    let apps: Vec<Value> = list
        .as_array()
        .map(|a| {
            a.iter()
                .map(|s| {
                    let id = s["app_id"].as_str().unwrap_or_default();
                    let state = live
                        .as_array()
                        .and_then(|l| l.iter().find(|x| x["app_id"] == id))
                        .cloned()
                        .unwrap_or(Value::Null);
                    json!({
                        "app_id": id,
                        "name": s["name"],
                        "description": s["description"],
                        "version": s["version"],
                        "open": open.iter().any(|o| o == id),
                        "service_running": state["service_running"].as_bool().unwrap_or(false),
                        "active_jobs": state["active_jobs"].as_u64().unwrap_or(0),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(json!(apps))
}

/// Open (or focus) several apps. Reports the ones that failed, opening the rest.
#[tauri::command]
pub async fn open_spokes(app: AppHandle, app_ids: Vec<String>) -> Result<(), String> {
    if app_ids.len() > MAX_GROUP_APPS {
        return Err(format!("open at most {MAX_GROUP_APPS} apps at once"));
    }
    let mut failed = Vec::new();
    for id in &app_ids {
        if let Err(e) = open_spoke_inner(&app, id).await {
            failed.push(e);
        }
    }
    if failed.is_empty() {
        Ok(())
    } else {
        Err(failed.join("\n"))
    }
}

/// Close an app's window. Its backend and jobs keep their own lifetimes.
#[tauri::command]
pub fn close_spoke(
    app: AppHandle,
    spokes: tauri::State<'_, Spokes>,
    app_id: String,
) -> Result<(), String> {
    match spokes
        .label_for(&app_id)
        .and_then(|l| app.get_webview_window(&l))
    {
        Some(w) => w.close().map_err(|e| e.to_string()),
        None => Ok(()),
    }
}

#[tauri::command]
pub fn show_portal(app: AppHandle) {
    if !app
        .get_webview_window(PORTAL_LABEL)
        .and_then(|w| w.is_visible().ok())
        .unwrap_or(false)
    {
        toggle_portal(&app);
    }
}

#[tauri::command]
pub fn hide_portal(app: AppHandle) {
    if let Some(w) = app.get_webview_window(PORTAL_LABEL) {
        let _ = w.hide();
    }
}

/// The portal's shortcut (or why none could be registered) and whether it is showing.
#[tauri::command]
pub fn portal_status(app: AppHandle, status: tauri::State<'_, ShortcutStatus>) -> Value {
    let visible = app
        .get_webview_window(PORTAL_LABEL)
        .and_then(|w| w.is_visible().ok())
        .unwrap_or(false);
    let (shortcut, error) = match status.0.lock().map(|s| s.clone()) {
        Ok(Ok(key)) => (Some(key), None),
        Ok(Err(e)) => (None, Some(e)),
        Err(_) => (None, Some("unavailable".to_owned())),
    };
    json!({ "shortcut": shortcut, "registered": shortcut.is_some(), "error": error, "visible": visible })
}

#[tauri::command]
pub fn list_groups(groups: tauri::State<'_, Groups>) -> Result<Value, String> {
    let map = groups.map.lock().map_err(|_| "groups unavailable")?;
    Ok(json!(
        map.iter()
            .map(|(name, apps)| json!({ "name": name, "app_ids": apps }))
            .collect::<Vec<_>>()
    ))
}

fn valid_group_name(name: &str) -> bool {
    let n = name.trim();
    !n.is_empty() && n.chars().count() <= 40 && !n.chars().any(char::is_control)
}

#[tauri::command]
pub fn save_group(
    groups: tauri::State<'_, Groups>,
    name: String,
    app_ids: Vec<String>,
) -> Result<(), String> {
    if !valid_group_name(&name) {
        return Err("Group names are 1-40 characters.".into());
    }
    if app_ids.is_empty() || app_ids.len() > MAX_GROUP_APPS {
        return Err(format!("A group holds 1-{MAX_GROUP_APPS} apps."));
    }
    if app_ids
        .iter()
        .any(|a| a.len() > 128 || a.chars().any(char::is_control))
    {
        return Err("invalid app id".into());
    }
    let mut map = groups.map.lock().map_err(|_| "groups unavailable")?;
    let name = name.trim().to_owned();
    if !map.contains_key(&name) && map.len() >= MAX_GROUPS {
        return Err(format!("At most {MAX_GROUPS} groups."));
    }
    let mut next = map.clone();
    next.insert(name, app_ids);
    groups.save(&next)?;
    *map = next;
    Ok(())
}

#[tauri::command]
pub fn delete_group(groups: tauri::State<'_, Groups>, name: String) -> Result<(), String> {
    let mut map = groups.map.lock().map_err(|_| "groups unavailable")?;
    let mut next = map.clone();
    next.remove(name.trim());
    groups.save(&next)?;
    *map = next;
    Ok(())
}
