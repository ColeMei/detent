use std::fmt;

/// A 128-bit Bluetooth UUID. Kept tiny on purpose: we only build and compare them.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Uuid(pub u128);

impl Uuid {
    /// Bluetooth SIG base: `0000xxxx-0000-1000-8000-00805f9b34fb`.
    pub const fn sig(short: u16) -> Uuid {
        Uuid(((short as u128) << 96) | 0x0000_0000_0000_1000_8000_0080_5f9b_34fb)
    }
    /// Base with a custom low 96 bits: `0000xxxx-<base>`.
    pub const fn with_base(short: u16, base_low96: u128) -> Uuid {
        Uuid(((short as u128) << 96) | base_low96)
    }
    pub fn as_u128(self) -> u128 {
        self.0
    }
}

impl fmt::Debug for Uuid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl fmt::Display for Uuid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let v = self.0;
        write!(
            f,
            "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
            (v >> 96) as u32,
            (v >> 80) as u16,
            (v >> 64) as u16,
            (v >> 48) as u16,
            v & 0xffff_ffff_ffff
        )
    }
}

/// A GATT characteristic addressed by service and characteristic UUID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Characteristic {
    pub service: Uuid,
    pub characteristic: Uuid,
}

/// Machine-specific device identity (ADR 0013): the Windows bond id, or a simulator id.
/// `Debug` and `Display` never print it; use [`DeviceRef::expose`] only inside a transport.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct DeviceRef(String);

impl DeviceRef {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }
    /// The raw id, for the transport that has to open it. Never log the result.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for DeviceRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DeviceRef(<redacted>)")
    }
}

impl fmt::Display for DeviceRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<device>")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uuid_formats() {
        assert_eq!(Uuid::sig(0x2a24).to_string(), "00002a24-0000-1000-8000-00805f9b34fb");
    }

    #[test]
    fn device_ref_is_redacted() {
        let d = DeviceRef::new("BluetoothLE#BluetoothLEaa:bb:cc:dd:ee:ff-11:22:33:44:55:66");
        assert_eq!(format!("{d:?} {d}"), "DeviceRef(<redacted>) <device>");
        assert!(d.expose().starts_with("BluetoothLE#"));
    }
}
