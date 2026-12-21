//! Preferences (ADR 0013): portable user choices, the same shape in `preferences.toml` and on
//! the wire (`preferences`, `set_preferences`). No device ids here.

use crate::{Source, SpeakerKey};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Largest increase per command without `force` (ADR 0008).
pub const DEFAULT_VOLUME_CAP: u8 = 6;
/// Longest friendly or input name.
pub const MAX_NAME: usize = 40;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    /// The picked speaker: target of the wheel, shortcuts and commands that name no speaker
    /// (ADR 0007). Picked in the panel or the tray menu; the UI never says "default".
    /// Unset: the only speaker, if one. The field keeps its name for stored files.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_speaker: Option<SpeakerKey>,
    /// Largest increase per command without `force` (ADR 0008), 1–31.
    pub volume_cap: u8,
    /// Start the agent at sign-in. Off unless the user turns it on.
    pub autostart: bool,
    /// Mouse wheel over the tray icon changes the picked speaker's volume.
    pub wheel: bool,
    pub theme: Theme,
    /// Opt-in global shortcuts; none by default (ADR 0009).
    pub hotkeys: Hotkeys,
    pub speakers: BTreeMap<SpeakerKey, SpeakerPreferences>,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            default_speaker: None,
            volume_cap: DEFAULT_VOLUME_CAP,
            autostart: false,
            wheel: true,
            theme: Theme::System,
            hotkeys: Hotkeys::default(),
            speakers: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    /// Match Windows.
    #[default]
    System,
    Light,
    Dark,
}

/// Key combinations as text, e.g. `ctrl+alt+up`. Parsed by the agent when it registers them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Hotkeys {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub louder: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quieter: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SpeakerPreferences {
    /// Friendly name; defaults to the model name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// "Never go louder than", 1–31. Unset: no limit. Enforced by the agent for every change,
    /// never written to the speaker.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u8>,
    /// What is connected to each input, e.g. `aux = "This PC"`.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub inputs: BTreeMap<Source, String>,
}

impl Preferences {
    /// Checks ranges and lengths; the message names the field.
    pub fn validate(&self) -> Result<(), String> {
        if !(1..=31).contains(&self.volume_cap) {
            return Err("volume_cap must be 1 to 31".into());
        }
        for (key, s) in &self.speakers {
            if s.limit.is_some_and(|l| !(1..=31).contains(&l)) {
                return Err(format!("speakers.{key}.limit must be 1 to 31"));
            }
            let names = s.name.iter().chain(s.inputs.values());
            if let Some(n) = names.into_iter().find(|n| n.trim().is_empty() || n.chars().count() > MAX_NAME) {
                return Err(format!("speakers.{key}: names must be 1 to {MAX_NAME} characters, got {n:?}"));
            }
            if s.inputs.contains_key(&Source::Unknown) {
                return Err(format!("speakers.{key}.inputs: unknown input"));
            }
        }
        Ok(())
    }

    pub fn speaker(&self, key: &SpeakerKey) -> Option<&SpeakerPreferences> {
        self.speakers.get(key)
    }

    pub fn name(&self, key: &SpeakerKey) -> Option<String> {
        self.speaker(key).and_then(|s| s.name.clone())
    }

    pub fn limit(&self, key: &SpeakerKey) -> Option<u8> {
        self.speaker(key).and_then(|s| s.limit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_validation() {
        let p = Preferences::default();
        assert!(p.wheel && !p.autostart && p.hotkeys == Hotkeys::default());
        assert_eq!((p.volume_cap, p.theme), (6, Theme::System));
        assert!(p.validate().is_ok());

        let mut bad = p.clone();
        let k = SpeakerKey::new("woburn").unwrap();
        bad.speakers.insert(k.clone(), SpeakerPreferences { limit: Some(0), ..Default::default() });
        assert!(bad.validate().unwrap_err().contains("limit"));
        bad.speakers.insert(k, SpeakerPreferences { name: Some(" ".into()), ..Default::default() });
        assert!(bad.validate().unwrap_err().contains("names"));
    }

    #[test]
    fn inputs_are_keyed_by_wire_name() {
        let mut s = SpeakerPreferences::default();
        s.inputs.insert(Source::Aux, "This PC".into());
        let json = serde_json::to_string(&s).unwrap();
        assert_eq!(json, r#"{"inputs":{"aux":"This PC"}}"#);
        assert_eq!(serde_json::from_str::<SpeakerPreferences>(&json).unwrap(), s);
    }
}
