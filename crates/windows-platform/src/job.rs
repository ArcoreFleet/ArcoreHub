//! Child processes owned by the runtime (spoke services).
//!
//! Every child is created suspended, placed in a Job Object configured with
//! `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`, and only then resumed. The runtime holds the
//! only job handle, so when the runtime exits for any reason, including a crash, the
//! kernel terminates every service it started; none can outlive it or escape the job
//! before assignment.

use crate::process::OwnedHandle;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, CREATE_SUSPENDED, CreateProcessW,
    GetExitCodeProcess, PROCESS_INFORMATION, ResumeThread, STARTUPINFOW, TerminateProcess,
    WaitForSingleObject,
};

/// A Job Object whose processes are killed when its last handle closes.
pub struct KillOnCloseJob(OwnedHandle);

// SAFETY: a job handle may be used from any thread; the kernel synchronizes access.
unsafe impl Send for KillOnCloseJob {}
// SAFETY: as above; no interior mutation on the Rust side.
unsafe impl Sync for KillOnCloseJob {}

impl KillOnCloseJob {
    pub fn new() -> io::Result<Self> {
        // SAFETY: null attributes and name create an unnamed job with default security.
        let h = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if h.is_null() {
            return Err(io::Error::last_os_error());
        }
        let job = Self(OwnedHandle(h));
        // SAFETY: zero-initialized plain-old-data struct.
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `info` is a valid JOBOBJECT_EXTENDED_LIMIT_INFORMATION of the stated
        // size and outlives the call; the job handle is valid.
        let ok = unsafe {
            SetInformationJobObject(
                job.0.0,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                u32::try_from(std::mem::size_of_val(&info)).unwrap_or(0),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(job)
    }
}

/// A started child process. Dropping it does not stop the process; the job does.
pub struct ChildProcess {
    pid: u32,
    process: OwnedHandle,
}

// SAFETY: process handles may be waited on and terminated from any thread.
unsafe impl Send for ChildProcess {}
// SAFETY: as above.
unsafe impl Sync for ChildProcess {}

impl ChildProcess {
    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn has_exited(&self) -> bool {
        // SAFETY: valid process handle owned by self; zero timeout never blocks.
        unsafe { WaitForSingleObject(self.process.0, 0) == WAIT_OBJECT_0 }
    }

    /// Exit code once the process has exited.
    pub fn exit_code(&self) -> Option<u32> {
        if !self.has_exited() {
            return None;
        }
        let mut code = 0u32;
        // SAFETY: valid handle; `code` is a valid out pointer.
        (unsafe { GetExitCodeProcess(self.process.0, &mut code) } != 0).then_some(code)
    }

    pub fn kill(&self) -> io::Result<()> {
        if self.has_exited() {
            return Ok(());
        }
        // SAFETY: valid process handle with PROCESS_TERMINATE (CreateProcessW grants
        // full access to the creator).
        if unsafe { TerminateProcess(self.process.0, 1) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

/// Build a CreateProcessW command line, quoting arguments that contain spaces. Arguments containing quotes, control
/// characters, or a trailing backslash are refused rather than escaped: the runtime
/// only passes values it generated itself.
fn command_line(exe: &Path, args: &[&str]) -> io::Result<Vec<u16>> {
    let mut line: Vec<u16> = Vec::new();
    line.push(u16::from(b'"'));
    line.extend(exe.as_os_str().encode_wide());
    line.push(u16::from(b'"'));
    for arg in args {
        if arg.is_empty()
            || arg.contains('"')
            || arg.ends_with('\\')
            || arg.chars().any(char::is_control)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unsupported child argument",
            ));
        }
        line.push(u16::from(b' '));
        let quote = arg.contains([' ', '\t']);
        if quote {
            line.push(u16::from(b'"'));
        }
        line.extend(arg.encode_utf16());
        if quote {
            line.push(u16::from(b'"'));
        }
    }
    line.push(0);
    Ok(line)
}

/// Start `exe` inside `job`: suspended, assigned, then resumed. Inherits no handles,
/// has no console window, and runs in `cwd`.
pub fn spawn_in_job(
    exe: &Path,
    args: &[&str],
    cwd: &Path,
    job: &KillOnCloseJob,
) -> io::Result<ChildProcess> {
    let app: Vec<u16> = exe.as_os_str().encode_wide().chain(Some(0)).collect();
    let dir: Vec<u16> = cwd.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut cmdline = command_line(exe, args)?;
    // SAFETY: zero-initialized plain-old-data Win32 structs.
    let mut si: STARTUPINFOW = unsafe { std::mem::zeroed() };
    si.cb = u32::try_from(std::mem::size_of::<STARTUPINFOW>()).unwrap_or(0);
    // SAFETY: as above.
    let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: all strings are NUL-terminated and outlive the call; `cmdline` is
    // mutable as required; `si`/`pi` are valid pointers.
    let ok = unsafe {
        CreateProcessW(
            app.as_ptr(),
            cmdline.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0, // bInheritHandles = FALSE
            CREATE_SUSPENDED | CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP,
            std::ptr::null(),
            dir.as_ptr(),
            &si,
            &mut pi,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let thread = OwnedHandle(pi.hThread);
    let child = ChildProcess {
        pid: pi.dwProcessId,
        process: OwnedHandle(pi.hProcess),
    };
    // SAFETY: both handles are valid; the process has not run any code yet.
    if unsafe { AssignProcessToJobObject(job.0.0, child.process.0) } == 0 {
        let err = io::Error::last_os_error();
        let _ = child.kill();
        return Err(err);
    }
    // SAFETY: valid thread handle of the suspended primary thread.
    if unsafe { ResumeThread(thread.0) } == u32::MAX {
        let err = io::Error::last_os_error();
        let _ = child.kill();
        return Err(err);
    }
    Ok(child)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn cmd_exe() -> std::path::PathBuf {
        std::path::PathBuf::from(
            std::env::var("ComSpec").unwrap_or_else(|_| r"C:\Windows\System32\cmd.exe".into()),
        )
    }

    fn wait_exit(child: &ChildProcess) -> bool {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(5) {
            if child.has_exited() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    #[test]
    fn runs_with_arguments_and_reports_exit_code() {
        let job = KillOnCloseJob::new().expect("job");
        let child = spawn_in_job(&cmd_exe(), &["/c", "exit 7"], &std::env::temp_dir(), &job)
            .expect("spawn");
        assert!(wait_exit(&child));
        assert_eq!(child.exit_code(), Some(7));
    }

    #[test]
    fn closing_the_job_kills_its_processes() {
        let job = KillOnCloseJob::new().expect("job");
        let child = spawn_in_job(
            &cmd_exe(),
            &["/c", "ping -n 30 127.0.0.1 >nul"],
            &std::env::temp_dir(),
            &job,
        )
        .expect("spawn");
        std::thread::sleep(Duration::from_millis(200));
        assert!(!child.has_exited());
        drop(job);
        assert!(wait_exit(&child), "job close must terminate the child");
    }

    #[test]
    fn kill_stops_a_child() {
        let job = KillOnCloseJob::new().expect("job");
        let child = spawn_in_job(
            &cmd_exe(),
            &["/c", "ping -n 30 127.0.0.1 >nul"],
            &std::env::temp_dir(),
            &job,
        )
        .expect("spawn");
        child.kill().expect("kill");
        assert!(wait_exit(&child));
    }

    #[test]
    fn refuses_unsafe_arguments() {
        let exe = cmd_exe();
        for bad in ["a\"b", "", "x\\", "a\nb"] {
            assert!(command_line(&exe, &[bad]).is_err(), "{bad:?}");
        }
    }
}
