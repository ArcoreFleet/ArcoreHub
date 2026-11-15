use crate::{RUNTIME_EXE, build_string, channel};
use arcore_ipc::client::{ClientError, Connection};
use arcore_ipc::handshake::{self, HandshakeError, Welcome};
use arcore_protocol::ProtocolRange;
use arcore_windows_platform::{
    PeerError, PeerInfo, PeerPolicy, connect_client, runtime_pipe_name, server_process_id,
    spawn_detached,
};
use std::io;
use std::path::Path;
use std::time::{Duration, Instant};
use thiserror::Error;
use tokio::net::windows::named_pipe::NamedPipeClient;

pub const DEFAULT_DEADLINE: Duration = Duration::from_secs(5);
/// How long a freshly started runtime may take to answer. It owns its pipe before it
/// opens its encrypted databases, so on a slow machine the first handshake can wait.
const START_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, Error)]
pub enum ConnectError {
    #[error("the ArcoreHub runtime is not running")]
    NotRunning,
    #[error("the runtime pipe is held by an untrusted process: {0}")]
    Untrusted(PeerError),
    /// The pipe's owner exited while we inspected it: a runtime that was stopping.
    #[error("the runtime is restarting")]
    Vanished,
    #[error("could not start the runtime from {path}: {source}")]
    Spawn { path: String, source: io::Error },
    #[error("the runtime did not start within {0:?}")]
    StartTimeout(Duration),
    #[error("runtime version is incompatible with this ArcoreHub: {0}")]
    Handshake(#[from] HandshakeError),
    #[error("runtime connection failed: {0}")]
    Io(#[from] io::Error),
}

pub struct RuntimeClient {
    conn: Connection<NamedPipeClient>,
    server: PeerInfo,
    welcome: Welcome,
}

impl RuntimeClient {
    pub fn server(&self) -> &PeerInfo {
        &self.server
    }

    pub fn welcome(&self) -> &Welcome {
        &self.welcome
    }

    pub async fn request(
        &mut self,
        op: &str,
        payload: serde_json::Value,
    ) -> Result<serde_json::Value, ClientError> {
        self.conn.request(op, payload, DEFAULT_DEADLINE).await
    }

    pub async fn request_with_deadline(
        &mut self,
        op: &str,
        payload: serde_json::Value,
        deadline: Duration,
    ) -> Result<serde_json::Value, ClientError> {
        self.conn.request(op, payload, deadline).await
    }

    /// Accept frames up to `MAX_HTTP_MESSAGE_BYTES`, for connections that carry spoke
    /// HTTP traffic. The runtime accepts that size only from the broker.
    pub fn allow_http_frames(&mut self) {
        self.conn
            .set_max_frame(arcore_protocol::ipc::MAX_HTTP_MESSAGE_BYTES);
    }
}

/// Connect to a running runtime, verifying the server process before any data flows.
pub async fn connect(policy: &PeerPolicy, component: &str) -> Result<RuntimeClient, ConnectError> {
    let name = runtime_pipe_name(&channel())?;
    let mut pipe = match connect_client(&name, Duration::from_secs(2)).await {
        Ok(p) => p,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(ConnectError::NotRunning),
        Err(e) => return Err(e.into()),
    };
    // Anti-squatting: whoever owns the pipe must be our runtime binary. A runtime that
    // is exiting can still own the pipe for a moment; if its process can no longer
    // be inspected, report that as a restart rather than an impersonation.
    let pid = match server_process_id(&pipe) {
        Ok(pid) => pid,
        Err(_) => return Err(ConnectError::Vanished),
    };
    let server = match policy.verify(pid) {
        Ok(s) => s,
        Err(PeerError::Inspect { .. }) => return Err(ConnectError::Vanished),
        Err(e) => return Err(ConnectError::Untrusted(e)),
    };
    let welcome =
        handshake::client(&mut pipe, ProtocolRange::CURRENT, &build_string(component)).await?;
    Ok(RuntimeClient {
        conn: Connection::new(pipe, welcome.protocol),
        server,
        welcome,
    })
}

/// Connect, starting the runtime beside the current executable if none is running
/// (HUB-02). Concurrent starts are safe: only one runtime can own the pipe, the others
/// exit with `AlreadyRunning`.
pub async fn connect_or_start(
    policy: &PeerPolicy,
    component: &str,
) -> Result<RuntimeClient, ConnectError> {
    // Wait out a runtime that is shutting down, then start a new one if needed.
    let waiting = Instant::now();
    loop {
        match connect(policy, component).await {
            Err(ConnectError::NotRunning) => break,
            Err(ConnectError::Vanished) if waiting.elapsed() < START_TIMEOUT => {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            other => return other,
        }
    }
    start_runtime(&policy.trusted_dir().join(RUNTIME_EXE))?;
    let start = Instant::now();
    loop {
        tokio::time::sleep(Duration::from_millis(100)).await;
        match connect(policy, component).await {
            // A runtime we just started may hold its pipe while still opening its
            // databases; a handshake timeout then means "not ready yet", not a mismatch.
            Err(
                ConnectError::NotRunning
                | ConnectError::Vanished
                | ConnectError::Handshake(HandshakeError::Timeout),
            ) if start.elapsed() < START_TIMEOUT => {
                continue;
            }
            Err(ConnectError::NotRunning) => return Err(ConnectError::StartTimeout(START_TIMEOUT)),
            other => return other,
        }
    }
}

fn start_runtime(exe: &Path) -> Result<(), ConnectError> {
    spawn_detached(exe)
        .map(drop)
        .map_err(|source| ConnectError::Spawn {
            path: exe.display().to_string(),
            source,
        })
}
