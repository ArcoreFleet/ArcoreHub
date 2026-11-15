use crate::authority::Authority;
use crate::catalog::{AssetError, Catalog, Spoke};
use crate::dev_jobs::CountTo;
use crate::mcp::{Decision, Mcp};
use crate::services::{ServiceError, Services};
use crate::{DEV, HUB_EXE, MCP_EXE, build_string, channel};
use arcore_ipc::{handshake, server::serve_with_limit};
use arcore_jobs::{JobError, JobLimits, JobManager, Journal, ShutdownMode};
use arcore_policy::{PolicyInputs, capability_for_op, effective};
use arcore_protocol::http::{
    HttpRequest, MAX_HTTP_BODY_BYTES, STRIPPED_REQUEST_HEADERS, filter_headers,
};
use arcore_protocol::ipc::{
    ErrorCode, MAX_HTTP_MESSAGE_BYTES, MAX_MESSAGE_BYTES, Request, Response,
};
use arcore_protocol::{Capability, ProtocolRange};
use arcore_storage::{AppStore, KeyProtector, StorageError, open_internal};
use arcore_windows_platform::{
    MAX_PIPE_INSTANCES, PIPE_BUSY, PeerInfo, PeerPolicy, PipeSecurity, client_process_id,
    create_server_with_limit, local_app_data, runtime_pipe_name,
};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::Deserialize;
use serde_json::json;
use std::collections::BTreeSet;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::windows::named_pipe::NamedPipeServer;
#[path = "protection.rs"]
mod protection;

/// Exit this long after the last client disconnects *and* the last active job ends.
/// Active jobs keep the runtime alive after the Hub window closes (GATE-04).
pub const IDLE_EXIT: Duration = Duration::from_secs(15);
/// Exit if no client connects at all within this window after start.
pub const STARTUP_GRACE: Duration = Duration::from_secs(30);
/// Upper bound for one storage call, regardless of the caller's deadline.
const MAX_STORAGE_DEADLINE: Duration = Duration::from_secs(10);

const ERROR_ACCESS_DENIED: i32 = 5;
/// Jobs running at once across all apps.
const GLOBAL_JOB_LIMIT: usize = 4;
const KEY_ENTROPY: &[u8] = b"ArcoreHub.storage.key.v1";

struct DpapiProtector;

impl KeyProtector for DpapiProtector {
    fn seal(&self, key: &[u8]) -> io::Result<Vec<u8>> {
        arcore_windows_platform::protect(key, KEY_ENTROPY)
    }
    fn unseal(&self, sealed: &[u8]) -> io::Result<Vec<u8>> {
        arcore_windows_platform::unprotect(sealed, KEY_ENTROPY)
    }
}

/// Authority and account namespace until enrollment exists (TRUST-01, AUTH-01).
fn authority_id() -> &'static str {
    if DEV { "dev-local" } else { "unenrolled" }
}

/// `%LOCALAPPDATA%\Arcore\<channel>\authorities\<authority>\accounts\local`
pub fn account_root() -> io::Result<PathBuf> {
    Ok(local_app_data()?
        .join("Arcore")
        .join(channel())
        .join("authorities")
        .join(authority_id())
        .join("accounts")
        .join("local"))
}

pub struct State {
    maintenance: Arc<tokio::sync::RwLock<()>>,
    protection: protection::SetupSessions,
    started: Instant,
    active: AtomicUsize,
    /// Connected ArcoreHub windows-process clients (not the probe or MCP bridge).
    hub_clients: Arc<AtomicUsize>,
    idle_since: Mutex<Option<Instant>>,
    build: String,
    catalog: Catalog,
    store: Arc<AppStore>,
    jobs: Arc<JobManager>,
    services: Services,
    mcp: Mcp,
    authority: Authority,
    /// The last `storage.usage` report. Measuring walks every app folder, so a report
    /// is reused for [`USAGE_TTL`] unless the caller asks for a fresh one.
    usage_cache: tokio::sync::Mutex<Option<(Instant, serde_json::Value)>>,
}

/// How long a `storage.usage` report is reused.
const USAGE_TTL: Duration = Duration::from_secs(20);

impl State {
    fn new(
        catalog: Catalog,
        store: AppStore,
        jobs: Arc<JobManager>,
        services: Services,
        mcp: Mcp,
        authority: Authority,
    ) -> Arc<Self> {
        Arc::new(Self {
            maintenance: Arc::new(tokio::sync::RwLock::new(())),
            protection: protection::SetupSessions::default(),
            started: Instant::now(),
            active: AtomicUsize::new(0),
            hub_clients: hub_clients(),
            idle_since: Mutex::new(None),
            build: build_string("arcore-hub-runtime"),
            catalog,
            store: Arc::new(store),
            jobs,
            services,
            mcp,
            authority,
            usage_cache: tokio::sync::Mutex::new(None),
        })
    }

    fn set_idle_since(&self, v: Option<Instant>) {
        if let Ok(mut g) = self.idle_since.lock() {
            *g = v;
        }
    }

    fn idle_for(&self) -> Option<Duration> {
        if self.maintenance.try_read().is_err() {
            return None;
        }
        if self.active.load(Ordering::SeqCst) > 0 {
            return None;
        }
        if self.jobs.active_count() > 0 {
            // No clients, but work is in progress: stay alive, and start the idle
            // countdown only once the work is done.
            self.set_idle_since(Some(Instant::now()));
            return None;
        }
        let since = self.idle_since.lock().ok().and_then(|g| *g);
        Some(match since {
            Some(t) => t.elapsed(),
            // Never had a client: measure against the startup grace instead.
            None => self
                .started
                .elapsed()
                .saturating_sub(STARTUP_GRACE.saturating_sub(IDLE_EXIT)),
        })
    }
}

/// Counts connected ArcoreHub processes, so approvals know whether to start one.
struct HubGuard(Option<Arc<AtomicUsize>>);

impl HubGuard {
    fn new(state: &State, peer: &PeerInfo) -> Self {
        let is_hub = peer
            .image
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case(HUB_EXE));
        if !is_hub {
            return Self(None);
        }
        state.hub_clients.fetch_add(1, Ordering::SeqCst);
        Self(Some(state.hub_clients.clone()))
    }
}

impl Drop for HubGuard {
    fn drop(&mut self) {
        if let Some(c) = &self.0 {
            c.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// Decrements the active-client count when a connection ends.
struct ActiveGuard(Arc<State>);

impl ActiveGuard {
    fn new(state: Arc<State>) -> Self {
        state.active.fetch_add(1, Ordering::SeqCst);
        state.set_idle_since(None);
        Self(state)
    }
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        if self.0.active.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.0.set_idle_since(Some(Instant::now()));
        }
    }
}

fn log(event: &str, detail: impl std::fmt::Display) {
    // Structured logging with redaction and retention arrives with OBS-01.
    eprintln!("arcore-runtime event={event} {detail}");
}

/// Outcome of trying to start the runtime.
#[derive(Debug, PartialEq, Eq)]
pub enum RunOutcome {
    /// Served clients and exited after going idle.
    IdleExit,
    /// Another process already owns the runtime pipe for this user and session.
    AlreadyRunning,
}

pub async fn run() -> io::Result<RunOutcome> {
    let name = runtime_pipe_name(&channel())?;
    let security = PipeSecurity::current_user_only()?;
    let policy = PeerPolicy::siblings_of_current_exe()?;

    let max_connections = connection_limit();
    let instances = max_connections + 1; // one instance is always the listener
    let mut server = match create_server_with_limit(&name, true, &security, instances) {
        Ok(s) => s,
        Err(e) if e.raw_os_error() == Some(ERROR_ACCESS_DENIED) => {
            log("already_running", format_args!("pipe={name}"));
            return Ok(RunOutcome::AlreadyRunning);
        }
        Err(e) => return Err(e),
    };
    let root = account_root()?;
    let catalog = Catalog::for_channel(DEV);
    let jobs = Arc::new(job_manager(&root, &catalog)?);
    let recovery = jobs.recover().map_err(io::Error::other)?;
    log(
        "jobs_recovered",
        format_args!(
            "interrupted={} resumed={} needs_review={}",
            recovery.interrupted, recovery.resumed, recovery.needs_review
        ),
    );
    tokio::spawn(jobs.clone().run_scheduler());
    let state = State::new(
        catalog,
        AppStore::standard_by_default(&root, Arc::new(DpapiProtector)),
        jobs,
        Services::new(&root, Arc::new(DpapiProtector))?,
        mcp_state(&root, hub_clients())?,
        authority_state(&root)?,
    );
    // Pick up signed configuration changes (endpoints, pins) in the background.
    {
        let state = state.clone();
        tokio::spawn(async move {
            loop {
                if state
                    .authority
                    .status()
                    .is_ok_and(|s| s["enrolled"] == true)
                {
                    match state.authority.refresh().await {
                        Ok(v) => log(
                            "authority_refreshed",
                            format_args!("version={} updated={}", v["version"], v["updated"]),
                        ),
                        Err(e) => log("authority_refresh_failed", format_args!("error={e}")),
                    }
                }
                tokio::time::sleep(AUTHORITY_REFRESH).await;
            }
        });
    }
    log(
        "started",
        format_args!(
            "pid={} channel={} max_connections={max_connections} trusted_dir={:?} data_root={root:?}",
            std::process::id(),
            channel(),
            policy.trusted_dir()
        ),
    );

    let idle = {
        let state = state.clone();
        async move {
            loop {
                tokio::time::sleep(Duration::from_millis(500)).await;
                if state.idle_for().is_some_and(|d| d >= IDLE_EXIT) {
                    return;
                }
            }
        }
    };
    tokio::pin!(idle);

    loop {
        tokio::select! {
            () = &mut idle => {
                state.services.stop_all().await;
                state.store.close_all();
                log("idle_exit", format_args!("uptime_secs={}", state.started.elapsed().as_secs()));
                return Ok(RunOutcome::IdleExit);
            }
            res = server.connect() => {
                res?;
                // Serve this client first: at the limit, its disconnect is what frees
                // the slot the next listener needs.
                let connected = server;
                tokio::spawn(handle(connected, state.clone(), policy.clone()));
                server = next_listener(&name, &security, instances, max_connections).await?;
            }
        }
    }
}

/// Clients that may be connected at once unless configured otherwise. The Hub holds a
/// handful (control, up to 8 for app HTTP traffic, one per recovery call) and each MCP
/// agent or diagnostics tool adds one.
pub const DEFAULT_MAX_CONNECTIONS: usize = 16;
/// Environment override, honoured in every build; takes precedence over `runtime.json`.
pub const MAX_CONNECTIONS_ENV: &str = "ARCORE_MAX_CONNECTIONS";

/// Optional per-channel settings file, `%LOCALAPPDATA%\Arcore\<channel>\runtime.json`:
/// `{ "max_connections": 32 }`. Missing, unreadable or out-of-range values fall back to
/// the default or are clamped; a bad file never stops the runtime.
fn connection_limit() -> usize {
    let from_env = std::env::var(MAX_CONNECTIONS_ENV)
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok());
    let from_file = || {
        let path = local_app_data()
            .ok()?
            .join("Arcore")
            .join(channel())
            .join("runtime.json");
        let json: serde_json::Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
        usize::try_from(json["max_connections"].as_u64()?).ok()
    };
    from_env
        .or_else(from_file)
        .unwrap_or(DEFAULT_MAX_CONNECTIONS)
        .clamp(2, MAX_PIPE_INSTANCES - 1)
}

/// Create the next listening pipe instance. When every allowed instance is in use the
/// runtime is at its connection limit, which is not an error: new clients wait (the
/// client library retries a busy pipe) until one disconnects and this succeeds.
async fn next_listener(
    name: &str,
    security: &PipeSecurity,
    instances: usize,
    max_connections: usize,
) -> io::Result<NamedPipeServer> {
    let mut warned = false;
    loop {
        match create_server_with_limit(name, false, security, instances) {
            Ok(s) => return Ok(s),
            Err(e) if e.raw_os_error() == Some(PIPE_BUSY) => {
                if !warned {
                    warned = true;
                    log(
                        "connection_limit_reached",
                        format_args!(
                            "max_connections={max_connections}; new clients wait for a free slot"
                        ),
                    );
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            Err(e) => return Err(e),
        }
    }
}

/// How often the runtime refreshes the authority's signed configuration.
const AUTHORITY_REFRESH: Duration = Duration::from_secs(6 * 60 * 60);

/// The enrolled authority lives in an encrypted runtime database.
fn authority_state(root: &std::path::Path) -> io::Result<Authority> {
    let conn =
        open_internal(&root.join("runtime"), "trust", &DpapiProtector).map_err(io::Error::other)?;
    Authority::new(conn).map_err(io::Error::other)
}

/// Count of connected ArcoreHub clients, shared by the state and the MCP hook.
fn hub_clients() -> Arc<AtomicUsize> {
    static COUNT: std::sync::OnceLock<Arc<AtomicUsize>> = std::sync::OnceLock::new();
    COUNT.get_or_init(|| Arc::new(AtomicUsize::new(0))).clone()
}

/// Development builds honour this to keep tests from opening Hub windows.
pub const NO_HUB_LAUNCH_ENV: &str = "ARCORE_MCP_NO_HUB_LAUNCH";

/// The MCP grants and activity log live in an encrypted runtime database. When a
/// tool call needs approval and no Hub is connected, the runtime starts the Hub
/// beside it so the request can be answered.
fn mcp_state(root: &std::path::Path, hub_clients: Arc<AtomicUsize>) -> io::Result<Mcp> {
    let conn =
        open_internal(&root.join("runtime"), "mcp", &DpapiProtector).map_err(io::Error::other)?;
    let launch = move || {
        if hub_clients.load(Ordering::SeqCst) > 0
            || (DEV && std::env::var_os(NO_HUB_LAUNCH_ENV).is_some())
        {
            return;
        }
        let hub = std::env::current_exe()
            .ok()
            .and_then(|e| e.parent().map(|d| d.join(HUB_EXE)));
        if let Some(hub) = hub.filter(|h| h.is_file()) {
            match arcore_windows_platform::spawn_detached(&hub) {
                Ok(pid) => log("hub_started_for_approval", format_args!("pid={pid}")),
                Err(e) => log("hub_start_failed", format_args!("error={e}")),
            }
        }
    };
    Mcp::new(conn, Box::new(launch)).map_err(io::Error::other)
}

/// The job journal lives in an encrypted runtime database beside the app data.
fn job_manager(root: &std::path::Path, catalog: &Catalog) -> io::Result<JobManager> {
    let runtime_dir = root.join("runtime");
    let conn = open_internal(&runtime_dir, "jobs", &DpapiProtector).map_err(io::Error::other)?;
    let journal = Journal::open(conn).map_err(io::Error::other)?;
    let mut jobs = JobManager::new(journal, runtime_dir.join("job-temp"), GLOBAL_JOB_LIMIT);
    for spoke in catalog.iter() {
        for decl in &spoke.manifest.jobs {
            let limits = JobLimits {
                max_concurrency: decl.max_concurrency,
                max_runtime: Duration::from_secs(decl.max_runtime_secs),
            };
            // Only development fixtures have executors until restricted workers run
            // spoke job code (JOB-06). Undeclared types can never be registered.
            if DEV && spoke.manifest.app_id == "com.arcore.sample-jobs" && decl.name == "count-to" {
                jobs.register(
                    &spoke.manifest.app_id,
                    &decl.name,
                    Arc::new(CountTo),
                    limits,
                );
            }
        }
    }
    Ok(jobs)
}

async fn handle(mut pipe: NamedPipeServer, state: Arc<State>, policy: PeerPolicy) {
    let pid = match client_process_id(&pipe) {
        Ok(p) => p,
        Err(e) => return log("peer_unknown", format_args!("error={e}")),
    };
    let peer = match policy.verify(pid) {
        Ok(p) => Arc::new(p),
        // The peer gets no handshake and no error detail.
        Err(e) => return log("peer_rejected", format_args!("pid={pid} reason={e}")),
    };
    let _guard = ActiveGuard::new(state.clone());
    let _hub = HubGuard::new(&state, &peer);
    let protocol = match handshake::server(&mut pipe, ProtocolRange::CURRENT, &state.build).await {
        Ok(v) => v,
        Err(e) => return log("handshake_failed", format_args!("pid={pid} error={e}")),
    };
    log(
        "client_connected",
        format_args!("pid={pid} protocol={protocol}"),
    );
    // Only the broker carries spoke HTTP bodies, so only it gets the larger frames.
    let limit = if may_broker(&peer) {
        MAX_HTTP_MESSAGE_BYTES
    } else {
        MAX_MESSAGE_BYTES
    };
    let result = serve_with_limit(&mut pipe, protocol, limit, |req| {
        dispatch(state.clone(), peer.clone(), req)
    })
    .await;
    log(
        "client_disconnected",
        format_args!("pid={pid} result={:?}", result.err().map(|e| e.to_string())),
    );
}

/// Only the Hub may act as broker for spokes in production. Development builds also
/// allow the diagnostics probe so integration tests can exercise delegation.
fn may_broker(peer: &PeerInfo) -> bool {
    let name = peer
        .image
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    name.eq_ignore_ascii_case(HUB_EXE)
        || (DEV && name.eq_ignore_ascii_case("arcore-runtime-probe.exe"))
}

/// The MCP bridge may list and call tools, nothing else.
fn may_mcp(peer: &PeerInfo) -> bool {
    peer.image
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case(MCP_EXE))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProfileArgs {
    /// The `.arcoreprofile` file's text, read by the Hub from a file the user chose.
    profile: String,
    #[serde(default)]
    replace: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct McpCallArgs {
    /// The MCP client's self-reported name, for the activity log only.
    #[serde(default)]
    client: String,
    name: String,
    #[serde(default)]
    arguments: serde_json::Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct McpDecideArgs {
    id: u64,
    decision: Decision,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct McpUndoArgs {
    call_id: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct McpRevokeArgs {
    tool: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct McpActivityArgs {
    #[serde(default)]
    limit: Option<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AssetArgs {
    app_id: String,
    path: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DelegateArgs {
    /// Spoke identity as derived by the broker from its trusted WebView registration.
    app_id: String,
    op: String,
    #[serde(default)]
    args: serde_json::Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HttpArgs {
    /// Spoke identity as derived by the broker from its trusted WebView registration.
    app_id: String,
    request: HttpRequest,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SubmitArgs {
    job_type: String,
    #[serde(default)]
    params: serde_json::Value,
    #[serde(default)]
    idempotency_key: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct JobIdArgs {
    id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ShutdownArg {
    Checkpoint,
    Cancel,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ShutdownArgs {
    mode: ShutdownArg,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SqlArgs {
    sql: String,
    #[serde(default)]
    params: Vec<serde_json::Value>,
}

fn invalid(req: &Request, msg: impl Into<String>) -> Response {
    Response::error(req.id, ErrorCode::InvalidRequest, msg)
}

async fn dispatch(state: Arc<State>, peer: Arc<PeerInfo>, req: Request) -> Response {
    if req.op.starts_with("protection.") {
        return protection::handle(state, peer, req).await;
    }
    let lease = state.maintenance.clone().read_owned().await;
    match req.op.as_str() {
        "runtime.ping" => Response::ok(req.id, json!({ "pong": true })),
        "runtime.status" => Response::ok(
            req.id,
            json!({
                "build": state.build,
                "channel": channel(),
                "protocol": req.protocol,
                "pid": std::process::id(),
                "uptime_secs": state.started.elapsed().as_secs(),
                "clients": state.active.load(Ordering::SeqCst),
                "services": state.services.status().await,
            }),
        ),
        "spokes.list" => Response::ok(req.id, state.catalog.list()),
        "apps.state" => apps_state(&state, &req).await,
        "mcp.list" | "mcp.call" if !(may_mcp(&peer) || may_broker(&peer)) => Response::error(
            req.id,
            ErrorCode::PermissionDenied,
            "only the ArcoreHub MCP bridge may call tools",
        ),
        "mcp.list" => Response::ok(req.id, state.mcp.list(&state.catalog, granted)),
        "authority.status" => match state.authority.status() {
            Ok(v) => Response::ok(req.id, v),
            Err(e) => Response::error(req.id, ErrorCode::Internal, e),
        },
        "mcp.call" => match parse::<McpCallArgs>(req.payload.clone()) {
            Ok(a) => {
                let result = state
                    .mcp
                    .call(
                        &state.catalog,
                        &state.services,
                        granted,
                        &a.client,
                        &a.name,
                        a.arguments,
                    )
                    .await;
                Response::ok(req.id, result)
            }
            Err(e) => invalid(&req, e),
        },
        "spoke.asset" | "spoke.delegate" | "spoke.http" | "runtime.shutdown"
        | "storage.retired" | "storage.usage" | "mcp.pending" | "mcp.decide" | "mcp.activity"
        | "mcp.undo" | "mcp.grants" | "mcp.revoke" | "authority.preview" | "authority.import"
        | "authority.remove" | "authority.check" | "authority.refresh"
            if !may_broker(&peer) =>
        {
            Response::error(
                req.id,
                ErrorCode::PermissionDenied,
                "only ArcoreHub may broker spoke requests",
            )
        }
        "storage.retired" => retired_copies(&state, &req),
        "storage.usage" => storage_usage(state, &req).await,
        "spoke.asset" => asset(&state, &req),
        "spoke.delegate" => delegate(state, req, lease).await,
        "spoke.http" => http(state, req).await,
        "mcp.pending" => Response::ok(req.id, state.mcp.pending()),
        "authority.preview" | "authority.import" => match parse::<ProfileArgs>(req.payload.clone())
        {
            Ok(a) => {
                let result = if req.op == "authority.preview" {
                    state.authority.preview(a.profile.as_bytes())
                } else {
                    state.authority.import(a.profile.as_bytes(), a.replace)
                };
                match result {
                    Ok(v) => {
                        if req.op == "authority.import" {
                            log(
                                "authority_imported",
                                format_args!(
                                    "authority={} version={}",
                                    v["authority_id"], v["version"]
                                ),
                            );
                        }
                        Response::ok(req.id, v)
                    }
                    Err(e) => Response::error(req.id, ErrorCode::PermissionDenied, e),
                }
            }
            Err(e) => invalid(&req, e),
        },
        "authority.remove" => match state.authority.remove() {
            Ok(()) => {
                log("authority_removed", "");
                Response::ok(req.id, json!({ "enrolled": false }))
            }
            Err(e) => Response::error(req.id, ErrorCode::Internal, e),
        },
        "authority.check" => match state.authority.check().await {
            Ok(v) => Response::ok(req.id, v),
            Err(e) => Response::error(req.id, ErrorCode::NotFound, e),
        },
        "authority.refresh" => match state.authority.refresh().await {
            Ok(v) => Response::ok(req.id, v),
            Err(e) => Response::error(req.id, ErrorCode::Unavailable, e),
        },
        "mcp.decide" => match parse::<McpDecideArgs>(req.payload.clone()) {
            Ok(a) => match state.mcp.decide(a.id, a.decision) {
                Ok(()) => Response::ok(req.id, json!({ "decided": a.id })),
                Err(e) => Response::error(req.id, ErrorCode::Conflict, e),
            },
            Err(e) => invalid(&req, e),
        },
        "mcp.activity" => match parse::<McpActivityArgs>(req.payload.clone()) {
            Ok(a) => match state.mcp.activity(a.limit.unwrap_or(100)) {
                Ok(v) => Response::ok(req.id, v),
                Err(e) => Response::error(req.id, ErrorCode::Internal, e),
            },
            Err(e) => invalid(&req, e),
        },
        "mcp.grants" => match state.mcp.grants() {
            Ok(v) => Response::ok(req.id, v),
            Err(e) => Response::error(req.id, ErrorCode::Internal, e),
        },
        "mcp.revoke" => match parse::<McpRevokeArgs>(req.payload.clone()) {
            Ok(a) => match state.mcp.revoke(&state.catalog, &a.tool) {
                Ok(()) => Response::ok(req.id, json!({ "revoked": a.tool })),
                Err(e) => Response::error(req.id, ErrorCode::NotFound, e),
            },
            Err(e) => invalid(&req, e),
        },
        "mcp.undo" => match parse::<McpUndoArgs>(req.payload.clone()) {
            Ok(a) => match state
                .mcp
                .undo(&state.catalog, &state.services, a.call_id)
                .await
            {
                Ok(v) => Response::ok(req.id, v),
                Err(e) => Response::error(req.id, ErrorCode::Conflict, e),
            },
            Err(e) => invalid(&req, e),
        },
        "runtime.shutdown" => shutdown(state, req).await,
        other => Response::error(
            req.id,
            ErrorCode::UnknownOperation,
            format!("unknown operation {other}"),
        ),
    }
}

fn asset(state: &State, req: &Request) -> Response {
    let args: AssetArgs = match serde_json::from_value(req.payload.clone()) {
        Ok(a) => a,
        Err(e) => return invalid(req, e.to_string()),
    };
    match state.catalog.asset(&args.app_id, &args.path) {
        Ok((bytes, mime)) => Response::ok(
            req.id,
            json!({ "mime": mime, "data_base64": STANDARD.encode(bytes) }),
        ),
        Err(e) => {
            let code = match e {
                AssetError::UnknownApp | AssetError::NotFound => ErrorCode::NotFound,
                AssetError::InvalidPath | AssetError::TypeNotAllowed => ErrorCode::PermissionDenied,
                AssetError::TooLarge => ErrorCode::ResourceExhausted,
            };
            Response::error(req.id, code, e.to_string())
        }
    }
}

/// Space used by every app's data, split into database, previous copies, files and
/// cache, plus the disk's free space. `{"fresh": true}` skips the short-lived cache.
async fn storage_usage(state: Arc<State>, req: &Request) -> Response {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Args {
        #[serde(default)]
        fresh: bool,
    }
    let args: Args = match parse(req.payload.clone()) {
        Ok(a) => a,
        Err(e) => return invalid(req, e),
    };
    // Held while measuring, so simultaneous requests share one walk of the folders.
    let mut cache = state.usage_cache.lock().await;
    if !args.fresh
        && let Some((at, report)) = cache.as_ref()
        && at.elapsed() < USAGE_TTL
    {
        return Response::ok(req.id, report.clone());
    }
    let measured = {
        let state = state.clone();
        tokio::task::spawn_blocking(move || -> io::Result<serde_json::Value> {
            let webview = local_app_data()?
                .join("Arcore")
                .join(channel())
                .join("webview");
            Ok(crate::usage::report(
                &state.catalog,
                &state.store,
                &account_root()?,
                &webview,
            ))
        })
        .await
    };
    match measured {
        Ok(Ok(report)) => {
            *cache = Some((Instant::now(), report.clone()));
            Response::ok(req.id, report)
        }
        Ok(Err(e)) => {
            log("storage_usage_failed", format_args!("error={e}"));
            Response::error(req.id, ErrorCode::Internal, "could not measure storage")
        }
        Err(_) => Response::error(req.id, ErrorCode::Internal, "storage measuring failed"),
    }
}

/// Old database copies that remain on disk for each Hub-managed app, so the Hub can
/// alert the user about unencrypted ones. Read-only and cheap: it lists folders.
fn retired_copies(state: &State, req: &Request) -> Response {
    let apps: Vec<serde_json::Value> = state
        .catalog
        .iter()
        .filter(|spoke| {
            spoke.manifest.service.is_none()
                && spoke.manifest.storage.adapter != arcore_protocol::manifest::StorageAdapter::None
        })
        .filter_map(|spoke| {
            let app_id = spoke.manifest.app_id.as_str();
            let retired = state.store.retired_copies(app_id).ok()?;
            Some(json!({ "app_id": app_id, "retired": retired }))
        })
        .collect();
    Response::ok(req.id, json!(apps))
}

/// Live state of every installed app, for the Hub portal: whether its service is
/// running and how many of its jobs are queued or running.
async fn apps_state(state: &State, req: &Request) -> Response {
    let services = state.services.status().await;
    let running: Vec<&str> = services
        .as_array()
        .map(|a| a.iter().filter_map(|s| s["app_id"].as_str()).collect())
        .unwrap_or_default();
    let apps: Vec<serde_json::Value> = state
        .catalog
        .iter()
        .map(|spoke| {
            let id = spoke.manifest.app_id.as_str();
            let active_jobs = state.jobs.list(id).map_or(0, |jobs| {
                jobs.iter()
                    .filter(|j| {
                        matches!(
                            j.state,
                            arcore_jobs::JobState::Queued | arcore_jobs::JobState::Running
                        )
                    })
                    .count()
            });
            json!({
                "app_id": id,
                "service_running": running.contains(&id),
                "active_jobs": active_jobs,
            })
        })
        .collect();
    Response::ok(req.id, json!(apps))
}

/// Effective capabilities of an installed spoke.
fn granted(spoke: &Spoke) -> BTreeSet<Capability> {
    let requested = spoke.manifest.capabilities.all();
    // Development fixtures: the dev authority authorizes, and the developer is taken
    // to have granted, everything the manifest requests. Real user grants, entitlement
    // and server execution grants replace these (CTR-05, TRUST-06, REL-07).
    let inputs = PolicyInputs {
        user_granted: requested.clone(),
        org_allowed: None,
        entitled: requested.clone(),
        server_authorized: requested.clone(),
        requested,
    };
    effective(&inputs)
}

/// A spoke window's request to its own native service. The runtime checks the app,
/// its `native.service` grant and the declared route itself, independently of the
/// broker (SEC-04), and strips ambient credentials before forwarding.
async fn http(state: Arc<State>, req: Request) -> Response {
    let args: HttpArgs = match serde_json::from_value(req.payload.clone()) {
        Ok(a) => a,
        Err(e) => return invalid(&req, e.to_string()),
    };
    let Some(spoke) = state.catalog.get(&args.app_id) else {
        return Response::error(req.id, ErrorCode::NotFound, "app is not installed");
    };
    let Some(decl) = &spoke.manifest.service else {
        return Response::error(req.id, ErrorCode::NotFound, "app has no service");
    };
    if !granted(spoke).contains(&Capability::NativeService) {
        return Response::error(
            req.id,
            ErrorCode::PermissionDenied,
            "this app was not granted native.service",
        );
    }
    let mut request = args.request;
    if let Err(e) = request.validate() {
        return invalid(&req, e);
    }
    if !decl.routes_path(request.path()) {
        return Response::error(
            req.id,
            ErrorCode::PermissionDenied,
            "path is not one of the app's service routes",
        );
    }
    if request.body_base64.len() > MAX_HTTP_BODY_BYTES.div_ceil(3) * 4 {
        return Response::error(
            req.id,
            ErrorCode::ResourceExhausted,
            "request body too large",
        );
    }
    request.headers = filter_headers(
        request
            .headers
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str())),
        STRIPPED_REQUEST_HEADERS,
    );
    let deadline =
        Duration::from_millis(req.deadline_ms).saturating_sub(Duration::from_millis(250));
    match state.services.http(spoke, request, deadline).await {
        Ok(resp) => match serde_json::to_value(resp) {
            Ok(v) => Response::ok(req.id, v),
            Err(e) => Response::error(req.id, ErrorCode::Internal, e.to_string()),
        },
        Err(e) => {
            let code = match e {
                ServiceError::NoService | ServiceError::MissingExecutable => ErrorCode::NotFound,
                ServiceError::Timeout => ErrorCode::DeadlineExceeded,
                ServiceError::CrashLoop => ErrorCode::ResourceExhausted,
                ServiceError::Start(_) | ServiceError::Lost | ServiceError::BadResponse(_) => {
                    ErrorCode::Unavailable
                }
            };
            Response::error(req.id, code, e.to_string())
        }
    }
}

/// Delegated spoke operation: the runtime revalidates scope independently of the
/// broker (SEC-04) before touching any data.
async fn delegate(
    state: Arc<State>,
    req: Request,
    lease: tokio::sync::OwnedRwLockReadGuard<()>,
) -> Response {
    let args: DelegateArgs = match serde_json::from_value(req.payload.clone()) {
        Ok(a) => a,
        Err(e) => return invalid(&req, e.to_string()),
    };
    let Some(spoke) = state.catalog.get(&args.app_id) else {
        return Response::error(req.id, ErrorCode::NotFound, "app is not installed");
    };
    let Some(cap) = capability_for_op(&args.op) else {
        return Response::error(
            req.id,
            ErrorCode::PermissionDenied,
            format!("spokes may not call {}", args.op),
        );
    };
    if !granted(spoke).contains(&cap) {
        return Response::error(
            req.id,
            ErrorCode::PermissionDenied,
            format!(
                "{} requires capability {cap}, which this app was not granted",
                args.op
            ),
        );
    }
    if args.op.starts_with("jobs.") {
        return jobs_op(&state, &req, &args.app_id, &args.op, args.args);
    }
    let sql: SqlArgs = match serde_json::from_value(args.args) {
        Ok(a) => a,
        Err(e) => return invalid(&req, e.to_string()),
    };
    let deadline = Duration::from_millis(req.deadline_ms)
        .saturating_sub(Duration::from_millis(100))
        .min(MAX_STORAGE_DEADLINE);
    let store = state.store.clone();
    let app_id = args.app_id.clone();
    let op = args.op.clone();
    let package_digest = spoke.manifest.package_digest.clone();
    let result = tokio::task::spawn_blocking(move || -> Result<serde_json::Value, StorageError> {
        let _lease = lease; // Survives client timeout until this storage operation finishes.
        store.check_package(&app_id, &package_digest)?;
        let db = store.db(&app_id)?;
        let db = db
            .lock()
            .map_err(|_| StorageError::Sql("database lock poisoned".into()))?;
        let v = if op == "storage.query" {
            serde_json::to_value(db.query(&sql.sql, &sql.params, deadline)?)
        } else {
            serde_json::to_value(db.execute(&sql.sql, &sql.params, deadline)?)
        };
        v.map_err(|e| StorageError::Sql(e.to_string()))
    })
    .await;
    match result {
        Ok(Ok(v)) => Response::ok(req.id, v),
        Ok(Err(e)) => {
            let code = match e {
                StorageError::Denied(_) => ErrorCode::PermissionDenied,
                StorageError::Limit(_) => ErrorCode::ResourceExhausted,
                StorageError::Deadline => ErrorCode::DeadlineExceeded,
                StorageError::Invalid(_) | StorageError::Sql(_) | StorageError::InvalidApp => {
                    ErrorCode::InvalidRequest
                }
                StorageError::Key(_)
                | StorageError::MissingKey
                | StorageError::WrongKey
                | StorageError::Io(_) => ErrorCode::Internal,
            };
            if code == ErrorCode::Internal {
                log(
                    "storage_error",
                    format_args!("app={} error={e}", args.app_id),
                );
            }
            Response::error(req.id, code, e.to_string())
        }
        Err(_) => Response::error(req.id, ErrorCode::Internal, "storage task failed"),
    }
}

fn parse<T: serde::de::DeserializeOwned>(v: serde_json::Value) -> Result<T, String> {
    // Absent arguments behave like an empty object.
    let v = if v.is_null() { json!({}) } else { v };
    serde_json::from_value(v).map_err(|e| e.to_string())
}

fn job_error(req: &Request, e: &JobError) -> Response {
    let code = match e {
        JobError::UnknownType(_) | JobError::Invalid(_) => ErrorCode::InvalidRequest,
        JobError::NotFound => ErrorCode::NotFound,
        JobError::Conflict(_) | JobError::NotCancellable(_) => ErrorCode::Conflict,
        JobError::ShuttingDown => ErrorCode::Unavailable,
        JobError::Journal(_) => {
            log("job_journal_error", format_args!("error={e}"));
            ErrorCode::Internal
        }
    };
    Response::error(req.id, code, e.to_string())
}

/// Job operations for one spoke. Every lookup is scoped to the calling app, so a spoke
/// can neither see nor cancel another spoke's jobs.
fn jobs_op(
    state: &State,
    req: &Request,
    app_id: &str,
    op: &str,
    args: serde_json::Value,
) -> Response {
    let to_json = |v: Result<serde_json::Value, serde_json::Error>| match v {
        Ok(v) => Response::ok(req.id, v),
        Err(e) => Response::error(req.id, ErrorCode::Internal, e.to_string()),
    };
    match op {
        "jobs.submit" => match parse::<SubmitArgs>(args) {
            Ok(a) => match state
                .jobs
                .submit(app_id, &a.job_type, a.params, a.idempotency_key)
            {
                Ok(rec) => {
                    log(
                        "job_submitted",
                        format_args!("app={app_id} job={} type={}", rec.id, rec.job_type),
                    );
                    to_json(serde_json::to_value(rec))
                }
                Err(e) => job_error(req, &e),
            },
            Err(e) => invalid(req, e),
        },
        "jobs.get" => match parse::<JobIdArgs>(args) {
            Ok(a) => match state.jobs.get(app_id, &a.id) {
                Ok(rec) => to_json(serde_json::to_value(rec)),
                Err(e) => job_error(req, &e),
            },
            Err(e) => invalid(req, e),
        },
        "jobs.list" => match parse::<NoArgs>(args) {
            Ok(NoArgs {}) => match state.jobs.list(app_id) {
                Ok(recs) => to_json(serde_json::to_value(recs)),
                Err(e) => job_error(req, &e),
            },
            Err(e) => invalid(req, e),
        },
        "jobs.cancel" => match parse::<JobIdArgs>(args) {
            Ok(a) => match state.jobs.cancel(app_id, &a.id) {
                Ok(rec) => {
                    log(
                        "job_cancel_requested",
                        format_args!("app={app_id} job={}", rec.id),
                    );
                    to_json(serde_json::to_value(rec))
                }
                Err(e) => job_error(req, &e),
            },
            Err(e) => invalid(req, e),
        },
        other => Response::error(
            req.id,
            ErrorCode::UnknownOperation,
            format!("unknown job operation {other}"),
        ),
    }
}

/// Explicit Exit (DEC-03): stop jobs at a checkpoint or cancel them, then exit.
async fn shutdown(state: Arc<State>, req: Request) -> Response {
    let args: ShutdownArgs = match parse(req.payload.clone()) {
        Ok(a) => a,
        Err(e) => return invalid(&req, e),
    };
    let mode = match args.mode {
        ShutdownArg::Checkpoint => ShutdownMode::Checkpoint,
        ShutdownArg::Cancel => ShutdownMode::Cancel,
    };
    state.jobs.shutdown(mode).await;
    state.services.stop_all().await;
    state.store.close_all();
    log("shutdown", format_args!("mode={mode:?}"));
    // Reply first, then exit.
    tokio::spawn(async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        std::process::exit(0);
    });
    Response::ok(
        req.id,
        json!({ "stopping": true, "mode": format!("{mode:?}").to_lowercase() }),
    )
}
