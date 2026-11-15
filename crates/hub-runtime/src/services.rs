//! Spoke native services (the `service` manifest declaration).
//!
//! The runtime starts a spoke's backend program on first use and keeps it running
//! while the runtime runs. The handshake is designed so only the program the runtime
//! started can ever answer for that app:
//!
//! 1. A fresh pipe name with 128 random bits, created as the first and only instance
//!    with a current-user-only DACL and remote clients rejected.
//! 2. The program starts suspended inside a kill-on-close Job Object and is resumed
//!    only after assignment, so it can never outlive the runtime.
//! 3. The connecting client's process id must equal the child's process id; anything
//!    else is dropped and the child is killed.
//! 4. Protocol handshake, then `service.init` with the app id and its private data
//!    folder. Requests then flow over a multiplexed link.
//!
//! A crashed service is restarted on the next request, at most
//! [`MAX_STARTS_PER_WINDOW`] times per [`START_WINDOW`].
//!
//! The program runs with the user's normal rights until restricted workers exist
//! (JOB-06); `native.service` consent says so.

use crate::catalog::Spoke;
use crate::{DEV, build_string, channel};
use arcore_ipc::handshake;
use arcore_ipc::mux::MuxClient;
use arcore_protocol::ProtocolRange;
use arcore_protocol::http::{
    HttpRequest, HttpResponse, STRIPPED_RESPONSE_HEADERS, ServiceInit, filter_headers,
};
use arcore_protocol::ipc::MAX_HTTP_MESSAGE_BYTES;
use arcore_protocol::manifest::StorageAdapter;
use arcore_storage::{KeyProtector, sealed_key};
use arcore_windows_platform::{
    ChildProcess, KillOnCloseJob, PipeSecurity, client_process_id, create_server,
    current_session_id, current_user_sid, spawn_in_job,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};
use thiserror::Error;
use tokio::sync::Mutex;

/// How long a service has to connect back and finish `service.init`.
const START_TIMEOUT: Duration = Duration::from_secs(15);
pub const MAX_STARTS_PER_WINDOW: usize = 3;
pub const START_WINDOW: Duration = Duration::from_secs(60);

#[derive(Debug, Error)]
pub enum ServiceError {
    #[error("app declares no service")]
    NoService,
    #[error("the app's service program is missing")]
    MissingExecutable,
    #[error("the app's service could not start: {0}")]
    Start(String),
    #[error("the app's service keeps stopping; try again in a minute")]
    CrashLoop,
    #[error("the app's service stopped while handling the request")]
    Lost,
    #[error("the app's service did not answer in time")]
    Timeout,
    #[error("the app's service sent an invalid response: {0}")]
    BadResponse(String),
}

struct Running {
    child: ChildProcess,
    link: MuxClient,
}

impl Running {
    fn healthy(&self) -> bool {
        self.link.is_alive() && !self.child.has_exited()
    }
}

pub struct Services {
    job: KillOnCloseJob,
    protector: Arc<dyn KeyProtector>,
    security: PipeSecurity,
    account_root: PathBuf,
    running: Mutex<HashMap<String, Arc<Running>>>,
    starts: StdMutex<HashMap<String, Vec<Instant>>>,
}

fn log(event: &str, detail: impl std::fmt::Display) {
    eprintln!("arcore-runtime event={event} {detail}");
}

fn random_hex(bytes: usize) -> Result<String, ServiceError> {
    let mut buf = vec![0u8; bytes];
    getrandom::fill(&mut buf).map_err(|e| ServiceError::Start(e.to_string()))?;
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

/// Resolve the service program: inside the spoke package, or (development builds
/// only) beside the runtime, where `cargo build` puts fixture binaries.
pub fn executable_for(spoke: &Spoke) -> Option<PathBuf> {
    let name = &spoke.manifest.service.as_ref()?.executable;
    let in_package = spoke.root().join(name);
    if in_package.is_file() {
        return Some(in_package);
    }
    if DEV {
        let beside = std::env::current_exe().ok()?.parent()?.join(name);
        if beside.is_file() {
            return Some(beside);
        }
    }
    None
}

impl Services {
    pub fn new(account_root: &Path, protector: Arc<dyn KeyProtector>) -> std::io::Result<Self> {
        Ok(Self {
            job: KillOnCloseJob::new()?,
            protector,
            security: PipeSecurity::current_user_only()?,
            account_root: account_root.to_path_buf(),
            running: Mutex::new(HashMap::new()),
            starts: StdMutex::new(HashMap::new()),
        })
    }

    /// `<account>\apps\<app_id>\service`, the service's private persistent folder.
    pub fn data_dir(&self, app_id: &str) -> PathBuf {
        self.account_root.join("apps").join(app_id).join("service")
    }

    /// The service database key, for spokes declaring encrypted local storage. Sealed
    /// in `<account>\apps\<app_id>\service-key`, beside (not inside) the service's
    /// own folder.
    fn database_key(&self, spoke: &Spoke) -> Result<Option<String>, ServiceError> {
        if spoke.manifest.storage.adapter != StorageAdapter::LocalEncrypted {
            return Ok(None);
        }
        let dir = self
            .account_root
            .join("apps")
            .join(&spoke.manifest.app_id)
            .join("service-key");
        let key = sealed_key(&dir, None, self.protector.as_ref())
            .map_err(|e| ServiceError::Start(format!("database key: {e}")))?;
        Ok(Some(key.iter().map(|b| format!("{b:02x}")).collect()))
    }

    /// Forward one request to the app's service, starting it if needed.
    pub async fn http(
        &self,
        spoke: &Spoke,
        req: HttpRequest,
        deadline: Duration,
    ) -> Result<HttpResponse, ServiceError> {
        let app_id = spoke.manifest.app_id.as_str();
        let running = self.ensure(spoke).await?;
        let payload = serde_json::to_value(&req).map_err(|e| ServiceError::Start(e.to_string()))?;
        match running
            .link
            .request("service.http", payload, deadline)
            .await
        {
            Ok(v) => {
                let mut resp: HttpResponse = serde_json::from_value(v)
                    .map_err(|e| ServiceError::BadResponse(e.to_string()))?;
                resp.validate().map_err(ServiceError::BadResponse)?;
                resp.headers = filter_headers(
                    resp.headers.iter().map(|(k, v)| (k.as_str(), v.as_str())),
                    STRIPPED_RESPONSE_HEADERS,
                );
                Ok(resp)
            }
            Err(e) if e.is_connection_lost() && !running.healthy() => {
                log(
                    "service_exited",
                    format_args!(
                        "app={app_id} pid={} exit_code={:?}",
                        running.child.pid(),
                        running.child.exit_code()
                    ),
                );
                Err(ServiceError::Lost)
            }
            Err(arcore_ipc::client::ClientError::Timeout) => Err(ServiceError::Timeout),
            Err(arcore_ipc::client::ClientError::Remote(b))
                if b.code == arcore_protocol::ipc::ErrorCode::DeadlineExceeded =>
            {
                Err(ServiceError::Timeout)
            }
            Err(e) => Err(ServiceError::BadResponse(e.to_string())),
        }
    }

    async fn ensure(&self, spoke: &Spoke) -> Result<Arc<Running>, ServiceError> {
        let app_id = spoke.manifest.app_id.clone();
        let mut running = self.running.lock().await;
        if let Some(r) = running.get(&app_id) {
            if r.healthy() {
                return Ok(r.clone());
            }
            let _ = r.child.kill();
            running.remove(&app_id);
        }
        self.note_start(&app_id)?;
        let r = Arc::new(self.start(spoke).await?);
        running.insert(app_id, r.clone());
        Ok(r)
    }

    /// Refuse to restart a service that keeps exiting.
    fn note_start(&self, app_id: &str) -> Result<(), ServiceError> {
        let mut starts = self
            .starts
            .lock()
            .map_err(|_| ServiceError::Start("start log poisoned".into()))?;
        let recent = starts.entry(app_id.to_owned()).or_default();
        recent.retain(|t| t.elapsed() < START_WINDOW);
        if recent.len() >= MAX_STARTS_PER_WINDOW {
            log("service_crash_loop", format_args!("app={app_id}"));
            return Err(ServiceError::CrashLoop);
        }
        recent.push(Instant::now());
        Ok(())
    }

    async fn start(&self, spoke: &Spoke) -> Result<Running, ServiceError> {
        let app_id = spoke.manifest.app_id.as_str();
        if spoke.manifest.service.is_none() {
            return Err(ServiceError::NoService);
        }
        let exe = executable_for(spoke).ok_or(ServiceError::MissingExecutable)?;
        let database_key_hex = self.database_key(spoke)?;
        let data_dir = self.data_dir(app_id);
        std::fs::create_dir_all(&data_dir).map_err(|e| ServiceError::Start(e.to_string()))?;

        let start_err = |e: std::io::Error| ServiceError::Start(e.to_string());
        let name = format!(
            r"\\.\pipe\ArcoreHub.{}.service.{}.{}.{}",
            channel(),
            current_user_sid().map_err(start_err)?,
            current_session_id().map_err(start_err)?,
            random_hex(16)?
        );
        let mut pipe = create_server(&name, true, &self.security).map_err(start_err)?;
        let child = spawn_in_job(&exe, &["--arcore-pipe", &name], &data_dir, &self.job)
            .map_err(start_err)?;
        let pid = child.pid();
        let fail = |child: &ChildProcess, why: String| {
            let _ = child.kill();
            log(
                "service_start_failed",
                format_args!("app={app_id} pid={pid} reason={why}"),
            );
            ServiceError::Start(why)
        };

        // Wait for the child to connect, noticing early if it exits instead.
        let connected = tokio::time::timeout(START_TIMEOUT, async {
            tokio::select! {
                r = pipe.connect() => r.map_err(|e| e.to_string()),
                code = async {
                    loop {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        if let Some(code) = child.exit_code() {
                            return code;
                        }
                    }
                } => Err(format!("exited with code {code} before connecting")),
            }
        })
        .await;
        match connected {
            Ok(Ok(())) => {}
            Ok(Err(why)) => return Err(fail(&child, why)),
            Err(_) => return Err(fail(&child, "did not connect in time".into())),
        }
        match client_process_id(&pipe) {
            Ok(p) if p == pid => {}
            Ok(other) => {
                return Err(fail(
                    &child,
                    format!("pipe was answered by process {other}, not the service"),
                ));
            }
            Err(e) => return Err(fail(&child, e.to_string())),
        }
        let welcome = match handshake::client(
            &mut pipe,
            ProtocolRange::CURRENT,
            &build_string("arcore-hub-runtime"),
        )
        .await
        {
            Ok(w) => w,
            Err(e) => return Err(fail(&child, format!("handshake: {e}"))),
        };
        let link = MuxClient::new(pipe, welcome.protocol, MAX_HTTP_MESSAGE_BYTES);
        let init = ServiceInit {
            app_id: app_id.to_owned(),
            channel: channel(),
            data_dir,
            database_key_hex,
        };
        let payload =
            serde_json::to_value(&init).map_err(|e| ServiceError::Start(e.to_string()))?;
        if let Err(e) = link.request("service.init", payload, START_TIMEOUT).await {
            return Err(fail(&child, format!("init: {e}")));
        }
        log(
            "service_started",
            format_args!("app={app_id} pid={pid} exe={exe:?}"),
        );
        Ok(Running { child, link })
    }

    /// Services currently running, for `runtime.status`.
    pub async fn status(&self) -> Value {
        let running = self.running.lock().await;
        json!(
            running
                .iter()
                .filter(|(_, r)| r.healthy())
                .map(|(app, r)| json!({ "app_id": app, "pid": r.child.pid() }))
                .collect::<Vec<_>>()
        )
    }

    /// Stop every service. Exiting the runtime does this anyway (the job closes).
    pub async fn stop_all(&self) {
        let mut running = self.running.lock().await;
        for (app, r) in running.drain() {
            let _ = r.child.kill();
            log(
                "service_stopped",
                format_args!("app={app} pid={}", r.child.pid()),
            );
        }
    }
}
