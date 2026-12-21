//! Local configuration (ADR 0013), three files in one folder, none of them ever in the repo:
//!
//! - `preferences.toml`: portable user choices, keyed by speaker key;
//! - `devices.toml`: this machine's bindings from speaker key to the Windows bond (private);
//! - `state.toml`: runtime state that must survive restarts (paused flags).
//!
//! Missing files are normal (defaults apply). Writes are atomic (temp file + rename).

use anyhow::Context;
use md_protocol::SpeakerKey;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Folder name under `%LOCALAPPDATA%`.
const FOLDER: &str = "detent";
/// The folder before the rename to Detent, moved once so the bound speaker and preferences survive.
const LEGACY_FOLDER: &str = "marshall-desktop";

/// `--config-dir`, else `%LOCALAPPDATA%\detent` (moving the pre-rename folder there first).
pub fn dir(config_dir: Option<&Path>) -> anyhow::Result<PathBuf> {
    match config_dir {
        Some(d) => Ok(d.to_path_buf()),
        None => {
            let base = std::env::var_os("LOCALAPPDATA").context("LOCALAPPDATA is not set")?;
            migrate_legacy(Path::new(&base))
        }
    }
}

/// Moves `<base>\marshall-desktop` to `<base>\detent` unless the new folder already exists.
/// Fails (rather than starting empty) while the old agent still has its log open.
fn migrate_legacy(base: &Path) -> anyhow::Result<PathBuf> {
    let (old, new) = (base.join(LEGACY_FOLDER), base.join(FOLDER));
    if !new.exists() && old.is_dir() {
        std::fs::rename(&old, &new).with_context(|| {
            format!(
                "moving {} to {}: quit the old agent (tray icon > Quit agent) and start again",
                old.display(),
                new.display()
            )
        })?;
    }
    Ok(new)
}

fn load<T: DeserializeOwned + Default>(dir: &Path, file: &str) -> anyhow::Result<T> {
    let path = dir.join(file);
    match std::fs::read_to_string(&path) {
        Ok(text) => toml::from_str(&text).with_context(|| format!("reading {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

fn save<T: Serialize>(dir: &Path, file: &str, header: &str, value: &T) -> anyhow::Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let path = dir.join(file);
    let tmp = dir.join(format!("{file}.tmp"));
    let text = format!("{header}{}", toml::to_string(value)?);
    std::fs::write(&tmp, text).with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, &path).with_context(|| format!("replacing {}", path.display()))
}

fn key(k: &str, file: &str) -> anyhow::Result<SpeakerKey> {
    SpeakerKey::new(k).with_context(|| format!("bad speaker key in {file}: {k}"))
}

// ---------------------------------------------------------------------------------------------
// devices.toml

const DEVICES: &str = "devices.toml";
const DEVICES_HEADER: &str =
    "# Machine-specific speaker bindings (ADR 0013). Private: never commit or share.\n\n";

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Devices {
    #[serde(default)]
    pub speakers: BTreeMap<String, DeviceEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceEntry {
    /// The Windows bond id of the LE control identity.
    pub device: String,
    /// The name Windows showed when it was bound; also used to recognise the speaker's adverts.
    #[serde(default)]
    pub windows_name: Option<String>,
}

impl Devices {
    pub fn load(dir: &Path) -> anyhow::Result<Devices> {
        load(dir, DEVICES)
    }

    pub fn save(&self, dir: &Path) -> anyhow::Result<()> {
        save(dir, DEVICES, DEVICES_HEADER, self)
    }

    pub fn bind(&mut self, key: &SpeakerKey, entry: DeviceEntry) {
        self.speakers.insert(key.to_string(), entry);
    }

    /// Forgets a binding. Never unpairs anything (ADR 0007).
    pub fn remove(&mut self, key: &SpeakerKey) -> bool {
        self.speakers.remove(key.as_str()).is_some()
    }

    /// Already bound under any key.
    pub fn is_bound(&self, device: &str) -> Option<&str> {
        self.speakers.iter().find(|(_, e)| e.device == device).map(|(k, _)| k.as_str())
    }

    pub fn entries(&self) -> anyhow::Result<Vec<(SpeakerKey, DeviceEntry)>> {
        self.speakers.iter().map(|(k, e)| Ok((key(k, DEVICES)?, e.clone()))).collect()
    }
}

// ---------------------------------------------------------------------------------------------
// preferences.toml

const PREFERENCES: &str = "preferences.toml";
const PREFERENCES_HEADER: &str = "# Preferences (ADR 0013). Portable: no device ids here.\n\n";

pub use md_protocol::Preferences;

/// `preferences.toml` on disk; the type itself is the protocol's (`preferences` command).
pub trait PreferencesFile: Sized {
    fn load(dir: &Path) -> anyhow::Result<Self>;
    fn save(&self, dir: &Path) -> anyhow::Result<()>;
}

impl PreferencesFile for Preferences {
    fn load(dir: &Path) -> anyhow::Result<Preferences> {
        let p: Preferences = load(dir, PREFERENCES)?;
        p.validate().map_err(|e| anyhow::anyhow!("{PREFERENCES}: {e}"))?;
        Ok(p)
    }

    fn save(&self, dir: &Path) -> anyhow::Result<()> {
        save(dir, PREFERENCES, PREFERENCES_HEADER, self)
    }
}

// ---------------------------------------------------------------------------------------------
// state.toml

const STATE: &str = "state.toml";
const STATE_HEADER: &str = "# Runtime state (ADR 0013), written by the agent. Private.\n\n";

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RuntimeState {
    pub speakers: BTreeMap<String, SpeakerRuntime>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SpeakerRuntime {
    /// Released (paused) by the user.
    pub released: bool,
    /// Timed release: resumes at this time (Unix seconds).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_until: Option<u64>,
}

impl RuntimeState {
    pub fn load(dir: &Path) -> anyhow::Result<RuntimeState> {
        load(dir, STATE)
    }

    pub fn save(&self, dir: &Path) -> anyhow::Result<()> {
        save(dir, STATE, STATE_HEADER, self)
    }

    /// Start state for a speaker at `now` (Unix seconds): `(released, release_for)`. A timed
    /// release that expired while the agent was off starts Waiting.
    pub fn start(&self, key: &SpeakerKey, now: u64) -> (bool, Option<std::time::Duration>) {
        match self.speakers.get(key.as_str()) {
            Some(SpeakerRuntime { released: true, release_until: None }) => (true, None),
            Some(SpeakerRuntime { released: true, release_until: Some(t) }) if *t > now => {
                (true, Some(std::time::Duration::from_secs(t - now)))
            }
            _ => (false, None),
        }
    }
}

pub fn now_unix() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    #[test]
    fn legacy_folder_moves_once() {
        let base = temp("legacy");
        std::fs::create_dir_all(base.join(LEGACY_FOLDER)).unwrap();
        std::fs::write(base.join(LEGACY_FOLDER).join("devices.toml"), "x").unwrap();
        let dir = migrate_legacy(&base).unwrap();
        assert_eq!(dir, base.join(FOLDER));
        assert!(dir.join("devices.toml").exists() && !base.join(LEGACY_FOLDER).exists());

        // A new folder always wins: a later legacy folder is left alone.
        std::fs::create_dir_all(base.join(LEGACY_FOLDER)).unwrap();
        migrate_legacy(&base).unwrap();
        assert!(base.join(LEGACY_FOLDER).exists() && dir.join("devices.toml").exists());
    }

    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("md-config-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn k(s: &str) -> SpeakerKey {
        SpeakerKey::new(s).unwrap()
    }

    #[test]
    fn devices_round_trip() {
        let dir = temp("devices");
        let mut d = Devices::default();
        d.bind(&k("living"), DeviceEntry { device: "dev-1".into(), windows_name: Some("X".into()) });
        d.save(&dir).unwrap();
        let text = std::fs::read_to_string(dir.join("devices.toml")).unwrap();
        assert!(text.starts_with("# Machine-specific"));
        let mut back = Devices::load(&dir).unwrap();
        assert_eq!(back.entries().unwrap()[0].1.device, "dev-1");
        assert_eq!(back.is_bound("dev-1"), Some("living"));
        assert!(back.remove(&k("living")));
        assert!(Devices::load(&dir.join("missing")).unwrap().speakers.is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn preferences_defaults_and_validation() {
        let dir = temp("prefs");
        let p = Preferences::load(&dir).unwrap();
        assert_eq!(p, Preferences::default());
        assert!(!p.autostart, "autostart is off by default");
        assert_eq!(p.volume_cap, 6);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("preferences.toml"),
            "default_speaker = \"living\"\nfuture_option = 1\n[speakers.living]\nname = \"Living room\"\n",
        )
        .unwrap();
        let p = Preferences::load(&dir).unwrap();
        assert_eq!(p.default_speaker, Some(k("living")));
        assert_eq!(p.name(&k("living")).as_deref(), Some("Living room"));
        assert_eq!(p.volume_cap, 6, "missing keys keep defaults; unknown keys are ignored");
        std::fs::write(dir.join("preferences.toml"), "volume_cap = 0\n").unwrap();
        assert!(Preferences::load(&dir).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn runtime_state_start() {
        let dir = temp("state");
        let mut s = RuntimeState::default();
        s.speakers.insert("paused".into(), SpeakerRuntime { released: true, release_until: None });
        s.speakers.insert("timed".into(), SpeakerRuntime { released: true, release_until: Some(1_000) });
        s.save(&dir).unwrap();
        let s = RuntimeState::load(&dir).unwrap();
        assert_eq!(s.start(&k("paused"), 500), (true, None));
        assert_eq!(s.start(&k("timed"), 400), (true, Some(std::time::Duration::from_secs(600))));
        assert_eq!(s.start(&k("timed"), 1_000), (false, None), "expired while the agent was off");
        assert_eq!(s.start(&k("other"), 0), (false, None));
        assert!(!dir.join("state.toml.tmp").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
