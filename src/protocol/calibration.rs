//! The controller's 512-byte calibration image and how fields are packed into it.

use super::oem_params::{MIN_SUPPORTED_FW, find_param};

pub const CAL_SIZE: usize = 512;
/// Module name, user name, serial number and software version.
pub const IDENTITY_LEN: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoding {
    /// Single bit within the byte.
    Bit(u8),
    U8,
    /// Big endian.
    U16,
    Ascii(u8),
    Hex(u8),
}

impl Encoding {
    /// Byte offsets and bit masks covered by a field at `offset`.
    #[cfg(test)]
    pub fn touched(self, offset: u16) -> Vec<(usize, u8)> {
        let o = offset as usize;
        match self {
            Encoding::Bit(b) => vec![(o, 1 << b)],
            Encoding::U8 => vec![(o, 0xFF)],
            Encoding::U16 => vec![(o, 0xFF), (o + 1, 0xFF)],
            Encoding::Ascii(n) | Encoding::Hex(n) => {
                (o..o + n as usize).map(|i| (i, 0xFF)).collect()
            }
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct CalImage(pub [u8; CAL_SIZE]);

impl std::fmt::Debug for CalImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "CalImage({})", self.module_name())
    }
}

impl CalImage {
    /// Numeric value of a field, `None` for text fields.
    pub fn get(&self, offset: u16, encoding: Encoding) -> Option<u32> {
        let o = offset as usize;
        match encoding {
            Encoding::Bit(b) => Some(((self.0[o] >> b) & 1) as u32),
            Encoding::U8 => Some(self.0[o] as u32),
            Encoding::U16 => Some(u16::from_be_bytes([self.0[o], self.0[o + 1]]) as u32),
            Encoding::Ascii(_) | Encoding::Hex(_) => None,
        }
    }

    /// Set a numeric field. Neighbouring bits stay untouched; text fields are ignored.
    pub fn set(&mut self, offset: u16, encoding: Encoding, value: u32) {
        let o = offset as usize;
        match encoding {
            Encoding::Bit(b) if value != 0 => self.0[o] |= 1 << b,
            Encoding::Bit(b) => self.0[o] &= !(1 << b),
            Encoding::U8 => self.0[o] = value as u8,
            Encoding::U16 => self.0[o..o + 2].copy_from_slice(&(value as u16).to_be_bytes()),
            Encoding::Ascii(_) | Encoding::Hex(_) => {}
        }
    }

    pub fn text(&self, offset: u16, encoding: Encoding) -> String {
        let bytes = |n: u8| &self.0[offset as usize..offset as usize + n as usize];
        match encoding {
            Encoding::Ascii(n) => bytes(n)
                .iter()
                .map(|&b| b as char)
                .filter(|c| c.is_ascii_graphic() || *c == ' ')
                .collect::<String>()
                .trim()
                .to_string(),
            Encoding::Hex(n) => bytes(n).iter().map(|b| format!("{b:02X}")).collect(),
            _ => self
                .get(offset, encoding)
                .map(|v| v.to_string())
                .unwrap_or_default(),
        }
    }

    /// Value of a catalog parameter by key.
    pub fn value(&self, key: &str) -> Option<u32> {
        let def = find_param(key)?;
        self.get(def.offset, def.encoding)
    }

    pub fn module_name(&self) -> String {
        self.text(0, Encoding::Ascii(8))
    }

    /// Software version, decides which parameters and ranges apply.
    pub fn fw_version(&self) -> u16 {
        u16::from_be_bytes([self.0[16], self.0[17]])
    }

    pub fn identity(&self) -> &[u8] {
        &self.0[..IDENTITY_LEN]
    }

    /// The "KLS"/"KBLS"/"KBSS" families share this layout.
    pub fn check_supported(&self) -> Result<(), String> {
        let is_kls = &self.0[1..3] == b"LS" || &self.0[1..4] == b"BLS" || &self.0[1..4] == b"BSS";
        if !is_kls {
            return Err(format!(
                "Unsupported controller model \"{}\"",
                self.module_name()
            ));
        }
        if self.fw_version() < MIN_SUPPORTED_FW {
            return Err(format!(
                "Unsupported firmware 0x{:04X} (need 0x{MIN_SUPPORTED_FW:04X} or newer)",
                self.fw_version()
            ));
        }
        Ok(())
    }

    /// Low/over voltage limits for the voltage class encoded in the module name
    /// (e.g. "72" in KLS7230S).
    pub fn voltage_limits(&self) -> Option<(u32, u32)> {
        // KBLS/KBSS names carry the class one character later and use the generic range.
        Some(match &self.0[3..5] {
            b"11" => (18, 132),
            b"12" => (18, 136),
            b"14" => (18, 180),
            b"16" => (18, 200),
            b"24" => (8, 35),
            b"32" => (18, 380),
            b"36" => (18, 45),
            b"48" => (18, 62),
            b"60" => (18, 80),
            b"72" => (18, 90),
            b"80" => (
                18,
                u16::from_be_bytes([self.0[23], self.0[24]]) as u32 * 125 / 100,
            ),
            b"84" => (18, 105),
            b"96" => (18, 120),
            _ => return None,
        })
    }

    pub fn to_hex(&self) -> String {
        self.0.iter().map(|b| format!("{b:02X}")).collect()
    }
}

#[cfg(test)]
pub fn test_image(module: &str, fw: u16) -> CalImage {
    let mut img = CalImage([0; CAL_SIZE]);
    img.0[..module.len()].copy_from_slice(module.as_bytes());
    img.0[12..16].copy_from_slice(&[0x12, 0x34, 0x56, 0x78]);
    img.0[16..18].copy_from_slice(&fw.to_be_bytes());
    for (key, v) in [
        ("ctrl_volt", 72),
        ("low_volt", 40),
        ("over_volt", 86),
        ("identify_angle", 85),
        ("tps_dead_low", 20),
        ("tps_dead_high", 80),
        ("max_speed", 4000),
    ] {
        let d = find_param(key).unwrap();
        img.set(d.offset, d.encoding, v);
    }
    img
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packs_fields() {
        let mut img = test_image("KLS7230S", 0x0109);
        img.0[21] = 0b1010_0101;
        img.set(21, Encoding::Bit(6), 1);
        img.set(21, Encoding::Bit(0), 0);
        assert_eq!(img.0[21], 0b1110_0100);

        img.set(107, Encoding::U16, 0x1234);
        assert_eq!(&img.0[107..109], &[0x12, 0x34]);
        assert_eq!(img.get(107, Encoding::U16), Some(0x1234));

        assert_eq!(img.module_name(), "KLS7230S");
        assert_eq!(img.text(12, Encoding::Hex(4)), "12345678");
        assert_eq!(img.fw_version(), 0x0109);
    }

    #[test]
    fn model_gate() {
        assert!(test_image("KLS7230S", 0x0109).check_supported().is_ok());
        assert!(test_image("KBLS7230", 0x0104).check_supported().is_ok());
        assert!(test_image("KAC72300", 0x0109).check_supported().is_err());
        assert!(test_image("KLS7230S", 0x0101).check_supported().is_err());
    }
}
