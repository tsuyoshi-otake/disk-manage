//! The offline NTFS shrink engine (#13 stage B-2c, design
//! docs/design/13-offline-ntfs-shrink.md section B): replays a `shrink::Plan`
//! on the raw partition of a locked, dismounted volume, in the order
//! spec/NtfsShrink.tla checks (ShrinkSafe):
//!
//! 1. hide: the partition type becomes MOVING and both boot sectors are
//!    masked, so no half-shrunk volume is ever mounted;
//! 2. move, per step: copy the extent, rebuild its record's image from the
//!    record as it is now, write the image to the journal (WAL), write the
//!    record (and its $MFTMirr copy), move the $Bitmap bits, journal `done`;
//! 3. finish: truncate $Bitmap and $BadClus:$Bad (records, through the WAL),
//!    rewrite the primary boot sector's size, copy it to the new backup
//!    sector, verify the whole volume with ntfsmap, unmask (backup first),
//!    and set the GPT length and type in one table update.
//!
//! The plan is pinned in an immutable plan file whose SHA-256 the small,
//! often-rewritten state file names. $MFT's own runs — its first run and
//! $MFTMirr — move only as the last, dedicated steps of the plan: a record
//! image is written to every spot a reader could land on before the boot
//! sector's pointer flips, and a torn record is rewritten from the WAL
//! before anything reads it.
//!
//! Win32-free: tests/shrinkrun_pbt.rs runs it against an in-memory disk with
//! power cuts injected at every write.

use crate::engine::{self, Layout, MASKS, NTFS_OEM};
use crate::guid::{self, Guid};
use crate::ntfsmap::{self, Map, Run, AT_DATA, BITMAP, MFT, MFT_MIRR};
use crate::shrink::{BootMove, Plan, Step, Trim};
use std::fmt::Write as _;

/// The raw disk the engine writes through.
pub trait Dev {
    fn sector_size(&self) -> u64;
    fn layout(&self) -> Result<Layout, String>;
    /// One GPT entry's length and type in a single table update.
    fn set_part(&self, id: &Guid, length: u64, ptype: Guid) -> Result<(), String>;
    /// Whole sectors only.
    fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<(), String>;
    /// Whole sectors only.
    fn write_at(&self, off: u64, buf: &[u8]) -> Result<(), String>;
    /// Every write so far durable.
    fn flush(&self) -> Result<(), String>;
}

/// Where the plan and the state live: never the disk being shrunk.
pub trait Store {
    /// Written once, before the first state.
    fn save_plan(&mut self, text: &str) -> Result<(), String>;
    /// Durable when it returns (fsync + write-through rename).
    fn save(&mut self, st: &State) -> Result<(), String>;
    fn remove(&mut self) -> Result<(), String>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Hide,
    Move,
    Finish,
}

impl Phase {
    pub fn as_str(self) -> &'static str {
        match self {
            Phase::Hide => "hide",
            Phase::Move => "move",
            Phase::Finish => "finish",
        }
    }
}

/// Finishing sub-steps, in order; each is idempotent.
pub mod fin {
    pub const BITMAP: u8 = 0;
    pub const BAD: u8 = 1;
    pub const PRIMARY: u8 = 2;
    pub const BACKUP: u8 = 3;
    pub const VERIFY: u8 = 4;
    pub const UNMASK: u8 = 5;
    pub const GPT: u8 = 6;
}

/// A record image on its way to the disk: rewritten first on a resume.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wal {
    pub rec: u64,
    /// the protected (fixup-applied) record as it is written
    pub image: Vec<u8>,
}

/// The state file: where a run is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct State {
    pub disk_guid: Guid,
    pub part_id: Guid,
    pub orig_type: Guid,
    pub start: u64,
    pub old_length: u64,
    pub new_length: u64,
    /// SHA-256 of the plan file's text
    pub plan_sha: String,
    pub phase: Phase,
    /// steps whose `done` is journaled
    pub done: usize,
    /// the finishing sub-step to run next
    pub fin: u8,
    pub wal: Option<Wal>,
}

/// The plan file: everything a resume needs that the half-shrunk disk can no
/// longer be asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Job {
    pub sector: u64,
    pub cluster: u64,
    pub rec_size: u64,
    pub new_clusters: u64,
    pub tail: u64,
    /// $MFT's data runs at plan time; steps and the pointer move may
    /// relocate them, so `mft_runs_at(done)` tracks where records live
    pub mft: Vec<Run>,
    /// $MFTMirr's data runs, and how many records it copies
    pub mirr: Vec<Run>,
    pub mirr_records: u64,
    /// $Bitmap's data runs at plan time (a step may move them) and sizes
    pub bitmap: Vec<Run>,
    pub bitmap_sizes: (u64, u64, u64),
    pub steps: Vec<Step>,
    /// $MFTMirr's whole-run move, journaled after `steps`
    pub mirr_move: Option<BootMove>,
    /// $MFT's first run's move, journaled last
    pub mft_move: Option<BootMove>,
    pub bad: Option<Trim>,
    /// clusters the shrunk volume must keep free (Windows' reserved
    /// storage): a Hide-phase replan holds the new map to it again
    pub keep: u64,
}

pub const SIMULATED_CRASH: &str = engine::SIMULATED_CRASH;

const COPY_CHUNK: u64 = 1 << 20;

impl Job {
    /// The plan file for `plan` on `map`. Err when v1 cannot replay it.
    pub fn new(map: &Map, plan: &Plan) -> Result<Job, String> {
        let g = &map.geom;
        // a record smaller than a sector (1 KiB on 4Kn) shares it with
        // others: record writes are a read-modify-write of the sector
        if g.sector > g.cluster || !(g.rec_size.is_multiple_of(g.sector) || g.sector.is_multiple_of(g.rec_size)) || !g.cluster.is_multiple_of(g.sector) {
            return Err(format!("sector {}, cluster {}, record {}: unsupported geometry", g.sector, g.cluster, g.rec_size));
        }
        if map.mft_runs.iter().any(|r| r.lcn.is_none()) {
            return Err("$MFT's runs have a hole".into());
        }
        let one = |base: u64, what: &str| -> Result<&ntfsmap::Segment, String> {
            match ntfsmap::attr_segments(map, base, AT_DATA, &[]).as_slice() {
                [s] if s.lowest_vcn == 0 => Ok(s),
                _ => Err(format!("{what}'s $DATA is not one segment; v1 needs it to be")),
            }
        };
        let mirr = one(MFT_MIRR, "$MFTMirr")?;
        let bm = one(BITMAP, "$Bitmap")?;
        let mirr_records = mirr.sizes.1 / g.rec_size;
        if mirr_records == 0 || mirr.runs.iter().any(|r| r.lcn.is_none()) {
            return Err("$MFTMirr holds no record".into());
        }
        if plan.mirr_move.is_some() && mirr.runs.len() != 1 {
            return Err("the plan moves a multi-run $MFTMirr".into());
        }
        // a boot-sector pointer reads its target contiguously: the mirror's
        // whole stream (the recovery path has no runlist), record 0 of $MFT
        if let Some(m) = &plan.mirr_move
            && m.dst.len() != 1
        {
            return Err("the plan splits $MFTMirr's new home; the recovery pointer reads it as one run".into());
        }
        if let Some(m) = &plan.mft_move {
            let head = g.rec_size.div_ceil(g.cluster);
            if m.dst.first().is_none_or(|&(_, n)| n < head) {
                return Err("the plan splits $MFT's record 0 across free ranges; the boot sector's MFT LCN reads it whole".into());
            }
        }
        Ok(Job {
            sector: g.sector,
            cluster: g.cluster,
            rec_size: g.rec_size,
            new_clusters: plan.new_clusters,
            tail: plan.tail,
            mft: map.mft_runs.clone(),
            mirr: mirr.runs.clone(),
            mirr_records,
            bitmap: bm.runs.clone(),
            bitmap_sizes: bm.sizes,
            steps: plan.steps.clone(),
            mirr_move: plan.mirr_move.clone(),
            mft_move: plan.mft_move.clone(),
            bad: plan.bad_trim.clone(),
            keep: 0,
        })
    }

    /// The moves' share of the journal's `done` counter: mirror, then $MFT.
    pub fn total(&self) -> usize {
        self.steps.len() + self.mirr_move.is_some() as usize + self.mft_move.is_some() as usize
    }

    /// $MFT's $DATA runs once `done` steps have run: every done step on it
    /// splices its new runlist in, and the pointer move's is last.
    fn mft_runs_at(&self, done: usize) -> Vec<Run> {
        if let Some(m) = self.mft_move.as_ref().filter(|_| done >= self.total()) {
            return m.new_runs.clone();
        }
        let mut runs = self.mft.clone();
        for s in self.steps[..done.min(self.steps.len())].iter().filter(|s| s.base == MFT && s.ty == AT_DATA && s.name.is_empty()) {
            let span: u64 = s.new_runs.iter().map(|r| r.len).sum();
            runs.retain(|r| r.vcn + r.len <= s.lowest_vcn || r.vcn >= s.lowest_vcn + span);
            let at = runs.iter().position(|r| r.vcn >= s.lowest_vcn + span).unwrap_or(runs.len());
            runs.splice(at..at, s.new_runs.iter().copied());
        }
        runs
    }

    /// $MFTMirr's runs once `done` steps have run.
    fn mirr_runs_at(&self, done: usize) -> &[Run] {
        match &self.mirr_move {
            Some(m) if done > self.steps.len() => &m.new_runs,
            _ => &self.mirr,
        }
    }

    pub fn new_length(&self) -> u64 {
        self.new_clusters * self.cluster
    }

    /// $Bitmap's runs once `done` steps have run (the pointer moves do not
    /// touch it, so `done` may run past `steps`).
    fn bitmap_runs(&self, done: usize) -> &[Run] {
        self.steps[..done.min(self.steps.len())].iter().rev().find(|s| s.base == BITMAP && s.ty == AT_DATA && s.name.is_empty()).map_or(&self.bitmap, |s| &s.new_runs)
    }

    pub fn to_text(&self) -> String {
        let mut s = String::new();
        let _ = writeln!(s, "kind=ntfs-shrink-plan");
        let _ = writeln!(s, "sector={}", self.sector);
        let _ = writeln!(s, "cluster={}", self.cluster);
        let _ = writeln!(s, "rec_size={}", self.rec_size);
        let _ = writeln!(s, "new_clusters={}", self.new_clusters);
        let _ = writeln!(s, "tail={}", self.tail);
        let _ = writeln!(s, "mft={}", runs_text(&self.mft));
        let _ = writeln!(s, "mirr={}", runs_text(&self.mirr));
        let _ = writeln!(s, "mirr_records={}", self.mirr_records);
        let _ = writeln!(s, "bitmap={}", runs_text(&self.bitmap));
        let (a, b, c) = self.bitmap_sizes;
        let _ = writeln!(s, "bitmap_sizes={a},{b},{c}");
        let _ = writeln!(s, "keep={}", self.keep);
        for (k, m) in [("mirrmove", &self.mirr_move), ("mftmove", &self.mft_move)] {
            if let Some(m) = m {
                let dst: Vec<String> = m.dst.iter().map(|(d, n)| format!("{d}+{n}")).collect();
                let _ = writeln!(s, "{k}={};{}", dst.join(","), runs_text(&m.new_runs));
            }
        }
        for st in &self.steps {
            let dst: Vec<String> = st.dst.iter().map(|(d, n)| format!("{d}+{n}")).collect();
            let _ = writeln!(
                s,
                "step={};{};{};{};{};{};{};{};{};{}",
                st.rec,
                st.base,
                st.ty,
                hex(&name_bytes(&st.name)),
                st.lowest_vcn,
                st.vcn,
                st.lcn,
                st.len,
                dst.join(","),
                runs_text(&st.new_runs)
            );
        }
        if let Some(t) = &self.bad {
            let (a, b, c) = t.sizes;
            let _ = writeln!(s, "bad={};{};{};{};{};{a},{b},{c};{}", t.rec, t.ty, hex(&name_bytes(&t.name)), t.lowest_vcn, t.end_vcn, runs_text(&t.new_runs));
        }
        s
    }

    /// Parse a plan file; anything malformed is refused, never repaired.
    pub fn from_text(text: &str) -> Result<Job, String> {
        let get = |k: &str| -> Result<&str, String> { text.lines().find_map(|l| l.strip_prefix(k).and_then(|r| r.strip_prefix('='))).ok_or(format!("plan file missing {k}")) };
        let num = |k: &str| -> Result<u64, String> { get(k)?.parse().map_err(|_| format!("plan file: bad {k}")) };
        if get("kind")? != "ntfs-shrink-plan" {
            return Err("not an ntfs-shrink plan file".into());
        }
        let sizes = |v: &str| -> Result<(u64, u64, u64), String> {
            let p: Vec<u64> = v.split(',').map(|x| x.parse::<u64>()).collect::<Result<_, _>>().map_err(|_| format!("plan file: bad sizes {v}"))?;
            match p.as_slice() {
                &[a, b, c] => Ok((a, b, c)),
                _ => Err(format!("plan file: bad sizes {v}")),
            }
        };
        let mut steps = Vec::new();
        let mut bad = None;
        let mut moves: Vec<(String, BootMove)> = Vec::new();
        let dst_runs = |v: &str| -> Result<BootMove, String> {
            let (d, r) = v.split_once(';').ok_or(format!("plan file: bad move {v}"))?;
            let mut dst = Vec::new();
            for p in d.split(',').filter(|x| !x.is_empty()) {
                let (a, b) = p.split_once('+').ok_or(format!("plan file: bad move {v}"))?;
                dst.push((a.parse().map_err(|_| format!("plan file: bad move {v}"))?, b.parse().map_err(|_| format!("plan file: bad move {v}"))?));
            }
            Ok(BootMove { dst, new_runs: parse_runs(r)? })
        };
        for l in text.lines() {
            if let Some(v) = l.strip_prefix("step=") {
                let f: Vec<&str> = v.split(';').collect();
                if f.len() != 10 {
                    return Err(format!("plan file: bad step {v}"));
                }
                let n = |i: usize| f[i].parse::<u64>().map_err(|_| format!("plan file: bad step {v}"));
                let mut dst = Vec::new();
                for d in f[8].split(',').filter(|x| !x.is_empty()) {
                    let (a, b) = d.split_once('+').ok_or(format!("plan file: bad step {v}"))?;
                    dst.push((a.parse().map_err(|_| format!("plan file: bad step {v}"))?, b.parse().map_err(|_| format!("plan file: bad step {v}"))?));
                }
                steps.push(Step {
                    rec: n(0)?,
                    base: n(1)?,
                    ty: u32::try_from(n(2)?).map_err(|_| format!("plan file: bad step {v}"))?,
                    name: name_of(&unhex(f[3])?)?,
                    lowest_vcn: n(4)?,
                    vcn: n(5)?,
                    lcn: n(6)?,
                    len: n(7)?,
                    dst,
                    new_runs: parse_runs(f[9])?,
                });
            } else if let Some(v) = l.strip_prefix("mirrmove=").or_else(|| l.strip_prefix("mftmove=")) {
                moves.push((l.split('=').next().unwrap().to_string(), dst_runs(v)?));
            } else if let Some(v) = l.strip_prefix("bad=") {
                let f: Vec<&str> = v.split(';').collect();
                if f.len() != 7 {
                    return Err(format!("plan file: bad trim {v}"));
                }
                let n = |i: usize| f[i].parse::<u64>().map_err(|_| format!("plan file: bad trim {v}"));
                bad = Some(Trim {
                    rec: n(0)?,
                    ty: u32::try_from(n(1)?).map_err(|_| format!("plan file: bad trim {v}"))?,
                    name: name_of(&unhex(f[2])?)?,
                    lowest_vcn: n(3)?,
                    end_vcn: n(4)?,
                    sizes: sizes(f[5])?,
                    new_runs: parse_runs(f[6])?,
                });
            }
        }
        let j = Job {
            sector: num("sector")?,
            cluster: num("cluster")?,
            rec_size: num("rec_size")?,
            new_clusters: num("new_clusters")?,
            tail: num("tail")?,
            mft: parse_runs(get("mft")?)?,
            mirr: parse_runs(get("mirr")?)?,
            mirr_records: num("mirr_records")?,
            bitmap: parse_runs(get("bitmap")?)?,
            bitmap_sizes: sizes(get("bitmap_sizes")?)?,
            steps,
            mirr_move: moves.iter().find(|(k, _)| k == "mirrmove").map(|(_, m)| m.clone()),
            mft_move: moves.iter().find(|(k, _)| k == "mftmove").map(|(_, m)| m.clone()),
            bad,
            // a plan written before keep= existed (an in-flight shrink across an
            // upgrade) kept nothing: it must stay resumable
            keep: if get("keep").is_ok() { num("keep")? } else { 0 },
        };
        let sane_geom = j.sector >= 512
            && j.sector.is_power_of_two()
            && j.cluster.is_multiple_of(j.sector)
            && j.rec_size >= 512
            && j.rec_size.is_power_of_two()
            && (j.rec_size.is_multiple_of(j.sector) || j.sector.is_multiple_of(j.rec_size))
            && j.new_clusters >= 2
            && j.tail == j.new_clusters - 1;
        let sane_steps = j.steps.iter().all(|s| {
            s.len > 0 && s.dst.iter().map(|d| d.1).sum::<u64>() == s.len && s.dst.iter().all(|&(d, n)| n > 0 && d + n <= j.tail) && s.lcn + s.len > j.tail && !s.new_runs.is_empty()
        });
        // a pointer move: its destinations cover the source run below
        // `tail`, its new runlist is a hole-free tiling whose first run
        // starts where the first destination landed, and that first range
        // holds the `head` clusters the pointer reads contiguously
        let sane_move = |m: &Option<BootMove>, dst_span: u64, runs_span: u64, head: u64| -> bool {
            match m {
                None => true,
                Some(m) => {
                    let tiling = !m.new_runs.is_empty()
                        && m.new_runs[0].vcn == 0
                        && m.new_runs.windows(2).all(|w| w[0].vcn + w[0].len == w[1].vcn)
                        && m.new_runs.iter().all(|r| r.lcn.is_some())
                        && m.new_runs.iter().map(|r| r.len).sum::<u64>() == runs_span;
                    !m.dst.is_empty()
                        && m.dst[0].1 >= head.min(dst_span)
                        && m.dst.iter().all(|&(d, n)| n > 0 && d + n <= j.tail)
                        && m.dst.iter().map(|d| d.1).sum::<u64>() == dst_span
                        && m.new_runs[0].lcn == Some(m.dst[0].0)
                        && tiling
                }
            }
        };
        let mirr_span = j.mirr.iter().map(|r| r.len).sum::<u64>();
        let mft_span = j.mft.iter().map(|r| r.len).sum::<u64>();
        let no_holes = j.mft.iter().chain(&j.mirr).all(|r| r.lcn.is_some());
        if !sane_geom
            || !sane_steps
            || j.mft.is_empty()
            || j.mirr.is_empty()
            || j.mirr_records == 0
            || !no_holes
            || moves.len() != j.mirr_move.is_some() as usize + j.mft_move.is_some() as usize
            || !sane_move(&j.mirr_move, mirr_span, mirr_span, mirr_span)
            || !sane_move(&j.mft_move, j.mft.first().map_or(0, |r| r.len), mft_span, j.rec_size.div_ceil(j.cluster))
        {
            return Err("plan file values out of range".into());
        }
        Ok(j)
    }
}

impl State {
    pub fn to_text(&self) -> String {
        let mut s = String::new();
        let _ = writeln!(s, "kind=ntfs-shrink");
        let _ = writeln!(s, "disk_guid={}", self.disk_guid);
        let _ = writeln!(s, "part_id={}", self.part_id);
        let _ = writeln!(s, "orig_type={}", self.orig_type);
        let _ = writeln!(s, "start={}", self.start);
        let _ = writeln!(s, "old_length={}", self.old_length);
        let _ = writeln!(s, "new_length={}", self.new_length);
        let _ = writeln!(s, "plan_sha={}", self.plan_sha);
        let _ = writeln!(s, "phase={}", self.phase.as_str());
        let _ = writeln!(s, "done={}", self.done);
        let _ = writeln!(s, "fin={}", self.fin);
        if let Some(w) = &self.wal {
            let _ = writeln!(s, "wal={};{};{}", w.rec, hex(&crate::preos::sha256(&w.image)), hex(&w.image));
        }
        s
    }

    pub fn from_text(text: &str) -> Result<State, String> {
        let get = |k: &str| -> Result<&str, String> { text.lines().find_map(|l| l.strip_prefix(k).and_then(|r| r.strip_prefix('='))).ok_or(format!("journal missing {k}")) };
        let num = |k: &str| -> Result<u64, String> { get(k)?.parse().map_err(|_| format!("journal: bad {k}")) };
        let guid = |k: &str| -> Result<Guid, String> { Guid::parse(get(k)?).ok_or(format!("journal: bad {k}")) };
        if get("kind")? != "ntfs-shrink" {
            return Err("not an ntfs-shrink journal".into());
        }
        let phase = match get("phase")? {
            "hide" => Phase::Hide,
            "move" => Phase::Move,
            "finish" => Phase::Finish,
            p => return Err(format!("unknown journal phase {p}")),
        };
        // the image carries its own hash: a torn journal line must not be
        // written over a record
        let wal = match get("wal").ok() {
            None => None,
            Some(v) => {
                let f: Vec<&str> = v.split(';').collect();
                let [rec, sha, img] = f.as_slice() else {
                    return Err("journal: bad wal".into());
                };
                let image = unhex(img)?;
                if hex(&crate::preos::sha256(&image)) != *sha || image.is_empty() {
                    return Err("journal: the WAL image does not match its hash".into());
                }
                Some(Wal { rec: rec.parse().map_err(|_| "journal: bad wal")?, image })
            }
        };
        let st = State {
            disk_guid: guid("disk_guid")?,
            part_id: guid("part_id")?,
            orig_type: guid("orig_type")?,
            start: num("start")?,
            old_length: num("old_length")?,
            new_length: num("new_length")?,
            plan_sha: get("plan_sha")?.to_string(),
            phase,
            done: num("done")? as usize,
            fin: u8::try_from(num("fin")?).map_err(|_| "journal: bad fin")?,
            wal,
        };
        if st.new_length == 0 || st.new_length >= st.old_length || st.fin > fin::GPT || (st.phase == Phase::Hide && (st.done > 0 || st.wal.is_some())) {
            return Err("journal values out of range".into());
        }
        Ok(st)
    }
}

pub fn plan_sha(plan_text: &str) -> String {
    hex(&crate::preos::sha256(plan_text.as_bytes()))
}

/// The first state for `job` on the partition `part` of the disk `l`, after
/// both files are saved.
pub fn begin<S: Store>(store: &mut S, l: &Layout, part_id: &Guid, job: &Job) -> Result<State, String> {
    let p = l.find_id(part_id).ok_or("the partition is not on the disk")?;
    if p.ptype == guid::MOVING {
        return Err("the partition is already MOVING (an unfinished operation?)".into());
    }
    if job.new_length() >= p.length {
        return Err(format!("the new length {} is not below the partition's {}", job.new_length(), p.length));
    }
    let text = job.to_text();
    store.save_plan(&text)?;
    let st = State {
        disk_guid: l.disk_guid,
        part_id: *part_id,
        orig_type: p.ptype,
        start: p.start,
        old_length: p.length,
        new_length: job.new_length(),
        plan_sha: plan_sha(&text),
        phase: Phase::Hide,
        done: 0,
        fin: fin::BITMAP,
        wal: None,
    };
    store.save(&st)?;
    Ok(st)
}

/// Run (or resume) the shrink to the end. `crash_after` stops with
/// SIMULATED_CRASH after that many steps (the CLI's crash test);
/// `progress(done, total)` follows the steps.
pub fn run<D: Dev, S: Store>(d: &D, store: &mut S, job: &Job, plan_text: &str, mut st: State, crash_after: Option<u64>, progress: &mut dyn FnMut(usize, usize)) -> Result<(), String> {
    if plan_sha(plan_text) != st.plan_sha {
        return Err("the plan file does not match the journal's hash".into());
    }
    if d.sector_size() != job.sector {
        return Err(format!("the disk has {}-byte sectors, the plan {}", d.sector_size(), job.sector));
    }
    if st.done > job.total() {
        return Err("journal's done is past the plan's steps".into());
    }
    let l = d.layout()?;
    if l.disk_guid != st.disk_guid {
        return Err(format!("journal belongs to a different disk ({}), refusing", l.disk_guid));
    }
    let p = l.find_id(&st.part_id).ok_or(format!("partition {} is not on this disk", st.part_id))?;
    if p.start != st.start {
        return Err(format!("the partition starts at {}, the journal says {}", p.start, st.start));
    }
    // the GPT update is the last write: past it only the journal is left
    if st.phase == Phase::Finish && p.length == st.new_length && p.ptype == st.orig_type {
        return store.remove();
    }
    if p.length != st.old_length {
        return Err(format!("the partition is {} bytes long, the journal says {}", p.length, st.old_length));
    }
    let typed_ok = match st.phase {
        Phase::Hide => p.ptype == st.orig_type || p.ptype == guid::MOVING,
        _ => p.ptype == guid::MOVING,
    };
    if !typed_ok {
        return Err(format!("the partition's type {} does not fit the journal's phase", p.ptype));
    }
    let ss = job.sector;

    if st.phase == Phase::Hide {
        if p.ptype != guid::MOVING {
            d.set_part(&st.part_id, st.old_length, guid::MOVING)?;
        }
        // the type alone does not stop Windows mounting an NTFS boot sector
        for at in [st.start, st.start + st.old_length - ss] {
            mask(d, at, ss)?;
        }
        d.flush()?;
        st.phase = Phase::Move;
        store.save(&st)?;
    }

    if let Some(w) = st.wal.clone() {
        put_record(d, job, &st, w.rec, &w.image)?;
        d.flush()?;
    }

    if st.phase == Phase::Move {
        let total = job.total();
        let mut n = 0u64;
        while st.done < total {
            if st.done < job.steps.len() {
                step(d, store, job, &mut st)?;
            } else if let Some(m) = job.mirr_move.clone().filter(|_| st.done == job.steps.len()) {
                boot_move(d, store, job, &mut st, &PointerMove { m: &m, rec: MFT_MIRR, src: job.mirr[0].lcn.unwrap(), boot_off: 0x38 })?;
            } else {
                let m = job.mft_move.clone().ok_or("journal's done does not fit the plan's moves")?;
                boot_move(d, store, job, &mut st, &PointerMove { m: &m, rec: MFT, src: job.mft[0].lcn.unwrap(), boot_off: 0x30 })?;
            }
            progress(st.done, total);
            n += 1;
            if crash_after == Some(n) {
                return Err(SIMULATED_CRASH.into());
            }
        }
        st.phase = Phase::Finish;
        st.fin = fin::BITMAP;
        st.wal = None;
        store.save(&st)?;
    }

    // a primary unmasked already: the volume may be mounted — write nothing
    // into it, only the GPT is left
    let mut b0 = vec![0u8; ss as usize];
    d.read_at(st.start, &mut b0)?;
    if &b0[3..11] == NTFS_OEM {
        st.fin = fin::GPT;
    }
    while st.fin < fin::GPT {
        match st.fin {
            fin::BITMAP => {
                let size = job.tail.div_ceil(8).next_multiple_of(8);
                let runs = job.bitmap_runs(job.steps.len()).to_vec();
                let alloc = job.bitmap_sizes.0;
                write_record(d, store, job, &mut st, BITMAP, |r| splice(r, AT_DATA, &[], 0, &runs, Some((alloc, size, size))))?;
                // Windows' format marks every bit past the last cluster in
                // use, up to the stream's end (seen on 4K/8K/64K volumes)
                set_bits(d, job, st.start, &runs, job.tail, size * 8 - job.tail, true)?;
                d.flush()?;
            }
            fin::BAD => {
                if let Some(t) = &job.bad {
                    write_record(d, store, job, &mut st, t.rec, |r| splice(r, t.ty, &t.name, t.lowest_vcn, &t.new_runs, Some(t.sizes)))?;
                }
            }
            fin::PRIMARY => {
                d.read_at(st.start, &mut b0)?;
                b0[0x28..0x30].copy_from_slice(&(st.new_length / ss - 1).to_le_bytes());
                d.write_at(st.start, &b0)?;
                d.flush()?;
            }
            fin::BACKUP => {
                // a copy of the primary as it is now: its new size (written
                // after every extent moved — the sector may have held data)
                d.read_at(st.start, &mut b0)?;
                d.write_at(st.start + st.new_length - ss, &b0)?;
                d.flush()?;
            }
            fin::VERIFY => verify(d, job, &st)?,
            fin::UNMASK => {
                for at in [st.start + st.new_length - ss, st.start] {
                    d.read_at(at, &mut b0)?;
                    engine::unmask(&mut b0);
                    d.write_at(at, &b0)?;
                    d.flush()?;
                }
            }
            _ => unreachable!(),
        }
        st.fin += 1;
        st.wal = None;
        store.save(&st)?;
    }
    d.set_part(&st.part_id, st.new_length, st.orig_type)?;
    d.flush()?;
    store.remove()
}

/// One step, in the spec's order.
fn step<D: Dev, S: Store>(d: &D, store: &mut S, job: &Job, st: &mut State) -> Result<(), String> {
    let s = &job.steps[st.done];
    let cs = job.cluster;
    // 1. the data: the destination is free and disjoint from every source,
    // so copying it again after a crash is harmless
    let mut off = 0u64;
    let mut buf = vec![0u8; COPY_CHUNK.max(cs) as usize];
    for &(dst, n) in &s.dst {
        let (mut from, mut to, mut left) = ((s.lcn + off) * cs, dst * cs, n * cs);
        while left > 0 {
            let k = left.min(buf.len() as u64);
            let b = &mut buf[..k as usize];
            d.read_at(st.start + from, b)?;
            d.write_at(st.start + to, b)?;
            (from, to, left) = (from + k, to + k, left - k);
        }
        off += n;
    }
    d.flush()?;
    // 2-4. the record, rebuilt from what it holds now (the segment's whole
    // runlist after this step), through the WAL
    write_record(d, store, job, st, s.rec, |r| splice(r, s.ty, &s.name, s.lowest_vcn, &s.new_runs, None))?;
    // 5. $Bitmap, through its runs as this step leaves them
    let runs = job.bitmap_runs(st.done + 1).to_vec();
    for &(dst, n) in &s.dst {
        set_bits(d, job, st.start, &runs, dst, n, true)?;
    }
    set_bits(d, job, st.start, &runs, s.lcn, s.len, false)?;
    d.flush()?;
    // 6. done
    st.done += 1;
    st.wal = None;
    store.save(st)
}

/// One pointer move's work items: the plan's move plus the record whose
/// runlist it writes and the boot-sector field the run's new home takes.
struct PointerMove<'a> {
    m: &'a BootMove,
    rec: u64,
    src: u64,
    boot_off: usize,
}

/// A pointer move, in the step's order plus the boot-sector write: copy the
/// whole run, rebuild its record at every place it can be read from, mark
/// the destination in $Bitmap, flip the boot sector's pointer, free the
/// source — then journal done. Reading `rec` mid-move still reaches the
/// newest image: it went to the old spot, the new spot and the mirror's.
fn boot_move<D: Dev, S: Store>(d: &D, store: &mut S, job: &Job, st: &mut State, pm: &PointerMove) -> Result<(), String> {
    let PointerMove { m, rec, src, boot_off } = *pm;
    let cs = job.cluster;
    let mut off = 0u64;
    let mut buf = vec![0u8; COPY_CHUNK.max(cs) as usize];
    for &(dst, n) in &m.dst {
        let (mut from, mut to, mut left) = ((src + off) * cs, dst * cs, n * cs);
        while left > 0 {
            let k = left.min(buf.len() as u64);
            let b = &mut buf[..k as usize];
            d.read_at(st.start + from, b)?;
            d.write_at(st.start + to, b)?;
            (from, to, left) = (from + k, to + k, left - k);
        }
        off += n;
    }
    d.flush()?;
    write_record(d, store, job, st, rec, |r| splice(r, AT_DATA, &[], 0, &m.new_runs, None))?;
    let runs = job.bitmap_runs(st.done).to_vec();
    for &(dst, n) in &m.dst {
        set_bits(d, job, st.start, &runs, dst, n, true)?;
    }
    d.flush()?;
    // the flip: the primary stays masked until the finish phase, so a torn
    // write here is replayed, never mounted
    let mut b = vec![0u8; job.sector as usize];
    d.read_at(st.start, &mut b)?;
    b[boot_off..boot_off + 8].copy_from_slice(&m.new_runs[0].lcn.unwrap().to_le_bytes());
    d.write_at(st.start, &b)?;
    set_bits(d, job, st.start, &runs, src, off, false)?;
    d.flush()?;
    st.done += 1;
    st.wal = None;
    store.save(st)
}

/// Rebuild record `rec` from its current contents with `edit`, journal the
/// image, then write it (and its mirror copy).
fn write_record<D: Dev, S: Store>(d: &D, store: &mut S, job: &Job, st: &mut State, rec: u64, edit: impl FnOnce(&mut Vec<u8>) -> Result<(), String>) -> Result<(), String> {
    let mut r = get_record(d, job, st, rec)?;
    if !ntfsmap::fixup(&mut r, b"FILE").map_err(|e| format!("record {rec}: {e}"))? {
        return Err(format!("record {rec} is not a FILE record"));
    }
    edit(&mut r).map_err(|e| format!("record {rec}: {e}"))?;
    protect(&mut r).map_err(|e| format!("record {rec}: {e}"))?;
    st.wal = Some(Wal { rec, image: r.clone() });
    store.save(st)?;
    put_record(d, job, st, rec, &r)?;
    d.flush()
}

/// The volume byte ranges record `rec` occupies, through `runs`.
fn record_pieces(runs: &[Run], cs: u64, rs: u64, rec: u64) -> Result<Vec<(u64, u64)>, String> {
    let mut out = Vec::new();
    let (mut at, end) = (rec * rs, (rec + 1) * rs);
    while at < end {
        let vcn = at / cs;
        let r = runs.iter().find(|r| r.vcn <= vcn && vcn < r.vcn + r.len).ok_or(format!("record {rec} lies past the runs"))?;
        let lcn = r.lcn.ok_or(format!("record {rec} lies in a hole"))?;
        let stop = ((r.vcn + r.len) * cs).min(end);
        out.push((lcn * cs + (at - r.vcn * cs), stop - at));
        at = stop;
    }
    Ok(out)
}

/// The sectors covering [off, off + len): (first byte, byte count).
fn span(off: u64, len: u64, ss: u64) -> (u64, u64) {
    let lo = off / ss * ss;
    (lo, (off + len).next_multiple_of(ss) - lo)
}

/// Bytes at any offset, read through their covering sectors.
fn read_bytes<D: Dev>(d: &D, ss: u64, off: u64, buf: &mut [u8]) -> Result<(), String> {
    let (lo, n) = span(off, buf.len() as u64, ss);
    if (lo, n) == (off, buf.len() as u64) {
        return d.read_at(off, buf);
    }
    let mut b = vec![0u8; n as usize];
    d.read_at(lo, &mut b)?;
    let s = (off - lo) as usize;
    buf.copy_from_slice(&b[s..s + buf.len()]);
    Ok(())
}

/// Bytes at any offset, written as a read-modify-write of their covering
/// sectors: a 1 KiB record on a 4 KiB sector shares it with three others,
/// which go back unchanged (the volume is locked; a sector lands whole).
fn write_bytes<D: Dev>(d: &D, ss: u64, off: u64, data: &[u8]) -> Result<(), String> {
    let (lo, n) = span(off, data.len() as u64, ss);
    if (lo, n) == (off, data.len() as u64) {
        return d.write_at(off, data);
    }
    let mut b = vec![0u8; n as usize];
    d.read_at(lo, &mut b)?;
    let s = (off - lo) as usize;
    b[s..s + data.len()].copy_from_slice(data);
    d.write_at(lo, &b)
}

/// Record `rec`'s image, read where `done` steps leave it.
fn get_record<D: Dev>(d: &D, job: &Job, st: &State, rec: u64) -> Result<Vec<u8>, String> {
    let runs = job.mft_runs_at(st.done);
    let mut r = vec![0u8; job.rec_size as usize];
    let mut o = 0usize;
    for (at, n) in record_pieces(&runs, job.cluster, job.rec_size, rec)? {
        read_bytes(d, job.sector, st.start + at, &mut r[o..o + n as usize])?;
        o += n as usize;
    }
    Ok(r)
}

/// Write `rec`'s image at every place it can be read from: where the plan
/// found it, where `done` steps leave it, and — while a pointer move is
/// queued or half done — its destination, plus the mirror's copies. A torn
/// write replays the WAL to all of them, so whichever spot a reader lands
/// on, it finds one consistent image.
fn put_record<D: Dev>(d: &D, job: &Job, st: &State, rec: u64, image: &[u8]) -> Result<(), String> {
    if image.len() as u64 != job.rec_size {
        return Err(format!("record {rec}'s image is {} bytes, records are {}", image.len(), job.rec_size));
    }
    let mut runlists = vec![job.mft_runs_at(st.done), job.mft.clone()];
    if let Some(m) = &job.mft_move {
        runlists.push(m.new_runs.clone());
    }
    if rec < job.mirr_records {
        runlists.push(job.mirr_runs_at(st.done).to_vec());
        runlists.push(job.mirr.clone());
        if let Some(m) = &job.mirr_move {
            runlists.push(m.new_runs.clone());
        }
    }
    for runs in runlists {
        let mut o = 0usize;
        for (at, n) in record_pieces(&runs, job.cluster, job.rec_size, rec)? {
            write_bytes(d, job.sector, st.start + at, &image[o..o + n as usize])?;
            o += n as usize;
        }
    }
    Ok(())
}

/// Set (or clear) the $Bitmap bits of clusters [from, from + n): a
/// read-modify-write of each sector of the stream they fall in.
fn set_bits<D: Dev>(d: &D, job: &Job, start: u64, runs: &[Run], from: u64, n: u64, val: bool) -> Result<(), String> {
    let ss = job.sector;
    let per = ss * 8; // clusters a sector of the bitmap covers
    let mut buf = vec![0u8; ss as usize];
    let mut c = from;
    while c < from + n {
        let sector = c / per;
        let stop = ((sector + 1) * per).min(from + n);
        let byte = sector * ss;
        let vcn = byte / job.cluster;
        let r = runs.iter().find(|r| r.vcn <= vcn && vcn < r.vcn + r.len).ok_or(format!("$Bitmap does not map cluster {c}'s bit"))?;
        let lcn = r.lcn.ok_or("$Bitmap has a hole")?;
        let at = start + lcn * job.cluster + (byte - r.vcn * job.cluster);
        d.read_at(at, &mut buf)?;
        for k in c..stop {
            let i = (k - sector * per) as usize;
            let m = 1u8 << (i % 8);
            buf[i / 8] = if val { buf[i / 8] | m } else { buf[i / 8] & !m };
        }
        d.write_at(at, &buf)?;
        c = stop;
    }
    Ok(())
}

/// Mask the NTFS (or BitLocker) boot sector at `at`; idempotent.
fn mask<D: Dev>(d: &D, at: u64, ss: u64) -> Result<(), String> {
    let mut b = vec![0u8; ss as usize];
    d.read_at(at, &mut b)?;
    if let Some((_, m)) = MASKS.iter().find(|(s, _)| &b[3..11] == *s) {
        b[3..11].copy_from_slice(*m);
        d.write_at(at, &b)?;
    }
    Ok(())
}

/// A journal still in Hide has written at most the MOVING type and the
/// masks, but the volume may have been mounted and changed since its plan was
/// made (a crash before the masks landed). Walk it again through the masks:
/// a clean, quiescent volume goes on with a plan made from it now (the saved
/// one when nothing changed); anything else is put back as it was — boot
/// sectors unmasked, the original type — and the journal removed, since no
/// cluster has moved yet. Returns (job, plan text, state) to `run`.
pub fn rehide<D: Dev, S: Store>(d: &D, store: &mut S, mut st: State, plan_text: &str) -> Result<(Job, String, State), String> {
    if st.phase != Phase::Hide {
        return Err("rehide is for a journal still in Hide".into());
    }
    let old = Job::from_text(plan_text)?;
    let ss = old.sector;
    let l = d.layout()?;
    if l.disk_guid != st.disk_guid {
        return Err(format!("journal belongs to a different disk ({}), refusing", l.disk_guid));
    }
    let p = l.find_id(&st.part_id).ok_or(format!("partition {} is not on this disk", st.part_id))?;
    if p.start != st.start || p.length != st.old_length || !(p.ptype == st.orig_type || p.ptype == guid::MOVING) {
        return Err(format!("the partition is {} bytes at {} of {}, not what the journal says", p.length, p.start, p.ptype));
    }
    let (start, len, backup) = (st.start, st.old_length, st.old_length - ss);
    // a read that fails says nothing about the volume: keep the journal
    let io_failed = std::cell::Cell::new(false);
    let mut rd = |off: u64, buf: &mut [u8]| -> Result<(), String> {
        if off + buf.len() as u64 > len {
            return Err(format!("the walk reads past the partition (byte {off})"));
        }
        let (a, e) = (off / ss * ss, (off + buf.len() as u64).div_ceil(ss) * ss);
        let mut tmp = vec![0u8; (e - a) as usize];
        d.read_at(start + a, &mut tmp).inspect_err(|_| io_failed.set(true))?;
        for b in [0, backup] {
            if (a..e).contains(&b) {
                engine::unmask(&mut tmp[(b - a) as usize..(b - a + ss) as usize]);
            }
        }
        buf.copy_from_slice(&tmp[(off - a) as usize..(off - a) as usize + buf.len()]);
        Ok(())
    };
    let walked = walk_plan(&mut rd, ss, len, old.new_clusters * old.cluster, old.keep).map(|(_, job)| job);
    match walked {
        Ok(job) => {
            let text = job.to_text();
            // a cut between the two saves leaves the new plan with the old
            // sha: the state's sha, not the file, says whether to save
            if plan_sha(&text) != st.plan_sha {
                store.save_plan(&text)?;
                st.plan_sha = plan_sha(&text);
                store.save(&st)?;
            }
            Ok((job, text, st))
        }
        Err(e) if io_failed.get() => Err(format!("reading the volume failed ({e}); nothing was changed, run resume again")),
        Err(e) => {
            for at in [start, start + backup] {
                let mut b = vec![0u8; ss as usize];
                d.read_at(at, &mut b)?;
                engine::unmask(&mut b);
                d.write_at(at, &b)?;
            }
            d.flush()?;
            if p.ptype != st.orig_type {
                d.set_part(&st.part_id, st.old_length, st.orig_type)?;
                d.flush()?;
            }
            store.remove()?;
            Err(format!("the volume no longer fits the shrink's plan ({e}); nothing had moved, so it is restored as it was and the journal removed — check it and run ntfs-shrink again"))
        }
    }
}

/// The walk every shrink plans from — the host run, rehide and PreOS: the
/// whole map, consistent with $Bitmap, quiescent, filling the `len`-byte
/// partition (the backup boot sector the masks cover is its last sector), no
/// VSS store on it (volsnap tracks cluster offsets), then the plan for
/// `new_len` bytes. `rd` reads the volume from its first byte.
/// A reader of a volume from its first byte.
pub type ReadFn<'a> = dyn FnMut(u64, &mut [u8]) -> Result<(), String> + 'a;

/// What a volume holding Windows keeps free on top of NTFS's reserve: NTFS
/// keeps reserved clusters from every other file, so a shrink down to the
/// reserve leaves Windows unable to write a byte (seen on a shrunk C::
/// Windows Search and the State Repository fail, scripts die).
pub const RESERVE_SLACK: u64 = 256 << 20;

/// The clusters a shrink must leave free: NTFS's `reserved` clusters
/// (FSCTL_GET_NTFS_VOLUME_DATA's TotalReserved — Windows' reserved storage on
/// a system volume, a few MiB elsewhere), plus RESERVE_SLACK when the volume
/// holds a Windows (`windows`).
pub fn keep_clusters(reserved: u64, cluster: u64, windows: bool) -> u64 {
    reserved + if windows { RESERVE_SLACK.div_ceil(cluster) } else { 0 }
}

/// Err when a partition of `new_clusters` holding `used` leaves fewer than
/// `keep` free. The shrunk NTFS gets one cluster fewer than the partition:
/// the last one holds the backup boot sector (`shrink::plan`'s tail).
pub fn room_check(used: u64, new_clusters: u64, keep: u64, cluster: u64) -> Result<(), String> {
    let free = new_clusters.saturating_sub(1).saturating_sub(used);
    if free >= keep {
        return Ok(());
    }
    let mib = |c: u64| (c * cluster) >> 20;
    Err(format!(
        "the new size leaves {} MiB free, but {} MiB must stay free (NTFS's reserved clusters — Windows' reserved storage — plus \
         {} MiB to write in on a Windows volume): a shrink below {} MiB fills the volume for every other file. Pick a larger size, \
         or turn reserved storage off first (DISM /Online /Set-ReservedStorageState /State:Disabled)",
        mib(free),
        mib(keep),
        RESERVE_SLACK >> 20,
        mib(used + keep)
    ))
}

/// Set bits of `bm` below `clusters`: the clusters in use.
pub fn used_clusters(bm: &[u8], clusters: u64) -> u64 {
    let full = (clusters / 8) as usize;
    let mut n: u64 = bm[..full.min(bm.len())].iter().map(|b| b.count_ones() as u64).sum();
    let rest = clusters % 8;
    if rest > 0 && let Some(b) = bm.get(full) {
        n += (b & ((1u8 << rest) - 1)).count_ones() as u64;
    }
    n
}

/// `keep`: the clusters the shrunk volume must leave free (`keep_clusters`).
pub fn walk_plan(rd: &mut ReadFn<'_>, ss: u64, len: u64, new_len: u64, keep: u64) -> Result<(Plan, Job), String> {
    let map = ntfsmap::read_map(rd, ss)?;
    if (map.geom.sectors + 1) * ss != len {
        return Err(format!("the NTFS ({} sectors) does not fill the partition ({len} bytes); extend it with Windows first", map.geom.sectors));
    }
    let bm = ntfsmap::volume_bitmap(rd, &map)?;
    let problems = ntfsmap::check(&map, &bm);
    if let Some(e) = problems.first() {
        return Err(format!("the NTFS map is inconsistent ({} problems, the first: {e}); repair it with chkdsk", problems.len()));
    }
    let h = ntfsmap::health(rd, &map);
    if let Some(e) = ntfsmap::health_problems(&h, crate::preos::hiber_image).first() {
        return Err(format!("the volume is not quiescent: {e}"));
    }
    let n = vss_stores(&map);
    if n > 0 {
        return Err(format!("the volume holds {n} shadow-copy store file(s) in System Volume Information: moving clusters would break them; delete the shadow copies first"));
    }
    let cs = map.geom.cluster;
    if !new_len.is_multiple_of(cs) {
        return Err(format!("the new size must be a multiple of the cluster size ({cs} B)"));
    }
    room_check(used_clusters(&bm, map.geom.clusters), new_len / cs, keep, cs)?;
    let plan = crate::shrink::plan(&map, &bm, new_len / cs)?;
    let mut job = Job::new(&map, &plan)?;
    job.keep = keep;
    Ok((plan, job))
}

/// The VSS diff-area store files in `\System Volume Information`:
/// `{<snapshot guid>}{3808876b-c176-4e48-b7ae-04046e6cc752}`. The catalog,
/// named by the bare suffix GUID, outlives the snapshots and is not counted.
pub fn vss_stores(map: &Map) -> usize {
    const SUFFIX: &str = "{3808876b-c176-4e48-b7ae-04046e6cc752}";
    let name = |n: &[u16]| String::from_utf16_lossy(n).to_ascii_lowercase();
    let svi: Vec<u64> = map
        .records
        .iter()
        .filter(|r| r.names.iter().any(|f| f.parent == 5 && name(&f.name) == "system volume information"))
        .map(|r| r.num)
        .collect();
    map.records
        .iter()
        .filter(|r| {
            r.names.iter().any(|f| {
                let n = name(&f.name);
                svi.contains(&f.parent) && n.len() == 2 * SUFFIX.len() && n.ends_with(SUFFIX) && n.starts_with('{')
            })
        })
        .count()
}

/// The whole shrunk volume, walked and checked as ntfs-map would, through
/// its masked boot sector: what unmasking would publish.
fn verify<D: Dev>(d: &D, job: &Job, st: &State) -> Result<(), String> {
    let ss = job.sector;
    let len = st.new_length;
    let mut rd = |off: u64, buf: &mut [u8]| -> Result<(), String> {
        if off + buf.len() as u64 > len {
            return Err(format!("the walk reads past the new end (byte {off})"));
        }
        // whole sectors for the device; a short read takes its covering ones
        let (a, e) = (off / ss * ss, (off + buf.len() as u64).div_ceil(ss) * ss);
        let mut tmp = vec![0u8; (e - a) as usize];
        d.read_at(st.start + a, &mut tmp)?;
        if a == 0 {
            engine::unmask(&mut tmp);
        }
        buf.copy_from_slice(&tmp[(off - a) as usize..(off - a) as usize + buf.len()]);
        Ok(())
    };
    let map = ntfsmap::read_map(&mut rd, ss).map_err(|e| format!("self-check: {e}"))?;
    if map.geom.clusters != job.tail || (map.geom.sectors + 1) * ss != len {
        return Err(format!("self-check: the boot sector says {} clusters, the shrink makes {}", map.geom.clusters, job.tail));
    }
    let bm = ntfsmap::volume_bitmap(&mut rd, &map).map_err(|e| format!("self-check: {e}"))?;
    match ntfsmap::check(&map, &bm).first() {
        Some(p) => Err(format!("self-check: {p}")),
        None => Ok(()),
    }
}

/// Replace the mapping pairs of the non-resident attribute (`ty`, `name`,
/// `lowest_vcn`) in a fixed-up record with `runs` (and its highest VCN and,
/// for a VCN-0 header, `sizes`), moving what follows it. Idempotent.
pub fn splice(rec: &mut [u8], ty: u32, name: &[u16], lowest_vcn: u64, runs: &[Run], sizes: Option<(u64, u64, u64)>) -> Result<(), String> {
    let le = |b: &[u8], at: usize, n: usize| -> u64 { b[at..at + n].iter().rev().fold(0u64, |a, &x| (a << 8) | x as u64) };
    let used = le(rec, 0x18, 4) as usize;
    let alloc = le(rec, 0x1C, 4) as usize;
    if used > rec.len() || alloc > rec.len() || used > alloc {
        return Err("bytes in use exceed the record".into());
    }
    let mut pos = le(rec, 0x14, 2) as usize;
    let (at, len) = loop {
        if pos + 8 > used {
            return Err(format!("no non-resident 0x{ty:x} at VCN {lowest_vcn}"));
        }
        let t = le(rec, pos, 4) as u32;
        if t == ntfsmap::AT_END {
            return Err(format!("no non-resident 0x{ty:x} at VCN {lowest_vcn}"));
        }
        let l = le(rec, pos + 4, 4) as usize;
        if l < 0x18 || !l.is_multiple_of(8) || pos + l > used {
            return Err(format!("attribute 0x{t:x} has a malformed length {l}"));
        }
        let (nlen, noff) = (rec[pos + 9] as usize, le(rec, pos + 0x0A, 2) as usize);
        let nm: Vec<u16> = rec.get(pos + noff..pos + noff + 2 * nlen).ok_or("an attribute name runs past it")?.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        if t == ty && nm == name && rec[pos + 8] == 1 && l >= 0x40 && le(rec, pos + 0x10, 8) == lowest_vcn {
            break (pos, l);
        }
        pos += l;
    };
    let moff = le(rec, at + 0x20, 2) as usize;
    if moff < 0x40 || moff >= len || !moff.is_multiple_of(8) {
        return Err(format!("mapping pairs offset {moff}"));
    }
    if runs.first().map(|r| r.vcn) != Some(lowest_vcn) || runs.windows(2).any(|w| w[0].vcn + w[0].len != w[1].vcn) {
        return Err("the new runs do not tile the segment's VCNs".into());
    }
    let pairs = ntfsmap::encode_runs(runs);
    let new_len = (moff + pairs.len()).next_multiple_of(8);
    let new_used = used - len + new_len;
    if new_used > alloc {
        return Err(format!("the new runlist needs {} bytes, the record has {}", new_used, alloc));
    }
    rec.copy_within(at + len..used, at + new_len);
    if new_used < used {
        rec[new_used..used].fill(0);
    }
    rec[at + moff..at + new_len].fill(0);
    rec[at + moff..at + moff + pairs.len()].copy_from_slice(&pairs);
    rec[at + 4..at + 8].copy_from_slice(&(new_len as u32).to_le_bytes());
    let last = runs.last().unwrap();
    let highest = (last.vcn + last.len) as i64 - 1;
    rec[at + 0x18..at + 0x20].copy_from_slice(&highest.to_le_bytes());
    if let Some((a, b, c)) = sizes {
        if lowest_vcn != 0 {
            return Err("sizes live in the VCN-0 header".into());
        }
        rec[at + 0x28..at + 0x30].copy_from_slice(&a.to_le_bytes());
        rec[at + 0x30..at + 0x38].copy_from_slice(&b.to_le_bytes());
        rec[at + 0x38..at + 0x40].copy_from_slice(&c.to_le_bytes());
    }
    rec[0x18..0x1C].copy_from_slice(&(new_used as u32).to_le_bytes());
    Ok(())
}

/// Apply the multi-sector protection to a fixed-up record with the next
/// update sequence number (0 is never used).
pub fn protect(rec: &mut [u8]) -> Result<(), String> {
    let off = u16::from_le_bytes([rec[4], rec[5]]) as usize;
    let cnt = u16::from_le_bytes([rec[6], rec[7]]) as usize;
    if !rec.len().is_multiple_of(512) || cnt < 2 || cnt - 1 != rec.len() / 512 || off < 8 || off + 2 * cnt > 510 {
        return Err("malformed update sequence array".into());
    }
    let mut usn = u16::from_le_bytes([rec[off], rec[off + 1]]).wrapping_add(1);
    if usn == 0 {
        usn = 1;
    }
    rec[off..off + 2].copy_from_slice(&usn.to_le_bytes());
    for i in 1..cnt {
        let end = i * 512;
        let saved = [rec[end - 2], rec[end - 1]];
        rec[off + 2 * i..off + 2 * i + 2].copy_from_slice(&saved);
        rec[end - 2..end].copy_from_slice(&usn.to_le_bytes());
    }
    Ok(())
}

fn runs_text(runs: &[Run]) -> String {
    runs.iter().map(|r| format!("{}:{}:{}", r.vcn, r.lcn.map_or("-".to_string(), |l| l.to_string()), r.len)).collect::<Vec<_>>().join(",")
}

fn parse_runs(s: &str) -> Result<Vec<Run>, String> {
    let bad = || format!("plan file: bad runs {s}");
    let mut out: Vec<Run> = Vec::new();
    for r in s.split(',').filter(|x| !x.is_empty()) {
        let f: Vec<&str> = r.split(':').collect();
        let [v, l, n] = f.as_slice() else { return Err(bad()) };
        let run = Run {
            vcn: v.parse().map_err(|_| bad())?,
            lcn: if *l == "-" { None } else { Some(l.parse().map_err(|_| bad())?) },
            len: n.parse().map_err(|_| bad())?,
        };
        if run.len == 0 || out.last().is_some_and(|p| p.vcn + p.len != run.vcn) {
            return Err(bad());
        }
        out.push(run);
    }
    Ok(out)
}

fn name_bytes(n: &[u16]) -> Vec<u8> {
    n.iter().flat_map(|c| c.to_le_bytes()).collect()
}

fn name_of(b: &[u8]) -> Result<Vec<u16>, String> {
    if !b.len().is_multiple_of(2) {
        return Err("plan file: bad name".into());
    }
    Ok(b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect())
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Result<Vec<u8>, String> {
    if !s.len().is_multiple_of(2) {
        return Err("bad hex".into());
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).map_err(|_| "bad hex".to_string())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ntfsmap::testvol::{nonresident, record, resident, USN};
    use crate::ntfsmap::REC_IN_USE;

    #[test]
    fn walk_plan_refuses_a_vss_store_but_not_the_catalog() {
        use crate::ntfsmap::testvol::{TAttr, TFile, TVol};
        use crate::ntfsmap::ROOT;
        let data = |lcn: u64| vec![TAttr { ty: AT_DATA, name: vec![], runs: vec![(Some(lcn), 4)], split: vec![] }];
        // files take records 24 onwards: System Volume Information is 24
        let mut v = TVol { sector: 512, spc: 1, clusters: 2048, rec_size: 1024, mft: vec![(64, 128)], mft_split: false, mirr_at: None, bitmap_at: 40, log_at: 48, files: Vec::new() };
        v.files = vec![
            TFile { name: "System Volume Information".into(), parent: ROOT, attrs: vec![] },
            TFile { name: "{3808876b-c176-4e48-b7ae-04046e6cc752}".into(), parent: 24, attrs: data(300) },
            TFile { name: "a.bin".into(), parent: ROOT, attrs: data(1900) },
        ];
        let walk = |v: &TVol| {
            let (img, _) = v.build();
            let len = img.len() as u64;
            let mut rd = |off: u64, buf: &mut [u8]| -> Result<(), String> {
                buf.copy_from_slice(&img[off as usize..off as usize + buf.len()]);
                Ok(())
            };
            walk_plan(&mut rd, 512, len, 1800 * 512, 0).map(|_| ())
        };
        // the catalog alone outlives every snapshot: no store
        walk(&v).unwrap();
        let store = "{0e5a1a5c-6c0d-11ef-9d3e-000c29b0f1a2}{3808876b-c176-4e48-b7ae-04046e6cc752}";
        v.files.push(TFile { name: store.into(), parent: 24, attrs: data(400) });
        assert!(walk(&v).unwrap_err().contains("shadow-copy store"));
        // the same name anywhere else is just a file
        v.files.last_mut().unwrap().parent = ROOT;
        walk(&v).unwrap();
    }

    #[test]
    fn splice_rewrites_the_pairs_and_moves_what_follows() {
        let runs = vec![Run { vcn: 0, lcn: Some(100), len: 4 }];
        let a = nonresident(AT_DATA, &[], 0, &runs, (2048, 2048, 2048));
        let b = resident(0x100, &[], &[7; 16]);
        let mut r = record(1024, 30, 30, REC_IN_USE, &[a, b]);
        assert!(ntfsmap::fixup(&mut r, b"FILE").unwrap());
        let grown = vec![Run { vcn: 0, lcn: Some(100), len: 1 }, Run { vcn: 1, lcn: Some(70_000), len: 1 }, Run { vcn: 2, lcn: None, len: 1 }, Run { vcn: 3, lcn: Some(5), len: 1 }];
        splice(&mut r, AT_DATA, &[], 0, &grown, None).unwrap();
        let attrs = ntfsmap::parse_attrs_for_test(&r, 30);
        assert_eq!(attrs.0, grown);
        assert_eq!(attrs.1, vec![7; 16], "the attribute after it moved whole");
        let once = r.clone();
        splice(&mut r, AT_DATA, &[], 0, &grown, None).unwrap();
        assert_eq!(r, once, "idempotent");
        // and back: shrinking the pairs clears what it gives up
        splice(&mut r, AT_DATA, &[], 0, &runs, None).unwrap();
        assert_eq!(ntfsmap::parse_attrs_for_test(&r, 30).0, runs);
        protect(&mut r).unwrap();
        assert!(ntfsmap::fixup(&mut r, b"FILE").unwrap());
        // a runlist the record cannot hold is refused untouched
        let huge: Vec<Run> = (0..400).map(|i| Run { vcn: i, lcn: Some(1000 + 3 * i), len: 1 }).collect();
        let before = r.clone();
        assert!(splice(&mut r, AT_DATA, &[], 0, &huge, None).unwrap_err().contains("needs"));
        assert_eq!(r, before);
    }

    #[test]
    fn protect_bumps_the_sequence_number() {
        let mut r = record(1024, 30, 30, REC_IN_USE, &[]);
        assert!(ntfsmap::fixup(&mut r, b"FILE").unwrap());
        let plain = r.clone();
        protect(&mut r).unwrap();
        assert_eq!(u16::from_le_bytes([r[0x30], r[0x31]]), USN + 1);
        assert!(ntfsmap::fixup(&mut r, b"FILE").unwrap());
        assert_eq!(r, {
            let mut p = plain.clone();
            p[0x30..0x32].copy_from_slice(&(USN + 1).to_le_bytes());
            p
        });
    }

    #[test]
    fn the_files_round_trip_and_refuse_damage() {
        let st = State {
            disk_guid: Guid::parse("11111111-2222-3333-4444-555555555555").unwrap(),
            part_id: Guid::parse("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee").unwrap(),
            orig_type: guid::BASIC_DATA,
            start: 1 << 20,
            old_length: 1 << 30,
            new_length: 1 << 29,
            plan_sha: "ab".repeat(32),
            phase: Phase::Move,
            done: 3,
            fin: 0,
            wal: Some(Wal { rec: 30, image: vec![1, 2, 3, 4] }),
        };
        assert_eq!(State::from_text(&st.to_text()).unwrap(), st);
        let torn = st.to_text().replace("01020304", "01020305");
        assert!(State::from_text(&torn).unwrap_err().contains("hash"));
        let job = Job {
            sector: 512,
            cluster: 4096,
            rec_size: 1024,
            new_clusters: 100,
            tail: 99,
            mft: vec![Run { vcn: 0, lcn: Some(4), len: 16 }],
            mirr: vec![Run { vcn: 0, lcn: Some(2), len: 1 }],
            mirr_records: 4,
            bitmap: vec![Run { vcn: 0, lcn: Some(30), len: 1 }],
            bitmap_sizes: (4096, 16, 16),
            steps: vec![Step {
                rec: 40,
                base: 40,
                ty: AT_DATA,
                name: "ads".encode_utf16().collect(),
                lowest_vcn: 0,
                vcn: 2,
                lcn: 150,
                len: 3,
                dst: vec![(50, 1), (60, 2)],
                new_runs: vec![Run { vcn: 0, lcn: Some(20), len: 2 }, Run { vcn: 2, lcn: Some(50), len: 1 }, Run { vcn: 3, lcn: Some(60), len: 2 }, Run { vcn: 5, lcn: None, len: 3 }],
            }],
            mirr_move: Some(BootMove { dst: vec![(40, 1)], new_runs: vec![Run { vcn: 0, lcn: Some(40), len: 1 }] }),
            mft_move: Some(BootMove {
                dst: vec![(44, 16)],
                new_runs: vec![Run { vcn: 0, lcn: Some(44), len: 16 }],
            }),
            bad: Some(Trim { rec: 8, ty: AT_DATA, name: ntfsmap::bad_name(), lowest_vcn: 0, new_runs: vec![Run { vcn: 0, lcn: None, len: 99 }], end_vcn: 99, sizes: (99 * 4096, 99 * 4096, 99 * 4096) }),
            keep: 70000,
        };
        assert_eq!(Job::from_text(&job.to_text()).unwrap(), job);
        let off = job.to_text().replace("dst", "x").replace("50+1,60+2", "50+1,60+1");
        assert!(Job::from_text(&off).is_err(), "destinations not summing to the extent");
        let no_keep: String = job.to_text().lines().filter(|l| !l.starts_with("keep=")).map(|l| format!("{l}\n")).collect();
        assert_eq!(Job::from_text(&no_keep).unwrap().keep, 0, "a plan from before keep= still resumes");
    }

    #[test]
    fn a_plan_file_keeps_the_pointer_targets_contiguous() {
        // a boot-sector pointer's first range must hold what it reads
        // whole: the mirror's stream, and record 0 (1 KiB = 2 clusters)
        let base = "kind=ntfs-shrink-plan\nsector=512\ncluster=512\nrec_size=1024\nnew_clusters=100\ntail=99\nmft=0:60:40\nmirr=0:10:8\nmirr_records=4\nbitmap=0:30:1\nbitmap_sizes=512,512,512\n";
        // sums and tiling agree; only the contiguous-head check can refuse
        let m = format!("{base}mirrmove=40+4,50+4;0:40:4,4:50:4\n");
        assert!(Job::from_text(&m).is_err(), "a split mirror");
        let m = format!("{base}mftmove=40+1,50+39;0:40:1,1:50:39\n");
        assert!(Job::from_text(&m).is_err(), "record 0 split across ranges");
        let m = format!("{base}mirrmove=40+8;0:40:8\nmftmove=50+40;0:50:40\n");
        assert!(Job::from_text(&m).is_ok());
    }

    /// A disk over a byte vector with one partition, and a journal in
    /// memory: what `run` needs to be driven end to end in a unit test.
    struct TD {
        img: std::cell::RefCell<Vec<u8>>,
        part: std::cell::RefCell<engine::Part>,
    }
    impl Dev for TD {
        fn sector_size(&self) -> u64 {
            512
        }
        fn layout(&self) -> Result<Layout, String> {
            Ok(Layout { disk_guid: Guid([7; 16]), usable_start: 0, usable_end: 0, parts: vec![self.part.borrow().clone()] })
        }
        fn set_part(&self, id: &Guid, length: u64, ptype: Guid) -> Result<(), String> {
            assert_eq!(*id, self.part.borrow().id);
            (self.part.borrow_mut().length, self.part.borrow_mut().ptype) = (length, ptype);
            Ok(())
        }
        fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<(), String> {
            buf.copy_from_slice(&self.img.borrow()[off as usize..off as usize + buf.len()]);
            Ok(())
        }
        fn write_at(&self, off: u64, buf: &[u8]) -> Result<(), String> {
            self.img.borrow_mut()[off as usize..off as usize + buf.len()].copy_from_slice(buf);
            Ok(())
        }
        fn flush(&self) -> Result<(), String> {
            Ok(())
        }
    }

    #[derive(Default)]
    struct TS {
        plan: std::cell::RefCell<String>,
        st: std::cell::RefCell<Option<State>>,
    }
    impl Store for TS {
        fn save_plan(&mut self, text: &str) -> Result<(), String> {
            *self.plan.borrow_mut() = text.to_string();
            Ok(())
        }
        fn save(&mut self, st: &State) -> Result<(), String> {
            *self.st.borrow_mut() = Some(st.clone());
            Ok(())
        }
        fn remove(&mut self) -> Result<(), String> {
            *self.st.borrow_mut() = None;
            Ok(())
        }
    }

    /// A volume whose $MFT, $MFTMirr and one file all sit past the end the
    /// shrink wants: both pointer moves must run.
    fn mft_at_the_end() -> (Vec<u8>, Job, crate::shrink::Plan) {
        use crate::ntfsmap::testvol::{TAttr, TFile, TVol};
        use crate::ntfsmap::ROOT;
        let mut v = TVol { sector: 512, spc: 1, clusters: 4096, rec_size: 1024, mft: vec![(3900, 128)], mft_split: false, mirr_at: Some(3888), bitmap_at: 40, log_at: 48, files: Vec::new() };
        v.files = vec![TFile { name: "a".into(), parent: ROOT, attrs: vec![TAttr { ty: AT_DATA, name: vec![], runs: vec![(Some(3000), 200)], split: vec![] }] }];
        let (img, _) = v.build();
        let mut rd = |off: u64, buf: &mut [u8]| -> Result<(), String> {
            buf.copy_from_slice(&img[off as usize..off as usize + buf.len()]);
            Ok(())
        };
        let m = ntfsmap::read_map(&mut rd, 512).unwrap();
        let bm = ntfsmap::volume_bitmap(&mut rd, &m).unwrap();
        let plan = crate::shrink::plan(&m, &bm, 2048).unwrap();
        assert!(plan.mirr_move.is_some() && plan.mft_move.is_some(), "both pointer moves");
        let job = Job::new(&m, &plan).unwrap();
        (img, job, plan)
    }

    fn rig(img: &[u8]) -> (TD, Layout, Guid) {
        let start = 2048 * 512u64;
        let mut dimg = vec![0u8; start as usize];
        dimg.extend_from_slice(img);
        dimg.extend(std::iter::repeat_n(0, 1 << 13));
        let part = engine::Part { number: 1, start, length: img.len() as u64, ptype: guid::BASIC_DATA, id: Guid([9; 16]) };
        let dev = TD { img: std::cell::RefCell::new(dimg), part: std::cell::RefCell::new(part) };
        let l = dev.layout().unwrap();
        let id = l.parts[0].id;
        (dev, l, id)
    }

    /// The shrunk volume must still walk clean, at its moved pointers.
    fn clean_at(img: &[u8], start: u64) {
        let vol = &img[start as usize..];
        let mut rd = |off: u64, buf: &mut [u8]| -> Result<(), String> {
            buf.copy_from_slice(&vol[off as usize..off as usize + buf.len()]);
            Ok(())
        };
        let m = ntfsmap::read_map(&mut rd, 512).unwrap();
        let bm = ntfsmap::volume_bitmap(&mut rd, &m).unwrap();
        assert_eq!(ntfsmap::check(&m, &bm), Vec::<String>::new());
        assert_eq!(m.mft_runs[0].lcn, Some(m.geom.mft_lcn));
        let mirr = ntfsmap::attr_segments(&m, MFT_MIRR, AT_DATA, &[])[0].runs[0].lcn;
        assert_eq!(mirr, Some(m.geom.mft_mirr_lcn));
    }

    #[test]
    fn a_shrink_moves_the_mft_and_its_mirror() {
        let (img, job, _plan) = mft_at_the_end();
        let (dev, l, id) = rig(&img);
        let mut store = TS::default();
        let st = begin(&mut store, &l, &id, &job).unwrap();
        run(&dev, &mut store, &job, &job.to_text(), st, None, &mut |_, _| {}).unwrap();
        let p = dev.part.borrow().clone();
        assert_eq!((p.length, p.ptype), (job.new_length(), guid::BASIC_DATA));
        let d = dev.img.borrow();
        clean_at(&d[p.start as usize..], 0);
        // the mirror followed the records it copies
        let (mft, mirr) = (job.mft_move.as_ref().unwrap(), job.mirr_move.as_ref().unwrap());
        let rs = job.rec_size as usize;
        assert_eq!(
            &d[(p.start + mirr.new_runs[0].lcn.unwrap() * job.cluster) as usize..][..4 * rs],
            &d[(p.start + mft.new_runs[0].lcn.unwrap() * job.cluster) as usize..][..4 * rs]
        );
    }

    #[test]
    fn a_cut_at_every_move_boundary_resumes() {
        // crash_after counts whole steps: cut before the mirror's move,
        // between the two moves, and after the first run's
        let (img, job, _plan) = mft_at_the_end();
        let total = job.total();
        for cut in [job.steps.len(), job.steps.len() + 1, total] {
            let (dev, l, id) = rig(&img);
            let mut store = TS::default();
            let st = begin(&mut store, &l, &id, &job).unwrap();
            let text = job.to_text();
            let e = run(&dev, &mut store, &job, &text, st, Some(cut as u64), &mut |_, _| {}).unwrap_err();
            assert_eq!(e, SIMULATED_CRASH);
            let st2 = store.st.borrow().clone().unwrap();
            let st2 = State::from_text(&st2.to_text()).unwrap();
            run(&dev, &mut store, &job, &text, st2, None, &mut |_, _| {}).unwrap();
            let d = dev.img.borrow();
            let p = dev.part.borrow();
            clean_at(&d[p.start as usize..], 0);
        }
    }

    #[test]
    fn reserved_storage_stays_free() {
        assert_eq!(keep_clusters(0, 4096, false), 0, "no reserve, no slack");
        assert_eq!(keep_clusters(1000, 4096, false), 1000, "a data volume keeps its reserve only");
        assert_eq!(keep_clusters(1000, 4096, true), 1000 + (256 << 20) / 4096);
        assert_eq!(keep_clusters(0, 4096, true), (256 << 20) / 4096, "a Windows volume with its reserve off");
        assert_eq!(used_clusters(&[0xff, 0x0f, 0xff], 12), 12);
        assert_eq!(used_clusters(&[0xff, 0xff], 10), 10, "padding bits past the end do not count");
        assert_eq!(used_clusters(&[0x01], 0), 0);
        // the VM's C: after the first try: 5.53 M used, 1.64 M reserved, 7.09 M left
        let keep = keep_clusters(1_648_016, 4096, true);
        assert!(room_check(5_534_370, 7_094_015, keep, 4096).unwrap_err().contains("reserve"));
        assert!(room_check(5_534_370, 5_534_370 + keep + 1, keep, 4096).is_ok());
        assert!(room_check(5_534_370, 5_534_370 + keep, keep, 4096).is_err(), "the backup boot sector takes the last cluster");
        assert!(room_check(10, 5, 0, 4096).is_ok(), "nothing to keep: the planner decides the room");
    }
}
