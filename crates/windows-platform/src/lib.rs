//! Windows primitives for the ArcoreHub runtime transport (IPC-01, TRUST-12).
//!
//! Layered defenses for the local runtime pipe:
//!
//! 1. **Name scoping**: one pipe per Windows user SID and session, per build channel.
//! 2. **Protected DACL**: only the current user's SID has access; inherited ACEs are
//!    blocked (`D:P`). Other users, including other sessions' users, cannot connect.
//! 3. **Remote rejection**: `PIPE_REJECT_REMOTE_CLIENTS` refuses SMB/network clients.
//! 4. **Anti-squatting**: the runtime creates the first instance with
//!    `FILE_FLAG_FIRST_PIPE_INSTANCE`, so it fails if anyone already owns the name;
//!    clients verify the *server* process image before trusting it.
//! 5. **Peer verification**: both ends resolve the peer's process id, require the same
//!    Windows session, and require its executable to live in the trusted install
//!    directory.
//!
//! Same-user ACLs cannot stop malware already running as the user (see SECURITY.md).
//! Authenticode verification of the peer image is a planned addition (TRUST-12).

#[cfg(windows)]
mod dpapi;
#[cfg(windows)]
mod folders;
#[cfg(windows)]
mod job;
#[cfg(windows)]
mod pipe;
#[cfg(windows)]
mod process;

#[cfg(windows)]
pub use dpapi::{protect, unprotect};
#[cfg(windows)]
pub use folders::{DiskSpace, disk_space, local_app_data};
#[cfg(windows)]
pub use job::{ChildProcess, KillOnCloseJob, spawn_in_job};
#[cfg(windows)]
pub use pipe::{
    DEFAULT_MAX_INSTANCES, MAX_PIPE_INSTANCES, PIPE_BUSY, PipeSecurity, client_process_id,
    connect_client, create_server, create_server_with_limit, runtime_pipe_name, server_process_id,
};
#[cfg(windows)]
pub use process::{
    PeerError, PeerInfo, PeerPolicy, current_session_id, current_user_sid, process_image_path,
    process_session_id, spawn_detached,
};
