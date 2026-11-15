use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::UI::Shell::{FOLDERID_LocalAppData, KF_FLAG_DEFAULT, SHGetKnownFolderPath};

/// The current user's Local AppData folder, resolved through the Shell rather than the
/// `LOCALAPPDATA` environment variable, which a launching process could redirect.
pub fn local_app_data() -> io::Result<PathBuf> {
    let mut raw: *mut u16 = std::ptr::null_mut();
    // SAFETY: FOLDERID_LocalAppData is a static GUID; `raw` is a valid out pointer.
    let hr = unsafe {
        SHGetKnownFolderPath(
            &FOLDERID_LocalAppData,
            KF_FLAG_DEFAULT as u32,
            std::ptr::null_mut(),
            &mut raw,
        )
    };
    let result = if hr >= 0 && !raw.is_null() {
        // SAFETY: on success `raw` is a NUL-terminated wide string.
        let path = unsafe {
            let len = (0..).take_while(|&i| *raw.add(i) != 0).count();
            OsString::from_wide(std::slice::from_raw_parts(raw, len))
        };
        Ok(PathBuf::from(path))
    } else {
        Err(io::Error::other(format!(
            "SHGetKnownFolderPath failed: 0x{hr:08x}"
        )))
    };
    // SAFETY: the buffer must be freed with CoTaskMemFree even on failure; null is allowed.
    unsafe { CoTaskMemFree(raw.cast()) };
    result
}

/// Space on the volume that holds a folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiskSpace {
    /// Free bytes this user may use (quotas apply). This is the figure to show as
    /// "remaining space".
    pub available: u64,
    /// Size of the volume.
    pub total: u64,
    /// Free bytes on the volume, ignoring quotas.
    pub free: u64,
}

/// Space on the volume holding `path`. A folder that does not exist yet is measured
/// through its nearest existing parent, so the answer is the same once it is created.
pub fn disk_space(path: &Path) -> io::Result<DiskSpace> {
    let existing = path
        .ancestors()
        .find(|p| p.is_dir())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no existing folder"))?;
    let wide: Vec<u16> = existing
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let (mut available, mut total, mut free) = (0u64, 0u64, 0u64);
    // SAFETY: `wide` is NUL-terminated and outlives the call; the three out pointers are
    // valid for writes.
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut available, &mut total, &mut free) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(DiskSpace {
        available,
        total,
        free,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn disk_space_is_consistent_and_works_for_a_folder_not_created_yet() {
        let here = std::env::temp_dir();
        let s = super::disk_space(&here).expect("disk space");
        assert!(s.total > 0, "{s:?}");
        assert!(s.available <= s.free && s.free <= s.total, "{s:?}");
        let missing = here.join("arcore-not-created-yet").join("a").join("b");
        assert_eq!(
            super::disk_space(&missing).expect("via parent").total,
            s.total
        );
        assert!(super::disk_space(std::path::Path::new("")).is_err());
    }

    #[test]
    fn resolves_an_existing_directory() {
        let p = super::local_app_data().expect("known folder");
        assert!(p.is_dir(), "{p:?}");
    }
}
