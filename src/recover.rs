//! `partmove recover`: find deleted partitions in the unallocated space of a GPT
//! disk and, under `--apply --pick`, recreate one's GPT entry (basic data type,
//! fresh unique GUID). Boot-sector detection and every validation check live
//! here, Win32-free — tests plant and corrupt boot sectors on an in-memory
//! disk. main.rs walks the free gaps, reads blocks, and does the GPT write
//! through the same `create_partition` path as `create`.

use crate::alloc::{Check, Status};
use crate::clone::{NtfsGeom, ReadAt};
use crate::engine::Layout;
use crate::partops;

/// The fast scan inspects only 1 MiB-aligned offsets (where partitions start).
pub const MIB: u64 = 1 << 20;

/// The filesystem a boot sector claims.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fs {
    Ntfs,
    Fat32,
    Exfat,
}

impl Fs {
    pub fn name(self) -> &'static str {
        match self {
            Fs::Ntfs => "ntfs",
            Fs::Fat32 => "fat32",
            Fs::Exfat => "exfat",
        }
    }
}

/// How much of a candidate was verified: every check the filesystem offers
/// passed (High), or the boot sector parses but deeper structures are missing
/// or unverifiable (Low).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Confidence {
    Low,
    High,
}

/// One deleted-volume candidate, as `--pick` numbers them.
#[derive(Clone, Debug)]
pub struct Candidate {
    /// byte offset of the partition to restore
    pub start: u64,
    /// its byte length (the volume extent; NTFS includes the backup sector)
    pub length: u64,
    pub fs: Fs,
    /// filesystem label when readable
    pub label: Option<String>,
    /// found through a backup boot sector — the primary did not validate at
    /// this offset (for NTFS, usually: overwritten, or never found)
    pub via_backup: bool,
    /// the deeper checks that passed ("backup boot sector", "$MFT", ...)
    pub notes: Vec<String>,
    pub confidence: Confidence,
}

/// Sector offsets to inspect inside a free range [start, start+len). The fast
/// pass checks only 1 MiB boundaries (where new partitions start); `--deep`
/// checks every sector — slow on big disks, but it also finds volumes that were
/// not MiB-aligned and backup boot sectors, which never are.
pub fn scan_positions(start: u64, len: u64, ss: u64, deep: bool) -> Vec<u64> {
    if deep {
        return (0..len / ss).map(|i| start + i * ss).collect();
    }
    let end = start + len;
    let first = start.div_ceil(MIB) * MIB;
    (0..end.saturating_sub(first).div_ceil(MIB))
        .map(|i| first + i * MIB)
        .take_while(|&o| o < end)
        .collect()
}

/// Cheap signature test on one sector (>= 512 bytes). The expensive checks
/// happen in `inspect`, and only on hits.
pub fn looks_like(b: &[u8]) -> Option<Fs> {
    if b.len() < 512 || b[510..512] != [0x55, 0xAA] {
        return None;
    }
    match &b[3..11] {
        b"NTFS    " => Some(Fs::Ntfs),
        b"EXFAT   " => Some(Fs::Exfat),
        _ => {
            // FAT32's signature sits in the boot-sector extension at 0x52
            if &b[0x52..0x5A] == b"FAT32   " {
                Some(Fs::Fat32)
            } else {
                None
            }
        }
    }
}

/// `n` bytes at `off`, or None when out of range or unreadable.
fn read<D: ReadAt + ?Sized>(d: &D, off: u64, n: usize, limit: u64) -> Option<Vec<u8>> {
    if off.checked_add(n as u64)? > limit {
        return None;
    }
    let mut b = vec![0u8; n];
    d.read_at(off, &mut b).ok().map(|_| b)
}

/// Validate a `looks_like` hit at byte offset `off` and describe the partition
/// it could recreate. `limit` is the disk's byte length — a read never goes
/// past it. Everything past the boot sector goes into `notes`; missing pieces
/// lower confidence instead of discarding the find.
pub fn inspect<D: ReadAt>(d: &D, ss: u64, off: u64, limit: u64) -> Option<Candidate> {
    let boot = read(d, off, ss.max(512) as usize, limit)?;
    match looks_like(&boot)? {
        Fs::Ntfs => inspect_ntfs(d, &boot, off, limit),
        Fs::Fat32 => inspect_fat32(d, &boot, off, limit),
        Fs::Exfat => inspect_exfat(d, &boot, off, limit),
    }
}

/// "FILE" at a record's start (MFT record signature; 4 bytes suffice — fixup
/// never touches the signature itself).
fn file_sig<D: ReadAt + ?Sized>(d: &D, at: u64, limit: u64) -> bool {
    read(d, at, 4, limit).map(|b| b == b"FILE").unwrap_or(false)
}

/// The $VOLUME_NAME attribute of an MFT record ($Volume = record 3), after the
/// update-sequence fixup — a record whose sector tails do not match its
/// sequence number is torn or not a record at all, and yields None.
fn volume_name(rec: &mut [u8]) -> Option<String> {
    if rec.len() < 0x30 || &rec[..4] != b"FILE" {
        return None;
    }
    let usa = u16::from_le_bytes(rec[4..6].try_into().unwrap()) as usize;
    let n = u16::from_le_bytes(rec[6..8].try_into().unwrap()) as usize;
    if n == 0 || usa + 2 * n > rec.len() {
        return None;
    }
    let usn = rec[usa..usa + 2].to_vec();
    let usa_words: Vec<u8> = rec[usa + 2..usa + 2 * n].to_vec();
    for i in 1..n {
        let tail = i * 512 - 2;
        if tail + 2 > rec.len() || rec[tail..tail + 2] != usn {
            return None;
        }
        rec[tail..tail + 2].copy_from_slice(&usa_words[2 * (i - 1)..2 * i]);
    }
    let mut at = u16::from_le_bytes(rec[0x14..0x16].try_into().unwrap()) as usize;
    loop {
        if at + 0x18 > rec.len() {
            return None;
        }
        let ty = u32::from_le_bytes(rec[at..at + 4].try_into().unwrap());
        if ty == 0xFFFF_FFFF {
            return None;
        }
        let len = u32::from_le_bytes(rec[at + 4..at + 8].try_into().unwrap()) as usize;
        if len < 0x18 || at.checked_add(len)? > rec.len() {
            return None;
        }
        // $VOLUME_NAME: a resident attribute whose value is the UTF-16 name
        if ty == 0x60 && rec[at + 8] == 0 {
            let vlen = u32::from_le_bytes(rec[at + 0x10..at + 0x14].try_into().unwrap()) as usize;
            let voff = u16::from_le_bytes(rec[at + 0x14..at + 0x16].try_into().unwrap()) as usize;
            let v = rec.get(at + voff..at + voff + vlen)?;
            let name: Vec<u16> = v.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            return Some(String::from_utf16_lossy(&name).trim_end().to_string());
        }
        at += len;
    }
}

/// NTFS record size from the encoding at 0x40: positive values multiply the
/// cluster size, negative ones are 1 << -v.
fn ntfs_rec_len(boot: &[u8], cluster_size: u64) -> Option<u64> {
    match boot[0x40] as i8 {
        0 => None,
        v if v > 0 => cluster_size.checked_mul(v as u64),
        v => 1u64.checked_shl(v.unsigned_abs() as u32),
    }
}

/// One interpretation's evidence: the *other* boot copy, the $MFT/$MFTMirr
/// record signatures and the $Volume label. `start` is where the volume's
/// primary sits; `other` is where its second copy must be (the last-sector
/// backup for a primary find, the primary itself for a backup find — a backup
/// find cannot prove itself, only the primary can).
/// Returns the candidate plus a count of structural checks passed (the label
/// is informational and does not count).
#[allow(clippy::too_many_arguments)]
fn ntfs_evidence<D: ReadAt>(
    d: &D,
    g: &NtfsGeom,
    start: u64,
    len: u64,
    boot: &[u8],
    other: u64,
    limit: u64,
    via_backup: bool,
) -> (Candidate, u8) {
    let mut notes = Vec::new();
    let mut passed = 0u8;
    if read(d, other, 512, limit)
        .and_then(|b| NtfsGeom::parse(&b))
        .map(|o| o == *g)
        .unwrap_or(false)
    {
        passed += 1;
        notes.push(if via_backup { "primary boot sector" } else { "backup boot sector" }.to_string());
    }
    let mft_lcn = u64::from_le_bytes(boot[0x30..0x38].try_into().unwrap());
    let mirr_lcn = u64::from_le_bytes(boot[0x38..0x40].try_into().unwrap());
    let rec_len = ntfs_rec_len(boot, g.cluster_size);
    let rec_at = |lcn: u64, rec: u64| -> Option<u64> {
        start
            .checked_add(lcn.checked_mul(g.cluster_size)?)?
            .checked_add(rec.checked_mul(rec_len?)?)
    };
    if let Some(at) = rec_at(mft_lcn, 0)
        && file_sig(d, at, limit)
    {
        passed += 1;
        notes.push("$MFT".to_string());
    }
    if let Some(at) = rec_at(mirr_lcn, 0)
        && file_sig(d, at, limit)
    {
        passed += 1;
        notes.push("$MFTMirr".to_string());
    }
    // $Volume = MFT record 3: records are consecutive inside $MFT's first run
    let label = rec_at(mft_lcn, 3)
        .and_then(|at| read(d, at, rec_len.unwrap_or(0) as usize, limit))
        .and_then(|mut r| volume_name(&mut r));
    let confidence = if passed == 3 { Confidence::High } else { Confidence::Low };
    (Candidate { start, length: len, fs: Fs::Ntfs, label, via_backup, notes, confidence }, passed)
}

/// NTFS: the sector at `off` parsed. It can be the primary boot sector of a
/// volume starting here (interpretation A), or the backup of a volume ending
/// one sector later whose primary is gone (interpretation B). B is tried only
/// when A's own backup check fails, and only wins when it proves more — the
/// $MFT sits at a fixed offset from the real start, so a hit through the
/// backup is told from a truncated primary by where records land.
fn inspect_ntfs<D: ReadAt>(d: &D, boot: &[u8], off: u64, limit: u64) -> Option<Candidate> {
    let g = NtfsGeom::parse(boot)?;
    // a zero sector count makes the "backup" offset land on the sector itself
    if g.total_sectors == 0 {
        return None;
    }
    // the volume is total_sectors of data plus its backup sector: that sum is
    // the partition extent to restore
    let len = g.total_sectors.checked_add(1)?.checked_mul(g.bytes_per_sector)?;
    let tsb = g.total_sectors.checked_mul(g.bytes_per_sector)?;
    let (a, ap) = ntfs_evidence(d, &g, off, len, boot, off.saturating_add(tsb), limit, false);
    let picked = if a.confidence == Confidence::High {
        a
    } else {
        match off.checked_sub(tsb).map(|s| ntfs_evidence(d, &g, s, len, boot, s, limit, true)) {
            Some((b, bp)) if bp > ap => b,
            _ => a,
        }
    };
    Some(picked)
}

/// The FAT32 BPB fields the validation needs (all inside the first sector).
#[derive(PartialEq, Eq)]
struct Fat32Geom {
    bps: u64,
    fats: u8,
    totsec32: u64,
    fatsz32: u64,
}

fn fat32_geom(b: &[u8]) -> Option<Fat32Geom> {
    if b.len() < 512 || &b[0x52..0x5A] != b"FAT32   " || b[510..512] != [0x55, 0xAA] {
        return None;
    }
    let bps = u16::from_le_bytes(b[0x0B..0x0D].try_into().unwrap()) as u64;
    if !bps.is_power_of_two() || !(512..=4096).contains(&bps) {
        return None;
    }
    // sectors per cluster is a power of two, the reserved count is 32+
    if b[0x0D] == 0 || !(b[0x0D] as u64).is_power_of_two() {
        return None;
    }
    if u16::from_le_bytes(b[0x0E..0x10].try_into().unwrap()) == 0 || b[0x10] == 0 {
        return None;
    }
    // FAT32 keeps no root-entry count, no fatsz16 and no totsec16
    if b[0x11..0x13] != [0, 0] || b[0x13..0x15] != [0, 0] || b[0x16..0x18] != [0, 0] {
        return None;
    }
    if !matches!(b[0x15], 0xF0 | 0xF8..=0xFF) {
        return None;
    }
    let g = Fat32Geom {
        bps,
        fats: b[0x10],
        totsec32: u32::from_le_bytes(b[0x20..0x24].try_into().unwrap()) as u64,
        fatsz32: u32::from_le_bytes(b[0x24..0x28].try_into().unwrap()) as u64,
    };
    (g.totsec32 > 0 && g.fatsz32 > 0).then_some(g)
}

/// The 11-byte ASCII volume label at 0x47 ("NO NAME" or blank means none).
fn fat32_label(boot: &[u8]) -> Option<String> {
    let s = String::from_utf8_lossy(&boot[0x47..0x52]).trim_end().to_string();
    (!s.is_empty() && s != "NO NAME").then_some(s)
}

fn inspect_fat32<D: ReadAt>(d: &D, boot: &[u8], off: u64, limit: u64) -> Option<Candidate> {
    let g = fat32_geom(boot)?;
    let len = g.totsec32.checked_mul(g.bps)?;
    let mut notes = Vec::new();
    // interpretation A: primary at `off`, the backup copy at sector 6 of the volume
    let backup_ok = off
        .checked_add(6 * g.bps)
        .and_then(|at| read(d, at, 512, limit))
        .and_then(|b| fat32_geom(&b))
        .map(|o| o == g)
        .unwrap_or(false);
    if backup_ok {
        notes.push("backup boot sector".to_string());
        return Some(Candidate {
            start: off,
            length: len,
            fs: Fs::Fat32,
            label: fat32_label(boot),
            via_backup: false,
            notes,
            confidence: Confidence::High,
        });
    }
    // interpretation B: `off` is the backup of a volume starting at off-6*bps.
    // Only a parsing primary proves that — with the primary gone the two
    // readings cannot be told apart, and A stays as the Low find.
    if let Some(start) = off.checked_sub(6 * g.bps)
        && read(d, start, 512, limit)
            .and_then(|b| fat32_geom(&b))
            .map(|o| o == g)
            .unwrap_or(false)
    {
        return Some(Candidate {
            start,
            length: len,
            fs: Fs::Fat32,
            label: fat32_label(boot),
            via_backup: true,
            notes: vec!["primary boot sector".to_string()],
            confidence: Confidence::High,
        });
    }
    Some(Candidate {
        start: off,
        length: len,
        fs: Fs::Fat32,
        label: fat32_label(boot),
        via_backup: false,
        notes,
        confidence: Confidence::Low,
    })
}

/// The exFAT boot-sector fields the validation needs.
#[derive(PartialEq, Eq)]
struct ExfatGeom {
    /// log2 bytes per sector, log2 sectors per cluster
    bps_shift: u8,
    spc_shift: u8,
    volume_len: u64,
    fat_off: u64,
    fat_len: u64,
    fats: u8,
    heap_off: u64,
    cluster_count: u64,
    root_cluster: u64,
}

impl ExfatGeom {
    fn bps(&self) -> u64 {
        1u64 << self.bps_shift
    }
    fn cluster_size(&self) -> u64 {
        self.bps() << self.spc_shift
    }
}

fn exfat_geom(b: &[u8]) -> Option<ExfatGeom> {
    if b.len() < 512 || &b[3..11] != b"EXFAT   " || b[510..512] != [0x55, 0xAA] {
        return None;
    }
    // MustBeZero: the 53 bytes after the OEM name — a solid exFAT discriminator
    // (a FAT12/16 BPB lives exactly there)
    if b[0x0B..0x40].iter().any(|x| *x != 0) {
        return None;
    }
    let g = ExfatGeom {
        volume_len: u64::from_le_bytes(b[0x48..0x50].try_into().unwrap()),
        fat_off: u32::from_le_bytes(b[0x50..0x54].try_into().unwrap()) as u64,
        fat_len: u32::from_le_bytes(b[0x54..0x58].try_into().unwrap()) as u64,
        heap_off: u32::from_le_bytes(b[0x58..0x5C].try_into().unwrap()) as u64,
        cluster_count: u32::from_le_bytes(b[0x5C..0x60].try_into().unwrap()) as u64,
        root_cluster: u32::from_le_bytes(b[0x60..0x64].try_into().unwrap()) as u64,
        bps_shift: b[0x6C],
        spc_shift: b[0x6D],
        fats: b[0x6E],
    };
    // spec: 512..4 KiB sectors, clusters at most 32 MiB, FAT after the 24-sector
    // boot regions, the heap after the FATs, the root dir inside the heap
    if !(9..=12).contains(&g.bps_shift) || u32::from(g.bps_shift) + u32::from(g.spc_shift) > 25 {
        return None;
    }
    if g.volume_len == 0
        || g.fat_len == 0
        || g.cluster_count == 0
        || g.fat_off < 24
        || !matches!(g.fats, 1 | 2)
        || g.heap_off < g.fat_off + g.fat_len * g.fats as u64
        || g.root_cluster < 2
        || g.root_cluster >= g.cluster_count + 2
    {
        return None;
    }
    Some(g)
}

/// The exFAT boot-region checksum: rotate-right-1 then add, over sectors 0..10
/// (skipping VolumeFlags and PercentInUse, bytes 106/107/112 of the region);
/// the sector at index 11 stores the sum repeated every 4 bytes. It validates
/// a primary or a backup boot region alike — both are copies of the same 12.
fn exfat_checksum_ok(region: &[u8], bps: usize) -> bool {
    if region.len() < 12 * bps {
        return false;
    }
    let mut sum = 0u32;
    for (i, &b) in region[..11 * bps].iter().enumerate() {
        if matches!(i, 106 | 107 | 112) {
            continue;
        }
        sum = sum.rotate_right(1).wrapping_add(b as u32);
    }
    region[11 * bps..12 * bps]
        .chunks_exact(4)
        .all(|c| u32::from_le_bytes(c.try_into().unwrap()) == sum)
}

/// The volume-label entry (type 0x83) in the exFAT root directory's first
/// cluster; a label entry holds up to 11 UTF-16 chars.
fn exfat_label<D: ReadAt>(d: &D, g: &ExfatGeom, start: u64, limit: u64) -> Option<String> {
    let at = start
        .checked_add(g.heap_off.checked_mul(g.bps())?)?
        .checked_add((g.root_cluster - 2).checked_mul(g.cluster_size())?)?;
    let dir = read(d, at, g.cluster_size().min(1 << 20) as usize, limit)?;
    for e in dir.chunks_exact(32) {
        match e[0] {
            0x00 => break,
            0x83 => {
                let n = (e[1] as usize).min(11);
                let name: Vec<u16> = e[2..2 + 2 * n].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                return Some(String::from_utf16_lossy(&name).trim_end().to_string()).filter(|s| !s.is_empty());
            }
            _ => {}
        }
    }
    None
}

fn inspect_exfat<D: ReadAt>(d: &D, boot: &[u8], off: u64, limit: u64) -> Option<Candidate> {
    let g = exfat_geom(boot)?;
    let bps = g.bps();
    let len = g.volume_len.checked_mul(bps)?;
    let mut notes = Vec::new();
    // the region at `off` must check out whichever copy it is
    let cksum = read(d, off, 12 * bps as usize, limit)
        .map(|r| exfat_checksum_ok(&r, bps as usize))
        .unwrap_or(false);
    if cksum {
        notes.push("boot checksum".to_string());
    }
    // interpretation A: primary at `off`, the backup region 12 sectors in
    let backup_ok = off
        .checked_add(12 * bps)
        .and_then(|at| read(d, at, 512, limit))
        .and_then(|b| exfat_geom(&b))
        .map(|o| o == g)
        .unwrap_or(false);
    if backup_ok {
        notes.push("backup boot sector".to_string());
        let all = cksum && backup_ok;
        return Some(Candidate {
            start: off,
            length: len,
            fs: Fs::Exfat,
            label: exfat_label(d, &g, off, limit),
            via_backup: false,
            notes,
            confidence: if all { Confidence::High } else { Confidence::Low },
        });
    }
    // interpretation B: `off` leads the backup region of a volume starting at
    // off-12*bps — proven only when that primary parses (like FAT32).
    if let Some(start) = off.checked_sub(12 * bps)
        && read(d, start, 512, limit)
            .and_then(|b| exfat_geom(&b))
            .map(|o| o == g)
            .unwrap_or(false)
    {
        notes.push("primary boot sector".to_string());
        return Some(Candidate {
            start,
            length: len,
            fs: Fs::Exfat,
            label: exfat_label(d, &g, start, limit),
            via_backup: true,
            notes,
            confidence: if cksum { Confidence::High } else { Confidence::Low },
        });
    }
    Some(Candidate {
        start: off,
        length: len,
        fs: Fs::Exfat,
        label: exfat_label(d, &g, off, limit),
        via_backup: false,
        notes,
        confidence: Confidence::Low,
    })
}

/// Merge the raw hit list, sorted by candidate start: exact (start, length)
/// duplicates keep the first scan hit, and a candidate whose start falls inside
/// a kept High-confidence candidate's range is a false positive inside a found
/// volume's data (a Low one cannot absorb it — its range is unverified).
pub fn dedup(cands: Vec<Candidate>) -> Vec<Candidate> {
    let mut sorted = cands;
    sorted.sort_by_key(|c| c.start);
    let mut keep: Vec<Candidate> = Vec::new();
    'next: for c in sorted {
        for k in &keep {
            if c.start == k.start && c.length == k.length {
                continue 'next;
            }
            if k.confidence == Confidence::High && c.start > k.start && c.start < k.start + k.length {
                continue 'next;
            }
        }
        keep.push(c);
    }
    keep
}

/// What `recover --apply --pick` must satisfy: the range inside the usable
/// area, sector aligned, overlapping no existing partition, with a free GPT
/// slot to write it into.
pub fn restore_checks(l: &Layout, ss: u64, c: &Candidate) -> Vec<Check> {
    let mut v = Vec::new();
    match c.start.checked_add(c.length) {
        Some(end) if !c.start.is_multiple_of(ss) || !c.length.is_multiple_of(ss) => {
            v.push(Check::new(
                "fit",
                Status::Fail,
                crate::lang::t("位置", "Position"),
                format!("candidate {}..{} is not {ss}-byte aligned", c.start, end),
            ));
        }
        Some(end) if c.start < l.usable_start || end > l.usable_end => {
            v.push(Check::new(
                "fit",
                Status::Fail,
                crate::lang::t("位置", "Position"),
                format!("candidate {}..{} is outside the usable area {}..{}", c.start, end, l.usable_start, l.usable_end),
            ));
        }
        Some(end) => {
            if let Some(q) = l.parts.iter().find(|q| c.start < q.start + q.length && q.start < end) {
                v.push(Check::new(
                    "overlap",
                    Status::Fail,
                    crate::lang::t("重なり", "Overlap"),
                    format!("overlaps partition #{} ({}..{})", q.number, q.start, q.start + q.length),
                ));
            }
        }
        None => {
            v.push(Check::new("fit", Status::Fail, crate::lang::t("位置", "Position"), "candidate start + length overflows"));
        }
    }
    if partops::first_free_slot(&l.parts).is_none() {
        v.push(Check::new(
            "slot",
            Status::Fail,
            crate::lang::t("GPT スロット", "GPT slot"),
            format!("all {} partition entries are in use", partops::MAX_SLOTS),
        ));
    }
    v
}
