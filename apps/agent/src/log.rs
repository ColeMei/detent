//! Diagnostic log (ADR 0010): a small rotating file in the config folder, redacted.
//!
//! Device ids never reach the log by construction (`DeviceRef` redacts itself). As a second
//! line of defence every line is scrubbed of Windows Bluetooth device ids, Bluetooth addresses
//! and user SIDs before it is written. Nothing leaves the PC.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// Rotate when the file passes this size; one previous file is kept (`agent.1.log`).
const MAX_BYTES: u64 = 1024 * 1024;

pub struct RotatingFile {
    path: PathBuf,
    file: File,
    size: u64,
}

impl RotatingFile {
    pub fn open(path: &Path) -> io::Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        let size = file.metadata()?.len();
        Ok(Self { path: path.to_path_buf(), file, size })
    }

    fn rotate(&mut self) -> io::Result<()> {
        let old = self.path.with_extension("1.log");
        let _ = std::fs::remove_file(&old);
        std::fs::rename(&self.path, &old)?;
        self.file = OpenOptions::new().create(true).append(true).open(&self.path)?;
        self.size = 0;
        Ok(())
    }
}

impl Write for RotatingFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.size >= MAX_BYTES {
            self.rotate()?;
        }
        let clean = redact(&String::from_utf8_lossy(buf));
        self.file.write_all(clean.as_bytes())?;
        self.size += clean.len() as u64;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

/// Masks Windows Bluetooth device ids (`BluetoothLE#…`, `BluetoothLE…-xx:xx:…`), Bluetooth
/// addresses (`aa:bb:cc:dd:ee:ff`, also with `-`) and SIDs (`S-1-5-21-…`).
pub fn redact(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        if let Some(n) = device_id(rest).or_else(|| address(rest)).or_else(|| sid(rest)) {
            out.push_str("[redacted]");
            rest = &rest[n..];
        } else {
            let ch = rest.chars().next().expect("not empty");
            out.push(ch);
            rest = &rest[ch.len_utf8()..];
        }
    }
    out
}

fn token_len(s: &str) -> usize {
    s.find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ')' | ']' | '}')).unwrap_or(s.len())
}

fn device_id(s: &str) -> Option<usize> {
    (s.starts_with("BluetoothLE#") || s.starts_with("BluetoothLEbt") || s.starts_with("Bluetooth#"))
        .then(|| token_len(s))
}

fn address(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    if b.len() < 17 {
        return None;
    }
    let sep = b[2];
    if sep != b':' && sep != b'-' {
        return None;
    }
    for i in 0..6 {
        let (h, l) = (b[i * 3], b[i * 3 + 1]);
        if !h.is_ascii_hexdigit() || !l.is_ascii_hexdigit() || (i < 5 && b[i * 3 + 2] != sep) {
            return None;
        }
    }
    Some(17)
}

fn sid(s: &str) -> Option<usize> {
    s.starts_with("S-1-5-21-").then(|| token_len(s))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrubs_identifiers() {
        assert_eq!(
            redact("open BluetoothLE#BluetoothLE00:00:00:00:00:00-00:11:22:33:44:55 now"),
            "open [redacted] now"
        );
        assert_eq!(redact("addr 00:11:22:AA:BB:CC, ok"), "addr [redacted], ok");
        assert_eq!(redact("addr 00-11-22-aa-bb-cc"), "addr [redacted]");
        assert_eq!(redact("sid=\"S-1-5-21-1-2-3-1001\""), "sid=\"[redacted]\"");
        let plain = "link held speaker=living connect_ms=4119 at 12:30:45 — fine";
        assert_eq!(redact(plain), plain, "times and text are untouched");
    }

    #[test]
    fn rotates() {
        let dir = std::env::temp_dir().join(format!("md-log-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("agent.log");
        let mut f = RotatingFile::open(&path).unwrap();
        f.size = MAX_BYTES; // pretend it is full
        f.write_all(b"after\n").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "after\n");
        assert!(dir.join("agent.1.log").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
