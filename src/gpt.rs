//! Raw GPT reading and writing (UEFI spec 2.10, chapter 5).
//!
//! ssdclone copies the source's partition entry array byte for byte (same disk GUID, partition
//! GUIDs, attributes, names) and only rebuilds the headers for the target disk's size, so the
//! cloned Windows finds its BCD / MountedDevices references unchanged.

use crate::guid::Guid;

pub const SIGNATURE: &[u8; 8] = b"EFI PART";
const HEADER_SIZE: u32 = 92;

/// CRC-32 (IEEE 802.3, reflected, as used by GPT).
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

fn u64_at(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    pub my_lba: u64,
    pub alt_lba: u64,
    pub first_usable: u64,
    pub last_usable: u64,
    pub disk_guid: Guid,
    pub entries_lba: u64,
    pub num_entries: u32,
    pub entry_size: u32,
    pub entries_crc: u32,
}

impl Header {
    /// Parse and validate (signature, size, header CRC) one header sector.
    pub fn parse(sector: &[u8]) -> Result<Header, String> {
        if sector.len() < HEADER_SIZE as usize || &sector[0..8] != SIGNATURE {
            return Err("no GPT signature".into());
        }
        let size = u32_at(sector, 12);
        if size < HEADER_SIZE || size as usize > sector.len() {
            return Err(format!("bad GPT header size {size}"));
        }
        let mut h = sector[..size as usize].to_vec();
        h[16..20].fill(0);
        if crc32(&h) != u32_at(sector, 16) {
            return Err("GPT header CRC mismatch".into());
        }
        let num_entries = u32_at(sector, 80);
        let entry_size = u32_at(sector, 84);
        if entry_size < 128 || !entry_size.is_multiple_of(8) || num_entries == 0 || num_entries > 1024 {
            return Err(format!("unsupported GPT entry layout {num_entries} x {entry_size}"));
        }
        Ok(Header {
            my_lba: u64_at(sector, 24),
            alt_lba: u64_at(sector, 32),
            first_usable: u64_at(sector, 40),
            last_usable: u64_at(sector, 48),
            disk_guid: Guid(sector[56..72].try_into().unwrap()),
            entries_lba: u64_at(sector, 72),
            num_entries,
            entry_size,
            entries_crc: u32_at(sector, 88),
        })
    }

    pub fn entries_bytes(&self) -> u64 {
        self.num_entries as u64 * self.entry_size as u64
    }

    /// Serialize into a full sector (rest zero), computing the header CRC.
    pub fn to_sector(&self, sector_size: usize) -> Vec<u8> {
        let mut s = vec![0u8; sector_size];
        s[0..8].copy_from_slice(SIGNATURE);
        s[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes());
        s[12..16].copy_from_slice(&HEADER_SIZE.to_le_bytes());
        s[24..32].copy_from_slice(&self.my_lba.to_le_bytes());
        s[32..40].copy_from_slice(&self.alt_lba.to_le_bytes());
        s[40..48].copy_from_slice(&self.first_usable.to_le_bytes());
        s[48..56].copy_from_slice(&self.last_usable.to_le_bytes());
        s[56..72].copy_from_slice(&self.disk_guid.0);
        s[72..80].copy_from_slice(&self.entries_lba.to_le_bytes());
        s[80..84].copy_from_slice(&self.num_entries.to_le_bytes());
        s[84..88].copy_from_slice(&self.entry_size.to_le_bytes());
        s[88..92].copy_from_slice(&self.entries_crc.to_le_bytes());
        let crc = crc32(&s[..HEADER_SIZE as usize]);
        s[16..20].copy_from_slice(&crc.to_le_bytes());
        s
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub index: u32,
    pub ptype: Guid,
    pub id: Guid,
    pub first_lba: u64,
    pub last_lba: u64,
    pub attrs: u64,
}

impl Entry {
    /// Serialize into a 128-byte entry slot; the name stays empty (no MBR side
    /// carries one — see convert.rs).
    pub fn write_into(&self, slot: &mut [u8]) {
        slot[..16].copy_from_slice(&self.ptype.0);
        slot[16..32].copy_from_slice(&self.id.0);
        slot[32..40].copy_from_slice(&self.first_lba.to_le_bytes());
        slot[40..48].copy_from_slice(&self.last_lba.to_le_bytes());
        slot[48..56].copy_from_slice(&self.attrs.to_le_bytes());
    }
}

/// Non-empty entries of a raw entry array.
pub fn parse_entries(raw: &[u8], h: &Header) -> Result<Vec<Entry>, String> {
    if (raw.len() as u64) < h.entries_bytes() {
        return Err("entry array truncated".into());
    }
    let raw = &raw[..h.entries_bytes() as usize];
    if crc32(raw) != h.entries_crc {
        return Err("GPT entry array CRC mismatch".into());
    }
    let mut out = Vec::new();
    for (i, e) in raw.chunks(h.entry_size as usize).enumerate() {
        let ptype = Guid(e[0..16].try_into().unwrap());
        if ptype.0 == [0; 16] {
            continue;
        }
        let (first_lba, last_lba) = (u64_at(e, 32), u64_at(e, 40));
        if last_lba < first_lba {
            return Err(format!("entry {i}: last LBA before first"));
        }
        out.push(Entry { index: i as u32, ptype, id: Guid(e[16..32].try_into().unwrap()), first_lba, last_lba, attrs: u64_at(e, 48) });
    }
    Ok(out)
}

/// The usable LBA range (first, last) of the GPT that `build_target` writes on a disk of
/// `total_lba` sectors.
pub fn target_usable(src: &Header, sector_size: u64, total_lba: u64) -> Result<(u64, u64), String> {
    let entry_sectors = src.entries_bytes().div_ceil(sector_size);
    // primary entries at LBA 2.., backup entries right before the backup header (last LBA),
    // and at least one usable sector in between
    let first_usable = src.first_usable.max(2 + entry_sectors);
    if total_lba < first_usable + entry_sectors + 2 {
        return Err("target disk too small for a GPT".into());
    }
    Ok((first_usable, total_lba - 2 - entry_sectors))
}

/// The entry array with each of `placed`'s LBAs written into its slot (all other bytes as they
/// are), and `h` with the CRC of that array. `raw` holds the whole array, as `parse_entries`
/// accepted it.
pub fn relocate(h: &Header, raw: &[u8], placed: &[Entry]) -> (Header, Vec<u8>) {
    let mut out = raw[..h.entries_bytes() as usize].to_vec();
    for e in placed {
        let slot = &mut out[(e.index as usize * h.entry_size as usize)..][..h.entry_size as usize];
        slot[32..40].copy_from_slice(&e.first_lba.to_le_bytes());
        slot[40..48].copy_from_slice(&e.last_lba.to_le_bytes());
    }
    (Header { entries_crc: crc32(&out), ..h.clone() }, out)
}

/// Everything to write on the target, as (byte offset, bytes) in write order: backup GPT
/// first, then primary, then the protective MBR last, so a half-written target never looks
/// like a valid disk.
pub fn build_target(src: &Header, raw_entries: &[u8], sector_size: u64, total_lba: u64) -> Result<Vec<(u64, Vec<u8>)>, String> {
    let ss = sector_size;
    let ebytes = src.entries_bytes();
    let entry_sectors = ebytes.div_ceil(ss);
    let (first_usable, last_usable) = target_usable(src, ss, total_lba)?;
    let last_lba = total_lba - 1;
    let backup_entries_lba = last_lba - entry_sectors;
    let entries = &raw_entries[..ebytes as usize];
    for e in parse_entries(entries, src)? {
        if e.first_lba < first_usable || e.last_lba > last_usable {
            return Err(format!(
                "partition {} (LBA {}..={}) does not fit the target's usable area {}..={}",
                e.index + 1,
                e.first_lba,
                e.last_lba,
                first_usable,
                last_usable
            ));
        }
    }
    let mut padded = entries.to_vec();
    padded.resize((entry_sectors * ss) as usize, 0);
    let primary = Header {
        my_lba: 1,
        alt_lba: last_lba,
        first_usable,
        last_usable,
        disk_guid: src.disk_guid,
        entries_lba: 2,
        num_entries: src.num_entries,
        entry_size: src.entry_size,
        entries_crc: crc32(entries),
    };
    let backup = Header { my_lba: last_lba, alt_lba: 1, entries_lba: backup_entries_lba, ..primary.clone() };
    Ok(vec![
        (backup_entries_lba * ss, padded.clone()),
        (last_lba * ss, backup.to_sector(ss as usize)),
        (2 * ss, padded),
        (ss, primary.to_sector(ss as usize)),
        (0, protective_mbr(ss as usize, total_lba)),
    ])
}

/// Compare all five writes at the planned offsets. Never follow offsets from
/// a potentially corrupt header to decide which sectors to verify.
pub fn verify_target(expected: &[(u64, Vec<u8>)], mut read: impl FnMut(u64, u64) -> Result<Vec<u8>, String>) -> Result<(), String> {
    for (off, bytes) in expected {
        if read(*off, bytes.len() as u64)? != *bytes {
            return Err(format!("target GPT read-back mismatch at byte {off}"));
        }
    }
    Ok(())
}

pub(crate) fn protective_mbr(sector_size: usize, total_lba: u64) -> Vec<u8> {
    let mut s = vec![0u8; sector_size];
    let p = &mut s[446..462];
    p[1..4].copy_from_slice(&[0x00, 0x02, 0x00]); // CHS of LBA 1
    p[4] = 0xEE;
    p[5..8].copy_from_slice(&[0xFF, 0xFF, 0xFF]);
    p[8..12].copy_from_slice(&1u32.to_le_bytes());
    p[12..16].copy_from_slice(&u32::try_from(total_lba - 1).unwrap_or(u32::MAX).to_le_bytes());
    s[510] = 0x55;
    s[511] = 0xAA;
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_gpt_region_must_match_before_clone_success() {
        for ss in [512, 4096] {
            let entries = vec![0; 128 * 128];
            let header = Header {
                my_lba: 1, alt_lba: 32767, first_usable: 34, last_usable: 32734,
                disk_guid: Guid([42; 16]), entries_lba: 2, num_entries: 128, entry_size: 128,
                entries_crc: crc32(&entries),
            };
            let writes = build_target(&header, &entries, ss, 32768).unwrap();
            assert_eq!(writes.len(), 5);
            let verify = |damage: Option<u64>| verify_target(&writes, |off, len| {
                let mut bytes = writes.iter().find(|r| r.0 == off).unwrap().1.clone();
                assert_eq!(len, bytes.len() as u64);
                if Some(off) == damage {
                    bytes[0] ^= 1;
                }
                Ok(bytes)
            });
            verify(None).unwrap();
            for (off, _) in &writes {
                assert!(verify(Some(*off)).is_err());
            }
        }
    }

    #[test]
    fn crc32_check_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
    }
}
