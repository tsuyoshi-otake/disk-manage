//! GPT GUIDs in their on-disk (mixed-endian) byte form.

use std::fmt;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Guid(pub [u8; 16]);

pub const BASIC_DATA: Guid = Guid::from_str_const("ebd0a0a2-b9e5-4433-87c0-68b6b72699c7");
pub const RECOVERY: Guid = Guid::from_str_const("de94bba4-06d1-4d40-a16a-bfd50179d6ac");
pub const EFI: Guid = Guid::from_str_const("c12a7328-f81f-11d2-ba4b-00a0c93ec93b");
pub const MSR: Guid = Guid::from_str_const("e3c9e316-0b5c-4db8-817d-f92df00215ae");
/// GPT type used while a partition is mid-move. Not a real type; Windows will not mount it.
pub const MOVING: Guid = Guid::from_str_const("7061726d-6f76-4500-8000-6d6f76696e67");

// GPT partition attribute bits (winioctl.h GPT_ATTRIBUTE_* / GPT_BASIC_DATA_ATTRIBUTE_*).
/// Bit 0: the partition is required for the platform to function (Windows keeps it mounted,
/// and it cannot be lost — recovery/ESP/MSR entries carry it).
pub const ATTR_PLATFORM_REQUIRED: u64 = 0x0000_0000_0000_0001;
/// Bit 60: read-only.
pub const ATTR_READ_ONLY: u64 = 0x1000_0000_0000_0000;
/// Bit 61: shadow copy of a Storage Spaces snapshot partition.
pub const ATTR_SHADOW_COPY: u64 = 0x2000_0000_0000_0000;
/// Bit 62: hidden.
pub const ATTR_HIDDEN: u64 = 0x4000_0000_0000_0000;
/// Bit 63: never assign a drive letter.
pub const ATTR_NO_AUTOMOUNT: u64 = 0x8000_0000_0000_0000;
/// What a Windows recovery partition carries (0x8000000000000001).
pub const ATTR_RECOVERY: u64 = ATTR_PLATFORM_REQUIRED | ATTR_NO_AUTOMOUNT;

impl Guid {
    /// Parse the canonical text form (8-4-4-4-12 hex digits).
    pub fn parse(s: &str) -> Option<Guid> {
        let b = s.as_bytes();
        if b.len() != 36 || [8, 13, 18, 23].iter().any(|&i| b[i] != b'-') {
            return None;
        }
        let hex: Vec<u8> = b.iter().copied().filter(|c| *c != b'-').collect();
        if hex.len() != 32 {
            return None;
        }
        let mut text = [0u8; 16];
        for (i, t) in text.iter_mut().enumerate() {
            *t = u8::from_str_radix(std::str::from_utf8(&hex[i * 2..i * 2 + 2]).ok()?, 16).ok()?;
        }
        Some(Guid(swap_fields(text)))
    }

    pub const fn from_str_const(s: &str) -> Guid {
        const fn hex(c: u8) -> u8 {
            match c {
                b'0'..=b'9' => c - b'0',
                b'a'..=b'f' => c - b'a' + 10,
                _ => panic!("bad hex (constants are lowercase)"),
            }
        }
        let s = s.as_bytes();
        let mut text = [0u8; 16];
        let mut i = 0;
        let mut j = 0;
        while i < s.len() {
            if s[i] == b'-' {
                i += 1;
                continue;
            }
            text[j] = hex(s[i]) * 16 + hex(s[i + 1]);
            i += 2;
            j += 1;
        }
        Guid(swap_fields(text))
    }

    pub fn type_name(&self) -> &'static str {
        match *self {
            BASIC_DATA => "data",
            RECOVERY => "recov",
            EFI => "efi",
            MSR => "msr",
            MOVING => "MOVING",
            _ => "other",
        }
    }
}

/// Text form is big-endian for the first three fields, on-disk form little-endian (and back).
const fn swap_fields(t: [u8; 16]) -> [u8; 16] {
    [t[3], t[2], t[1], t[0], t[5], t[4], t[7], t[6], t[8], t[9], t[10], t[11], t[12], t[13], t[14], t[15]]
}

impl fmt::Display for Guid {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let t = swap_fields(self.0);
        for (i, b) in t.iter().enumerate() {
            if matches!(i, 4 | 6 | 8 | 10) {
                f.write_str("-")?;
            }
            write!(f, "{b:02x}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for Guid {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_on_disk_bytes() {
        // Basic data partition GUID as stored in a GPT entry
        let disk = [
            0xa2, 0xa0, 0xd0, 0xeb, 0xe5, 0xb9, 0x33, 0x44, 0x87, 0xc0, 0x68, 0xb6, 0xb7, 0x26, 0x99, 0xc7,
        ];
        assert_eq!(BASIC_DATA.0, disk);
        assert_eq!(Guid::parse("ebd0a0a2-b9e5-4433-87c0-68b6b72699c7"), Some(BASIC_DATA));
        assert_eq!(BASIC_DATA.to_string(), "ebd0a0a2-b9e5-4433-87c0-68b6b72699c7");
        assert_eq!(format!("{BASIC_DATA:?}"), "ebd0a0a2-b9e5-4433-87c0-68b6b72699c7");
        // every hex digit value goes through from_str_const
        assert_eq!(MOVING.to_string(), "7061726d-6f76-4500-8000-6d6f76696e67");
        assert_eq!(Guid::from_str_const("01234567-89ab-cdef-fedc-ba9876543210").to_string(), "01234567-89ab-cdef-fedc-ba9876543210");
        assert_eq!(Guid::parse("01234567-89AB-CDEF-FEDC-BA9876543210").unwrap().to_string(), "01234567-89ab-cdef-fedc-ba9876543210");
    }

    #[test]
    fn parse_rejects_malformed() {
        for s in [
            "",
            "ebd0a0a2b9e5443387c068b6b72699c7",
            "ebd0a0a2-b9e5-4433-87c0-68b6b72699c",
            "ebd0a0a2-b9e5-4433-87c0-68b6b72699c7x",
            "ebd0a0a2-b9e5-4433-87c0+68b6b72699c7",
            "ebd0a0a2-b9e5-4433-87c0-68b6b72699cg",
        ] {
            assert_eq!(Guid::parse(s), None, "{s:?}");
        }
    }

    #[test]
    fn type_names() {
        assert_eq!(BASIC_DATA.type_name(), "data");
        assert_eq!(RECOVERY.type_name(), "recov");
        assert_eq!(EFI.type_name(), "efi");
        assert_eq!(MSR.type_name(), "msr");
        assert_eq!(MOVING.type_name(), "MOVING");
        assert_eq!(Guid([0; 16]).type_name(), "other");
    }
}
