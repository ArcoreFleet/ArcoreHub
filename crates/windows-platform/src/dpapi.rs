//! Windows DPAPI, user scope. Data protected here can be unprotected only by the same
//! Windows user (on this machine, or roaming with their profile). It does not defend
//! against code already running as that user (see SECURITY.md threat table).

use std::io;
use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};

fn blob(data: &[u8]) -> io::Result<CRYPT_INTEGER_BLOB> {
    Ok(CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(data.len())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "data too large"))?,
        pbData: data.as_ptr().cast_mut(),
    })
}

/// Copy a DPAPI output blob into a Vec and free the system allocation.
fn take(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
    // SAFETY: on success DPAPI returns a LocalAlloc'd buffer of `cbData` bytes, which
    // is copied and then freed exactly once.
    unsafe {
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        LocalFree(out.pbData.cast());
        v
    }
}

/// Encrypt `data` for the current user. `entropy` binds the ciphertext to a purpose.
pub fn protect(data: &[u8], entropy: &[u8]) -> io::Result<Vec<u8>> {
    let input = blob(data)?;
    let ent = blob(entropy)?;
    let mut out = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    // SAFETY: input/entropy blobs point at live slices that DPAPI only reads; `out`
    // is a valid out pointer.
    let ok = unsafe {
        CryptProtectData(
            &input,
            std::ptr::null(),
            &ent,
            std::ptr::null(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(take(out))
}

/// Decrypt data produced by [`protect`] with the same `entropy`.
pub fn unprotect(data: &[u8], entropy: &[u8]) -> io::Result<Vec<u8>> {
    let input = blob(data)?;
    let ent = blob(entropy)?;
    let mut out = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    // SAFETY: as in `protect`.
    let ok = unsafe {
        CryptUnprotectData(
            &input,
            std::ptr::null_mut(),
            &ent,
            std::ptr::null(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(take(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_entropy_binding() {
        let secret = [7u8; 32];
        let sealed = protect(&secret, b"arcore.test").expect("protect");
        assert_ne!(sealed.as_slice(), secret.as_slice());
        assert_eq!(
            unprotect(&sealed, b"arcore.test").expect("unprotect"),
            secret
        );
        assert!(unprotect(&sealed, b"other.purpose").is_err());
    }
}
