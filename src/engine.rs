//! The move itself, independent of Win32: planning, the journal, the crash-safe copy loop.
//! spec/PartMove.tla models `run`; tests/pbt.rs drives it against an in-memory disk with
//! injected crashes.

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
    /// bytes already copied (from the end when moving right, from the start when moving left)
    pub done: u64,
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
        let j = Journal {
            disk: u32::try_from(num("disk")?).map_err(|_| "bad disk")?,
            disk_guid: guid("disk_guid")?,
            part_id: guid("part_id")?,
            orig_type: guid("orig_type")?,
            old_start: num("old_start")?,
            new_start: num("new_start")?,
            length: num("length")?,
            chunk: num("chunk")?,
            phase,
            done: num("done")?,
        };
        if j.chunk == 0 || j.chunk > j.old_start.abs_diff(j.new_start) || j.done > j.length {
            return Err("journal values out of range".into());
        }
        Ok(j)
    }
}

/// Check a requested move and build the initial journal.
pub fn plan(disk: u32, l: &Layout, sector: u64, pnum: u32, new_start: u64, max_chunk: u64) -> Result<Journal, String> {
    let p = l.parts.iter().find(|p| p.number == pnum).ok_or(format!("partition {pnum} not found"))?;
    if new_start == p.start {
        return Err("partition is already there".into());
    }
    if new_start % sector != 0 {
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

/// Run (or resume) a move until done. `progress(done, length)` is called after each chunk.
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
    // remounted (RAW) by Windows, which then rejects our raw writes into its range.
    d.lock_volume(p.start, p.length)?;

    if j.phase == Phase::Hide {
        store.save(&j)?;
        if p.ptype != guid::MOVING {
            // retype so that Windows will not mount it again, even after a crash / reboot
            d.set_part(&j.part_id, j.old_start, guid::MOVING)?;
        }
        j.phase = Phase::Copy;
        store.save(&j)?;
    }

    if j.phase == Phase::Copy {
        copy(d, store, &mut j, crash_after, progress)?;
        j.phase = Phase::Finish;
        store.save(&j)?;
    }

    fix_ntfs_hidden_sectors(d, &j)?;
    // idempotent: may already be done if we crashed right after it last time
    d.set_part(&j.part_id, j.new_start, j.orig_type)?;
    store.remove()
}

fn copy<D: Dev, S: JournalStore>(
    d: &D,
    store: &mut S,
    j: &mut Journal,
    crash_after: Option<u64>,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<(), String> {
    let right = j.new_start > j.old_start;
    let mut buf = d.buffer(j.chunk as usize);
    let mut chunks = 0u64;
    while j.done < j.length {
        let n = j.chunk.min(j.length - j.done);
        // Moving right copies from the end, moving left from the start; n <= distance, so a
        // chunk's write never touches source bytes not yet copied (re-running it is safe).
        let off = if right { j.length - j.done - n } else { j.done };
        let b = &mut buf.as_mut()[..n as usize];
        d.read_at(j.old_start + off, b)?;
        d.write_at(j.new_start + off, b)?;
        j.done += n;
        store.save(j)?;
        chunks += 1;
        progress(j.done, j.length);
        if crash_after == Some(chunks) {
            return Err(SIMULATED_CRASH.into());
        }
    }
    Ok(())
}

/// NTFS boot sectors record the partition start ("hidden sectors", u32 at 0x1C). Windows does not
/// read it for data volumes (mount, chkdsk and Repair-Volume all accept a wrong value), but the
/// boot code of a BIOS-booted volume does. format writes the low 32 bits of the start LBA, so do
/// the same for both copies.
fn fix_ntfs_hidden_sectors<D: Dev>(d: &D, j: &Journal) -> Result<(), String> {
    let ss = d.sector_size();
    let lba32 = (j.new_start / ss) as u32;
    let mut buf = d.buffer(ss as usize);
    for at in [j.new_start, j.new_start + j.length - ss] {
        let b = &mut buf.as_mut()[..ss as usize];
        d.read_at(at, b)?;
        if &b[3..11] == b"NTFS    " {
            b[0x1C..0x20].copy_from_slice(&lba32.to_le_bytes());
            d.write_at(at, b)?;
        }
    }
    Ok(())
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
}
