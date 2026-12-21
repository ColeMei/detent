//! Local clock times in the Windows short time format.

use windows::core::PCWSTR;

/// `secs` from now as a local clock time in the Windows short time format (e.g. `10:12 pm`).
pub fn local_time_in(secs: u64) -> Option<String> {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::Globalization::{GetTimeFormatEx, TIME_NOSECONDS};
    use windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    // SAFETY: plain conversions on local buffers.
    unsafe {
        let now = GetSystemTimeAsFileTime();
        let t = ((u64::from(now.dwHighDateTime) << 32) | u64::from(now.dwLowDateTime)) + secs * 10_000_000;
        let ft = FILETIME { dwLowDateTime: t as u32, dwHighDateTime: (t >> 32) as u32 };
        let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
        FileTimeToSystemTime(&ft, &mut utc).ok()?;
        SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).ok()?;
        let mut buf = [0u16; 64];
        let n = GetTimeFormatEx(PCWSTR::null(), TIME_NOSECONDS, Some(&local), PCWSTR::null(), Some(&mut buf));
        (n > 1).then(|| String::from_utf16_lossy(&buf[..n as usize - 1]))
    }
}
