//! The move itself, independent of Win32: planning, the journal, the crash-safe copy loop.
//! spec/PartMove.tla models `run`; tests/pbt.rs drives it against an in-memory disk with
//! injected crashes.

use crate::clone::NtfsGeom;
use crate::guid::{self, Guid};
use std::fmt::Write as _;

pub const MAX_CHUNK: u64 = 16 << 20;
/// Error returned when `crash_after` fires (lets the CLI exit as if killed, for testing).
pub const SIMULATED_CRASH: &str = "simulated crash";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    pub number: u32,
    pub start: u64,
    pub length: u64,
    pub ptype: Guid,
    pub id: Guid,
}

#[derive(Clone, Debug)]
pub struct Layout {
    /// the disk's GPT GUID: a resume must refuse a journal written for another disk
    pub disk_guid: Guid,
    pub usable_start: u64,
    pub usable_end: u64,
    pub parts: Vec<Part>,
}

impl Layout {
    pub fn find_id(&self, id: &Guid) -> Option<&Part> {
        self.parts.iter().find(|p| p.id == *id)
    }
    pub fn find_num(&self, number: u32) -> Option<&Part> {
        self.parts.iter().find(|p| p.number == number)
    }
}

/// A disk the engine can move partitions on.
pub trait Dev {
    /// Sector-aligned I/O buffer (Windows needs aligned memory for unbuffered I/O).
    type Buf: AsMut<[u8]>;
    fn buffer(&self, len: usize) -> Self::Buf;
    fn sector_size(&self) -> u64;
    fn layout(&self) -> Result<Layout, String>;
    /// Rewrite one GPT entry's start and type in a single table update.
    fn set_part(&self, id: &Guid, start: u64, ptype: Guid) -> Result<(), String>;
    fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<(), String>;
    fn write_at(&self, off: u64, buf: &[u8]) -> Result<(), String>;
    /// Make every write so far durable (the device's write cache flushed). Write-through
    /// alone is not enough: devices that ignore FUA (some USB bridges, virtual disks)
    /// still honor a cache flush.
    fn flush(&self) -> Result<(), String> {
        Ok(())
    }
    /// Keep every volume overlapping [start, start+len) locked + dismounted until the
    /// Dev is dropped.
    fn lock_volume(&self, start: u64, len: u64) -> Result<(), String>;
}

/// Where the journal lives; must not be on the disk being modified.
pub trait JournalStore {
    fn save(&mut self, j: &Journal) -> Result<(), String>;
    fn remove(&mut self) -> Result<(), String>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Hide,
    Copy,
    Finish,
}

impl Phase {
    fn as_str(self) -> &'static str {
        match self {
            Phase::Hide => "hide",
            Phase::Copy => "copy",
            Phase::Finish => "finish",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Journal {
    pub disk: u32,
    /// the GPT disk GUID at plan time, so a resume cannot run on the wrong disk
    pub disk_guid: Guid,
    pub part_id: Guid,
    pub orig_type: Guid,
    pub old_start: u64,
    pub new_start: u64,
    pub length: u64,
    pub chunk: u64,
    pub phase: Phase,
    /// bytes of the copy sequence (`pieces`) already written — never a partition offset
    pub done: u64,
    /// the partition-relative (offset, len) ranges the copy covers, sorted and merged;
    /// None copies the whole partition. Rebuilt from the raw disk on every Hide pass
    /// (done is always 0 then, so the source is intact); from Copy on it is the
    /// journal's job to pin it — an interrupted copy must finish the same ranges.
    pub extents: Option<Vec<(u64, u64)>>,
}

impl Journal {
    pub fn to_text(&self) -> String {
        let mut s = String::new();
        let _ = writeln!(s, "disk={}", self.disk);
        let _ = writeln!(s, "disk_guid={}", self.disk_guid);
        let _ = writeln!(s, "part_id={}", self.part_id);
        let _ = writeln!(s, "orig_type={}", self.orig_type);
        let _ = writeln!(s, "old_start={}", self.old_start);
        let _ = writeln!(s, "new_start={}", self.new_start);
        let _ = writeln!(s, "length={}", self.length);
        let _ = writeln!(s, "chunk={}", self.chunk);
        let _ = writeln!(s, "phase={}", self.phase.as_str());
        let _ = writeln!(s, "done={}", self.done);
        if let Some(e) = &self.extents {
            let _ = writeln!(s, "extents={}", extents_text(e));
        }
        s
    }

    pub fn from_text(text: &str) -> Result<Journal, String> {
        let get = |k: &str| -> Result<&str, String> {
            text.lines()
                .find_map(|l| l.strip_prefix(k).and_then(|r| r.strip_prefix('=')))
                .ok_or(format!("journal missing {k}"))
        };
        let num = |k: &str| -> Result<u64, String> { get(k)?.parse().map_err(|_| format!("bad {k}")) };
        let guid = |k: &str| -> Result<Guid, String> { Guid::parse(get(k)?).ok_or(format!("bad {k}")) };
        let phase = match get("phase")? {
            "hide" => Phase::Hide,
            "copy" => Phase::Copy,
            "finish" => Phase::Finish,
            p => return Err(format!("unknown journal phase {p}")),
        };
        let length = num("length")?;
        let j = Journal {
            disk: u32::try_from(num("disk")?).map_err(|_| "bad disk")?,
            disk_guid: guid("disk_guid")?,
            part_id: guid("part_id")?,
            orig_type: guid("orig_type")?,
            old_start: num("old_start")?,
            new_start: num("new_start")?,
            length,
            chunk: num("chunk")?,
            phase,
            done: num("done")?,
            // no `extents=` line in a v0.3.x journal: it parses as a full copy
            extents: match get("extents").ok() {
                None => None,
                Some(v) => Some(parse_extents(v, length).ok_or("bad extents")?),
            },
        };
        if j.chunk == 0
            || j.chunk > j.old_start.abs_diff(j.new_start)
            || j.done > j.copy_total()
            // Hide is only ever saved before any copy, so a Hide journal with done > 0
            // cannot have come from a real crash
            || (j.phase == Phase::Hide && j.done > 0)
        {
            return Err("journal values out of range".into());
        }
        Ok(j)
    }

    /// Bytes the copy sequence covers: the extents' sum, or the whole partition.
    pub fn copy_total(&self) -> u64 {
        self.extents.as_ref().map_or(self.length, |e| e.iter().map(|r| r.1).sum())
    }

    /// The copy sequence as partition-relative (offset, len) pieces, in write order;
    /// `done` counts bytes into it. The runs are walked from the partition's end for a
    /// right move, from its start for a left one, and each run is peeled into pieces of
    /// <= chunk off the same end — so the sequence stays strictly ordered and every
    /// write is <= chunk <= the move distance, keeping a piece's destination clear of
    /// every source byte still to be copied (and re-copying a torn piece idempotent).
    pub fn pieces(&self) -> Vec<(u64, u64)> {
        let right = self.new_start > self.old_start;
        let whole = [(0, self.length)];
        let runs = self.extents.as_deref().unwrap_or(&whole);
        let it: Box<dyn Iterator<Item = (u64, u64)>> = if right {
            Box::new(runs.iter().rev().copied())
        } else {
            Box::new(runs.iter().copied())
        };
        let mut out = Vec::new();
        for (o, l) in it {
            for k in 0..l / self.chunk {
                out.push(if right { (o + l - (k + 1) * self.chunk, self.chunk) } else { (o + k * self.chunk, self.chunk) });
            }
            let rem = l % self.chunk;
            if rem > 0 {
                out.push(if right { (o, rem) } else { (o + l - rem, rem) });
            }
        }
        out
    }
}

/// `o+l,o+l,...` — the `extents=` journal value; also alloc's `inner=` field 4.
pub(crate) fn extents_text(e: &[(u64, u64)]) -> String {
    e.iter().map(|(o, l)| format!("{o}+{l}")).collect::<Vec<_>>().join(",")
}

/// Parse `extents_text` output back into sorted, disjoint ranges within [0, len);
/// None on anything malformed — a corrupt list is refused, never repaired.
pub(crate) fn parse_extents(s: &str, len: u64) -> Option<Vec<(u64, u64)>> {
    let mut out = Vec::new();
    let mut end = 0u64;
    for r in s.split(',') {
        let (o, l) = r.split_once('+')?;
        let (o, l) = (o.parse::<u64>().ok()?, l.parse::<u64>().ok()?);
        if l == 0 || o < end || o > len || l > len - o {
            return None;
        }
        out.push((o, l));
        end = o + l;
    }
    (!out.is_empty()).then_some(out)
}

/// Free gaps narrower than this are folded into the copy list: chasing every last
/// free byte would make the journal's extent list long while saving little I/O.
const MERGE_GAP: u64 = 1 << 20;
/// The list rides inside the journal text, rewritten after every chunk — bound its
/// length; the merge gap is grown until it fits, and only a partition fragmented
/// beyond even that falls back to a full copy.
const MAX_RUNS: usize = 4096;

/// The partition-relative byte ranges a move must copy for an NTFS volume: the
/// clusters set in its allocation bitmap (bit i = cluster i, LSB first, as
/// FSCTL_GET_VOLUME_BITMAP returns), the head holding the boot sector, and the tail
/// past the last cluster — the backup boot sector sits there and no bitmap bit
/// covers it. None when the numbers do not add up or the list would not fit the
/// journal: when in doubt, copy more.
pub fn ntfs_extents(geom: &NtfsGeom, bitmap: &[u8], clusters: u64, length: u64, sector: u64) -> Option<Vec<(u64, u64)>> {
    if clusters == 0
        || clusters > geom.clusters()
        || bitmap.len() < clusters.div_ceil(8) as usize
        || clusters.checked_mul(geom.cluster_size)? > length
    {
        return None;
    }
    let cs = geom.cluster_size;
    let covered = clusters * cs;
    let mut runs = crate::clone::runs_from_bitmap(bitmap, clusters, cs, u64::MAX);
    // cluster 0 (the boot sector) is always marked used anyway; the tail and the
    // last sector are what no bit can cover
    runs.push((0, cs.max(sector)));
    runs.push((covered, length - covered));
    runs.push((length - sector.min(length), sector.min(length)));
    runs.retain(|&(_, l)| l > 0);
    runs.sort_unstable();
    for gap in [MERGE_GAP, 4 * MERGE_GAP, 16 * MERGE_GAP, 64 * MERGE_GAP] {
        let merged = merge_gaps(&runs, gap);
        if merged.len() <= MAX_RUNS {
            return Some(merged);
        }
        runs = merged;
    }
    None
}

/// Merge sorted runs that overlap or sit less than `gap` bytes apart.
fn merge_gaps(runs: &[(u64, u64)], gap: u64) -> Vec<(u64, u64)> {
    let mut out: Vec<(u64, u64)> = Vec::with_capacity(runs.len());
    for &(o, l) in runs {
        if l == 0 {
            continue;
        }
        match out.last_mut() {
            Some((po, pl)) if o <= po.saturating_add(*pl).saturating_add(gap) => {
                *pl = (o + l).max(*po + *pl) - *po;
            }
            _ => out.push((o, l)),
        }
    }
    out
}

/// Read the volume's allocation bitmap off the raw disk and turn it into the
/// copy list; Ok(None) when it is not NTFS or its metadata does not fully parse
/// — the move then copies the whole partition. Called only while the volume is
/// locked + dismounted, so the on-disk $Bitmap cannot change mid-read.
fn read_extents<D: Dev>(d: &D, start: u64, length: u64) -> Result<Option<Vec<(u64, u64)>>, String> {
    let ss = d.sector_size();
    let mut buf = d.buffer(ss as usize);
    let b = &mut buf.as_mut()[..ss as usize];
    d.read_at(start, b)?;
    // a Hide re-run after a crash may find the boot sector already masked
    unmask(b);
    let Some(geom) = NtfsGeom::parse(b) else {
        return Ok(None);
    };
    // the disk is opened unbuffered: every read must be whole sectors through an
    // aligned buffer
    let mut read = |off: u64, buf: &mut [u8]| -> Result<(), String> {
        let mut a = d.buffer(buf.len());
        d.read_at(start + off, a.as_mut())?;
        buf.copy_from_slice(&a.as_mut()[..buf.len()]);
        if off == 0 {
            unmask(buf);
        }
        Ok(())
    };
    let Some((bm, clusters)) = crate::ntfs::raw_bitmap(&mut read, ss)? else {
        return Ok(None);
    };
    Ok(ntfs_extents(&geom, &bm, clusters, length, ss))
}

/// Check a requested move and build the initial journal.
pub fn plan(disk: u32, l: &Layout, sector: u64, pnum: u32, new_start: u64, max_chunk: u64) -> Result<Journal, String> {
    let p = l.parts.iter().find(|p| p.number == pnum).ok_or(format!("partition {pnum} not found"))?;
    if new_start == p.start {
        return Err("partition is already there".into());
    }
    if !new_start.is_multiple_of(sector) {
        return Err("target not sector aligned".into());
    }
    let end = new_start.checked_add(p.length).ok_or("target out of range")?;
    if new_start < l.usable_start || end > l.usable_end {
        return Err(format!("target {new_start}..{end} is outside the usable area"));
    }
    if let Some(q) = l.parts.iter().find(|q| q.number != p.number && new_start < q.start + q.length && q.start < end) {
        return Err(format!("target overlaps partition #{} ({}..{})", q.number, q.start, q.start + q.length));
    }
    if p.ptype == guid::MOVING {
        return Err("partition is marked MOVING: an earlier move is unfinished, use `resume`".into());
    }
    let distance = new_start.abs_diff(p.start);
    // Chunks never exceed the distance, so a chunk's destination never overlaps its own (or
    // any not-yet-copied) source; and they stay sector multiples for unbuffered I/O. Half
    // the distance is preferred to the full amount: a resume whose on-disk journal trailed
    // by one save then re-reads only source bytes still intact (the durable journal rename
    // is the real fix; this is the margin). Under two sectors there is no room for it.
    let cap = if distance >= 2 * sector { distance / 2 } else { distance };
    let chunk = distance.min(max_chunk).min(cap) / sector * sector;
    if chunk == 0 {
        return Err("chunk size below one sector".into());
    }
    Ok(Journal {
        disk,
        disk_guid: l.disk_guid,
        part_id: p.id,
        orig_type: p.ptype,
        old_start: p.start,
        new_start,
        length: p.length,
        chunk,
        phase: Phase::Hide,
        done: 0,
        // not decided yet: the disk's $Bitmap is only read once the volume is
        // locked + dismounted, in the Hide phase
        extents: None,
    })
}

/// Does the disk look like what the journal says it should?
fn check_state(j: &Journal, p: &Part) -> Result<(), String> {
    let at_old = p.start == j.old_start && p.length == j.length;
    let at_new = p.start == j.new_start && p.length == j.length && p.ptype == j.orig_type;
    let ok = match j.phase {
        Phase::Hide => at_old && (p.ptype == j.orig_type || p.ptype == guid::MOVING),
        Phase::Copy => at_old && p.ptype == guid::MOVING,
        Phase::Finish => (at_old && p.ptype == guid::MOVING) || at_new,
    };
    if ok {
        Ok(())
    } else {
        Err(format!(
            "disk state does not match journal (phase {}, partition at {} type {}); aborting",
            j.phase.as_str(),
            p.start,
            p.ptype.type_name()
        ))
    }
}

/// Run (or resume) a move until done. `progress(done, total)` is called after each
/// piece, where total is the bytes actually copied — the partition length for a full
/// copy, less when NTFS lets the move skip free clusters.
pub fn run<D: Dev, S: JournalStore>(
    d: &D,
    store: &mut S,
    mut j: Journal,
    crash_after: Option<u64>,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<(), String> {
    // The journal must describe this disk as it is now; otherwise we would copy blindly.
    let l = d.layout()?;
    if l.disk_guid != j.disk_guid {
        return Err(format!("journal belongs to a different disk ({}), refusing", l.disk_guid));
    }
    let p = l.find_id(&j.part_id).ok_or(format!(
        "partition {} not on disk {} (journal belongs to another disk or state)",
        j.part_id, j.disk
    ))?;
    check_state(&j, p)?;
    // The destination must still be free: another partition may have been created or grown
    // into it since the journal was written.
    let new_end = j.new_start + j.length;
    if let Some(q) = l.parts.iter().find(|q| q.id != j.part_id && j.new_start < q.start + q.length && q.start < new_end) {
        return Err(format!("destination {}..{} now overlaps partition #{}", j.new_start, new_end, q.number));
    }
    // Hold the volume locked + dismounted for the whole move: a retyped partition can still be
    // remounted (RAW) by Windows, which then rejects our raw writes into its range. Dismounted
    // also makes the volume quiescent: its NTFS allocation bitmap — which Windows will not hand
    // out on a locked volume — is reconstructed from the raw disk instead (see ntfs.rs).
    d.lock_volume(p.start, p.length)?;

    if j.phase == Phase::Hide {
        // (Re)build the copy list from the raw disk: nothing has been copied yet (Hide
        // journals always carry done = 0), so the partition bytes at old_start are the
        // intact source even when the partition is already MOVING — a crash may have hit
        // between a previous attempt's retype and this point, and the list a stored
        // journal carries could predate writes Windows made after remounting it. Only
        // past Hide does the list become fixed: the MOVING type protects the source and
        // done = 0 is durable, so from Copy on the journal's list is the one to finish.
        j.extents = read_extents(d, j.old_start, j.length)?;
        store.save(&j)?;
        if p.ptype != guid::MOVING {
            // retype so that Windows will not assign it a letter again, even after a crash / reboot
            d.set_part(&j.part_id, j.old_start, guid::MOVING)?;
        }
        // The type alone does not stop Windows mounting it: the next boot (or anything
        // that queries the volume) recognizes NTFS by its boot sector, finds the copied
        // part "corrupt" and repairs it — rewriting the backup boot sector over bytes the
        // copy already moved. Mask both boot sectors so no file system claims the source
        // while it is half moved; Finish restores them at the destination. Done before
        // Copy is durable, so an unmasked source never has a byte copied out of it.
        mask_boot(d, j.old_start, j.length)?;
        j.phase = Phase::Copy;
        store.save(&j)?;
    }

    if j.phase == Phase::Copy {
        copy(d, store, &mut j, crash_after, progress)?;
        j.phase = Phase::Finish;
        store.save(&j)?;
    }

    // Unmask the copied boot sectors before the GPT moves: once the entry starts at
    // new_start, Windows may mount the volume there at any moment and then refuses raw
    // writes into its range (an online move stopped at 100% with Win32 error 5, #103).
    // The one exception: a left move by length - 1 sector puts the destination's backup
    // on the very sector the GPT entry still starts at, and an NTFS boot sector there
    // would let Windows mount (and "repair") the moved-away source. That backup waits
    // for the GPT, and if the new volume got mounted first, it is locked (dismounted)
    // and written again. All idempotent: a resume in Finish may find any of it done.
    let ss = d.sector_size();
    let backup = j.new_start + j.length - ss;
    let early = backup != j.old_start;
    finish_boot_sector(d, &j, j.new_start)?;
    if early {
        finish_boot_sector(d, &j, backup)?;
    }
    d.flush()?;
    d.set_part(&j.part_id, j.new_start, j.orig_type)?;
    if !early && finish_boot_sector(d, &j, backup).is_err() {
        d.lock_volume(j.new_start, j.length)?;
        finish_boot_sector(d, &j, backup)?;
    }
    d.flush()?;
    store.remove()
}

fn copy<D: Dev, S: JournalStore>(
    d: &D,
    store: &mut S,
    j: &mut Journal,
    crash_after: Option<u64>,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<(), String> {
    let pieces = j.pieces();
    let total = j.copy_total();
    // `done` only ever advances whole pieces — every journal save follows a whole piece
    // write — so it must sit on a piece boundary. Anything else is a torn or hand-edited
    // journal, and guessing which part of a piece reached the disk risks skipping bytes.
    let mut acc = 0u64;
    let mut start_at = pieces.len();
    for (i, &(_, l)) in pieces.iter().enumerate() {
        if acc == j.done {
            start_at = i;
            break;
        }
        acc += l;
    }
    if start_at == pieces.len() && acc != j.done {
        return Err("journal's done is not on a copy boundary".into());
    }
    let mut buf = d.buffer(j.chunk as usize);
    let mut chunks = 0u64;
    for &(off, n) in &pieces[start_at..] {
        let b = &mut buf.as_mut()[..n as usize];
        d.read_at(j.old_start + off, b)?;
        d.write_at(j.new_start + off, b)?;
        // the piece must be on the media before the journal says so: a journal that
        // runs ahead of the data skips this piece on resume, and its source may
        // already be overwritten by then
        d.flush()?;
        j.done += n;
        store.save(j)?;
        chunks += 1;
        progress(j.done, total);
        if crash_after == Some(chunks) {
            return Err(SIMULATED_CRASH.into());
        }
    }
    Ok(())
}

/// NTFS boot sectors record the partition start ("hidden sectors", u32 at 0x1C). Windows does not
/// read it for data volumes (mount, chkdsk and Repair-Volume all accept a wrong value), but the
/// boot code of a BIOS-booted volume does. format writes the low 32 bits of the start LBA, so do
/// the same for both copies (`at` is one of them).
/// Also unmasks the boot sector `mask_boot` disguised (it arrives masked with the copy); a
/// BitLocker header only gets its signature back (its metadata offsets are volume-relative).
fn finish_boot_sector<D: Dev>(d: &D, j: &Journal, at: u64) -> Result<(), String> {
    let ss = d.sector_size();
    let lba32 = (j.new_start / ss) as u32;
    let mut buf = d.buffer(ss as usize);
    let b = &mut buf.as_mut()[..ss as usize];
    d.read_at(at, b)?;
    let was_masked = &b[3..11] == MASKED_FVE;
    unmask(b);
    if &b[3..11] == NTFS_OEM {
        b[0x1C..0x20].copy_from_slice(&lba32.to_le_bytes());
        d.write_at(at, b)?;
    } else if was_masked {
        d.write_at(at, b)?;
    }
    Ok(())
}

pub(crate) const NTFS_OEM: &[u8; 8] = b"NTFS    ";
/// Stands in for "NTFS    " in a moving partition's boot sectors: no file system
/// recognizes it, so Windows cannot mount (and "repair") the half-moved source.
pub const MASKED_OEM: &[u8; 8] = b"PARTMOVE";
/// Stands in for a BitLocker volume's "-FVE-FS-" the same way: with it Windows would
/// open the half-moved volume (and could auto-unlock and repair it).
pub const MASKED_FVE: &[u8; 8] = b"PARTMVFV";
/// (signature, its mask) for every volume header a move disguises
pub(crate) const MASKS: [(&[u8; 8], &[u8; 8]); 2] = [(NTFS_OEM, MASKED_OEM), (crate::bitlocker::FVE_SIGNATURE, MASKED_FVE)];

/// Replace the OEM ID of the NTFS or BitLocker boot sectors at the start and end of
/// the partition at `start` with its mask (other sectors are left alone);
/// idempotent, and flushed before returning.
fn mask_boot<D: Dev>(d: &D, start: u64, length: u64) -> Result<(), String> {
    let ss = d.sector_size();
    let mut buf = d.buffer(ss as usize);
    for at in [start, start + length - ss] {
        let b = &mut buf.as_mut()[..ss as usize];
        d.read_at(at, b)?;
        if let Some((_, m)) = MASKS.iter().find(|(s, _)| &b[3..11] == *s) {
            b[3..11].copy_from_slice(*m);
            d.write_at(at, b)?;
        }
    }
    d.flush()
}

/// A boot sector read back while it may be masked: what it says unmasked.
pub(crate) fn unmask(b: &mut [u8]) {
    if b.len() >= 11
        && let Some((s, _)) = MASKS.iter().find(|(_, m)| &b[3..11] == *m)
    {
        b[3..11].copy_from_slice(*s);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn journal(phase: Phase) -> Journal {
        Journal {
            disk: 0,
            disk_guid: Guid([1; 16]),
            part_id: Guid([2; 16]),
            orig_type: guid::BASIC_DATA,
            old_start: 1024,
            new_start: 4096,
            length: 2048,
            chunk: 512,
            phase,
            done: 0,
            extents: None,
        }
    }

    fn part(start: u64, length: u64, ptype: Guid) -> Part {
        Part { number: 2, start, length, ptype, id: Guid([2; 16]) }
    }

    #[test]
    fn check_state_table() {
        use Phase::*;
        let (data, mov, rec) = (guid::BASIC_DATA, guid::MOVING, guid::RECOVERY);
        // (phase, start, length, type, accepted)
        let cases = [
            (Hide, 1024, 2048, data, true),
            (Hide, 1024, 2048, mov, true),
            (Hide, 1024, 2048, rec, false),
            (Hide, 1536, 2048, data, false),
            (Hide, 1024, 2560, data, false),
            (Hide, 4096, 2048, data, false),
            (Copy, 1024, 2048, mov, true),
            (Copy, 1024, 2048, data, false),
            (Copy, 1024, 2560, mov, false),
            (Copy, 4096, 2048, mov, false),
            (Finish, 1024, 2048, mov, true),
            (Finish, 4096, 2048, data, true),
            (Finish, 1024, 2048, data, false), // table restored behind our back
            (Finish, 4096, 2048, mov, false),
            (Finish, 4096, 2560, data, false),
            (Finish, 4096, 2048, rec, false),
            (Finish, 1024, 2560, mov, false),
            (Finish, 2048, 2048, data, false),
        ];
        for (phase, start, length, ptype, ok) in cases {
            let r = check_state(&journal(phase), &part(start, length, ptype));
            assert_eq!(r.is_ok(), ok, "{phase:?} at {start} len {length} type {ptype}: {r:?}");
        }
    }

    #[test]
    fn production_chunk_is_16_mib() {
        assert_eq!(MAX_CHUNK, 16 * 1024 * 1024);
    }

    fn geom(clusters: u64, spc: u64) -> NtfsGeom {
        NtfsGeom {
            bytes_per_sector: 512,
            cluster_size: 512 * spc,
            total_sectors: clusters * spc,
        }
    }

    fn bitmap_of(used: &[u64], clusters: u64) -> Vec<u8> {
        let mut bm = vec![0u8; clusters.div_ceil(8) as usize];
        for &c in used {
            bm[(c / 8) as usize] |= 1 << (c % 8);
        }
        bm
    }

    #[test]
    fn ntfs_extents_covers_used_head_and_tail() {
        // 16 clusters of 1 sector, partition is 17 sectors: the tail is [8192, 8704)
        let bm = bitmap_of(&[0, 2, 3, 10], 16);
        let e = ntfs_extents(&geom(16, 1), &bm, 16, 17 * 512, 512).unwrap();
        // used {0,2,3,10} + head [0,512) + tail [8192,8704); gaps all < 1 MiB so 2..4 merge
        assert!(e.iter().all(|&(o, l)| o + l <= 17 * 512));
        for c in [0u64, 2, 3, 10] {
            assert!(e.iter().any(|&(o, l)| o <= c * 512 && c * 512 + 512 <= o + l), "cluster {c} not covered: {e:?}");
        }
        // the last sector (backup boot sector) is beyond the last cluster but covered
        assert!(e.iter().any(|&(o, l)| o <= 16 * 512 && 17 * 512 <= o + l), "tail not covered: {e:?}");
    }

    #[test]
    fn ntfs_extents_merges_small_gaps_only() {
        // used clusters with >= 1 MiB gaps on both sides survive as separate runs
        let e = ntfs_extents(&geom(64, 2048), &bitmap_of(&[0, 4, 8], 64), 64, 65u64 << 20, 512).unwrap();
        assert_eq!(e, vec![(0, 1 << 20), (4 << 20, 1 << 20), (8 << 20, 1 << 20), (64 << 20, 1 << 20)]);
    }

    #[test]
    fn ntfs_extents_escalates_merge_gap_to_fit() {
        // every third of 13000 1-MiB clusters used: 4334 runs > MAX_RUNS at the 1 MiB
        // gap, so the list is rebuilt with a wider gap and collapses to ~one run
        let g = geom(13000, 2048);
        let used: Vec<u64> = (0..13000).filter(|c| c % 3 == 0).collect();
        let e = ntfs_extents(&g, &bitmap_of(&used, 13000), 13000, 13001u64 << 20, 512).unwrap();
        assert!(e.len() <= 4, "{e:?}");
        for &c in &[0u64, 3, 12999] {
            assert!(e.iter().any(|&(o, l)| o <= c << 20 && (c + 1) << 20 <= o + l), "cluster {c}: {e:?}");
        }
    }

    #[test]
    fn ntfs_extents_refuses_when_in_doubt() {
        let g = geom(8, 1);
        let len = 17 * 512;
        assert_eq!(ntfs_extents(&g, &bitmap_of(&[0], 8), 0, len, 512), None, "zero clusters");
        // a bitmap long enough for 9, so only the cluster-count check can refuse it
        assert_eq!(ntfs_extents(&g, &bitmap_of(&[0], 16), 9, len, 512), None, "more clusters than the volume");
        assert_eq!(ntfs_extents(&g, &[], 8, len, 512), None, "short bitmap");
        assert_eq!(ntfs_extents(&g, &bitmap_of(&[0], 8), 8, 4 * 512, 512), None, "volume larger than partition");
        // all used clusters still copy through
        let all = ntfs_extents(&g, &bitmap_of(&(0..8).collect::<Vec<_>>(), 8), 8, len, 512).unwrap();
        let total: u64 = all.iter().map(|r| r.1).sum();
        assert!(total >= 8 * 512 + 512);
    }

    #[test]
    fn ntfs_extents_tail_and_last_sector() {
        // 1 MiB clusters, so merging (< 1 MiB gaps) cannot paper over a short tail run
        let g = geom(16, 2048);
        let mib = 1u64 << 20;
        // a 3 MiB tail past the last cluster is copied whole
        let e = ntfs_extents(&g, &bitmap_of(&[0], 16), 16, 19 * mib, 512).unwrap();
        assert_eq!(e, vec![(0, mib), (16 * mib, 3 * mib)]);
        // the volume fills the partition exactly: accepted, and the last sector (the
        // backup boot sector) is copied although its cluster is free
        let e = ntfs_extents(&g, &bitmap_of(&[0], 16), 16, 16 * mib, 512).unwrap();
        assert_eq!(e, vec![(0, mib), (16 * mib - 512, 512)]);
    }

    #[test]
    fn ntfs_extents_stops_at_the_first_gap_that_fits() {
        // MAX_RUNS + 1 single used clusters whose free gaps are one cluster wider than
        // the previous merge gap (so only gap `g` merges them), then one more used
        // cluster past a gap wider than `g`: a correct escalation stops at `g` and keeps
        // that last cluster a separate run; a larger gap would fold it in
        let mib = 1u64 << 20;
        for (prev, g) in [(1u64, 4u64), (4, 16), (16, 64)] {
            let step = prev + 2; // used cluster + (prev + 1) free clusters
            let mut used: Vec<u64> = (0..=MAX_RUNS as u64).map(|i| i * step).collect();
            let last = used[used.len() - 1] + g + 2;
            used.push(last);
            let clusters = last + 1;
            let e = ntfs_extents(&geom(clusters, 2048), &bitmap_of(&used, clusters), clusters, clusters * mib + 512, 512)
                .unwrap_or_else(|| panic!("gap {g} MiB: refused"));
            assert_eq!(e.len(), 2, "gap {g} MiB: {:?}", &e[..e.len().min(4)]);
            assert_eq!(e[1], (last * mib, mib + 512), "gap {g} MiB");
        }
    }

    /// A raw disk image for read_extents / mask_boot (no partition table).
    struct Img(std::cell::RefCell<Vec<u8>>);
    impl Dev for Img {
        type Buf = Vec<u8>;
        fn buffer(&self, len: usize) -> Vec<u8> {
            vec![0; len]
        }
        fn sector_size(&self) -> u64 {
            512
        }
        fn layout(&self) -> Result<Layout, String> {
            Err("no layout".into())
        }
        fn set_part(&self, _: &Guid, _: u64, _: Guid) -> Result<(), String> {
            Err("no layout".into())
        }
        fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<(), String> {
            buf.copy_from_slice(&self.0.borrow()[off as usize..off as usize + buf.len()]);
            Ok(())
        }
        fn write_at(&self, off: u64, buf: &[u8]) -> Result<(), String> {
            self.0.borrow_mut()[off as usize..off as usize + buf.len()].copy_from_slice(buf);
            Ok(())
        }
        fn lock_volume(&self, _: u64, _: u64) -> Result<(), String> {
            Ok(())
        }
    }

    #[test]
    fn read_extents_sees_through_a_masked_boot_sector() {
        // a Hide re-run after a crash finds the boot sectors already masked: the copy
        // list must come out the same, not silently fall back to a full copy
        let (clusters, start) = (256u64, 4096u64);
        let bm = bitmap_of(&(0..=16).chain([100, 255]).collect::<Vec<_>>(), clusters);
        let img = crate::ntfs::test_image(512, 1, clusters, &bm, &[(255, 1)], false);
        let length = img.len() as u64 + 512; // the backup boot sector's tail
        let mut disk = vec![0u8; (start + length) as usize];
        disk[start as usize..start as usize + img.len()].copy_from_slice(&img);
        let d = Img(std::cell::RefCell::new(disk));
        let plain = read_extents(&d, start, length).unwrap();
        assert!(plain.is_some(), "the test image did not parse");
        mask_boot(&d, start, length).unwrap();
        assert_ne!(&d.0.borrow()[start as usize + 3..start as usize + 11], NTFS_OEM, "not masked");
        assert_eq!(read_extents(&d, start, length).unwrap(), plain);
    }

    #[test]
    fn ntfs_extents_too_fragmented_falls_back() {
        // > MAX_RUNS runs even after 64 MiB-gap merging: a used 1 MiB cluster every
        // 65 free ones, so no merge gap ever brings two runs together
        let clusters = 66 * (MAX_RUNS as u64 + 4);
        let geom = geom(clusters, 2048); // 1 MiB clusters
        let used: Vec<u64> = (0..clusters).step_by(66).collect();
        assert_eq!(ntfs_extents(&geom, &bitmap_of(&used, clusters), clusters, clusters * geom.cluster_size + 4096, 512), None);
    }

    #[test]
    fn parse_extents_validates() {
        assert_eq!(parse_extents("0+512,1024+512", 4096), Some(vec![(0, 512), (1024, 512)]));
        assert_eq!(parse_extents("0+512,512+512", 4096), Some(vec![(0, 512), (512, 512)]), "adjacent ok");
        assert_eq!(parse_extents("", 4096), None);
        assert_eq!(parse_extents("abc", 4096), None);
        assert_eq!(parse_extents("1024+512,0+512", 4096), None, "unsorted");
        assert_eq!(parse_extents("0+1024,512+512", 4096), None, "overlap");
        assert_eq!(parse_extents("0+0", 4096), None, "zero length");
        assert_eq!(parse_extents("0+8192", 4096), None, "past the end");
        assert_eq!(parse_extents("4096+1", 4096), None, "past the end");
        // a start past the end must be refused before `len - o` is computed
        assert_eq!(parse_extents("8192+1", 4096), None, "start past the end");
        assert_eq!(parse_extents("0+4096", 4096), Some(vec![(0, 4096)]), "exactly the whole range");
        assert_eq!(parse_extents("0+512,3584+512", 4096), Some(vec![(0, 512), (3584, 512)]), "ends at len");
    }

    #[test]
    fn journal_extents_roundtrip() {
        let mut j = journal(Phase::Copy);
        j.extents = Some(vec![(0, 512), (1024, 512), (1536, 512)]);
        j.done = 512;
        assert_eq!(Journal::from_text(&j.to_text()), Ok(j));
    }

    #[test]
    fn journal_rejects_bad_extents_and_done() {
        let mut j = journal(Phase::Copy);
        j.extents = Some(vec![(0, 512), (1024, 512)]);
        let mut t = j.to_text();
        assert!(Journal::from_text(&t).is_ok());
        // done past the extents total
        t = t.replace("done=0", "done=2000");
        assert!(Journal::from_text(&t).is_err());
        // hand-edited extents that overlap
        t = t.replace("extents=0+512,1024+512", "extents=0+1024,512+512");
        assert!(Journal::from_text(&t).is_err());
        // a Hide journal never has done > 0
        let mut h = journal(Phase::Hide);
        h.done = 512;
        assert!(Journal::from_text(&h.to_text()).is_err());
    }

    #[test]
    fn journal_chunk_bound_is_the_move_distance() {
        // chunk == distance is the largest chunk plan() picks for a short move;
        // one sector more could clobber uncopied source on a re-copy
        let mut j = journal(Phase::Copy);
        j.chunk = j.old_start.abs_diff(j.new_start);
        assert_eq!(Journal::from_text(&j.to_text()), Ok(j.clone()));
        j.chunk += 1;
        assert!(Journal::from_text(&j.to_text()).is_err());
        j.chunk = 0;
        assert!(Journal::from_text(&j.to_text()).is_err());
    }

    #[test]
    fn pieces_order_and_split() {
        let mut j = journal(Phase::Copy); // right move, chunk 512, length 2048
        assert_eq!(j.pieces(), vec![(1536, 512), (1024, 512), (512, 512), (0, 512)]);
        j.new_start = 512; // left move
        assert_eq!(j.pieces(), vec![(0, 512), (512, 512), (1024, 512), (1536, 512)]);
        // sparse: right move emits each run end-first, runs in descending order
        j.new_start = 4096;
        j.extents = Some(vec![(0, 768), (1536, 512)]);
        assert_eq!(j.pieces(), vec![(1536, 512), (256, 512), (0, 256)]);
        assert_eq!(j.copy_total(), 768 + 512);
        j.new_start = 512;
        assert_eq!(j.pieces(), vec![(0, 512), (512, 256), (1536, 512)]);
    }
}
