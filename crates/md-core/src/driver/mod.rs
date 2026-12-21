//! Speaker drivers: pure translation between logical operations and GATT bytes (ADR 0005).
//!
//! Safety layer 1: only allow-listed, verified operations exist as types. There is no way to
//! express a write to the volume limit, rename, pairing mode, OTA or any unidentified register.
//!
//! One driver per generation, picked from the services a speaker exposes ([`Driver::detect`]):
//! [`gen3`] (service `fccd` / `aa00`) and [`gen2`] (service `FE8F`).

pub mod gen2;
pub mod gen3;

use crate::{Characteristic, Uuid};
use md_protocol::Source;
use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum DriverError {
    #[error("unexpected value from the speaker: {0}")]
    Decode(String),
    #[error("not supported on this speaker: {0}")]
    Unsupported(String),
    #[error("out of range: {0}")]
    Range(String),
}

const DEVICE_INFO_SERVICE: Uuid = Uuid::sig(0x180a);

/// Device Information model (`2a24`) and firmware (`2a26`), the same on every generation.
fn device_info(reg: Readable) -> Option<Characteristic> {
    let short = match reg {
        Readable::Model => 0x2a24,
        Readable::Firmware => 0x2a26,
        _ => return None,
    };
    Some(Characteristic { service: DEVICE_INFO_SERVICE, characteristic: Uuid::sig(short) })
}

/// Registers the agent may read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Readable {
    Volume,
    /// Read-only property (31 on Woburn III fw 8.2.4; Gen III only). There is deliberately no
    /// write for it.
    VolumeLimit,
    Source,
    Model,
    Firmware,
}

impl Readable {
    pub const ALL: [Readable; 5] =
        [Readable::Volume, Readable::VolumeLimit, Readable::Source, Readable::Model, Readable::Firmware];
}

/// The complete set of writes this agent can ever send to a speaker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Write {
    Volume(u8),
    Source(Source),
}

/// A source register reading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceReading {
    /// `None` for a code without a name (e.g. `0xFF` error).
    pub current: Option<Source>,
    /// Supported-source bitmask from the extended frame (bit = code), if the unit sends one.
    pub supported: Option<u16>,
}

/// What the agent will do on a given unit. Only `verified-here` behaviour is enabled.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Capabilities {
    /// Top of the volume range (Gen III: from the volume limit register; Gen II: per model).
    pub volume_max: Option<u8>,
    pub volume_write: bool,
    /// Sources the agent may switch to.
    pub sources: Vec<Source>,
}

/// Model and firmware strings (UTF-8, trailing NULs trimmed).
pub fn decode_text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).trim_end_matches('\0').trim().to_string()
}

/// Lowercase, without Windows' ` [LE]` suffix, single spaces: `ACTON II [LE]` → `acton ii`.
fn normalize_model(model: &str) -> String {
    let m = model.to_ascii_lowercase();
    let m = m.trim().trim_end_matches("[le]");
    m.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The driver for one connected speaker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Driver {
    Gen3(gen3::Layout),
    Gen2,
}

impl Driver {
    /// Picks the driver from the discovered services: Gen III (modern, then legacy), then Gen II.
    pub fn detect(services: &[Uuid]) -> Option<Driver> {
        gen3::Layout::detect(services)
            .map(Driver::Gen3)
            .or_else(|| services.contains(&gen2::SERVICE).then_some(Driver::Gen2))
    }

    /// Short name for logs.
    pub fn name(self) -> &'static str {
        match self {
            Driver::Gen3(_) => "gen3",
            Driver::Gen2 => "gen2",
        }
    }

    /// The control service.
    pub fn service(self) -> Uuid {
        match self {
            Driver::Gen3(l) => l.service(),
            Driver::Gen2 => gen2::SERVICE,
        }
    }

    /// Where a register lives; `None` if this generation has no such register.
    pub fn characteristic(self, reg: Readable) -> Option<Characteristic> {
        match self {
            Driver::Gen3(l) => Some(l.characteristic(reg)),
            Driver::Gen2 => gen2::characteristic(reg),
        }
    }

    /// Characteristics we subscribe to (volume and source on both generations).
    pub fn notifying(self) -> [Characteristic; 2] {
        match self {
            Driver::Gen3(l) => l.notifying(),
            Driver::Gen2 => gen2::notifying(),
        }
    }

    /// Which readable register a characteristic belongs to, if any.
    pub fn classify(self, ch: Characteristic) -> Option<Readable> {
        Readable::ALL.into_iter().find(|r| self.characteristic(*r) == Some(ch))
    }

    pub fn decode_volume(self, bytes: &[u8], max: Option<u8>) -> Result<u8, DriverError> {
        match self {
            Driver::Gen3(_) => gen3::decode_volume(bytes, max),
            Driver::Gen2 => gen2::decode_volume(bytes, max),
        }
    }

    pub fn decode_source(self, bytes: &[u8]) -> Result<SourceReading, DriverError> {
        match self {
            Driver::Gen3(_) => gen3::decode_source(bytes),
            Driver::Gen2 => gen2::decode_status(bytes),
        }
    }

    /// Encodes a write after checking it against the speaker's capabilities.
    pub fn encode_write(
        self,
        caps: &Capabilities,
        op: Write,
    ) -> Result<(Characteristic, Vec<u8>), DriverError> {
        match self {
            Driver::Gen3(l) => gen3::encode_write(l, caps, op),
            Driver::Gen2 => gen2::encode_write(caps, op),
        }
    }

    /// Capabilities from what the speaker reported. `volume_limit` is Gen III only.
    pub fn capabilities(
        self,
        model: Option<&str>,
        volume_limit: Option<u8>,
        supported_mask: Option<u16>,
    ) -> Capabilities {
        match self {
            Driver::Gen3(_) => gen3::capabilities(model, volume_limit, supported_mask),
            Driver::Gen2 => gen2::capabilities(model),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detection_order() {
        let modern = gen3::Layout::Modern.service();
        let legacy = gen3::Layout::Legacy.service();
        assert_eq!(Driver::detect(&[gen2::SERVICE, modern]), Some(Driver::Gen3(gen3::Layout::Modern)));
        assert_eq!(Driver::detect(&[legacy]), Some(Driver::Gen3(gen3::Layout::Legacy)));
        assert_eq!(Driver::detect(&[Uuid::sig(0x1800), gen2::SERVICE]), Some(Driver::Gen2));
        assert_eq!(Driver::detect(&[Uuid::sig(0x180a)]), None);
    }

    #[test]
    fn classify_round_trips() {
        for d in [Driver::Gen3(gen3::Layout::Modern), Driver::Gen3(gen3::Layout::Legacy), Driver::Gen2] {
            for r in Readable::ALL {
                if let Some(ch) = d.characteristic(r) {
                    assert_eq!(d.classify(ch), Some(r), "{d:?} {r:?}");
                }
            }
            for ch in d.notifying() {
                assert!(matches!(d.classify(ch), Some(Readable::Volume | Readable::Source)));
            }
        }
        assert_eq!(Driver::Gen2.characteristic(Readable::VolumeLimit), None);
    }

    #[test]
    fn model_names_normalize() {
        assert_eq!(normalize_model("ACTON II [LE]"), "acton ii");
        assert_eq!(normalize_model("  Woburn   III "), "woburn iii");
    }
}
