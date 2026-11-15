use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use thiserror::Error;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, LocalFree};
use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};

/// Owned Win32 handle closed on drop.
pub(crate) struct OwnedHandle(pub(crate) HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the handle was returned by a successful Win32 open call and is
            // closed exactly once here.
            unsafe { CloseHandle(self.0) };
        }
    }
}

/// String SID of the user running this process, for example `S-1-5-21-...`.
pub fn current_user_sid() -> io::Result<String> {
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: GetCurrentProcess returns a pseudo-handle; `token` is a valid out pointer.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = OwnedHandle(token);

    let mut needed = 0u32;
    // SAFETY: size query with a null buffer; failure with ERROR_INSUFFICIENT_BUFFER is
    // expected and `needed` receives the required size.
    unsafe { GetTokenInformation(token.0, TokenUser, std::ptr::null_mut(), 0, &mut needed) };
    if needed == 0 {
        return Err(io::Error::last_os_error());
    }
    // u64 storage keeps the TOKEN_USER buffer suitably aligned.
    let mut buf = vec![0u64; (needed as usize).div_ceil(8)];
    // SAFETY: `buf` holds at least `needed` bytes and outlives the call.
    let ok = unsafe {
        GetTokenInformation(
            token.0,
            TokenUser,
            buf.as_mut_ptr().cast(),
            needed,
            &mut needed,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: on success the buffer begins with a TOKEN_USER structure.
    let sid = unsafe { (*buf.as_ptr().cast::<TOKEN_USER>()).User.Sid };

    let mut wide: *mut u16 = std::ptr::null_mut();
    // SAFETY: `sid` points into `buf`, which is alive; `wide` is a valid out pointer.
    if unsafe { ConvertSidToStringSidW(sid, &mut wide) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: ConvertSidToStringSidW returns a NUL-terminated LocalAlloc'd string.
    let s = unsafe {
        let len = (0..).take_while(|&i| *wide.add(i) != 0).count();
        let s = OsString::from_wide(std::slice::from_raw_parts(wide, len));
        LocalFree(wide.cast());
        s
    };
    s.into_string()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-UTF-16 SID"))
}

pub fn process_session_id(pid: u32) -> io::Result<u32> {
    let mut session = 0u32;
    // SAFETY: `session` is a valid out pointer.
    if unsafe { ProcessIdToSessionId(pid, &mut session) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(session)
}

pub fn current_session_id() -> io::Result<u32> {
    // SAFETY: no preconditions.
    process_session_id(unsafe { GetCurrentProcessId() })
}

/// Full Win32 path of a process's executable.
pub fn process_image_path(pid: u32) -> io::Result<PathBuf> {
    // SAFETY: OpenProcess has no memory preconditions; a null result is checked.
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if h.is_null() {
        return Err(io::Error::last_os_error());
    }
    let h = OwnedHandle(h);
    let mut buf = vec![0u16; 32 * 1024];
    let mut len = u32::try_from(buf.len()).unwrap_or(u32::MAX);
    // SAFETY: `buf` has `len` u16 slots; `len` is updated to the written length.
    if unsafe { QueryFullProcessImageNameW(h.0, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len) }
        == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(PathBuf::from(OsString::from_wide(&buf[..len as usize])))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerInfo {
    pub pid: u32,
    pub session: u32,
    pub image: PathBuf,
}

#[derive(Debug, Error)]
pub enum PeerError {
    #[error("could not inspect peer process {pid}: {source}")]
    Inspect { pid: u32, source: io::Error },
    #[error("peer process {pid} is in session {peer}, expected {ours}")]
    WrongSession { pid: u32, peer: u32, ours: u32 },
    #[error("peer process {pid} image {image:?} is outside the trusted directory")]
    UntrustedImage { pid: u32, image: PathBuf },
}

/// Which peer processes may talk to us: same Windows session, executable located
/// directly in `trusted_dir` (the ArcoreHub install directory).
#[derive(Debug, Clone)]
pub struct PeerPolicy {
    trusted_dir: PathBuf,
}

fn canonical(p: &Path) -> io::Result<PathBuf> {
    std::fs::canonicalize(p)
}

impl PeerPolicy {
    pub fn new(trusted_dir: impl AsRef<Path>) -> io::Result<Self> {
        Ok(Self {
            trusted_dir: canonical(trusted_dir.as_ref())?,
        })
    }

    /// Trust executables that sit beside the current executable.
    pub fn siblings_of_current_exe() -> io::Result<Self> {
        let exe = std::env::current_exe()?;
        let dir = exe
            .parent()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "exe has no parent"))?;
        Self::new(dir)
    }

    pub fn trusted_dir(&self) -> &Path {
        &self.trusted_dir
    }

    pub fn verify(&self, pid: u32) -> Result<PeerInfo, PeerError> {
        let inspect = |source| PeerError::Inspect { pid, source };
        let ours = current_session_id().map_err(inspect)?;
        let session = process_session_id(pid).map_err(inspect)?;
        if session != ours {
            return Err(PeerError::WrongSession {
                pid,
                peer: session,
                ours,
            });
        }
        let image = process_image_path(pid).map_err(inspect)?;
        let parent = image.parent().map(canonical).transpose().map_err(inspect)?;
        if parent.as_deref() != Some(self.trusted_dir.as_path()) {
            return Err(PeerError::UntrustedImage { pid, image });
        }
        Ok(PeerInfo {
            pid,
            session,
            image,
        })
    }
}

/// Start `exe` as a detached background process that inherits **no handles**
/// (`bInheritHandles = FALSE`), has no console window, and is in its own process group.
///
/// `std::process::Command` on Windows passes every inheritable handle to the child,
/// which would leak the caller's pipes and handles into the long-lived runtime.
pub fn spawn_detached(exe: &Path) -> io::Result<u32> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::Threading::{
        CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, CreateProcessW, PROCESS_INFORMATION,
        STARTUPINFOW,
    };

    let app: Vec<u16> = exe.as_os_str().encode_wide().chain(Some(0)).collect();
    // Quoted program path as the whole command line; no arguments are passed.
    let mut cmdline: Vec<u16> = std::iter::once(u16::from(b'"'))
        .chain(exe.as_os_str().encode_wide())
        .chain([u16::from(b'"'), 0])
        .collect();
    // SAFETY: zero-initialized plain-old-data Win32 structs.
    let mut si: STARTUPINFOW = unsafe { std::mem::zeroed() };
    si.cb = u32::try_from(std::mem::size_of::<STARTUPINFOW>()).unwrap_or(0);
    // SAFETY: as above.
    let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: `app` and `cmdline` are NUL-terminated and outlive the call; `cmdline`
    // is mutable as CreateProcessW requires; `si`/`pi` are valid pointers.
    let ok = unsafe {
        CreateProcessW(
            app.as_ptr(),
            cmdline.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0, // bInheritHandles = FALSE
            CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW,
            std::ptr::null(),
            std::ptr::null(),
            &si,
            &mut pi,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    drop(OwnedHandle(pi.hThread));
    drop(OwnedHandle(pi.hProcess));
    Ok(pi.dwProcessId)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sid_and_session_resolve() {
        let sid = current_user_sid().expect("sid");
        assert!(sid.starts_with("S-1-"), "{sid}");
        current_session_id().expect("session");
    }

    #[test]
    fn own_process_is_trusted_by_sibling_policy() {
        // SAFETY: no preconditions.
        let pid = unsafe { GetCurrentProcessId() };
        let policy = PeerPolicy::siblings_of_current_exe().expect("policy");
        let info = policy.verify(pid).expect("self is trusted");
        assert_eq!(info.pid, pid);
    }

    #[test]
    fn process_outside_trusted_dir_is_rejected() {
        // SAFETY: no preconditions.
        let pid = unsafe { GetCurrentProcessId() };
        let policy = PeerPolicy::new(std::env::temp_dir()).expect("policy");
        assert!(matches!(
            policy.verify(pid),
            Err(PeerError::UntrustedImage { .. })
        ));
    }
}
