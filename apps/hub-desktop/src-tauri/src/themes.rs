use crate::Spokes;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::PathBuf, sync::Mutex};
use tauri::{AppHandle, Manager};

#[derive(Clone, Copy, Default, Serialize, Deserialize, PartialEq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    #[default]
    Dark,
    Light,
}
impl Theme {
    fn native(self) -> tauri::Theme {
        match self {
            Self::Dark => tauri::Theme::Dark,
            Self::Light => tauri::Theme::Light,
        }
    }
}
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Preferences {
    master: Theme,
    apps: BTreeMap<String, Theme>,
}
impl Preferences {
    fn snapshot(&self, id: &str) -> Value {
        json!({"master":self.master,"preference":self.apps.get(id).map(|t|json!(t)).unwrap_or(json!("hub")),"resolved":self.apps.get(id).copied().unwrap_or(self.master)})
    }
}
pub struct Themes {
    path: Option<PathBuf>,
    prefs: Mutex<Preferences>,
}
impl Themes {
    pub fn load() -> Self {
        let path = arcore_windows_platform::local_app_data().ok().map(|p| {
            p.join("Arcore")
                .join(arcore_hub_runtime::channel())
                .join("themes.json")
        });
        let prefs = path
            .as_ref()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Self {
            path,
            prefs: Mutex::new(prefs),
        }
    }
    pub fn snapshot(&self, id: &str) -> Value {
        // Preferences stay readable even if a writer panicked while holding the lock.
        self.prefs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .snapshot(id)
    }
    pub fn native(&self, id: &str) -> tauri::Theme {
        let p = self
            .prefs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        p.apps.get(id).copied().unwrap_or(p.master).native()
    }
    fn change(&self, id: Option<&str>, choice: &str) -> Result<Value, String> {
        let mut guard = self
            .prefs
            .lock()
            .map_err(|_| "Theme settings unavailable")?;
        let mut p = guard.clone();
        let theme = match choice {
            "light" => Some(Theme::Light),
            "dark" => Some(Theme::Dark),
            "hub" if id.is_some() => None,
            _ => return Err("Choose light, dark, or follow Hub for an app".into()),
        };
        if let Some(id) = id {
            if let Some(t) = theme {
                p.apps.insert(id.into(), t);
            } else {
                p.apps.remove(id);
            }
        } else {
            p.master = theme.ok_or("Choose light or dark for the Hub")?;
        }
        let path = self
            .path
            .as_ref()
            .ok_or("Theme settings folder unavailable")?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let temp = path.with_extension("tmp");
        let encoded = serde_json::to_vec(&p).map_err(|e| e.to_string())?;
        std::fs::write(&temp, encoded).map_err(|e| e.to_string())?;
        std::fs::rename(temp, path).map_err(|e| e.to_string())?;
        let result = p.snapshot(id.unwrap_or(""));
        *guard = p;
        Ok(result)
    }
}
fn broadcast(app: &AppHandle) {
    let themes = app.state::<Themes>();
    let spokes = app.state::<Spokes>();
    for (label, win) in app.webview_windows() {
        let id = spokes.app_for(&label);
        if id.is_none() && !matches!(label.as_str(), "main" | "portal") {
            continue;
        }
        let state = themes.snapshot(id.as_deref().unwrap_or(""));
        let _ = win.set_theme(Some(themes.native(id.as_deref().unwrap_or(""))));
        let _ = win.eval(format!(
            "window.dispatchEvent(new CustomEvent('arcore-theme-changed',{{detail:{state}}}));"
        ));
    }
}
#[tauri::command]
pub fn hub_theme(app: AppHandle, choice: Option<String>) -> Result<Value, String> {
    let state = app.state::<Themes>();
    if let Some(choice) = choice {
        state.change(None, &choice)?;
        broadcast(&app);
    }
    Ok(state.snapshot(""))
}
pub fn spoke_theme(app: &AppHandle, id: &str, args: &Value) -> Result<Value, String> {
    let state = app.state::<Themes>();
    if let Some(choice) = args.get("preference") {
        state.change(Some(id), choice.as_str().ok_or("Invalid theme preference")?)?;
        broadcast(app);
    }
    Ok(state.snapshot(id))
}
pub fn initialization(state: Value) -> String {
    format!(
        r#"window.__ARCORE_THEME__={state};(()=>{{const apply=()=>{{if(!document.documentElement)return false;document.documentElement.dataset.theme=window.__ARCORE_THEME__.resolved;document.documentElement.style.colorScheme=window.__ARCORE_THEME__.resolved;return true;}};if(!apply()){{const observer=new MutationObserver(()=>{{if(apply())observer.disconnect();}});observer.observe(document,{{childList:true,subtree:true}});}}}})();"#
    )
}
#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    #[test]
    fn inheritance_preserves_overrides() {
        let mut p = Preferences::default();
        assert_eq!(p.snapshot("notes")["resolved"], "dark");
        p.apps.insert("notes".into(), Theme::Light);
        p.master = Theme::Light;
        assert_eq!(p.snapshot("tasks")["resolved"], "light");
        p.master = Theme::Dark;
        assert_eq!(p.snapshot("notes")["resolved"], "light");
        assert_eq!(p.snapshot("tasks")["resolved"], "dark");
        let encoded = serde_json::to_vec(&p).unwrap();
        let mut restored: Preferences = serde_json::from_slice(&encoded).unwrap();
        restored.apps.remove("notes");
        assert_eq!(restored.snapshot("notes")["preference"], "hub");
        assert_eq!(restored.snapshot("notes")["resolved"], "dark");
    }
}
