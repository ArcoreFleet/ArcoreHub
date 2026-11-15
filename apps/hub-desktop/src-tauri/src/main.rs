// No console window in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! ArcoreHub desktop interface and capability broker (HUB-01, HUB-02, HUB-04, SEC-01..04).
//!
//! The Hub never touches spoke data or credentials directly; it is a client of the
//! internal runtime, which it starts or reconnects to automatically.
//!
//! Spoke isolation:
//! - Each spoke opens in its own window labelled `spoke-<n>`. The label-to-app mapping
//!   lives only in native code, so spoke JavaScript cannot choose its identity (SEC-01).
//! - Spoke windows hold only the `spoke_call` permission; Hub commands are granted to
//!   the `main` window alone (SEC-02, capabilities/*.json).
//! - Spoke pages come from the `spoke` protocol, which serves only the requesting
//!   window's own package, with a strict CSP. Each spoke gets its own WebView2 data
//!   directory, navigation is pinned to the spoke origin, and new windows are refused
//!   (SEC-03).
//! - The runtime revalidates every delegated call against policy (SEC-04).
//! - Requests under a spoke's declared service routes (for example `/api/`) are
//!   forwarded to the runtime, which relays them to that spoke's own native service.
//!   Cookies and origin headers are stripped on the way in, and security headers are
//!   replaced on the way out, so a service cannot loosen its window's policy.

mod agents;
mod enrollment;
mod http;
mod notifications;
mod portal;
mod protection;
mod sdk;
mod themes;
mod updates;
mod usage;

use arcore_hub_runtime::channel;
use arcore_hub_runtime::client::{ConnectError, RuntimeClient, connect_or_start};
use arcore_windows_platform::{PeerPolicy, local_app_data};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Mutex as StdMutex;
use std::sync::atomic::{AtomicU64, Ordering};
use tauri::http::{Response as HttpResponse, StatusCode, header};
use tauri::webview::NewWindowResponse;
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder, WindowEvent};
use tokio::sync::Mutex;

const SPOKE_SCHEME: &str = "spoke";
const SPOKE_HOST: &str = "spoke.localhost";
/// Operations a spoke page may request. Everything else is refused before reaching
/// the runtime, and the runtime checks again.
const SPOKE_OPS: &[&str] = &[
    "storage.query",
    "storage.execute",
    "jobs.submit",
    "jobs.get",
    "jobs.list",
    "jobs.cancel",
];
/// `connect-src 'self'` lets a page reach its own service routes; the spoke origin is
/// served only by this process, so `'self'` never means the network.
pub(crate) const SPOKE_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data: blob:; font-src 'self'; connect-src 'self' ipc: http://ipc.localhost; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'";

#[derive(Default)]
pub(crate) struct Runtime(Mutex<Option<RuntimeClient>>);

/// A registered spoke window: which app it shows and which paths its service owns.
#[derive(Clone)]
pub(crate) struct SpokeWindow {
    pub app_id: String,
    pub service_routes: Vec<String>,
}

impl SpokeWindow {
    pub fn routes_to_service(&self, path: &str) -> bool {
        self.service_routes
            .iter()
            .any(|r| path.starts_with(r.as_str()))
    }
}

/// Native registry of spoke windows: window label -> app.
#[derive(Default)]
pub(crate) struct Spokes {
    by_label: StdMutex<HashMap<String, SpokeWindow>>,
    next: AtomicU64,
}

impl Spokes {
    fn window(&self, label: &str) -> Option<SpokeWindow> {
        self.by_label.lock().ok()?.get(label).cloned()
    }

    fn app_for(&self, label: &str) -> Option<String> {
        self.window(label).map(|w| w.app_id)
    }

    /// App ids that currently have a window.
    pub(crate) fn open_apps(&self) -> Vec<String> {
        self.by_label
            .lock()
            .map(|m| m.values().map(|w| w.app_id.clone()).collect())
            .unwrap_or_default()
    }

    pub(crate) fn label_for(&self, app_id: &str) -> Option<String> {
        let map = self.by_label.lock().ok()?;
        map.iter()
            .find(|(_, w)| w.app_id == app_id)
            .map(|(l, _)| l.clone())
    }
}

/// User-facing message for a connection failure (HUB-04).
fn describe(e: &ConnectError) -> String {
    match e {
        ConnectError::Handshake(_) => {
            "ArcoreHub and its runtime are different versions. Reinstall or update ArcoreHub.".into()
        }
        ConnectError::Untrusted(_) => {
            "Another program is impersonating the ArcoreHub runtime. Restart Windows; if this persists, contact support.".into()
        }
        ConnectError::Spawn { .. } => {
            "The ArcoreHub runtime is missing or could not start. Reinstall ArcoreHub.".into()
        }
        other => format!("Could not reach the ArcoreHub runtime: {other}"),
    }
}

/// Whether sending `op` again after a lost connection is harmless. A lost connection
/// does not say whether the runtime already acted: a repeated write could be applied
/// twice (a second row, a second job). Only reads, and writes that carry an
/// idempotency key, are repeated; everything else reports the uncertainty instead.
pub(crate) fn is_retry_safe(op: &str, payload: &Value) -> bool {
    match op {
        "runtime.ping" | "runtime.status" | "spokes.list" | "apps.state" | "spoke.asset"
        | "storage.retired" | "mcp.pending" | "mcp.activity" | "mcp.grants"
        | "authority.status" | "authority.preview" | "authority.check" => true,
        "spoke.delegate" => match payload["op"].as_str() {
            Some("storage.query" | "jobs.get" | "jobs.list") => true,
            Some("jobs.submit") => payload["args"]["idempotency_key"].is_string(),
            _ => false,
        },
        _ => false,
    }
}

impl Runtime {
    /// Send one request, connecting (and starting the runtime) if needed. If the
    /// existing connection was lost (the runtime restarted), reconnects and repeats the
    /// request only when [`is_retry_safe`]; otherwise the caller is told the outcome
    /// is unknown and the next call reconnects.
    pub(crate) async fn call(&self, op: &str, payload: Value) -> Result<Value, String> {
        let retry_safe = is_retry_safe(op, &payload);
        let mut guard = self.0.lock().await;
        for attempt in 0..2 {
            if guard.is_none() {
                let policy = PeerPolicy::siblings_of_current_exe().map_err(|e| e.to_string())?;
                *guard = Some(
                    connect_or_start(&policy, "arcore-hub")
                        .await
                        .map_err(|e| describe(&e))?,
                );
            }
            let Some(client) = guard.as_mut() else {
                continue;
            };
            match client.request(op, payload.clone()).await {
                Ok(v) => return Ok(v),
                Err(e) if e.is_connection_lost() && attempt == 0 && retry_safe => *guard = None,
                Err(e) if e.is_connection_lost() => {
                    *guard = None; // The next call starts on a fresh connection.
                    return Err(
                        "The connection to the ArcoreHub runtime was lost before it replied, so it is not known whether this change was applied. Check the current state, then try again if needed."
                            .into(),
                    );
                }
                Err(e) => return Err(e.to_string()),
            }
        }
        Err("The ArcoreHub runtime connection was lost.".into())
    }
}

#[tauri::command]
async fn runtime_status(rt: tauri::State<'_, Runtime>) -> Result<Value, String> {
    rt.call("runtime.status", Value::Null).await
}

#[tauri::command]
async fn list_spokes(rt: tauri::State<'_, Runtime>) -> Result<Value, String> {
    rt.call("spokes.list", Value::Null).await
}

/// Open (or focus) a spoke window. Hub window only (capabilities/hub.json).
#[tauri::command]
async fn open_spoke(app: AppHandle, app_id: String) -> Result<(), String> {
    open_spoke_inner(&app, &app_id).await
}

/// Open (or focus) one app's window. Shared by the Hub window and the portal.
pub(crate) async fn open_spoke_inner(app: &AppHandle, app_id: &str) -> Result<(), String> {
    let rt = app.state::<Runtime>();
    let spokes = app.state::<Spokes>();
    let app_id = app_id.to_owned();
    let list = rt.call("spokes.list", Value::Null).await?;
    let Some(entry) = list
        .as_array()
        .and_then(|a| a.iter().find(|s| s["app_id"] == app_id.as_str()))
    else {
        return Err("That app is not installed.".into());
    };
    let title = entry["name"].as_str().unwrap_or("Spoke").to_owned();
    let service_routes: Vec<String> = entry["service_routes"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|r| r.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();

    if let Some(win) = spokes
        .label_for(&app_id)
        .and_then(|l| app.get_webview_window(&l))
    {
        return win.set_focus().map_err(|e| e.to_string());
    }

    let label = format!("spoke-{}", spokes.next.fetch_add(1, Ordering::SeqCst));
    spokes
        .by_label
        .lock()
        .map_err(|_| "spoke registry unavailable")?
        .insert(
            label.clone(),
            SpokeWindow {
                app_id: app_id.clone(),
                service_routes,
            },
        );

    let data_dir = local_app_data()
        .map_err(|e| e.to_string())?
        .join("Arcore")
        .join(channel())
        .join("webview")
        .join(&app_id);
    let url = format!("http://{SPOKE_HOST}/")
        .parse()
        .map_err(|e| format!("{e}"))?;
    let built = WebviewWindowBuilder::new(app, &label, WebviewUrl::CustomProtocol(url))
        .title(format!("{title} · ArcoreHub"))
        .inner_size(820.0, 640.0)
        .min_inner_size(420.0, 320.0)
        .data_directory(data_dir)
        .theme(Some(app.state::<themes::Themes>().native(&app_id)))
        .initialization_script(themes::initialization(
            app.state::<themes::Themes>().snapshot(&app_id),
        ))
        .on_navigation(|url| url.scheme() == "http" && url.host_str() == Some(SPOKE_HOST))
        .on_new_window(|_, _| NewWindowResponse::Deny)
        .build();
    match built {
        Ok(win) => {
            let handle = app.clone();
            let closed_label = label.clone();
            win.on_window_event(move |e| {
                if matches!(e, WindowEvent::Destroyed)
                    && let Ok(mut map) = handle.state::<Spokes>().by_label.lock()
                {
                    map.remove(&closed_label);
                }
            });
            Ok(())
        }
        Err(e) => {
            if let Ok(mut map) = spokes.by_label.lock() {
                map.remove(&label);
            }
            Err(format!("Could not open {title}: {e}"))
        }
    }
}

/// The only command a spoke page may call. Identity comes from the calling webview's
/// native label, never from arguments (SEC-01).
#[tauri::command]
async fn spoke_call(
    app: AppHandle,
    webview: tauri::Webview,
    rt: tauri::State<'_, Runtime>,
    spokes: tauri::State<'_, Spokes>,
    op: String,
    args: Value,
) -> Result<Value, String> {
    let Some(app_id) = spokes.app_for(webview.label()) else {
        return Err("caller is not a registered spoke".into());
    };
    let on_origin = webview
        .url()
        .is_ok_and(|u| u.scheme() == "http" && u.host_str() == Some(SPOKE_HOST));
    if !on_origin {
        return Err("caller is not on its spoke origin".into());
    }
    if op == "theme.get" || op == "theme.set" {
        return themes::spoke_theme(
            &app,
            &app_id,
            if op == "theme.get" {
                &Value::Null
            } else {
                &args
            },
        );
    }
    if !SPOKE_OPS.contains(&op.as_str()) {
        return Err(format!("spokes may not call {op}"));
    }
    rt.call(
        "spoke.delegate",
        json!({ "app_id": app_id, "op": op, "args": args }),
    )
    .await
}

pub(crate) fn http_error(status: StatusCode) -> HttpResponse<Vec<u8>> {
    HttpResponse::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .body(
            status
                .canonical_reason()
                .unwrap_or("error")
                .as_bytes()
                .to_vec(),
        )
        .unwrap_or_default()
}

fn spoke_response(mime: &str, body: Vec<u8>) -> HttpResponse<Vec<u8>> {
    HttpResponse::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, mime)
        .header("Content-Security-Policy", SPOKE_CSP)
        .header("X-Content-Type-Options", "nosniff")
        .header(header::CACHE_CONTROL, "no-store")
        .header("Referrer-Policy", "no-referrer")
        .body(body)
        .unwrap_or_else(|_| http_error(StatusCode::INTERNAL_SERVER_ERROR))
}

/// Route a spoke window's request: service routes go to its native service, everything
/// else is a package asset.
async fn serve_spoke(
    app: AppHandle,
    label: String,
    request: tauri::http::Request<Vec<u8>>,
) -> HttpResponse<Vec<u8>> {
    let Some(window) = app.state::<Spokes>().window(&label) else {
        return http_error(StatusCode::FORBIDDEN);
    };
    let path = request.uri().path().to_owned();
    if window.routes_to_service(&path) {
        let pool = app.state::<http::HttpPool>();
        return http::forward(&pool, &window.app_id, request).await;
    }
    if request.method() != tauri::http::Method::GET {
        return http_error(StatusCode::METHOD_NOT_ALLOWED);
    }
    serve_spoke_asset(app, window.app_id, path).await
}

/// Serve a spoke window's own package assets, fetched from the runtime.
async fn serve_spoke_asset(app: AppHandle, app_id: String, path: String) -> HttpResponse<Vec<u8>> {
    if path == sdk::PATH {
        return spoke_response(
            "text/javascript; charset=utf-8",
            sdk::SOURCE.as_bytes().to_vec(),
        );
    }
    let rt = app.state::<Runtime>();
    match rt
        .call("spoke.asset", json!({ "app_id": app_id, "path": path }))
        .await
    {
        Ok(v) => {
            let mime = v["mime"].as_str().unwrap_or("application/octet-stream");
            match v["data_base64"].as_str().map(|d| STANDARD.decode(d)) {
                Some(Ok(bytes)) => spoke_response(mime, bytes),
                _ => http_error(StatusCode::BAD_GATEWAY),
            }
        }
        Err(e) if e.contains("not found") || e.contains("not installed") => {
            http_error(StatusCode::NOT_FOUND)
        }
        Err(_) => http_error(StatusCode::FORBIDDEN),
    }
}

/// Minimal stderr logger so webview and runtime errors from Tauri/wry are visible in
/// debug builds. Structured, redacted logging replaces this with OBS-01.
struct StderrLogger;

impl log::Log for StderrLogger {
    fn enabled(&self, m: &log::Metadata<'_>) -> bool {
        m.level() <= log::Level::Warn
    }
    fn log(&self, r: &log::Record<'_>) {
        if self.enabled(r.metadata()) {
            eprintln!(
                "arcore-hub level={} target={} msg={}",
                r.level(),
                r.target(),
                r.args()
            );
        }
    }
    fn flush(&self) {}
}

static LOGGER: StderrLogger = StderrLogger;

fn main() {
    if cfg!(debug_assertions) && log::set_logger(&LOGGER).is_ok() {
        log::set_max_level(log::LevelFilter::Warn);
    }
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(Runtime::default())
        .manage(updates::Preferences::default())
        .manage(Spokes::default())
        .manage(themes::Themes::load())
        .manage(http::HttpPool::default())
        .manage(portal::Groups::load())
        .manage(notifications::Notifications::load())
        .manage(enrollment::PendingProfile::from_args())
        .manage(portal::ShortcutStatus::default())
        .setup(|app| {
            portal::setup(app)?;
            agents::watch(app.handle().clone());
            // Closing the Hub window keeps ArcoreHub in the tray, so the portal and
            // running apps stay reachable; "Quit ArcoreHub" in the tray exits. The
            // close prompt and background-mode setting arrive with HUB-03.
            if let Some(main) = app.get_webview_window("main") {
                let handle = main.clone();
                main.on_window_event(move |e| {
                    if let WindowEvent::CloseRequested { api, .. } = e {
                        api.prevent_close();
                        let _ = handle.hide();
                    }
                });
            }
            Ok(())
        })
        .register_asynchronous_uri_scheme_protocol(SPOKE_SCHEME, |ctx, request, responder| {
            let app = ctx.app_handle().clone();
            let label = ctx.webview_label().to_owned();
            tauri::async_runtime::spawn(async move {
                responder.respond(serve_spoke(app, label, request).await);
            });
        })
        .invoke_handler(tauri::generate_handler![
            runtime_status,
            updates::release_preferences,
            updates::set_release_channel,
            protection::protection_request,
            protection::save_recovery_key,
            themes::hub_theme,
            list_spokes,
            open_spoke,
            spoke_call,
            portal::hub_state,
            portal::open_spokes,
            portal::close_spoke,
            portal::show_portal,
            portal::hide_portal,
            portal::portal_status,
            portal::list_groups,
            portal::save_group,
            portal::delete_group,
            agents::mcp_pending,
            agents::mcp_decide,
            agents::mcp_activity,
            agents::mcp_undo,
            agents::mcp_grants,
            agents::mcp_revoke,
            agents::mcp_setup,
            enrollment::authority_status,
            enrollment::authority_preview,
            enrollment::authority_import,
            enrollment::authority_check,
            enrollment::authority_refresh,
            enrollment::authority_remove,
            enrollment::pending_profile,
            notifications::notifications_list,
            notifications::notifications_read_all,
            notifications::notifications_dismiss,
            notifications::notifications_clear,
            notifications::notifications_push,
            notifications::notifications_resolve,
            notifications::refresh_alerts,
            usage::storage_usage
        ])
        .run(tauri::generate_context!())
        .expect("error while running ArcoreHub");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_reads_and_keyed_writes_are_repeated_after_a_lost_connection() {
        let none = Value::Null;
        for op in [
            "runtime.status",
            "spokes.list",
            "apps.state",
            "spoke.asset",
            "authority.status",
        ] {
            assert!(is_retry_safe(op, &none), "{op}");
        }
        let delegate = |op: &str, args: Value| json!({ "app_id": "a.b", "op": op, "args": args });
        assert!(is_retry_safe(
            "spoke.delegate",
            &delegate("storage.query", json!({}))
        ));
        assert!(is_retry_safe(
            "spoke.delegate",
            &delegate("jobs.get", json!({}))
        ));
        assert!(!is_retry_safe(
            "spoke.delegate",
            &delegate("storage.execute", json!({}))
        ));
        assert!(!is_retry_safe(
            "spoke.delegate",
            &delegate("jobs.cancel", json!({}))
        ));
        assert!(!is_retry_safe(
            "spoke.delegate",
            &delegate("jobs.submit", json!({}))
        ));
        assert!(is_retry_safe(
            "spoke.delegate",
            &delegate("jobs.submit", json!({ "idempotency_key": "k" }))
        ));
        for op in [
            "mcp.decide",
            "mcp.undo",
            "mcp.revoke",
            "authority.import",
            "authority.remove",
            "runtime.shutdown",
            "unknown.op",
        ] {
            assert!(!is_retry_safe(op, &none), "{op}");
        }
    }
}
