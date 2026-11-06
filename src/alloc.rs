//! The `allocate` composite: grow partition A by taking N bytes from partition B.
//!
//! Steps, in order: optionally reagentc /disable (when the running Windows' WinRE
//! partition must move), shrink B's NTFS+partition by what the gaps cannot cover
//! (delegated to Windows), move B and the partitions between A and B right by
//! however much is still needed at each one (the journaled engine), optionally
//! reagentc /enable, extend A into the free space that landed after it
//! (delegated to Windows). Unallocated gaps inside the span are consumed first —
//! each floored to a whole MiB — so a partition that already has enough room
//! behind it does not move at all, and B shrinks only by what the gaps cannot
//! provide. Each step boundary is durable in the composite journal;
//! a crash anywhere resumes. While a move runs, that move's engine journal rides
//! inside the composite journal (one durable file, no write-ordering hazard).

use crate::engine::{self, Dev, Journal, JournalStore, Layout, Part};
use crate::guid::{self, Guid};
use std::fmt::Write as _;

pub const MIB: u64 = 1 << 20;

/// One step of the composite, in execution order. Everything needed to redo or
/// verify the step is stored, so a journal alone suffices to resume.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    /// reagentc /disable before the running Windows' WinRE partition moves; its
    /// image is staged back into C:\Windows\System32\Recovery.
    WinreDisable { num: u32, part: Guid },
    /// Resize-Partition the donor down to `new_len` (`from_len` - what it releases).
    Shrink { num: u32, part: Guid, from_len: u64, new_len: u64 },
    /// partmove right by `to` - `from`: partition `part` from `from` to `to`,
    /// `length` bytes, original GPT type `orig_type`.
    Move { num: u32, part: Guid, orig_type: Guid, from: u64, to: u64, length: u64 },
    /// Resize-Partition the target up to `new_len` (`from_len` + size).
    Extend { num: u32, part: Guid, from_len: u64, new_len: u64 },
    /// reagentc /enable after the WinRE partition reached its new place, then
    /// reagentc /info must show it Enabled at the new location.
    WinreEnable { num: u32, part: Guid },
    /// The offline NTFS shrink (shrinkrun) of `part` from `from_len` to
    /// `new_len` bytes, start fixed: PreOS only, planned there from the
    /// quiescent volume (issue #13).
    NtfsShrink { num: u32, part: Guid, from_len: u64, new_len: u64 },
    /// fmove `src` (relative to `from`'s root; "" = the whole volume but
    /// splitmerge::ROOT_SKIP) into `dst` (relative to `to`'s root): PreOS only
    /// (issue #86), where no file is open. `num` is `to`'s number.
    Files { num: u32, from: Guid, src: String, to: Guid, dst: String },
    /// remove `part`'s GPT entry, [start, start+len): PreOS only, refused while
    /// anything but splitmerge::ROOT_SKIP is left on it. Gone with nothing
    /// else in its range is done.
    Delete { num: u32, part: Guid, start: u64, len: u64 },
    /// `split --preos` only: the partition the host created while reserving,
    /// recorded so queue validation pins its place like a pending step would.
    /// Only ever sits at done — a pending create is a stale or crafted queue,
    /// since the image never creates partitions.
    Create { num: u32, part: Guid, start: u64, len: u64 },
}

impl Step {
    pub fn kind(&self) -> &'static str {
        match self {
            Step::WinreDisable { .. } => "winre_disable",
            Step::Shrink { .. } => "shrink",
            Step::Move { .. } => "move",
            Step::Extend { .. } => "extend",
            Step::WinreEnable { .. } => "winre_enable",
            Step::NtfsShrink { .. } => "ntfs_shrink",
            Step::Files { .. } => "files",
            Step::Delete { .. } => "delete",
            Step::Create { .. } => "create",
        }
    }
    pub fn num(&self) -> u32 {
        match *self {
            Step::WinreDisable { num, .. }
            | Step::Shrink { num, .. }
            | Step::Move { num, .. }
            | Step::Extend { num, .. }
            | Step::WinreEnable { num, .. }
            | Step::NtfsShrink { num, .. }
            | Step::Files { num, .. }
            | Step::Delete { num, .. }
            | Step::Create { num, .. } => num,
        }
    }
    /// The partition GUID the step acts on (a Files step: the destination).
    pub fn part_guid(&self) -> &Guid {
        match self {
            Step::WinreDisable { part, .. }
            | Step::Shrink { part, .. }
            | Step::Move { part, .. }
            | Step::Extend { part, .. }
            | Step::WinreEnable { part, .. }
            | Step::NtfsShrink { part, .. }
            | Step::Delete { part, .. }
            | Step::Create { part, .. } => part,
            Step::Files { to, .. } => to,
        }
    }
    /// Every partition a pending step needs present (a Delete may already
    /// have run before its done was journaled: none).
    pub fn needs(&self) -> Vec<&Guid> {
        match self {
            Step::Files { from, to, .. } => vec![from, to],
            Step::Delete { .. } => vec![],
            s => vec![s.part_guid()],
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Status {
    Ok,
    Warn,
    Fail,
}

/// A pre-check result shown to the user (and to the GUI as a checklist).
#[derive(Clone, Debug)]
pub struct Check {
    pub id: &'static str,
    pub status: Status,
    pub name: String,
    pub detail: String,
    pub fix: String,
    /// a remedy the GUI can run for the user (see [Action])
    pub action: Option<Action>,
}

impl Check {
    pub fn new(id: &'static str, status: Status, name: impl Into<String>, detail: impl Into<String>) -> Check {
        Check { id, status, name: name.into(), detail: detail.into(), fix: String::new(), action: None }
    }
    pub fn fix(mut self, fix: impl Into<String>) -> Check {
        self.fix = fix.into();
        self
    }
    pub fn action(mut self, a: Action) -> Check {
        self.action = Some(a);
        self
    }
}

/// A fix the user can apply from the GUI, named in the check's JSON as action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// partmove pagefile --off <letters> --apply: move the pagefile off these drives
    PagefileOff(Vec<String>),
    /// restart Windows (a changed pagefile setting takes effect at boot)
    Reboot,
    /// partmove hibernate --off --apply: delete the running Windows' hiberfil.sys
    /// via CallNtPowerInformation(SystemReserveHiberFile); no reboot, no shell-out
    HibernateOff,
    /// partmove shadows --delete <volume> --apply: delete the shadow copies
    /// (restore points) whose diff area lives on the volume — destroys them
    DeleteShadows(String),
}

/// What a pure-geometry plan knows. Host-dependent checks (pagefile, shrinkable
/// space, BitLocker, WinRE location) are appended by the CLI.
#[derive(Clone, Debug)]
pub struct Plan {
    pub disk_guid: Guid,
    pub size: u64,
    /// partition numbers, for messages and JSON
    pub target: u32,
    pub donor: u32,
    /// partition GUIDs, for the journal (numbers are only display labels)
    pub target_id: Guid,
    pub donor_id: Guid,
    pub steps: Vec<Step>,
    /// numbers of every partition that moves (donor + in-betweens), in move order
    pub moves: Vec<u32>,
    /// partition numbers strictly between target and donor (the span inside
    /// which the plan rearranges; which of them move is `moves`)
    pub between: Vec<u32>,
    /// unallocated bytes between the target's end and the donor's start the
    /// plan draws on before shrinking the donor, each gap floored to a whole
    /// MiB; the donor releases `size - min(size, free)`
    pub free: u64,
    pub checks: Vec<Check>,
}

impl Plan {
    pub fn ok(&self) -> bool {
        self.checks.iter().all(|c| c.status != Status::Fail)
    }

    /// The composite journal written before the first disk mutation.
    pub fn journal(&self, disk: u32) -> AllocJournal {
        AllocJournal {
            disk,
            disk_guid: self.disk_guid,
            size: self.size,
            target: self.target_id,
            donor: self.donor_id,
            steps: self.steps.clone(),
            done: 0,
            inner: None,
        }
    }
}

/// The partitions with start in (a.start, b.start], sorted by start, each paired
/// with how far it must slide right to free `size` after a: g_i is the gap after
/// partition i (g0 sits between a's end and the first), counted floored to a
/// whole MiB so every shift is a MiB multiple and partitions keep their
/// alignment; shift_i = size - (g0 + ... + g_{i-1}), clamped at 0. Shifts are
/// non-increasing left to right and shift_i - shift_{i+1} <= g_i, so moving
/// right-to-left never overlaps; shift 0 means the gaps behind the partition
/// already cover the request and it stays put. The second return value is the
/// total floored gap space the plan consumes before shrinking the donor.
pub fn slide<'a>(l: &'a Layout, a: &'a Part, b: &'a Part, size: u64) -> (Vec<(&'a Part, u64)>, u64) {
    let mut mv: Vec<&Part> = l.parts.iter().filter(|p| p.start > a.start && p.start <= b.start).collect();
    mv.sort_by_key(|p| p.start);
    let mut out = Vec::with_capacity(mv.len());
    let mut prev_end = a.start + a.length;
    let mut free = 0u64;
    for p in mv {
        let gap = p.start.saturating_sub(prev_end) / MIB * MIB;
        free = free.saturating_add(gap);
        out.push((p, size.saturating_sub(free)));
        prev_end = p.start + p.length;
    }
    (out, free)
}

/// Plan the composite. `winre` is the partition number of the running Windows'
/// WinRE partition when reagentc knows one, so the step list can bracket its move
/// with /disable and /enable. Pure: all refusals surface as failed checks.
pub fn plan(l: &Layout, donor_num: u32, target_num: u32, size: u64, winre: Option<u32>) -> Plan {
    let mut checks = Vec::new();
    let mut steps = Vec::new();
    let disk_guid = l.disk_guid;
    let zero = Guid([0; 16]);
    let mut plan = Plan {
        disk_guid,
        size,
        target: target_num,
        donor: donor_num,
        target_id: zero,
        donor_id: zero,
        steps: Vec::new(),
        moves: Vec::new(),
        between: Vec::new(),
        free: 0,
        checks: Vec::new(),
    };

    let size_ok = if size == 0 || !size.is_multiple_of(MIB) {
        checks.push(
            Check::new("size", Status::Fail, crate::lang::t("サイズ", "Size"),format!("{size} bytes is not a whole number of MiB"))
                .fix(crate::lang::t("サイズは 1 MiB の倍数で指定してください", "give a size that is a multiple of 1 MiB")),
        );
        false
    } else {
        checks.push(Check::new("size", Status::Ok, crate::lang::t("サイズ", "Size"), format!("{} MiB", size / MIB)));
        true
    };

    let (a, b) = match (l.find_num(target_num), l.find_num(donor_num)) {
        (Some(a), Some(b)) => (a, b),
        _ => {
            checks.push(Check::new("parts", Status::Fail, crate::lang::t("パーティション", "Partitions"),"partition not found"));
            plan.checks = checks;
            return plan;
        }
    };
    plan.target_id = a.id;
    plan.donor_id = b.id;
    if a.id == b.id {
        checks.push(Check::new("parts", Status::Fail, crate::lang::t("パーティション", "Partitions"),"donor and target are the same partition"));
        plan.checks = checks;
        return plan;
    }
    if a.start > b.start {
        checks.push(
            Check::new("parts", Status::Fail, crate::lang::t("パーティション", "Partitions"),"the donor is before the target on the disk")
                .fix(crate::lang::t("--from には --to より後ろにあるパーティションを指定してください", "give --from a partition that lies after the --to partition")),
        );
        plan.checks = checks;
        return plan;
    }
    checks.push(Check::new("parts", Status::Ok, crate::lang::t("パーティション", "Partitions"),format!("#{target_num} <- #{donor_num}")));

    for (num, name) in [(target_num, "target"), (donor_num, "donor")] {
        let p = if num == target_num { a } else { b };
        let good = p.ptype == guid::BASIC_DATA || p.ptype == guid::RECOVERY;
        if !good {
            checks.push(Check::new(
                "kinds", Status::Fail, crate::lang::t("対象の種類", "Target kind"),
                format!("the {name} partition (type {}) cannot hold an NTFS volume that Windows resizes", p.ptype.type_name()),
            ));
        }
    }

    // every partition with start in (a.start, b.start] slides right by its own
    // shift: what `size` still needs after the floored gaps before it
    let (mv, free) = slide(l, a, b, size);
    plan.free = free;
    plan.between = mv.iter().filter(|p| p.0.id != b.id).map(|p| p.0.number).collect();
    let donor_shift = mv.last().map_or(0, |&(_, s)| s);
    // only partitions with a nonzero shift move or count for movable checks
    let moving: Vec<&Part> = mv.iter().filter(|&&(_, s)| s > 0).map(|&(p, _)| p).collect();
    let mut blocked = String::new();
    for p in &moving {
        plan.moves.push(p.number);
        let movable = p.ptype == guid::BASIC_DATA || p.ptype == guid::RECOVERY;
        if !movable {
            if !blocked.is_empty() {
                blocked.push_str(", ");
            }
            blocked.push_str(&format!("#{} ({})", p.number, p.ptype.type_name()));
        }
    }
    if blocked.is_empty() {
        let what: Vec<String> = moving.iter().map(|p| format!("#{}", p.number)).collect();
        checks.push(Check::new("movable", Status::Ok, crate::lang::t("移動するパーティション", "Partitions to move"),what.join(", ")));
    } else {
        checks.push(
            Check::new("movable", Status::Fail, crate::lang::t("移動するパーティション", "Partitions to move"),format!("{blocked} cannot be moved"))
                .fix(crate::lang::t(
                    "EFI システムパーティション・MSR・不明な種類のパーティションは起動中に動かせません",
                    "an EFI system partition, an MSR or a partition of unknown type cannot be moved while Windows runs",
                )),
        );
    }
    plan.moves.sort_unstable_by(|x, y| y.cmp(x)); // move order: nearest the disk end first

    let donor_len_ok = size_ok && b.length > donor_shift;
    if !donor_len_ok && size_ok {
        checks.push(
            Check::new("donor_len", Status::Fail, crate::lang::t("縮小側の容量", "Shrink side size"),format!("the donor is {} bytes, smaller than the request", b.length)),
        );
    }

    if size_ok && donor_len_ok && checks.iter().all(|c| c.status != Status::Fail) {
        // WinRE is disabled before anything touches its partition and re-enabled
        // after the moves, so a stranded mid-move state is never the live WinRE.
        if let Some(wp) = winre.and_then(|w| moving.iter().find(|p| p.number == w)) {
            steps.push(Step::WinreDisable { num: wp.number, part: wp.id });
        }
        // no Shrink at all when the gaps already cover the request
        if donor_shift > 0 {
            steps.push(Step::Shrink {
                num: b.number,
                part: b.id,
                from_len: b.length,
                new_len: b.length - donor_shift,
            });
        }
        for &(p, shift) in mv.iter().rev() {
            if shift == 0 {
                continue;
            }
            let length = if p.id == b.id { b.length - donor_shift } else { p.length };
            steps.push(Step::Move {
                num: p.number,
                part: p.id,
                orig_type: p.ptype,
                from: p.start,
                to: p.start + shift,
                length,
            });
        }
        if let Some(wp) = winre.and_then(|w| moving.iter().find(|p| p.number == w)) {
            steps.push(Step::WinreEnable { num: wp.number, part: wp.id });
        }
        steps.push(Step::Extend {
            num: a.number,
            part: a.id,
            from_len: a.length,
            new_len: a.length + size,
        });
    }

    plan.steps = steps;
    plan.checks = checks;
    plan
}

/// The durable composite journal. `done` counts finished steps; while a move runs,
/// `inner` is that move's engine journal (phase/chunk/done), kept in the same file
/// so there is no two-write ordering window.
#[derive(Clone, Debug)]
pub struct AllocJournal {
    pub disk: u32,
    pub disk_guid: Guid,
    pub size: u64,
    pub target: Guid,
    pub donor: Guid,
    pub steps: Vec<Step>,
    pub done: usize,
    pub inner: Option<Journal>,
}

/// Persistence for the composite journal (a file on disk; the PBT fakes it).
pub trait AllocStore {
    fn save(&mut self, j: &AllocJournal) -> Result<(), String>;
    /// The whole operation finished; the journal file goes away.
    fn remove(&mut self) -> Result<(), String>;
}

impl AllocJournal {
    pub fn to_text(&self) -> String {
        let mut s = String::new();
        let _ = writeln!(s, "kind=alloc");
        let _ = writeln!(s, "disk={}", self.disk);
        let _ = writeln!(s, "disk_guid={}", self.disk_guid);
        let _ = writeln!(s, "size={}", self.size);
        let _ = writeln!(s, "target={}", self.target);
        let _ = writeln!(s, "donor={}", self.donor);
        let _ = writeln!(s, "done={}", self.done);
        let _ = writeln!(s, "steps={}", self.steps.len());
        for (i, step) in self.steps.iter().enumerate() {
            let _ = writeln!(s, "s{i}={}", step_text(step));
        }
        if let Some(j) = &self.inner {
            let _ = write!(s, "inner={}:{}:{}", phase_tag(j.phase), j.chunk, j.done);
            if let Some(e) = &j.extents {
                let _ = write!(s, ":{}", engine::extents_text(e));
            }
            let _ = writeln!(s);
        }
        s
    }

    pub fn from_text(text: &str) -> Result<AllocJournal, String> {
        let mut kind = None;
        let mut disk = None;
        let mut disk_guid = None;
        let mut size = None;
        let mut target = None;
        let mut donor = None;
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
                    "size" => size = Some(v.parse::<u64>().map_err(|_| "journal: bad size")?),
                    "target" => target = Some(Guid::parse(v).ok_or("journal: bad target")?),
                    "donor" => donor = Some(Guid::parse(v).ok_or("journal: bad donor")?),
                    "done" => done = Some(v.parse::<usize>().map_err(|_| "journal: bad done")?),
                    "steps" => nsteps = Some(v.parse::<usize>().map_err(|_| "journal: bad steps")?),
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
        if kind.as_deref() != Some("alloc") {
            return Err("not an allocate journal".into());
        }
        let (disk, disk_guid, size, target, donor, done, nsteps) = match (disk, disk_guid, size, target, donor, done, nsteps) {
            (Some(a), Some(b), Some(c), Some(d), Some(e), Some(f), Some(g)) => (a, b, c, d, e, f, g),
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
            steps.push(parse_step(v).ok_or("journal: bad step")?);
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
                let phase = it.next().and_then(parse_phase).ok_or("journal: bad inner phase")?;
                let chunk: u64 = it.next().and_then(|v| v.parse().ok()).ok_or("journal: bad inner chunk")?;
                let cdone: u64 = it.next().and_then(|v| v.parse().ok()).ok_or("journal: bad inner done")?;
                // field 4 (v0.4+): the move's copy extents; a v0.3.x inner has none
                // and resumes as a full copy
                let extents = match it.next() {
                    None | Some("") => None,
                    Some(v) => Some(engine::parse_extents(v, length).ok_or("journal: bad inner")?),
                };
                let j = Journal {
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
                    // abs_diff, as in preos: a left move must not wrap past the check
                    || chunk > to.abs_diff(from)
                    || (phase == engine::Phase::Hide && cdone > 0)
                {
                    return Err("journal: bad inner".into());
                }
                Some(j)
            }
        };
        Ok(AllocJournal { disk, disk_guid, size, target, donor, steps, done, inner })
    }
}

pub(crate) fn phase_tag(p: engine::Phase) -> &'static str {
    match p {
        engine::Phase::Hide => "hide",
        engine::Phase::Copy => "copy",
        engine::Phase::Finish => "finish",
    }
}

pub(crate) fn parse_phase(s: &str) -> Option<engine::Phase> {
    match s {
        "hide" => Some(engine::Phase::Hide),
        "copy" => Some(engine::Phase::Copy),
        "finish" => Some(engine::Phase::Finish),
        _ => None,
    }
}

pub(crate) fn step_text(s: &Step) -> String {
    match s {
        Step::WinreDisable { num, part } => format!("winre_disable:{num}:{part}"),
        Step::Shrink { num, part, from_len, new_len } => format!("shrink:{num}:{part}:{from_len}:{new_len}"),
        Step::Move { num, part, orig_type, from, to, length } => {
            format!("move:{num}:{part}:{from}:{to}:{length}:{orig_type}")
        }
        Step::Extend { num, part, from_len, new_len } => format!("extend:{num}:{part}:{from_len}:{new_len}"),
        Step::WinreEnable { num, part } => format!("winre_enable:{num}:{part}"),
        Step::NtfsShrink { num, part, from_len, new_len } => format!("ntfs_shrink:{num}:{part}:{from_len}:{new_len}"),
        Step::Files { num, from, src, to, dst } => {
            format!("files:{num}:{from}:{to}:{}:{}", crate::splitmerge::hex(src), crate::splitmerge::hex(dst))
        }
        Step::Delete { num, part, start, len } => format!("delete:{num}:{part}:{start}:{len}"),
        Step::Create { num, part, start, len } => format!("create:{num}:{part}:{start}:{len}"),
    }
}

pub(crate) fn parse_step(s: &str) -> Option<Step> {
    let mut it = s.split(':');
    let kind = it.next()?;
    let num = it.next().and_then(|v| v.parse::<u32>().ok())?;
    let g = |it: &mut std::str::Split<'_, char>| it.next().and_then(Guid::parse);
    let n = |it: &mut std::str::Split<'_, char>| it.next().and_then(|v| v.parse::<u64>().ok());
    match kind {
        "winre_disable" => Some(Step::WinreDisable { num, part: g(&mut it)? }),
        "winre_enable" => Some(Step::WinreEnable { num, part: g(&mut it)? }),
        "shrink" => Some(Step::Shrink { num, part: g(&mut it)?, from_len: n(&mut it)?, new_len: n(&mut it)? }),
        "extend" => Some(Step::Extend { num, part: g(&mut it)?, from_len: n(&mut it)?, new_len: n(&mut it)? }),
        "ntfs_shrink" => Some(Step::NtfsShrink { num, part: g(&mut it)?, from_len: n(&mut it)?, new_len: n(&mut it)? }),
        "move" => Some(Step::Move {
            num,
            part: g(&mut it)?,
            from: n(&mut it)?,
            to: n(&mut it)?,
            length: n(&mut it)?,
            orig_type: g(&mut it)?,
        }),
        "files" => {
            let (from, to) = (g(&mut it)?, g(&mut it)?);
            let src = crate::splitmerge::unhex(it.next()?).ok()?;
            let dst = crate::splitmerge::unhex(it.next()?).ok()?;
            // a path never climbs out of its volume root
            let sane = |p: &str| !p.starts_with('\\') && !p.contains(':') && !p.split('\\').any(|c| c == ".." || c == ".");
            if dst.is_empty() || !sane(&src) || !sane(&dst) || from == to {
                return None;
            }
            Some(Step::Files { num, from, src, to, dst })
        }
        "delete" => Some(Step::Delete { num, part: g(&mut it)?, start: n(&mut it)?, len: n(&mut it)? }),
        "create" => Some(Step::Create { num, part: g(&mut it)?, start: n(&mut it)?, len: n(&mut it)? }),
        _ => None,
    }
}

/// Where the simulated crash fires (test/debug only).
#[derive(Clone, Copy, Debug, Default)]
pub struct Crash {
    /// crash just before executing the Nth step (1-based, as displayed)
    pub step: Option<u64>,
    /// forwarded to each move's engine run: crash after N chunks of that move
    pub chunks: Option<u64>,
}

/// Host operations the composite delegates to Windows (so the state machine stays
/// testable): NTFS-aware partition resize, and reagentc.
pub trait Ops {
    /// Resize-Partition `part` to exactly `new_len` bytes (filesystem included).
    fn resize(&mut self, part: &Guid, new_len: u64) -> Result<(), String>;
    /// `false`: reagentc /disable. `true`: /enable (with the image re-registered
    /// at partition `num`'s new location) and verify it reports Enabled.
    fn winre(&mut self, enable: bool, num: u32) -> Result<(), String>;
    /// The offline NTFS shrink, idempotent: an inner shrinkrun journal is
    /// resumed, a partition already at `new_len` with none is done. Only the
    /// PreOS image runs it.
    fn ntfs_shrink(&mut self, _part: &Guid, _from_len: u64, _new_len: u64) -> Result<(), String> {
        Err("the offline NTFS shrink runs only in PreOS".into())
    }
    /// fmove `src` on `from` into `dst` on `to` (redo converges: a move
    /// re-walks what is left). Only the PreOS image runs it.
    fn files(&mut self, _from: &Guid, _src: &str, _to: &Guid, _dst: &str) -> Result<(), String> {
        Err("a queued file move runs only in PreOS".into())
    }
    /// Called once before the first pending `Files` step runs, with every
    /// pending Files step: the PreOS image scans them all now, so a later
    /// folder's refusal does not strand folders already moved (#86). The
    /// per-step checks stay — a resume re-runs this on what is left.
    fn files_preflight(&mut self, _pending: &[&Step]) -> Result<(), String> {
        Ok(())
    }
    /// Remove `part`'s entry, refused while it holds anything but
    /// splitmerge::ROOT_SKIP. Only the PreOS image runs it.
    fn delete(&mut self, _part: &Guid) -> Result<(), String> {
        Err("a queued delete runs only in PreOS".into())
    }
}

/// JournalStore the engine sees while running one move step: every save rewrites
/// the whole composite journal with `inner` set, `remove` clears it (the step is
/// about to be marked done by the composite).
struct Shim<'a, S: AllocStore> {
    store: &'a mut S,
    j: &'a mut AllocJournal,
}
impl<S: AllocStore> JournalStore for Shim<'_, S> {
    fn save(&mut self, inner: &Journal) -> Result<(), String> {
        self.j.inner = Some(inner.clone());
        self.store.save(self.j)
    }
    fn remove(&mut self) -> Result<(), String> {
        self.j.inner = None;
        self.store.save(self.j)
    }
}

/// Run the composite to completion, resuming whatever `j` says is already done.
/// `on_step(n, step, finished)` fires at each boundary; `on_progress(n, done,
/// total)` forwards a move's copy progress. `step` events use the journal's
/// done index.
pub fn run<D: Dev, S: AllocStore, O: Ops>(
    d: &D,
    store: &mut S,
    ops: &mut O,
    mut j: AllocJournal,
    crash: Crash,
    on_step: &mut dyn FnMut(u32, &Step, bool),
    on_progress: &mut dyn FnMut(u64, u64, u64),
) -> Result<(), String> {
    if j.done > j.steps.len() {
        return Err("journal: done beyond steps".into());
    }
    // disk numbers can shift between boots; the GUID is what the journal is bound to
    let l = d.layout()?;
    if l.disk_guid != j.disk_guid {
        return Err("journal's disk GUID does not match; refusing".into());
    }
    // every partition the journal names must still exist — checked before any op,
    // so a crafted journal cannot run real work and only then fail
    // (a done step may name one a later Delete removed)
    if j.steps[j.done..].iter().any(|s| s.needs().iter().any(|g| l.find_id(g).is_none())) {
        return Err("journal's partition is gone".into());
    }
    // all pending file moves are scanned before the first one runs: a later
    // folder's refusal must not strand earlier folders already moved (#86)
    let files: Vec<&Step> = j.steps[j.done..].iter().filter(|s| matches!(s, Step::Files { .. })).collect();
    if !files.is_empty() {
        ops.files_preflight(&files)?;
    }
    // the durable record exists before the first step's mutation
    store.save(&j)?;
    while j.done < j.steps.len() {
        let i = j.done;
        let step = j.steps[i].clone();
        if crash.step == Some(i as u64 + 1) {
            // the durable record already points at this step; just persist and die
            store.save(&j)?;
            return Err(engine::SIMULATED_CRASH.into());
        }
        on_step(i as u32 + 1, &step, false);
        match &step {
            Step::WinreDisable { num, .. } => ops.winre(false, *num)?,
            Step::WinreEnable { num, .. } => ops.winre(true, *num)?,
            Step::Shrink { part, from_len, new_len, .. }
            | Step::Extend { part, from_len, new_len, .. } => resize_step(d, ops, part, *from_len, *new_len)?,
            Step::Move { .. } => move_step(d, store, &mut j, &step, crash.chunks, i as u64 + 1, on_progress)?,
            Step::NtfsShrink { part, from_len, new_len, .. } => ops.ntfs_shrink(part, *from_len, *new_len)?,
            Step::Files { from, src, to, dst, .. } => ops.files(from, src, to, dst)?,
            Step::Delete { part, start, len, .. } => delete_step(d, ops, part, *start, *len)?,
            Step::Create { .. } => return Err("journal: a create only ever runs on the host while reserving".into()),
        }
        j.done += 1;
        j.inner = None;
        store.save(&j)?;
        on_step(i as u32 + 1, &step, true);
    }
    store.remove()
}

/// Idempotent delete: gone with nothing else in its range is a delete a crash
/// cut off before its done; another partition there means the disk changed.
fn delete_step<D: Dev, O: Ops>(d: &D, ops: &mut O, part: &Guid, start: u64, len: u64) -> Result<(), String> {
    let l = d.layout()?;
    match l.find_id(part) {
        Some(p) if p.start == start && p.length == len => ops.delete(part),
        Some(p) => Err(format!("the partition to delete is at {} ({} bytes), not where the journal says; refusing", p.start, p.length)),
        None if l.parts.iter().any(|p| p.start < start + len && start < p.start + p.length) => {
            Err("the deleted partition's range holds another partition: the disk changed; refusing".into())
        }
        None => Ok(()),
    }
}

/// Idempotent resize: a crash can strand a resize between doing it and recording
/// it, so an already-right size is a success and anything unexpected is refused.
fn resize_step<D: Dev, O: Ops>(d: &D, ops: &mut O, part: &Guid, from_len: u64, new_len: u64) -> Result<(), String> {
    let l = d.layout()?;
    let p = l.find_id(part).ok_or_else(|| "journal's partition is gone".to_string())?;
    // A crash may land between the partition-length write and the filesystem
    // extend (Resize-Partition does the second half itself; the PreOS path
    // writes the GPT entry and FSCTL_EXTEND_VOLUME separately). At the goal
    // length the step is done only when an NTFS on it already reaches the end;
    // a short fs falls through so the op can redo just the extend.
    if p.length == new_len && fs_covers(d, p.start, new_len) {
        return Ok(());
    }
    if p.length != from_len && p.length != new_len {
        return Err(format!(
            "partition length is {} bytes, neither the plan's {} nor the goal {}; refusing",
            p.length, from_len, new_len
        ));
    }
    ops.resize(part, new_len)
}

/// Whether the filesystem on the partition at `start` already fills `len`
/// bytes. NTFS's BPB `total_sectors` is the volume size and may sit one sector
/// short of the partition (the backup boot sector is outside the filesystem).
/// A non-NTFS boot sector means only the partition length was ever written, so
/// the fs counts as covering it; an unreadable sector means redo the step.
fn fs_covers<D: Dev>(d: &D, start: u64, len: u64) -> bool {
    let mut boot = [0u8; 512];
    match d.read_at(start, &mut boot) {
        Ok(()) => crate::clone::NtfsGeom::parse(&boot)
            .map(|g| g.total_sectors * g.bytes_per_sector + g.bytes_per_sector >= len)
            .unwrap_or(true),
        Err(_) => false,
    }
}

fn move_step<D: Dev, S: AllocStore>(
    d: &D,
    store: &mut S,
    j: &mut AllocJournal,
    step: &Step,
    crash_chunks: Option<u64>,
    n: u64,
    on_progress: &mut dyn FnMut(u64, u64, u64),
) -> Result<(), String> {
    let Step::Move { num, part, orig_type, from, to, length } = *step else { return Ok(()) };
    let inner = match j.inner.take() {
        // a move was in flight: the engine validates its own journal against the disk
        Some(inner) => inner,
        None => {
            let l = d.layout()?;
            let p = l.find_id(&part).ok_or_else(|| "journal's partition is gone".to_string())?;
            if p.start == to && p.length == length && p.ptype == orig_type {
                return Ok(()); // finished behind the journal's back (crash at the boundary)
            }
            if p.start != from || p.length != length {
                return Err(format!(
                    "partition #{num} is at {} ({} bytes), the journal expects {} ({} bytes); refusing",
                    p.start, p.length, from, length
                ));
            }
            if p.ptype != orig_type {
                // MOVING without an embedded journal means the disk was touched outside
                // this composite's record — never guess from there.
                return Err(format!("partition #{num} type changed; refusing"));
            }
            // numbers are display labels: re-resolve by GUID in case entries were reordered
            engine::plan(j.disk, &l, d.sector_size(), p.number, to, engine::MAX_CHUNK)?
        }
    };
    let mut shim = Shim { store, j };
    engine::run(d, &mut shim, inner, crash_chunks, &mut |done, total| on_progress(n, done, total))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{Layout, Part};

    fn g(n: u8) -> Guid {
        let mut b = [0x22u8; 16];
        b[0] = n;
        Guid(b)
    }

    fn part(num: u32, start: u64, len: u64, ty: Guid) -> Part {
        Part { number: num, start, length: len, ptype: ty, id: g(num as u8) }
    }

    /// A | rec | B on a 1000-unit disk: A [10,40), rec [40,50), B [50,90), free tail.
    fn layout() -> Layout {
        Layout {
            disk_guid: g(0),
            usable_start: 0,
            usable_end: 1000 * MIB,
            parts: vec![
                part(1, 0, 10 * MIB, guid::EFI),
                part(2, 10 * MIB, 30 * MIB, guid::BASIC_DATA),
                part(3, 40 * MIB, 10 * MIB, guid::RECOVERY),
                part(4, 50 * MIB, 40 * MIB, guid::BASIC_DATA),
            ],
        }
    }

    #[test]
    fn plan_simple() {
        let p = plan(&layout(), 4, 2, 20 * MIB, None);
        assert!(p.ok(), "{:?}", p.checks);
        let kinds: Vec<&str> = p.steps.iter().map(|s| s.kind()).collect();
        assert_eq!(kinds, ["shrink", "move", "move", "extend"]);
        // donor moves first (nearest the end), then the in-between recovery
        match &p.steps[1] {
            Step::Move { num, from, to, length, .. } => {
                assert_eq!((*num, *from, *to, *length), (4, 50 * MIB, 70 * MIB, 20 * MIB));
            }
            s => panic!("{s:?}"),
        }
        match &p.steps[2] {
            Step::Move { num, to, length, .. } => assert_eq!((*num, *to, *length), (3, 60 * MIB, 10 * MIB)),
            s => panic!("{s:?}"),
        }
        match &p.steps[3] {
            Step::Extend { num, new_len, .. } => assert_eq!((*num, *new_len), (2, 50 * MIB)),
            s => panic!("{s:?}"),
        }
        assert_eq!(p.moves, vec![4, 3]);
        assert_eq!(p.between, vec![3]);
    }

    #[test]
    fn plan_with_winre() {
        let p = plan(&layout(), 4, 2, 20 * MIB, Some(3));
        let kinds: Vec<&str> = p.steps.iter().map(|s| s.kind()).collect();
        assert_eq!(kinds, ["winre_disable", "shrink", "move", "move", "winre_enable", "extend"]);
        assert!(p.ok());
        // a WinRE partition that does not move adds no steps
        let p2 = plan(&layout(), 4, 2, 20 * MIB, Some(1));
        assert_eq!(p2.steps.len(), 4);
    }

    /// The issue's example: #1 8 GiB, #2 recovery 600 MiB, a 2 GiB gap, #3 12
    /// GiB; allocating 1 GiB moves only the recovery partition, no shrink.
    #[test]
    fn plan_uses_existing_gap() {
        let gib = 1024 * MIB;
        let l = Layout {
            disk_guid: g(0),
            usable_start: 0,
            usable_end: 40 * gib,
            parts: vec![
                part(1, 0, 8 * gib, guid::BASIC_DATA),
                part(2, 8 * gib, 600 * MIB, guid::RECOVERY),
                part(3, 10 * gib + 600 * MIB, 12 * gib, guid::BASIC_DATA),
            ],
        };
        let p = plan(&l, 3, 1, gib, None);
        assert!(p.ok(), "{:?}", p.checks);
        assert_eq!(p.free, 2 * gib);
        let kinds: Vec<&str> = p.steps.iter().map(|s| s.kind()).collect();
        assert_eq!(kinds, ["move", "extend"]);
        match &p.steps[0] {
            Step::Move { num, from, to, length, .. } => {
                assert_eq!((*num, *from, *to, *length), (2, 8 * gib, 9 * gib, 600 * MIB));
            }
            s => panic!("{s:?}"),
        }
        match &p.steps[1] {
            Step::Extend { num, new_len, .. } => assert_eq!((*num, *new_len), (1, 9 * gib)),
            s => panic!("{s:?}"),
        }
        assert_eq!(p.moves, vec![2]);
        assert_eq!(p.between, vec![2]);
    }

    /// The gap right after the target covers the whole request: nothing moves.
    #[test]
    fn plan_extend_only_when_gap_covers() {
        let l = Layout {
            disk_guid: g(0),
            usable_start: 0,
            usable_end: 1000 * MIB,
            parts: vec![
                part(1, 0, 10 * MIB, guid::BASIC_DATA),
                part(2, 30 * MIB, 10 * MIB, guid::BASIC_DATA),
                part(3, 40 * MIB, 10 * MIB, guid::BASIC_DATA),
            ],
        };
        let p = plan(&l, 3, 1, 10 * MIB, None);
        assert!(p.ok(), "{:?}", p.checks);
        assert_eq!(p.free, 20 * MIB);
        assert!(p.moves.is_empty());
        let kinds: Vec<&str> = p.steps.iter().map(|s| s.kind()).collect();
        assert_eq!(kinds, ["extend"]);
    }

    /// A sub-MiB remainder of a gap cannot be used: 2.5 MiB counts as 2, so the
    /// donor still releases 1 MiB.
    #[test]
    fn plan_floors_gaps_to_mib() {
        let l = Layout {
            disk_guid: g(0),
            usable_start: 0,
            usable_end: 1000 * MIB,
            parts: vec![
                part(1, 0, 10 * MIB, guid::BASIC_DATA),
                part(2, 10 * MIB, 10 * MIB, guid::BASIC_DATA),
                part(3, 45 * MIB / 2, 20 * MIB, guid::BASIC_DATA), // starts at 22.5 MiB
            ],
        };
        let p = plan(&l, 3, 1, 3 * MIB, None);
        assert!(p.ok(), "{:?}", p.checks);
        assert_eq!(p.free, 2 * MIB);
        match &p.steps[0] {
            Step::Shrink { new_len, .. } => assert_eq!(*new_len, 19 * MIB),
            s => panic!("{s:?}"),
        }
    }

    /// g0=2, g1=8 MiB: #2 slides 8, the EFI partition and the donor stay put, so
    /// the unmovable type is no refusal and there is no shrink.
    #[test]
    fn plan_unmovable_nonmover_is_not_checked() {
        let l = Layout {
            disk_guid: g(0),
            usable_start: 0,
            usable_end: 1000 * MIB,
            parts: vec![
                part(1, 0, 10 * MIB, guid::BASIC_DATA),
                part(2, 12 * MIB, 10 * MIB, guid::BASIC_DATA),
                part(3, 30 * MIB, 5 * MIB, guid::EFI),
                part(4, 40 * MIB, 10 * MIB, guid::BASIC_DATA),
            ],
        };
        let p = plan(&l, 4, 1, 10 * MIB, None);
        assert!(p.ok(), "{:?}", p.checks);
        assert_eq!(p.free, 15 * MIB);
        assert_eq!(p.moves, vec![2]);
        let kinds: Vec<&str> = p.steps.iter().map(|s| s.kind()).collect();
        assert_eq!(kinds, ["move", "extend"]);
        match &p.steps[0] {
            Step::Move { num, to, .. } => assert_eq!((*num, *to), (2, 20 * MIB)),
            s => panic!("{s:?}"),
        }
        // a WinRE partition that stays put inside the span gets no bracket either
        let p2 = plan(&l, 4, 1, 10 * MIB, Some(3));
        assert_eq!(p2.steps.len(), 2);
    }

    #[test]
    fn plan_refusals() {
        // unaligned size
        assert!(!plan(&layout(), 4, 2, 20 * MIB + 1, None).ok());
        // zero
        assert!(!plan(&layout(), 4, 2, 0, None).ok());
        // donor before target
        assert!(!plan(&layout(), 2, 4, 20 * MIB, None).ok());
        // same
        assert!(!plan(&layout(), 2, 2, 20 * MIB, None).ok());
        // donor smaller than the request
        assert!(!plan(&layout(), 4, 2, 40 * MIB, None).ok());
        // EFI/MSR in the way
        let mut l = layout();
        l.parts[2].ptype = guid::EFI;
        assert!(!plan(&l, 4, 2, 20 * MIB, None).ok());
        // unknown kind in the way
        l.parts[2].ptype = g(99);
        assert!(!plan(&l, 4, 2, 20 * MIB, None).ok());
        // a MOVING partition in the way
        l.parts[2].ptype = guid::MOVING;
        assert!(!plan(&l, 4, 2, 20 * MIB, None).ok());
        // missing partition
        assert!(!plan(&layout(), 9, 2, 20 * MIB, None).ok());
        // EFI as target
        assert!(!plan(&layout(), 4, 1, 20 * MIB, None).ok());
    }

    #[test]
    fn journal_roundtrip() {
        let p = plan(&layout(), 4, 2, 20 * MIB, Some(3));
        let mut j = p.journal(7);
        j.done = 2;
        j.inner = Some(Journal {
            disk: 7,
            disk_guid: p.disk_guid,
            part_id: g(4),
            orig_type: guid::BASIC_DATA,
            old_start: 50 * MIB,
            new_start: 70 * MIB,
            length: 20 * MIB,
            chunk: 4 * MIB,
            phase: crate::engine::Phase::Copy,
            done: 5 * MIB,
            extents: Some(vec![(0, 4 * MIB), (8 * MIB, MIB)]),
        });
        let t = j.to_text();
        let j2 = AllocJournal::from_text(&t).unwrap();
        assert_eq!(j2.disk, 7);
        assert_eq!(j2.done, 2);
        assert_eq!(j2.steps.len(), 6);
        let inner = j2.inner.unwrap();
        assert_eq!((inner.chunk, inner.done), (4 * MIB, 5 * MIB));
        assert_eq!(inner.part_id, g(4));
        assert_eq!(inner.extents, Some(vec![(0, 4 * MIB), (8 * MIB, MIB)]));
    }

    #[test]
    fn journal_rejects_inconsistent() {
        let p = plan(&layout(), 4, 2, 20 * MIB, None);
        let good = p.journal(7).to_text();
        assert!(AllocJournal::from_text(&good).is_ok());
        // not an alloc journal
        assert!(AllocJournal::from_text("disk=1\ndone=0\n").is_err());
        // done beyond steps
        let bad = good.replacen("done=0", "done=9", 1);
        assert!(AllocJournal::from_text(&bad).is_err());
        // inner on a non-move step (step 0 is shrink)
        let bad = good.replace("steps=4", "steps=4\ninner=copy:1048576:512");
        assert!(AllocJournal::from_text(&bad).is_err());
        // bogus inner
        let p2 = plan(&layout(), 4, 2, 20 * MIB, Some(3));
        let mut j2 = p2.journal(7);
        j2.done = 2; // step 2 is the donor move
        let t2 = j2.to_text() + "inner=copy:0:0\n";
        assert!(AllocJournal::from_text(&t2).is_err());
        // the inner chunk is bounded by the move distance in either direction
        // (PreOS runs left moves through this format too)
        for (from, to) in [(20 * MIB, 40 * MIB), (40 * MIB, 20 * MIB)] {
            let j = AllocJournal {
                disk: 7,
                disk_guid: g(0),
                size: 0,
                target: g(3),
                donor: g(3),
                steps: vec![Step::Move { num: 3, part: g(3), orig_type: guid::BASIC_DATA, from, to, length: 10 * MIB }],
                done: 0,
                inner: None,
            };
            let with = |chunk: u64| AllocJournal::from_text(&format!("{}inner=copy:{chunk}:0\n", j.to_text()));
            assert!(with(20 * MIB).is_ok(), "{from}->{to}: chunk == distance");
            assert!(with(20 * MIB + 512).is_err(), "{from}->{to}: chunk past the distance");
            // a hide journal is written before any copy: no progress allowed
            let hide = |cdone: u64| AllocJournal::from_text(&format!("{}inner=hide:{MIB}:{cdone}\n", j.to_text()));
            assert!(hide(0).is_ok(), "{from}->{to}: hide");
            assert!(hide(512).is_err(), "{from}->{to}: hide with progress");
        }
    }

    // ---- state machine on an in-memory disk ----

    struct Mem {
        l: std::cell::RefCell<Layout>,
        data: std::cell::RefCell<Vec<u8>>,
        ss: u64,
    }
    impl Dev for Mem {
        type Buf = Vec<u8>;
        fn buffer(&self, len: usize) -> Vec<u8> {
            vec![0; len]
        }
        fn sector_size(&self) -> u64 {
            self.ss
        }
        fn layout(&self) -> Result<Layout, String> {
            Ok(self.l.borrow().clone())
        }
        fn set_part(&self, id: &Guid, start: u64, ptype: Guid) -> Result<(), String> {
            let mut l = self.l.borrow_mut();
            let p = l.parts.iter_mut().find(|p| p.id == *id).unwrap();
            p.start = start;
            p.ptype = ptype;
            Ok(())
        }
        fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<(), String> {
            buf.copy_from_slice(&self.data.borrow()[off as usize..off as usize + buf.len()]);
            Ok(())
        }
        fn write_at(&self, off: u64, buf: &[u8]) -> Result<(), String> {
            self.data.borrow_mut()[off as usize..off as usize + buf.len()].copy_from_slice(buf);
            Ok(())
        }
        fn lock_volume(&self, _s: u64, _l: u64) -> Result<(), String> {
            Ok(())
        }
    }

    struct Store {
        text: Option<String>,
    }
    impl AllocStore for Store {
        fn save(&mut self, j: &AllocJournal) -> Result<(), String> {
            self.text = Some(j.to_text());
            Ok(())
        }
        fn remove(&mut self) -> Result<(), String> {
            self.text = None;
            Ok(())
        }
    }

    #[test]
    fn plan_kind_check_names_the_right_partition_and_plans_nothing() {
        for (num, ty, who) in [(2usize, guid::MSR, "the target"), (4, guid::EFI, "the donor")] {
            let mut l = layout();
            l.parts[num - 1].ptype = ty;
            let p = plan(&l, 4, 2, 20 * MIB, None);
            let c = p.checks.iter().find(|c| c.id == "kinds").expect("kinds check");
            assert_eq!(c.status, Status::Fail);
            assert!(c.detail.starts_with(who), "{who}: {}", c.detail);
            // a failed plan carries no steps at all
            assert!(!p.ok() && p.steps.is_empty(), "{who}: {:?}", p.steps);
        }
    }

    #[test]
    fn plan_lists_every_unmovable_partition_once() {
        // ESP and MSR between target and donor both have to slide: both named, comma separated
        let mut l = layout();
        l.parts[2] = part(3, 40 * MIB, 5 * MIB, guid::EFI);
        l.parts.push(part(5, 45 * MIB, 5 * MIB, guid::MSR));
        l.parts.sort_by_key(|p| p.start);
        let p = plan(&l, 4, 2, 20 * MIB, None);
        let c = p.checks.iter().find(|c| c.id == "movable").expect("movable check");
        assert_eq!(c.status, Status::Fail);
        assert!(!c.detail.starts_with(", "), "{}", c.detail);
        assert_eq!(c.detail.matches(", #").count(), 1, "{}", c.detail);
        assert!(c.detail.contains("#3 (") && c.detail.contains("#5 ("), "{}", c.detail);
    }

    #[test]
    fn journal_step_count_bounds() {
        let good = plan(&layout(), 4, 2, 20 * MIB, None).journal(7).to_text(); // 4 steps
        assert!(AllocJournal::from_text(&good.replacen("done=0", "done=4", 1)).is_ok(), "finished, not yet removed");
        let empty = AllocJournal { steps: vec![], ..AllocJournal::from_text(&good).unwrap() };
        assert!(AllocJournal::from_text(&empty.to_text()).is_err(), "no steps");
    }

    #[test]
    fn run_refuses_a_partition_moved_behind_its_back() {
        // the donor sits 5 MiB right of where the journal says: never move it from there
        let (mem, plan) = world();
        mem.l.borrow_mut().parts.iter_mut().find(|p| p.number == 4).unwrap().start = 55 * MIB;
        let mut store = Store { text: None };
        let mut ops = Fake { mem: &mem, calls: std::cell::RefCell::new(Vec::new()) };
        let r = run(&mem, &mut store, &mut ops, plan.journal(7), Crash::default(), &mut |_, _, _| {}, &mut |_, _, _| {});
        assert!(r.as_ref().is_err_and(|e| e.contains("the journal expects")), "{r:?}");
        assert_eq!(mem.l.borrow().parts.iter().find(|p| p.number == 4).unwrap().start, 55 * MIB);
    }

    #[test]
    fn shim_remove_clears_the_inner_move_durably() {
        // the engine's remove ends a move step: the composite record must drop the
        // inner journal right then, not only at the composite's next save
        let p = plan(&layout(), 4, 2, 20 * MIB, Some(3));
        let mut j = p.journal(7);
        j.done = 2; // the donor move
        let t = format!("{}inner=copy:{MIB}:0\n", j.to_text());
        let mut j = AllocJournal::from_text(&t).unwrap();
        let inner = j.inner.clone().unwrap();
        let mut store = Store { text: None };
        let mut shim = Shim { store: &mut store, j: &mut j };
        shim.save(&inner).unwrap();
        assert!(store.text.as_deref().unwrap().contains("inner="));
        let mut shim = Shim { store: &mut store, j: &mut j };
        shim.remove().unwrap();
        assert!(!store.text.as_deref().unwrap().contains("inner="), "{:?}", store.text);
        assert!(j.inner.is_none());
    }

    struct FakeOps;
    impl FakeOps {
        fn set_len(mem: &Mem, part: &Guid, new_len: u64) {
            let mut l = mem.l.borrow_mut();
            let p = l.parts.iter_mut().find(|p| p.id == *part).unwrap();
            p.length = new_len;
        }
    }
    struct Fake<'a> {
        mem: &'a Mem,
        calls: std::cell::RefCell<Vec<String>>,
    }
    impl Ops for Fake<'_> {
        fn resize(&mut self, part: &Guid, new_len: u64) -> Result<(), String> {
            self.calls.borrow_mut().push(format!("resize:{new_len}"));
            FakeOps::set_len(self.mem, part, new_len);
            Ok(())
        }
        fn winre(&mut self, enable: bool, _num: u32) -> Result<(), String> {
            self.calls.borrow_mut().push(format!("winre:{enable}"));
            Ok(())
        }
    }

    fn world() -> (Mem, Plan) {
        let ss = 512u64;
        let u = MIB; // one "unit" per MiB for arithmetic clarity
        let l = Layout {
            disk_guid: g(0),
            usable_start: 0,
            usable_end: 110 * u,
            parts: vec![
                part(1, 0, 10 * u, guid::EFI),
                part(2, 10 * u, 30 * u, guid::BASIC_DATA),
                part(3, 40 * u, 10 * u, guid::RECOVERY),
                part(4, 50 * u, 40 * u, guid::BASIC_DATA),
            ],
        };
        let p = plan(&l, 4, 2, 20 * u, Some(3));
        assert!(p.ok(), "{:?}", p.checks);
        // a marker byte per MiB so moved data is verifiably the donor's; the buffer
        // only has to cover what moves read and write (up to the donor's old end)
        let mut data = vec![0u8; (110 * u) as usize];
        for (i, b) in data.iter_mut().enumerate() {
            *b = (i / u as usize) as u8;
        }
        (
            Mem { l: std::cell::RefCell::new(l), data: std::cell::RefCell::new(data), ss },
            p,
        )
    }

    /// the donor [50,90) shrunk to 20 and moved to [70,90): its bytes were at [50,70)
    fn donor_moved(mem: &Mem) -> bool {
        let d = mem.data.borrow();
        let u = MIB as usize;
        (0..20).all(|k| d[70 * u + k * u] == 50 + k as u8)
    }

    #[test]
    fn run_completes() {
        let (mem, plan) = world();
        let mut store = Store { text: None };
        let mut steps = Vec::new();
        let mut progress_steps = std::collections::BTreeSet::new();
        {
            let mut ops = Fake { mem: &mem, calls: std::cell::RefCell::new(Vec::new()) };
            run(&mem, &mut store, &mut ops, plan.journal(7), Crash::default(), &mut |n, s, done| {
                steps.push((n, s.kind().to_string(), done));
            }, &mut |n, _, _| {
                progress_steps.insert(n);
            })
            .unwrap();
            let calls = ops.calls.borrow().clone();
            assert_eq!(calls[0], "winre:false");
            assert_eq!(calls.last().unwrap(), "resize:52428800"); // extend to 50 MiB
            assert_eq!(calls.iter().filter(|c| *c == "winre:true").count(), 1);
        }
        assert!(store.text.is_none());
        let l = mem.l.borrow();
        // donor shrunk to 20 and moved to [70,90), recovery to [60,70), A extended to 50
        let by = |n: u32| l.parts.iter().find(|p| p.number == n).unwrap();
        assert_eq!((by(4).start, by(4).length), (70 * MIB, 20 * MIB));
        assert_eq!((by(3).start, by(3).length), (60 * MIB, 10 * MIB));
        assert_eq!((by(2).start, by(2).length), (10 * MIB, 50 * MIB));
        assert_eq!(by(4).ptype, guid::BASIC_DATA);
        assert_eq!(by(3).ptype, guid::RECOVERY);
        drop(l);
        assert!(donor_moved(&mem));
        assert_eq!(steps.len(), 12); // start+done for each of 6 steps
        // steps are numbered from 1 in order, each reported started then finished
        let seq: Vec<(u32, bool)> = steps.iter().map(|(n, _, d)| (*n, *d)).collect();
        let want: Vec<(u32, bool)> = (1..=6).flat_map(|n| [(n, false), (n, true)]).collect();
        assert_eq!(seq, want);
        // copy progress names the move steps by the same numbers
        let moves: std::collections::BTreeSet<u64> =
            plan.steps.iter().enumerate().filter(|(_, s)| matches!(s, Step::Move { .. })).map(|(i, _)| i as u64 + 1).collect();
        assert_eq!(progress_steps, moves);
    }

    /// Crash before every step and once mid-move; the journal alone must always
    /// resume and finish with the expected layout.
    #[test]
    fn run_crash_every_step() {
        for crash_at in 1..=6u64 {
            let (mem, plan) = world();
            let mut store = Store { text: Some(plan.journal(7).to_text()) };
            let first = plan.journal(7);
            let r = {
                let mut ops = Fake { mem: &mem, calls: std::cell::RefCell::new(Vec::new()) };
                run(&mem, &mut store, &mut ops, first, Crash { step: Some(crash_at), chunks: None }, &mut |_, _, _| {}, &mut |_, _, _| {})
            };
            assert_eq!(r.unwrap_err(), engine::SIMULATED_CRASH);
            let saved = store.text.clone().expect("journal must survive the crash");
            // resume to completion
            let j = AllocJournal::from_text(&saved).unwrap();
            {
                let mut ops = Fake { mem: &mem, calls: std::cell::RefCell::new(Vec::new()) };
                run(&mem, &mut store, &mut ops, j, Crash::default(), &mut |_, _, _| {}, &mut |_, _, _| {}).unwrap();
            }
            assert!(store.text.is_none());
            let l = mem.l.borrow();
            let by = |n: u32| l.parts.iter().find(|p| p.number == n).unwrap();
            assert_eq!((by(4).start, by(4).length), (70 * MIB, 20 * MIB), "crash at step {crash_at}");
            assert_eq!((by(2).length,), (50 * MIB,), "crash at step {crash_at}");
            drop(l);
            assert!(donor_moved(&mem), "crash at step {crash_at}");
        }
    }

    #[test]
    fn run_crash_mid_move() {
        let (mem, plan) = world();
        // small enough that a move needs several chunks
        let mut store = Store { text: Some(plan.journal(7).to_text()) };
        let r = {
            let mut ops = Fake { mem: &mem, calls: std::cell::RefCell::new(Vec::new()) };
            run(&mem, &mut store, &mut ops, plan.journal(7), Crash { step: None, chunks: Some(1) }, &mut |_, _, _| {}, &mut |_, _, _| {})
        };
        assert_eq!(r.unwrap_err(), engine::SIMULATED_CRASH);
        let saved = store.text.clone().unwrap();
        let j = AllocJournal::from_text(&saved).unwrap();
        // crashed inside the donor's move: inner journal must be embedded
        assert!(j.inner.is_some());
        {
            let mut ops = Fake { mem: &mem, calls: std::cell::RefCell::new(Vec::new()) };
            run(&mem, &mut store, &mut ops, j, Crash::default(), &mut |_, _, _| {}, &mut |_, _, _| {}).unwrap();
        }
        let l = mem.l.borrow();
        let by = |n: u32| l.parts.iter().find(|p| p.number == n).unwrap();
        assert_eq!((by(4).start, by(4).length), (70 * MIB, 20 * MIB));
        drop(l);
        assert!(donor_moved(&mem));
    }

    /// A resume after the whole move finished but before the step was recorded must
    /// see the donor at its destination and skip, not re-run the copy.
    #[test]
    fn resume_skips_finished_steps() {
        let (mem, plan) = world();
        // pretend: winre+shrink+donor move all done on disk, journal says only step 1 done
        let mut j = plan.journal(7);
        j.done = 1;
        FakeOps::set_len(&mem, &j.donor, 20 * MIB);
        {
            let mut l = mem.l.borrow_mut();
            let p = l.parts.iter_mut().find(|p| p.number == 4).unwrap();
            p.start = 70 * MIB;
        }
        let mut store = Store { text: None };
        {
            let mut ops = Fake { mem: &mem, calls: std::cell::RefCell::new(Vec::new()) };
            run(&mem, &mut store, &mut ops, j, Crash::default(), &mut |_, _, _| {}, &mut |_, _, _| {}).unwrap();
        }
        let l = mem.l.borrow();
        let by = |n: u32| l.parts.iter().find(|p| p.number == n).unwrap();
        assert_eq!((by(4).start, by(4).length), (70 * MIB, 20 * MIB));
        assert_eq!((by(3).start,), (60 * MIB,));
        assert_eq!((by(2).length,), (50 * MIB,));
    }

    /// fs coverage on redo (#86): a partition already at the goal length counts
    /// as done only when an NTFS on it reaches the end — a still-short fs falls
    /// through so the op finishes just the extend (a crash between the GPT
    /// write and FSCTL_EXTEND_VOLUME in PreOS, or inside Resize-Partition's own
    /// two halves on the host).
    #[test]
    fn resize_step_needs_the_fs_to_reach_the_end() {
        let (mem, _) = world();
        let (part_id, from_len, new_len) = (g(2), 30 * MIB, 50 * MIB);
        let ntfs = |mem: &Mem, secs: u64| {
            let mut d = mem.data.borrow_mut();
            let b = &mut d[10 * MIB as usize..10 * MIB as usize + 512];
            b[3..11].copy_from_slice(b"NTFS    ");
            b[0x0B..0x0D].copy_from_slice(&512u16.to_le_bytes());
            b[0x0D] = 8;
            b[0x28..0x30].copy_from_slice(&secs.to_le_bytes());
            b[510..512].copy_from_slice(&[0x55, 0xAA]);
        };
        FakeOps::set_len(&mem, &part_id, new_len);
        let mut ops = Fake { mem: &mem, calls: std::cell::RefCell::new(Vec::new()) };
        // a covering NTFS: done, no op — also one sector short, the backup
        // boot sector convention
        for secs in [new_len / 512, new_len / 512 - 1] {
            ntfs(&mem, secs);
            resize_step(&mem, &mut ops, &part_id, from_len, new_len).unwrap();
            assert!(ops.calls.borrow().is_empty(), "covered fs at {secs} sectors called ops");
        }
        // a short fs: the op reruns so its idempotent redo can finish the extend
        ntfs(&mem, 10);
        resize_step(&mem, &mut ops, &part_id, from_len, new_len).unwrap();
        assert_eq!(ops.calls.borrow().as_slice(), [format!("resize:{new_len}")].as_slice());
        // a non-NTFS boot sector: the resize only ever wrote the length —
        // nothing fs-side to redo
        for b in mem.data.borrow_mut()[10 * MIB as usize..10 * MIB as usize + 512].iter_mut() {
            *b = 0;
        }
        ops.calls.borrow_mut().clear();
        resize_step(&mem, &mut ops, &part_id, from_len, new_len).unwrap();
        assert!(ops.calls.borrow().is_empty());
        // a length that is neither recorded one is still refused
        FakeOps::set_len(&mem, &part_id, 40 * MIB);
        assert!(resize_step(&mem, &mut ops, &part_id, from_len, new_len).is_err());
    }
}
