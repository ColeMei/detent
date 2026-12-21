//! User identity of processes (SIDs as `S-1-5-21-…` strings). Local use only: never logged.

use std::ffi::c_void;
use std::io;
use windows::Win32::Foundation::FILETIME;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetProcessTimes, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::core::PWSTR;

/// Closes a handle on drop.
struct Owned(HANDLE);
impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: the handle was returned open by a Win32 call and is closed exactly once.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn win(e: windows::core::Error) -> io::Error {
    io::Error::from_raw_os_error(e.code().0 & 0xffff)
}

/// SID of the user running this process.
pub fn current_user_sid() -> io::Result<String> {
    // SAFETY: GetCurrentProcess returns a pseudo-handle that needs no closing.
    let process = unsafe { GetCurrentProcess() };
    token_user_sid(process)
}

/// SID of the user running process `pid`.
pub fn process_user_sid(pid: u32) -> io::Result<String> {
    // SAFETY: plain query-only open; the handle is owned and closed by `Owned`.
    let process = Owned(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.map_err(win)?);
    token_user_sid(process.0)
}

fn token_user_sid(process: HANDLE) -> io::Result<String> {
    let mut token = HANDLE::default();
    // SAFETY: `token` receives a new handle that `Owned` closes.
    unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) }.map_err(win)?;
    let token = Owned(token);

    let mut len = 0u32;
    // SAFETY: size query with no buffer; it fails with ERROR_INSUFFICIENT_BUFFER and sets `len`.
    let _ = unsafe { GetTokenInformation(token.0, TokenUser, None, 0, &mut len) };
    if len == 0 {
        return Err(io::Error::last_os_error());
    }
    // u64 storage keeps TOKEN_USER suitably aligned.
    let mut buf = vec![0u64; (len as usize).div_ceil(8)];
    // SAFETY: the buffer holds at least `len` bytes.
    unsafe { GetTokenInformation(token.0, TokenUser, Some(buf.as_mut_ptr() as *mut c_void), len, &mut len) }
        .map_err(win)?;
    // SAFETY: on success the buffer starts with a TOKEN_USER whose SID points into the buffer.
    let user = unsafe { &*(buf.as_ptr() as *const TOKEN_USER) };
    let mut text = PWSTR::null();
    // SAFETY: the SID is valid while `buf` lives; `text` is LocalAlloc'd and freed below.
    unsafe { ConvertSidToStringSidW(user.User.Sid, &mut text) }.map_err(win)?;
    // SAFETY: `text` is a NUL-terminated wide string from the call above.
    let sid = unsafe { text.to_string() }.map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e));
    // SAFETY: frees the LocalAlloc'd string exactly once.
    unsafe {
        let _ = LocalFree(Some(HLOCAL(text.0 as *mut c_void)));
    }
    sid
}

/// How long ago this process was created (process start → now), for latency diagnostics.
pub fn process_age() -> Option<std::time::Duration> {
    let (mut created, mut exit, mut kernel, mut user) = Default::default();
    // SAFETY: pseudo-handle of the current process; all out-pointers are valid locals.
    unsafe { GetProcessTimes(GetCurrentProcess(), &mut created, &mut exit, &mut kernel, &mut user) }.ok()?;
    let FILETIME { dwLowDateTime: lo, dwHighDateTime: hi } = created;
    // FILETIME: 100 ns ticks since 1601-01-01 (UTC).
    let ticks = (u64::from(hi) << 32) | u64::from(lo);
    const UNIX_EPOCH_TICKS: u64 = 116_444_736_000_000_000;
    let since_unix = std::time::Duration::from_nanos(ticks.checked_sub(UNIX_EPOCH_TICKS)? * 100);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?;
    now.checked_sub(since_unix)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn own_process_matches_current_user() {
        let me = current_user_sid().unwrap();
        assert!(me.starts_with("S-1-"));
        assert_eq!(process_user_sid(std::process::id()).unwrap(), me);
    }
}
