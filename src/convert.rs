//! `partmove convert <disk#> --to gpt|mbr`: switch a data disk's partition-table
//! style without touching partition contents (issue #16). Data disks only — the
//! disk holding the running Windows is refused in main.rs before this module is
//! even planned, and MBR disks carrying an active/boot partition are refused by
//! a plan check. Converting the running system disk (mbr2gpt.exe, delegated) is
//! the separate `sysconvert` module + the `--allow-system-disk` route.
//!
//! ## Crash safety (the core requirement; do not regress)
//!
//! Windows decides a disk's style from LBA 0 alone: a partition entry of type
//! 0xEE means "read the GPT", anything else means "read the MBR entries".
//! Conversion keeps the disk valid as one of the two formats at every instant,
//! including a crash between any two writes:
//!
//! - **MBR -> GPT**: while LBA 0 is still the old MBR the disk is a valid MBR
//!   disk, so every GPT structure is written first — the backup GPT at the end
//!   of the disk, then the primary GPT at LBA 1.. — and only then is LBA 0
//!   rewritten to the protective MBR. That last write is a single sector and
//!   lands atomically: after it the disk is a valid GPT. A crash at any earlier
//!   write leaves a valid MBR disk whose not-yet-referenced GPT bytes are inert;
//!   a crash after it leaves a complete GPT.
//! - **GPT -> MBR**: the mirror image. The new MBR goes to LBA 0 first — one
//!   sector, switching the disk from valid GPT to valid MBR atomically — and
//!   only then are the primary and backup GPTs zeroed. A crash during the wipe
//!   leaves a valid MBR disk with inert GPT remnants.
//!
//! The protocol assumes a single-sector write is atomic — the same assumption
//! the move engine's torn-write model makes — while a multi-sector write may
//! tear between sectors. That is why the commit point is never part of a
//! multi-sector write, and why every EBR sector must sit inside the GPT's
//! usable range: an EBR inside LBA 1.. would be destroyed by the primary-GPT
//! write while LBA 0 still reads the disk as MBR, breaking the chain.
//!
//! There is no journal: the disk itself is the record. Re-running
//! `partmove convert` re-derives the plan from what is on disk and finishes a
//! crashed conversion — for `-> mbr` that includes the GPT wipe, which the plan
//! emits unconditionally whenever the disk already reads as MBR.

use crate::alloc::{Check, Status};
use crate::bitlocker;
use crate::engine::SIMULATED_CRASH;
use crate::gpt::{self, Header};
use crate::guid::{self, Guid};
use crate::support;
use std::fmt::Write as _;

/// `convert --to`: the partition-table style to write.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Target {
    Gpt,
    Mbr,
}

impl Target {
    pub fn name(self) -> &'static str {
        match self {
            Target::Gpt => "gpt",
            Target::Mbr => "mbr",
        }
    }
    pub fn parse(s: &str) -> Option<Target> {
        match s {
            "gpt" => Some(Target::Gpt),
            "mbr" => Some(Target::Mbr),
            _ => None,
        }
    }
}

/// Sector-level access to the disk being converted — the only IO the pure core
/// needs (win::Disk implements it; the tests drive an in-memory disk).
pub trait Sectors {
    fn sector_size(&self) -> u64;
    fn total_lba(&self) -> u64;
    /// read `buf` (sector-aligned, a multiple of the sector size) at `lba`
    fn read_at(&self, lba: u64, buf: &mut [u8]) -> Result<(), String>;
    /// write `buf` (sector-aligned, a multiple of the sector size) at `lba`
    fn write_at(&self, lba: u64, buf: &[u8]) -> Result<(), String>;
    fn sector(&self, lba: u64) -> Result<Vec<u8>, String> {
        let mut b = vec![0; self.sector_size() as usize];
        self.read_at(lba, &mut b)?;
        Ok(b)
    }
}

fn u32_at(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(b[off..off + 4].try_into().unwrap())
}

/// The GPT usable range `[first, last]` (inclusive LBAs): LBA 0..first-1 holds
/// the protective MBR + primary header + entries (2 + entry_sectors sectors),
/// the last 1 + entry_sectors sectors hold the backup GPT. 512 B -> [34, t-34],
/// 4Kn -> [6, t-6]. None when the disk cannot even hold the two tables.
pub fn usable(ss: u64, total: u64) -> Option<(u64, u64)> {
    let es = (128 * 128) / ss; // the entries array is always 16 KiB
    if total < 2 * (2 + es) {
        return None;
    }
    Some((2 + es, total - 2 - es))
}

fn sectors_of_entries(ss: u64) -> u64 {
    (128 * 128) / ss
}

/// A partition as the conversion plan knows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    /// the Windows partition number (offset order); the host replaces it with
    /// the real `PartitionNumber` from the drive layout
    pub number: u32,
    pub start_lba: u64,
    pub len_lba: u64,
    /// the MBR type byte — the source type for `-> gpt`, the planned one for `-> mbr`
    pub mbr_type: u8,
    /// the GPT type GUID — the planned one for `-> gpt`, the source for `-> mbr`
    pub gpt_type: Guid,
    /// inside an extended partition (an EBR chain entry, MBR source only)
    pub logical: bool,
    /// the MBR 0x80 boot flag (MBR source only)
    pub boot: bool,
    /// which of the four LBA-0 slots holds the entry (primaries, MBR source only)
    pub slot: Option<usize>,
    /// the EBR's LBA holding the entry (logicals, MBR source only)
    pub ebr: Option<u64>,
}

impl Part {
    pub fn end_lba(&self) -> u64 {
        self.start_lba + self.len_lba // exclusive
    }
}

/// One of the four LBA-0 slots as parsed (the extended container included —
/// it is a primary-slot entry even though it is not a usable partition).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MbrSlot {
    pub ptype: u8,
    pub boot: bool,
}

/// The parsed MBR side of a disk.
#[derive(Debug)]
pub struct MbrTable {
    /// LBA 0 offset 440 — Windows keys MBR volumes by signature + offset
    pub signature: u32,
    /// the four LBA-0 slots; None when the slot's type byte is 0
    pub slots: [Option<MbrSlot>; 4],
    /// primaries and logicals, in disk-offset order
    pub parts: Vec<Part>,
    /// every EBR sector of the logical chain — live MBR metadata the GPT writes
    /// must never overwrite before the LBA 0 commit
    pub ebr_lbas: Vec<u64>,
    /// the extended container (start, len), if the MBR has one — needed so the
    /// `already`-MBR wipe never zeros sectors a container's EBRs or gaps use
    pub extended: Option<(u64, u64)>,
}

impl MbrTable {
    /// The parsed partition covering a byte range Windows reported. Windows'
    /// PartitionNumber follows slot order, not this table's offset order.
    pub fn part_at(&self, start: u64, length: u64, ss: u64) -> Option<&Part> {
        self.parts
            .iter()
            .find(|p| p.start_lba.checked_mul(ss) == Some(start) && p.len_lba.checked_mul(ss) == Some(length))
    }
}

/// The parsed GPT side of a disk.
#[derive(Debug)]
pub struct GptTable {
    pub disk_guid: Guid,
    pub parts: Vec<gpt::Entry>,
}

/// What the disk's partition table reads as right now.
#[derive(Debug)]
pub enum Table {
    Mbr(MbrTable),
    Gpt(GptTable),
    /// nothing Windows would read (no 0x55AA signature)
    Foreign(&'static str),
}

/// one 16-byte MBR/EBR partition-table entry
struct RawEntry {
    boot_flag: u8,
    ptype: u8,
    lba: u64,
    count: u64,
}

fn raw_entry(s: &[u8], off: usize) -> RawEntry {
    RawEntry {
        boot_flag: s[off],
        ptype: s[off + 4],
        lba: u32_at(s, off + 8) as u64,
        count: u32_at(s, off + 12) as u64,
    }
}

fn overlaps(parts: &[Part]) -> Result<(), String> {
    let mut sorted: Vec<&Part> = parts.iter().collect();
    sorted.sort_by_key(|p| p.start_lba);
    for w in sorted.windows(2) {
        if w[0].end_lba() > w[1].start_lba {
            return Err(format!(
                "partitions at sectors {} and {} overlap",
                w[0].start_lba, w[1].start_lba
            ));
        }
    }
    Ok(())
}

/// Parse the four MBR slots and walk the EBR chain. Primaries and logicals come
/// back offset-sorted; the extended container itself is dropped.
fn parse_mbr(d: &dyn Sectors, s0: &[u8]) -> Result<MbrTable, String> {
    let total = d.total_lba();
    let mut parts = Vec::new();
    let mut ext: Option<(u64, u64)> = None;
    let mut slots = [None; 4];
    for (i, slot) in slots.iter_mut().enumerate() {
        let e = raw_entry(s0, 446 + 16 * i);
        if e.ptype == 0 {
            continue; // an unused slot's other bytes are ignored, like Windows
        }
        if e.boot_flag != 0 && e.boot_flag != 0x80 {
            return Err(format!("partition entry {} has a bad boot flag 0x{:02x}", i + 1, e.boot_flag));
        }
        if e.lba == 0 || e.count == 0 || e.lba + e.count > total {
            return Err(format!("partition entry {} (type 0x{:02x}) is outside the disk", i + 1, e.ptype));
        }
        *slot = Some(MbrSlot { ptype: e.ptype, boot: e.boot_flag == 0x80 });
        if matches!(e.ptype, 0x05 | 0x0F) {
            if ext.is_some() {
                return Err("more than one extended partition".into());
            }
            ext = Some((e.lba, e.count));
        } else {
            parts.push(Part {
                number: 0,
                start_lba: e.lba,
                len_lba: e.count,
                mbr_type: e.ptype,
                gpt_type: Guid([0; 16]),
                logical: false,
                boot: e.boot_flag == 0x80,
                slot: Some(i),
                ebr: None,
            });
        }
    }
    overlaps(&parts)?;

    let mut ebr_lbas = Vec::new();
    if let Some((ext_start, ext_len)) = ext {
        let ext_end = ext_start + ext_len;
        // the container itself must not overlap a primary (overlaps() only sees
        // the partitions — the container is kept out of `parts` on purpose)
        for p in &parts {
            if p.start_lba < ext_end && ext_start < p.end_lba() {
                return Err(format!("the extended partition overlaps the partition at sector {}", p.start_lba));
            }
        }
        // the chain: each EBR's first entry describes a logical partition
        // (offset relative to the EBR's own LBA), the second links to the next
        // EBR (offset relative to the container start)
        let mut cur = ext_start;
        for _ in 0..1_000_000 {
            if cur >= ext_end {
                return Err("an EBR points outside the extended partition".into());
            }
            let ebr = d.sector(cur)?;
            if ebr[510] != 0x55 || ebr[511] != 0xAA {
                return Err(format!("broken extended-partition chain at sector {cur}"));
            }
            let e0 = raw_entry(&ebr, 446);
            let e1 = raw_entry(&ebr, 462);
            for slot in [2usize, 3] {
                let e = raw_entry(&ebr, 446 + 16 * slot);
                if e.ptype != 0 || e.lba != 0 || e.count != 0 {
                    return Err(format!("malformed EBR at sector {cur}: slot {} is not empty", slot + 1));
                }
            }
            if e0.boot_flag != 0 && e0.boot_flag != 0x80 {
                return Err(format!("logical partition at sector {cur} has a bad boot flag"));
            }
            ebr_lbas.push(cur);
            if e0.ptype != 0 {
                let start = cur + e0.lba;
                if e0.lba == 0 || e0.count == 0 || start + e0.count > ext_end {
                    return Err(format!("logical partition at sector {cur} is outside the extended partition"));
                }
                parts.push(Part {
                    number: 0,
                    start_lba: start,
                    len_lba: e0.count,
                    mbr_type: e0.ptype,
                    gpt_type: Guid([0; 16]),
                    logical: true,
                    boot: e0.boot_flag == 0x80,
                    slot: None,
                    ebr: Some(cur),
                });
            }
            if e1.ptype == 0 {
                break;
            }
            if !matches!(e1.ptype, 0x05 | 0x0F) || e1.lba == 0 {
                return Err(format!("malformed EBR link at sector {cur}"));
            }
            let next = ext_start + e1.lba;
            if next <= cur {
                return Err("the extended-partition chain loops".into());
            }
            cur = next;
        }
        overlaps(&parts)?;
    }
    parts.sort_by_key(|p| p.start_lba);
    for (i, p) in parts.iter_mut().enumerate() {
        p.number = i as u32 + 1;
    }
    Ok(MbrTable { signature: u32_at(s0, 440), slots, parts, ebr_lbas, extended: ext })
}

/// Read a GPT — primary first, then the backup (Windows recovers from the
/// backup the same way). Fails only when neither parses.
fn read_gpt(d: &dyn Sectors) -> Result<(Guid, Vec<gpt::Entry>), String> {
    for lba in [1u64, d.total_lba() - 1] {
        let Ok(sec) = d.sector(lba) else { continue };
        let Ok(h) = Header::parse(&sec) else { continue };
        let mut raw = vec![0u8; h.num_entries as usize * h.entry_size as usize];
        // a torn or bogus primary (bad entries_lba, unreadable array, CRC
        // mismatch) falls through to the backup, like Windows' own repair
        let Ok(()) = d.read_at(h.entries_lba, &mut raw) else { continue };
        if let Ok(parts) = gpt::parse_entries(&raw, &h) {
            return Ok((h.disk_guid, parts));
        }
    }
    Err("the disk claims GPT (0xEE in LBA 0) but neither GPT header parses".into())
}

/// Read LBA 0 (+ the EBR chain or the GPT) and classify the disk.
pub fn inspect(d: &dyn Sectors) -> Result<Table, String> {
    let s0 = d.sector(0)?;
    if s0.len() < 512 {
        return Err("the disk's sector is smaller than 512 bytes".into());
    }
    if s0[510] != 0x55 || s0[511] != 0xAA {
        return Ok(Table::Foreign("no partition table (missing the 0x55AA signature)"));
    }
    if raw_entry(&s0, 446).ptype == 0xEE {
        let (disk_guid, parts) = read_gpt(d)?;
        return Ok(Table::Gpt(GptTable { disk_guid, parts }));
    }
    Ok(Table::Mbr(parse_mbr(d, &s0)?))
}

/// --- MBR attribute edits (issue #87) ----------------------------------------
///
/// `set-type` rewrites one entry's type byte; `set-attr --active` rewrites the
/// MBR slots' boot flags (one primary on, every other primary off — BIOS boots
/// at most one). Both are single-sector writes that keep every other byte of
/// the table — signature, positions, lengths and the EBR links — so the write
/// is checked by patching a copy of the sector as read, comparing the read-back
/// byte-for-byte, and re-parsing the table for `same_geometry`.
///
/// Where a partition's table entry sits: (sector LBA, offset of the 16-byte
/// entry inside the sector). A primary lives in LBA 0 (its `slot`); a
/// logical's entry is slot 0 of its EBR.
pub fn entry_loc(p: &Part) -> Result<(u64, usize), String> {
    if p.logical {
        let ebr = p.ebr.ok_or("internal: a logical partition without an EBR")?;
        Ok((ebr, 446))
    } else {
        let slot = p.slot.ok_or("internal: a primary without an MBR slot")?;
        Ok((0, 446 + 16 * slot))
    }
}

/// The MBR types that head a logical-partition chain rather than holding data.
/// (0x85 is the Linux flavour; parse_mbr reads it as a plain entry, but no
/// command may retag it either.)
pub fn is_extended_type(t: u8) -> bool {
    matches!(t, 0x05 | 0x0F | 0x85)
}

/// One planned MBR attribute write: byte edits inside sector `lba`.
#[derive(Debug)]
pub struct MbrAttr {
    /// the sector to patch — LBA 0 for primaries and every --active change,
    /// the EBR's LBA for a logical's type
    pub lba: u64,
    /// (byte offset, new value) inside the sector; empty means nothing to do
    pub edits: Vec<(usize, u8)>,
    /// the LBA-0 slots an --active on also turns off — named in the plan
    pub cleared: Vec<usize>,
}

impl MbrAttr {
    /// whether the write changes anything on disk
    pub fn changed(&self) -> bool {
        !self.edits.is_empty()
    }
}

/// `sec` with `edits` applied — the image the write must produce, and what the
/// read-back is compared against byte-for-byte: every byte the plan did not
/// name is preserved by construction (signature, positions, lengths, links).
pub fn patch(sec: &[u8], edits: &[(usize, u8)]) -> Vec<u8> {
    let mut v = sec.to_vec();
    for &(off, val) in edits {
        v[off] = val;
    }
    v
}

/// The geometry that must not move under an attribute write: the signature,
/// the extended container's range, the EBR chain and every partition's
/// position + length. Type bytes and boot flags are excluded — the write
/// itself changes them.
pub fn same_geometry(a: &MbrTable, b: &MbrTable) -> bool {
    a.signature == b.signature
        && a.extended == b.extended
        && a.ebr_lbas == b.ebr_lbas
        && a.parts.iter().map(|p| (p.start_lba, p.len_lba)).eq(b.parts.iter().map(|p| (p.start_lba, p.len_lba)))
}

/// The table exactly as the plan read it — the stricter pre-write check, so a
/// concurrent change between the plan and the write is caught (fail closed).
pub fn same_table(a: &MbrTable, b: &MbrTable) -> bool {
    same_geometry(a, b) && a.slots == b.slots && a.parts == b.parts
}

/// A basic MBR disk only: a dynamic (LDM) or Storage Spaces entry anywhere in
/// the four slots refuses both commands — its volumes are described by
/// metadata this table does not carry.
fn check_mbr_disk(m: &MbrTable) -> Result<(), String> {
    for s in m.slots.iter().flatten() {
        if let Some((_, why)) = support::foreign(support::PartType::Mbr(s.ptype)) {
            return Err(format!("the disk carries a 0x{:02x} entry: {why}", s.ptype));
        }
    }
    Ok(())
}

/// `set-type` on an MBR disk: patch the entry's type byte. The extended
/// container itself is refused before this (it is not in `parts`); a type that
/// would head a chain, empty the slot, or mark the disk dynamic is refused
/// here.
pub fn mbr_type_write(m: &MbrTable, p: &Part, to: u8) -> Result<MbrAttr, String> {
    check_mbr_disk(m)?;
    if to == 0 {
        return Err("type 0x00 marks an empty MBR slot: it is not a usable type".into());
    }
    if is_extended_type(to) {
        return Err("an extended-container type heads a logical chain: it cannot be set on a data partition".into());
    }
    if to == support::MBR_LDM {
        return Err("type 0x42 marks a dynamic (LDM) disk: refusing".into());
    }
    if is_extended_type(p.mbr_type) {
        return Err("the extended container anchors the logical chain: its type cannot change".into());
    }
    let (lba, off) = entry_loc(p)?;
    let edits = if p.mbr_type == to { Vec::new() } else { vec![(off + 4, to)] };
    Ok(MbrAttr { lba, edits, cleared: Vec::new() })
}

/// `set-attr --active` on an MBR primary: the four slots' boot flags after the
/// write — the target `on`, every other slot `off`. A logical partition has no
/// active flag in the BIOS sense and is refused.
pub fn mbr_active_write(m: &MbrTable, p: &Part, on: bool) -> Result<MbrAttr, String> {
    check_mbr_disk(m)?;
    if p.logical {
        return Err("a logical partition cannot be marked active".into());
    }
    let slot = p.slot.ok_or("internal: a primary without an MBR slot")?;
    let mut edits = Vec::new();
    let mut cleared = Vec::new();
    for (i, s) in m.slots.iter().enumerate() {
        let Some(s) = s else { continue };
        // `on` also clears every other flag (BIOS boots at most one primary);
        // `off` touches only the target — clearing an unrelated active flag
        // could unboot a real boot partition
        let want = if on { i == slot } else { i != slot && s.boot };
        if s.boot != want {
            edits.push((446 + 16 * i, if want { 0x80 } else { 0x00 }));
        }
        if on && i != slot && s.boot {
            cleared.push(i);
        }
    }
    Ok(MbrAttr { lba: 0, edits, cleared })
}

/// MBR type byte -> GPT type GUID. None when no safe mapping exists.
pub fn mbr_to_gpt_type(t: u8) -> Option<Guid> {
    match t {
        0x07 => Some(guid::BASIC_DATA),  // NTFS / exFAT / ReFS
        0x0B | 0x0C => Some(guid::BASIC_DATA), // FAT32
        0x27 => Some(guid::RECOVERY),
        0xEF => Some(guid::EFI),
        _ => None,
    }
}

/// GPT type GUID -> MBR type byte; `fs` is the partition's filesystem signature
/// (`fs_at`) so BASIC_DATA can tell FAT32 (0x0C) from the rest (0x07).
fn gpt_to_mbr_type(g: Guid, fs: Option<&'static str>) -> Option<u8> {
    if g == guid::BASIC_DATA {
        Some(if fs == Some("fat32") { 0x0C } else { 0x07 })
    } else if g == guid::RECOVERY {
        Some(0x27)
    } else if g == guid::EFI {
        Some(0xEF)
    } else {
        None
    }
}

/// What filesystem a partition's first sector advertises, if we recognise it —
/// used for the FAT32 type byte and for "is this MSR really empty".
pub fn fs_at(boot: &[u8]) -> Option<&'static str> {
    if bitlocker::is_encrypted(boot) {
        return Some("BitLocker");
    }
    match boot.get(3..11) {
        Some(b"NTFS    ") => return Some("ntfs"),
        Some(b"EXFAT   ") => return Some("exfat"),
        _ => {}
    }
    // FAT32's own signature is at 0x52 — its OEM name at offset 3 is MSDOS5.0
    // too, so the FAT32 check must come before the FAT12/16 generic ones
    if boot.get(0x52..0x5A) == Some(b"FAT32   ") {
        return Some("fat32");
    }
    match boot.get(0x36..0x3E) {
        Some(b"FAT12   ") | Some(b"FAT16   ") | Some(b"FAT     ") => return Some("fat"),
        _ => {}
    }
    if boot.get(3..11) == Some(b"MSDOS5.0") {
        return Some("fat");
    }
    None
}

pub struct Plan {
    pub to: Target,
    /// the style the disk has now
    pub from: Target,
    /// already the target style — `parts` describe the disk as it is, and the
    /// only writes left are leftovers (`-> mbr` still wipes GPT remnants so a
    /// crashed run finishes on re-run)
    pub already: bool,
    /// the GPT disk GUID — minted for `-> gpt`, the existing one for `-> mbr`
    pub disk_guid: Guid,
    /// the MBR signature — the existing one on MBR, derived for `-> mbr`
    pub signature: u32,
    /// partitions after conversion, in disk-offset order (dropped excluded)
    pub parts: Vec<Part>,
    /// partitions the conversion drops (MSRs without a filesystem, `-> mbr`)
    pub dropped: Vec<Part>,
    pub checks: Vec<Check>,
    /// (lba, bytes) in crash-safe order — every byte a whole number of sectors
    pub writes: Vec<(u64, Vec<u8>)>,
}

/// Run the write list in order; `crash_after = Some(n)` returns a simulated
/// crash after n write calls (the torn-inside-a-write case is exercised by the
/// PBT, not needed on a real disk where a crash lands wherever it lands).
pub fn apply<D: Sectors>(
    d: &D,
    writes: &[(u64, Vec<u8>)],
    crash_after: Option<u64>,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<(), String> {
    let total: u64 = writes.iter().map(|(_, b)| b.len() as u64).sum();
    let mut done = 0u64;
    let mut calls = 0u64;
    for (lba, data) in writes {
        d.write_at(*lba, data)?;
        calls += 1;
        done += data.len() as u64;
        progress(done, total);
        if crash_after == Some(calls) {
            return Err(SIMULATED_CRASH.into());
        }
    }
    Ok(())
}

/// A disk's current style and the plan for switching it. `disk` is only used
/// for the `partmove move` command a refusal suggests.
pub fn plan(
    d: &dyn Sectors,
    disk: u32,
    to: Target,
    mint: &mut dyn FnMut() -> Result<Guid, String>,
) -> Result<Plan, String> {
    match inspect(d)? {
        Table::Mbr(m) if to == Target::Gpt => plan_to_gpt(m, d, disk, mint),
        Table::Gpt(g) if to == Target::Mbr => plan_to_mbr(g, d),
        Table::Mbr(m) => Ok(already_mbr(m, d)),
        Table::Gpt(g) => Ok(already_gpt(g)),
        Table::Foreign(w) => Err(format!("the disk is {w}: convert works on MBR and GPT disks")),
    }
}

/// The sectors a `-> mbr` run zeroes after the commit: the primary GPT
/// (LBA 1..1+es) and the backup GPT at the end.
fn wipe_writes(d: &dyn Sectors) -> Vec<(u64, Vec<u8>)> {
    let ss = d.sector_size() as usize;
    let total = d.total_lba();
    let es = sectors_of_entries(d.sector_size()) as usize;
    let zeros = vec![0u8; (1 + es) * ss];
    vec![(1, zeros.clone()), (total - 1 - es as u64, zeros)]
}

/// The wipe on an already-MBR disk exists only to finish a crashed `-> mbr`
/// conversion. It must never zero bytes a live MBR structure uses — a partition
/// can legally start at LBA 1 on an old disk, and an EBR sits wherever the
/// container put it — so each half is emitted only when nothing live overlaps.
fn already_mbr(m: MbrTable, d: &dyn Sectors) -> Plan {
    let mut writes = Vec::new();
    for (lba, zeros) in wipe_writes(d) {
        let sectors = zeros.len() as u64 / d.sector_size();
        let touches_part = m.parts.iter().any(|p| p.start_lba < lba + sectors && lba < p.end_lba());
        let touches_meta = m.ebr_lbas.iter().any(|&e| (lba..lba + sectors).contains(&e))
            || m.extended.is_some_and(|(s, l)| s < lba + sectors && lba < s + l);
        if !touches_part && !touches_meta {
            writes.push((lba, zeros));
        }
    }
    let detail = if writes.is_empty() {
        "the disk is already MBR"
    } else {
        "the disk is already MBR — only stale GPT data is wiped"
    };
    Plan {
        to: Target::Mbr,
        from: Target::Mbr,
        already: true,
        disk_guid: Guid([0; 16]),
        signature: m.signature,
        parts: m.parts,
        dropped: Vec::new(),
        checks: vec![Check::new("style", Status::Ok, crate::lang::t("パーティション形式", "Partition style"), detail)],
        writes,
    }
}

fn already_gpt(g: GptTable) -> Plan {
    let parts = g
        .parts
        .iter()
        .map(|e| Part {
            number: e.index + 1,
            start_lba: e.first_lba,
            len_lba: e.last_lba - e.first_lba + 1,
            mbr_type: 0,
            gpt_type: e.ptype,
            logical: false,
            boot: false,
            slot: None,
            ebr: None,
        })
        .collect();
    Plan {
        to: Target::Gpt,
        from: Target::Gpt,
        already: true,
        disk_guid: g.disk_guid,
        signature: 0,
        parts,
        dropped: Vec::new(),
        checks: vec![Check::new("style", Status::Ok, crate::lang::t("パーティション形式", "Partition style"), "the disk is already GPT")],
        writes: Vec::new(),
    }
}

/// The exact `partmove move` command a GPT-area overlap refusal suggests
/// (`left`: slide it towards the start of the disk).
fn move_fix(disk: u32, number: u32, by: u64, left: bool) -> String {
    crate::tr!(
        "先に `partmove move {disk} {number} --by {}{by}` でこのパーティションをずらしてください",
        "first slide this partition with `partmove move {disk} {number} --by {}{by}`",
        if left { "-" } else { "+" }
    )
}

fn plan_to_gpt(
    m: MbrTable,
    d: &dyn Sectors,
    disk: u32,
    mint: &mut dyn FnMut() -> Result<Guid, String>,
) -> Result<Plan, String> {
    let ss = d.sector_size();
    let total = d.total_lba();
    let Some((first, last)) = usable(ss, total) else {
        return Err("the disk is too small for a GPT".into());
    };
    let mut checks = Vec::new();
    checks.push(Check::new(
        "style",
        Status::Ok,
        crate::lang::t("パーティション形式", "Partition style"),
        format!("{} partition(s) convert MBR -> GPT keeping every byte range", m.parts.len()),
    ));

    for p in &m.parts {
        if let Some((what, _why)) = support::foreign(support::PartType::Mbr(p.mbr_type)) {
            checks.push(Check::new(
                "contents",
                Status::Fail,
                crate::lang::t("サポート外の形式", "Unsupported format"),
                format!("partition #{} is {what}", p.number),
            ));
        }
        if p.boot {
            checks.push(
                Check::new(
                    "boot",
                    Status::Fail,
                    crate::lang::t("起動パーティション", "Boot partition"),
                    format!("partition #{} has the active/boot flag — the disk is a boot disk", p.number),
                )
                .fix(crate::tr!(
                    "その Windows を起動して `partmove convert <disk> --to gpt --allow-system-disk` で変換するか、起動ディスクでなければ `partmove set-attr <disk> {} --active off` でフラグを外してください",
                    "boot that Windows and convert it with `partmove convert <disk> --to gpt --allow-system-disk`, or — if it is not a boot disk — clear the flag with `partmove set-attr <disk> {} --active off`",
                    p.number
                )),
            );
        }
        match mbr_to_gpt_type(p.mbr_type) {
            Some(_) => {}
            None => checks.push(Check::new(
                "type",
                Status::Fail,
                crate::lang::t("未対応のパーティション種別", "Unsupported partition type"),
                format!("partition #{} has MBR type 0x{:02x}, which has no GPT mapping", p.number, p.mbr_type),
            )),
        }
        // a partition (or an EBR sector) inside the GPT areas is the one case
        // where the write order cannot stay crash-safe: it must move first
        if p.start_lba < first {
            checks.push(Check::new(
                "gpt-area",
                Status::Fail,
                crate::lang::t("GPT 領域との重複", "Overlap with GPT areas"),
                format!(
                    "partition #{} starts at sector {}, inside the GPT's first {first} sectors",
                    p.number, p.start_lba
                ),
            ).fix(move_fix(disk, p.number, (first - p.start_lba) * ss, false)));
        }
        if p.end_lba() > last + 1 {
            checks.push(Check::new(
                "gpt-area",
                Status::Fail,
                crate::lang::t("GPT 領域との重複", "Overlap with GPT areas"),
                format!(
                    "partition #{} ends at sector {}, inside the backup GPT's {} sectors",
                    p.number,
                    p.end_lba(),
                    total - 1 - last
                ),
            ).fix(move_fix(disk, p.number, (p.end_lba() - (last + 1)) * ss, true)));
        }
    }
    for &ebr in &m.ebr_lbas {
        if !(first..=last).contains(&ebr) {
            checks.push(Check::new(
                "gpt-area",
                Status::Fail,
                crate::lang::t("GPT 領域との重複", "Overlap with GPT areas"),
                format!("an extended-partition record sits at sector {ebr}, inside the GPT areas"),
            ));
        }
    }
    if m.parts.len() > 128 {
        checks.push(Check::new(
            "count",
            Status::Fail,
            crate::lang::t("パーティション数", "Partition count"),
            format!("{} partitions, but a GPT holds at most 128", m.parts.len()),
        ));
    }
    if checks.iter().any(|c| c.status == Status::Fail) {
        // show the type each partition would get (zero when unmapped)
        let parts = m
            .parts
            .iter()
            .map(|p| Part { gpt_type: mbr_to_gpt_type(p.mbr_type).unwrap_or(Guid([0; 16])), ..p.clone() })
            .collect();
        return Ok(Plan {
            to: Target::Gpt,
            from: Target::Mbr,
            already: false,
            disk_guid: Guid([0; 16]),
            signature: m.signature,
            parts,
            dropped: Vec::new(),
            checks,
            writes: Vec::new(),
        });
    }

    let es = sectors_of_entries(ss) as usize;
    let disk_guid = mint()?;
    let mut raw = vec![0u8; 128 * 128];
    let mut parts = Vec::new();
    for (i, p) in m.parts.iter().enumerate() {
        let ptype = mbr_to_gpt_type(p.mbr_type).unwrap();
        let attrs = if ptype == guid::RECOVERY { 0x8000_0000_0000_0001 } else { 0 };
        let e = gpt::Entry {
            index: i as u32,
            ptype,
            id: mint()?,
            first_lba: p.start_lba,
            last_lba: p.end_lba() - 1,
            attrs,
        };
        e.write_into(&mut raw[i * 128..]);
        parts.push(Part { gpt_type: ptype, ..p.clone() });
    }
    let crc = gpt::crc32(&raw);
    let primary = Header {
        my_lba: 1,
        alt_lba: total - 1,
        first_usable: first,
        last_usable: last,
        disk_guid,
        entries_lba: 2,
        num_entries: 128,
        entry_size: 128,
        entries_crc: crc,
    };
    let backup = Header {
        my_lba: total - 1,
        alt_lba: 1,
        first_usable: first,
        last_usable: last,
        disk_guid,
        entries_lba: total - 1 - es as u64,
        num_entries: 128,
        entry_size: 128,
        entries_crc: crc,
    };
    let pmbr = gpt::protective_mbr(ss as usize, total);
    let writes = vec![
        (total - 1 - es as u64, raw.clone()),
        (total - 1, backup.to_sector(ss as usize)),
        (2, raw),
        (1, primary.to_sector(ss as usize)),
        (0, pmbr),
    ];
    Ok(Plan {
        to: Target::Gpt,
        from: Target::Mbr,
        already: false,
        disk_guid,
        signature: m.signature,
        parts,
        dropped: Vec::new(),
        checks,
        writes,
    })
}

fn plan_to_mbr(g: GptTable, d: &dyn Sectors) -> Result<Plan, String> {
    let ss = d.sector_size();
    let total = d.total_lba();
    let Some((first, last)) = usable(ss, total) else {
        return Err("the disk is too small".into());
    };
    let mut checks = Vec::new();
    let mut parts: Vec<Part> = Vec::new();
    let mut dropped = Vec::new();
    for e in &g.parts {
        let start = e.first_lba;
        let len = e.last_lba - e.first_lba + 1;
        let mut part = Part {
            number: e.index + 1,
            start_lba: start,
            len_lba: len,
            mbr_type: 0,
            gpt_type: e.ptype,
            logical: false,
            boot: false,
            slot: None,
            ebr: None,
        };
        if e.ptype == guid::MOVING {
            checks.push(Check::new(
                "contents",
                Status::Fail,
                crate::lang::t("移動中のパーティション", "Partition mid-move"),
                format!("partition #{} is mid-move (MOVING type): run `partmove resume` first", e.index + 1),
            ));
            continue;
        }
        if let Some((what, _)) = support::foreign(support::PartType::Gpt(e.ptype)) {
            checks.push(Check::new(
                "contents",
                Status::Fail,
                crate::lang::t("サポート外の形式", "Unsupported format"),
                format!("partition #{} is {what}", e.index + 1),
            ));
            continue;
        }
        // a partition inside the GPT areas would be corrupted by the wipe
        if e.first_lba < first || e.last_lba > last {
            checks.push(Check::new(
                "gpt-area",
                Status::Fail,
                crate::lang::t("GPT 領域との重複", "Overlap with GPT areas"),
                format!("partition #{} overlaps the GPT areas — the disk's GPT is malformed", e.index + 1),
            ));
            continue;
        }
        if e.last_lba + 1 > u32::MAX as u64 {
            checks.push(Check::new(
                "limit",
                Status::Fail,
                crate::lang::t("2 TiB 制限", "2 TiB limit"),
                format!(
                    "partition #{} ends at sector {}, past the MBR limit of {}",
                    e.index + 1,
                    e.last_lba + 1,
                    u32::MAX
                ),
            ));
            continue;
        }
        if e.ptype == guid::MSR {
            // droppable only when it holds no filesystem — an MSR someone put
            // data on is not silently discarded
            let fs = fs_at(&d.sector(e.first_lba)?);
            if let Some(fs) = fs {
                checks.push(Check::new(
                    "msr",
                    Status::Fail,
                    crate::lang::t("MSR の内容", "MSR contents"),
                    format!("MSR partition #{} contains {fs}: refusing to drop it", e.index + 1),
                ));
            } else {
                checks.push(Check::new(
                    "msr",
                    Status::Warn,
                    crate::lang::t("MSR の削除", "MSR removal"),
                    format!("MSR partition #{} holds no filesystem and is dropped (MBR has no MSR)", e.index + 1),
                ));
                dropped.push(part.clone());
            }
            continue;
        }
        let fs = fs_at(&d.sector(e.first_lba)?);
        match gpt_to_mbr_type(e.ptype, fs) {
            Some(t) => {
                part.mbr_type = t;
                parts.push(part);
            }
            None => checks.push(Check::new(
                "type",
                Status::Fail,
                crate::lang::t("未対応のパーティション種別", "Unsupported partition type"),
                format!(
                    "partition #{} has GPT type {}, which has no MBR mapping",
                    e.index + 1,
                    e.ptype
                ),
            )),
        }
    }
    parts.sort_by_key(|p| p.start_lba);
    for (i, p) in parts.iter_mut().enumerate() {
        p.number = i as u32 + 1;
    }
    if parts.len() > 4 {
        checks.push(Check::new(
            "count",
            Status::Fail,
            crate::lang::t("パーティション数", "Partition count"),
            format!(
                "{} partitions, but an MBR holds at most 4 (no logical-drive synthesis in this version)",
                parts.len()
            ),
        ));
    }
    checks.push(Check::new(
        "style",
        Status::Ok,
        crate::lang::t("パーティション形式", "Partition style"),
        format!("{} partition(s) convert GPT -> MBR keeping every byte range", parts.len()),
    ));
    if checks.iter().any(|c| c.status == Status::Fail) {
        return Ok(Plan {
            to: Target::Mbr,
            from: Target::Gpt,
            already: false,
            disk_guid: g.disk_guid,
            signature: 0,
            parts,
            dropped,
            checks,
            writes: Vec::new(),
        });
    }

    // the MBR signature is derived from the GPT disk GUID, so the same disk
    // always converts to the same signature (Mount Manager keys MBR volumes by
    // signature + offset)
    let mut signature = gpt::crc32(&g.disk_guid.0);
    if signature == 0 {
        signature = 1;
    }
    let mut mbr = vec![0u8; ss as usize];
    mbr[440..444].copy_from_slice(&signature.to_le_bytes());
    for (i, p) in parts.iter().enumerate() {
        let e = &mut mbr[446 + 16 * i..446 + 16 * (i + 1)];
        e[0] = 0; // never active — data disks only
        e[1..4].copy_from_slice(&[0xFE, 0xFF, 0xFF]); // CHS: LBA-mode marker
        e[4] = p.mbr_type;
        e[5..8].copy_from_slice(&[0xFE, 0xFF, 0xFF]);
        e[8..12].copy_from_slice(&(p.start_lba as u32).to_le_bytes());
        e[12..16].copy_from_slice(&(p.len_lba as u32).to_le_bytes());
    }
    mbr[510] = 0x55;
    mbr[511] = 0xAA;
    let mut writes = vec![(0, mbr)];
    writes.extend(wipe_writes(d));
    Ok(Plan {
        to: Target::Mbr,
        from: Target::Gpt,
        already: false,
        disk_guid: g.disk_guid,
        signature,
        parts,
        dropped,
        checks,
        writes,
    })
}

/// Human-readable one-line plan for the run log / confirmation gate.
pub fn describe(disk: u32, p: &Plan) -> String {
    format!("convert disk {disk}: {} -> {}", p.from.name().to_uppercase(), p.to.name().to_uppercase())
}

/// Sizes are not necessarily MiB-aligned on a converted disk (MBR partitions
/// keep their exact ranges), so render with the same one-decimal MiB style.
fn mib(v: u64) -> String {
    format!("{:.1} MiB", v as f64 / (1u64 << 20) as f64)
}

/// `partmove convert`'s detail lines for the text plan.
pub fn plan_lines(p: &Plan, ss: u64) -> String {
    let mut s = String::new();
    if p.already {
        let _ = writeln!(s, "  (already {} — nothing to change)", p.to.name().to_uppercase());
    }
    for part in &p.parts {
        let kind = if p.to == Target::Gpt {
            format!("0x{:02x} -> {}", part.mbr_type, part.gpt_type.type_name())
        } else {
            format!("{} -> 0x{:02x}", part.gpt_type.type_name(), part.mbr_type)
        };
        let _ = writeln!(
            s,
            "  #{:<3} {:<24} {} @ {}{}",
            part.number,
            kind,
            mib(part.len_lba * ss),
            mib(part.start_lba * ss),
            if part.logical { "  (logical)" } else { "" }
        );
    }
    for part in &p.dropped {
        let _ = writeln!(
            s,
            "  #{:<3} {} dropped (no filesystem)  {} @ {}",
            part.number,
            part.gpt_type.type_name(),
            mib(part.len_lba * ss),
            mib(part.start_lba * ss)
        );
    }
    if !p.writes.is_empty() {
        let _ = writeln!(
            s,
            "  write order: {}",
            if p.to == Target::Gpt {
                "backup GPT (disk end) -> primary GPT -> protective MBR last (LBA 0)"
            } else {
                "real MBR first (LBA 0) -> wipe primary GPT -> wipe backup GPT"
            }
        );
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct MemDisk {
        secs: RefCell<Vec<Vec<u8>>>,
    }

    impl Sectors for MemDisk {
        fn sector_size(&self) -> u64 {
            512
        }
        fn total_lba(&self) -> u64 {
            self.secs.borrow().len() as u64
        }
        fn read_at(&self, lba: u64, buf: &mut [u8]) -> Result<(), String> {
            let secs = self.secs.borrow();
            let s = secs.get(lba as usize).ok_or("read past the disk")?;
            buf.copy_from_slice(&s[..buf.len()]);
            Ok(())
        }
        fn write_at(&self, lba: u64, buf: &[u8]) -> Result<(), String> {
            let mut secs = self.secs.borrow_mut();
            let s = secs.get_mut(lba as usize).ok_or("write past the disk")?;
            s[..buf.len()].copy_from_slice(buf);
            Ok(())
        }
    }

    /// LBA 0: signature 0x55AA + a disk signature + the 16-byte slots given as
    /// (type, lba, count, boot).
    fn mbr_sector(entries: &[(u8, u32, u32, bool)]) -> Vec<u8> {
        let mut s = vec![0u8; 512];
        s[510] = 0x55;
        s[511] = 0xAA;
        s[440..444].copy_from_slice(&0x1122_3344u32.to_le_bytes());
        for (i, &(t, lba, cnt, boot)) in entries.iter().enumerate() {
            let o = 446 + 16 * i;
            s[o] = if boot { 0x80 } else { 0 };
            s[o + 4] = t;
            s[o + 8..o + 12].copy_from_slice(&lba.to_le_bytes());
            s[o + 12..o + 16].copy_from_slice(&cnt.to_le_bytes());
        }
        s
    }

    /// An EBR: entry 0 describes a logical (lba relative to this EBR), entry 1
    /// links the next EBR (lba relative to the container start).
    fn ebr_sector(e0: (u8, u32, u32), e1: Option<(u8, u32)>) -> Vec<u8> {
        let mut s = vec![0u8; 512];
        s[510] = 0x55;
        s[511] = 0xAA;
        let (t, lba, cnt) = e0;
        s[446 + 4] = t;
        s[454..458].copy_from_slice(&lba.to_le_bytes());
        s[458..462].copy_from_slice(&cnt.to_le_bytes());
        if let Some((t, lba)) = e1 {
            s[462 + 4] = t;
            s[470..474].copy_from_slice(&lba.to_le_bytes());
            s[474..478].copy_from_slice(&1000u32.to_le_bytes());
        }
        s
    }

    /// primary(0x07, active) | extended(0x0F) with two logicals | primary(0x0B)
    fn mbr_disk() -> (MemDisk, MbrTable) {
        let mut secs = vec![vec![0u8; 512]; 4096];
        secs[0] = mbr_sector(&[(0x07, 2048, 400, true), (0x0B, 3000, 500, false), (0x0F, 100, 1000, false)]);
        secs[100] = ebr_sector((0x07, 64, 200), Some((0x05, 500)));
        secs[600] = ebr_sector((0x0B, 64, 200), None);
        let d = MemDisk { secs: RefCell::new(secs) };
        let Table::Mbr(m) = inspect(&d).unwrap() else { panic!("not MBR") };
        (d, m)
    }

    fn at(m: &MbrTable, start: u64) -> &Part {
        m.parts.iter().find(|p| p.start_lba == start).unwrap()
    }

    #[test]
    fn mbr_part_at_matches_bytes_not_partition_number() {
        let (_d, m) = mbr_disk();
        let ss = 512;
        // slot 0's primary is not `parts[0]`: the extended container's two
        // logicals come before it in offset order
        let p = m.part_at(2048 * ss, 400 * ss, ss).unwrap();
        assert_eq!((p.slot, p.mbr_type, p.boot, p.logical), (Some(0), 0x07, true, false));
        let q = m.part_at(3000 * ss, 500 * ss, ss).unwrap();
        assert_eq!((q.slot, q.mbr_type, q.boot, q.logical), (Some(1), 0x0B, false, false));
        assert!(m.part_at(2048 * ss, 401 * ss, ss).is_none());
    }

    #[test]
    fn mbr_type_parse() {
        use crate::attr::parse_mbr_type as p;
        assert_eq!(p("0x07"), Some(0x07));
        assert_eq!(p("0X83"), Some(0x83));
        assert_eq!(p("0b"), Some(0x0B));
        assert_eq!(p("data"), Some(0x07));
        assert_eq!(p("esp"), Some(0xEF));
        assert_eq!(p("efi"), Some(0xEF));
        assert_eq!(p("recovery"), Some(0x27));
        assert_eq!(p("recov"), Some(0x27));
        assert_eq!(p("0x00"), Some(0x00)); // parses; the write refuses it
        assert_eq!(p("msr"), None);
        assert_eq!(p("0x100"), None);
        assert_eq!(p("zz"), None);
        assert_eq!(p(""), None);
        assert_eq!(p("ebd0a0a2-b9e5-4433-87c0-68b6b72699c7"), None);
    }

    #[test]
    fn mbr_parse_slots_and_ebr() {
        let (_d, m) = mbr_disk();
        assert_eq!(m.signature, 0x1122_3344);
        assert_eq!(m.slots[0], Some(MbrSlot { ptype: 0x07, boot: true }));
        assert_eq!(m.slots[1], Some(MbrSlot { ptype: 0x0B, boot: false }));
        assert_eq!(m.slots[2], Some(MbrSlot { ptype: 0x0F, boot: false }));
        assert_eq!(m.slots[3], None);
        assert_eq!(m.extended, Some((100, 1000)));
        assert_eq!(m.parts.len(), 4);
        let p1 = at(&m, 2048);
        assert_eq!((p1.slot, p1.ebr, p1.boot, p1.logical), (Some(0), None, true, false));
        let l1 = at(&m, 164);
        assert_eq!((l1.slot, l1.ebr, l1.logical), (None, Some(100), true));
        let l2 = at(&m, 664);
        assert_eq!(l2.ebr, Some(600));
        assert_eq!(m.ebr_lbas, vec![100, 600]);
    }

    #[test]
    fn mbr_type_write_plans() {
        let (_d, m) = mbr_disk();
        // primary: one byte in LBA 0 at slot 0's type field
        let w = mbr_type_write(&m, at(&m, 2048), 0x0B).unwrap();
        assert_eq!(w.lba, 0);
        assert_eq!(w.edits, vec![(446 + 4, 0x0B)]);
        assert!(w.changed());
        // second primary sits in slot 1
        let w = mbr_type_write(&m, at(&m, 3000), 0x83).unwrap();
        assert_eq!(w.edits, vec![(446 + 16 + 4, 0x83)]);
        // a logical's type byte lives in its EBR, not LBA 0
        let w = mbr_type_write(&m, at(&m, 164), 0x0C).unwrap();
        assert_eq!(w.lba, 100);
        assert_eq!(w.edits, vec![(446 + 4, 0x0C)]);
        // same type -> nothing to do
        let w = mbr_type_write(&m, at(&m, 2048), 0x07).unwrap();
        assert!(!w.changed());
    }

    #[test]
    fn mbr_type_write_refusals() {
        let (_d, m) = mbr_disk();
        assert!(mbr_type_write(&m, at(&m, 2048), 0x00).unwrap_err().contains("empty"));
        for t in [0x05u8, 0x0F, 0x85] {
            assert!(mbr_type_write(&m, at(&m, 2048), t).unwrap_err().contains("extended"), "type {t:#x}");
        }
        assert!(mbr_type_write(&m, at(&m, 2048), 0x42).unwrap_err().contains("dynamic"));
        // an entry already typed as a container cannot be retagged
        let mut secs = vec![vec![0u8; 512]; 4096];
        secs[0] = mbr_sector(&[(0x07, 2048, 400, false), (0x85, 3000, 500, false)]);
        let d = MemDisk { secs: RefCell::new(secs) };
        let Table::Mbr(linux) = inspect(&d).unwrap() else { panic!() };
        let p = linux.parts.iter().find(|p| p.mbr_type == 0x85).unwrap();
        assert!(mbr_type_write(&linux, p, 0x07).unwrap_err().contains("container"));
        // a dynamic disk refuses everything
        let mut secs = vec![vec![0u8; 512]; 4096];
        secs[0] = mbr_sector(&[(0x42, 2048, 400, false), (0x07, 3000, 500, false)]);
        let d = MemDisk { secs: RefCell::new(secs) };
        let Table::Mbr(ldm) = inspect(&d).unwrap() else { panic!() };
        let p = ldm.parts.iter().find(|p| p.mbr_type == 0x07).unwrap();
        assert!(mbr_type_write(&ldm, p, 0x0B).unwrap_err().contains("not supported"));
        assert!(mbr_active_write(&ldm, p, true).unwrap_err().contains("not supported"));
    }

    #[test]
    fn mbr_active_write_plans() {
        let (_d, m) = mbr_disk();
        // turning slot 1 on clears slot 0 — the whole plan lands in LBA 0
        let w = mbr_active_write(&m, at(&m, 3000), true).unwrap();
        assert_eq!(w.lba, 0);
        assert_eq!(w.edits, vec![(446, 0x00), (446 + 16, 0x80)]);
        assert_eq!(w.cleared, vec![0]);
        // clearing the already-active slot touches just its byte
        let w = mbr_active_write(&m, at(&m, 2048), false).unwrap();
        assert_eq!(w.edits, vec![(446, 0x00)]);
        assert!(w.cleared.is_empty());
        // inactive -> off is a no-op; the active target -> on is too
        assert!(!mbr_active_write(&m, at(&m, 3000), false).unwrap().changed());
        let w = mbr_active_write(&m, at(&m, 2048), true).unwrap();
        assert!(!w.changed());
        // a logical has no active flag
        assert!(mbr_active_write(&m, at(&m, 164), true).unwrap_err().contains("logical"));
    }

    #[test]
    fn mbr_active_on_also_clears_a_stale_second_flag() {
        // two slots marked active (broken but parseable): `on` still normalises
        let mut secs = vec![vec![0u8; 512]; 4096];
        secs[0] = mbr_sector(&[(0x07, 2048, 400, true), (0x0B, 3000, 500, true)]);
        let d = MemDisk { secs: RefCell::new(secs) };
        let Table::Mbr(m) = inspect(&d).unwrap() else { panic!() };
        let w = mbr_active_write(&m, at(&m, 2048), true).unwrap();
        assert_eq!(w.edits, vec![(446 + 16, 0x00)]);
        assert_eq!(w.cleared, vec![1]);
    }

    #[test]
    fn inspect_refusals() {
        // no 0x55AA -> foreign
        let d = MemDisk { secs: RefCell::new(vec![vec![0u8; 512]; 64]) };
        assert!(matches!(inspect(&d), Ok(Table::Foreign(_))));
        // 0xEE first entry but no GPT -> the protective-MBR error
        let mut secs = vec![vec![0u8; 512]; 64];
        let mut s0 = mbr_sector(&[(0xEE, 1, 63, false)]);
        s0[440..444].copy_from_slice(&0u32.to_le_bytes());
        secs[0] = s0;
        let d = MemDisk { secs: RefCell::new(secs) };
        assert!(inspect(&d).unwrap_err().contains("claims GPT"));
        // a bad boot flag fails the parse
        let mut secs = vec![vec![0u8; 512]; 64];
        let mut s0 = mbr_sector(&[(0x07, 8, 40, false)]);
        s0[446] = 0x55;
        secs[0] = s0;
        let d = MemDisk { secs: RefCell::new(secs) };
        assert!(inspect(&d).unwrap_err().contains("bad boot flag"));
        // an entry running past the disk end
        let mut secs = vec![vec![0u8; 512]; 64];
        secs[0] = mbr_sector(&[(0x07, 60, 40, false)]);
        let d = MemDisk { secs: RefCell::new(secs) };
        assert!(inspect(&d).unwrap_err().contains("outside the disk"));
    }

    #[test]
    fn geometry_and_table_equality() {
        let (_d, m) = mbr_disk();
        let mut other = mbr_disk().1;
        assert!(same_table(&m, &other));
        // a type byte or a boot flag moves: same geometry, different table
        other.parts[0].mbr_type = 0x0B;
        assert!(same_geometry(&m, &other));
        assert!(!same_table(&m, &other));
        other.slots[1].as_mut().unwrap().boot = true;
        assert!(same_geometry(&m, &other));
        assert!(!same_table(&m, &other));
        // a moved partition changes the geometry
        other.parts[0].start_lba += 8;
        assert!(!same_geometry(&m, &other));
        let mut sig = mbr_disk().1;
        sig.signature = 0;
        assert!(!same_geometry(&m, &sig));
    }

    #[test]
    fn patch_then_reparse_shows_the_edit() {
        let (d, m) = mbr_disk();
        // set-type 0x0B on the second primary + active on it: patch LBA 0,
        // write it back, re-parse — the change shows, geometry does not move
        let p = at(&m, 3000);
        let w1 = mbr_type_write(&m, p, 0x83).unwrap();
        let w2 = mbr_active_write(&m, p, true).unwrap();
        let mut sec = d.sector(0).unwrap();
        for w in [&w1, &w2] {
            sec = patch(&sec, &w.edits);
        }
        d.write_at(0, &sec).unwrap();
        let Table::Mbr(after) = inspect(&d).unwrap() else { panic!() };
        assert!(same_geometry(&m, &after));
        let p2 = after.parts.iter().find(|p| p.start_lba == 3000).unwrap();
        assert_eq!(p2.mbr_type, 0x83);
        assert!(p2.boot);
        assert!(!after.parts.iter().find(|p| p.start_lba == 2048).unwrap().boot);
        assert_eq!(after.signature, m.signature);
    }
}