//! Gen II driver (2018/19: Acton II, Stanmore II, Woburn II). Service `FE8F` with 128-bit
//! characteristics; no bond needed. Register knowledge and evidence:
//! `docs/research/protocol.md`; what is verified on which unit: `docs/hardware/compatibility.md`.

use super::{Capabilities, DriverError, Readable, SourceReading, Write, device_info, normalize_model};
use crate::{Characteristic, Uuid};
use md_protocol::Source;

/// `0000fe8f-0000-1000-8000-00805f9b34fb`.
pub const SERVICE: Uuid = Uuid::sig(0xfe8f);
/// Volume: 1 byte, `0..=max` (Acton II fw 7.1.9: 0–32, read/write/notify, verified here).
const VOLUME: Uuid = Uuid(0x44fa50b2_d0a3_472e_a939_d80cf17638bb);
/// Control / status: reads 5 bytes (byte 0 = source); takes 1-byte commands. The same
/// characteristic also takes play/pause and interaction-sound values (`0x00`/`0x01`,
/// upstream): only the source commands below are ever encoded.
const CONTROL: Uuid = Uuid(0x4446cf5f_12f2_4c1e_afe1_b15797535ba8);

fn ch(characteristic: Uuid) -> Characteristic {
    Characteristic { service: SERVICE, characteristic }
}

pub fn characteristic(reg: Readable) -> Option<Characteristic> {
    match reg {
        Readable::Volume => Some(ch(VOLUME)),
        Readable::Source => Some(ch(CONTROL)),
        Readable::VolumeLimit => None,
        Readable::Model | Readable::Firmware => device_info(reg),
    }
}

/// Both notify (Acton II fw 7.1.9: knob turns and source changes, verified here).
pub fn notifying() -> [Characteristic; 2] {
    [ch(VOLUME), ch(CONTROL)]
}

/// Source write commands (upstream: Stanmore II, Home Assistant integration; BT and AUX
/// verified here on Acton II).
const COMMANDS: [(Source, u8); 3] = [(Source::Bluetooth, 0x0c), (Source::Aux, 0x0d), (Source::Rca, 0x0e)];
/// Status byte 0 (same sources; AUX and BT verified here).
const STATUS: [(Source, u8); 3] = [(Source::Bluetooth, 0x03), (Source::Aux, 0x01), (Source::Rca, 0x04)];

pub fn command_code(s: Source) -> Option<u8> {
    COMMANDS.iter().find(|(n, _)| *n == s).map(|(_, c)| *c)
}

pub fn status_source(code: u8) -> Option<Source> {
    STATUS.iter().find(|(_, c)| *c == code).map(|(n, _)| *n)
}

pub fn status_code(s: Source) -> Option<u8> {
    STATUS.iter().find(|(n, _)| *n == s).map(|(_, c)| *c)
}

/// Volume: one byte, `0..=max`; `>= 0x80` is invalid.
pub fn decode_volume(bytes: &[u8], max: Option<u8>) -> Result<u8, DriverError> {
    match bytes {
        [v] if *v < 0x80 && max.is_none_or(|m| *v <= m) => Ok(*v),
        _ => Err(DriverError::Decode(format!("volume {bytes:02x?}"))),
    }
}

/// Status: byte 0 is the source (`01 00 00 01 01` on AUX, `03 02 00 01 01` on BT); the rest
/// (play state, …) is ignored. No supported-source mask on Gen II.
pub fn decode_status(bytes: &[u8]) -> Result<SourceReading, DriverError> {
    match bytes {
        [code, ..] => Ok(SourceReading { current: status_source(*code), supported: None }),
        [] => Err(DriverError::Decode("empty status".into())),
    }
}

pub fn encode_write(caps: &Capabilities, op: Write) -> Result<(Characteristic, Vec<u8>), DriverError> {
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
            Ok((ch(VOLUME), vec![v]))
        }
        Write::Source(s) => {
            if !caps.sources.contains(&s) {
                return Err(DriverError::Unsupported(format!(
                    "source {} is not verified on this speaker",
                    s.name()
                )));
            }
            let code = command_code(s).ok_or_else(|| DriverError::Unsupported(s.name().into()))?;
            Ok((ch(CONTROL), vec![code]))
        }
    }
}

/// Verified-here allow-list (`docs/hardware/compatibility.md`): exact model name, volume
/// range (Gen II has no limit register), sources.
const VERIFIED: &[(&str, u8, &[Source])] = &[
    // Acton II fw 7.1.9 (230810): volume 0–32 read/write; sources BT 0x0C, AUX 0x0D (no RCA).
    ("acton ii", 32, &[Source::Bluetooth, Source::Aux]),
];

/// Unknown Gen II models are read-only with an unknown range: values are shown, nothing is
/// written.
pub fn capabilities(model: Option<&str>) -> Capabilities {
    let model = model.map(normalize_model);
    match VERIFIED.iter().find(|(name, ..)| model.as_deref() == Some(*name)) {
        Some((_, max, sources)) => {
            Capabilities { volume_max: Some(*max), volume_write: true, sources: sources.to_vec() }
        }
        None => Capabilities::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn acton() -> Capabilities {
        capabilities(Some("ACTON II"))
    }

    #[test]
    fn uuids_match_the_research_notes() {
        assert_eq!(SERVICE.to_string(), "0000fe8f-0000-1000-8000-00805f9b34fb");
        assert_eq!(VOLUME.to_string(), "44fa50b2-d0a3-472e-a939-d80cf17638bb");
        assert_eq!(CONTROL.to_string(), "4446cf5f-12f2-4c1e-afe1-b15797535ba8");
    }

    /// Phase 4 A0 bytes (Acton II fw 7.1.9).
    #[test]
    fn a0_bytes() {
        assert_eq!(decode_volume(&[13], Some(32)), Ok(13));
        assert_eq!(decode_volume(&[32], Some(32)), Ok(32));
        assert!(decode_volume(&[33], Some(32)).is_err());
        assert!(decode_volume(&[0x80], None).is_err());
        assert_eq!(decode_status(&[0x01, 0, 0, 1, 1]).unwrap().current, Some(Source::Aux));
        assert_eq!(decode_status(&[0x03, 2, 0, 1, 1]).unwrap().current, Some(Source::Bluetooth));
        assert_eq!(decode_status(&[0x7f, 0, 0, 1, 1]).unwrap().current, None);
        assert!(decode_status(&[]).is_err());
        let caps = acton();
        assert_eq!(encode_write(&caps, Write::Source(Source::Bluetooth)), Ok((ch(CONTROL), vec![0x0c])));
        assert_eq!(encode_write(&caps, Write::Source(Source::Aux)), Ok((ch(CONTROL), vec![0x0d])));
        assert_eq!(encode_write(&caps, Write::Volume(11)), Ok((ch(VOLUME), vec![11])));
    }

    #[test]
    fn only_verified_writes_exist() {
        let caps = acton();
        let mut ops: Vec<Write> = (0..=40).map(Write::Volume).collect();
        ops.extend(Source::NAMED.map(Write::Source));
        for op in ops {
            if let Ok((c, bytes)) = encode_write(&caps, op) {
                match op {
                    Write::Volume(v) => assert_eq!((c, bytes), (ch(VOLUME), vec![v])),
                    // Never 0x00/0x01 (play/pause, interaction sounds) on the control char.
                    Write::Source(_) => {
                        assert_eq!(c, ch(CONTROL));
                        assert!(matches!(bytes.as_slice(), [0x0c | 0x0d]), "{op:?} -> {bytes:02x?}");
                    }
                }
            }
        }
        assert!(matches!(encode_write(&caps, Write::Volume(33)), Err(DriverError::Range(_))));
        assert!(matches!(encode_write(&caps, Write::Source(Source::Rca)), Err(DriverError::Unsupported(_))));
    }

    #[test]
    fn only_the_acton_ii_is_verified() {
        assert_eq!(capabilities(Some("Acton II [LE]")), acton());
        for other in [Some("ACTON III"), Some("STANMORE II"), Some("Acton"), None] {
            let caps = capabilities(other);
            assert_eq!(caps, Capabilities::default(), "{other:?}");
            assert!(encode_write(&caps, Write::Volume(5)).is_err());
        }
    }
}
