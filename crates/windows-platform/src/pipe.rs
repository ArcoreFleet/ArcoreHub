use crate::process::{current_session_id, current_user_sid};
use std::ffi::c_void;
use std::io;
use std::os::windows::io::AsRawHandle;
use std::time::{Duration, Instant};
use tokio::net::windows::named_pipe::{
    ClientOptions, NamedPipeClient, NamedPipeServer, PipeMode, ServerOptions,
};
use windows_sys::Win32::Foundation::{ERROR_PIPE_BUSY, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows_sys::Win32::System::Pipes::{GetNamedPipeClientProcessId, GetNamedPipeServerProcessId};

/// Pipe name for the runtime of this user, session and build channel.
///
/// `channel` separates development and production runtimes (TRUST-13) so a development
/// Hub can never connect to a production runtime or vice versa.
pub fn runtime_pipe_name(channel: &str) -> io::Result<String> {
    if channel.is_empty() || !channel.bytes().all(|b| b.is_ascii_lowercase()) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "bad channel"));
    }
    let sid = current_user_sid()?;
    let session = current_session_id()?;
    Ok(format!(
        r"\\.\pipe\ArcoreHub.{channel}.runtime.{sid}.{session}"
    ))
}

/// A security descriptor granting access only to the current user (protected DACL).
pub struct PipeSecurity {
    sd: PSECURITY_DESCRIPTOR,
}

// SAFETY: the descriptor is immutable after creation and only read by the kernel.
unsafe impl Send for PipeSecurity {}
// SAFETY: as above; no interior mutation.
unsafe impl Sync for PipeSecurity {}

impl PipeSecurity {
    pub fn current_user_only() -> io::Result<Self> {
        let sid = current_user_sid()?;
        // D:P   protected DACL, no inherited ACEs
        // (A;;GA;;;<sid>)   generic-all for this user only
        let sddl: Vec<u16> = format!("D:P(A;;GA;;;{sid})")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: `sddl` is NUL-terminated; `sd` is a valid out pointer. The returned
        // descriptor is LocalAlloc'd and freed in Drop.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { sd })
    }

    fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: u32::try_from(std::mem::size_of::<SECURITY_ATTRIBUTES>()).unwrap_or(0),
            lpSecurityDescriptor: self.sd,
            bInheritHandle: 0,
        }
    }
}

impl Drop for PipeSecurity {
    fn drop(&mut self) {
        // SAFETY: `sd` came from ConvertStringSecurityDescriptorToSecurityDescriptorW.
        unsafe { LocalFree(self.sd) };
    }
}

/// Where the connection limit comes from.
///
/// A named pipe is a fixed set of server "instances"; each connected client occupies
/// one, and one more must always be listening for the next client. The cap is the
/// `nMaxInstances` argument of Win32 `CreateNamedPipeW`, which tokio exposes as
/// `ServerOptions::max_instances`, and which this crate sets. It is not a limitation
/// of any library or of Windows at this size: it was a constant we chose (16).
///
/// The real ceilings are Windows' own: 1..=254 instances (255 is
/// `PIPE_UNLIMITED_INSTANCES`, which tokio does not accept), bounded in practice by
/// memory. Creating an instance past the cap fails with `ERROR_PIPE_BUSY` (231). That
/// is a normal "full" signal for a server, not a fault; see [`PIPE_BUSY`].
///
/// Instances a pipe may have unless the caller chooses otherwise.
pub const DEFAULT_MAX_INSTANCES: usize = 16;
/// Largest limit tokio accepts, and Windows' ceiling for a limited pipe.
pub const MAX_PIPE_INSTANCES: usize = 254;

/// `ERROR_PIPE_BUSY`: creating another instance failed because every allowed instance
/// exists. Not fatal for a server: a slot frees when a client disconnects.
pub const PIPE_BUSY: i32 = ERROR_PIPE_BUSY as i32;

/// Create a runtime pipe instance. Pass `first = true` for the very first instance so
/// creation fails if another process already owns the name (anti-squatting and
/// single-runtime ownership, HUB-02).
pub fn create_server(
    name: &str,
    first: bool,
    security: &PipeSecurity,
) -> io::Result<NamedPipeServer> {
    create_server_with_limit(name, first, security, DEFAULT_MAX_INSTANCES)
}

/// [`create_server`] with an explicit instance limit (clamped to 1..=254). One
/// instance is always the listener, so a limit of N serves N - 1 connected clients.
pub fn create_server_with_limit(
    name: &str,
    first: bool,
    security: &PipeSecurity,
    max_instances: usize,
) -> io::Result<NamedPipeServer> {
    let mut attrs = security.attributes();
    let mut opts = ServerOptions::new();
    opts.first_pipe_instance(first)
        .reject_remote_clients(true)
        .pipe_mode(PipeMode::Byte)
        .max_instances(max_instances.clamp(1, MAX_PIPE_INSTANCES));
    // SAFETY: `attrs` points at a valid SECURITY_ATTRIBUTES whose descriptor is kept
    // alive by `security` for the duration of the call.
    unsafe { opts.create_with_security_attributes_raw(name, (&raw mut attrs).cast::<c_void>()) }
}

/// Connect to the runtime pipe, retrying while all instances are busy.
/// Returns `NotFound` promptly if no runtime is listening.
pub async fn connect_client(name: &str, timeout: Duration) -> io::Result<NamedPipeClient> {
    let start = Instant::now();
    loop {
        match ClientOptions::new().pipe_mode(PipeMode::Byte).open(name) {
            Ok(c) => return Ok(c),
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => {
                if start.elapsed() >= timeout {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "runtime pipe busy"));
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(e) => return Err(e),
        }
    }
}

/// Process id of the client connected to a server pipe instance.
pub fn client_process_id(server: &NamedPipeServer) -> io::Result<u32> {
    let mut pid = 0u32;
    // SAFETY: the raw handle is owned by `server`, alive for this call.
    if unsafe { GetNamedPipeClientProcessId(server.as_raw_handle(), &mut pid) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(pid)
}

/// Process id of the server at the other end of a client pipe.
pub fn server_process_id(client: &NamedPipeClient) -> io::Result<u32> {
    let mut pid = 0u32;
    // SAFETY: the raw handle is owned by `client`, alive for this call.
    if unsafe { GetNamedPipeServerProcessId(client.as_raw_handle(), &mut pid) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(pid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn unique_name() -> String {
        format!(
            r"\\.\pipe\ArcoreHub.test.{}.{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default()
        )
    }

    #[tokio::test]
    async fn secured_pipe_connects_and_reports_peer_pids() {
        let name = unique_name();
        let sec = PipeSecurity::current_user_only().expect("sd");
        let server = create_server(&name, true, &sec).expect("server");
        let accept = tokio::spawn(async move {
            server.connect().await.expect("connect");
            let pid = client_process_id(&server).expect("client pid");
            let mut server = server;
            let mut buf = [0u8; 4];
            server.read_exact(&mut buf).await.expect("read");
            (pid, buf)
        });
        let mut client = connect_client(&name, Duration::from_secs(2))
            .await
            .expect("client");
        assert_eq!(
            server_process_id(&client).expect("server pid"),
            std::process::id()
        );
        client.write_all(b"ping").await.expect("write");
        let (pid, buf) = accept.await.expect("join");
        assert_eq!(pid, std::process::id());
        assert_eq!(&buf, b"ping");
    }

    #[tokio::test]
    async fn second_first_instance_is_refused() {
        let name = unique_name();
        let sec = PipeSecurity::current_user_only().expect("sd");
        let _owner = create_server(&name, true, &sec).expect("owner");
        assert!(
            create_server(&name, true, &sec).is_err(),
            "squatting must fail"
        );
        // Additional instances for the same owner are allowed.
        assert!(create_server(&name, false, &sec).is_ok());
    }

    #[tokio::test]
    async fn a_full_pipe_reports_busy_and_recovers_when_a_client_leaves() {
        let name = unique_name();
        let sec = PipeSecurity::current_user_only().expect("sd");
        let first = create_server_with_limit(&name, true, &sec, 2).expect("first");
        let second = create_server_with_limit(&name, false, &sec, 2).expect("second");
        let err = create_server_with_limit(&name, false, &sec, 2)
            .expect_err("third instance must be refused");
        assert_eq!(err.raw_os_error(), Some(PIPE_BUSY), "{err}");
        drop(second);
        assert!(create_server_with_limit(&name, false, &sec, 2).is_ok());
        drop(first);
    }

    #[tokio::test]
    async fn missing_runtime_is_not_found() {
        let err = connect_client(&unique_name(), Duration::from_millis(200))
            .await
            .expect_err("no server");
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn pipe_name_is_scoped_and_validated() {
        let n = runtime_pipe_name("dev").expect("name");
        assert!(n.starts_with(r"\\.\pipe\ArcoreHub.dev.runtime.S-1-"), "{n}");
        assert!(runtime_pipe_name("Dev").is_err());
        assert!(runtime_pipe_name("").is_err());
    }
}
