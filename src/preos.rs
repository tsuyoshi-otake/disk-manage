//! PreOS execution (issue #14): operations on volumes a running Windows cannot
//! lock (C: itself) run inside a WinRE-derived image booted once through a
//! temporary BCD entry. This module is the Win32-free half: the queue/journal/
//! result file formats, where those files may live, and the composite runner
//! (moves, plus the extend a queue may still carry — the donor shrink runs
//! online on the host while the queue is reserved and is recorded done, so a
//! pending Shrink is a stale or crafted queue). Everything that talks to DISM,
//! bcdedit, reagentc or volumes lives in thin wrappers in win.rs / main.rs.
//!
//! Files, under `\disk-manage\preos` on the chosen storage partition:
//!
//! - `queue.txt`: the confirmed operation — the composite journal's initial
//!   state (`kind=preos`; Move, done Shrink and Extend steps — the Winre*
//!   bracket is never queued since reagentc does not exist in PreOS) plus a
//!   `sha256=` line
//!   over the body. Written once by the host, never mutated: it is the
//!   user-consented plan, and tampering is caught by the hash, by the strict
//!   parser and by the GUID/offset/length validation against the live layout.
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
/// An `NtfsShrink` step's shrinkrun journal (its plan beside it, `.plan`):
/// separate from journal.txt, which records the step done only once it is.
pub const SHRINK_FILE: &str = "shrink.txt";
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
/// Written by the host at every reservation and rearm (#99): see [`WindowsRef`].
pub const WINDOWS_FILE: &str = "windows.txt";

/// windows.txt: the reserving Windows' own system partition, `<disk guid>
/// <partition guid> hiberfil|nohiberfil` (whether its hiberfil.sys existed then),
/// then a `checked <disk guid> <partition guid>` line for each other BitLocker
/// partition the host found unlocked and holding no hibernation image. PreOS has
/// no BitLocker driver, so for an encrypted volume the host's word is all it has:
/// an encrypted system volume passes only on `nohiberfil`, and any other
/// encrypted partition it finds that is not `checked` refuses the run.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowsRef {
    pub disk: Guid,
    pub part: Guid,
    pub hiberfil: bool,
    pub checked: Vec<(Guid, Guid)>,
}

impl WindowsRef {
    pub fn to_text(&self) -> String {
        let mut s = format!("{} {} {}\n", self.disk, self.part, if self.hiberfil { "hiberfil" } else { "nohiberfil" });
        for (d, p) in &self.checked {
            s += &format!("checked {d} {p}\n");
        }
        s
    }

    /// None unless every line parses: a damaged file must not shorten the list.
    pub fn parse(text: &str) -> Option<WindowsRef> {
        let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
        let mut it = lines.next()?.split_whitespace();
        let disk = Guid::parse(it.next()?)?;
        let part = Guid::parse(it.next()?)?;
        let hiberfil = match it.next()? {
            "hiberfil" => true,
            "nohiberfil" => false,
            _ => return None,
        };
        if it.next().is_some() {
            return None;
        }
        let mut checked = Vec::new();
        for l in lines {
            let mut it = l.split_whitespace();
            if it.next()? != "checked" {
                return None;
            }
            let (d, p) = (Guid::parse(it.next()?)?, Guid::parse(it.next()?)?);
            if it.next().is_some() {
                return None;
            }
            checked.push((d, p));
        }
        Some(WindowsRef { disk, part, hiberfil, checked })
    }
}

/// Whether hiberfil.sys's first 4 bytes (the PO_MEMORY_IMAGE signature) mean a
/// hibernation image a Windows may still resume: `HIBR` (`hibr` before Windows
/// 8; fast startup writes it too), `HORM` (hibernate once, resume many: resumed
/// on every boot), `RSTR`/`rstr` (a resume that started and did not finish —
/// the boot manager can offer it again), and the older `wake`/`WAKE`/`watr`.
/// A successful resume zeroes the header page, so a resumed or cleanly booted
/// Windows reads as no image; anything unknown does too (fail-closed on these
/// would refuse every run after an ordinary resume).
pub fn hiber_image(sig: &[u8; 4]) -> bool {
    matches!(sig, b"hibr" | b"HIBR" | b"HORM" | b"rstr" | b"RSTR" | b"wake" | b"WAKE" | b"watr")
}

/// One volume's hiberfil.sys as PreOS read it (#99).
#[derive(Clone, Debug, PartialEq)]
pub enum Hiber {
    /// no hiberfil.sys at the root
    Absent,
    /// a hiberfil.sys whose header holds no hibernation image
    Clear,
    /// a hiberfil.sys holding a hibernation image
    Image,
    /// a hiberfil.sys that could not be read
    Unreadable(String),
}

/// The reserving Windows' system volume (windows.txt) as PreOS finds it.
#[derive(Clone, Debug, PartialEq)]
pub enum SystemVol {
    /// no usable windows.txt: a queue reserved before #99
    Unknown,
    /// windows.txt names a partition that is not attached
    Missing,
    /// mounted here, at `root`
    Mounted { root: String, hiber: Hiber },
    /// BitLocker-encrypted: unreadable here by design; `hiberfil` is what the
    /// reservation saw
    Encrypted { hiberfil: bool },
    /// MOVING: the system partition is the in-flight move. That move only
    /// started after this check passed, and no Windows can start from it since
    Moving,
    /// attached, not encrypted, not moving, yet no filesystem to read
    Unmounted,
}

/// PreOS start (#99): the refusal, if any, before the first write. A Windows
/// hibernated by "shut down" with fast startup resumes trusting the partition
/// table and NTFS caches in its memory, not the disk — a partition moved or
/// grown under it is corrupted on resume. `others` are every other mounted
/// volume's findings: an image there (another Windows) refuses too, and so
/// does an unreadable one (an encrypted volume the image cannot mount is not
/// among them — `unchecked` covers it). `unchecked` names the encrypted
/// partitions PreOS found that windows.txt does not list as checked, and
/// `uninventoried` the disks whose partitions could not be listed: either could
/// hold a hibernated Windows nothing here can see, so they refuse.
///
/// Nothing about the system volume is guessed — except while C: moves
/// (`inflight`: the boot default pinned here, or the system partition MOVING):
/// the boot that pinned or began the move passed this check and no Windows
/// starts from a half-moved C: since, and a refusal would strand it with no
/// Windows left to `--rearm` from (spec/PreOS.tla HiberRefuse). While pinned
/// that waiver is the reserving Windows' own volume only: another Windows can
/// hibernate after the pin, and the pin brings the next boot back here, so its
/// findings refuse (HiberRefuseOther). MOVING without the pin waives them all.
pub fn hibernation_refusal(
    system: &SystemVol,
    others: &[(String, Hiber)],
    unchecked: &[String],
    uninventoried: &[String],
    pinned: bool,
) -> Option<String> {
    // MOVING without the pin (the image could not be placed off C:): a refusal
    // leaves the next boot to the Windows on the half-moved C:, which cannot
    // start — only the media could finish it (spec SysMoveSelfArm), so the move
    // goes on whatever else is found
    if *system == SystemVol::Moving && !pinned {
        return None;
    }
    let inflight = pinned;
    let fix = "nothing was written. Start Windows, run `partmove preos --rearm`, then restart \
               (do not shut down: with fast startup on, a shut down hibernates Windows)";
    // the reserving Windows cannot start mid-move, and the pin brings every boot
    // back here: the user starts the other Windows from the boot menu instead
    let then = if inflight {
        "C: is being moved, so the next boot comes back here and continues the move once nothing refuses"
    } else {
        "then in the Windows that reserved this run `partmove preos --rearm` and restart"
    };
    let own = if inflight { None } else { own_refusal(system) };
    if let Some(why) = own {
        return Some(format!("{why}; {fix}"));
    }
    for (root, h) in others {
        match h {
            Hiber::Image => {
                return Some(format!(
                    "{root}hiberfil.sys holds a hibernation image: the Windows on that volume is hibernated; nothing was written. \
                     Start that Windows (from the boot menu) and shut it down fully (`shutdown /s /t 0`); {then}"
                ));
            }
            Hiber::Unreadable(e) => {
                return Some(format!(
                    "cannot read {root}hiberfil.sys ({e}), so whether the Windows on that volume is hibernated is unknown; \
                     nothing was written. Start that Windows and shut it down fully (`shutdown /s /t 0`), or detach its disk; {then}"
                ));
            }
            Hiber::Absent | Hiber::Clear => {}
        }
    }
    if !uninventoried.is_empty() {
        return Some(format!(
            "{} could not be inventoried, so a hibernated Windows on it would go unseen; nothing was written. \
             Detach it or fix the disk; {then}",
            uninventoried.join(", ")
        ));
    }
    (!unchecked.is_empty()).then(|| {
        let (who, verb) = match unchecked {
            [one] => (one.clone(), "is BitLocker-encrypted and was"),
            many => (many.join(", "), "are BitLocker-encrypted and were"),
        };
        if inflight {
            format!(
                "{who} {verb} not checked for a hibernated Windows when this run was reserved (PreOS has no BitLocker \
                 driver); nothing was written. Detach it; {then}"
            )
        } else {
            format!(
                "{who} {verb} not checked for a hibernated Windows when this run was reserved (PreOS has no BitLocker \
                 driver); nothing was written. Start Windows, unlock it, run `partmove preos --rearm` (which checks \
                 again), then restart"
            )
        }
    })
}

/// The reserving Windows' own volume: what refuses outside a C: move.
fn own_refusal(system: &SystemVol) -> Option<String> {
    match system {
        SystemVol::Mounted { root, hiber: Hiber::Image } => Some(format!(
            "{root}hiberfil.sys holds a hibernation image: the Windows that reserved this run is hibernated (a shut down with fast startup)"
        )),
        SystemVol::Mounted { root, hiber: Hiber::Unreadable(e) } => {
            Some(format!("cannot read {root}hiberfil.sys ({e}), so whether the Windows that reserved this run is hibernated is unknown"))
        }
        SystemVol::Encrypted { hiberfil: true } => Some(
            "the system volume is encrypted, so PreOS cannot read its hiberfil.sys, and hibernation was on when this run was reserved"
                .to_string(),
        ),
        SystemVol::Missing => Some("the system partition of the Windows that reserved this run is not attached, so whether it is hibernated is unknown".to_string()),
        SystemVol::Unmounted => {
            Some("the system volume of the Windows that reserved this run has no readable filesystem here, so whether it is hibernated is unknown".to_string())
        }
        SystemVol::Unknown | SystemVol::Moving | SystemVol::Encrypted { hiberfil: false } | SystemVol::Mounted { .. } => None,
    }
}

/// A partition PreOS found on an attached disk, for the BitLocker side of the
/// hibernation check (#99): `ids` is (disk GUID, partition GUID) on a GPT disk,
/// None on any other; `encrypted` is the BitLocker signature on its first
/// sector, an unreadable one counting as encrypted.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub name: String,
    pub ids: Option<(Guid, Guid)>,
    pub encrypted: bool,
}

/// The encrypted partitions windows.txt does not vouch for — neither the
/// reserving Windows' system partition (its own rule) nor one listed `checked`.
/// Without a usable windows.txt every encrypted partition is unchecked.
pub fn unchecked_encrypted(w: Option<&WindowsRef>, found: &[Found]) -> Vec<String> {
    let vouched = |ids: &(Guid, Guid)| w.is_some_and(|w| *ids == (w.disk, w.part) || w.checked.contains(ids));
    found.iter().filter(|f| f.encrypted && !f.ids.as_ref().is_some_and(vouched)).map(|f| f.name.clone()).collect()
}

/// PreOS extend (#99): the range a partition grows into must still be free and
/// inside the usable area — a partition made there after the queue was written
/// would be overwritten by the grown filesystem (the engine re-checks a move's
/// target the same way).
pub fn extend_refusal(l: &Layout, part: &Guid, new_len: u64) -> Option<String> {
    let p = l.find_id(part)?;
    let Some(end) = p.start.checked_add(new_len) else {
        return Some(format!("extend: #{} cannot grow to {new_len} bytes", p.number));
    };
    if end > l.usable_end {
        return Some(format!("extend: #{} would end at {end}, past the usable area ({}); refusing", p.number, l.usable_end));
    }
    l.parts.iter().find(|o| o.id != *part && o.start < end && p.start < o.start + o.length).map(|o| {
        format!(
            "extend: #{} ({}..{}) lies in the range #{} grows into; the disk changed after the queue was written, refusing",
            o.number,
            o.start,
            o.start + o.length,
            p.number
        )
    })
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

/// The durable queue/journal record. `steps` carries Move, done Shrink and
/// Extend (issue #86: `allocate --preos` shrinks the donor online while
/// reserving and records that step done — PreOS itself runs only moves and
/// the direct GPT-write + FSCTL_EXTEND_VOLUME extend; the Winre* steps are
/// refused — reagentc does not exist in PreOS). `done` counts finished steps;
/// while a move runs, `inner` is that move's engine journal — same contract
/// as the allocate composite, so progress, crash and resume all reuse it. A
/// resize step journals nothing of its own: its GPT length is always either
/// the old or the new value, which the redo accepts.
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
        // the Winre* steps have no PreOS implementation — reagentc does not
        // exist there. Refuse them outright so a queue can never ask for one
        // (reserve refuses a plan that needs them). A recorded-done Shrink and
        // an Extend are fine: the shrink ran online on the host before the
        // queue existed, the extend is a GPT write + FSCTL_EXTEND_VOLUME.
        if steps.iter().any(|s| matches!(s, Step::WinreDisable { .. } | Step::WinreEnable { .. })) {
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
        // A Shrink or a Create is never queued pending: `allocate --preos` runs
        // the shrink online while reserving and records it in the done prefix,
        // and `split --preos` makes the new partition the same way — the image
        // has neither an NTFS shrink nor a create to run. A pending one is a
        // stale or crafted queue.
        if self.steps[self.done..].iter().any(|s| matches!(s, Step::Shrink { .. } | Step::Create { .. })) {
            return Err("queue holds an unfinished shrink or create: those run on the host before the queue is written".into());
        }
        // Per partition, replay the steps into the sequence of (start, length)
        // states they put it through: entry 0 is the first step's recorded
        // pre-state, each later entry that step's post-state. A resize records
        // no position — its states' starts stay unknown (None) until a move's
        // recorded `from` pins them (a resize never moves a partition, so every
        // earlier state sat there too). The live partition must sit at one of
        // those states, no earlier than what the done prefix says — a step may
        // finish behind the record's back (its redo converges), but a
        // recorded-done step's effect must be on the disk. A step whose
        // recorded pre-state disagrees with the replay so far is a queue that
        // contradicts itself, and a GPT type other than the move's recorded one
        // — MOVING only at a pending move's source — means the disk changed on
        // its own. The partition an `inner` move journal is in flight on is
        // skipped entirely: the engine validates that journal itself.
        use std::collections::HashMap;
        let inner_part = if self.inner.is_some() {
            match self.steps.get(self.done) {
                Some(Step::Move { part, .. }) => Some(*part),
                _ => None,
            }
        } else {
            None
        };
        let mut cur: HashMap<Guid, (Option<u64>, u64)> = HashMap::new();
        let mut seqs: HashMap<Guid, Vec<(Option<u64>, u64)>> = HashMap::new();
        let mut touched: HashMap<Guid, Vec<usize>> = HashMap::new();
        let mut move_pre: HashMap<Guid, Vec<(u64, u64)>> = HashMap::new();
        let mut orig: HashMap<Guid, Guid> = HashMap::new();
        // a Delete target missing from the disk: its delete ran (recorded or
        // cut off right before its done) — no step after it may name it
        let mut gone: Vec<Guid> = Vec::new();
        for (i, s) in self.steps.iter().enumerate() {
            if let Step::Delete { num, part, .. } = *s
                && l.find_id(&part).is_none()
            {
                if i > self.done {
                    return Err(format!("queued partition #{num} is gone before its delete; refusing"));
                }
                if self.steps[i + 1..].iter().any(|t| t.needs().contains(&&part) || t.part_guid() == &part) {
                    return Err(format!("journal: a step after #{num}'s delete names it"));
                }
                gone.push(part);
            }
        }
        for (i, s) in self.steps.iter().enumerate() {
            if gone.contains(s.part_guid()) || matches!(*s, Step::Files { from, .. } if gone.contains(&from)) {
                // before its delete, done (the check above); nothing to replay
                continue;
            }
            match *s {
                Step::Files { num, from, to, .. } => {
                    for g in [from, to] {
                        if i >= self.done && l.find_id(&g).is_none() {
                            return Err(format!("a partition queued file move #{num} needs is gone; refusing"));
                        }
                    }
                }
                Step::Delete { num, part, start, len } => {
                    let p = l.find_id(&part).expect("gone ones skipped");
                    let at = *cur.entry(part).or_insert_with(|| {
                        seqs.insert(part, vec![(Some(start), len)]);
                        (Some(start), len)
                    });
                    if at.1 != len || at.0.is_some_and(|s| s != start) || p.start != start || p.length != len {
                        return Err(format!("journal: delete #{num} expects partition #{num} at {start} ({len} bytes); refusing"));
                    }
                    touched.entry(part).or_default().push(i);
                }
                Step::Create { num, part, start, len } => {
                    // a create's pre-state is "no partition" — the (None, 0)
                    // marker no live partition can match, so the recorded
                    // place is the only state the replay lets it sit at. A
                    // step before it naming the same GUID contradicts the
                    // record; a gone partition is caught by `gone` above.
                    if cur.contains_key(&part) {
                        return Err(format!("journal: create #{num} names a partition an earlier step touched; refusing"));
                    }
                    let p = l.find_id(&part).ok_or_else(|| format!("journal: the partition create #{num} made is gone; refusing"))?;
                    if p.start != start || p.length != len {
                        return Err(format!("journal: create #{num} expects partition #{num} at {start} ({len} bytes); refusing"));
                    }
                    seqs.insert(part, vec![(None, 0), (Some(start), len)]);
                    cur.insert(part, (Some(start), len));
                    touched.entry(part).or_default().push(i);
                }
                Step::Move { num, part, orig_type, from, to, length } => {
                    l.find_id(&part).ok_or_else(|| format!("queued partition #{num} is gone; refusing"))?;
                    let at = *cur.entry(part).or_insert_with(|| {
                        seqs.insert(part, vec![(Some(from), length)]);
                        (Some(from), length)
                    });
                    if at.1 != length || at.0.is_some_and(|s| s != from) {
                        let start = at.0.map(|s| s.to_string()).unwrap_or_else(|| "?".into());
                        return Err(format!(
                            "journal: move #{num} expects partition #{num} at {from} ({length} bytes), the queued steps leave it at {start} ({})",
                            at.1
                        ));
                    }
                    if at.0.is_none() {
                        // a resize-only prefix: every earlier state of this
                        // partition sat where the move finds it — pin them
                        for st in seqs.get_mut(&part).unwrap().iter_mut() {
                            st.0.get_or_insert(from);
                        }
                        cur.insert(part, (Some(from), length));
                    }
                    match orig.entry(part) {
                        std::collections::hash_map::Entry::Vacant(e) => {
                            e.insert(orig_type);
                        }
                        std::collections::hash_map::Entry::Occupied(e) if *e.get() != orig_type => {
                            return Err(format!("journal: move #{num} disagrees on partition #{num}'s type"));
                        }
                        _ => {}
                    }
                    if i >= self.done {
                        move_pre.entry(part).or_default().push((from, length));
                    }
                    cur.insert(part, (Some(to), length));
                    seqs.get_mut(&part).unwrap().push((Some(to), length));
                    touched.entry(part).or_default().push(i);
                }
                Step::Shrink { num, part, from_len, new_len } | Step::Extend { num, part, from_len, new_len } | Step::NtfsShrink { num, part, from_len, new_len } => {
                    l.find_id(&part).ok_or_else(|| format!("queued partition #{num} is gone; refusing"))?;
                    let at = *cur.entry(part).or_insert_with(|| {
                        seqs.insert(part, vec![(None, from_len)]);
                        (None, from_len)
                    });
                    if at.1 != from_len {
                        return Err(format!(
                            "journal: resize #{num} expects partition #{num} at {from_len} bytes, the queued steps leave it at {}",
                            at.1
                        ));
                    }
                    cur.insert(part, (at.0, new_len));
                    seqs.get_mut(&part).unwrap().push((at.0, new_len));
                    touched.entry(part).or_default().push(i);
                }
                Step::WinreDisable { .. } | Step::WinreEnable { .. } => {
                    return Err("journal: holds a step PreOS cannot run".into());
                }
            }
        }
        for (part, seq) in &seqs {
            if Some(*part) == inner_part {
                continue; // in flight: the engine validates the inner journal
            }
            let p = l.find_id(part).expect("checked above");
            let applied = touched[part].iter().filter(|&&i| i < self.done).count();
            let Some(at) = seq.iter().position(|s| s.1 == p.length && s.0.is_none_or(|x| x == p.start)) else {
                return Err(format!(
                    "partition #{} is at {} ({} bytes), no state the queued steps reach; refusing",
                    p.number, p.start, p.length
                ));
            };
            if at < applied {
                return Err(format!(
                    "partition #{} is at {} ({} bytes), before a step recorded done; refusing",
                    p.number, p.start, p.length
                ));
            }
            // MOVING at a pending move's source is its own interrupted state —
            // the queue itself carries no inner journal to check it against, the
            // resume journal does (and the engine re-validates it). Anywhere
            // else, or any other type, is a change the queue did not make.
            // an offline shrink in flight is MOVING at its full length (the
            // GPT write that shortens it restores the type in the same write)
            let shrinking = self.steps[self.done..]
                .iter()
                .any(|s| matches!(s, Step::NtfsShrink { part: q, from_len, .. } if q == part && *from_len == p.length));
            if p.ptype == guid::MOVING {
                if !shrinking && !move_pre.get(part).is_some_and(|v| v.contains(&(p.start, p.length))) {
                    return Err(format!("partition #{} is MOVING with no pending move there; refusing", p.number));
                }
            } else if let Some(t) = orig.get(part)
                && p.ptype != *t
            {
                return Err(format!(
                    "partition #{} has type {}, the queue expects {}; refusing",
                    p.number,
                    p.ptype.type_name(),
                    t.type_name()
                ));
            }
        }
        // A partition no step names must stay clear of what the pending steps
        // write (#99): one made after the reservation in the space a move or an
        // extend was to use would be overwritten. A move writes its source (the
        // hidden boot sectors) and its destination, a resize the partition's
        // extent at its largest — positioned by the replay, whose first state is
        // pinned by a move's recorded `from` (a never-moved partition sits where
        // the live table has it).
        let mut start_of: HashMap<Guid, Option<u64>> = seqs.iter().map(|(g, s)| (*g, s[0].0)).collect();
        let mut pending: Vec<(u64, u64)> = Vec::new();
        for (i, s) in self.steps.iter().enumerate() {
            match *s {
                Step::Move { part, from, to, length, .. } => {
                    if i >= self.done {
                        pending.extend([(from, length), (to, length)]);
                    }
                    start_of.insert(part, Some(to));
                }
                Step::Shrink { num, part, from_len, new_len } | Step::Extend { num, part, from_len, new_len } | Step::NtfsShrink { num, part, from_len, new_len } => {
                    let start = start_of
                        .get(&part)
                        .copied()
                        .flatten()
                        .or_else(|| l.find_id(&part).map(|p| p.start))
                        .ok_or_else(|| format!("queued partition #{num} is gone; refusing"))?;
                    if i >= self.done {
                        if start.checked_add(new_len).is_none_or(|e| e > l.usable_end) {
                            return Err(format!("journal: resize #{num} would end past the usable area; refusing"));
                        }
                        pending.push((start, from_len.max(new_len)));
                    }
                }
                Step::Files { from, to, .. } if i >= self.done => {
                    for g in [from, to] {
                        if let Some(p) = l.find_id(&g) {
                            pending.push((p.start, p.length));
                        }
                    }
                }
                // a delete writes only the GPT; what it frees the next
                // extend writes, and names its range there. A create is the
                // same, and can only be queued done anyway.
                Step::Files { .. } | Step::Delete { .. } | Step::Create { .. } | Step::WinreDisable { .. } | Step::WinreEnable { .. } => {}
            }
        }
        if let Some(p) = l.parts.iter().find(|p| !seqs.contains_key(&p.id) && overlaps(&pending, p.start, p.length)) {
            return Err(format!(
                "partition #{} ({}..{}) lies where the queued steps write: the disk changed after the queue was written; refusing",
                p.number,
                p.start,
                p.start + p.length
            ));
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
    /// [min(from,to), max(from,to)+length), each resize the partition's whole
    /// current extent (a shrink moves file data inside it; an extend writes the
    /// grown fs's metadata). The queue/journal partition and the ESP/MSR
    /// refusal are checked against these; `l` is the live layout, which the
    /// resize steps' positions come from.
    pub fn written_ranges(&self, l: &Layout) -> Vec<(u64, u64)> {
        write_ranges(&self.steps[self.done.min(self.steps.len())..], l)
    }
}

/// Byte ranges a step list writes (see `Journal::written_ranges`).
pub fn write_ranges(steps: &[Step], l: &Layout) -> Vec<(u64, u64)> {
    steps
        .iter()
        .filter_map(|s| match s {
            Step::Move { from, to, length, .. } => {
                let lo = (*from).min(*to);
                Some((lo, from.max(to) + length - lo))
            }
            Step::Shrink { part, from_len, new_len, .. } | Step::Extend { part, from_len, new_len, .. } | Step::NtfsShrink { part, from_len, new_len, .. } => {
                l.find_id(part).map(|p| (p.start, (*from_len).max(*new_len)))
            }
            _ => None,
        })
        // a file move writes both volumes anywhere in them
        .chain(steps.iter().flat_map(|s| match s {
            Step::Files { from, to, .. } => [from, to].into_iter().filter_map(|g| l.find_id(g).map(|p| (p.start, p.length))).collect(),
            _ => Vec::new(),
        }))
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
/// counts as in flight — never guess that deleting it is harmless. `shrink`
/// is shrink.txt, the offline shrink's own journal: while it exists the
/// partition may sit MOVING, masked, with clusters half moved.
pub fn move_in_flight(journal: Option<&str>, shrink: Option<&str>) -> bool {
    shrink.is_some() || journal.is_some_and(|t| Journal::from_signed(t).map_or(true, |j| j.inner.is_some()))
}

/// `preos --cancel` removes the whole queue directory, journal included: refused
/// while a move is in flight (that would strand the partition; spec/PreOS.tla
/// NoOrphanMove). Re-arming and finishing the run is the way out.
pub fn cancel_refusal(journal: Option<&str>, shrink: Option<&str>) -> Option<&'static str> {
    move_in_flight(journal, shrink).then_some(
        "a queued move or shrink is half done: its partition stays hidden until the PreOS run finishes it, and \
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
/// flight must be finishable, since --cancel refuses it, and so must one whose
/// pending step is a file move (a Files step carries no inner journal because
/// the move itself converges on retry). Any other failed step is re-armed too,
/// but only while the queue still validates against the disk — `queue_valid` is
/// the host's `Journal::validate` on the live layout. A boot that refused a
/// hibernated Windows (#99) wrote no result at all, so it re-arms as None.
pub fn rearm_plan(result: Option<&Outcome>, journal: Option<&str>, shrink: Option<&str>, queue_valid: bool) -> Result<bool, String> {
    match result {
        None => Ok(false),
        Some(r) if !r.ok && (move_in_flight(journal, shrink) || files_pending(journal)) => Ok(true),
        Some(r) if !r.ok && queue_valid => Ok(true),
        Some(r) if !r.ok => {
            Err("the run failed and the queue no longer matches the disk; `partmove preos --cancel` and run the command again".into())
        }
        Some(_) => Err("the queued run already wrote a result; nothing to rearm".into()),
    }
}

/// Whether the journal's next pending step is a file move — restartable by
/// design, so a failed one may be re-armed. An unverifiable journal is not:
/// `move_in_flight` already counts it as in flight.
fn files_pending(journal: Option<&str>) -> bool {
    journal
        .and_then(|t| Journal::from_signed(t).ok())
        .is_some_and(|j| matches!(j.steps.get(j.done), Some(Step::Files { .. })))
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

/// Run (or resume) the queued steps through the shared composite runner: journal
/// GUID checks, per-step crash safety and the engine's chunked copy are exactly
/// `alloc::run`'s. `ops` performs the resize steps (main.rs's PreosOps — a GPT
/// entry write + FSCTL_EXTEND_VOLUME for an extend; a shrink never arrives:
/// the host ran it online while reserving and a pending one is refused).
/// Winre* steps can never arrive (the parser refuses them) and are refused
/// again here so a hand-built journal cannot run one.
pub fn run<D: Dev, S: Store, O: alloc::Ops>(
    d: &D,
    store: &mut S,
    ops: &mut O,
    j: &Journal,
    crash: alloc::Crash,
    on_step: &mut dyn FnMut(u32, &Step, bool),
    on_progress: &mut dyn FnMut(u64, u64, u64),
) -> Result<(), String> {
    if j.steps.iter().any(|s| matches!(s, Step::WinreDisable { .. } | Step::WinreEnable { .. })) {
        return Err("journal: holds a step PreOS cannot run".into());
    }
    // belt: validate refuses a pending shrink or create too — the host runs
    // them online while reserving and records the steps done; a pending one
    // here is a stale or crafted queue, never a step the image could run
    if j.steps[j.done.min(j.steps.len())..].iter().any(|s| matches!(s, Step::Shrink { .. } | Step::Create { .. })) {
        return Err("journal: holds a shrink or create the host never ran".into());
    }
    let mut shim = StoreShim { store, id: j.id };
    alloc::run(d, &mut shim, ops, j.as_alloc(), crash, on_step, on_progress)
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

    /// layout() without recovery and D, so queue()'s move of C to [60,100)
    /// lands on free space as a real plan's would: validate refuses a queue
    /// that writes over a partition none of its steps names.
    fn free_layout() -> Layout {
        Layout { parts: layout().parts[..3].to_vec(), ..layout() }
    }

    fn queue() -> Journal {
        Journal::initial(
            0,
            g(0),
            g(9),
            vec![Step::Move { num: 3, part: g(3), orig_type: guid::BASIC_DATA, from: 20, to: 60, length: 40 }],
        )
    }

    /// The composite `allocate --from 5 --to 3 --size 10` queues (#86): shrink
    /// the donor #5 [90,140) to 40, slide it right into the freed span so the
    /// gap lands behind the target #3 [20,60), extend #3 to 50.
    fn composite() -> Journal {
        Journal::initial(
            0,
            g(0),
            g(9),
            vec![
                Step::Shrink { num: 5, part: g(5), from_len: 50, new_len: 40 },
                Step::Move { num: 5, part: g(5), orig_type: guid::BASIC_DATA, from: 90, to: 100, length: 40 },
                Step::Extend { num: 3, part: g(3), from_len: 40, new_len: 50 },
            ],
        )
    }

    /// A Dev/Store/Ops that do nothing: for tests of run()'s own refusals only —
    /// it must refuse a Winre-carrying journal before any real call.
    struct NullDev;
    impl Dev for NullDev {
        type Buf = Vec<u8>;
        fn buffer(&self, len: usize) -> Vec<u8> {
            vec![0; len]
        }
        fn sector_size(&self) -> u64 {
            512
        }
        fn layout(&self) -> Result<Layout, String> {
            Err("unused".into())
        }
        fn set_part(&self, _: &Guid, _: u64, _: Guid) -> Result<(), String> {
            Err("unused".into())
        }
        fn read_at(&self, _: u64, _: &mut [u8]) -> Result<(), String> {
            Err("unused".into())
        }
        fn write_at(&self, _: u64, _: &[u8]) -> Result<(), String> {
            Err("unused".into())
        }
        fn lock_volume(&self, _: u64, _: u64) -> Result<(), String> {
            Err("unused".into())
        }
    }
    struct NullStore;
    impl Store for NullStore {
        fn save(&mut self, _: &Journal) -> Result<(), String> {
            Err("unused".into())
        }
        fn remove(&mut self) -> Result<(), String> {
            Err("unused".into())
        }
    }
    struct NullOps;
    impl alloc::Ops for NullOps {
        fn resize(&mut self, _: &Guid, _: u64) -> Result<(), String> {
            Err("unused".into())
        }
        fn winre(&mut self, _: bool, _: u32) -> Result<(), String> {
            Err("unused".into())
        }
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
        let mut l = free_layout();
        l.disk_guid = g(8);
        assert!(q.validate(&l).is_err());
        // a step's partition vanished since the queue was written
        let l2 = Layout { parts: layout().parts[..2].to_vec(), ..layout() };
        assert!(q.validate(&l2).is_err());
        // the partition is somewhere else now
        let mut l3 = free_layout();
        l3.parts[2].start = 30;
        assert!(q.validate(&l3).is_err());
        // ...and a wrong length
        let mut l4 = free_layout();
        l4.parts[2].length = 41;
        assert!(q.validate(&l4).is_err());
        assert!(q.validate(&free_layout()).is_ok());
        // the plan's destination is taken by a partition the queue never names
        assert!(q.validate(&layout()).unwrap_err().contains("#4"));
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
            let mut l = free_layout();
            l.parts[2].start = start;
            l.parts[2].ptype = ty;
            assert_eq!(q.validate(&l).is_ok(), ok, "done={done} at {start} {ty} flying={flying}: {:?}", q.validate(&l));
        }
        let mut q = queue();
        q.done = 2;
        assert!(q.validate(&free_layout()).is_err(), "done past the steps");
    }

    /// The composite's whole reachable-state space, per journal `done`:
    /// (done, donor #5 at, target #3 len, expected verdict). A real queue
    /// starts at done=1 — the host already shrank while reserving — so done=0
    /// (a pending Shrink) is a stale or crafted queue and always refused.
    #[test]
    fn composite_validate_state_machine() {
        let (d0, l3, l5, s) = (90u64, 40u64, 50u64, 10u64);
        let cases = [
            // done=0: whatever the disk says, a pending shrink is refused
            (0, (d0, l5), l3, false),
            (0, (d0, l5 - s), l3, false),
            (0, (d0 + s, l5 - s), l3, false),
            (0, (d0 + s, l5 - s), l3 + s, false),
            // done=1 (shrink recorded done): the donor may not be unshrunk
            (1, (d0, l5), l3, false),     // recorded done but the effect is missing
            (1, (d0, l5 - s), l3, true),  // exactly post-shrink — how the host leaves it
            (1, (d0 + s, l5 - s), l3, true), // a step finished behind the record's back
            (1, (d0 + s, l5 - s), l3 + s, true),
            (1, (d0, l5 - 5), l3, false), // a length no step produces
            (1, (d0 + 5, l5 - s), l3, false), // a position no step produces
            (1, (d0, l5 - s), l3 + s, true), // target already grown: its step redoes to a no-op
            // done=2 (move too): the donor must be at its destination
            (2, (d0, l5 - s), l3, false),
            (2, (d0 + s, l5 - s), l3, true),
            (2, (d0 + s, l5 - s), l3 + s, true),
            // done=3: all effects must show
            (3, (d0 + s, l5 - s), l3, false),
            (3, (d0 + s, l5 - s), l3 + s, true),
        ];
        for (done, (dstart, dlen), tlen, ok) in cases {
            let mut q = composite();
            q.done = done;
            let mut l = layout();
            l.parts[4].start = dstart;
            l.parts[4].length = dlen;
            l.parts[2].length = tlen;
            assert_eq!(
                q.validate(&l).is_ok(),
                ok,
                "done={done} donor@{dstart}+{dlen} target={tlen}: {:?}",
                q.validate(&l)
            );
        }
        // a MOVING donor at its pending move's source: tolerated (resume checks it)
        let mut q = composite();
        q.done = 1; // the host already shrank — the donor sits post-shrink
        let mut l = layout();
        l.parts[4].length = 40;
        l.parts[4].ptype = guid::MOVING;
        assert!(q.validate(&l).is_ok(), "MOVING at the pending move's source");
        // ...but not on the target (no move touches it) and not at a foreign place
        l.parts[2].ptype = guid::MOVING;
        assert!(q.validate(&l).is_err(), "MOVING on a partition with no queued move");
    }

    /// A queue whose Shrink is still pending cannot have come from this tool —
    /// `allocate --preos` shrinks online while reserving and writes done=1.
    /// Validate and the runner both refuse it before a byte is written (#86).
    #[test]
    fn a_pending_shrink_is_a_stale_queue() {
        let q = composite(); // done=0
        let mut l = layout();
        l.parts[4].length = 40; // even in the exact post-shrink state, refuse
        assert!(q.validate(&l).is_err());
        assert!(q.validate(&layout()).is_err());
        assert!(
            run(&NullDev, &mut NullStore, &mut NullOps, &q, alloc::Crash { step: None, chunks: None }, &mut |_, _, _| {}, &mut |_, _, _| {})
                .is_err()
        );
    }

    /// A queue that contradicts itself — a step whose recorded pre-state is not
    /// where the steps before it leave the partition — is refused.
    #[test]
    fn composite_self_consistent_or_refused() {
        // move.from / move.length must be the shrink's post-state (90, 40) —
        // done=1 so the pending-shrink refusal is not what errs first
        for (from, length) in [(91u64, 40u64), (90, 50)] {
            let mut q = composite();
            q.done = 1;
            q.steps[1] = Step::Move { num: 5, part: g(5), orig_type: guid::BASIC_DATA, from, to: 100, length };
            assert!(q.validate(&layout()).is_err(), "contradictory pre-state {from}+{length} accepted");
        }
        // a resize's from_len must be where the earlier steps leave the partition
        let mut q = composite();
        q.done = 1;
        q.steps[2] = Step::Extend { num: 3, part: g(3), from_len: 41, new_len: 50 };
        assert!(q.validate(&layout()).is_err(), "contradictory from_len accepted");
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
        let l = layout();
        let mut q = queue(); // [20,60) -> 60
        q.steps.push(Step::Move { num: 5, part: g(5), orig_type: guid::BASIC_DATA, from: 90, to: 85, length: 50 });
        assert_eq!(q.written_ranges(&l), vec![(20, 80), (85, 55)]);
        q.done = 1;
        assert_eq!(q.written_ranges(&l), vec![(85, 55)], "a done step writes nothing more");
        q.done = 2;
        assert!(q.written_ranges(&l).is_empty());
        q.done = 3; // never sliced past the end
        assert!(q.written_ranges(&l).is_empty());
    }

    #[test]
    fn written_ranges_cover_the_resizes() {
        // the composite allocate queues (#86): a shrink and an extend each
        // write the partition's whole current extent — its file data moves
        // inside it / the grown fs's metadata is written across it
        let l = layout();
        let mut q = composite(); // [Shrink #5 50->40, Move #5 90->100 len 40, Extend #3 40->50]
        // even a stale done=0 queue counts the shrink's whole extent, so its
        // site pick stays safe
        assert_eq!(q.written_ranges(&l), vec![(90, 50), (90, 50), (20, 50)]);
        q.done = 1; // the real shape: shrink done, move + extend pending
        assert_eq!(q.written_ranges(&l), vec![(90, 50), (20, 50)]);
        // and a queue site inside one is refused by pick just like a move's
        let mut q = composite();
        q.done = 1;
        let sites = vec![
            Site { disk: 0, disk_guid: g(0), class: Class::Recovery, part_id: g(4), number: 4, start: 70, length: 10 },
            Site { disk: 0, disk_guid: g(0), class: Class::Data, part_id: g(40), number: 6, start: 95, length: 3 },
        ];
        assert_eq!(pick(0, &q.written_ranges(&l), &sites).unwrap().number, 4, "a site inside the donor's extent is not eligible");
        assert!(pick(0, &q.written_ranges(&l), &sites[1..]).is_none());
    }

    #[test]
    fn writes_hit_esp_and_msr() {
        let l = layout();
        // moving C: to the free gap at 60 does not touch ESP [1,2) or MSR [2,18)
        assert!(system_part(&l, &queue().written_ranges(&l)).is_none());
        // sliding a partition over the ESP does
        let w = write_ranges(&[Step::Move { num: 5, part: g(5), orig_type: guid::BASIC_DATA, from: 90, to: 1, length: 50 }], &l);
        assert_eq!(system_part(&l, &w).unwrap().number, 1);
        let w = write_ranges(&[Step::Move { num: 3, part: g(3), orig_type: guid::BASIC_DATA, from: 20, to: 2, length: 40 }], &l);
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
        let writes = queue().written_ranges(&layout()); // [20,100)
        let sites = vec![
            site(0, Class::Data, 5, 90, 50),      // overlaps the write
            site(0, Class::Recovery, 4, 120, 10), // overlaps the write
            site(0, Class::Esp, 1, 1, 1),
        ];
        assert_eq!(pick(0, &writes, &sites).unwrap().class, Class::Esp);
        // ESP taken by the write -> recovery next
        let w2 = write_ranges(&[Step::Move { num: 3, part: g(3), orig_type: guid::BASIC_DATA, from: 20, to: 2, length: 2 }], &layout());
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
    fn windows_ref_roundtrip() {
        let w = |hiberfil, checked: Vec<(Guid, Guid)>| WindowsRef { disk: g(1), part: g(2), hiberfil, checked };
        for r in [w(true, vec![]), w(false, vec![]), w(false, vec![(g(1), g(3))]), w(true, vec![(g(1), g(3)), (g(4), g(5))])] {
            assert_eq!(WindowsRef::parse(&r.to_text()), Some(r.clone()), "{r:?}");
            assert_eq!(WindowsRef::parse(&r.to_text().replace('\n', "  \r\n")), Some(r.clone()), "CRLF + blanks");
        }
        let t = w(true, vec![(g(1), g(3))]).to_text();
        let head = t.lines().next().unwrap().to_string();
        for bad in [
            String::new(),
            format!("{} {}", g(1), g(2)),
            head.replace("hiberfil", "maybe"),
            format!("{head} extra"),
            head.replacen('3', "x", 1),
            // a damaged checked line must not just drop that partition
            t.replace("checked", "chekced"),
            t.replace(&format!("checked {}", g(1)), "checked"),
            format!("{t}checked {} {} extra\n", g(4), g(5)),
            format!("{t}checked {} not-a-guid\n", g(4)),
        ] {
            assert_eq!(WindowsRef::parse(&bad), None, "{bad:?}");
        }
    }

    #[test]
    fn hiberfil_signatures() {
        for s in [b"hibr", b"HIBR", b"HORM", b"rstr", b"RSTR", b"wake", b"WAKE", b"watr"] {
            assert!(hiber_image(s), "{s:?}");
        }
        for s in [b"\0\0\0\0", b"Hibr", b"horm", b"link", b"xxxx"] {
            assert!(!hiber_image(s), "{s:?}");
        }
    }

    #[test]
    fn hibernation_refusals() {
        let m = |hiber| SystemVol::Mounted { root: "C:\\".into(), hiber };
        let none: [(String, Hiber); 0] = [];
        let all: [String; 0] = [];
        let r = |sys: &SystemVol, o: &[(String, Hiber)], u: &[String]| hibernation_refusal(sys, o, u, &all, false);
        // the reserving Windows: only a readable, image-free hiberfil (or none) passes
        assert_eq!(r(&m(Hiber::Absent), &none, &all), None);
        assert_eq!(r(&m(Hiber::Clear), &none, &all), None);
        let x = r(&m(Hiber::Image), &none, &all).unwrap();
        assert!(x.contains("C:\\hiberfil.sys holds a hibernation image"), "{x}");
        assert!(x.contains("nothing was written") && x.contains("preos --rearm") && x.contains("do not shut down"), "{x}");
        assert!(r(&m(Hiber::Unreadable("access denied".into())), &none, &all).unwrap().contains("access denied"));
        // encrypted: the reservation's word, and only "hibernation was off" passes
        assert_eq!(r(&SystemVol::Encrypted { hiberfil: false }, &none, &all), None);
        assert!(r(&SystemVol::Encrypted { hiberfil: true }, &none, &all).is_some());
        // mid-move (checked when it started), or a pre-#99 queue: nothing to refuse on
        assert_eq!(r(&SystemVol::Moving, &none, &all), None);
        assert_eq!(r(&SystemVol::Unknown, &none, &all), None);
        // gone or unreadable without a reason: fail closed
        assert!(r(&SystemVol::Missing, &none, &all).is_some());
        assert!(r(&SystemVol::Unmounted, &none, &all).is_some());
        // another Windows: an image refuses, and so does a hiberfil that cannot be read
        let clear = [("F:\\".to_string(), Hiber::Clear), ("H:\\".to_string(), Hiber::Absent)];
        assert_eq!(r(&m(Hiber::Absent), &clear, &all), None);
        let unreadable = [("E:\\".to_string(), Hiber::Unreadable("sharing violation".into()))];
        let x = r(&m(Hiber::Absent), &unreadable, &all).unwrap();
        assert!(x.starts_with("cannot read E:\\hiberfil.sys (sharing violation)") && x.contains("nothing was written"), "{x}");
        let img = [("G:\\".to_string(), Hiber::Image)];
        assert!(r(&m(Hiber::Absent), &img, &all).unwrap().contains("G:\\hiberfil.sys"));
        assert!(r(&SystemVol::Unknown, &img, &all).is_some());
        // an encrypted partition the reservation did not check could hold a
        // hibernated Windows PreOS cannot see: it refuses, named, with the way out
        let one = ["disk 1 #3".to_string()];
        for sys in [m(Hiber::Absent), SystemVol::Unknown, SystemVol::Encrypted { hiberfil: false }] {
            let x = r(&sys, &none, &one).unwrap();
            assert!(x.starts_with("disk 1 #3 is BitLocker-encrypted and was not checked"), "{x}");
            assert!(x.contains("nothing was written") && x.contains("preos --rearm"), "{x}");
        }
        let two = ["disk 1 #3".to_string(), "disk 2 #1".to_string()];
        assert!(r(&m(Hiber::Absent), &clear, &two).unwrap().starts_with("disk 1 #3, disk 2 #1 are"));
        // a disk that could not be listed fails closed
        let lost = ["disk 4 (cannot read its partitions: x)".to_string()];
        let x = hibernation_refusal(&m(Hiber::Absent), &clear, &all, &lost, false).unwrap();
        assert!(x.starts_with("disk 4 (cannot read") && x.contains("could not be inventoried"), "{x}");
        // the system volume's own refusal is the one reported, then an image
        assert!(r(&m(Hiber::Image), &img, &two).unwrap().starts_with("C:\\"));
        assert!(r(&m(Hiber::Absent), &img, &two).unwrap().starts_with("G:\\"));
        // while C: moves (MOVING, or the boot default pinned here) only the
        // reserving Windows' own volume is waived: refusing it would strand the
        // move, and nothing can have hibernated it since the run began. Another
        // Windows can hibernate after the pin, so its findings still refuse
        // MOVING without the pin waives everything: a refusal would hand the
        // next boot to the Windows on the half-moved C:
        assert_eq!(hibernation_refusal(&SystemVol::Moving, &img, &two, &lost, false), None);
        for (sys, pinned) in [(SystemVol::Moving, true), (m(Hiber::Image), true), (SystemVol::Unmounted, true)] {
            assert_eq!(hibernation_refusal(&sys, &clear, &all, &all, pinned), None);
            let x = hibernation_refusal(&sys, &img, &all, &all, pinned).unwrap();
            assert!(x.starts_with("G:\\") && x.contains("continues the move") && !x.contains("--rearm"), "{x}");
            assert!(hibernation_refusal(&sys, &unreadable, &all, &all, pinned).is_some());
            assert!(hibernation_refusal(&sys, &none, &all, &lost, pinned).is_some());
            let x = hibernation_refusal(&sys, &none, &two, &all, pinned).unwrap();
            assert!(x.contains("Detach it") && x.contains("continues the move") && !x.contains("--rearm"), "{x}");
        }
    }

    #[test]
    fn only_checked_encrypted_partitions_pass() {
        let w = WindowsRef { disk: g(1), part: g(2), hiberfil: false, checked: vec![(g(1), g(3)), (g(4), g(5))] };
        let f = |name: &str, ids: Option<(Guid, Guid)>, encrypted| Found { name: name.into(), ids, encrypted };
        let found = [
            f("system", Some((g(1), g(2))), true),
            f("checked", Some((g(1), g(3))), true),
            f("checked on another disk", Some((g(4), g(5))), true),
            f("plain", Some((g(1), g(6))), false),
            f("plain mbr", None, false),
            f("new", Some((g(1), g(7))), true),
            // the GUID pair must match, not the partition GUID alone
            f("same part, other disk", Some((g(9), g(3))), true),
            f("mbr", None, true),
        ];
        assert_eq!(unchecked_encrypted(Some(&w), &found), ["new", "same part, other disk", "mbr"]);
        // no usable windows.txt vouches for nothing
        assert_eq!(unchecked_encrypted(None, &found), ["system", "checked", "checked on another disk", "new", "same part, other disk", "mbr"]);
        assert!(unchecked_encrypted(Some(&w), &found[..5]).is_empty());
    }

    #[test]
    fn extend_needs_free_space_inside_the_usable_area() {
        let l = layout(); // C [20,60) | recovery [70,80) | D [90,140), usable to 159
        assert_eq!(extend_refusal(&l, &g(5), 69), None, "D grows to the usable end");
        assert!(extend_refusal(&l, &g(5), 70).unwrap().contains("past the usable area"));
        assert_eq!(extend_refusal(&l, &g(3), 50), None, "C grows into the free [60,70)");
        let r = extend_refusal(&l, &g(3), 51).unwrap();
        assert!(r.contains("#4") && r.contains("#3 grows into"), "{r}");
        assert!(extend_refusal(&l, &g(3), u64::MAX).is_some());
        assert_eq!(extend_refusal(&l, &g(42), 10), None, "a vanished partition is the caller's error");
    }

    #[test]
    fn validate_refuses_a_partition_made_where_the_queue_writes() {
        // allocate-shaped: recovery [70,80) slides right to [80,90)... here D is
        // gone and the queue moves recovery to [95,105) then grows C into [60,95)
        let mut l = layout();
        l.parts.retain(|p| p.number != 5);
        let q = Journal::initial(
            0,
            g(0),
            g(9),
            vec![
                Step::Move { num: 4, part: g(4), orig_type: guid::RECOVERY, from: 70, to: 95, length: 10 },
                Step::Extend { num: 3, part: g(3), from_len: 40, new_len: 75 },
            ],
        );
        q.validate(&l).unwrap();
        // a partition created in the extend's range after the reservation
        let mut grown_into = l.clone();
        grown_into.parts.push(part(6, 60, 5, guid::BASIC_DATA));
        let e = q.validate(&grown_into).unwrap_err();
        assert!(e.contains("#6") && e.contains("changed after the queue was written"), "{e}");
        // ...or in the move's destination
        let mut moved_onto = l.clone();
        moved_onto.parts.push(part(6, 100, 20, guid::BASIC_DATA));
        assert!(q.validate(&moved_onto).unwrap_err().contains("#6"));
        // one outside every write range is fine
        let mut beside = l.clone();
        beside.parts.push(part(6, 110, 20, guid::BASIC_DATA));
        q.validate(&beside).unwrap();
        // once the move is done, only the extend's range still binds
        let mut after = q.clone();
        after.done = 1;
        let mut l1 = beside.clone();
        l1.parts.iter_mut().find(|p| p.number == 4).unwrap().start = 95;
        after.validate(&l1).unwrap();
        let mut l2 = l1.clone();
        l2.parts.push(part(7, 80, 5, guid::BASIC_DATA));
        assert!(after.validate(&l2).unwrap_err().contains("#7"));
        // an extend past the usable area is refused before anything runs
        let past = Journal::initial(0, g(0), g(9), vec![Step::Extend { num: 3, part: g(3), from_len: 40, new_len: 140 }]);
        assert!(past.validate(&l).unwrap_err().contains("usable area"));
    }

    #[test]
    fn validate_an_offline_shrink_queue() {
        // C [20,60) shrinks to 30 units in PreOS (#13)
        let q = Journal::initial(0, g(0), g(9), vec![Step::NtfsShrink { num: 3, part: g(3), from_len: 40, new_len: 30 }]);
        let back = Journal::from_signed(&q.to_signed()).unwrap();
        assert_eq!(back.steps, q.steps);
        let l = layout();
        q.validate(&l).unwrap();
        // in flight: MOVING at the full length (shrink.txt carries the rest)
        let mut moving = l.clone();
        moving.parts[2].ptype = guid::MOVING;
        q.validate(&moving).unwrap();
        // finished behind the record's back: shorter, its type back
        let mut short = l.clone();
        short.parts[2].length = 30;
        q.validate(&short).unwrap();
        // ...but MOVING at the new length is no state the shrink leaves
        let mut odd = short.clone();
        odd.parts[2].ptype = guid::MOVING;
        assert!(q.validate(&odd).unwrap_err().contains("MOVING"));
        // any other length is a disk the queue does not know
        let mut other = l.clone();
        other.parts[2].length = 35;
        assert!(q.validate(&other).is_err());
        // done: the length must be the new one
        let mut done = q.clone();
        done.done = 1;
        done.validate(&short).unwrap();
        assert!(done.validate(&l).unwrap_err().contains("before a step recorded done"));
        // and once done, a leftover MOVING is not the shrink's any more
        assert!(done.validate(&odd).is_err());
        // the whole partition is its write range
        assert_eq!(q.written_ranges(&l), vec![(20, 40)]);
        assert!(move_in_flight(None, Some("kind=ntfs-shrink")));
    }

    #[test]
    fn validate_a_merge_queue() {
        // #86: D [60,100) merged into C [20,60): files, delete D, extend C to 80
        let mut l = layout();
        l.parts.truncate(3);
        l.parts.push(part(4, 60, 40, guid::BASIC_DATA));
        let steps = vec![
            Step::Files { num: 3, from: g(4), src: String::new(), to: g(3), dst: "_merged_Data".into() },
            Step::Delete { num: 4, part: g(4), start: 60, len: 40 },
            Step::Extend { num: 3, part: g(3), from_len: 40, new_len: 80 },
        ];
        let q = Journal::initial(0, g(0), g(9), steps);
        let back = Journal::from_signed(&q.to_signed()).unwrap();
        assert_eq!(back.steps, q.steps);
        q.validate(&l).unwrap();
        assert_eq!(q.written_ranges(&l), vec![(20, 80), (60, 40), (20, 40)]);
        let mut gone = l.clone();
        gone.parts.pop();
        // D cannot be gone before its files moved
        assert!(q.validate(&gone).unwrap_err().contains("before its delete"));
        // the delete ran, its done cut off; then recorded
        let at = |done: usize| Journal { done, ..q.clone() };
        at(1).validate(&gone).unwrap();
        at(2).validate(&gone).unwrap();
        // the caller resumes from journal.txt and validates the resumed
        // journal — its done carries the proof the fresh queue lacks (the
        // queue itself still refuses, at(0) == "before its delete" above)
        let resumed = |done: usize| q.resume_from(Some(&at(done).to_signed())).unwrap();
        resumed(1).validate(&gone).unwrap();
        resumed(2).validate(&gone).unwrap();
        // a journal from another queue is refused before validate ever runs
        assert!(q.resume_from(Some(&at(1).to_signed().replace(&g(9).to_string(), &g(8).to_string()))).is_err());
        // recorded deleted, still there
        assert!(at(2).validate(&l).unwrap_err().contains("before a step recorded done"));
        // the extend ran behind the record's back
        let mut grown = gone.clone();
        grown.parts[2].length = 80;
        at(2).validate(&grown).unwrap();
        // a partition made in the freed range is where the extend writes
        let mut taken = gone.clone();
        taken.parts.push(part(6, 70, 10, guid::BASIC_DATA));
        assert!(at(2).validate(&taken).unwrap_err().contains("lies where the queued steps write"));
        // D somewhere else is not the queued delete
        let mut moved = l.clone();
        moved.parts[3].length = 30;
        assert!(q.validate(&moved).is_err());
        // a path climbing out of its root never parses
        assert!(alloc::parse_step(&format!("files:3:{}:{}::{}", g(4), g(3), crate::splitmerge::hex("..\\x"))).is_none());
        assert!(alloc::parse_step(&format!("files:3:{}:{}::", g(4), g(3))).is_none(), "an empty destination");
    }

    #[test]
    fn validate_a_split_queue() {
        // #86: split C [20,60): shrunk to 25 online while reserving, #4 made
        // at [45,60); its folders move in PreOS — the queue records the host's
        // half done and the image only ever sees the file steps
        let before = layout(); // C at [20,60), no #4
        let mut l = layout();
        l.parts.truncate(3);
        l.parts[2].length = 25;
        l.parts.push(part(4, 45, 15, guid::BASIC_DATA));
        let steps = vec![
            Step::Shrink { num: 3, part: g(3), from_len: 40, new_len: 25 },
            Step::Create { num: 4, part: g(4), start: 45, len: 15 },
            Step::Files { num: 4, from: g(3), src: "Photos".into(), to: g(4), dst: "Photos".into() },
        ];
        let mut q = Journal::initial(0, g(0), g(9), steps);
        q.done = 2;
        let back = Journal::from_signed(&q.to_signed()).unwrap();
        assert_eq!(back.steps, q.steps);
        q.validate(&l).unwrap();
        // the pending Files write both volumes' extents
        assert_eq!(q.written_ranges(&l), vec![(20, 25), (45, 15)]);
        // a disk where the host's half never ran: no #4, C unshrunk
        assert!(q.validate(&before).is_err());
        // #4 somewhere else is not the create the queue records
        let mut moved = l.clone();
        moved.parts[3].start = 46;
        assert!(q.validate(&moved).unwrap_err().contains("create #4"));
        // a pending create or shrink is never a queue
        let at = |done: usize| Journal { done, ..q.clone() };
        assert!(at(0).validate(&l).is_err());
        assert!(at(1).validate(&l).unwrap_err().contains("unfinished"));
        // a create that names a partition an earlier step touched contradicts
        // the record (the GUID cannot have been "not there" before)
        let mut bad = Journal::initial(
            0,
            g(0),
            g(9),
            vec![
                Step::Shrink { num: 3, part: g(3), from_len: 40, new_len: 25 },
                Step::Create { num: 4, part: g(3), start: 45, len: 15 },
            ],
        );
        bad.done = 2;
        assert!(bad.validate(&l).is_err());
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
        assert!(!move_in_flight(None, None));
        assert!(!move_in_flight(Some(&between), None));
        assert!(move_in_flight(Some(&flying), None));
        // unverifiable = assume the worst
        assert!(move_in_flight(Some("garbage"), None));
        assert!(move_in_flight(Some(&flying.replace("done=0", "done=1")), None));
        // an offline shrink in flight keeps its own journal next to the queue
        assert!(move_in_flight(Some(&between), Some("kind=ntfs-shrink")));
        assert!(move_in_flight(None, Some("")));
        assert!(cancel_refusal(Some(&between), Some("kind=ntfs-shrink")).is_some());
        assert_eq!(rearm_plan(Some(&failed), Some(&between), Some("kind=ntfs-shrink"), false), Ok(true));
        // a failed run whose pending step is a file move re-arms: the move
        // converges on retry and carries no inner journal (#86)
        let signed = |done: usize| {
            let mut j = Journal::initial(
                0,
                g(0),
                g(9),
                vec![
                    Step::Files { num: 3, from: g(4), src: String::new(), to: g(3), dst: "_merged_D".into() },
                    Step::Delete { num: 4, part: g(4), start: 60, len: 40 },
                    Step::Extend { num: 3, part: g(3), from_len: 40, new_len: 80 },
                ],
            );
            j.done = done;
            j.to_signed()
        };
        assert_eq!(rearm_plan(Some(&failed), Some(&signed(0)), None, false), Ok(true));
        // a failed delete behind the files step does not re-arm on its own
        assert!(rearm_plan(Some(&failed), Some(&signed(1)), None, false).is_err());
        assert!(cancel_refusal(None, None).is_none());
        assert!(cancel_refusal(Some(&between), None).is_none());
        assert!(cancel_refusal(Some(&flying), None).is_some());
        assert_eq!(rearm_plan(None, Some(&flying), None, false), Ok(false));
        assert_eq!(rearm_plan(None, None, None, false), Ok(false));
        assert_eq!(rearm_plan(Some(&failed), Some(&flying), None, false), Ok(true));
        // a failed run with nothing in flight re-arms only while the queue
        // still validates on the live disk (#86)
        assert_eq!(rearm_plan(Some(&failed), Some(&between), None, true), Ok(true));
        assert_eq!(rearm_plan(Some(&failed), None, None, true), Ok(true));
        assert!(rearm_plan(Some(&failed), Some(&between), None, false).is_err());
        assert!(rearm_plan(Some(&failed), None, None, false).is_err());
        assert!(rearm_plan(Some(&ok), Some(&flying), None, true).is_err());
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
    fn winre_steps_are_refused_resizes_parse() {
        // the Winre* bracket can never be queued (no reagentc in PreOS); the
        // shrink ran online on the host before the queue and the extend is a
        // GPT write + FSCTL_EXTEND_VOLUME in the image (#86): parse ok,
        // validate binds
        for s in [Step::WinreDisable { num: 4, part: g(4) }, Step::WinreEnable { num: 4, part: g(4) }] {
            let mut j = queue();
            j.steps.push(s);
            assert!(Journal::from_text(&j.to_text()).is_err());
        }
        let q = composite();
        assert_eq!(Journal::from_text(&q.to_text()).unwrap().to_text(), q.to_text());
        assert_eq!(Journal::from_signed(&q.to_signed()).unwrap().to_text(), q.to_text());
        // a Winre step slipped past the parser is refused by validate too
        let mut bad = composite();
        bad.steps[0] = Step::WinreDisable { num: 5, part: g(5) };
        assert!(bad.validate(&layout()).is_err());
        assert!(run(&NullDev, &mut NullStore, &mut NullOps, &bad, alloc::Crash { step: None, chunks: None }, &mut |_, _, _| {}, &mut |_, _, _| {}).is_err());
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
