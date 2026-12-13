//! The `--json` machine interface (docs/json-protocol.md): a minimal JSON writer and the
//! shapes both CLIs emit. Everything here is pure string building — no Win32, no crate
//! dependencies — so it is unit-tested like the rest of the core.
//!
//! In `--json` mode stdout carries only JSON: a single document for a listing command
//! (every document has `"version":1`), or JSON Lines — one event object per line — for a
//! command that runs (every event has `"event":"<name>"`). Sizes and offsets are integers
//! in bytes. Human text that cannot be avoided goes to stderr (`info`, `warn`).

use crate::alloc::{self, AllocJournal};
use crate::confirm::DiskIdentity;
use crate::engine::{Journal, Phase};
use crate::guid::{self, Guid};
use crate::preos;
use crate::schedule;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, Ordering};

static ENABLED: AtomicBool = AtomicBool::new(false);

/// Whether the process is in --json mode (set once from `confirm::init`).
pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
}

/// A JSON value. The protocol only needs unsigned integers: every number is a size,
/// offset or count.
#[derive(Clone, Debug, PartialEq)]
pub enum Val {
    Null,
    Bool(bool),
    Num(u64),
    Str(String),
    Arr(Vec<Val>),
    Obj(Vec<(String, Val)>),
}

/// `s` as a JSON string literal: control characters, `"` and `\` are escaped;
/// non-ASCII text stays as UTF-8.
fn esc(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

impl Val {
    fn write(&self, out: &mut String) {
        match self {
            Val::Null => out.push_str("null"),
            Val::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Val::Num(n) => {
                let _ = write!(out, "{n}");
            }
            Val::Str(s) => esc(s, out),
            Val::Arr(vs) => {
                out.push('[');
                for (i, v) in vs.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    v.write(out);
                }
                out.push(']');
            }
            Val::Obj(fs) => write_obj(fs, out),
        }
    }

    pub fn render(&self) -> String {
        let mut s = String::new();
        self.write(&mut s);
        s
    }
}

fn write_obj(fs: &[(String, Val)], out: &mut String) {
    out.push('{');
    for (i, (k, v)) in fs.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        esc(k, out);
        out.push(':');
        v.write(out);
    }
    out.push('}');
}

/// A JSON object under construction; fields keep insertion order.
#[derive(Default)]
pub struct Obj(Vec<(String, Val)>);

impl Obj {
    pub fn new() -> Obj {
        Obj(Vec::new())
    }

    pub fn set(&mut self, key: &str, v: Val) -> &mut Obj {
        self.0.push((key.to_string(), v));
        self
    }

    pub fn num(&mut self, key: &str, v: u64) -> &mut Obj {
        self.set(key, Val::Num(v))
    }

    pub fn bool(&mut self, key: &str, v: bool) -> &mut Obj {
        self.set(key, Val::Bool(v))
    }

    pub fn str(&mut self, key: &str, v: &str) -> &mut Obj {
        self.set(key, Val::Str(v.into()))
    }

    /// A string field, `null` when absent.
    pub fn opt_str(&mut self, key: &str, v: Option<&str>) -> &mut Obj {
        self.set(key, v.map_or(Val::Null, |s| Val::Str(s.into())))
    }

    /// A number field, `null` when absent.
    pub fn opt_num(&mut self, key: &str, v: Option<u64>) -> &mut Obj {
        self.set(key, v.map_or(Val::Null, Val::Num))
    }

    pub fn arr(&mut self, key: &str, v: Vec<Val>) -> &mut Obj {
        self.set(key, Val::Arr(v))
    }

    /// A nested object built by `f`.
    pub fn obj(&mut self, key: &str, f: impl FnOnce(&mut Obj)) -> &mut Obj {
        let mut o = Obj::new();
        f(&mut o);
        self.set(key, Val::Obj(o.0))
    }

    pub fn render(&self) -> String {
        let mut s = String::new();
        write_obj(&self.0, &mut s);
        s
    }
}

/// One JSON line on stdout. Called only in --json mode (or unconditionally for error output,
/// see the CLIs' main).
pub fn emit(o: &Obj) {
    println!("{}", o.render());
}

/// Start of a listing document.
pub fn doc() -> Obj {
    let mut o = Obj::new();
    o.num("version", 1);
    o
}

/// Start of an event line.
pub fn event(name: &str) -> Obj {
    let mut o = Obj::new();
    o.str("event", name);
    o
}

/// `{"event":"diag","zip":…,"files":[{"name","what","bytes","error"}]}` — the bundle `diag`
/// wrote (#62); `bytes` is null and `error` says why for a file that could not be collected.
pub fn diag_event(zip: &str, entries: &[crate::diag::Entry]) -> Obj {
    let files = entries
        .iter()
        .map(|e| {
            let mut o = Obj::new();
            o.str("name", &e.name).str("what", &e.what);
            match &e.result {
                Ok(n) => o.num("bytes", *n).opt_str("error", None),
                Err(w) => o.opt_num("bytes", None).str("error", w),
            };
            Val::Obj(o.0)
        })
        .collect();
    let mut o = event("diag");
    o.str("zip", zip).arr("files", files);
    o
}

/// `{"version":1,"error":"…"}` — how a listing command reports a failure.
pub fn error_doc(msg: &str) -> Obj {
    let mut o = doc();
    o.str("error", msg);
    o
}

/// `{"event":"error","message":"…"}` — the last line of a failed run.
pub fn error_event(msg: &str) -> Obj {
    let mut o = event("error");
    o.str("message", msg);
    o
}

fn warning_event(msg: &str) -> Obj {
    let mut o = event("warning");
    o.str("message", msg);
    o
}

/// A warning as the interface requires: an event in --json mode, "warning: msg" on
/// stderr otherwise.
pub fn warn(msg: &str) {
    if enabled() {
        emit(&warning_event(msg));
    } else {
        eprintln!("warning: {msg}");
    }
}

/// Human text that cannot be a protocol event (allowed on stderr in --json mode).
pub fn info(msg: &str) {
    if enabled() {
        eprintln!("{msg}");
    } else {
        println!("{msg}");
    }
}

/// The normalized `kind` of a GPT partition type GUID.
pub fn kind(t: &Guid) -> &'static str {
    match *t {
        guid::EFI => "efi",
        guid::MSR => "msr",
        guid::BASIC_DATA => "basic",
        guid::RECOVERY => "recovery",
        guid::MOVING => "moving",
        _ => "other",
    }
}

/// A mounted volume under a partition, as `disks`/`list` reports it.
pub struct VolInfo {
    /// \\?\Volume{guid}\ (with trailing backslash)
    pub path: String,
    /// drive letters only ("C:"); folder mount points are not listed
    pub letters: Vec<String>,
    pub label: String,
    /// filesystem name ("NTFS", "FAT32", "" when the volume has none readable)
    pub fs: String,
    /// bytes; null when GetDiskFreeSpaceExW could not answer
    pub capacity: Option<u64>,
    pub free: Option<u64>,
}

impl VolInfo {
    fn to_json(&self) -> Val {
        let mut o = Obj::new();
        o.str("path", &self.path)
            .arr("letters", self.letters.iter().map(|l| Val::Str(l.clone())).collect())
            .str("label", &self.label)
            .str("fs", &self.fs)
            .opt_num("capacity", self.capacity)
            .opt_num("free", self.free);
        Val::Obj(o.0)
    }
}

/// One partition of a disk object.
pub struct PartInfo {
    pub number: u32,
    pub ptype: Guid,
    pub id: Guid,
    /// GPT partition name ("" for MBR partitions and unnamed entries)
    pub name: String,
    pub start: u64,
    pub length: u64,
    /// GPT attribute bits (0 on MBR / unreadable), as a hex string
    /// ("0x8000000000000001"): the bits above 2^53 would not survive a JS float
    pub attrs: u64,
    /// BitLocker header seen; null when the first sector could not be read
    pub bitlocker: Option<bool>,
    /// the MBR type byte — MBR disks only, null on GPT
    pub mbr_type: Option<u8>,
    /// inside an extended partition (EBR chain) — MBR disks only
    pub logical: Option<bool>,
    /// the MBR 0x80 boot/active flag — MBR disks only
    pub active: Option<bool>,
    /// the Windows volume covering the partition, when there is one
    pub volume: Option<VolInfo>,
}

impl PartInfo {
    pub fn to_json(&self) -> Val {
        let mut o = Obj::new();
        o.num("number", self.number as u64)
            .str("kind", kind(&self.ptype))
            .str("type_guid", &self.ptype.to_string())
            .str("type_name", self.ptype.type_name())
            .str("name", &self.name)
            .str("id", &self.id.to_string())
            .num("start", self.start)
            .num("length", self.length)
            .str("attrs", &format!("{:#018x}", self.attrs))
            .set("bitlocker", self.bitlocker.map_or(Val::Null, Val::Bool))
            .opt_num("mbr_type", self.mbr_type.map(u64::from))
            .set("logical", self.logical.map_or(Val::Null, Val::Bool))
            .set("active", self.active.map_or(Val::Null, Val::Bool))
            .set("volume", self.volume.as_ref().map_or(Val::Null, |v| v.to_json()));
        Val::Obj(o.0)
    }
}

/// Everything `disks`/`list` reports about one disk. `error` replaces the detail when the
/// disk itself could not be read; such an entry keeps only `number` and `error`.
#[derive(Default)]
pub struct DiskInfo {
    pub number: u32,
    pub model: String,
    pub serial: String,
    pub bus: String,
    /// bytes
    pub size: u64,
    pub sector_size: u32,
    /// null when the device does not report it
    pub physical_sector_size: Option<u32>,
    /// "gpt" | "mbr" | "raw" | "unknown"
    pub style: String,
    /// holds the running Windows
    pub system: bool,
    /// File Backed Virtual / VHD bus
    pub virtual_: bool,
    /// removable media flag, or a USB/SD/MMC bus
    pub removable: bool,
    /// a valid partmove disk / clone source (basic GPT)
    pub source_ok: bool,
    pub source_error: Option<String>,
    /// a valid clone target (not the system disk, basic, empty partition table)
    pub target_ok: bool,
    pub target_error: Option<String>,
    /// GPT usable range; null on other styles
    pub usable_start: Option<u64>,
    pub usable_end: Option<u64>,
    pub parts: Vec<PartInfo>,
    /// free gaps inside the usable range (`list` only)
    pub free: Option<Vec<(u64, u64)>>,
    /// set when the disk could not be read at all
    pub error: Option<String>,
}

impl DiskInfo {
    /// The disk as a JSON value; `include_free` adds the `free` array (`list`).
    pub fn to_json(&self, include_free: bool) -> Val {
        let mut o = Obj::new();
        o.num("number", self.number as u64);
        if let Some(e) = &self.error {
            o.str("error", e);
            return Val::Obj(o.0);
        }
        o.str("model", &self.model)
            .str("serial", &self.serial)
            .str("bus", &self.bus)
            .num("size", self.size)
            .num("sector_size", self.sector_size as u64)
            .opt_num("physical_sector_size", self.physical_sector_size.map(u64::from))
            .str("style", &self.style)
            .bool("system", self.system)
            .bool("virtual", self.virtual_)
            .bool("removable", self.removable)
            .bool("source_ok", self.source_ok)
            .opt_str("source_error", self.source_error.as_deref())
            .bool("target_ok", self.target_ok)
            .opt_str("target_error", self.target_error.as_deref())
            .opt_num("usable_start", self.usable_start)
            .opt_num("usable_end", self.usable_end)
            .arr("partitions", self.parts.iter().map(PartInfo::to_json).collect());
        if include_free {
            let free = self.free.clone().unwrap_or_default();
            o.arr(
                "free",
                free.iter()
                    .map(|&(start, length)| {
                        let mut g = Obj::new();
                        g.num("start", start).num("length", length);
                        Val::Obj(g.0)
                    })
                    .collect(),
            );
        }
        o.set("error", Val::Null);
        Val::Obj(o.0)
    }
}

/// Free byte ranges at least `min_gap` long inside [usable_start, usable_end);
/// `parts` is (start, length) in any order.
pub fn free_gaps(usable_start: u64, usable_end: u64, parts: &[(u64, u64)], min_gap: u64) -> Vec<(u64, u64)> {
    let mut sorted = parts.to_vec();
    sorted.sort_unstable();
    let mut out = Vec::new();
    let mut cursor = usable_start;
    for &(start, len) in &sorted {
        if start >= cursor + min_gap {
            out.push((cursor, start - cursor));
        }
        cursor = cursor.max(start + len);
    }
    if usable_end >= cursor + min_gap {
        out.push((cursor, usable_end - cursor));
    }
    out
}

/// A `confirm::DiskIdentity` as JSON: "source"/"target" of plan events.
pub fn identity(id: &DiskIdentity) -> Val {
    let mut o = Obj::new();
    o.num("number", id.number as u64)
        .str("model", &id.model())
        .str("serial", id.serial.trim())
        .str("bus", &id.bus)
        .num("size", id.size)
        .opt_str("disk_guid", id.disk_guid.map(|g| g.to_string()).as_deref())
        .bool("system", id.system)
        .bool("removable", id.removable)
        .str("style", &id.style)
        .arr(
            "parts",
            id.parts
                .iter()
                .map(|p| {
                    let mut e = Obj::new();
                    e.num("number", p.number as u64)
                        .num("start", p.start)
                        .num("length", p.length)
                        .str("kind", &p.kind)
                        .opt_str("id", p.id.map(|g| g.to_string()).as_deref())
                        .str("mount", &p.mount);
                    Val::Obj(e.0)
                })
                .collect(),
        );
    Val::Obj(o.0)
}

/// The `plan` event of `partmove move` (and `resume`, which adds resume/phase/done).
#[allow(clippy::too_many_arguments)]
pub fn move_plan(
    disk: u32,
    partition: Option<u32>,
    part_id: &Guid,
    ptype: &Guid,
    from: u64,
    to: u64,
    length: u64,
    chunk: u64,
    aligned: bool,
    target: &DiskIdentity,
    resume: Option<(Phase, u64)>,
) -> Obj {
    let mut o = event("plan");
    o.num("disk", disk as u64)
        .opt_num("partition", partition.map(u64::from))
        .str("part_id", &part_id.to_string())
        .str("kind", kind(ptype))
        .str("type_name", ptype.type_name())
        .num("length", length)
        .num("from", from)
        .num("to", to)
        .str("direction", if to > from { "right" } else { "left" })
        .num("distance", to.abs_diff(from))
        .num("chunk", chunk)
        .bool("aligned", aligned)
        .set("target", identity(target));
    if let Some((phase, done)) = resume {
        o.bool("resume", true).str("phase", phase_name(phase)).num("done", done);
    }
    o
}

/// `move --preos`: the PreOS pre-checks (#99) on the plan, shaped like
/// allocate's, so a refusal reaches the GUI with its remedy.
pub fn plan_checks(o: &mut Obj, checks: &[alloc::Check]) {
    o.arr("checks", checks.iter().map(check_json).collect());
}

pub fn phase_name(p: Phase) -> &'static str {
    match p {
        Phase::Hide => "hide",
        Phase::Copy => "copy",
        Phase::Finish => "finish",
    }
}

/// `{"event":"progress","phase":"copy","done":…,"total":…,"rate":…}` for partmove runs.
pub fn move_progress(done: u64, total: u64, rate: u64) -> Obj {
    let mut o = event("progress");
    o.str("phase", "copy").num("done", done).num("total", total).num("rate", rate);
    o
}

/// `{"event":"done","start":…,"seconds":…}` for partmove runs.
pub fn move_done(start: u64, seconds: u64) -> Obj {
    let mut o = event("done");
    o.num("start", start).num("seconds", seconds);
    o
}

/// `{"event":"dry_run"}` — last line of a run command without --apply.
pub fn dry_run() -> Obj {
    event("dry_run")
}

/// The `plan` event of `partmove media` (`op` is "media"): the winre.wim the
/// image is staged from, the destination (`dest` is "volume" for --to, "dir"
/// for --dir, "iso" for --iso alone), the media tree in write order
/// (files[] — the BCD is always last), the byte total, and the free space
/// measured on the destination's volume. `iso`/`oscdimg` are set when an .iso
/// is built (oscdimg:null means it was looked for and not found).
#[allow(clippy::too_many_arguments)]
pub fn media_plan(
    dest: &str,
    path: &str,
    wim_source: &str,
    wim_bytes: u64,
    files: &[(&str, u64, &str)],
    bytes: u64,
    free: u64,
    iso: Option<&str>,
    oscdimg: Option<&str>,
    target: &DiskIdentity,
    apply: bool,
) -> Obj {
    let mut o = event("plan");
    o.str("op", "media")
        .str("dest", dest)
        .str("target", path)
        .str("wim_source", wim_source)
        .num("wim_bytes", wim_bytes)
        .arr(
            "files",
            files
                .iter()
                .map(|(path, size, src)| {
                    let mut f = Obj::new();
                    f.str("path", path).num("bytes", *size).str("src", src);
                    Val::Obj(f.0)
                })
                .collect(),
        )
        .num("bytes", bytes)
        .num("free", free)
        .opt_str("iso", iso)
        .opt_str("oscdimg", oscdimg)
        .set("target_disk", identity(target))
        .bool("apply", apply);
    o
}

/// The `journal` document: whether a journal file holds an interrupted move.
/// `Err` (the file exists but does not parse) reports exists:true plus `error`.
pub fn journal_doc(j: Option<&Journal>, parse_error: Option<&str>) -> Obj {
    let mut o = doc();
    match (j, parse_error) {
        (Some(j), _) => {
            o.bool("exists", true)
                .str("kind", "move")
                .num("disk", j.disk as u64)
                .str("disk_guid", &j.disk_guid.to_string())
                .str("part_id", &j.part_id.to_string())
                .str("phase", phase_name(j.phase))
                .num("done", j.done)
                .num("length", j.length)
                .num("total", j.copy_total())
                .num("from", j.old_start)
                .num("to", j.new_start)
                .num("chunk", j.chunk);
        }
        (None, Some(e)) => {
            o.bool("exists", true).str("error", e);
        }
        (None, None) => {
            o.bool("exists", false);
        }
    }
    o
}

/// A `checks[]` entry inside the allocate plan event: one pre-check result.
fn check_json(c: &alloc::Check) -> Val {
    let mut o = Obj::new();
    o.str("id", c.id)
        .str(
            "status",
            match c.status {
                alloc::Status::Ok => "ok",
                alloc::Status::Warn => "warn",
                alloc::Status::Fail => "fail",
            },
        )
        .str("name", &c.name)
        .str("detail", &c.detail)
        .str("fix", &c.fix);
    match &c.action {
        None => o.set("action", Val::Null),
        Some(alloc::Action::PagefileOff(letters)) => o.obj("action", |a| {
            a.str("kind", "pagefile_off").arr("letters", letters.iter().map(|l| Val::Str(l.clone())).collect());
        }),
        Some(alloc::Action::Reboot) => o.obj("action", |a| {
            a.str("kind", "reboot");
        }),
        Some(alloc::Action::HibernateOff) => o.obj("action", |a| {
            a.str("kind", "hibernate_off");
        }),
        Some(alloc::Action::DeleteShadows(v)) => o.obj("action", |a| {
            a.str("kind", "shadows_delete").str("volume", v);
        }),
    };
    Val::Obj(o.0)
}

/// One step of an allocate plan/journal as a JSON value.
pub fn alloc_step_json(n: u64, s: &alloc::Step) -> Val {
    let mut o = Obj::new();
    o.num("n", n).str("kind", s.kind()).num("partition", s.num() as u64);
    match s {
        alloc::Step::Shrink { from_len, new_len, .. } | alloc::Step::Extend { from_len, new_len, .. } | alloc::Step::NtfsShrink { from_len, new_len, .. } => {
            o.num("from_length", *from_len).num("new_length", *new_len);
        }
        alloc::Step::Move { orig_type, from, to, length, .. } => {
            o.str("type", &orig_type.to_string())
                .str("kind_name", kind(orig_type))
                .num("from", *from)
                .num("to", *to)
                .num("length", *length);
        }
        alloc::Step::Files { src, dst, .. } => {
            o.str("src", src).str("dst", dst);
        }
        alloc::Step::Delete { start, len, .. } | alloc::Step::Create { start, len, .. } => {
            o.num("from", *start).num("length", *len);
        }
        alloc::Step::WinreDisable { .. } | alloc::Step::WinreEnable { .. } => {}
    }
    Val::Obj(o.0)
}

/// The `plan` event of `partmove allocate`: the ordered step list, the pre-check
/// checklist, and the disk identity. `resume` adds the already-done step count.
pub fn alloc_plan(disk: u32, p: &alloc::Plan, max_size: Option<u64>, target: &DiskIdentity, apply: bool, resume: Option<usize>) -> Obj {
    let mut o = event("plan");
    o.num("disk", disk as u64)
        .num("from", p.donor as u64)
        .num("to", p.target as u64)
        .num("size", p.size)
        .num("free", p.free)
        .arr(
            "steps",
            p.steps.iter().enumerate().map(|(i, s)| alloc_step_json(i as u64 + 1, s)).collect(),
        )
        .arr("checks", p.checks.iter().map(check_json).collect())
        .arr("moves", p.moves.iter().map(|&n| Val::Num(n as u64)).collect())
        .opt_num("max_size", max_size)
        .set("target", identity(target))
        .bool("apply", apply);
    if let Some(done) = resume {
        o.bool("resume", true).num("done_steps", done as u64);
    }
    o
}

/// `{"event":"step","n":N,"of":M,"kind":…,"partition":P,"state":"start|done"}`
/// at each composite-step boundary.
pub fn alloc_step(n: u64, total: u64, s: &alloc::Step, done: bool) -> Obj {
    let mut o = event("step");
    o.num("n", n)
        .num("of", total)
        .str("kind", s.kind())
        .num("partition", s.num() as u64)
        .str("state", if done { "done" } else { "start" });
    o
}

/// `{"event":"progress",…}` inside an allocate move step: this move's copy plus
/// the overall bytes copied across all move steps so far.
#[allow(clippy::too_many_arguments)]
pub fn alloc_progress(step: u64, done: u64, total: u64, overall_done: u64, overall_total: u64, rate: u64) -> Obj {
    let mut o = event("progress");
    o.num("step", step)
        .num("done", done)
        .num("total", total)
        .num("overall_done", overall_done)
        .num("overall_total", overall_total)
        .num("rate", rate);
    o
}

/// `{"event":"done","seconds":…}` for allocate runs.
pub fn alloc_done(seconds: u64) -> Obj {
    let mut o = event("done");
    o.num("seconds", seconds);
    o
}

/// One split/merge step as JSON; `num` resolves a partition GUID to its current
/// number (null for a partition that does not exist yet or any more).
pub fn sm_step_json(n: u64, s: &crate::splitmerge::Step, num: &dyn Fn(&Guid) -> Option<u32>) -> Val {
    use crate::splitmerge::Step;
    let mut o = Obj::new();
    o.num("n", n);
    let opt = |g: &Guid| num(g).map(|v| Val::Num(v as u64)).unwrap_or(Val::Null);
    match s {
        Step::Resize { part, new_len } => {
            o.str("kind", "resize").set("partition", opt(part)).str("part_id", &part.to_string()).num("new_length", *new_len);
        }
        Step::Create { part, start, len, label, letter } => {
            o.str("kind", "create")
                .set("partition", opt(part))
                .str("part_id", &part.to_string())
                .num("start", *start)
                .num("length", *len)
                .str("label", label)
                .opt_str("letter", letter.map(|c| format!("{c}:")).as_deref());
        }
        Step::Move { from, src, to, dst } => {
            o.str("kind", "move")
                .set("partition", opt(from))
                .str("part_id", &from.to_string())
                .str("src", src)
                .set("to_partition", opt(to))
                .str("to_part_id", &to.to_string())
                .str("dst", dst);
        }
        Step::Delete { part } => {
            o.str("kind", "delete").set("partition", opt(part)).str("part_id", &part.to_string());
        }
        Step::Reserve { from, to, files, .. } => {
            o.str("kind", "reserve")
                .set("partition", opt(from))
                .str("part_id", &from.to_string())
                .set("to_partition", opt(to))
                .str("to_part_id", &to.to_string())
                .num("files", files.len() as u64);
        }
    }
    Val::Obj(o.0)
}

/// The `plan` event of `partmove split` / `merge`: steps, checks, what the file
/// move carries, the files it would refuse (`problems`), and the disk identity.
#[allow(clippy::too_many_arguments)]
pub fn sm_plan(
    disk: u32,
    p: &crate::splitmerge::Plan,
    num: &dyn Fn(&Guid) -> Option<u32>,
    problems: &[(String, String)],
    target: &DiskIdentity,
    apply: bool,
    resume: Option<usize>,
) -> Obj {
    let mut o = event("plan");
    o.str("op", p.kind.name())
        .num("disk", disk as u64)
        .arr("steps", p.steps.iter().enumerate().map(|(i, s)| sm_step_json(i as u64 + 1, s, num)).collect())
        .arr("checks", p.checks.iter().map(check_json).collect())
        .num("files", p.total.files)
        .num("bytes", p.total.bytes)
        .arr(
            "problems",
            problems
                .iter()
                .map(|(path, why)| {
                    let mut e = Obj::new();
                    e.str("path", path).str("why", why);
                    Val::Obj(e.0)
                })
                .collect(),
        )
        .set("target", identity(target))
        .bool("apply", apply);
    if let Some(done) = resume {
        o.bool("resume", true).num("done_steps", done as u64);
    }
    o
}

/// `{"event":"step","n":N,"of":M,"kind":…,"state":"start|done"}` for split/merge.
pub fn sm_step(n: u64, total: u64, s: &crate::splitmerge::Step, done: bool) -> Obj {
    use crate::splitmerge::Step;
    let mut o = event("step");
    o.num("n", n)
        .num("of", total)
        .str(
            "kind",
            match s {
                Step::Resize { .. } => "resize",
                Step::Create { .. } => "create",
                Step::Move { .. } => "move",
                Step::Delete { .. } => "delete",
                Step::Reserve { .. } => "reserve",
            },
        )
        .str("state", if done { "done" } else { "start" });
    o
}

/// `{"event":"progress",…}` during a split/merge file move: files and bytes of this
/// move step.
pub fn sm_progress(step: u64, files: u64, files_total: u64, done: u64, total: u64, rate: u64) -> Obj {
    let mut o = event("progress");
    o.num("step", step)
        .num("files", files)
        .num("files_total", files_total)
        .num("done", done)
        .num("total", total)
        .num("rate", rate);
    o
}

/// One recluster step as JSON; `num` resolves the partition GUID to its number.
pub fn rc_step_json(n: u64, s: &crate::recluster::Step, num: &dyn Fn(&Guid) -> Option<u32>) -> Val {
    use crate::recluster::Step;
    let mut o = Obj::new();
    o.num("n", n);
    let (part, kind) = match s {
        Step::Stage { part } => (part, "stage"),
        Step::Format { part, .. } => (part, "format"),
        Step::Restore { part } => (part, "restore"),
    };
    o.str("kind", kind)
        .set("partition", num(part).map(|v| Val::Num(v as u64)).unwrap_or(Val::Null))
        .str("part_id", &part.to_string());
    if let Step::Format { cluster, label, .. } = s {
        o.num("cluster", *cluster).str("label", label);
    }
    Val::Obj(o.0)
}

/// The `plan` event of `partmove recluster`: the steps, checks, what the file
/// moves carry, the files it would refuse (`problems`), the cluster sizes, the
/// stage folder and the disk identity.
#[allow(clippy::too_many_arguments)]
pub fn rc_plan(
    disk: u32,
    pnum: u32,
    p: &crate::recluster::Plan,
    num: &dyn Fn(&Guid) -> Option<u32>,
    stage: &str,
    cluster_from: Option<u64>,
    cluster_to: u64,
    problems: &[(String, String)],
    target: &DiskIdentity,
    apply: bool,
    resume: Option<usize>,
) -> Obj {
    let mut o = event("plan");
    o.str("op", "recluster")
        .num("disk", disk as u64)
        .num("partition", pnum as u64)
        .str("stage", stage)
        .opt_num("cluster_from", cluster_from)
        .num("cluster_to", cluster_to)
        .arr("steps", p.steps.iter().enumerate().map(|(i, s)| rc_step_json(i as u64 + 1, s, num)).collect())
        .arr("checks", p.checks.iter().map(check_json).collect())
        .num("files", p.total.files)
        .num("bytes", p.total.bytes)
        .arr(
            "problems",
            problems
                .iter()
                .map(|(path, why)| {
                    let mut e = Obj::new();
                    e.str("path", path).str("why", why);
                    Val::Obj(e.0)
                })
                .collect(),
        )
        .set("target", identity(target))
        .bool("apply", apply);
    if let Some(done) = resume {
        o.bool("resume", true).num("done_steps", done as u64);
    }
    o
}

/// `{"event":"step","n":N,"of":M,"kind":"stage|format|restore","state":"start|done"}`.
pub fn rc_step(n: u64, total: u64, s: &crate::recluster::Step, done: bool) -> Obj {
    use crate::recluster::Step;
    let mut o = event("step");
    o.num("n", n).num("of", total).str(
        "kind",
        match s {
            Step::Stage { .. } => "stage",
            Step::Format { .. } => "format",
            Step::Restore { .. } => "restore",
        },
    );
    o.str("state", if done { "done" } else { "start" });
    o
}

/// The `plan` event of `partmove create`: the GPT entry that will be written (`part_id`
/// is minted when the plan is made, so a dry run shows the exact write), the filesystem
/// and letter the volume gets, and the check list.
pub fn create_plan(disk: u32, p: &crate::partops::CreatePlan, id: &Guid, apply: bool, target: &DiskIdentity) -> Obj {
    let mut o = event("plan");
    o.str("op", "create")
        .num("disk", disk as u64)
        .opt_num("partition", p.slot.map(u64::from))
        .str("kind", kind(&p.ptype.guid()))
        .str("type_guid", &p.ptype.guid().to_string())
        .str("type_name", p.ptype.guid().type_name())
        .str("part_id", &id.to_string())
        .opt_num("start", p.extent.map(|(s, _)| s))
        .num("length", p.length)
        .num("requested", p.requested)
        .bool("offset_fixed", p.fixed)
        .str("fs", p.fs.name())
        .opt_str("label", p.label.as_deref())
        .str("letter", &p.letter.describe())
        .arr("checks", p.checks.iter().map(check_json).collect())
        .bool("apply", apply)
        .set("target", identity(target));
    o
}

/// The `plan` event of `partmove copy`: the source partition, the GPT entry the
/// target will get (`part_id` is minted when the plan is made, so a dry run shows
/// the exact write), the copy method the run will use, and the check list.
/// `copy_bytes` is the live-bitmap estimate for a VSS copy (the real number comes
/// from the snapshot's bitmap), the exact extent sum for a raw one.
#[allow(clippy::too_many_arguments)]
pub fn copy_plan(
    src: &DiskIdentity,
    dst: &DiskIdentity,
    p: &crate::copy::CopyPlan,
    new_id: &Guid,
    vss: bool,
    verify: bool,
    method: &str,
    method_kind: &str,
    copy_bytes: Option<u64>,
    left_out: &[String],
    apply: bool,
) -> Obj {
    let mut o = event("plan");
    o.str("op", "copy")
        .num("src_disk", p.src_disk as u64)
        .num("src_partition", p.src.number as u64)
        .str("src_part_id", &p.src.id.to_string())
        .str("kind", kind(&p.src.ptype))
        .str("type_guid", &p.src.ptype.to_string())
        .str("type_name", p.src.ptype.type_name())
        .num("src_start", p.src.start)
        .num("src_length", p.src.length)
        .num("disk", p.dst_disk as u64)
        .opt_num("partition", p.slot.map(u64::from))
        .str("part_id", &new_id.to_string())
        .opt_num("start", p.extent.map(|(s, _)| s))
        .num("length", p.length)
        .opt_num("requested", p.requested)
        .bool("offset_fixed", p.fixed)
        .str("letter", &p.letter.describe())
        .bool("vss", vss)
        .bool("verify", verify)
        .str("method", method)
        .str("method_kind", method_kind)
        .opt_num("copy_bytes", copy_bytes)
        .arr("left_out", left_out.iter().map(|s| Val::Str(s.clone())).collect())
        .arr("checks", p.checks.iter().map(check_json).collect())
        .bool("apply", apply)
        .set("source", identity(src))
        .set("target", identity(dst));
    o
}

/// `{"event":"done","op":"copy","seconds":…}` for copy runs.
pub fn copy_done(seconds: u64) -> Obj {
    let mut o = event("done");
    o.str("op", "copy").num("seconds", seconds);
    o
}

// ---- backup / restore / image-info (#85) ----

/// The `plan` event of `partmove backup`: the source partition, the image file
/// it will write (`.tmp` first, durable rename after the SHA-256 check), the
/// estimated image size and the check list.
#[allow(clippy::too_many_arguments)]
pub fn backup_plan(
    src: &DiskIdentity,
    disk: u32,
    p: &crate::engine::Part,
    file: &str,
    compress: bool,
    est: u64,
    used: Option<u64>,
    method: &str,
    left_out: &[String],
    checks: &[alloc::Check],
    apply: bool,
    base: Option<&str>,
) -> Obj {
    let mut o = event("plan");
    o.str("op", "backup")
        .num("disk", disk as u64)
        .num("partition", p.number as u64)
        .str("part_id", &p.id.to_string())
        .str("type_name", p.ptype.type_name())
        .num("start", p.start)
        .num("length", p.length)
        .str("file", file)
        .bool("compress", compress)
        .num("est_bytes", est)
        .opt_num("used_bytes", used)
        .str("method", method)
        .arr("left_out", left_out.iter().map(|s| Val::Str(s.clone())).collect())
        .arr("checks", checks.iter().map(check_json).collect())
        .bool("apply", apply)
        .opt_str("base", base)
        .set("source", identity(src));
    o
}

/// `{"event":"done","op":"backup","seconds":…,"bytes":…,"file":…}`.
pub fn backup_done(seconds: u64, bytes: u64, file: &str) -> Obj {
    let mut o = event("done");
    o.str("op", "backup").num("seconds", seconds).num("bytes", bytes).str("file", file);
    o
}

/// `{"event":"schedule_plan","op":"schedule",…}` — `schedule add`'s plan: the
/// definition that would be written, the task name, its next run and the checks.
pub fn schedule_plan(def: &schedule::Def, task: &str, next: &str, def_file: &str, checks: &[alloc::Check], apply: bool) -> Obj {
    let mut o = event("schedule_plan");
    o.str("op", "schedule")
        .str("action", "add")
        .str("name", &def.name)
        .str("task", task)
        .str("disk_guid", &def.disk_guid.to_string())
        .str("part_guid", &def.part_guid.to_string())
        .str("dir", &def.dir)
        .str("dest_volume", &def.dest_volume)
        .str("every", &def.every.text())
        .str("at", &format!("{:02}:{:02}", def.at.0, def.at.1))
        .num("full_every", def.full_every)
        .num("keep_chains", def.keep_chains)
        .bool("compress", def.compress)
        .str("next_run", next)
        .str("definition", def_file)
        .arr("checks", checks.iter().map(check_json).collect())
        .bool("apply", apply);
    o
}

/// One `schedule list` row: the file's stem, then its parsed definition + task
/// existence + last-run record (if any parses) — or the parse error.
pub type SchedEntry = (String, Result<(schedule::Def, bool, Option<schedule::Last>), String>);

/// `{"version":1,"schedules":[…]}` — `schedule list`'s document: each entry is
/// the parsed definition (with `task`, `next_run`, `last`) or its parse error.
pub fn schedule_list(entries: &[SchedEntry], now: &schedule::DTime) -> Obj {
    let mut o = doc();
    o.arr(
        "schedules",
        entries
            .iter()
            .map(|(stem, r)| match r {
                Ok((d, task, last)) => {
                    let n = schedule::next_run(&d.every, d.at, now);
                    let mut row = vec![
                        ("name".into(), Val::Str(d.name.clone())),
                        ("disk_guid".into(), Val::Str(d.disk_guid.to_string())),
                        ("part_guid".into(), Val::Str(d.part_guid.to_string())),
                        ("dir".into(), Val::Str(d.dir.clone())),
                        ("dest_volume".into(), Val::Str(d.dest_volume.clone())),
                        ("every".into(), Val::Str(d.every.text())),
                        ("at".into(), Val::Str(format!("{:02}:{:02}", d.at.0, d.at.1))),
                        ("full_every".into(), Val::Num(d.full_every)),
                        ("keep_chains".into(), Val::Num(d.keep_chains)),
                        ("compress".into(), Val::Bool(d.compress)),
                        ("created".into(), Val::Num(d.created)),
                        ("task".into(), Val::Bool(*task)),
                        ("next_run".into(), Val::Str(format!("{:04}-{:02}-{:02} {:02}:{:02}", n.y, n.mo, n.d, n.h, n.mi))),
                        ("valid".into(), Val::Bool(true)),
                    ];
                    if let Some(l) = last {
                        row.push((
                            "last".into(),
                            Val::Obj(vec![
                                ("state".into(), Val::Str(l.state.to_string())),
                                ("ended".into(), Val::Num(l.ended)),
                                ("backup".into(), Val::Str(l.kind.to_string())),
                                ("file".into(), Val::Str(l.file.clone())),
                                ("error".into(), Val::Str(l.error.clone())),
                            ]),
                        ));
                    }
                    Val::Obj(row)
                }
                Err(e) => Val::Obj(vec![
                    ("name".into(), Val::Str(stem.clone())),
                    ("valid".into(), Val::Bool(false)),
                    ("error".into(), Val::Str(e.clone())),
                ]),
            })
            .collect(),
    );
    o
}

/// `{"event":"schedule_decision","op":"schedule",…}` — `schedule run`'s decision
/// (`action` "full"/"incr": the new file, its base, the chains kept and the
/// files retention deletes) and `schedule remove`'s plan (`action` "remove").
#[allow(clippy::too_many_arguments)]
pub fn schedule_decision(name: &str, action: &str, base: Option<&str>, output: &str, chains: u64, keep: u64, delete: &[String], apply: bool) -> Obj {
    let mut o = event("schedule_decision");
    o.str("op", "schedule")
        .str("action", action)
        .str("name", name)
        .opt_str("base", base)
        .str("output", output)
        .num("chains", chains)
        .num("keep_chains", keep)
        .arr("delete", delete.iter().map(|s| Val::Str(s.clone())).collect())
        .bool("apply", apply);
    o
}

/// The `plan` event of `partmove restore`: the image's facts, the mode
/// (`--new`: the free extent and slot the entry gets, with `part_id` minted;
/// `--part`: the existing partition overwritten), and the check list.
#[allow(clippy::too_many_arguments)]
pub fn restore_plan(
    target: &DiskIdentity,
    image: &crate::image::Head,
    p: &crate::image::RestorePlan,
    file: &str,
    new_id: Option<Guid>,
    ntfs: bool,
    apply: bool,
) -> Obj {
    let mut o = event("plan");
    o.str("op", "restore")
        .str("file", file)
        .bool("compressed", image.compressed)
        .bool("incremental", image.incremental)
        .num("image_length", image.part_length)
        .num("image_bytes", image.data_bytes)
        .str("src_disk_guid", &image.disk_guid.to_string())
        .str("src_part_id", &image.part_guid.to_string())
        .str("type_name", image.ptype.type_name())
        .num("disk", p.disk as u64)
        .str("mode", match p.mode {
            crate::image::Mode::New => "new",
            crate::image::Mode::Part(_) => "part",
        })
        .opt_num("partition", match p.mode {
            crate::image::Mode::New => p.slot.map(u64::from),
            crate::image::Mode::Part(n) => Some(n as u64),
        })
        .opt_str("part_id", new_id.map(|g| g.to_string()).as_deref())
        .opt_num("start", p.target_start())
        .num("length", p.length)
        .bool("keep_guids", p.keep_guids)
        .bool("ntfs", ntfs)
        .bool("grow_fs", p.grow_fs(ntfs))
        .arr("checks", p.checks.iter().map(check_json).collect())
        .bool("apply", apply)
        .set("target", identity(target));
    o
}

/// `{"event":"done","op":"restore","seconds":…}` for restore runs.
pub fn restore_done(seconds: u64) -> Obj {
    let mut o = event("done");
    o.str("op", "restore").num("seconds", seconds);
    o
}

/// One member of an `image` document's chain: the head facts, the version-2
/// chain fields when present, and its own sha256 when --verify proved it.
fn image_member(path: &std::path::Path, img: &crate::image::Image, sha256: &Option<String>) -> Obj {
    let h = &img.head;
    let mut m = Obj::new();
    m.str("file", &path.display().to_string())
        .str("kind", if img.is_incremental() { "incremental" } else { "full" })
        .num("image_version", h.version as u64)
        .bool("compressed", h.compressed)
        .num("sector_size", h.sector_size)
        .num("bps", h.bps)
        .num("cluster", h.cluster)
        .num("total_sectors", h.total_sectors)
        .str("disk_guid", &h.disk_guid.to_string())
        .str("part_guid", &h.part_guid.to_string())
        .str("type_guid", &h.ptype.to_string())
        .str("type_name", h.ptype.type_name())
        .num("part_length", h.part_length)
        .num("data_bytes", h.data_bytes)
        .num("extents", img.exts.len() as u64)
        .num("file_len", img.file_len());
    if let Some(h2) = &img.h2 {
        m.str("id", &h2.id.to_string())
            .num("created", h2.created)
            .num("block_size", h2.block_size)
            .num("num_blocks", h2.num_blocks);
        if let Some(mm) = &img.map {
            m.num("used_blocks", mm.used.iter().filter(|&&u| u).count() as u64);
        }
        if img.is_incremental() {
            m.str("base_name", &String::from_utf8_lossy(&h2.name))
                .str("base_id", &h2.base_id.to_string())
                .str("base_sha256", &h2.base_sha.iter().map(|b| format!("{b:02x}")).collect::<String>());
        }
    }
    if let Some(s) = sha256 {
        m.str("sha256", s).bool("verified", true);
    }
    m
}

/// The `image` document of `partmove image-info`: the tip's head facts plus a
/// `chain` array (oldest first) when the image is an incremental — each
/// member's own sha256 is present only after --verify proved it.
pub fn image_doc(
    chain: &[(std::path::PathBuf, crate::image::Image)],
    shas: &[Option<String>],
    verify_seconds: Option<u64>,
) -> Obj {
    let (tip_path, tip) = chain.last().expect("a chain is never empty");
    let h = &tip.head;
    let mut o = doc();
    o.str("file", &tip_path.display().to_string())
        .str("kind", if tip.is_incremental() { "incremental" } else { "full" })
        .num("image_version", h.version as u64)
        .bool("compressed", h.compressed)
        .num("sector_size", h.sector_size)
        .num("bps", h.bps)
        .num("cluster", h.cluster)
        .num("total_sectors", h.total_sectors)
        .str("disk_guid", &h.disk_guid.to_string())
        .str("part_guid", &h.part_guid.to_string())
        .str("type_guid", &h.ptype.to_string())
        .str("type_name", h.ptype.type_name())
        .num("part_length", h.part_length)
        .num("data_bytes", h.data_bytes)
        .num("extents", tip.exts.len() as u64)
        .num("file_len", tip.file_len())
        .arr("chain", chain.iter().enumerate().map(|(i, (p, img))| Val::Obj(image_member(p, img, &shas[i]).0)).collect());
    if let Some(s) = &shas[chain.len() - 1] {
        o.str("sha256", s).bool("verified", true);
    }
    if let Some(sec) = verify_seconds {
        o.num("verify_seconds", sec);
    }
    o
}

/// The `plan` event of `partmove delete`: the entry that will be removed and the check
/// list whose failures refuse the write.
pub fn delete_plan(disk: u32, p: &crate::engine::Part, checks: &[alloc::Check], apply: bool, target: &DiskIdentity) -> Obj {
    let mut o = event("plan");
    o.str("op", "delete")
        .num("disk", disk as u64)
        .num("partition", p.number as u64)
        .str("part_id", &p.id.to_string())
        .str("kind", kind(&p.ptype))
        .str("type_name", p.ptype.type_name())
        .num("start", p.start)
        .num("length", p.length)
        .arr("checks", checks.iter().map(check_json).collect())
        .bool("apply", apply)
        .set("target", identity(target));
    o
}

/// The `plan` event of `partmove format`: the volume's partition, the filesystem that
/// will be written onto it, and the same protection checks as delete.
#[allow(clippy::too_many_arguments)]
pub fn format_plan(
    disk: u32,
    p: &crate::engine::Part,
    fs: &str,
    label: Option<&str>,
    quick: bool,
    checks: &[alloc::Check],
    apply: bool,
    target: &DiskIdentity,
) -> Obj {
    let mut o = event("plan");
    o.str("op", "format")
        .num("disk", disk as u64)
        .num("partition", p.number as u64)
        .str("part_id", &p.id.to_string())
        .str("kind", kind(&p.ptype))
        .num("start", p.start)
        .num("length", p.length)
        .str("fs", fs)
        .opt_str("label", label)
        .bool("quick", quick)
        .arr("checks", checks.iter().map(check_json).collect())
        .bool("apply", apply)
        .set("target", identity(target));
    o
}

/// `{"event":"progress","phase":"format","done":…,"total":100}` while FormatEx runs.
pub fn format_progress(percent: u32) -> Obj {
    let mut o = event("progress");
    o.str("phase", "format").num("done", percent as u64).num("total", 100);
    o
}

/// The `plan` event of `partmove wipe`: the byte range to zero — a partition's
/// (its GPT entry stays) or, without `partition`, the whole disk's, table
/// included — plus the --verify/--trim flags and the refusal checklist.
#[allow(clippy::too_many_arguments)]
pub fn wipe_plan(
    disk: u32,
    part: Option<&crate::engine::Part>,
    start: u64,
    length: u64,
    verify: bool,
    trim: bool,
    checks: &[alloc::Check],
    apply: bool,
    target: &DiskIdentity,
) -> Obj {
    let mut o = event("plan");
    o.str("op", "wipe")
        .num("disk", disk as u64)
        .opt_num("partition", part.map(|p| p.number as u64));
    if let Some(p) = part {
        o.str("part_id", &p.id.to_string())
            .str("kind", kind(&p.ptype))
            .str("type_name", p.ptype.type_name());
    }
    o.num("start", start)
        .num("length", length)
        .bool("verify", verify)
        .bool("trim", trim)
        .arr("checks", checks.iter().map(check_json).collect())
        .bool("apply", apply)
        .set("target", identity(target));
    o
}

/// `{"event":"progress","phase":"wipe"|"verify"|"scan","done":…,"total":…,"rate":…}`.
/// `scan` is the recover pass over unallocated space (`total` = gap bytes, the
/// fast pass covers them in MiB-sized steps).
pub fn phased_progress(phase: &str, done: u64, total: u64, rate: u64) -> Obj {
    let mut o = event("progress");
    o.str("phase", phase).num("done", done).num("total", total).num("rate", rate);
    o
}

/// `{"event":"done","op":"wipe","seconds":…,"verified":…,"trim":…}`; `trim` is
/// null without --trim, else "done" | "unsupported" | "failed" (a failure also
/// sends a warning event).
pub fn wipe_done(seconds: u64, verified: bool, trim: Option<&str>) -> Obj {
    let mut o = event("done");
    o.str("op", "wipe")
        .num("seconds", seconds)
        .bool("verified", verified)
        .opt_str("trim", trim);
    o
}

/// One recovered-partition candidate inside `candidates` and the recover `plan`.
fn recover_candidate_json(n: u64, c: &crate::recover::Candidate) -> Val {
    let mut o = Obj::new();
    o.num("n", n)
        .str("fs", c.fs.name())
        .num("start", c.start)
        .num("length", c.length)
        .opt_str("label", c.label.as_deref())
        .bool("via_backup", c.via_backup)
        .str(
            "confidence",
            match c.confidence {
                crate::recover::Confidence::High => "high",
                crate::recover::Confidence::Low => "low",
            },
        )
        .arr("notes", c.notes.iter().map(|s| Val::Str(s.clone())).collect());
    Val::Obj(o.0)
}

/// `{"event":"candidates","disk":N,"deep":B,"scanned":S,"candidates":[…]}` — the
/// recover scan result, emitted after every scan; `n` numbers what --pick uses.
pub fn recover_candidates(disk: u32, deep: bool, scanned: u64, cands: &[crate::recover::Candidate]) -> Obj {
    let mut o = event("candidates");
    o.num("disk", disk as u64)
        .bool("deep", deep)
        .num("scanned", scanned)
        .arr(
            "candidates",
            cands.iter().enumerate().map(|(i, c)| recover_candidate_json(i as u64 + 1, c)).collect(),
        );
    o
}

/// The `plan` event of `recover --apply --pick`: the candidate, the GPT slot it
/// takes (basic data, a fresh unique GUID), and the restore checks.
#[allow(clippy::too_many_arguments)]
pub fn recover_plan(
    disk: u32,
    pick: u64,
    c: &crate::recover::Candidate,
    slot: Option<u32>,
    part_id: &Guid,
    checks: &[alloc::Check],
    apply: bool,
    target: &DiskIdentity,
) -> Obj {
    let mut o = event("plan");
    o.str("op", "recover")
        .num("disk", disk as u64)
        .num("pick", pick)
        .set("candidate", recover_candidate_json(pick, c))
        .opt_num("partition", slot.map(u64::from))
        .str("kind", "basic")
        .str("part_id", &part_id.to_string())
        .arr("checks", checks.iter().map(check_json).collect())
        .bool("apply", apply)
        .set("target", identity(target));
    o
}

/// The `plan` event of the small write commands (`letter`, `label`, `set-type`,
/// `set-attr`): a shared header, then `f` adds the command's own fields.
/// `changed:false` means the request was already true on disk (a no-op run:
/// nothing is written and no confirmation is asked).
#[allow(clippy::too_many_arguments)]
pub fn attr_plan(
    op: &str,
    disk: u32,
    num: u32,
    part_id: &Guid,
    target: &DiskIdentity,
    apply: bool,
    changed: bool,
    f: impl FnOnce(&mut Obj),
) -> Obj {
    let mut o = event("plan");
    o.str("op", op)
        .num("disk", disk as u64)
        .num("partition", num as u64)
        .str("part_id", &part_id.to_string())
        .bool("changed", changed);
    f(&mut o);
    o.set("target", identity(target)).bool("apply", apply);
    o
}

/// `{"event":"done","op":"…","seconds":…}` for the small write commands.
pub fn attr_done(op: &str, seconds: u64) -> Obj {
    let mut o = event("done");
    o.str("op", op).num("seconds", seconds);
    o
}

/// The `align-check` document: every partition's offset from a 1 MiB and a 4 KiB
/// boundary, and the start a `partmove move` could slide it to when the slide fits.
pub fn align_doc(disk: u32, sector_size: u32, a: &[crate::attr::Align]) -> Obj {
    let mut o = doc();
    o.num("disk", disk as u64)
        .num("sector_size", sector_size as u64)
        .num("misaligned", a.iter().filter(|x| x.off_mib != 0).count() as u64)
        .arr(
            "parts",
            a.iter()
                .map(|p| {
                    let mut q = Obj::new();
                    q.num("number", p.number as u64)
                        .num("start", p.start)
                        .num("length", p.length)
                        .num("off_mib", p.off_mib)
                        .num("off_4k", p.off_4k)
                        .opt_num("fix_to", p.fix_to);
                    Val::Obj(q.0)
                })
                .collect(),
        );
    o
}

/// The `plan` event of `partmove resize`: the entry whose length will change,
/// the direction and requested new length, the limits and the check list.
/// `min_len` is Windows' shrink floor (null when it was not asked); `max_len`
/// is the effective extend ceiling the CLI computed — the geometric one
/// (`length` + `free_after`), tightened when Windows reports a lower SizeMax.
pub fn resize_plan(
    disk: u32,
    p: &crate::engine::Part,
    plan: &crate::resize::Plan,
    min_len: Option<u64>,
    max_len: u64,
    apply: bool,
    target: &DiskIdentity,
) -> Obj {
    let mut o = event("plan");
    o.str("op", "resize")
        .num("disk", disk as u64)
        .num("partition", p.number as u64)
        .str("part_id", &p.id.to_string())
        .str("kind", kind(&p.ptype))
        .str("type_name", p.ptype.type_name())
        .num("start", p.start)
        .num("length", p.length)
        .opt_str("direction", plan.dir.map(|d| d.name()))
        .num("new_length", plan.new_len)
        .opt_num("min_length", min_len)
        .num("max_length", max_len)
        .num("free_after", plan.free_after)
        .arr("checks", plan.checks.iter().map(check_json).collect())
        .bool("apply", apply)
        .set("target", identity(target));
    o
}

/// One partition of a `convert` plan: `kind`/`type_guid` are the GPT side,
/// `mbr_type` the MBR type byte (the source type for `-> gpt`, the planned one
/// for `-> mbr`). `start`/`length` are bytes; the byte range never changes.
fn convert_part_json(p: &crate::convert::Part, ss: u64) -> Val {
    let mut o = Obj::new();
    o.num("number", p.number as u64)
        .num("start", p.start_lba * ss)
        .num("length", p.len_lba * ss)
        .num("mbr_type", p.mbr_type as u64)
        .str("kind", kind(&p.gpt_type))
        .str("type_guid", &p.gpt_type.to_string())
        .bool("logical", p.logical)
        .bool("boot", p.boot);
    Val::Obj(o.0)
}

/// The `plan` event of `partmove convert`: the style change, the partitions it
/// maps (byte ranges are preserved), the entries it drops (`-> mbr` MSRs
/// without a filesystem), the checklist and the disk identity.
pub fn convert_plan(disk: u32, p: &crate::convert::Plan, ss: u64, apply: bool, target: &DiskIdentity) -> Obj {
    let mut o = event("plan");
    o.str("op", "convert")
        .num("disk", disk as u64)
        .str("from", p.from.name())
        .str("to", p.to.name())
        .bool("already", p.already)
        .str("disk_guid", &p.disk_guid.to_string())
        .num("signature", p.signature as u64)
        .arr("parts", p.parts.iter().map(|pt| convert_part_json(pt, ss)).collect())
        .arr("dropped", p.dropped.iter().map(|pt| convert_part_json(pt, ss)).collect())
        .arr("checks", p.checks.iter().map(check_json).collect())
        .bool("apply", apply)
        .set("target", identity(target));
    o
}

/// `{"event":"progress","phase":"write","done":…,"total":…}` while the sector
/// writes of a `convert` run land (bytes).
pub fn convert_progress(done: u64, total: u64) -> Obj {
    let mut o = event("progress");
    o.str("phase", "write").num("done", done).num("total", total);
    o
}

/// The `plan` event of `partmove convert <sysdisk> --to gpt --allow-system-disk`
/// (issue #87): `mode:"mbr2gpt"` marks the delegated system conversion — the
/// byte writes are mbr2gpt.exe's, there is no `writes` list or `progress`
/// stream. `os_partition` is the running Windows' partition (mbr2gpt carves
/// `esp_bytes` off it), `sys_partition` the active one it retires.
pub fn sysconvert_plan(disk: u32, p: &crate::sysconvert::Plan, ss: u64, apply: bool, target: &DiskIdentity) -> Obj {
    let mut o = event("plan");
    o.str("op", "convert")
        .str("mode", "mbr2gpt")
        .num("disk", disk as u64)
        .str("from", "mbr")
        .str("to", "gpt")
        .bool("already", p.already)
        .num("esp_bytes", p.esp_bytes)
        .num("os_partition", p.os_num as u64)
        .num("sys_partition", p.sys_num as u64)
        .arr("parts", p.parts.iter().map(|pt| convert_part_json(pt, ss)).collect())
        .arr("checks", p.checks.iter().map(check_json).collect())
        .bool("apply", apply)
        .set("target", identity(target));
    o
}

/// `{"event":"mbr2gpt","phase":"validate|convert","rc":…,"seconds":…,"logs":…,"tail":…}` —
/// a run of %windir%\System32\mbr2gpt.exe. `rc` is its documented exit code
/// (0 success … 10 apply failure, 100 converted but BCD partially unrestored);
/// `tail` is the last lines of its combined output, `logs` the /logs: directory
/// (setuperr.log/setupact.log live there).
pub fn mbr2gpt_event(phase: &str, rc: i32, seconds: u64, logs: &str, tail: &str) -> Obj {
    let mut o = event("mbr2gpt");
    o.str("phase", phase)
        .num("rc", rc.max(0) as u64)
        .num("seconds", seconds)
        .str("logs", logs)
        .str("tail", tail);
    o
}

/// `{"event":"verify","op":"convert","ok":…,"detail":…}` — the post-conversion
/// layout verification (GPT style, preserved starts, ESP placement, recovery
/// attributes); `ok:false` means the run ended with an error event instead.
pub fn sysconvert_verify(ok: bool, detail: &str) -> Obj {
    let mut o = event("verify");
    o.str("op", "convert").bool("ok", ok).str("detail", detail);
    o
}

/// The `plan` event of `partmove check` (#83): the byte range a surface pass
/// would cover, the volume chkdsk would run on (`volume`/`fs` are null without
/// a volume), the mode flags and the refusal checklist.
#[allow(clippy::too_many_arguments)]
pub fn check_plan(
    disk: u32,
    p: &crate::engine::Part,
    surface: bool,
    repair: bool,
    volume: Option<&str>,
    fs: Option<&str>,
    checks: &[alloc::Check],
    apply: bool,
    target: &DiskIdentity,
) -> Obj {
    let mut o = event("plan");
    o.str("op", "check")
        .num("disk", disk as u64)
        .num("partition", p.number as u64)
        .str("part_id", &p.id.to_string())
        .str("kind", kind(&p.ptype))
        .str("type_name", p.ptype.type_name())
        .num("start", p.start)
        .num("length", p.length)
        .opt_str("volume", volume)
        .opt_str("fs", fs)
        .bool("surface", surface)
        .bool("repair", repair)
        .arr("checks", checks.iter().map(check_json).collect())
        .bool("apply", apply)
        .set("target", identity(target));
    o
}

/// `{"event":"check","repair":…,"target":…,"code":…,"verdict":…,"summary":[…]}` —
/// the chkdsk run's end: its exit code (`code`), the verdict it maps to
/// ("clean" | "repaired" | "cleanup" | "errors"), and the tail of its output.
/// partmove itself exits with `code`.
pub fn check_result(repair: bool, target: &str, v: crate::check::Verdict, summary: &[String]) -> Obj {
    let mut o = event("check");
    o.bool("repair", repair)
        .str("target", target)
        .num("code", v.code())
        .str("verdict", v.name())
        .arr("summary", summary.iter().map(|s| Val::Str(s.clone())).collect());
    o
}

/// `{"event":"surface","scanned":…,"bad_count":…,"bad":[{offset,length}]} — the
/// read-only scan of the partition's byte range; `bad` lists each unreadable
/// range at disk offsets (contiguous bad 1 MiB blocks merged).
pub fn surface_result(scanned: u64, bad: &[crate::check::Bad]) -> Obj {
    let mut o = event("surface");
    o.num("scanned", scanned)
        .num("bad_count", bad.len() as u64)
        .arr(
            "bad",
            bad.iter()
                .map(|b| {
                    let mut e = Obj::new();
                    e.num("offset", b.offset).num("length", b.length);
                    Val::Obj(e.0)
                })
                .collect(),
        );
    o
}

/// The `plan` event of `partmove ntfs-map`: the partition, the checklist and
/// the disk identity. `apply` is always false — the command only reads.
pub fn ntfs_map_plan(disk: u32, p: &crate::engine::Part, checks: &[alloc::Check], target: &DiskIdentity) -> Obj {
    let mut o = event("plan");
    o.str("op", "ntfs-map")
        .num("disk", disk as u64)
        .num("partition", p.number as u64)
        .str("part_id", &p.id.to_string())
        .str("kind", kind(&p.ptype))
        .str("type_name", p.ptype.type_name())
        .num("start", p.start)
        .num("length", p.length)
        .arr("checks", checks.iter().map(check_json).collect())
        .bool("apply", false)
        .set("target", identity(target));
    o
}

/// `{"event":"ntfs_map",…}` — the finished walk: the geometry, the counts,
/// the map's inconsistencies (`problems`), what keeps the volume from being
/// quiescent (`health`), and the verdict partmove exits with (`code`).
pub fn ntfs_map_result(
    m: &crate::ntfsmap::Map,
    s: &crate::ntfsmap::Summary,
    h: &crate::ntfsmap::Health,
    problems: &[String],
    health: &[String],
    v: crate::ntfsmap::Verdict,
) -> Obj {
    let strs = |l: &[String]| -> Vec<Val> { l.iter().map(|s| Val::Str(s.clone())).collect() };
    let mut o = event("ntfs_map");
    o.num("cluster_size", m.geom.cluster)
        .num("clusters", m.geom.clusters)
        .num("record_size", m.geom.rec_size)
        .num("mft_records", m.mft_records)
        .num("records", s.records)
        .num("extension_records", s.extension_records)
        .num("segments", s.segments)
        .num("runs", s.runs)
        .num("sparse_runs", s.sparse_runs)
        .num("owned", s.owned)
        .num("high", s.high);
    match m.volume_info {
        Some((major, minor, flags)) => o.obj("volume", |e| {
            e.num("major", major as u64).num("minor", minor as u64).num("flags", flags as u64);
        }),
        None => o.set("volume", Val::Null),
    };
    let sig = h.hiberfil.as_ref().map(|r| match r {
        Ok(b) => b.iter().map(|&c| if c.is_ascii_graphic() { c as char } else { '.' }).collect::<String>(),
        Err(_) => "unreadable".into(),
    });
    o.opt_str("hiberfil", sig.as_deref())
        .arr("problems", strs(problems))
        .arr("health", strs(health))
        .num("code", v.code())
        .str("verdict", v.name());
    o
}

/// The `plan` event of `partmove fsconvert`: the partition and its volume, the
/// filesystem it converts from (`fs`), `to` (always "ntfs" in v1), the
/// free-space estimate convert needs (`used_bytes`/`free_bytes`/`need_bytes`,
/// null when unmeasured), the checklist and the disk identity.
#[allow(clippy::too_many_arguments)]
pub fn fsconvert_plan(
    disk: u32,
    p: &crate::engine::Part,
    volume: Option<&str>,
    fs: Option<&str>,
    used: Option<u64>,
    free: Option<u64>,
    need: Option<u64>,
    checks: &[alloc::Check],
    apply: bool,
    target: &DiskIdentity,
) -> Obj {
    let mut o = event("plan");
    o.str("op", "fsconvert")
        .num("disk", disk as u64)
        .num("partition", p.number as u64)
        .str("part_id", &p.id.to_string())
        .str("kind", kind(&p.ptype))
        .str("type_name", p.ptype.type_name())
        .num("start", p.start)
        .num("length", p.length)
        .opt_str("volume", volume)
        .opt_str("fs", fs)
        .str("to", "ntfs")
        .opt_num("used_bytes", used)
        .opt_num("free_bytes", free)
        .opt_num("need_bytes", need)
        .arr("checks", checks.iter().map(check_json).collect())
        .bool("apply", apply)
        .set("target", identity(target));
    o
}

/// `{"event":"fsconvert","target":…,"code":…,"fs":…,"seconds":…,"summary":[…]}` —
/// the convert run's end: the child's exit code (0 = converted), the volume's
/// filesystem read back afterwards, and the tail of its output.
pub fn fsconvert_result(target: &str, code: Option<i32>, fs: Option<&str>, seconds: u64, summary: &[String]) -> Obj {
    let mut o = event("fsconvert");
    o.str("target", target)
        .opt_num("code", code.map(|c| c as u32 as u64))
        .opt_str("fs", fs)
        .num("seconds", seconds)
        .arr("summary", summary.iter().map(|s| Val::Str(s.clone())).collect());
    o
}

/// The `journal` document when the file holds an interrupted `allocate`.
pub fn alloc_journal_doc(j: &AllocJournal) -> Obj {
    let mut o = doc();
    o.bool("exists", true)
        .str("kind", "alloc")
        .num("disk", j.disk as u64)
        .str("disk_guid", &j.disk_guid.to_string())
        .num("size", j.size)
        .str("target_part", &j.target.to_string())
        .str("donor_part", &j.donor.to_string())
        .num("done_steps", j.done as u64)
        .num("total_steps", j.steps.len() as u64)
        .arr(
            "steps",
            j.steps.iter().enumerate().map(|(i, s)| alloc_step_json(i as u64 + 1, s)).collect(),
        )
        .set(
            "inner",
            j.inner.as_ref().map_or(Val::Null, |inner| {
                let mut o = Obj::new();
                o.str("phase", phase_name(inner.phase))
                    .num("done", inner.done)
                    .num("length", inner.length)
                    .num("total", inner.copy_total())
                    .num("chunk", inner.chunk);
                Val::Obj(o.0)
            }),
        );
    o
}

/// `partmove journal --json` for a split/merge journal.
pub fn sm_journal_doc(j: &crate::splitmerge::SmJournal, num: &dyn Fn(&Guid) -> Option<u32>) -> Obj {
    let mut o = doc();
    o.bool("exists", true)
        .str("kind", j.kind.name())
        .num("disk", j.disk as u64)
        .str("disk_guid", &j.disk_guid.to_string())
        .num("done_steps", j.done as u64)
        .num("total_steps", j.steps.len() as u64)
        .arr("steps", j.steps.iter().enumerate().map(|(i, s)| sm_step_json(i as u64 + 1, s, num)).collect());
    o
}

/// `partmove journal --json` for a recluster journal.
pub fn rc_journal_doc(j: &crate::recluster::Journal, num: &dyn Fn(&Guid) -> Option<u32>) -> Obj {
    let mut o = doc();
    o.bool("exists", true)
        .str("kind", "recluster")
        .num("disk", j.disk as u64)
        .str("disk_guid", &j.disk_guid.to_string())
        .str("stage", &j.stage)
        .num("moved_files", j.moved.files)
        .num("moved_bytes", j.moved.bytes)
        .num("done_steps", j.done as u64)
        .num("total_steps", j.steps.len() as u64)
        .arr("steps", j.steps.iter().enumerate().map(|(i, s)| rc_step_json(i as u64 + 1, s, num)).collect());
    o
}

/// One `kind=fsconvert` journal step (stage -> format(fat32) -> restore).
pub fn fc_step_json(n: u64, s: &crate::fsconvert::FcStep, num: &dyn Fn(&Guid) -> Option<u32>) -> Val {
    use crate::fsconvert::FcStep;
    let mut o = Obj::new();
    o.num("n", n);
    let (part, kind) = match s {
        FcStep::Stage { part } => (part, "stage"),
        FcStep::Format { part, .. } => (part, "format"),
        FcStep::Restore { part } => (part, "restore"),
    };
    o.str("kind", kind)
        .set("partition", num(part).map(|v| Val::Num(v as u64)).unwrap_or(Val::Null))
        .str("part_id", &part.to_string());
    if let FcStep::Format { label, .. } = s {
        o.str("fs", "FAT32").str("label", label);
    }
    Val::Obj(o.0)
}

/// The `plan` event of `partmove fsconvert --to fat32`: the steps, checks,
/// the file tally the stage holds, the accepted losses the scan found
/// (`losses`), the refused entries (`problems`), and the drop set.
#[allow(clippy::too_many_arguments)]
pub fn fc_plan(
    disk: u32,
    pnum: u32,
    p: &crate::fsconvert::FatPlan,
    num: &dyn Fn(&Guid) -> Option<u32>,
    stage: &str,
    losses: &[crate::fsconvert::FatProblem],
    problems: &[(String, String)],
    accept_loss: bool,
    target: &DiskIdentity,
    apply: bool,
    resume: Option<usize>,
) -> Obj {
    let mut o = event("plan");
    o.str("op", "fsconvert")
        .str("to", "fat32")
        .num("disk", disk as u64)
        .num("partition", pnum as u64)
        .str("stage", stage)
        .arr("steps", p.steps.iter().enumerate().map(|(i, s)| fc_step_json(i as u64 + 1, s, num)).collect())
        .arr("checks", p.checks.iter().map(check_json).collect())
        .num("files", p.total.files)
        .num("bytes", p.total.bytes)
        .arr(
            "losses",
            losses
                .iter()
                .map(|p| {
                    let mut e = Obj::new();
                    e.str("path", &p.rel).str("kind", p.kind.name());
                    Val::Obj(e.0)
                })
                .collect(),
        )
        .arr(
            "problems",
            problems
                .iter()
                .map(|(path, why)| {
                    let mut e = Obj::new();
                    e.str("path", path).str("why", why);
                    Val::Obj(e.0)
                })
                .collect(),
        )
        .bool("accept_loss", accept_loss)
        .set("target", identity(target))
        .bool("apply", apply);
    if let Some(done) = resume {
        o.bool("resume", true).num("done_steps", done as u64);
    }
    o
}

pub fn fc_step(n: u64, total: u64, s: &crate::fsconvert::FcStep, done: bool) -> Obj {
    use crate::fsconvert::FcStep;
    let mut o = event("step");
    o.num("n", n).num("of", total).str(
        "kind",
        match s {
            FcStep::Stage { .. } => "stage",
            FcStep::Format { .. } => "format",
            FcStep::Restore { .. } => "restore",
        },
    );
    o.str("state", if done { "done" } else { "start" });
    o
}

/// The `journal` document when the file holds an interrupted fsconvert.
pub fn fc_journal_doc(j: &crate::fsconvert::FcJournal, num: &dyn Fn(&Guid) -> Option<u32>) -> Obj {
    let mut o = doc();
    o.bool("exists", true)
        .str("kind", "fsconvert")
        .num("disk", j.disk as u64)
        .str("disk_guid", &j.disk_guid.to_string())
        .str("stage", &j.stage)
        .num("moved_files", j.moved.files)
        .num("moved_bytes", j.moved.bytes)
        .num("done_steps", j.done as u64)
        .num("total_steps", j.steps.len() as u64)
        .arr("drops", j.drops.iter().map(|d| Val::Str(d.clone())).collect())
        .arr("steps", j.steps.iter().enumerate().map(|(i, s)| fc_step_json(i as u64 + 1, s, num)).collect());
    o
}

/// One partition of the `ssdclone clone` plan event.
pub struct ClonePart {
    /// 1-based GPT entry number, the "#N" the plan prints
    pub index: u32,
    pub ptype: Guid,
    /// partition length, bytes
    pub length: u64,
    /// byte offset on the source
    pub offset: u64,
    /// byte offset on the target (differs only with --grow-c)
    pub target_offset: u64,
    /// the existing method text ("NTFS via VSS, allocated clusters", "raw", …)
    pub method: String,
    /// "vss" | "vss_decrypted" | "raw"
    pub method_kind: &'static str,
    /// bytes read from the source (estimate in a dry run, null when unknown)
    pub copy_bytes: Option<u64>,
    /// what the VSS snapshot does not freeze, as the plan prints it
    pub left_out: Vec<String>,
}

/// The `plan` event of `ssdclone clone`.
#[allow(clippy::too_many_arguments)]
pub fn clone_plan(
    src: &DiskIdentity,
    dst: &DiskIdentity,
    disk_guid: &Guid,
    grow_c: bool,
    decrypt: bool,
    vss: bool,
    verify: bool,
    encrypted: &[(u32, String, Vec<String>)],
    parts: &[ClonePart],
    unallocated_after: u64,
    apply: bool,
) -> Obj {
    let mut o = event("plan");
    o.set("source", identity(src))
        .set("target", identity(dst))
        .str("disk_guid", &disk_guid.to_string())
        .bool("grow_c", grow_c)
        .bool("decrypt", decrypt)
        .bool("vss", vss)
        .bool("verify", verify)
        .arr(
            "encrypted",
            encrypted
                .iter()
                .map(|(partition, volume, letters)| {
                    let mut e = Obj::new();
                    e.num("partition", *partition as u64)
                        .str("volume", volume)
                        .arr("letters", letters.iter().map(|l| Val::Str(l.clone())).collect());
                    Val::Obj(e.0)
                })
                .collect(),
        )
        .arr(
            "partitions",
            parts
                .iter()
                .map(|p| {
                    let mut e = Obj::new();
                    e.num("index", p.index as u64)
                        .str("type_name", p.ptype.type_name())
                        .str("kind", kind(&p.ptype))
                        .num("length", p.length)
                        .num("offset", p.offset)
                        .num("target_offset", p.target_offset)
                        .str("method", &p.method)
                        .str("method_kind", p.method_kind)
                        .opt_num("copy_bytes", p.copy_bytes)
                        .arr("left_out", p.left_out.iter().map(|s| Val::Str(s.clone())).collect());
                    Val::Obj(e.0)
                })
                .collect(),
        )
        .num("unallocated_after", unallocated_after)
        .bool("apply", apply);
    o
}

/// The `vss` event: the snapshot set is taken. `failed_writers` are writer descriptions
/// ("'name': state (error)") of the writers that did not take part cleanly.
pub fn vss_event(set_id: &Guid, volumes: usize, writers: usize, failed_writers: &[String]) -> Obj {
    let mut o = event("vss");
    o.str("set_id", &format!("{{{set_id}}}"))
        .num("volumes", volumes as u64)
        .num("writers", writers as u64)
        .num("failed", failed_writers.len() as u64)
        .arr("failed_writers", failed_writers.iter().map(|w| Val::Str(w.clone())).collect());
    o
}

/// `{"event":"progress","partition":N,…}` for ssdclone runs; `rate` is bytes/s.
pub fn clone_progress(partition: u32, done: u64, total: u64, overall_done: u64, overall_total: u64, rate: u64) -> Obj {
    let mut o = event("progress");
    o.num("partition", partition as u64)
        .num("done", done)
        .num("total", total)
        .num("overall_done", overall_done)
        .num("overall_total", overall_total)
        .num("rate", rate);
    o
}

pub fn partition_done(partition: u32, verified: bool) -> Obj {
    let mut o = event("partition_done");
    o.num("partition", partition as u64).bool("verified", verified);
    o
}

/// `{"event":"done",…}` for ssdclone runs. `moved`: the layout changed (--grow-c), so C:
/// should be extended after booting; `extend_c` is the command for it. `online_cmd` brings
/// the GUID-colliding target online when it stays attached as a second disk.
pub fn clone_done(seconds: u64, moved: bool, extend_c: Option<&str>, online_cmd: Option<&str>, bitlocker_reenable: bool) -> Obj {
    let mut o = event("done");
    o.num("seconds", seconds)
        .bool("moved", moved)
        .opt_str("extend_c", extend_c)
        .opt_str("online_cmd", online_cmd)
        .bool("bitlocker_reenable", bitlocker_reenable);
    o
}

// ---- PreOS execution (issue #14): the queue/queued/result events of the
// design's 決定事項 8. `move --preos` emits `queue` + `queued` after the plan;
// `preos --status` reports one document.

/// The `queue` event: the signed queue that was just written — the consented
/// steps the next restart will run.
pub fn preos_queue(j: &preos::Journal) -> Obj {
    let mut o = event("queue");
    o.str("id", &j.id.to_string())
        .num("disk", j.disk as u64)
        .str("disk_guid", &j.disk_guid.to_string())
        .num("steps_total", j.steps.len() as u64)
        .num("steps_done", j.done as u64)
        .arr("steps", j.steps.iter().enumerate().map(|(i, s)| alloc_step_json(i as u64 + 1, s)).collect());
    o
}

/// The `queued` event: the reservation is complete — where the queue lives and
/// which staged image / BCD entry the next restart uses.
pub fn preos_queued(id: &Guid, site_class: &str, site_disk: u32, site_part: u32, wim: &str, bcd: &str) -> Obj {
    let mut o = event("queued");
    o.str("id", &id.to_string())
        .str("site", site_class)
        .num("site_disk", site_disk as u64)
        .num("site_partition", site_part as u64)
        .str("wim", wim)
        .str("bcd", bcd);
    o
}

fn result_fields(o: &mut Obj, r: &preos::Outcome) {
    o.str("id", &r.id.to_string())
        .str("status", if r.ok { "ok" } else { "error" })
        .str("time", &r.time)
        .num("steps_done", r.steps_done as u64)
        .num("steps_total", r.steps_total as u64)
        .str("message", &r.message);
}

/// `preos --status`: one document — the state (`idle`, `queued`, `interrupted`,
/// `done`, `failed`, `missing`), plus the queue and result objects when present.
pub fn preos_status(
    status: &str,
    queue: Option<&preos::Journal>,
    journal_pending: bool,
    result: Option<&preos::Outcome>,
    armed: Option<&str>,
) -> Obj {
    let mut o = doc();
    o.str("command", "preos");
    o.str("status", status);
    o.opt_str("armed", armed);
    o.bool("journal", journal_pending);
    if let Some(q) = queue {
        o.obj("queue", |o| {
            o.str("id", &q.id.to_string())
                .str("disk_guid", &q.disk_guid.to_string())
                .num("steps_total", q.steps.len() as u64)
                .num("steps_done", q.done as u64)
                .arr("steps", q.steps.iter().enumerate().map(|(i, s)| alloc_step_json(i as u64 + 1, s)).collect());
        });
    }
    if let Some(r) = result {
        o.obj("result", |o| result_fields(o, r));
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::confirm::{DiskIdentity, PartSummary};

    fn render(v: &Val) -> String {
        v.render()
    }

    #[test]
    fn string_escaping() {
        let check = |s: &str| render(&Val::Str(s.into()));
        assert_eq!(check(""), "\"\"");
        assert_eq!(check("plain ascii 123 !~"), "\"plain ascii 123 !~\"");
        assert_eq!(check("a\"b"), "\"a\\\"b\"");
        assert_eq!(check("a\\b"), "\"a\\\\b\"");
        assert_eq!(check(r"C:\path\to"), "\"C:\\\\path\\\\to\"");
        assert_eq!(check("line\nbreak"), "\"line\\nbreak\"");
        assert_eq!(check("a\rb\tc"), "\"a\\rb\\tc\"");
        // every control character below 0x20 is escaped
        for c in '\u{0}'..'\u{20}' {
            let s = check(&c.to_string());
            assert!(s.starts_with("\"\\"), "{c:?} -> {s}");
        }
        // non-ASCII stays UTF-8, never \uXXXX
        assert_eq!(check("ディスク ä"), "\"ディスク ä\"");
        // DEL and above pass through
        assert_eq!(check("a\u{7f}b"), "\"a\u{7f}b\"");
    }

    #[test]
    fn object_and_array_rendering() {
        let mut o = Obj::new();
        o.num("n", 42).bool("b", true).str("s", "x").set("z", Val::Null);
        assert_eq!(o.render(), r#"{"n":42,"b":true,"s":"x","z":null}"#);
        o.arr("a", vec![Val::Num(1), Val::Str("two".into()), Val::Arr(vec![])]);
        assert_eq!(o.render(), r#"{"n":42,"b":true,"s":"x","z":null,"a":[1,"two",[]]}"#);
        o.obj("inner", |i| {
            i.str("k", "v");
        });
        assert!(o.render().ends_with(r#","inner":{"k":"v"}}"#));
    }

    #[test]
    fn docs_and_events() {
        let mut d = doc();
        assert_eq!(d.render(), r#"{"version":1}"#);
        d.str("x", "y");
        assert_eq!(d.render(), r#"{"version":1,"x":"y"}"#);
        assert_eq!(error_doc("nope").render(), r#"{"version":1,"error":"nope"}"#);
        assert_eq!(error_event("boom").render(), r#"{"event":"error","message":"boom"}"#);
        assert_eq!(dry_run().render(), r#"{"event":"dry_run"}"#);
        assert_eq!(move_done(1 << 20, 7).render(), r#"{"event":"done","start":1048576,"seconds":7}"#);
    }

    #[test]
    fn partition_kinds() {
        assert_eq!(kind(&guid::BASIC_DATA), "basic");
        assert_eq!(kind(&guid::RECOVERY), "recovery");
        assert_eq!(kind(&guid::EFI), "efi");
        assert_eq!(kind(&guid::MSR), "msr");
        assert_eq!(kind(&guid::MOVING), "moving");
        assert_eq!(kind(&Guid([7; 16])), "other");
    }

    #[test]
    fn free_gap_merging() {
        // usable 0..100, parts at 10..20 and 30..50, min gap 5
        let parts = [(30, 20), (10, 10)];
        assert_eq!(free_gaps(0, 100, &parts, 5), vec![(0, 10), (20, 10), (50, 50)]);
        // gaps exactly at the limit are kept (>= min_gap)
        assert_eq!(free_gaps(0, 100, &[(5, 90)], 5), vec![(0, 5), (95, 5)]);
        // smaller gaps drop; overlapping parts merge via the cursor
        assert_eq!(free_gaps(0, 100, &[(0, 40), (30, 60), (95, 5)], 5), vec![(90, 5)]);
        assert_eq!(free_gaps(0, 100, &[], 5), vec![(0, 100)]);
        assert_eq!(free_gaps(0, 100, &[(0, 100)], 5), vec![]);
    }

    fn disk_id() -> DiskIdentity {
        DiskIdentity {
            number: 3,
            vendor: "Msft".into(),
            product: "Virtual Disk".into(),
            serial: "SN001".into(),
            size: 4 << 30,
            bus: "File Backed Virtual".into(),
            style: "GPT".into(),
            parts: vec![PartSummary { number: 1, start: 1 << 20, length: 1 << 30, kind: "data".into(), id: None, mount: "R:\\".into() }],
            ..Default::default()
        }
    }

    #[test]
    fn identity_shape() {
        let s = render(&identity(&disk_id()));
        for want in [
            r#"{"number":3,"model":"Msft Virtual Disk","serial":"SN001","bus":"File Backed Virtual","#,
            r#""size":4294967296,"disk_guid":null,"system":false,"removable":false,"style":"GPT","#,
            r#""parts":[{"number":1,"start":1048576,"length":1073741824,"kind":"data","id":null,"mount":"R:\\"}]}"#,
        ] {
            assert!(s.contains(want), "missing {want:?} in {s}");
        }
    }

    #[test]
    fn disk_info_shape() {
        let mut d = DiskInfo {
            number: 0,
            model: "KIOXIA EXCERIA PLUS G3 SSD".into(),
            serial: "ABCD".into(),
            bus: "NVMe".into(),
            size: 1_000_204_886_016,
            sector_size: 512,
            physical_sector_size: Some(4096),
            style: "gpt".into(),
            system: true,
            virtual_: false,
            removable: false,
            source_ok: true,
            source_error: None,
            target_ok: false,
            target_error: Some("disk 0 holds the running Windows; it cannot be the target".into()),
            usable_start: Some(1 << 20),
            usable_end: Some(999_000_000),
            ..Default::default()
        };
        d.parts = vec![PartInfo {
            number: 1,
            ptype: guid::EFI,
            id: Guid([9; 16]),
            name: "EFI system partition".into(),
            start: 1 << 20,
            length: 100 << 20,
            attrs: 0x8000_0000_0000_0001,
            bitlocker: Some(false),
            mbr_type: None,
            logical: None,
            active: None,
            volume: Some(VolInfo {
                path: r"\\?\Volume{1111-2222}\".into(),
                letters: vec![],
                label: "".into(),
                fs: "FAT32".into(),
                capacity: Some(90 << 20),
                free: Some(80 << 20),
            }),
        }];
        let s = render(&d.to_json(false));
        for want in [
            r#"{"number":0,"model":"KIOXIA EXCERIA PLUS G3 SSD","serial":"ABCD","bus":"NVMe","#,
            r#""size":1000204886016,"sector_size":512,"physical_sector_size":4096,"style":"gpt","#,
            r#""system":true,"virtual":false,"removable":false,"source_ok":true,"source_error":null,"#,
            r#""target_ok":false,"target_error":"disk 0 holds the running Windows; it cannot be the target","#,
            r#""usable_start":1048576,"usable_end":999000000,"partitions":["#,
            r#"{"number":1,"kind":"efi","type_guid":"c12a7328-f81f-11d2-ba4b-00a0c93ec93b","type_name":"efi","#,
            r#""name":"EFI system partition","id":"09090909-0909-0909-0909-090909090909","start":1048576,"length":104857600,"#,
            r#""bitlocker":false,"mbr_type":null,"logical":null,"active":null,"volume":{"path":"\\\\?\\Volume{1111-2222}\\","letters":[],"label":"","fs":"FAT32","#,
            r#""capacity":94371840,"free":83886080}}],"error":null}"#,
        ] {
            assert!(s.contains(want), "missing {want:?} in {s}");
        }
        // no "free" array in a `disks` entry (the volume's own "free" number stays),
        // present in `list`
        assert!(!s.contains("\"free\":["));
        let s = render(&d.to_json(true));
        assert!(s.contains(r#""free":[]"#));

        // a disk that cannot be read keeps only number + error
        let bad = DiskInfo { number: 7, error: Some("open failed".into()), ..Default::default() };
        assert_eq!(render(&bad.to_json(false)), r#"{"number":7,"error":"open failed"}"#);
    }

    #[test]
    fn move_plan_event() {
        let o = move_plan(
            3,
            Some(4),
            &guid::BASIC_DATA,
            &guid::RECOVERY,
            100 << 20,
            300 << 20,
            50 << 20,
            16 << 20,
            true,
            &disk_id(),
            None,
        );
        let s = o.render();
        for want in [
            r#"{"event":"plan","disk":3,"partition":4,"part_id":"ebd0a0a2-b9e5-4433-87c0-68b6b72699c7","#,
            r#""kind":"recovery","type_name":"recov","length":52428800,"from":104857600,"to":314572800,"#,
            r#""direction":"right","distance":209715200,"chunk":16777216,"aligned":true,"target":{"number":3,"#,
        ] {
            assert!(s.contains(want), "missing {want:?} in {s}");
        }
        assert!(!s.contains("resume"));

        let r = move_plan(
            3,
            Some(4),
            &guid::BASIC_DATA,
            &guid::RECOVERY,
            100 << 20,
            300 << 20,
            50 << 20,
            16 << 20,
            true,
            &disk_id(),
            Some((Phase::Copy, 5 << 20)),
        );
        let s = r.render();
        assert!(s.contains(r#","resume":true,"phase":"copy","done":5242880}"#), "{s}");
    }

    #[test]
    fn attr_events() {
        let o = attr_plan("set_attr", 4, 2, &Guid([5; 16]), &disk_id(), true, true, |f| {
            f.str("from_attrs", "0x0000000000000000")
                .str("to_attrs", "0x4000000000000000")
                .obj("changes", |c| {
                    c.bool("hidden", true);
                });
        });
        let s = o.render();
        for want in [
            r#"{"event":"plan","op":"set_attr","disk":4,"partition":2,"part_id":"05050505-0505-0505-0505-050505050505","#,
            r#""changed":true,"from_attrs":"0x0000000000000000","to_attrs":"0x4000000000000000","#,
            r#""changes":{"hidden":true},"target":{"number":3,"#,
        ] {
            assert!(s.contains(want), "missing {want:?} in {s}");
        }
        assert!(s.ends_with(r#","apply":true}"#));
        assert_eq!(attr_done("letter", 0).render(), r#"{"event":"done","op":"letter","seconds":0}"#);
    }

    #[test]
    fn align_document() {
        let parts = vec![
            crate::attr::Align { number: 1, start: 1 << 20, length: 10 << 20, off_mib: 0, off_4k: 0, fix_to: None },
            crate::attr::Align {
                number: 2,
                start: (100 << 20) + 512,
                length: 20 << 20,
                off_mib: 512,
                off_4k: 512,
                fix_to: Some(100 << 20),
            },
        ];
        let s = align_doc(4, 512, &parts).render();
        for want in [
            r#"{"version":1,"disk":4,"sector_size":512,"misaligned":1,"parts":["#,
            r#"{"number":1,"start":1048576,"length":10485760,"off_mib":0,"off_4k":0,"fix_to":null}"#,
            r#"{"number":2,"start":104858112,"length":20971520,"off_mib":512,"off_4k":512,"fix_to":104857600}"#,
        ] {
            assert!(s.contains(want), "missing {want:?} in {s}");
        }
        assert!(s.ends_with("]}"));
    }

    #[test]
    fn journal_document() {
        assert_eq!(journal_doc(None, None).render(), r#"{"version":1,"exists":false}"#);
        assert_eq!(
            journal_doc(None, Some("journal missing done")).render(),
            r#"{"version":1,"exists":true,"error":"journal missing done"}"#
        );
        let j = Journal {
            disk: 2,
            disk_guid: Guid([1; 16]),
            part_id: Guid([2; 16]),
            orig_type: guid::BASIC_DATA,
            old_start: 100,
            new_start: 200,
            length: 300,
            chunk: 50,
            phase: Phase::Copy,
            done: 150,
            extents: None,
        };
        let s = journal_doc(Some(&j), None).render();
        assert_eq!(
            s,
            r#"{"version":1,"exists":true,"kind":"move","disk":2,"disk_guid":"01010101-0101-0101-0101-010101010101","part_id":"02020202-0202-0202-0202-020202020202","phase":"copy","done":150,"length":300,"total":300,"from":100,"to":200,"chunk":50}"#
        );
    }

    #[test]
    fn alloc_events() {
        let l = crate::engine::Layout {
            disk_guid: Guid([1; 16]),
            usable_start: 0,
            usable_end: 110 << 20,
            parts: vec![
                crate::engine::Part { number: 1, start: 0, length: 10 << 20, ptype: guid::EFI, id: Guid([1; 16]) },
                crate::engine::Part { number: 2, start: 10 << 20, length: 30 << 20, ptype: guid::BASIC_DATA, id: Guid([2; 16]) },
                crate::engine::Part { number: 3, start: 40 << 20, length: 10 << 20, ptype: guid::RECOVERY, id: Guid([3; 16]) },
                crate::engine::Part { number: 4, start: 50 << 20, length: 40 << 20, ptype: guid::BASIC_DATA, id: Guid([4; 16]) },
            ],
        };
        let p = alloc::plan(&l, 4, 2, 20 << 20, Some(3));
        let s = alloc_plan(7, &p, Some(25 << 20), &disk_id(), false, None).render();
        // a remedy the GUI can run is carried as `action`
        let mut q = p.clone();
        q.checks.push(
            alloc::Check::new("pagefile", alloc::Status::Fail, "ページファイル", "D: にあります")
                .action(alloc::Action::PagefileOff(vec!["D:".into()])),
        );
        q.checks.push(alloc::Check::new("pagefile", alloc::Status::Fail, "ページファイル", "再起動待ち").action(alloc::Action::Reboot));
        let qs = alloc_plan(7, &q, None, &disk_id(), false, None).render();
        assert!(qs.contains(r#""action":{"kind":"pagefile_off","letters":["D:"]}}"#), "{qs}");
        assert!(qs.contains(r#""action":{"kind":"reboot"}}"#), "{qs}");
        for want in [
            r#"{"event":"plan","disk":7,"from":4,"to":2,"size":20971520,"#,
            r#""steps":[{"n":1,"kind":"winre_disable","partition":3}"#,
            r#"{"n":2,"kind":"shrink","partition":4,"from_length":41943040,"new_length":20971520}"#,
            r#"{"n":3,"kind":"move","partition":4,"#,
            r#""from":52428800,"to":73400320,"length":20971520}"#,
            r#"{"n":6,"kind":"extend","partition":2,"from_length":31457280,"new_length":52428800}"#,
            r#""checks":[{"id":"size","status":"ok","name":"サイズ","detail":"20 MiB","fix":"","action":null}"#,
            r#""moves":[4,3],"max_size":26214400,"target":{"number":3,"#,
            r#""apply":false}"#,
        ] {
            assert!(s.contains(want), "missing {want:?} in {s}");
        }
        // step boundary events + progress + done
        let st = alloc_step(3, 6, &p.steps[2], false);
        assert_eq!(st.render(), r#"{"event":"step","n":3,"of":6,"kind":"move","partition":4,"state":"start"}"#);
        let st = alloc_step(3, 6, &p.steps[2], true);
        assert!(st.render().contains(r#""state":"done""#));
        assert_eq!(
            alloc_progress(3, 5, 20, 25, 60, 999).render(),
            r#"{"event":"progress","step":3,"done":5,"total":20,"overall_done":25,"overall_total":60,"rate":999}"#
        );
        assert_eq!(alloc_done(42).render(), r#"{"event":"done","seconds":42}"#);
        // the alloc journal document
        let mut j = p.journal(7);
        j.done = 2;
        let jd = alloc_journal_doc(&j).render();
        assert!(jd.contains(r#""kind":"alloc","disk":7"#), "{jd}");
        assert!(jd.contains(r#""done_steps":2,"total_steps":6"#), "{jd}");
        assert!(jd.contains(r#""inner":null"#), "{jd}");
    }

    #[test]
    fn resize_plan_event() {
        let l = crate::engine::Layout {
            disk_guid: Guid([1; 16]),
            usable_start: 0,
            usable_end: 100 << 20,
            parts: vec![
                crate::engine::Part { number: 3, start: 0, length: 40 << 20, ptype: guid::BASIC_DATA, id: Guid([3; 16]) },
                crate::engine::Part { number: 4, start: 90 << 20, length: 10 << 20, ptype: guid::BASIC_DATA, id: Guid([4; 16]) },
            ],
        };
        let p = crate::resize::plan(&l, 3, 60 << 20);
        // the reported ceiling may be tighter than the geometric 90 MiB
        let s = resize_plan(7, &l.parts[0], &p, Some(12 << 20), 88 << 20, false, &disk_id()).render();
        for want in [
            r#"{"event":"plan","op":"resize","disk":7,"partition":3,"part_id":"03030303-0303-0303-0303-030303030303","#,
            r#""kind":"basic","type_name":"data","start":0,"length":41943040,"direction":"extend","#,
            r#""new_length":62914560,"min_length":12582912,"max_length":92274688,"free_after":52428800,"#,
            r#""checks":[{"id":"size","status":"ok","name":"サイズ","#,
            r#""apply":false,"target":{"number":3,"#,
        ] {
            assert!(s.contains(want), "missing {want:?} in {s}");
        }
        // a shrink with the supported-size floor unknown
        let p2 = crate::resize::plan(&l, 3, 20 << 20);
        let s2 = resize_plan(7, &l.parts[0], &p2, None, p2.max_len(), true, &disk_id()).render();
        assert!(s2.contains(r#""direction":"shrink","new_length":20971520,"min_length":null"#), "{s2}");
        assert!(s2.contains(r#""apply":true"#), "{s2}");
    }

    #[test]
    fn clone_events() {
        let parts = vec![
            ClonePart {
                index: 1,
                ptype: guid::EFI,
                length: 100 << 20,
                offset: 1 << 20,
                target_offset: 1 << 20,
                method: "raw".into(),
                method_kind: "raw",
                copy_bytes: Some(100 << 20),
                left_out: vec![],
            },
            ClonePart {
                index: 3,
                ptype: guid::BASIC_DATA,
                length: 2 << 30,
                offset: 101 << 20,
                target_offset: 101 << 20,
                method: "NTFS via VSS, allocated clusters".into(),
                method_kind: "vss",
                copy_bytes: Some(1 << 30),
                left_out: vec!["pagefile.sys 2.0 GiB".into()],
            },
        ];
        let enc = vec![(3u32, "C:".to_string(), vec!["C:".to_string()])];
        let o = clone_plan(&disk_id(), &disk_id(), &Guid([3; 16]), false, true, true, true, &enc, &parts, 8 << 30, true);
        let s = o.render();
        for want in [
            r#"{"event":"plan","source":{"number":3,"#,
            r#""disk_guid":"03030303-0303-0303-0303-030303030303","grow_c":false,"decrypt":true,"vss":true,"verify":true,"#,
            r#""encrypted":[{"partition":3,"volume":"C:","letters":["C:"]}],"#,
            r#"{"index":1,"type_name":"efi","kind":"efi","length":104857600,"offset":1048576,"target_offset":1048576,"method":"raw","method_kind":"raw","copy_bytes":104857600,"left_out":[]}"#,
            r#""method":"NTFS via VSS, allocated clusters","method_kind":"vss","copy_bytes":1073741824,"left_out":["pagefile.sys 2.0 GiB"]}]"#,
            r#""unallocated_after":8589934592,"apply":true}"#,
        ] {
            assert!(s.contains(want), "missing {want:?} in {s}");
        }
        // copy_bytes may be null (dry-run estimate failed)
        let p2 = ClonePart {
            index: 3,
            ptype: guid::BASIC_DATA,
            length: 2 << 30,
            offset: 101 << 20,
            target_offset: 101 << 20,
            method: "NTFS via VSS, allocated clusters".into(),
            method_kind: "vss",
            copy_bytes: None,
            left_out: vec![],
        };
        let s = clone_plan(&disk_id(), &disk_id(), &Guid([3; 16]), false, false, true, true, &[], &[p2], 0, false).render();
        assert!(s.contains(r#""copy_bytes":null"#), "{s}");

        let v = vss_event(&Guid([4; 16]), 2, 9, &["'W': failed at freeze (0x123)".into()]);
        assert_eq!(
            v.render(),
            r#"{"event":"vss","set_id":"{04040404-0404-0404-0404-040404040404}","volumes":2,"writers":9,"failed":1,"failed_writers":["'W': failed at freeze (0x123)"]}"#
        );
        let p = clone_progress(3, 10, 100, 20, 500, 12345);
        assert_eq!(
            p.render(),
            r#"{"event":"progress","partition":3,"done":10,"total":100,"overall_done":20,"overall_total":500,"rate":12345}"#
        );
        assert_eq!(partition_done(3, true).render(), r#"{"event":"partition_done","partition":3,"verified":true}"#);
        let d = clone_done(61, true, Some("Resize-Partition -DriveLetter C"), Some("Set-Disk -Number 1 -IsOffline $false"), true);
        assert_eq!(
            d.render(),
            r#"{"event":"done","seconds":61,"moved":true,"extend_c":"Resize-Partition -DriveLetter C","online_cmd":"Set-Disk -Number 1 -IsOffline $false","bitlocker_reenable":true}"#
        );
        assert!(clone_done(61, false, None, None, false).render().contains(r#""extend_c":null"#));
    }
}
