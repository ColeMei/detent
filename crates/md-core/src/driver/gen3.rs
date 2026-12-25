//! Gen III driver (Woburn III, Acton III, Stanmore III, …). Register knowledge and evidence:
//! `docs/research/protocol.md`; what is verified on which unit: `docs/hardware/compatibility.md`.

pub use super::{Capabilities, Readable, SourceReading, Write, decode_text};
use super::{DEVICE_INFO_SERVICE, DriverError};
use crate::{Characteristic, Uuid};
use md_protocol::Source;

/// Low 96 bits of the modern Gen III characteristic base `0000xxxx-1337-1dea-feed-c0ffee70c0de`.
const MODERN_BASE: u128 = 0x1337_1dea_feed_c0ff_ee70_c0de;

/// Which UUID set a unit exposes. It depends on firmware, not model: discover, prefer modern.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    /// Service `0000fccd-0000-1000-8000-00805f9b34fb` (16-bit, SIG base) with characteristics
    /// on the vendor base `0000xxxx-1337-1dea-feed-c0ffee70c0de` (Woburn III fw 8.2.4,
    /// verified here: `experiments/ble/common.py`).
    Modern,
    /// Service `0000aa00-…` SIG base (older firmware, upstream).
    Legacy,
}

impl Layout {
    pub fn service(self) -> Uuid {
        match self {
            Layout::Modern => Uuid::sig(0xfccd),
            Layout::Legacy => Uuid::sig(0xaa00),
        }
    }

    /// Picks the layout from the discovered services; modern wins if both are present.
    pub fn detect(services: &[Uuid]) -> Option<Layout> {
        [Layout::Modern, Layout::Legacy].into_iter().find(|l| services.contains(&l.service()))
    }

    fn control(self, modern: u16, legacy: u16) -> Characteristic {
        let characteristic = match self {
            Layout::Modern => Uuid::with_base(modern, MODERN_BASE),
            Layout::Legacy => Uuid::sig(legacy),
        };
        Characteristic { service: self.service(), characteristic }
    }

    pub fn characteristic(self, reg: Readable) -> Characteristic {
        match reg {
            Readable::Volume => self.control(0x0007, 0xaa08),
            Readable::VolumeLimit => self.control(0x0008, 0xaa09),
            Readable::Source => self.control(0x001b, 0xaa29),
            Readable::Model => {
                Characteristic { service: DEVICE_INFO_SERVICE, characteristic: Uuid::sig(0x2a24) }
            }
            Readable::Firmware => {
                Characteristic { service: DEVICE_INFO_SERVICE, characteristic: Uuid::sig(0x2a26) }
            }
        }
    }

    /// Characteristics we subscribe to (both notify, verified E6).
    pub fn notifying(self) -> [Characteristic; 2] {
        [self.characteristic(Readable::Volume), self.characteristic(Readable::Source)]
    }

    /// Which readable register a notification belongs to, if any.
    pub fn classify(self, ch: Characteristic) -> Option<Readable> {
        Readable::ALL.into_iter().find(|r| self.characteristic(*r) == ch)
    }
}

/// Encodes a write after checking it against the speaker's capabilities.
pub fn encode_write(
    layout: Layout,
    caps: &Capabilities,
    op: Write,
) -> Result<(Characteristic, Vec<u8>), DriverError> {
    match op {
        Write::Volume(v) => {
            let max =
                caps.volume_max.ok_or_else(|| DriverError::Unsupported("volume range unknown".into()))?;
            if !caps.volume_write {
                return Err(DriverError::Unsupported(
                    "volume writes are not verified on this speaker".into(),
                ));
            }
            if v > max {
                return Err(DriverError::Range(format!("volume {v} is above {max}")));
            }
            Ok((layout.characteristic(Readable::Volume), vec![v]))
        }
        Write::Source(s) => {
            if !caps.sources.contains(&s) {
                return Err(DriverError::Unsupported(format!(
                    "source {} is not verified on this speaker",
                    s.name()
                )));
            }
            let code = source_code(s).ok_or_else(|| DriverError::Unsupported(s.name().into()))?;
            Ok((layout.characteristic(Readable::Source), vec![code]))
        }
    }
}

/// Volume register: one byte, `0..=limit`; `>= 0x80` is invalid.
pub fn decode_volume(bytes: &[u8], max: Option<u8>) -> Result<u8, DriverError> {
    match bytes {
        [v] if *v < 0x80 && max.is_none_or(|m| *v <= m) => Ok(*v),
        _ => Err(DriverError::Decode(format!("volume {bytes:02x?}"))),
    }
}

/// Volume limit register: one byte, 1..0x80.
pub fn decode_limit(bytes: &[u8]) -> Result<u8, DriverError> {
    match bytes {
        [v] if (1..0x80).contains(v) => Ok(*v),
        _ => Err(DriverError::Decode(format!("volume limit {bytes:02x?}"))),
    }
}

/// Source register: a plain code byte, or the extended frame
/// `[0xFE, ?, ?, mask_hi, mask_lo, current]`.
pub fn decode_source(bytes: &[u8]) -> Result<SourceReading, DriverError> {
    match bytes {
        [code] => Ok(SourceReading { current: code_source(*code), supported: None }),
        [0xfe, _, _, hi, lo, code] => {
            Ok(SourceReading { current: code_source(*code), supported: Some(u16::from_be_bytes([*hi, *lo])) })
        }
        _ => Err(DriverError::Decode(format!("source {bytes:02x?}"))),
    }
}

const SOURCE_CODES: [(Source, u8); 10] = [
    (Source::Bluetooth, 0),
    (Source::Wifi, 1),
    (Source::Aux, 2),
    (Source::Rca, 3),
    (Source::Optical, 4),
    (Source::Hdmi, 5),
    (Source::BleAudio, 6),
    (Source::UsbC, 7),
    (Source::Broadcast, 8),
    (Source::HdmiEarc, 9),
];

pub fn source_code(s: Source) -> Option<u8> {
    SOURCE_CODES.iter().find(|(n, _)| *n == s).map(|(_, c)| *c)
}

pub fn code_source(code: u8) -> Option<Source> {
    SOURCE_CODES.iter().find(|(_, c)| *c == code).map(|(n, _)| *n)
}

/// Verified-here allow-list (`docs/hardware/compatibility.md`). Unknown models get read-only
/// volume: values are shown, nothing is written.
const VERIFIED: &[(&str, &[Source])] = &[
    // Woburn III fw 8.2.4: volume 0x07 read/write; sources BT 0, AUX 2, RCA 3, HDMI 5.
    ("woburn iii", &[Source::Bluetooth, Source::Aux, Source::Rca, Source::Hdmi]),
];

pub fn capabilities(
    model: Option<&str>,
    volume_limit: Option<u8>,
    supported_mask: Option<u16>,
) -> Capabilities {
    let model = model.map(|m| m.to_ascii_lowercase().split_whitespace().collect::<Vec<_>>().join(" "));
    let verified = model.as_deref().and_then(|m| VERIFIED.iter().find(|(name, _)| m.contains(name)));
    let Some((_, sources)) = verified else {
        return Capabilities { volume_max: volume_limit, volume_write: false, sources: vec![] };
    };
    // If the unit reports a supported mask, never offer a source it says it lacks.
    let sources = sources
        .iter()
        .copied()
        .filter(|s| match (supported_mask, source_code(*s)) {
            (Some(mask), Some(code)) => mask & (1 << code) != 0,
            _ => true,
        })
        .collect();
    Capabilities { volume_max: volume_limit, volume_write: volume_limit.is_some(), sources }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn woburn() -> Capabilities {
        capabilities(Some("Woburn III"), Some(31), None)
    }

    #[test]
    fn uuids_match_the_research_notes() {
        let m = Layout::Modern;
        // Phase 1 scripts (verified on Woburn III fw 8.2.4): 16-bit service, vendor-base characteristics.
        assert_eq!(m.service().to_string(), "0000fccd-0000-1000-8000-00805f9b34fb");
        assert_eq!(
            m.characteristic(Readable::Volume).characteristic.to_string(),
            "00000007-1337-1dea-feed-c0ffee70c0de"
        );
        assert_eq!(
            m.characteristic(Readable::Source).characteristic.to_string(),
            "0000001b-1337-1dea-feed-c0ffee70c0de"
        );
        let l = Layout::Legacy;
        assert_eq!(l.service().to_string(), "0000aa00-0000-1000-8000-00805f9b34fb");
        assert_eq!(
            l.characteristic(Readable::Volume).characteristic.to_string(),
            "0000aa08-0000-1000-8000-00805f9b34fb"
        );
        assert_eq!(l.characteristic(Readable::Source).characteristic, Uuid::sig(0xaa29));
    }

    #[test]
    fn layout_detection_prefers_modern() {
        let both = [Layout::Legacy.service(), Layout::Modern.service()];
        assert_eq!(Layout::detect(&both), Some(Layout::Modern));
        assert_eq!(Layout::detect(&[Layout::Legacy.service()]), Some(Layout::Legacy));
        assert_eq!(Layout::detect(&[Uuid::sig(0x180a)]), None);
    }

    /// Phase 1 bytes (E2, E3, E5, fw 8.2.4); HDMI read 2026-12-25 with its light on.
    #[test]
    fn phase1_bytes() {
        assert_eq!(decode_volume(&[0x09], Some(31)), Ok(9));
        assert_eq!(decode_volume(&[31], Some(31)), Ok(31));
        assert!(decode_volume(&[32], Some(31)).is_err());
        assert!(decode_volume(&[0x80], None).is_err());
        assert!(decode_volume(&[], None).is_err());
        assert_eq!(decode_limit(&[31]), Ok(31));
        for (byte, src) in [(0, Source::Bluetooth), (2, Source::Aux), (3, Source::Rca), (5, Source::Hdmi)] {
            assert_eq!(decode_source(&[byte]).unwrap().current, Some(src));
            let (ch, bytes) = encode_write(Layout::Modern, &woburn(), Write::Source(src)).unwrap();
            assert_eq!((ch, bytes), (Layout::Modern.characteristic(Readable::Source), vec![byte]));
        }
        let (ch, bytes) = encode_write(Layout::Modern, &woburn(), Write::Volume(10)).unwrap();
        assert_eq!((ch, bytes), (Layout::Modern.characteristic(Readable::Volume), vec![10]));
        assert_eq!(decode_source(&[0xff]).unwrap().current, None);
        assert_eq!(decode_text(b"8.2.4\0"), "8.2.4");
    }

    #[test]
    fn extended_source_frame() {
        let r = decode_source(&[0xfe, 0, 0, 0x00, 0b0000_1101, 3]).unwrap();
        assert_eq!(r, SourceReading { current: Some(Source::Rca), supported: Some(0b1101) });
        // Mask without AUX and HDMI (bits 2 and 5 clear) removes them from the verified list.
        let caps = capabilities(Some("WOBURN III"), Some(31), Some(0b1001));
        assert_eq!(caps.sources, vec![Source::Bluetooth, Source::Rca]);
    }

    #[test]
    fn only_verified_writes_exist() {
        let caps = woburn();
        // Every encodable write targets the volume or source register, nothing else.
        let allowed = [
            Layout::Modern.characteristic(Readable::Volume),
            Layout::Modern.characteristic(Readable::Source),
        ];
        let mut ops: Vec<Write> = (0..=31).map(Write::Volume).collect();
        ops.extend(Source::NAMED.map(Write::Source));
        for op in ops {
            if let Ok((ch, _)) = encode_write(Layout::Modern, &caps, op) {
                assert!(allowed.contains(&ch), "{op:?} -> {ch:?}");
                assert_ne!(ch, Layout::Modern.characteristic(Readable::VolumeLimit));
            }
        }
        // Unverified sources and out-of-range volume are rejected.
        assert!(matches!(
            encode_write(Layout::Modern, &caps, Write::Source(Source::HdmiEarc)),
            Err(DriverError::Unsupported(_))
        ));
        assert!(matches!(encode_write(Layout::Modern, &caps, Write::Volume(32)), Err(DriverError::Range(_))));
    }

    #[test]
    fn unknown_models_are_read_only() {
        let caps = capabilities(Some("Stanmore III"), Some(31), None);
        assert_eq!(caps, Capabilities { volume_max: Some(31), volume_write: false, sources: vec![] });
        assert!(encode_write(Layout::Modern, &caps, Write::Volume(5)).is_err());
        let caps = capabilities(None, None, None);
        assert!(encode_write(Layout::Modern, &caps, Write::Volume(5)).is_err());
    }
}
