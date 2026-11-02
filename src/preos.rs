//! PreOS execution (issue #14): operations on volumes a running Windows cannot
//! lock (C: itself) run inside a WinRE-derived image booted once through a
//! temporary BCD entry. This module is the Win32-free half: the queue/journal/
//! result file formats, where those files may live, and the move-only composite
//! runner. Everything that talks to DISM, bcdedit, reagentc or volumes lives in
//! thin wrappers in win.rs / main.rs.
//!
//! Files, under `\disk-manage\preos` on the chosen storage partition:
//!
//! - `queue.txt`: the confirmed operation — the composite journal's initial
//!   state (`kind=preos`, move steps only in v1) plus a `sha256=` line over the
//!   body. Written once by the host, never mutated: it is the user-consented
//!   plan, and tampering is caught by the hash, by the strict parser and by the
//!   GUID/offset/length validation against the live layout.
//! - `journal.txt`: the same format, carrying progress (`done`, the embedded
//!   engine journal of the in-flight move). Created by `preos-run`, updated per
//!   chunk like every other journal, removed when the run completes.
//! - `result.txt`: `kind=result` — what happened (status, time, steps, message)
//!   for the host's `preos --status`.
//!
//! The old invariant "the journal lives on a different disk" is relaxed for this
//! use: on a single-disk machine moving C: leaves no other disk. The queue and
//! its journal may sit on the modified disk when their partition is disjoint
//! from every byte range the operation writes — chosen in the order ESP,
//! recovery partition, data partition, another disk — and that disjointness is
//! verified both when the queue is written and again at PreOS start.

use crate::alloc::{self, AllocJournal, Step};
use crate::engine::{self, Dev, Layout, Part};
use crate::guid::{self, Guid};
use std::fmt::Write as _;

/// Volume-relative directory holding the queue, journal and result.
pub const DIR: &str = r"disk-manage\preos";
pub const QUEUE_FILE: &str = "queue.txt";
pub const JOURNAL_FILE: &str = "journal.txt";
pub const RESULT_FILE: &str = "result.txt";
/// PreOS's own trail (start/resume point, progress, result) — nothing else
/// records where an interrupted run stood; `preos --status` prints it.
pub const LOG_FILE: &str = "run.log";
/// How many times PreOS has booted for the current run (a plain number). Each
/// boot counts itself before re-arming, so a run that keeps dying cannot loop.
pub const BOOTS_FILE: &str = "boots.txt";
/// PreOS boots one run may take without a person stepping in: the host's arm
/// gives the first, PreOS's own re-arm the rest (spec/PreOS.tla MaxBoots).
pub const MAX_BOOTS: u32 = 3;
/// Written by the host when the queued move is the running Windows' own C:: that
/// partition's GUID. PreOS pins the boot default to itself around that step (#63).
pub const SYSTEM_FILE: &str = "system.txt";
/// The {bootmgr} default PreOS replaced while C: is in flight (a `{guid}`), to put
/// back when the step is done, when the run ends either way, or by the host.
pub const PIN_FILE: &str = "default.txt";
/// Name of the staged WIM on its partition (ramdisk path in the BCD entry).
pub const WIM_NAME: &str = "preos.wim";
/// Where the host staged the image: `<disk guid> <partition guid> <volume-relative path>`.
/// A run that ends ok deletes that file (#75): it may sit on the user's data partition.
pub const IMAGE_FILE: &str = "image.txt";
/// The only volume-relative paths preos_stage_wim writes the image to — and so the only
/// files an image.txt can make PreOS delete, whatever the file says.
pub const IMAGE_PATHS: [&str; 2] = [r"\Recovery\disk-manage\preos.wim", r"\disk-manage\preos.wim"];

/// image.txt for an image at `path` on partition `part` of disk `disk`.
pub fn image_ref(disk: &Guid, part: &Guid, path: &str) -> String {
    format!("{disk} {part} {path}\n")
}

/// Parse image.txt: None unless both GUIDs parse and the path is one of IMAGE_PATHS.
pub fn parse_image_ref(text: &str) -> Option<(Guid, Guid, &'static str)> {
    let mut it = text.trim().splitn(3, ' ');
    let disk = Guid::parse(it.next()?)?;
    let part = Guid::parse(it.next()?)?;
    let path = it.next()?.trim();
    let path = IMAGE_PATHS.iter().find(|p| p.eq_ignore_ascii_case(path))?;
    Some((disk, part, path))
}
/// `bcdedit /copy /d` description of the one-shot boot entry.
pub const BCD_DESC: &str = "disk-manage PreOS";
/// What the staged image is injected with so its boot runs `partmove
/// preos-run`: winpeshl.ini's [LaunchApps] first, startnet.cmd as the fallback
/// when winpeshl.ini is ignored, and `wpeutil reboot` so a dead end returns to
/// Windows instead of stranding the boot in a shell. The literal bytes are
/// part of the format — the staging refactor must not change them.
pub const WINPESHL_INI: &str = "[LaunchApps]\r\nX:\\partmove.exe, preos-run\r\n";
pub const STARTNET_CMD: &str = "@echo off\r\nX:\\partmove.exe preos-run\r\nwpeutil reboot\r\n";

/// The durable queue/journal record. `steps` is v1-scoped to `Step::Move` only
/// (Shrink/Extend/Winre* need a live Windows). `done` counts finished steps;
/// while a move runs, `inner` is that move's engine journal — same contract as
/// the allocate composite, so progress, crash and resume all reuse it.
#[derive(Clone, Debug)]
pub struct Journal {
    /// the disk number as seen when the queue was written (display only; the
    /// GUID is the binding — numbers shift between boots)
    pub disk: u32,
    pub disk_guid: Guid,
    /// random id minted at queue time; the progress journal must carry the same
    /// one or it belongs to an older reservation
    pub id: Guid,
    pub steps: Vec<Step>,
    pub done: usize,
    pub inner: Option<engine::Journal>,
}

/// Persistence for the journal file (like `engine::JournalStore`/`alloc::AllocStore`
/// for the other record kinds).
pub trait Store {
    fn save(&mut self, j: &Journal) -> Result<(), String>;
    /// The whole operation finished; the journal file goes away.
    fn remove(&mut self) -> Result<(), String>;
}

impl Journal {
    /// The queue's initial state: every step pending, no move in flight.
    pub fn initial(disk: u32, disk_guid: Guid, id: Guid, steps: Vec<Step>) -> Journal {
        Journal { disk, disk_guid, id, steps, done: 0, inner: None }
    }

    /// The body text (everything the hash covers).
    pub fn to_text(&self) -> String {
        let mut s = String::new();
        let _ = writeln!(s, "kind=preos");
        let _ = writeln!(s, "disk={}", self.disk);
        let _ = writeln!(s, "disk_guid={}", self.disk_guid);
        let _ = writeln!(s, "id={}", self.id);
        let _ = writeln!(s, "done={}", self.done);
        let _ = writeln!(s, "steps={}", self.steps.len());
        for (i, step) in self.steps.iter().enumerate() {
            let _ = writeln!(s, "s{i}={}", alloc::step_text(step));
        }
        if let Some(j) = &self.inner {
            let _ = write!(s, "inner={}:{}:{}", alloc::phase_tag(j.phase), j.chunk, j.done);
            if let Some(e) = &j.extents {
                let _ = write!(s, ":{}", engine::extents_text(e));
            }
            let _ = writeln!(s);
        }
        s
    }

    /// Body + the `sha256=` trailer line — the on-disk form of both queue.txt
    /// and journal.txt (progress writes re-sign, so a torn or edited file is
    /// always caught before a byte is written to a disk).
    pub fn to_signed(&self) -> String {
        let body = self.to_text();
        format!("{body}sha256={}\n", sha256_hex(body.as_bytes()))
    }

    pub fn from_text(text: &str) -> Result<Journal, String> {
        let mut kind = None;
        let mut disk = None;
        let mut disk_guid = None;
        let mut id = None;
        let mut done = None;
        let mut nsteps = None;
        let mut raw_steps: Vec<(usize, String)> = Vec::new();
        let mut inner = None;
        for line in text.lines() {
            if let Some((k, v)) = line.split_once('=') {
                match k {
                    "kind" => kind = Some(v.to_string()),
                    "disk" => disk = Some(v.parse::<u32>().map_err(|_| "journal: bad disk".to_string())?),
                    "disk_guid" => disk_guid = Some(Guid::parse(v).ok_or("journal: bad disk_guid")?),
                    "id" => id = Some(Guid::parse(v).ok_or("journal: bad id")?),
                    "done" => done = Some(v.parse::<usize>().map_err(|_| "journal: bad done".to_string())?),
                    "steps" => nsteps = Some(v.parse::<usize>().map_err(|_| "journal: bad steps".to_string())?),
                    "inner" => inner = Some(v.to_string()),
                    _ => {
                        if let Some(rest) = k.strip_prefix('s')
                            && let Ok(i) = rest.parse::<usize>()
                        {
                            raw_steps.push((i, v.to_string()));
                        }
                    }
                }
            }
        }
        if kind.as_deref() != Some("preos") {
            return Err("not a preos journal".into());
        }
        let (disk, disk_guid, id, done, nsteps) = match (disk, disk_guid, id, done, nsteps) {
            (Some(a), Some(b), Some(c), Some(d), Some(e)) => (a, b, c, d, e),
            _ => return Err("journal: missing fields".into()),
        };
        if nsteps == 0 || raw_steps.len() != nsteps || done > nsteps {
            return Err("journal: inconsistent steps".into());
        }
        raw_steps.sort_by_key(|(i, _)| *i);
        let mut steps = Vec::new();
        for (want, (i, v)) in raw_steps.iter().enumerate() {
            if *i != want {
                return Err("journal: non-sequential steps".into());
            }
            steps.push(alloc::parse_step(v).ok_or("journal: bad step")?);
        }
        // the host-side steps have no PreOS implementation — Resize-Partition,
        // reagentc and VSS do not exist there. Refuse them outright so a queue
        // can never ask for one.
        if steps.iter().any(|s| !matches!(s, Step::Move { .. })) {
            return Err("journal: holds a step PreOS cannot run".into());
        }
        let inner = match inner {
            None => None,
            Some(s) => {
                // an in-flight move is only valid on the step about to run
                let step = steps.get(done).ok_or("journal: inner past the last step")?;
                let Step::Move { part, orig_type, from, to, length, .. } = *step else {
                    return Err("journal: inner on a non-move step".into());
                };
                let mut it = s.split(':');
                let phase = it.next().and_then(alloc::parse_phase).ok_or("journal: bad inner phase")?;
                let chunk: u64 = it.next().and_then(|v| v.parse().ok()).ok_or("journal: bad inner chunk")?;
                let cdone: u64 = it.next().and_then(|v| v.parse().ok()).ok_or("journal: bad inner done")?;
                let extents = match it.next() {
                    None | Some("") => None,
                    Some(v) => Some(engine::parse_extents(v, length).ok_or("journal: bad inner")?),
                };
                let j = engine::Journal {
                    disk,
                    disk_guid,
                    part_id: part,
                    orig_type,
                    old_start: from,
                    new_start: to,
                    length,
                    chunk,
                    phase,
                    done: cdone,
                    extents,
                };
                if it.next().is_some()
                    || chunk == 0
                    || cdone > j.copy_total()
                    // abs_diff: for a left move (to < from) `to - from` wrapped past the check
                    || chunk > to.abs_diff(from)
                    || (phase == engine::Phase::Hide && cdone > 0)
                {
                    return Err("journal: bad inner".into());
                }
                Some(j)
            }
        };
        Ok(Journal { disk, disk_guid, id, steps, done, inner })
    }

    /// Parse the signed on-disk form: the `sha256=` trailer must be the last
    /// line and match the body byte-for-byte before the body is even looked at.
    pub fn from_signed(text: &str) -> Result<Journal, String> {
        let (body, sig) = text.rsplit_once("sha256=").ok_or("queue has no sha256 line")?;
        if !body.ends_with('\n') {
            return Err("queue: sha256 line is not on its own line".into());
        }
        let sig = sig.trim_end();
        if sig.len() != 64 || !sig.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("queue: bad sha256 line".into());
        }
        if !sig.eq_ignore_ascii_case(&sha256_hex(body.as_bytes())) {
            return Err("queue: sha256 mismatch (the file is corrupt or was edited)".into());
        }
        Journal::from_text(body)
    }

    /// The same state as an allocate composite journal (the runner is shared).
    /// size/target/donor are allocate's fields, meaningless here.
    fn as_alloc(&self) -> AllocJournal {
        AllocJournal {
            disk: self.disk,
            disk_guid: self.disk_guid,
            size: 0,
            target: Guid([0; 16]),
            donor: Guid([0; 16]),
            steps: self.steps.clone(),
            done: self.done,
            inner: self.inner.clone(),
        }
    }

    fn from_alloc(a: &AllocJournal, id: Guid) -> Journal {
        Journal { disk: a.disk, disk_guid: a.disk_guid, id, steps: a.steps.clone(), done: a.done, inner: a.inner.clone() }
    }

    /// The pre-flight check run both when the queue is written and again before
    /// the first PreOS write: the record must describe this disk exactly —
    /// every partition GUID present, done steps already at their destination,
    /// pending steps still at their source (or already finished behind the
    /// record's back). The engine repeats the checks per step; this refuses a
    /// stale queue before anything is written.
    pub fn validate(&self, l: &Layout) -> Result<(), String> {
        if l.disk_guid != self.disk_guid {
            return Err(format!("queue belongs to a different disk ({}); refusing", l.disk_guid));
        }
        if self.done > self.steps.len() {
            return Err("journal: done beyond steps".into());
        }
        for (i, s) in self.steps.iter().enumerate() {
            let Step::Move { num, part, orig_type, from, to, length } = *s else {
                return Err("journal: holds a step PreOS cannot run".into());
            };
            let p = l.find_id(&part).ok_or_else(|| format!("queued partition #{num} is gone; refusing"))?;
            let at_to = p.start == to && p.length == length && p.ptype == orig_type;
            if i < self.done {
                if !at_to {
                    return Err(format!("move #{num} is recorded done but partition #{num} is not at {to}; refusing"));
                }
            } else if self.inner.is_some() && i == self.done {
                // the in-flight move: the engine validates the inner journal itself
            } else {
                // MOVING at the source is this move's own interrupted state — the
                // queue itself carries no inner journal to check it against, the
                // resume journal does (and the engine re-validates it)
                let at_from = p.start == from && p.length == length && (p.ptype == orig_type || p.ptype == guid::MOVING);
                if !at_from && !at_to {
                    return Err(format!(
                        "partition #{num} is at {} ({} bytes, type {}), the queue expects {} ({} bytes); refusing",
                        p.start,
                        p.length,
                        p.ptype.type_name(),
                        from,
                        length
                    ));
                }
            }
        }
        Ok(())
    }

    /// The journal to start from: `saved` (journal.txt's contents) when it
    /// belongs to this queue, else the queue's initial state. The id binds
    /// progress to the plan — a journal left by an older reservation is refused.
    pub fn resume_from(&self, saved: Option<&str>) -> Result<Journal, String> {
        match saved {
            None => Ok(self.clone()),
            Some(t) => {
                let j = Journal::from_signed(t)?;
                if j.id != self.id {
                    return Err("journal.txt belongs to an older queue; refusing".into());
                }
                Ok(j)
            }
        }
    }

    /// Byte ranges the still-pending steps write: each move covers
    /// [min(from,to), max(from,to)+length). The queue/journal partition and the
    /// ESP/MSR refusal are checked against these.
    pub fn written_ranges(&self) -> Vec<(u64, u64)> {
        write_ranges(&self.steps[self.done.min(self.steps.len())..])
    }
}

/// Byte ranges a step list writes (see `Journal::written_ranges`).
pub fn write_ranges(steps: &[Step]) -> Vec<(u64, u64)> {
    steps
        .iter()
        .filter_map(|s| match s {
            Step::Move { from, to, length, .. } => {
                let lo = (*from).min(*to);
                Some((lo, from.max(to) + length - lo))
            }
            _ => None,
        })
        .collect()
}

/// Whether `[start, start+len)` intersects any of the write ranges.
pub fn overlaps(writes: &[(u64, u64)], start: u64, len: u64) -> bool {
    writes.iter().any(|&(s, l)| start < s + l && s < start + len)
}

/// The ESP or MSR partition a write would land on, if any. Queued operations may
/// never write either (v1 keeps the ESP as a guaranteed safe place for the queue
/// itself, so an op that touches it is refused rather than relocated).
pub fn system_part<'a>(l: &'a Layout, writes: &[(u64, u64)]) -> Option<&'a Part> {
    l.parts.iter().find(|p| (p.ptype == guid::EFI || p.ptype == guid::MSR) && overlaps(writes, p.start, p.length))
}

/// Which filesystem class a GPT type GUID gives a partition, for the storage
/// preference order (design 決定事項 3).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Class {
    Esp,
    Recovery,
    Data,
}

impl Class {
    pub fn of(t: &Guid) -> Option<Class> {
        match *t {
            guid::EFI => Some(Class::Esp),
            guid::RECOVERY => Some(Class::Recovery),
            guid::BASIC_DATA => Some(Class::Data),
            _ => None,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            Class::Esp => "esp",
            Class::Recovery => "recovery",
            Class::Data => "data",
        }
    }
}

/// A partition that could hold the queue/journal directory.
#[derive(Clone, Debug)]
pub struct Site {
    /// the disk's PhysicalDrive number as the caller enumerated it
    pub disk: u32,
    /// that disk's GPT GUID (the number can differ on the next boot)
    pub disk_guid: Guid,
    pub class: Class,
    pub part_id: Guid,
    pub number: u32,
    pub start: u64,
    pub length: u64,
}

/// ESP < recovery < data on the operation disk; another disk always after all of
/// them (design order), deterministically by disk number then class.
fn rank(op_disk: u32, s: &Site) -> (usize, u32, usize) {
    let cls = match s.class {
        Class::Esp => 0,
        Class::Recovery => 1,
        Class::Data => 2,
    };
    if s.disk == op_disk { (0, 0, cls) } else { (1, s.disk, cls) }
}

/// The preferred queue site: the lowest-ranked candidate whose byte range no
/// write touches. `None` means the operation cannot be queued (every writable
/// partition is itself a write target).
pub fn pick<'a>(op_disk: u32, writes: &[(u64, u64)], sites: &'a [Site]) -> Option<&'a Site> {
    sites.iter().filter(|s| !overlaps(writes, s.start, s.length)).min_by_key(|s| rank(op_disk, s))
}

/// result.txt: what a PreOS run recorded for the host to report (`preos
/// --status` reads it back).
#[derive(Clone, Debug, PartialEq)]
pub struct Outcome {
    /// the queue's id, so a stale result cannot be mistaken for a new queue's
    pub id: Guid,
    pub ok: bool,
    /// UTC, ISO-8601
    pub time: String,
    pub steps_done: usize,
    pub steps_total: usize,
    pub message: String,
}

impl Outcome {
    pub fn to_text(&self) -> String {
        let mut s = String::new();
        let _ = writeln!(s, "kind=result");
        let _ = writeln!(s, "id={}", self.id);
        let _ = writeln!(s, "status={}", if self.ok { "ok" } else { "error" });
        let _ = writeln!(s, "time={}", self.time);
        let _ = writeln!(s, "steps_done={}", self.steps_done);
        let _ = writeln!(s, "steps_total={}", self.steps_total);
        // a message is one line; the file stays key=value either way
        let _ = writeln!(s, "message={}", self.message.replace(['\r', '\n'], " "));
        s
    }

    pub fn from_text(text: &str) -> Result<Outcome, String> {
        let get = |k: &str| -> Result<&str, String> {
            text.lines()
                .find_map(|l| l.strip_prefix(k).and_then(|r| r.strip_prefix('=')))
                .ok_or(format!("result missing {k}"))
        };
        if get("kind")? != "result" {
            return Err("not a result file".into());
        }
        let num = |k: &str| get(k)?.parse::<usize>().map_err(|_| format!("bad {k}"));
        Ok(Outcome {
            id: Guid::parse(get("id")?).ok_or("bad id")?,
            ok: match get("status")? {
                "ok" => true,
                "error" => false,
                _ => return Err("bad status".into()),
            },
            time: get("time")?.to_string(),
            steps_done: num("steps_done")?,
            steps_total: num("steps_total")?,
            message: get("message").unwrap_or("").to_string(),
        })
    }
}

/// Whether journal.txt (its text, if the file exists) has a move in flight: a
/// partition then sits MOVING with masked boot sectors, and only that embedded
/// engine journal knows where its copy stands. A journal that does not verify
/// counts as in flight — never guess that deleting it is harmless.
pub fn move_in_flight(journal: Option<&str>) -> bool {
    journal.is_some_and(|t| Journal::from_signed(t).map_or(true, |j| j.inner.is_some()))
}

/// `preos --cancel` removes the whole queue directory, journal included: refused
/// while a move is in flight (that would strand the partition; spec/PreOS.tla
/// NoOrphanMove). Re-arming and finishing the run is the way out.
pub fn cancel_refusal(journal: Option<&str>) -> Option<&'static str> {
    move_in_flight(journal).then_some(
        "a queued move is half done: its partition stays hidden until the PreOS run finishes it, and \
         cancelling would delete the journal that knows where the copy stands. `partmove preos --rearm` and \
         restart to finish it",
    )
}

/// PreOS start: (this boot's number, re-arm the next boot?) from boots.txt.
/// A power loss mid-run then boots straight back into PreOS — the only way an
/// interrupted C: move resumes without the WinPE media, since Windows cannot
/// start from a half-moved C:. Boot MAX_BOOTS no longer re-arms; an unreadable
/// count is treated as the limit (never loop on a file we cannot trust).
pub fn next_boot(saved: Option<&str>) -> (u32, bool) {
    let before = match saved {
        None => 0,
        Some(t) => t.trim().parse::<u32>().unwrap_or(MAX_BOOTS),
    };
    let this = before.saturating_add(1);
    (this, this < MAX_BOOTS)
}

/// `preos --rearm`: Ok(false) = arm again (no result yet: an interrupted run);
/// Ok(true) = arm after removing result.txt — a failed run that left a move in
/// flight must be finishable, since --cancel refuses it.
pub fn rearm_plan(result: Option<&Outcome>, journal: Option<&str>) -> Result<bool, String> {
    match result {
        None => Ok(false),
        Some(r) if !r.ok && move_in_flight(journal) => Ok(true),
        Some(_) => Err("the queued run already wrote a result; nothing to rearm".into()),
    }
}

/// `%ProgramData%\disk-manage\preos-state.txt`: where the host put the queue and
/// the staged image and which BCD entry it created, so `preos --status` /
/// `--cancel` find them again after a reboot. Partitions are identified by GUID
/// plus byte offset — disk numbers can change across boots.
#[derive(Clone, Debug)]
pub struct HostState {
    /// partition GUID + byte range of the partition holding \disk-manage\preos
    pub queue_part: Guid,
    pub queue_disk_guid: Guid,
    pub queue_start: u64,
    pub queue_length: u64,
    /// where the staged preos.wim lives: partition identity + volume-relative path
    pub wim_disk_guid: Guid,
    pub wim_part: Guid,
    pub wim_start: u64,
    pub wim_path: String,
    /// {guid} of the BCD entry `bcdedit /copy` made ("" before it exists)
    pub bcd: String,
}

impl HostState {
    pub fn to_text(&self) -> String {
        let mut s = String::new();
        let _ = writeln!(s, "kind=preos-host");
        let _ = writeln!(s, "queue_part={}", self.queue_part);
        let _ = writeln!(s, "queue_disk_guid={}", self.queue_disk_guid);
        let _ = writeln!(s, "queue_start={}", self.queue_start);
        let _ = writeln!(s, "queue_length={}", self.queue_length);
        let _ = writeln!(s, "wim_disk_guid={}", self.wim_disk_guid);
        let _ = writeln!(s, "wim_part={}", self.wim_part);
        let _ = writeln!(s, "wim_start={}", self.wim_start);
        let _ = writeln!(s, "wim_path={}", self.wim_path);
        let _ = writeln!(s, "bcd={}", self.bcd);
        s
    }

    pub fn from_text(text: &str) -> Result<HostState, String> {
        let get = |k: &str| -> Result<&str, String> {
            text.lines()
                .find_map(|l| l.strip_prefix(k).and_then(|r| r.strip_prefix('=')))
                .ok_or(format!("state missing {k}"))
        };
        if get("kind")? != "preos-host" {
            return Err("not a preos state file".into());
        }
        let num = |k: &str| get(k)?.parse::<u64>().map_err(|_| format!("bad {k}"));
        let guid = |k: &str| Guid::parse(get(k)?).ok_or(format!("bad {k}"));
        Ok(HostState {
            queue_part: guid("queue_part")?,
            queue_disk_guid: guid("queue_disk_guid")?,
            queue_start: num("queue_start")?,
            queue_length: num("queue_length")?,
            wim_disk_guid: guid("wim_disk_guid")?,
            wim_part: guid("wim_part")?,
            wim_start: num("wim_start")?,
            wim_path: get("wim_path")?.to_string(),
            bcd: get("bcd")?.to_string(),
        })
    }
}

/// alloc::Ops unreachable by construction (move-only queues); keeps the shared
/// runner total even on a hand-written step list that slipped past the parser.
struct NoOps;

impl alloc::Ops for NoOps {
    fn resize(&mut self, _: &Guid, _: u64) -> Result<(), String> {
        Err("Resize-Partition is not available in PreOS".into())
    }
    fn winre(&mut self, _: bool, _: u32) -> Result<(), String> {
        Err("reagentc is not available in PreOS".into())
    }
}

/// The AllocStore the shared runner sees: every composite save lands back as the
/// PreOS journal (id re-attached, the format kept self-contained).
struct StoreShim<'a, S: Store> {
    store: &'a mut S,
    id: Guid,
}

impl<S: Store> alloc::AllocStore for StoreShim<'_, S> {
    fn save(&mut self, j: &AllocJournal) -> Result<(), String> {
        self.store.save(&Journal::from_alloc(j, self.id))
    }
    fn remove(&mut self) -> Result<(), String> {
        self.store.remove()
    }
}

/// Run (or resume) the queued moves through the shared composite runner: journal
/// GUID checks, per-step crash safety and the engine's chunked copy are exactly
/// `alloc::run`'s — only the host-delegated steps are absent (a move-only queue
/// never reaches `ops`).
pub fn run<D: Dev, S: Store>(
    d: &D,
    store: &mut S,
    j: &Journal,
    crash: alloc::Crash,
    on_step: &mut dyn FnMut(u32, &Step, bool),
    on_progress: &mut dyn FnMut(u64, u64, u64),
) -> Result<(), String> {
    if j.steps.iter().any(|s| !matches!(s, Step::Move { .. })) {
        return Err("journal: holds a step PreOS cannot run".into());
    }
    let mut shim = StoreShim { store, id: j.id };
    let mut ops = NoOps;
    alloc::run(d, &mut shim, &mut ops, j.as_alloc(), crash, on_step, on_progress)
}

/// Seconds since the Unix epoch as `YYYY-MM-DDThh:mm:ssZ` (for result.txt).
/// Howard Hinnant's civil-from-days; no system call so the format is testable.
pub fn iso8601(secs: u64) -> String {
    let days = (secs / 86400) as i64;
    let rem = secs % 86400;
    // days since 1970-01-01 -> (y, m, d)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

// --- SHA-256 (FIPS 180-4). Self-contained so the signed queue is checkable in
// the Win32-free core — the same bytes are hashed on the host and in PreOS.

const K256: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98,
    0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786,
    0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8,
    0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13,
    0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819,
    0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a,
    0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
    0xc67178f2,
];

/// Streaming SHA-256: `update` any number of times, then `finish`.
#[derive(Clone)]
pub struct Sha256 {
    h: [u32; 8],
    buf: [u8; 64],
    fill: usize,
    len: u64,
}

impl Default for Sha256 {
    fn default() -> Self {
        Sha256 {
            h: [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19],
            buf: [0; 64],
            fill: 0,
            len: 0,
        }
    }
}

impl Sha256 {
    pub fn update(&mut self, mut data: &[u8]) {
        self.len = self.len.wrapping_add(data.len() as u64);
        if self.fill > 0 {
            let n = (64 - self.fill).min(data.len());
            self.buf[self.fill..self.fill + n].copy_from_slice(&data[..n]);
            self.fill += n;
            data = &data[n..];
            if self.fill < 64 {
                return;
            }
            let b = self.buf;
            self.block(&b);
            self.fill = 0;
        }
        let mut blocks = data.chunks_exact(64);
        for b in &mut blocks {
            self.block(b.try_into().unwrap());
        }
        let rest = blocks.remainder();
        self.buf[..rest.len()].copy_from_slice(rest);
        self.fill = rest.len();
    }

    pub fn finish(mut self) -> [u8; 32] {
        let bits = self.len.wrapping_mul(8);
        let mut pad = vec![0x80u8];
        while (self.fill + pad.len()) % 64 != 56 {
            pad.push(0);
        }
        pad.extend_from_slice(&bits.to_be_bytes());
        self.update(&pad);
        debug_assert_eq!(self.fill, 0);
        let mut out = [0u8; 32];
        for (i, v) in self.h.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&v.to_be_bytes());
        }
        out
    }

    fn block(&mut self, block: &[u8; 64]) {
        let h = &mut self.h;
        let mut w = [0u32; 64];
        for (i, b) in block.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes(b.try_into().unwrap());
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) =
            (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K256[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (v, x) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *v = v.wrapping_add(x);
        }
    }
}

pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut s = Sha256::default();
    s.update(data);
    s.finish()
}

fn sha256_hex(data: &[u8]) -> String {
    let mut s = String::with_capacity(64);
    for b in sha256(data) {
        let _ = write!(s, "{b:02x}");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Part;

    fn g(n: u8) -> Guid {
        let mut b = [0x33u8; 16];
        b[0] = n;
        Guid(b)
    }

    fn part(num: u32, start: u64, len: u64, ty: Guid) -> Part {
        Part { number: num, start, length: len, ptype: ty, id: g(num as u8) }
    }

    /// ESP | MSR | C [20,60) | recovery [70,80) | D [90,140) on a 160-unit disk.
    fn layout() -> Layout {
        Layout {
            disk_guid: g(0),
            usable_start: 1,
            usable_end: 159,
            parts: vec![
                part(1, 1, 1, guid::EFI),
                part(2, 2, 16, guid::MSR),
                part(3, 20, 40, guid::BASIC_DATA),
                part(4, 70, 10, guid::RECOVERY),
                part(5, 90, 50, guid::BASIC_DATA),
            ],
        }
    }

    fn queue() -> Journal {
        Journal::initial(
            0,
            g(0),
            g(9),
            vec![Step::Move { num: 3, part: g(3), orig_type: guid::BASIC_DATA, from: 20, to: 60, length: 40 }],
        )
    }

    #[test]
    fn sha256_known_vectors() {
        assert_eq!(sha256_hex(b""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        // one million 'a's (FIPS 180-2 vector), fed in uneven pieces
        let mut s = Sha256::default();
        let mega = vec![b'a'; 1_000_000];
        let mut rest = &mega[..];
        for n in [1usize, 63, 64, 65, 127, 4096, 1].iter().cycle() {
            if rest.is_empty() {
                break;
            }
            let k = (*n).min(rest.len());
            s.update(&rest[..k]);
            rest = &rest[k..];
        }
        let hex: String = s.finish().iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0");
        // every split point of a 200-byte message agrees with the one-shot hash
        let msg: Vec<u8> = (0..200u8).collect();
        for cut in 0..=msg.len() {
            let mut s = Sha256::default();
            s.update(&msg[..cut]);
            s.update(&msg[cut..]);
            assert_eq!(s.finish(), sha256(&msg), "cut at {cut}");
        }
    }

    #[test]
    fn roundtrip() {
        let q = queue();
        assert_eq!(Journal::from_text(&q.to_text()).unwrap().to_text(), q.to_text());
        assert_eq!(Journal::from_signed(&q.to_signed()).unwrap().to_text(), q.to_text());
    }

    #[test]
    fn any_byte_flip_is_rejected() {
        let signed = queue().to_signed();
        for i in 0..signed.len() {
            let mut b = signed.as_bytes().to_vec();
            b[i] ^= 0x40;
            let t = String::from_utf8_lossy(&b);
            assert!(Journal::from_signed(&t).is_err(), "flip at byte {i} parsed");
        }
    }

    #[test]
    fn unsigned_or_torn_is_rejected() {
        let q = queue();
        assert!(Journal::from_signed(&q.to_text()).is_err());
        let signed = q.to_signed();
        assert!(Journal::from_signed(&signed[..signed.len() - 20]).is_err());
    }

    #[test]
    fn guid_mismatch_is_rejected() {
        let q = queue();
        let mut l = layout();
        l.disk_guid = g(8);
        assert!(q.validate(&l).is_err());
        // a step's partition vanished since the queue was written
        let l2 = Layout { parts: layout().parts[..2].to_vec(), ..layout() };
        assert!(q.validate(&l2).is_err());
        // the partition is somewhere else now
        let mut l3 = layout();
        l3.parts[2].start = 30;
        assert!(q.validate(&l3).is_err());
        // ...and a wrong length
        let mut l4 = layout();
        l4.parts[2].length = 41;
        assert!(q.validate(&l4).is_err());
        assert!(q.validate(&layout()).is_ok());
    }

    #[test]
    fn validate_done_pending_and_in_flight_steps() {
        // C: [20,60) moves to 60; (done, start, type, in flight, accepted)
        let (data, mov) = (guid::BASIC_DATA, guid::MOVING);
        let cases = [
            (0, 20, data, false, true),  // pending, at the source
            (0, 20, mov, false, true),   // pending, its own interrupted MOVING state
            (0, 60, data, false, true),  // pending but already there
            (0, 60, mov, false, false),  // MOVING at the destination
            (0, 30, data, false, false), // somewhere else
            (1, 60, data, false, true),  // done and there
            (1, 20, data, false, false), // recorded done, still at the source
            (1, 60, mov, false, false),  // recorded done, still MOVING
            (0, 30, mov, true, true),    // in flight: the engine checks it
        ];
        for (done, start, ty, flying, ok) in cases {
            let t = queue().to_text().replace("done=0", &format!("done={done}"));
            let t = if flying { format!("{t}inner=copy:8:0\n") } else { t };
            let q = Journal::from_text(&t).unwrap();
            let mut l = layout();
            l.parts[2].start = start;
            l.parts[2].ptype = ty;
            assert_eq!(q.validate(&l).is_ok(), ok, "done={done} at {start} {ty} flying={flying}: {:?}", q.validate(&l));
        }
        let mut q = queue();
        q.done = 2;
        assert!(q.validate(&layout()).is_err(), "done past the steps");
    }

    #[test]
    fn class_of_type_guid() {
        assert_eq!(Class::of(&guid::EFI), Some(Class::Esp));
        assert_eq!(Class::of(&guid::RECOVERY), Some(Class::Recovery));
        assert_eq!(Class::of(&guid::BASIC_DATA), Some(Class::Data));
        // never a queue site: MSR has no file system, a MOVING partition is mid-move
        assert_eq!(Class::of(&guid::MSR), None);
        assert_eq!(Class::of(&guid::MOVING), None);
        assert_eq!([Class::Esp, Class::Recovery, Class::Data].map(|c| c.name()), ["esp", "recovery", "data"]);
    }

    #[test]
    fn overlaps_is_exact_at_both_ends() {
        let w = [(20u64, 80u64)]; // [20,100)
        assert!(!overlaps(&w, 0, 20), "ends where the writes start");
        assert!(overlaps(&w, 0, 21), "one byte into the start");
        assert!(overlaps(&w, 99, 10), "one byte before the end");
        assert!(!overlaps(&w, 100, 10), "starts where the writes end");
        assert!(overlaps(&w, 30, 5), "inside");
        assert!(overlaps(&w, 0, 200), "around");
        assert!(!overlaps(&[], 0, 200), "no writes");
        assert!(overlaps(&[(0, 1), (150, 10)], 155, 1), "any of several");
    }

    #[test]
    fn written_ranges_are_the_pending_moves_spans() {
        let mut q = queue(); // [20,60) -> 60
        q.steps.push(Step::Move { num: 5, part: g(5), orig_type: guid::BASIC_DATA, from: 90, to: 85, length: 50 });
        assert_eq!(q.written_ranges(), vec![(20, 80), (85, 55)]);
        q.done = 1;
        assert_eq!(q.written_ranges(), vec![(85, 55)], "a done step writes nothing more");
        q.done = 2;
        assert!(q.written_ranges().is_empty());
        q.done = 3; // never sliced past the end
        assert!(q.written_ranges().is_empty());
    }

    #[test]
    fn writes_hit_esp_and_msr() {
        let l = layout();
        // moving C: to the free gap at 60 does not touch ESP [1,2) or MSR [2,18)
        assert!(system_part(&l, &queue().written_ranges()).is_none());
        // sliding a partition over the ESP does
        let w = write_ranges(&[Step::Move { num: 5, part: g(5), orig_type: guid::BASIC_DATA, from: 90, to: 1, length: 50 }]);
        assert_eq!(system_part(&l, &w).unwrap().number, 1);
        let w = write_ranges(&[Step::Move { num: 3, part: g(3), orig_type: guid::BASIC_DATA, from: 20, to: 2, length: 40 }]);
        assert_eq!(system_part(&l, &w).unwrap().number, 2);
    }

    #[test]
    fn pick_order_and_disjointness() {
        let site = |i: u32, c: Class, num: u32, start: u64, len: u64| Site {
            disk: i,
            disk_guid: g(i as u8 + 60),
            class: c,
            part_id: g(num as u8 + 40),
            number: num,
            start,
            length: len,
        };
        // same-disk order: ESP, recovery, data — first non-written wins
        let writes = queue().written_ranges(); // [20,100)
        let sites = vec![
            site(0, Class::Data, 5, 90, 50),      // overlaps the write
            site(0, Class::Recovery, 4, 120, 10), // overlaps the write
            site(0, Class::Esp, 1, 1, 1),
        ];
        assert_eq!(pick(0, &writes, &sites).unwrap().class, Class::Esp);
        // ESP taken by the write -> recovery next
        let w2 = write_ranges(&[Step::Move { num: 3, part: g(3), orig_type: guid::BASIC_DATA, from: 20, to: 2, length: 2 }]);
        let sites = vec![site(0, Class::Data, 5, 140, 10), site(0, Class::Esp, 1, 2, 4), site(0, Class::Recovery, 4, 110, 10)];
        assert_eq!(pick(0, &w2, &sites).unwrap().class, Class::Recovery);
        // everything on the op disk written -> another disk's partition
        let w3 = [(0u64, 200u64)];
        let sites = vec![site(1, Class::Data, 9, 300, 20), site(0, Class::Esp, 1, 1, 1), site(0, Class::Data, 5, 90, 50)];
        let s = pick(0, &w3, &sites).unwrap();
        assert_eq!((s.disk, s.number), (1, 9));
        // nothing free anywhere -> refuse
        assert!(pick(0, &w3, &sites[..2]).is_none() || pick(0, &[(0, 1000)], &sites).is_none());
    }

    #[test]
    fn outcome_roundtrip() {
        let r = Outcome {
            id: g(9),
            ok: false,
            time: "2026-10-26T12:00:00Z".into(),
            steps_done: 1,
            steps_total: 2,
            message: "disk vanished\nmid-write".into(),
        };
        let back = Outcome::from_text(&r.to_text()).unwrap();
        assert_eq!(back.steps_done, 1);
        assert!(!back.ok);
        assert_eq!(back.message, "disk vanished mid-write");
        assert!(Outcome::from_text("kind=preos\nstatus=ok").is_err());
        // the success side, whole record
        let ok = Outcome { ok: true, steps_done: 2, message: String::new(), ..r.clone() };
        assert_eq!(Outcome::from_text(&ok.to_text()), Ok(ok.clone()));
        assert!(Outcome::from_text(&ok.to_text().replace("status=ok", "status=done")).is_err(), "unknown status");
        assert!(Outcome::from_text(&ok.to_text().replace("steps_done=2", "steps_done=x")).is_err());
    }

    #[test]
    fn iso8601_known_instants() {
        for (secs, want) in [
            (0, "1970-01-01T00:00:00Z"),
            (951_782_400, "2000-02-29T00:00:00Z"), // a 400-year leap day
            (951_868_800, "2000-03-01T00:00:00Z"),
            (1_000_000_000, "2001-09-09T01:46:40Z"),
            (1_709_251_199, "2024-02-29T23:59:59Z"),
            (1_735_689_599, "2024-12-31T23:59:59Z"),
            (4_102_444_800, "2100-01-01T00:00:00Z"),
            (4_107_542_399, "2100-02-28T23:59:59Z"), // 2100 is not a leap year
            (4_107_542_400, "2100-03-01T00:00:00Z"),
        ] {
            assert_eq!(iso8601(secs), want, "{secs}");
        }
    }

    #[test]
    fn host_state_roundtrip() {
        // every field distinct, so a swapped or dropped key cannot round-trip
        let h = HostState {
            queue_part: g(1),
            queue_disk_guid: g(2),
            queue_start: 3,
            queue_length: 4,
            wim_disk_guid: g(5),
            wim_part: g(6),
            wim_start: 7,
            wim_path: IMAGE_PATHS[1].into(),
            bcd: "{8}".into(),
        };
        let t = h.to_text();
        assert!(t.starts_with("kind=preos-host\n"));
        let back = HostState::from_text(&t).unwrap();
        assert_eq!(back.to_text(), t);
        assert_eq!((back.queue_part, back.queue_disk_guid, back.wim_disk_guid, back.wim_part), (g(1), g(2), g(5), g(6)));
        assert_eq!((back.queue_start, back.queue_length, back.wim_start), (3, 4, 7));
        assert_eq!((back.wim_path.as_str(), back.bcd.as_str()), (IMAGE_PATHS[1], "{8}"));
        assert!(HostState::from_text(&t.replace("kind=preos-host", "kind=preos")).is_err());
        assert!(HostState::from_text(&t.replace("wim_start=7\n", "")).is_err());
        assert!(HostState::from_text(&t.replace("queue_start=3", "queue_start=x")).is_err());
    }

    #[test]
    fn self_arm_stops_at_the_boot_limit() {
        assert_eq!(next_boot(None), (1, true));
        // a run that keeps dying boots PreOS at most MAX_BOOTS times in a row
        let mut saved: Option<String> = None;
        let mut boots = 0;
        loop {
            let (n, arm) = next_boot(saved.as_deref());
            boots += 1;
            assert_eq!(n, boots);
            saved = Some(n.to_string());
            if !arm {
                break;
            }
        }
        assert_eq!(boots, MAX_BOOTS);
        assert_eq!(next_boot(Some(&MAX_BOOTS.to_string())), (MAX_BOOTS + 1, false));
        // garbage never arms
        assert!(!next_boot(Some("x")).1);
        assert!(!next_boot(Some("")).1);
        assert_eq!(next_boot(Some(" 1\r\n")), (2, true));
    }

    #[test]
    fn cancel_and_rearm_never_strand_a_move() {
        let l = layout();
        let between = {
            let mut j = queue();
            j.done = 1;
            j.to_signed()
        };
        let flying = {
            let mut j = queue();
            j.inner = Some(engine::plan(0, &l, 1, 3, 25, engine::MAX_CHUNK).unwrap());
            j.to_signed()
        };
        let failed = Outcome { id: g(9), ok: false, time: "t".into(), steps_done: 0, steps_total: 1, message: "x".into() };
        let ok = Outcome { ok: true, ..failed.clone() };
        assert!(!move_in_flight(None));
        assert!(!move_in_flight(Some(&between)));
        assert!(move_in_flight(Some(&flying)));
        // unverifiable = assume the worst
        assert!(move_in_flight(Some("garbage")));
        assert!(move_in_flight(Some(&flying.replace("done=0", "done=1"))));
        assert!(cancel_refusal(None).is_none());
        assert!(cancel_refusal(Some(&between)).is_none());
        assert!(cancel_refusal(Some(&flying)).is_some());
        assert_eq!(rearm_plan(None, Some(&flying)), Ok(false));
        assert_eq!(rearm_plan(None, None), Ok(false));
        assert_eq!(rearm_plan(Some(&failed), Some(&flying)), Ok(true));
        assert!(rearm_plan(Some(&failed), Some(&between)).is_err());
        assert!(rearm_plan(Some(&failed), None).is_err());
        assert!(rearm_plan(Some(&ok), Some(&flying)).is_err());
    }

    #[test]
    fn journal_step_count_checks() {
        let t = queue().to_text(); // one step, done=0
        let ok = |s: &str| Journal::from_text(s).is_ok();
        assert!(ok(&t));
        assert!(ok(&t.replace("done=0", "done=1")), "done == steps: finished");
        assert!(!ok(&t.replace("done=0", "done=2")), "done past the steps");
        assert!(!ok(&t.replace("steps=1", "steps=0")), "no steps");
        assert!(!ok(&t.replace("steps=1", "steps=2")), "count disagrees with the s lines");
        assert!(!ok(&t.replace("\ns0=", "\ns1=")), "non-sequential");
        assert!(!ok(&t.replace("kind=preos", "kind=alloc")), "kind");
        assert!(!ok(&t.replace("done=0\n", "")), "missing done");
    }

    #[test]
    fn journal_inner_chunk_bound_both_directions() {
        // the in-flight move's chunk must not exceed the move distance, left or right
        for (from, to) in [(20u64, 60u64), (60, 20)] {
            let mut j = queue();
            j.steps = vec![Step::Move { num: 3, part: g(3), orig_type: guid::BASIC_DATA, from, to, length: 40 }];
            let t = j.to_text();
            let ok = |chunk: u64| Journal::from_text(&format!("{t}inner=copy:{chunk}:0\n")).is_ok();
            assert!(ok(40), "{from}->{to}: chunk == distance");
            assert!(!ok(41), "{from}->{to}: chunk past the distance");
            assert!(!ok(0), "{from}->{to}: zero chunk");
        }
        let t = queue().to_text();
        let ok = |inner: &str| Journal::from_text(&format!("{t}inner={inner}\n")).is_ok();
        assert!(ok("copy:8:40"), "done == the whole partition");
        assert!(!ok("copy:8:41"), "done past the copy total");
        assert!(ok("hide:8:0"));
        assert!(!ok("hide:8:1"), "a hide journal with progress");
        assert!(ok("copy:8:0:0+8,16+8"), "with a copy list");
        assert!(ok("copy:8:16:0+8,16+8"), "done == the list's total");
        assert!(!ok("copy:8:17:0+8,16+8"), "done past the list's total");
        assert!(!ok("copy:8:0:0+8:x"), "a trailing field");
        assert!(!ok("move:8:0"), "unknown phase");
        assert!(!ok("copy:x:0"), "bad chunk");
        assert!(!ok("copy:8:x"), "bad done");
        assert!(!ok("copy:8:0:0+80"), "copy list past the partition");
        // only on the step about to run
        assert!(Journal::from_text(&format!("{}inner=copy:8:0\n", t.replace("done=0", "done=1"))).is_err());
    }

    #[test]
    fn non_move_step_refused() {
        let mut j = queue();
        j.steps.push(Step::WinreEnable { num: 4, part: g(4) });
        assert!(Journal::from_text(&j.to_text()).is_err());
    }

    #[test]
    fn image_ref_round_trip_and_only_known_paths() {
        for p in IMAGE_PATHS {
            assert_eq!(parse_image_ref(&image_ref(&g(0), &g(5), p)), Some((g(0), g(5), p)));
        }
        let t = image_ref(&g(0), &g(5), r"\DISK-MANAGE\PREOS.WIM");
        assert_eq!(parse_image_ref(&t), Some((g(0), g(5), IMAGE_PATHS[1])));
        // whatever else the file says, PreOS deletes nothing
        for p in [r"\Windows\System32\config\SYSTEM", r"\disk-manage\..\Windows\x.wim", r"\disk-manage\preos.wim\..", "", r"\"] {
            assert_eq!(parse_image_ref(&image_ref(&g(0), &g(5), p)), None, "{p:?}");
        }
        assert_eq!(parse_image_ref("not-a-guid {x} \\disk-manage\\preos.wim"), None);
        assert_eq!(parse_image_ref(""), None);
    }
}
