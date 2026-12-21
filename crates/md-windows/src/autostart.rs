//! Opt-in start at sign-in (off by default): one string value under the current user's
//! `Run` key. Only explicit user actions call [`enable`] / [`disable`]; nothing turns it on
//! by itself. Per-user only, no admin rights, no scheduled task, no service.

use std::ffi::c_void;
use std::io;
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, WIN32_ERROR};
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
};
use windows::core::{HSTRING, PCWSTR};

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// Value name.
pub const VALUE: &str = "Detent";
/// Value name before the rename to Detent; see [`migrate_legacy`].
pub const LEGACY_VALUE: &str = "MarshallDesktopAgent";

fn check(e: WIN32_ERROR) -> io::Result<()> {
    if e.is_ok() { Ok(()) } else { Err(io::Error::from_raw_os_error(e.0 as i32)) }
}

/// The command Windows runs at sign-in for the agent at `agent`: the windowless GUI executable
/// next to it with `--start` (it starts the agent without a console window), or the agent
/// itself when there is no GUI next to it. Quoted.
pub fn command_line(agent: &std::path::Path) -> String {
    let gui = agent.with_file_name(GUI_EXE);
    if gui.exists() { launcher(&gui) } else { format!("\"{}\"", agent.display()) }
}

/// The GUI executable's name; it starts the agent with `--start`.
pub const GUI_EXE: &str = "detent-gui.exe";

fn launcher(gui: &std::path::Path) -> String {
    format!("\"{}\" --start", gui.display())
}

/// Registers `command` to run at sign-in.
pub fn enable(command: &str) -> io::Result<()> {
    set(VALUE, command)
}

/// Removes the entry. Not registered is fine.
pub fn disable() -> io::Result<()> {
    delete(VALUE)
}

/// The registered command, if any.
pub fn current() -> io::Result<Option<String>> {
    get(VALUE)
}

/// If the pre-rename entry exists (the user turned autostart on before), registers `command`
/// under the new name and removes the old one. Never turns autostart on by itself.
pub fn migrate_legacy(command: &str) -> io::Result<bool> {
    if get(LEGACY_VALUE)?.is_none() {
        return Ok(false);
    }
    set(VALUE, command)?;
    delete(LEGACY_VALUE)?;
    Ok(true)
}

fn set(value: &str, command: &str) -> io::Result<()> {
    let data: Vec<u16> = command.encode_utf16().chain(Some(0)).collect();
    let (key, value) = (HSTRING::from(RUN_KEY), HSTRING::from(value));
    // SAFETY: valid NUL-terminated strings; `data` outlives the call and its size is in bytes.
    check(unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            PCWSTR(key.as_ptr()),
            PCWSTR(value.as_ptr()),
            REG_SZ.0,
            Some(data.as_ptr() as *const c_void),
            (data.len() * 2) as u32,
        )
    })
}

fn delete(value: &str) -> io::Result<()> {
    let (key, value) = (HSTRING::from(RUN_KEY), HSTRING::from(value));
    // SAFETY: valid NUL-terminated strings.
    match unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, PCWSTR(key.as_ptr()), PCWSTR(value.as_ptr())) } {
        e if e == ERROR_FILE_NOT_FOUND => Ok(()),
        e => check(e),
    }
}

fn get(value: &str) -> io::Result<Option<String>> {
    let (key, value) = (HSTRING::from(RUN_KEY), HSTRING::from(value));
    let mut buf = vec![0u16; 1024];
    let mut bytes = (buf.len() * 2) as u32;
    // SAFETY: valid strings; `buf` has `bytes` bytes of space.
    let e = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(key.as_ptr()),
            PCWSTR(value.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut c_void),
            Some(&mut bytes),
        )
    };
    if e == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    check(e)?;
    let len = (bytes as usize / 2).saturating_sub(1); // without the NUL
    Ok(Some(String::from_utf16_lossy(&buf[..len])))
}

#[cfg(test)]
mod tests {
    // The registry itself is not touched in tests (it is the user's real sign-in list).
    #[test]
    fn command_line_is_quoted() {
        let exe = std::path::Path::new(r"C:\Program Files\Detent\detent-agent.exe");
        assert_eq!(super::command_line(exe), r#""C:\Program Files\Detent\detent-agent.exe""#);
        let gui = std::path::Path::new(r"C:\Users\A B\Detent\detent-gui.exe");
        assert_eq!(super::launcher(gui), r#""C:\Users\A B\Detent\detent-gui.exe" --start"#);
    }
}
