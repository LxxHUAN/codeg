//! Data directory shared by the computer helper and its host.

use std::path::PathBuf;

/// Where the helper keeps the driver's per-launch home directories.
///
/// Computed from the account database, not from `$HOME`: the helper's
/// decisions do not read the environment it inherited.
pub fn helper_data_dir() -> Option<PathBuf> {
    #[cfg(unix)]
    {
        let home = account_home_dir()?;
        let base = if cfg!(target_os = "macos") {
            home.join("Library").join("Application Support")
        } else {
            home.join(".local").join("share")
        };
        Some(base.join("app.codeg").join("computer-helper"))
    }
    #[cfg(windows)]
    {
        dirs::data_local_dir().map(|d| d.join("app.codeg").join("computer-helper"))
    }
}

/// This user's home directory from `getpwuid_r`.
#[cfg(unix)]
fn account_home_dir() -> Option<PathBuf> {
    use std::ffi::CStr;
    use std::os::unix::ffi::OsStrExt;
    let mut buf = vec![0 as libc::c_char; 16 * 1024];
    let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    // SAFETY: all out-parameters point at live, correctly sized storage.
    let rc = unsafe {
        libc::getpwuid_r(
            libc::getuid(),
            &mut pwd,
            buf.as_mut_ptr(),
            buf.len(),
            &mut result,
        )
    };
    if rc != 0 || result.is_null() || pwd.pw_dir.is_null() {
        return None;
    }
    // SAFETY: `pw_dir` points into `buf`, NUL-terminated by getpwuid_r.
    let dir = unsafe { CStr::from_ptr(pwd.pw_dir) };
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(dir.to_bytes())))
}
