//! Wire types of the local agent protocol (ADR 0009, spec in `docs/protocol.md`).
//!
//! Line-delimited JSON over a current-user named pipe. Every line is one [`ClientLine`]
//! (client → agent) or [`AgentLine`] (agent → client). This crate has no I/O.

use serde::{Deserialize, Serialize};
use std::fmt;

mod prefs;
pub use prefs::{DEFAULT_VOLUME_CAP, Hotkeys, MAX_NAME, Preferences, SpeakerPreferences, Theme};

/// Protocol version spoken by this crate. Additive changes keep the number (see spec).
pub const PROTOCOL_VERSION: u32 = 1;
/// Longest accepted line in bytes, newline excluded. Longer lines are a protocol error.
pub const MAX_LINE: usize = 64 * 1024;

// ---------------------------------------------------------------------------------------------
// Identity

/// Portable speaker key (ADR 0013): `[a-z0-9-]`, 1–32 chars, starts with a letter or digit.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct SpeakerKey(String);

impl SpeakerKey {
    pub fn new(s: impl Into<String>) -> Result<Self, InvalidKey> {
        let s = s.into();
        let ok = (1..=32).contains(&s.len())
            && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            && !s.starts_with('-');
        if ok { Ok(Self(s)) } else { Err(InvalidKey(s)) }
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for SpeakerKey {
    type Error = InvalidKey;
    fn try_from(s: String) -> Result<Self, InvalidKey> {
        Self::new(s)
    }
}
impl From<SpeakerKey> for String {
    fn from(k: SpeakerKey) -> String {
        k.0
    }
}
impl fmt::Display for SpeakerKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl fmt::Debug for SpeakerKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SpeakerKey({})", self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidKey(pub String);
impl fmt::Display for InvalidKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid speaker key {:?}: use a-z, 0-9 and '-', 1-32 characters", self.0)
    }
}
impl std::error::Error for InvalidKey {}

// ---------------------------------------------------------------------------------------------
// Lines

/// Client → agent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ClientLine {
    /// Must be the first line. `client` is a free-form name for logs, e.g. `detent-cli/0.1.0`.
    Hello {
        protocol: u32,
        client: String,
    },
    Request {
        id: u64,
        command: Command,
    },
}

/// Agent → client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum AgentLine {
    Hello {
        protocol: u32,
        agent: String,
    },
    Reply {
        id: u64,
        #[serde(flatten)]
        outcome: Outcome,
    },
    /// Only on connections that sent `watch`.
    Event {
        event: Event,
    },
    /// Connection-level failure (bad handshake, bad line). The agent closes the connection.
    Error {
        error: ErrorBody,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Ok(Data),
    Error(ErrorBody),
}

/// Every successful reply carries the snapshots it concerns (one speaker or all), plus the
/// extra data of `paired` and the preference commands.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Data {
    pub speakers: Vec<SpeakerSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paired: Option<Vec<PairedSpeaker>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferences: Option<Preferences>,
}

impl Data {
    pub fn speakers(speakers: Vec<SpeakerSnapshot>) -> Self {
        Self { speakers, ..Self::default() }
    }
}

/// A speaker that can be added: paired with Windows (LE control identity), or a nearby Gen II
/// speaker that needs no pairing. Not added yet.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PairedSpeaker {
    /// Opaque local id; pass it back to `add`. Never shown or logged.
    pub device: String,
    /// The name Windows shows (or the advertised name, for a nearby speaker).
    pub name: String,
    /// Looks like a supported speaker (listed first).
    pub supported: bool,
}

// ---------------------------------------------------------------------------------------------
// Commands

/// One self-contained action. Hotkeys, macro keypads and automation store exactly this object
/// (spec § Bindings and automation). `speaker: None` means the picked speaker (`Preferences::default_speaker`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Command {
    /// All known speakers.
    Speakers,
    /// One speaker (or the picked one). `refresh` reads the device first if the link is held.
    Status {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        speaker: Option<SpeakerKey>,
        #[serde(default, skip_serializing_if = "is_false")]
        refresh: bool,
    },
    Volume {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        speaker: Option<SpeakerKey>,
        change: VolumeChange,
        /// Allows an increase above the cap (ADR 0008). Never above the volume limit.
        #[serde(default, skip_serializing_if = "is_false")]
        force: bool,
        /// Trim an increase to the cap instead of failing (mouse wheel, hotkeys).
        #[serde(default, skip_serializing_if = "is_false")]
        clamp: bool,
    },
    Source {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        speaker: Option<SpeakerKey>,
        source: Source,
    },
    /// Hand control away until `resume`, or for `for_secs`.
    Release {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        speaker: Option<SpeakerKey>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        for_secs: Option<u64>,
    },
    Resume {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        speaker: Option<SpeakerKey>,
    },
    /// Turn this connection into an event stream (it can still send requests).
    Watch,
    /// Show the GUI. The agent starts the GUI process if it isn't running, else sends it
    /// `show_gui` (ADR 0011). Replies with all speakers.
    OpenGui {
        #[serde(default, skip_serializing_if = "GuiView::is_panel")]
        view: GuiView,
    },
    /// Speakers that can be added (`Data.paired`): paired with Windows, or nearby Gen II
    /// speakers that need no pairing (found by a scan of up to 10 s).
    Paired,
    /// Adds a speaker by its `device` id from `paired`. Never pairs anything.
    Add {
        device: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    /// Pairs a Gen III speaker that is in pairing mode (LE control identity only, never audio),
    /// waiting up to about a minute for one to show up. Replies with it in `Data.paired`, ready
    /// for `add`. Only on an explicit user action (setup's "Pair a new speaker").
    Pair,
    /// Stops a `pair` that is still looking. A pairing already under way finishes.
    PairCancel,
    /// Forgets a speaker: closes its link and removes the binding. Never unpairs it from
    /// Windows.
    Forget { speaker: SpeakerKey },
    /// The preferences (`Data.preferences`).
    Preferences,
    /// Replaces the preferences; changes apply at once. Replies with the stored result.
    SetPreferences { preferences: Preferences },
    /// Stops the agent (and with it the tray and the GUI), like the tray's Quit Detent. The
    /// reply is written first.
    Quit,
}

/// Which window `open_gui` shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuiView {
    #[default]
    Panel,
    Settings,
    Setup,
    #[serde(other)]
    Unknown,
}

impl GuiView {
    fn is_panel(&self) -> bool {
        *self == GuiView::Panel
    }
}

impl Command {
    /// The wire `type`, for logs.
    pub fn name(&self) -> &'static str {
        match self {
            Command::Speakers => "speakers",
            Command::Status { .. } => "status",
            Command::Volume { .. } => "volume",
            Command::Source { .. } => "source",
            Command::Release { .. } => "release",
            Command::Resume { .. } => "resume",
            Command::Watch => "watch",
            Command::OpenGui { .. } => "open_gui",
            Command::Paired => "paired",
            Command::Add { .. } => "add",
            Command::Pair => "pair",
            Command::PairCancel => "pair_cancel",
            Command::Forget { .. } => "forget",
            Command::Preferences => "preferences",
            Command::SetPreferences { .. } => "set_preferences",
            Command::Quit => "quit",
        }
    }
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VolumeChange {
    /// Absolute step, `0..=volume_max`.
    Set(u8),
    /// Relative steps, e.g. `+2` / `-2`.
    By(i16),
}

/// Input sources by name. The speaker's `sources` list says which ones it actually supports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Bluetooth,
    Wifi,
    Aux,
    Rca,
    Optical,
    Hdmi,
    BleAudio,
    UsbC,
    Broadcast,
    HdmiEarc,
    /// A value this client doesn't know (newer agent).
    #[serde(other)]
    Unknown,
}

impl Source {
    pub const NAMED: [Source; 10] = [
        Source::Bluetooth,
        Source::Wifi,
        Source::Aux,
        Source::Rca,
        Source::Optical,
        Source::Hdmi,
        Source::BleAudio,
        Source::UsbC,
        Source::Broadcast,
        Source::HdmiEarc,
    ];
    pub fn name(self) -> &'static str {
        match self {
            Source::Bluetooth => "bluetooth",
            Source::Wifi => "wifi",
            Source::Aux => "aux",
            Source::Rca => "rca",
            Source::Optical => "optical",
            Source::Hdmi => "hdmi",
            Source::BleAudio => "ble_audio",
            Source::UsbC => "usb_c",
            Source::Broadcast => "broadcast",
            Source::HdmiEarc => "hdmi_earc",
            Source::Unknown => "unknown",
        }
    }
    /// Parses a wire name; also accepts `bt` and `usb-c` style spellings for humans.
    pub fn parse(s: &str) -> Option<Source> {
        let s = s.trim().to_ascii_lowercase().replace('-', "_");
        if s == "bt" {
            return Some(Source::Bluetooth);
        }
        Source::NAMED.into_iter().find(|v| v.name() == s)
    }
}

// ---------------------------------------------------------------------------------------------
// State

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpeakerSnapshot {
    pub key: SpeakerKey,
    /// Friendly name (preferences); defaults to the model name.
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub firmware: Option<String>,
    pub link: Link,
    /// Last known volume; `live` is false unless the link is held.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<Value<u8>>,
    /// Upper end of the volume range, once known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume_max: Option<u8>,
    /// "Never go louder than" (preferences): increases stop here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume_limit: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<Value<Source>>,
    /// Sources this agent will switch to on this speaker (verified only).
    #[serde(default)]
    pub sources: Vec<Source>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Link {
    pub state: LinkState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<WaitReason>,
    /// Milliseconds since the state was entered.
    pub since_ms: u64,
    /// Timed release: seconds until the speaker goes back to waiting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_in_secs: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkState {
    Released,
    Waiting,
    Connecting,
    Held,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitReason {
    /// Evidence that another device holds the control slot: the speaker advertises as on and
    /// nearby, but its control identity is silent. Commands fail at once with `in_use`.
    InUse,
    /// The speaker wasn't seen. Uncertain: it may be off, out of range or in use. Commands
    /// wait for the deadline.
    NotSeen,
    /// The speaker was found, but setting up control keeps failing; retrying with backoff.
    Retrying,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Value<T> {
    pub value: T,
    pub origin: Origin,
    /// Milliseconds since the value was observed.
    pub age_ms: u64,
    /// Target sent, not yet confirmed (optimistic update, ADR 0008).
    #[serde(default, skip_serializing_if = "is_false")]
    pub pending: bool,
    /// False when the link isn't held: show greyed with its age.
    pub live: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    Read,
    Notification,
    OwnWrite,
    #[serde(other)]
    Unknown,
}

// ---------------------------------------------------------------------------------------------
// Events and errors

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    /// A speaker's snapshot changed.
    Speaker { speaker: SpeakerSnapshot },
    /// An accepted change failed later (e.g. a write error after the optimistic update).
    Error { speaker: SpeakerKey, error: ErrorBody },
    /// Addressed to the GUI process: show a window now (`open_gui`, tray click). Other
    /// watchers ignore it.
    ShowGui {
        #[serde(default, skip_serializing_if = "GuiView::is_panel")]
        view: GuiView,
    },
    /// Addressed to the GUI process: the wheel turned over the tray icon (or a shortcut was
    /// pressed) and a change for `speaker` was sent. Show the readout above `anchor`.
    /// `steps` 0: the wheel was pressed, which picked `speaker`; no change was sent.
    Wheel {
        speaker: SpeakerKey,
        steps: i32,
        /// The tray icon's screen rectangle in physical pixels; `None` for shortcuts.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        anchor: Option<ScreenRect>,
    },
    /// A speaker was forgotten.
    SpeakerRemoved { speaker: SpeakerKey },
    /// The preferences changed.
    Preferences { preferences: Preferences },
    #[serde(other)]
    Unknown,
}

/// Screen rectangle in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ErrorBody {
    pub code: ReasonCode,
    pub message: String,
}

impl ErrorBody {
    pub fn new(code: ReasonCode, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }
}

/// Reason codes (ADR 0009). CLI exit codes map 1:1 ([`ReasonCode::exit_code`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasonCode {
    /// The user released the speaker; `resume` first.
    Released,
    /// Another device holds the control slot.
    InUse,
    /// Not connected before the deadline, or the link failed.
    Unreachable,
    /// Connected, but the operation didn't complete before the deadline.
    Timeout,
    /// Increase above the cap without `force`.
    Capped,
    /// Not supported or not verified on this speaker.
    Unsupported,
    /// Malformed or out-of-range command, unknown speaker.
    Invalid,
    /// Handshake or framing error (connection level).
    Protocol,
    /// Agent bug or unexpected failure.
    Internal,
    #[serde(other)]
    Unknown,
}

impl ReasonCode {
    /// Process exit code for the CLI. 0 is success; 10 is used by the CLI for "no agent".
    pub fn exit_code(self) -> i32 {
        match self {
            ReasonCode::Internal | ReasonCode::Unknown => 1,
            ReasonCode::Invalid => 2,
            ReasonCode::Released => 3,
            ReasonCode::InUse => 4,
            ReasonCode::Unreachable => 5,
            ReasonCode::Timeout => 6,
            ReasonCode::Capped => 7,
            ReasonCode::Unsupported => 8,
            ReasonCode::Protocol => 9,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            ReasonCode::Released => "released",
            ReasonCode::InUse => "in_use",
            ReasonCode::Unreachable => "unreachable",
            ReasonCode::Timeout => "timeout",
            ReasonCode::Capped => "capped",
            ReasonCode::Unsupported => "unsupported",
            ReasonCode::Invalid => "invalid",
            ReasonCode::Protocol => "protocol",
            ReasonCode::Internal => "internal",
            ReasonCode::Unknown => "unknown",
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Framing

/// Serialises one line, newline included.
pub fn encode<T: Serialize>(line: &T) -> String {
    let mut s = serde_json::to_string(line).expect("protocol types always serialise");
    s.push('\n');
    s
}

/// Parses one line (trailing `\r\n` / `\n` allowed).
pub fn decode<'a, T: Deserialize<'a>>(line: &'a str) -> Result<T, ErrorBody> {
    let line = line.trim_end_matches(['\n', '\r']);
    if line.len() > MAX_LINE {
        return Err(ErrorBody::new(ReasonCode::Protocol, "line too long"));
    }
    serde_json::from_str(line).map_err(|e| ErrorBody::new(ReasonCode::Protocol, format!("bad line: {e}")))
}
