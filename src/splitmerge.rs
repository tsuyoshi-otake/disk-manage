//! `split` / `merge` (#17): partition table steps around a cross-volume file move
//! (fmove.rs), driven by one durable journal like `allocate`.
//!
//! split P --dir X [--dir Y]: shrink P, create + format a new NTFS partition Q in
//! the freed tail, move each folder to `Q:\<folder name>`.
//! merge A B: move everything on B into `A:\_merged_<label>`, delete B (only once
//! nothing but System Volume Information / $RECYCLE.BIN is left on it), extend A
//! over B's space.
//!
//! Every step accepts its own result on redo (a crash can land after the work
//! but before `done` is journaled): resize to a length the partition already
//! has is skipped, create finishes a half-created Q, the file move re-walks what
//! is left, delete of a gone B is skipped.

use crate::alloc::{Check, Status};
use crate::engine::{Layout, Part};
use crate::fmove::{self, Fs, Tally};
use crate::guid::{self, Guid};
use crate::lang::t;
use crate::tr;
use std::fmt::Write as _;

pub const MIB: u64 = 1 << 20;
pub const GIB: u64 = 1 << 30;
/// a volume root keeps these: Windows recreates them, and they are not the user's
pub const ROOT_SKIP: &[&str] = &["System Volume Information", "$RECYCLE.BIN"];
/// the smallest NTFS volume worth creating
pub const MIN_NEW: u64 = 64 * MIB;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Split,
    Merge,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Split => "split",
            Kind::Merge => "merge",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// Resize-Partition `part` to `new_len` (shrink P / extend A)
    Resize { part: Guid, new_len: u64 },
    /// create Q (basic data, this GUID) at [start, start+len), format NTFS with
    /// `label`, give it `letter` (None: no letter)
    Create { part: Guid, start: u64, len: u64, label: String, letter: Option<char> },
    /// move `src` (relative to `from`'s root; "" = the whole volume) to `dst`
    /// (relative to `to`'s root)
    Move { from: Guid, src: String, to: Guid, dst: String },
    /// delete B; refused while anything but ROOT_SKIP is left on it
    Delete { part: Guid },
    /// `split --preos` only (issue #86): the file moves, deferred to the queued
    /// PreOS run — the host still runs the resize and create above while
    /// reserving; this step then writes the queue, stages the image and arms
    /// the boot. `from_len` is P's pre-shrink length, which the queue's
    /// recorded-done shrink pins. Always the last step.
    Reserve { from: Guid, from_len: u64, to: Guid, files: Vec<(String, String)> },
}

/// Folder sizes the host measured, for the plan.
#[derive(Clone, Debug)]
pub struct Folder {
    /// relative to the volume root, `\`-separated, no leading `\`
    pub rel: String,
    pub tally: Tally,
}

#[derive(Clone, Debug)]
pub struct Plan {
    pub kind: Kind,
    pub disk_guid: Guid,
    pub steps: Vec<Step>,
    pub checks: Vec<Check>,
    /// what the file move carries
    pub total: Tally,
}

impl Plan {
    pub fn ok(&self) -> bool {
        self.checks.iter().all(|c| c.status != Status::Fail)
    }
}

fn round_up(v: u64, a: u64) -> u64 {
    v.div_ceil(a) * a
}

/// The new partition's size for `t` of files: each file rounded to a 4 KiB
/// cluster plus a 1 KiB MFT record, 64 MiB of NTFS metadata, then headroom of
/// 10% (at least 1 GiB), in whole MiB.
pub fn new_size(t: Tally, cluster_bytes: u64) -> u64 {
    let need = t.bytes + t.files * (cluster_bytes + 1024) + 64 * MIB;
    round_up(need + (need / 10).max(GIB), MIB)
}

fn name_of(p: &Part) -> String {
    format!("#{}", p.number)
}

fn data_kind_check(checks: &mut Vec<Check>, id: &'static str, p: &Part) {
    if p.ptype == guid::BASIC_DATA {
        checks.push(Check::new(id, Status::Ok, t("種類", "Kind"), format!("{}: basic data", name_of(p))));
    } else {
        checks.push(
            Check::new(id, Status::Fail, t("種類", "Kind"), tr!("{} はデータ パーティションではありません", "{} is not a basic data partition", name_of(p)))
                .fix(t("NTFS のデータ パーティションを指定してください", "pick an NTFS data partition")),
        );
    }
}

/// The folder name for a merged volume: `_merged_<label>` with characters NTFS
/// refuses replaced, or `_merged_<number>` without a usable label.
pub fn merged_name(label: &str, number: u32) -> String {
    let clean: String = label
        .trim()
        .chars()
        .map(|c| if c.is_control() || "<>:\"/\\|?*".contains(c) { '_' } else { c })
        .collect::<String>()
        .trim_end_matches(['.', ' '])
        .to_string();
    if clean.is_empty() { format!("_merged_{number}") } else { format!("_merged_{clean}") }
}

/// Split partition `num`: the folders move to a new partition `new_id` made from
/// its tail. `min_len` is the host's shrink floor (Get-PartitionSupportedSize).
#[allow(clippy::too_many_arguments)]
pub fn plan_split(
    l: &Layout,
    num: u32,
    folders: &[Folder],
    min_len: u64,
    cluster_bytes: u64,
    new_id: Guid,
    label: &str,
    letter: Option<char>,
) -> Plan {
    let mut checks = Vec::new();
    let mut steps = Vec::new();
    let mut total = Tally::default();
    let Some(p) = l.find_num(num) else {
        checks.push(Check::new("part", Status::Fail, t("パーティション", "Partition"), "partition not found"));
        return Plan { kind: Kind::Split, disk_guid: l.disk_guid, steps, checks, total };
    };
    data_kind_check(&mut checks, "kind", p);
    let mut names: Vec<String> = Vec::new();
    for f in folders {
        let name = f.rel.rsplit('\\').next().unwrap_or("").to_string();
        if f.rel.is_empty() || name.is_empty() {
            checks.push(Check::new("folders", Status::Fail, t("フォルダ", "Folders"), t("ドライブのルートそのものは指定できません", "the drive root itself cannot be split off")));
        } else if names.iter().any(|n| n.eq_ignore_ascii_case(&name)) {
            checks.push(
                Check::new("folders", Status::Fail, t("フォルダ", "Folders"), tr!("同じ名前のフォルダが 2 つあります: {name}", "two folders have the same name: {name}"))
                    .fix(t("新しいパーティションでは名前ごとにフォルダを作るため、名前の違うフォルダを指定してください", "each folder becomes a folder of that name on the new partition; pick folders with different names")),
            );
        } else if folders.iter().any(|o| o.rel != f.rel && f.rel.to_ascii_lowercase().starts_with(&format!("{}\\", o.rel.to_ascii_lowercase()))) {
            checks.push(Check::new("folders", Status::Fail, t("フォルダ", "Folders"), tr!("{} はほかに指定したフォルダの中にあります", "{} is inside another folder you picked", f.rel)));
        }
        names.push(name);
        total.files += f.tally.files;
        total.bytes += f.tally.bytes;
    }
    if folders.is_empty() {
        checks.push(Check::new("folders", Status::Fail, t("フォルダ", "Folders"), t("移すフォルダがありません", "no folder to move")));
    } else if checks.iter().all(|c| c.id != "folders") {
        checks.push(Check::new("folders", Status::Ok, t("フォルダ", "Folders"), tr!("{} 個のファイル、{} MiB", "{} files, {} MiB", total.files, total.bytes.div_ceil(MIB))));
    }
    let q_len = new_size(total, cluster_bytes).max(MIN_NEW);
    if q_len >= p.length {
        checks.push(Check::new("size", Status::Fail, t("サイズ", "Size"), tr!("新しいパーティションに {} MiB 必要ですが、#{} 全体が {} MiB です", "the new partition needs {} MiB but all of #{} is {} MiB", q_len / MIB, num, p.length / MIB)));
        return Plan { kind: Kind::Split, disk_guid: l.disk_guid, steps, checks, total };
    }
    let new_len = (p.length - q_len) / MIB * MIB;
    let q_start = p.start + new_len;
    let q_len = p.start + p.length - q_start;
    if new_len < min_len {
        checks.push(
            Check::new("shrink", Status::Fail, t("縮小できる量", "Shrinkable space"), tr!("#{num} は {} MiB までしか縮小できませんが、{} MiB まで縮める必要があります", "#{num} can only shrink to {} MiB, it would have to shrink to {} MiB", min_len.div_ceil(MIB), new_len / MIB))
                .fix(tr!("移すフォルダを減らすか、#{num} の空きを増やしてください", "pick fewer folders or free up space on #{num}")),
        );
    } else {
        checks.push(Check::new("shrink", Status::Ok, t("縮小できる量", "Shrinkable space"), tr!("#{num}: {} MiB → {} MiB", "#{num}: {} MiB -> {} MiB", p.length / MIB, new_len / MIB)));
    }
    if l.parts.len() >= crate::partops::MAX_SLOTS as usize {
        checks.push(Check::new("slot", Status::Fail, t("GPT の空き", "GPT slot"), t("GPT に空きエントリがありません", "the GPT has no free entry")));
    }
    steps.push(Step::Resize { part: p.id, new_len });
    steps.push(Step::Create { part: new_id, start: q_start, len: q_len, label: label.to_string(), letter });
    for (f, name) in folders.iter().zip(&names) {
        steps.push(Step::Move { from: p.id, src: f.rel.clone(), to: new_id, dst: name.clone() });
    }
    Plan { kind: Kind::Split, disk_guid: l.disk_guid, steps, checks, total }
}

/// Merge partition `b` into `a`: B's files go to `A:\<folder>`, B is deleted and
/// A grows over its space. `a_free` is A's free bytes, `b_used` what B's files
/// take (the host measured both).
pub fn plan_merge(l: &Layout, a: u32, b: u32, folder: &str, a_free: u64, b_used: Tally, cluster_bytes: u64) -> Plan {
    let mut checks = Vec::new();
    let mut steps = Vec::new();
    let (Some(pa), Some(pb)) = (l.find_num(a), l.find_num(b)) else {
        checks.push(Check::new("parts", Status::Fail, t("パーティション", "Partitions"), "partition not found"));
        return Plan { kind: Kind::Merge, disk_guid: l.disk_guid, steps, checks, total: b_used };
    };
    if a == b {
        checks.push(Check::new("parts", Status::Fail, t("パーティション", "Partitions"), t("同じパーティションです", "both are the same partition")));
        return Plan { kind: Kind::Merge, disk_guid: l.disk_guid, steps, checks, total: b_used };
    }
    data_kind_check(&mut checks, "kind_a", pa);
    data_kind_check(&mut checks, "kind_b", pb);
    let a_end = pa.start + pa.length;
    let between: Vec<&Part> = l.parts.iter().filter(|p| p.start >= a_end && p.start < pb.start).collect();
    if pb.start < a_end {
        checks.push(
            Check::new("order", Status::Fail, t("並び", "Order"), tr!("#{b} は #{a} より前にあります", "#{b} comes before #{a} on the disk"))
                .fix(t("ディスク上で後ろにあるパーティションを結合元 (B) にしてください (A は後ろへしか広げられません)", "pick the later partition as the one merged in (B): A can only grow toward the end")),
        );
    } else if !between.is_empty() {
        let list: Vec<String> = between.iter().map(|p| name_of(p)).collect();
        checks.push(Check::new("order", Status::Fail, t("並び", "Order"), tr!("#{a} と #{b} の間に {} があります", "{} lies between #{a} and #{b}", list.join(", "))));
    } else {
        checks.push(Check::new("order", Status::Ok, t("並び", "Order"), tr!("#{b} は #{a} のすぐ後ろ", "#{b} follows #{a}")));
    }
    // the moved files must fit in A as it is now (it only grows after B is gone)
    let need = b_used.bytes + b_used.files * (cluster_bytes + 1024);
    if need > a_free {
        checks.push(
            Check::new("space", Status::Fail, t("A の空き", "Free space on A"), tr!("#{b} のファイルに約 {} MiB 必要ですが、#{a} の空きは {} MiB です", "#{b}'s files need about {} MiB but #{a} has {} MiB free", need.div_ceil(MIB), a_free / MIB))
                .fix(tr!("#{a} の空きを増やすか、#{b} のファイルを減らしてください", "free up space on #{a} or remove files from #{b}")),
        );
    } else {
        checks.push(Check::new("space", Status::Ok, t("A の空き", "Free space on A"), tr!("{} MiB 必要 / 空き {} MiB", "{} MiB needed / {} MiB free", need.div_ceil(MIB), a_free / MIB)));
    }
    let new_len = (pb.start + pb.length - pa.start) / MIB * MIB;
    steps.push(Step::Move { from: pb.id, src: String::new(), to: pa.id, dst: folder.to_string() });
    steps.push(Step::Delete { part: pb.id });
    steps.push(Step::Resize { part: pa.id, new_len });
    Plan { kind: Kind::Merge, disk_guid: l.disk_guid, steps, checks, total: b_used }
}

// --- journal

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SmJournal {
    pub kind: Kind,
    pub disk: u32,
    pub disk_guid: Guid,
    pub steps: Vec<Step>,
    pub done: usize,
}

pub trait SmStore {
    fn save(&mut self, j: &SmJournal) -> Result<(), String>;
    fn remove(&mut self) -> Result<(), String>;
}

pub(crate) fn hex(s: &str) -> String {
    let mut o = String::new();
    for b in s.as_bytes() {
        let _ = write!(o, "{b:02x}");
    }
    o
}

pub(crate) fn unhex(s: &str) -> Result<String, String> {
    if !s.len().is_multiple_of(2) {
        return Err("journal: bad text field".into());
    }
    let bytes: Result<Vec<u8>, _> = (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16)).collect();
    String::from_utf8(bytes.map_err(|_| "journal: bad text field")?).map_err(|_| "journal: bad text field".into())
}

fn step_text(s: &Step) -> String {
    match s {
        Step::Resize { part, new_len } => format!("resize:{part}:{new_len}"),
        Step::Create { part, start, len, label, letter } => {
            format!("create:{part}:{start}:{len}:{}:{}", letter.map(String::from).unwrap_or_else(|| "-".into()), hex(label))
        }
        Step::Move { from, src, to, dst } => format!("move:{from}:{to}:{}:{}", hex(src), hex(dst)),
        Step::Delete { part } => format!("delete:{part}"),
        Step::Reserve { from, from_len, to, files } => {
            let pairs: String = files.iter().map(|(s, d)| format!(":{}:{}", hex(s), hex(d))).collect();
            format!("reserve:{from}:{to}:{from_len}:{}{pairs}", files.len())
        }
    }
}

fn parse_step(v: &str) -> Result<Step, String> {
    let f: Vec<&str> = v.split(':').collect();
    let g = |s: &str| Guid::parse(s).ok_or_else(|| "journal: bad guid".to_string());
    let n = |s: &str| s.parse::<u64>().map_err(|_| "journal: bad number".to_string());
    let step = match f.as_slice() {
        ["resize", p, l] => Step::Resize { part: g(p)?, new_len: n(l)? },
        ["create", p, s, l, letter, label] => {
            let letter = match *letter {
                "-" => None,
                x if x.len() == 1 && x.as_bytes()[0].is_ascii_uppercase() => x.chars().next(),
                _ => return Err("journal: bad letter".into()),
            };
            Step::Create { part: g(p)?, start: n(s)?, len: n(l)?, label: unhex(label)?, letter }
        }
        ["move", a, b, s, d] => Step::Move { from: g(a)?, to: g(b)?, src: unhex(s)?, dst: unhex(d)? },
        ["delete", p] => Step::Delete { part: g(p)? },
        ["reserve", a, b, fl, cnt, rest @ ..] => {
            let cnt: usize = cnt.parse().map_err(|_| "journal: bad reserve step".to_string())?;
            if rest.len() != cnt * 2 {
                return Err("journal: bad reserve step".into());
            }
            let files = rest
                .chunks_exact(2)
                .map(|w| Ok((unhex(w[0])?, unhex(w[1])?)))
                .collect::<Result<Vec<_>, String>>()?;
            Step::Reserve { from: g(a)?, to: g(b)?, from_len: n(fl)?, files }
        }
        _ => return Err(format!("journal: bad step {v}")),
    };
    match &step {
        Step::Resize { new_len, .. } | Step::Create { len: new_len, .. } if *new_len == 0 || new_len % MIB != 0 => {
            Err("journal: length is not a whole number of MiB".into())
        }
        Step::Move { dst, .. } if dst.is_empty() => Err("journal: empty move destination".into()),
        Step::Reserve { files, .. } if files.is_empty() || files.iter().any(|(s, d)| s.is_empty() || d.is_empty() || !rel_ok(s) || !rel_ok(d)) => {
            Err("journal: bad reserve step".into())
        }
        _ => Ok(step),
    }
}

/// `split --preos` (#86): rewrite a split plan so its moves queue for the next
/// restart's PreOS run — the resize and create still run on the host while
/// reserving; the folders become `Files` steps of the queued journal (see
/// `preos_queue`). `from_len` is P's pre-shrink length, which the queue's
/// recorded-done shrink pins.
pub fn as_preos_plan(plan: &mut Plan, from: Guid, from_len: u64, to: Guid) {
    let mut steps = Vec::new();
    let mut files = Vec::new();
    for s in plan.steps.drain(..) {
        match s {
            Step::Move { src, dst, .. } => files.push((src, dst)),
            s => steps.push(s),
        }
    }
    steps.push(Step::Reserve { from, from_len, to, files });
    plan.steps = steps;
}

/// A path relative to a volume root: `\`-separated, never climbing out
/// ("" names the volume itself and stays legal).
fn rel_ok(p: &str) -> bool {
    !p.starts_with('\\') && !p.contains(':') && !p.split('\\').any(|c| c == ".." || c == ".")
}

impl SmJournal {
    pub fn to_text(&self) -> String {
        let mut s = String::new();
        let _ = writeln!(s, "kind={}", self.kind.name());
        let _ = writeln!(s, "disk={}", self.disk);
        let _ = writeln!(s, "disk_guid={}", self.disk_guid);
        let _ = writeln!(s, "done={}", self.done);
        let _ = writeln!(s, "steps={}", self.steps.len());
        for (i, st) in self.steps.iter().enumerate() {
            let _ = writeln!(s, "s{i}={}", step_text(st));
        }
        s
    }

    pub fn from_text(text: &str) -> Result<SmJournal, String> {
        let (mut kind, mut disk, mut disk_guid, mut done, mut nsteps) = (None, None, None, None, None);
        let mut raw: Vec<(usize, String)> = Vec::new();
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            match k {
                "kind" => {
                    kind = Some(match v {
                        "split" => Kind::Split,
                        "merge" => Kind::Merge,
                        _ => return Err("journal: not a split/merge journal".into()),
                    })
                }
                "disk" => disk = Some(v.parse::<u32>().map_err(|_| "journal: bad disk")?),
                "disk_guid" => disk_guid = Some(Guid::parse(v).ok_or("journal: bad disk_guid")?),
                "done" => done = Some(v.parse::<usize>().map_err(|_| "journal: bad done")?),
                "steps" => nsteps = Some(v.parse::<usize>().map_err(|_| "journal: bad steps")?),
                _ => {
                    if let Some(i) = k.strip_prefix('s').and_then(|r| r.parse::<usize>().ok()) {
                        raw.push((i, v.to_string()));
                    }
                }
            }
        }
        let (Some(kind), Some(disk), Some(disk_guid), Some(done), Some(nsteps)) = (kind, disk, disk_guid, done, nsteps) else {
            return Err("journal: missing field".into());
        };
        if nsteps == 0 || raw.len() != nsteps || done > nsteps {
            return Err("journal: inconsistent step count".into());
        }
        raw.sort_by_key(|(i, _)| *i);
        if raw.iter().enumerate().any(|(n, (i, _))| n != *i) {
            return Err("journal: steps out of order".into());
        }
        let steps = raw.iter().map(|(_, v)| parse_step(v)).collect::<Result<Vec<_>, _>>()?;
        Ok(SmJournal { kind, disk, disk_guid, steps, done })
    }
}

// --- run

/// Host operations: Windows does the partition work; `fs` moves files between
/// the volumes `root` names.
pub trait Ops {
    fn layout(&self) -> Result<Layout, String>;
    /// Resize-Partition to exactly `new_len` (file system included).
    fn resize(&mut self, part: &Guid, new_len: u64) -> Result<(), String>;
    /// Create Q as journaled, or finish one a crash left half done (entry
    /// written but not formatted, or formatted without its letter).
    fn create(&mut self, part: &Guid, start: u64, len: u64, label: &str, letter: Option<char>) -> Result<(), String>;
    /// Remove the partition's GPT entry (its volume locked + dismounted first).
    fn delete(&mut self, part: &Guid) -> Result<(), String>;
    /// The volume's root as `fs` paths take it (`\\?\Volume{...}` on Windows).
    fn root(&self, part: &Guid) -> Result<String, String>;
    fn fs(&mut self) -> &mut dyn Fs;
    /// A reserve step's job (#86): write the PreOS queue (`preos_queue` built
    /// it — `done` of the steps already ran on this host), stage the image and
    /// arm the boot. The host never runs it in a plain split, and a merge
    /// journal holds no reserve steps; the default refuses.
    fn reserve(&mut self, steps: &[crate::alloc::Step], done: usize) -> Result<(), String> {
        let _ = (steps, done);
        Err("this op cannot reserve a PreOS run".into())
    }
}

/// Crash injection for the tests and `--crash-after`: stop just before the Nth
/// step (1-based).
#[derive(Clone, Copy, Debug, Default)]
pub struct Crash {
    pub step: Option<u64>,
}

pub fn validate(j: &SmJournal, l: &Layout) -> Result<(), String> {
    if l.disk_guid != j.disk_guid {
        return Err("journal's disk GUID does not match; refusing".into());
    }
    // a reserve step is always the last one: it defers the moves it carries
    // to the queued PreOS run, and the journal is removed when it finishes —
    // anything behind it would never run
    if j.steps.iter().any(|s| matches!(s, Step::Reserve { .. })) && !matches!(j.steps.last(), Some(Step::Reserve { .. })) {
        return Err("journal: a step sits behind the reserve".into());
    }
    // partitions a pending step needs must exist — except Q before its create
    // ran, which may or may not exist yet
    let created: Vec<Guid> = j.steps.iter().filter_map(|s| if let Step::Create { part, .. } = s { Some(*part) } else { None }).collect();
    for (i, s) in j.steps.iter().enumerate().skip(j.done) {
        let need: Vec<&Guid> = match s {
            Step::Resize { part, .. } => vec![part],
            Step::Create { .. } => vec![],
            Step::Move { from, to, .. } => vec![from, to],
            Step::Delete { .. } => vec![],
            Step::Reserve { from, to, .. } => vec![from, to],
        };
        for g in need {
            let pending_create = created.contains(g) && j.steps[..i].iter().enumerate().any(|(k, s)| matches!(s, Step::Create { part, .. } if part == g && k >= j.done));
            if !pending_create && l.find_id(g).is_none() {
                return Err(format!("journal's partition {g} is gone"));
            }
        }
    }
    Ok(())
}

/// The queue a reserve step writes (#86): each host-run resize/create becomes
/// the done prefix of a `kind=preos` journal — the shrink pins P's pre-shrink
/// length (recorded on the reserve step) so a disk where it never ran is
/// refused — and the deferred moves become `Files` steps. Called on the
/// pending last step, so `j.steps[..j.done]` are exactly the host-run prefix.
/// Returns (queue steps, the count to record done).
pub fn preos_queue(j: &SmJournal, l: &Layout) -> Result<(Vec<crate::alloc::Step>, usize), String> {
    if j.done >= j.steps.len() || !matches!(&j.steps[j.done], Step::Reserve { .. }) || j.done + 1 != j.steps.len() {
        return Err("journal: the queue can only be written at a pending last reserve step".into());
    }
    let Step::Reserve { from, from_len, to, files } = &j.steps[j.done] else { unreachable!() };
    let num = |g: &Guid| -> Result<u32, String> {
        l.find_id(g).map(|p| p.number).ok_or_else(|| format!("journal's partition {g} is gone"))
    };
    let mut steps = Vec::new();
    for s in &j.steps[..j.done] {
        match s {
            Step::Resize { part, new_len } => {
                steps.push(crate::alloc::Step::Shrink {
                    num: num(part)?,
                    part: *part,
                    // the only resize a split journal holds is P's shrink; its
                    // original length is the reserve step's recorded one
                    from_len: if part == from { *from_len } else { return Err("journal: a resize has no recorded original length".into()) },
                    new_len: *new_len,
                });
            }
            Step::Create { part, start, len, .. } => {
                steps.push(crate::alloc::Step::Create { num: num(part)?, part: *part, start: *start, len: *len });
            }
            _ => return Err("journal: a split reservation only carries host-run resize and create steps".into()),
        }
    }
    for (src, dst) in files {
        steps.push(crate::alloc::Step::Files { num: num(to)?, from: *from, src: src.clone(), to: *to, dst: dst.clone() });
    }
    Ok((steps, j.done))
}

/// Runs the journal's remaining steps. `on_step(n, step)` fires before each step
/// (1-based n); `on_progress(done, total)` during a file move.
pub fn run<S: SmStore, O: Ops>(
    store: &mut S,
    ops: &mut O,
    mut j: SmJournal,
    crash: Crash,
    on_step: &mut dyn FnMut(u32, &Step),
    on_progress: &mut dyn FnMut(Tally, Tally),
) -> Result<(), String> {
    if j.done > j.steps.len() {
        return Err("journal: done beyond steps".into());
    }
    validate(&j, &ops.layout()?)?;
    while j.done < j.steps.len() {
        let n = j.done as u64 + 1;
        if crash.step == Some(n) {
            return Err(crate::engine::SIMULATED_CRASH.into());
        }
        let step = j.steps[j.done].clone();
        on_step(n as u32, &step);
        run_step(ops, &j, &step, on_progress)?;
        j.done += 1;
        store.save(&j)?;
    }
    store.remove()
}

fn run_step<O: Ops>(ops: &mut O, j: &SmJournal, step: &Step, on_progress: &mut dyn FnMut(Tally, Tally)) -> Result<(), String> {
    match step {
        Step::Resize { part, new_len } => {
            let l = ops.layout()?;
            let p = l.find_id(part).ok_or("partition to resize is gone")?;
            if p.length != *new_len {
                ops.resize(part, *new_len)?;
            }
            Ok(())
        }
        Step::Create { part, start, len, label, letter } => {
            let l = ops.layout()?;
            if let Some(p) = l.find_id(part)
                && (p.start != *start || p.length != *len)
            {
                return Err(format!("partition {part} exists at another place; refusing"));
            }
            // nothing else may sit in Q's range (the shrink freed it)
            if l.parts.iter().any(|p| p.id != *part && p.start < start + len && *start < p.start + p.length) {
                return Err("the new partition's range is not free".into());
            }
            ops.create(part, *start, *len, label, *letter)
        }
        Step::Move { from, src, to, dst } => {
            let (sr, dr) = (ops.root(from)?, ops.root(to)?);
            let s = fmove::join(&sr, src);
            let d = fmove::join(&dr, dst);
            let (skip, remove_root) = if src.is_empty() { (ROOT_SKIP, false) } else { (&[][..], true) };
            let fs = ops.fs();
            if !fs.exists(&s)? {
                // a split folder that a finished earlier run already removed
                return if remove_root && fs.exists(&d)? { Ok(()) } else { Err(format!("{s} is gone")) };
            }
            let total = fmove::tally(&fs.walk(&s, skip)?);
            fmove::move_tree(fs, &s, &d, skip, remove_root, &mut |t| on_progress(t, total))?;
            Ok(())
        }
        Step::Delete { part } => {
            let l = ops.layout()?;
            if l.find_id(part).is_none() {
                return Ok(());
            }
            let root = ops.root(part)?;
            let left = ops.fs().walk(&root, ROOT_SKIP)?;
            if let Some(e) = left.first() {
                return Err(format!("refusing to delete: {} is still on it ({} entries left)", fmove::join(&root, &e.rel), left.len()));
            }
            ops.delete(part)
        }
        Step::Reserve { .. } => {
            // the moves were just deferred to a PreOS queue: build it from the
            // journal's own record so what is written matches what ran
            let (steps, done) = preos_queue(j, &ops.layout()?)?;
            ops.reserve(&steps, done)
        }
    }
}

/// The known folders living inside a profile root: their root may not move
/// (Windows finds it by path); a folder below them may.
const KNOWN_FOLDERS: &[&str] =
    &["desktop", "documents", "downloads", "music", "pictures", "videos", "favorites", "contacts", "links", "saved games", "searches"];

/// Whether a `split --preos --dir` may sit at this path of the running
/// Windows' own volume (#86): the volume layout Windows needs to boot and the
/// profile roots that moving would orphan are refused; anything else (a
/// user's own folders, a known folder's subfolders like `…\Videos\Archive`)
/// may go. `rel` is the folder's path from the volume root, `\`-separated.
/// The reason is returned for the refusal message.
pub fn c_folder_refusal(rel: &str) -> Option<String> {
    let c: Vec<String> = rel.split('\\').map(|s| s.to_ascii_lowercase()).collect();
    let is = |i: usize, names: &[&str]| i < c.len() && names.contains(&c[i].as_str());
    // the profile roots' known folders: the root itself refuses (Windows
    // finds it by path), a folder below it may move
    match c[0].as_str() {
        // moving any of these breaks the boot or the servicing stack
        "windows" | "program files" | "program files (x86)" | "programdata" | "recovery" | "$recycle.bin" | "system volume information" => {
            Some(format!("{rel}: Windows needs this folder where it is"))
        }
        "users" => match c.len() {
            1 => Some(format!("{rel}: moving the profile container would take every profile with it")),
            _ if is(2, &["appdata"]) => Some(format!("{rel}: AppData stays with its profile")),
            2 => Some(format!("{rel}: a user profile's root cannot move (Windows finds it by path)")),
            3 if is(2, KNOWN_FOLDERS) => Some(format!("{rel}: a known folder's root cannot move — pick a folder inside it")),
            _ => None,
        },
        _ => None,
    }
}

/// `full` (a --dir folder's absolute `X:\…` path) against the profile roots
/// and redirected known folders Windows resolves (`win::profile_paths`), on
/// any volume: refuses when `full` is one of them or their ancestor — moving
/// it takes what a login points at — or names AppData / a known folder
/// directly inside a profile root. Case-insensitive, trailing `\` ignored.
pub fn profile_refusal(full: &str, profiles: &[String], known: &[String]) -> Option<String> {
    let norm = |p: &str| p.trim_matches('\\').to_ascii_lowercase();
    let f = norm(full);
    // `below` = `full` is an ancestor of `p`: moving it takes `p` with it
    let below = |p: &str| -> bool { p.starts_with(&format!("{f}\\")) };
    for r in profiles.iter().map(|p| norm(p)) {
        if f == r {
            return Some(format!("{full}: a user profile's root cannot move (Windows finds it by path)"));
        }
        if below(&r) {
            return Some(format!("{full}: holds the profile at {r} — moving it takes the profile with it"));
        }
        if f == format!("{r}\\appdata") {
            return Some(format!("{full}: AppData stays with its profile"));
        }
        if KNOWN_FOLDERS.iter().any(|k| f == format!("{r}\\{k}")) {
            return Some(format!("{full}: a known folder's root cannot move — pick a folder inside it"));
        }
    }
    for k in known.iter().map(|p| norm(p)) {
        if f == k {
            return Some(format!("{full}: a redirected known folder cannot move (Windows finds it by path)"));
        }
        if below(&k) {
            return Some(format!("{full}: holds the known folder at {k} — moving it takes the folder with it"));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fmove::mem::{MemFs, Node, CRASH};

    fn g(n: u8) -> Guid {
        let mut b = [0u8; 16];
        b[0] = n;
        b[15] = 0x5a;
        Guid(b)
    }

    fn part(number: u32, start: u64, length: u64, id: Guid) -> Part {
        Part { number, start, length, ptype: guid::BASIC_DATA, id }
    }

    #[derive(Clone, Debug)]
    struct World {
        l: Layout,
        fs: MemFs,
        /// fail the op with this index (a crash inside the host call)
        crash_op: Option<usize>,
        ops: usize,
        formatted: Vec<Guid>,
        /// what a reserve step left (split --preos): the queue it wrote
        queued: Option<(Vec<crate::alloc::Step>, usize)>,
    }

    fn root_of(g: &Guid) -> String {
        format!("V{g}")
    }

    impl World {
        fn tick(&mut self) -> Result<(), String> {
            self.ops += 1;
            if self.crash_op == Some(self.ops) { Err(CRASH.into()) } else { Ok(()) }
        }
    }

    impl Ops for World {
        fn layout(&self) -> Result<Layout, String> {
            Ok(self.l.clone())
        }
        fn resize(&mut self, part: &Guid, new_len: u64) -> Result<(), String> {
            self.tick()?;
            let p = self.l.parts.iter_mut().find(|p| p.id == *part).ok_or("no part")?;
            p.length = new_len;
            Ok(())
        }
        fn create(&mut self, part: &Guid, start: u64, len: u64, _label: &str, _letter: Option<char>) -> Result<(), String> {
            if self.l.find_id(part).is_none() {
                self.tick()?;
                let number = (1..).find(|n| self.l.find_num(*n).is_none()).unwrap();
                self.l.parts.push(part_at(number, start, len, *part));
            }
            if !self.formatted.contains(part) {
                self.tick()?;
                self.fs.nodes.insert(root_of(part), Node::Dir);
                self.formatted.push(*part);
            }
            Ok(())
        }
        fn delete(&mut self, part: &Guid) -> Result<(), String> {
            self.tick()?;
            self.l.parts.retain(|p| p.id != *part);
            let pre = root_of(part);
            self.fs.nodes.retain(|k, _| !(k == &pre || k.starts_with(&format!("{pre}\\"))));
            Ok(())
        }
        fn root(&self, part: &Guid) -> Result<String, String> {
            Ok(root_of(part))
        }
        fn fs(&mut self) -> &mut dyn Fs {
            &mut self.fs
        }
        fn reserve(&mut self, steps: &[crate::alloc::Step], done: usize) -> Result<(), String> {
            self.tick()?;
            self.queued = Some((steps.to_vec(), done));
            Ok(())
        }
    }

    fn part_at(number: u32, start: u64, length: u64, id: Guid) -> Part {
        part(number, start, length, id)
    }

    #[derive(Default)]
    struct Store {
        saved: Option<SmJournal>,
        removed: bool,
    }
    impl SmStore for Store {
        fn save(&mut self, j: &SmJournal) -> Result<(), String> {
            self.saved = Some(SmJournal::from_text(&j.to_text())?);
            Ok(())
        }
        fn remove(&mut self) -> Result<(), String> {
            self.removed = true;
            Ok(())
        }
    }

    fn world() -> World {
        let (a, b) = (g(1), g(2));
        let l = Layout {
            disk_guid: g(9),
            usable_start: MIB,
            usable_end: 100 * GIB,
            parts: vec![part(1, MIB, 40 * GIB, a), part(2, 40 * GIB + MIB, 20 * GIB, b)],
        };
        let mut fs = MemFs::default();
        for d in [root_of(&a), root_of(&b)] {
            fs.nodes.insert(d.clone(), Node::Dir);
            fs.nodes.insert(format!("{d}\\System Volume Information"), Node::Dir);
        }
        let ra = root_of(&a);
        let rb = root_of(&b);
        for (k, v) in [
            (format!("{ra}\\Photos"), None),
            (format!("{ra}\\Photos\\2025"), None),
            (format!("{ra}\\Photos\\2025\\a.jpg"), Some(vec![1u8; 500])),
            (format!("{ra}\\Photos\\b.jpg"), Some(vec![2u8; 700])),
            (format!("{ra}\\keep.txt"), Some(b"stay".to_vec())),
            (format!("{rb}\\x.txt"), Some(b"x".to_vec())),
            (format!("{rb}\\sub"), None),
            (format!("{rb}\\sub\\y.bin"), Some(vec![3u8; 9000])),
        ] {
            fs.nodes.insert(k, v.map(Node::File).unwrap_or(Node::Dir));
        }
        World { l, fs, crash_op: None, ops: 0, formatted: vec![g(1), g(2)], queued: None }
    }

    fn photos() -> Folder {
        Folder { rel: "Photos".into(), tally: Tally { files: 2, bytes: 1200 } }
    }

    fn journal(p: &Plan) -> SmJournal {
        SmJournal { kind: p.kind, disk: 1, disk_guid: p.disk_guid, steps: p.steps.clone(), done: 0 }
    }

    #[test]
    fn new_size_headroom() {
        assert_eq!(new_size(Tally::default(), 4096), round_up(64 * MIB + GIB, MIB));
        let t = Tally { files: 1000, bytes: 50 * GIB };
        let need = 50 * GIB + 1000 * (4096 + 1024) + 64 * MIB;
        assert_eq!(new_size(t, 4096), round_up(need + need / 10, MIB));
    }

    #[test]
    fn merged_names() {
        assert_eq!(merged_name("Data", 5), "_merged_Data");
        assert_eq!(merged_name(" a:b/c. ", 5), "_merged_a_b_c");
        assert_eq!(merged_name("", 5), "_merged_5");
        assert_eq!(merged_name("...", 7), "_merged_7");
        assert_eq!(merged_name("写真", 2), "_merged_写真");
    }

    #[test]
    fn split_plan_and_run() {
        let w = world();
        let q = g(3);
        let p = plan_split(&w.l, 1, &[photos()], 10 * GIB, 4096, q, "Photos", Some('P'));
        assert!(p.ok(), "{:?}", p.checks);
        let q_len = new_size(photos().tally, 4096);
        assert_eq!(p.steps[0], Step::Resize { part: g(1), new_len: 40 * GIB - q_len });
        assert_eq!(p.steps[1], Step::Create { part: q, start: MIB + 40 * GIB - q_len, len: q_len, label: "Photos".into(), letter: Some('P') });
        assert_eq!(p.steps[2], Step::Move { from: g(1), src: "Photos".into(), to: q, dst: "Photos".into() });
        let mut w = w;
        let mut st = Store::default();
        run(&mut st, &mut w, journal(&p), Crash::default(), &mut |_, _| {}, &mut |_, _| {}).unwrap();
        assert!(st.removed);
        let rq = root_of(&q);
        assert_eq!(w.fs.nodes.get(&format!("{rq}\\Photos\\2025\\a.jpg")), Some(&Node::File(vec![1u8; 500])));
        assert!(!w.fs.nodes.contains_key(&format!("{}\\Photos", root_of(&g(1)))));
        assert!(w.fs.nodes.contains_key(&format!("{}\\keep.txt", root_of(&g(1)))));
        let pq = w.l.find_id(&q).unwrap();
        assert_eq!(pq.start + pq.length, MIB + 40 * GIB);
    }

    #[test]
    fn split_refusals() {
        let w = world();
        let p = plan_split(&w.l, 1, &[photos()], 40 * GIB - MIB, 4096, g(3), "", None);
        assert!(p.checks.iter().any(|c| c.id == "shrink" && c.status == Status::Fail));
        let p = plan_split(&w.l, 1, &[], 0, 4096, g(3), "", None);
        assert!(p.checks.iter().any(|c| c.id == "folders" && c.status == Status::Fail));
        let dup = [photos(), Folder { rel: "Old\\Photos".into(), tally: Tally::default() }];
        assert!(!plan_split(&w.l, 1, &dup, 0, 4096, g(3), "", None).ok());
        let nested = [photos(), Folder { rel: "Photos\\2025".into(), tally: Tally::default() }];
        assert!(!plan_split(&w.l, 1, &nested, 0, 4096, g(3), "", None).ok());
        let root = [Folder { rel: String::new(), tally: Tally::default() }];
        assert!(!plan_split(&w.l, 1, &root, 0, 4096, g(3), "", None).ok());
        let huge = [Folder { rel: "Photos".into(), tally: Tally { files: 1, bytes: 45 * GIB } }];
        assert!(plan_split(&w.l, 1, &huge, 0, 4096, g(3), "", None).checks.iter().any(|c| c.id == "size"));
        assert!(!plan_split(&w.l, 7, &[photos()], 0, 4096, g(3), "", None).ok());
        let mut esp = w.l.clone();
        esp.parts[0].ptype = guid::EFI;
        assert!(!plan_split(&esp, 1, &[photos()], 0, 4096, g(3), "", None).ok());
    }

    #[test]
    fn merge_plan_and_run() {
        let mut w = world();
        let t = Tally { files: 2, bytes: 9001 };
        let p = plan_merge(&w.l, 1, 2, "_merged_B", 30 * GIB, t, 4096);
        assert!(p.ok(), "{:?}", p.checks);
        assert_eq!(p.steps[2], Step::Resize { part: g(1), new_len: 60 * GIB });
        let mut st = Store::default();
        let mut steps = Vec::new();
        run(&mut st, &mut w, journal(&p), Crash::default(), &mut |n, s| steps.push((n, s.clone())), &mut |_, _| {}).unwrap();
        assert_eq!(steps.iter().map(|(n, _)| *n).collect::<Vec<_>>(), [1, 2, 3]);
        let ra = root_of(&g(1));
        assert_eq!(w.fs.nodes.get(&format!("{ra}\\_merged_B\\sub\\y.bin")), Some(&Node::File(vec![3u8; 9000])));
        assert_eq!(w.l.parts.len(), 1);
        assert_eq!(w.l.parts[0].length, 60 * GIB);
    }

    #[test]
    fn merge_refusals() {
        let w = world();
        let t = Tally { files: 2, bytes: 9001 };
        assert!(!plan_merge(&w.l, 2, 1, "m", 30 * GIB, t, 4096).ok(), "B before A");
        assert!(!plan_merge(&w.l, 1, 1, "m", 30 * GIB, t, 4096).ok());
        assert!(!plan_merge(&w.l, 1, 2, "m", 1000, t, 4096).ok(), "no room on A");
        let mut mid = w.l.clone();
        mid.parts[1].start += GIB;
        mid.parts.push(part(3, 40 * GIB + MIB, GIB, g(4)));
        assert!(plan_merge(&mid, 1, 2, "m", 30 * GIB, t, 4096).checks.iter().any(|c| c.id == "order" && c.status == Status::Fail));
        let mut gap = w.l.clone();
        gap.parts[1].start += GIB;
        assert!(plan_merge(&gap, 1, 2, "m", 30 * GIB, t, 4096).ok(), "free space between is fine");
    }

    #[test]
    fn delete_refuses_while_files_are_left() {
        let mut w = world();
        let j = SmJournal { kind: Kind::Merge, disk: 1, disk_guid: g(9), steps: vec![Step::Delete { part: g(2) }], done: 0 };
        let e = run(&mut Store::default(), &mut w, j, Crash::default(), &mut |_, _| {}, &mut |_, _| {}).unwrap_err();
        assert!(e.contains("refusing to delete"), "{e}");
        assert_eq!(w.l.parts.len(), 2);
    }

    /// A crash inside any host call or file operation, then a resume from the
    /// last saved journal, always ends in the same place and never loses a file.
    fn crash_everywhere(p: &Plan, base: &World, check: &dyn Fn(&World)) {
        let mut want = base.clone();
        run(&mut Store::default(), &mut want, journal(p), Crash::default(), &mut |_, _| {}, &mut |_, _| {}).unwrap();
        let mut k = 1;
        // a --preos plan moves no files itself (the reserve step defers them to
        // the queue), so it has no fs crash point to try
        let has_fs = p.steps.iter().any(|s| matches!(s, Step::Move { .. }));
        let mut finished = [false, !has_fs];
        while !(finished[0] && finished[1]) {
            for fs_crash in [false, true] {
                if finished[fs_crash as usize] {
                    continue;
                }
                let mut w = base.clone();
                if fs_crash { w.fs.budget = Some(k - 1) } else { w.crash_op = Some(k) }
                let mut st = Store::default();
                let r = run(&mut st, &mut w, journal(p), Crash::default(), &mut |_, _| {}, &mut |_, _| {});
                if r.is_ok() {
                    // k is past the last op of this kind: every crash point was tried
                    finished[fs_crash as usize] = true;
                    assert!(k > 2, "k={k} fs={fs_crash}");
                    continue;
                }
                assert_eq!(r.unwrap_err(), CRASH, "k={k} fs={fs_crash}");
                w.crash_op = None;
                w.fs.budget = None;
                let j = st.saved.clone().unwrap_or_else(|| journal(p));
                run(&mut st, &mut w, j, Crash::default(), &mut |_, _| {}, &mut |_, _| {}).unwrap_or_else(|e| panic!("k={k} fs={fs_crash}: {e}"));
                assert!(st.removed);
                assert_eq!(w.fs.nodes, want.fs.nodes, "k={k} fs={fs_crash}");
                assert_eq!(w.l.parts.len(), want.l.parts.len());
                check(&w);
            }
            k += 1;
        }
    }

    #[test]
    fn split_survives_a_crash_anywhere() {
        let w = world();
        let p = plan_split(&w.l, 1, &[photos()], 0, 4096, g(3), "P", None);
        crash_everywhere(&p, &w, &|w| assert!(w.l.find_id(&g(3)).is_some()));
    }

    #[test]
    fn merge_survives_a_crash_anywhere() {
        let w = world();
        let p = plan_merge(&w.l, 1, 2, "_merged_B", 30 * GIB, Tally { files: 2, bytes: 9001 }, 4096);
        crash_everywhere(&p, &w, &|w| assert_eq!(w.l.parts[0].length, 60 * GIB));
    }

    /// A split plan the --preos rewrite produces: resize + create on the host,
    /// the folders deferred to the reserve step's file list.
    fn preos_plan() -> (Plan, Guid) {
        let w = world();
        let q = g(3);
        let mut p = plan_split(&w.l, 1, &[photos()], 0, 4096, q, "P", Some('P'));
        assert!(p.ok(), "{:?}", p.checks);
        as_preos_plan(&mut p, g(1), w.l.find_id(&g(1)).unwrap().length, q);
        (p, q)
    }

    /// The post-reserve layout a real run reaches: P shrunk, Q made where the
    /// create step put it.
    fn after_reserve(p: &Plan, q: Guid) -> Layout {
        let (mut w, mut st) = (world(), Store::default());
        let mut j = journal(p);
        j.steps.truncate(2);
        run(&mut st, &mut w, j, Crash::default(), &mut |_, _| {}, &mut |_, _| {}).unwrap();
        let _ = q;
        w.l
    }

    #[test]
    fn reserve_step_roundtrip() {
        let s = Step::Reserve {
            from: g(1),
            from_len: 40 * GIB,
            to: g(3),
            files: vec![("Photos".into(), "Photos".into()), ("Old\\Docs".into(), "Docs".into())],
        };
        let j = SmJournal { kind: Kind::Split, disk: 1, disk_guid: g(9), steps: vec![s], done: 0 };
        assert_eq!(SmJournal::from_text(&j.to_text()).unwrap(), j);
        // an empty list, a list that miscounts, and an escaping path all refuse
        for steps in [
            vec![Step::Reserve { from: g(1), from_len: GIB, to: g(3), files: vec![] }],
            vec![Step::Reserve { from: g(1), from_len: GIB, to: g(3), files: vec![("..\\up".into(), "x".into())] }],
            vec![Step::Reserve { from: g(1), from_len: GIB, to: g(3), files: vec![("a".into(), String::new())] }],
            vec![Step::Reserve { from: g(1), from_len: GIB, to: g(3), files: vec![(String::new(), "x".into())] }],
        ] {
            let j = SmJournal { kind: Kind::Split, disk: 1, disk_guid: g(9), steps, done: 0 };
            assert!(SmJournal::from_text(&j.to_text()).is_err());
        }
        // a count that does not match its pairs
        let one = Step::Reserve { from: g(1), from_len: GIB, to: g(3), files: vec![("a".into(), "a".into())] };
        let j = SmJournal { kind: Kind::Split, disk: 1, disk_guid: g(9), steps: vec![one], done: 0 };
        let t = j.to_text().replace(":1:", ":2:");
        assert!(SmJournal::from_text(&t).is_err());
    }

    #[test]
    fn split_preos_plan_defers_the_moves() {
        let (p, q) = preos_plan();
        let [resize, create, reserve] = &p.steps[..] else { panic!("{:?}", p.steps) };
        assert!(matches!(resize, Step::Resize { part, .. } if *part == g(1)));
        assert!(matches!(create, Step::Create { part, .. } if *part == q));
        let Step::Reserve { from, from_len, to, files } = reserve else { panic!("{reserve:?}") };
        assert_eq!((*from, *to), (g(1), q));
        assert_eq!(*from_len, 40 * GIB);
        assert_eq!(files.as_slice(), &[("Photos".to_string(), "Photos".to_string())]);
    }

    #[test]
    fn reserve_must_be_last_and_at_the_pending_step() {
        let (p, _q) = preos_plan();
        let mut j = journal(&p);
        // a step behind the reserve refuses
        let mut bad = j.clone();
        bad.steps.push(Step::Delete { part: g(2) });
        assert!(validate(&bad, &world().l).is_err());
        // the queue builds only at the pending last reserve
        j.done = 0;
        assert!(preos_queue(&j, &world().l).is_err());
        j.done = 1;
        assert!(preos_queue(&j, &world().l).is_err());
        j.done = 2;
        assert!(preos_queue(&j, &world().l).is_err(), "Q is not made yet");
    }

    #[test]
    fn preos_queue_translates_and_validates() {
        let (p, q) = preos_plan();
        let l = after_reserve(&p, q);
        let mut j = journal(&p);
        j.done = 2;
        let (steps, done) = preos_queue(&j, &l).unwrap();
        assert_eq!(done, 2);
        let [shrink, create, files @ ..] = &steps[..] else { panic!("{steps:?}") };
        assert!(matches!(shrink, crate::alloc::Step::Shrink { part, from_len, .. } if *part == g(1) && *from_len == 40 * GIB));
        assert!(matches!(create, crate::alloc::Step::Create { part, .. } if *part == q));
        assert!(matches!(files, [crate::alloc::Step::Files { from, src, to, dst, .. }] if *from == g(1) && *to == q && src == "Photos" && dst == "Photos"));
        // the queue validates as a real preos journal on the live layout — the
        // shrink/create it records done are replayed against the post-run disk
        let mut queue = crate::preos::Journal::initial(1, l.disk_guid, g(8), steps.clone());
        queue.done = done;
        queue.validate(&l).unwrap_or_else(|e| panic!("{e}"));
        // a disk where the host's half never ran refuses: the done prefix's
        // pinned states are not reached
        let before = world().l;
        assert!(queue.validate(&before).is_err());
        // and a pending create is never a queue
        queue.done = 0;
        assert!(queue.validate(&l).is_err());
    }

    #[test]
    fn split_preos_run_reserves_and_stays_put() {
        let (p, q) = preos_plan();
        let mut w = world();
        let mut st = Store::default();
        run(&mut st, &mut w, journal(&p), Crash::default(), &mut |_, _| {}, &mut |_, _| {}).unwrap();
        assert!(st.removed);
        let (steps, done) = w.queued.as_ref().expect("the reserve step queued nothing");
        assert_eq!(*done, 2);
        assert_eq!(steps.len(), 3, "{steps:?}");
        // the host did its half: P shrunk, Q made; the files have not moved
        let pl = w.l.find_id(&g(1)).unwrap();
        assert!(pl.length < 40 * GIB);
        assert!(w.l.find_id(&q).is_some());
        assert!(w.fs.nodes.contains_key(&format!("{}\\Photos\\b.jpg", root_of(&g(1)))));
    }

    #[test]
    fn split_preos_survives_a_crash_anywhere() {
        let w = world();
        let (p, q) = preos_plan();
        let _ = q;
        crash_everywhere(&p, &w, &|w| {
            let (steps, done) = w.queued.as_ref().expect("reserve never ran");
            assert_eq!(*done, 2);
            assert!(matches!(steps[2], crate::alloc::Step::Files { .. }));
        });
    }

    #[test]
    fn c_folder_rules() {
        for p in [
            "Windows",
            "Windows\\System32",
            "Program Files",
            "Program Files (x86)",
            "ProgramData",
            "Recovery",
            "Users",
            "Users\\x",
            "Users\\x\\Desktop",
            "Users\\x\\Documents",
            "Users\\x\\AppData",
            "users\\X\\appdata\\local",
            "$Recycle.Bin",
            "System Volume Information",
        ] {
            assert!(c_folder_refusal(p).is_some(), "{p}");
        }
        for p in ["Data", "Photos", "Users\\x\\Videos\\Archive", "Users\\x\\mydata", "PerfLogs", "Users\\x\\AppData2"] {
            assert!(c_folder_refusal(p).is_none(), "{p}");
        }
    }

    #[test]
    fn redirected_profile_rules() {
        // D: holds a redirected profile and a redirected known folder outside it
        let profiles = vec!["C:\\Users\\carol".to_string(), "D:\\Profiles\\alice".to_string()];
        let known = vec!["D:\\Docs".to_string()];
        for f in [
            "D:\\Profiles\\alice",      // the profile root itself
            "d:\\profiles\\alice",      // case
            "D:\\Profiles",             // an ancestor of it
            "D:\\Profiles\\alice\\AppData",
            "D:\\Profiles\\alice\\Documents",
            "C:\\Users\\carol",
            "D:\\Docs",                 // the redirected known folder
            "D:\\",                     // the whole volume root
        ] {
            assert!(profile_refusal(f, &profiles, &known).is_some(), "{f}");
        }
        for f in [
            "D:\\Profiles\\alice\\Music\\Live", // below a known folder inside
            "D:\\Profiles\\bob",                // a sibling that is no profile
            "D:\\Photos",
            "D:\\Docs\\archive",                // inside the known folder is fine
            "E:\\Profiles\\alice",              // another volume
        ] {
            assert!(profile_refusal(f, &profiles, &known).is_none(), "{f}");
        }
    }

    #[test]
    fn journal_roundtrip_and_refusals() {
        let w = world();
        let p = plan_split(&w.l, 1, &[photos()], 0, 4096, g(3), "写真: a", Some('Q'));
        let mut j = journal(&p);
        j.done = 2;
        assert_eq!(SmJournal::from_text(&j.to_text()).unwrap(), j);
        let m = plan_merge(&w.l, 1, 2, "_merged_x:y", 30 * GIB, Tally::default(), 4096);
        let jm = journal(&m);
        assert_eq!(SmJournal::from_text(&jm.to_text()).unwrap(), jm);
        let text = j.to_text();
        for (from, to) in [("kind=split", "kind=alloc"), ("done=2", "done=4"), ("steps=3", "steps=2"), ("steps=3", "steps=0"), (":Q:", ":q:")] {
            assert!(SmJournal::from_text(&text.replace(from, to)).is_err(), "{from} -> {to}");
        }
        assert!(SmJournal::from_text(&text.replace("s2=", "s7=")).is_err());
        assert!(SmJournal::from_text(&text.replace("resize:", "resize:x")).is_err());
    }

    #[test]
    fn validate_checks_disk_and_parts() {
        let w = world();
        let p = plan_split(&w.l, 1, &[photos()], 0, 4096, g(3), "", None);
        let j = journal(&p);
        assert!(validate(&j, &w.l).is_ok(), "Q not created yet is fine");
        let mut other = w.l.clone();
        other.disk_guid = g(8);
        assert!(validate(&j, &other).is_err());
        let mut gone = w.l.clone();
        gone.parts.remove(0);
        assert!(validate(&j, &gone).is_err());
        // after the create step Q must exist
        let mut j2 = j.clone();
        j2.done = 2;
        assert!(validate(&j2, &w.l).is_err());
    }
}
