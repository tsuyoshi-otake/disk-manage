//! `recluster` (#84): change an NTFS partition's cluster size without losing
//! its files, by moving everything off, reformatting, and moving it back —
//! under one durable journal like `splitmerge`.
//!
//! Steps: Stage moves the volume's whole root into `--stage` (a folder on
//! another NTFS volume), Format rewrites the volume at the new cluster size
//! (same GPT entry, label and letters), Restore moves the stage folder back
//! onto the volume and removes it. The file moves are `fmove`: a crash leaves
//! every file whole on at least one side.
//!
//! The one step past `fmove`'s own guarantees is Format: it runs only after
//! the journal holds the stage folder's file/byte tally and a re-walk still
//! matches it, so a refusal to format never strands the data. Every step
//! accepts its own result on redo: Stage re-walks what is left on the volume,
//! Format is skipped when the volume already has the target cluster size,
//! Restore re-walks the stage folder.

use crate::alloc::{Check, Status};
use crate::engine::Layout;
#[cfg(test)]
use crate::engine::Part;
use crate::fmove::{self, Fs, Tally};
use crate::guid::{self, Guid};
use crate::lang::t;
use crate::tr;
use std::fmt::Write as _;

pub const MIB: u64 = 1 << 20;
/// FormatEx accepts power-of-two NTFS cluster sizes from 512 bytes to 64 KiB.
pub const MIN_CLUSTER: u64 = 512;
pub const MAX_CLUSTER: u64 = 64 << 10;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// move the whole volume root into the journal's stage folder
    Stage { part: Guid },
    /// quick-format the volume as NTFS at `cluster` bytes/cluster, label `label`
    Format { part: Guid, cluster: u64, label: String },
    /// move the stage folder's contents back onto the volume, then remove it
    Restore { part: Guid },
}

/// Facts the host measured (src/main.rs); this module decides from them.
/// Option fields fail closed: an unknown is a Fail, not a skipped check.
#[derive(Clone, Debug)]
pub struct Host {
    /// the volume's file system ("NTFS"), or None when there is no volume
    pub fs: Option<String>,
    /// the NTFS cluster size the volume's boot sector reports
    pub cur_cluster: Option<u64>,
    /// the --stage folder sits on the same volume as the partition
    pub stage_same: Option<bool>,
    /// the stage volume's file system (must be NTFS for streams/ACL/reparse)
    pub stage_fs: Option<String>,
    /// bytes free for this caller on the stage volume
    pub stage_free: Option<u64>,
    /// the stage volume's cluster size (for the space estimate)
    pub stage_cluster: u64,
    /// the move set: what the scan under the volume root carries
    pub used: Tally,
    /// entries the scan refused (open files, EFS, hard links, odd reparse tags)
    pub problems: usize,
}

#[derive(Clone, Debug)]
pub struct Plan {
    pub disk_guid: Guid,
    pub steps: Vec<Step>,
    pub checks: Vec<Check>,
    pub total: Tally,
}

impl Plan {
    pub fn ok(&self) -> bool {
        self.checks.iter().all(|c| c.status != Status::Fail)
    }
}

fn steps(part: Guid, cluster: u64, label: &str) -> Vec<Step> {
    vec![
        Step::Stage { part },
        Step::Format { part, cluster, label: label.to_string() },
        Step::Restore { part },
    ]
}

fn fail(checks: &mut Vec<Check>, id: &'static str, name: &str, detail: String) {
    checks.push(Check::new(id, Status::Fail, name, detail));
}

/// The recluster plan for partition `num`: cluster `new_cluster` bytes, files
/// through `stage`, the volume keeps `label`.
pub fn plan(l: &Layout, num: u32, h: &Host, new_cluster: u64, stage: &str, label: &str) -> Plan {
    let mut checks = Vec::new();
    let Some(p) = l.find_num(num) else {
        fail(&mut checks, "part", t("パーティション", "Partition"), "partition not found".into());
        return Plan { disk_guid: l.disk_guid, steps: Vec::new(), checks, total: h.used };
    };
    if p.ptype == guid::BASIC_DATA {
        checks.push(Check::new("kind", Status::Ok, t("種類", "Kind"), format!("#{num}: basic data")));
    } else {
        checks.push(
            Check::new("kind", Status::Fail, t("種類", "Kind"), tr!("#{num} はデータ パーティションではありません", "#{num} is not a basic data partition"))
                .fix(t("NTFS のデータ パーティションを指定してください", "pick an NTFS data partition")),
        );
    }
    match &h.fs {
        Some(fs) if fs == "NTFS" => checks.push(Check::new("fs", Status::Ok, t("ファイルシステム", "File system"), format!("#{num}: NTFS"))),
        other => checks.push(
            Check::new(
                "fs",
                Status::Fail,
                t("ファイルシステム", "File system"),
                tr!("#{num} は {} です", "#{num} is {}", other.clone().unwrap_or_else(|| t("ボリュームなし", "no volume").into())),
            )
            .fix(t("NTFS のパーティションだけのクラスタサイズを変えられます (FAT32 なら先に partmove fsconvert で NTFS にしてください)", "only NTFS partitions can be reclustered (for FAT32, run partmove fsconvert first)")),
        ),
    }
    if !(MIN_CLUSTER..=MAX_CLUSTER).contains(&new_cluster) || !new_cluster.is_power_of_two() {
        fail(
            &mut checks,
            "cluster",
            t("クラスタサイズ", "Cluster size"),
            tr!("{new_cluster} は使えません。512 B から 64 KiB までの 2 の冪を指定してください", "{new_cluster} is not usable: give a power of two from 512 B to 64 KiB"),
        );
    } else {
        match h.cur_cluster {
            None => fail(
                &mut checks,
                "cluster",
                t("クラスタサイズ", "Cluster size"),
                t("現在のクラスタサイズを読めませんでした (NTFS ブートセクタが壊れている可能性があります)", "cannot read the current cluster size (the NTFS boot sector may be damaged)").into(),
            ),
            Some(c) if c == new_cluster => checks.push(
                Check::new("cluster", Status::Fail, t("クラスタサイズ", "Cluster size"), tr!("#{num} はすでに {} バイト/クラスタです", "#{num} already has {} bytes/cluster", c))
                    .fix(t("別のクラスタサイズを指定してください", "pick a different cluster size")),
            ),
            Some(c) => checks.push(Check::new("cluster", Status::Ok, t("クラスタサイズ", "Cluster size"), tr!("{} バイト → {} バイト", "{} B -> {} B", c, new_cluster))),
        }
    }
    match h.stage_same {
        Some(true) => checks.push(
            Check::new("stage", Status::Fail, t("退避先", "Stage folder"), tr!("{stage} は #{num} 自身のボリューム上にあります", "{stage} is on #{num}'s own volume"))
                .fix(t("別のボリューム上のフォルダを --stage に指定してください", "pick a folder on a different volume for --stage")),
        ),
        Some(false) => {}
        None => fail(&mut checks, "stage", t("退避先", "Stage folder"), tr!("{stage} がどのボリュームにあるか特定できませんでした", "cannot tell which volume holds {stage}")),
    }
    match &h.stage_fs {
        Some(fs) if fs == "NTFS" => checks.push(Check::new("stage_fs", Status::Ok, t("退避先のファイルシステム", "Stage file system"), "NTFS")),
        other => checks.push(
            Check::new(
                "stage_fs",
                Status::Fail,
                t("退避先のファイルシステム", "Stage file system"),
                tr!("退避先は {} です", "the stage volume is {}", other.clone().unwrap_or_else(|| t("不明", "unknown").into())),
            )
            .fix(t("NTFS ボリュームを指定してください (代替データストリーム・ACL・ジャンクションを保持するため)", "pick an NTFS volume (needed to keep alternate streams, ACLs and junctions)")),
        ),
    }
    // the stage copy costs about one cluster and one MFT record per file on top
    // of the data bytes — the same estimate merge uses
    let need = h.used.bytes + h.used.files * (h.stage_cluster + 1024);
    match h.stage_free {
        Some(free) if free >= need => checks.push(Check::new("space", Status::Ok, t("退避先の空き", "Stage space"), tr!("約 {} MiB 必要 / 空き {} MiB", "about {} MiB needed / {} MiB free", need.div_ceil(MIB), free / MIB))),
        Some(free) => checks.push(
            Check::new("space", Status::Fail, t("退避先の空き", "Stage space"), tr!("#{num} のファイルに約 {} MiB 必要ですが、退避先の空きは {} MiB です", "#{num}'s files need about {} MiB but the stage volume has {} MiB free", need.div_ceil(MIB), free / MIB))
                .fix(t("退避先の空きを増やすか、別のボリュームを指定してください", "free up space on the stage volume or pick another one")),
        ),
        None => fail(&mut checks, "space", t("退避先の空き", "Stage space"), tr!("{stage} の空き容量を読めませんでした", "cannot read the free space on {stage}")),
    }
    if h.problems == 0 {
        checks.push(Check::new("files", Status::Ok, t("移すファイル", "Files to move"), t("すべて移せます", "all can be moved")));
    } else {
        checks.push(
            Check::new("files", Status::Fail, t("移すファイル", "Files to move"), tr!("移せないファイルが {} 個あります", "{} files cannot be moved", h.problems))
                .fix(t("使用中のファイルは閉じてください。暗号化 (EFS)・ハードリンク・クラウドなどの特殊なファイルは、先に別の場所へ移してください", "close files that are in use; move special files (EFS-encrypted, hard links, cloud placeholders) elsewhere first")),
        );
    }
    Plan { disk_guid: l.disk_guid, steps: steps(p.id, new_cluster, label), checks, total: h.used }
}

// --- journal

/// The durable journal; `stage` is the `--stage` folder as `Fs` paths take it,
/// `moved` is the file/byte tally the stage folder must hold before Format may
/// run (written when Stage completes, in the same save as `done`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Journal {
    pub disk: u32,
    pub disk_guid: Guid,
    pub stage: String,
    /// Fresh per run; the marker in `stage` prevents adopting a foreign folder.
    pub stage_id: Guid,
    pub proof: crate::stage::Proof,
    pub moved: Tally,
    pub steps: Vec<Step>,
    pub done: usize,
}

pub trait Store {
    fn save(&mut self, j: &Journal) -> Result<(), String>;
    fn remove(&mut self) -> Result<(), String>;
}

fn hex(s: &str) -> String {
    let mut o = String::new();
    for b in s.as_bytes() {
        let _ = write!(o, "{b:02x}");
    }
    o
}

fn unhex(s: &str) -> Result<String, String> {
    if !s.len().is_multiple_of(2) {
        return Err("journal: bad text field".into());
    }
    let bytes: Result<Vec<u8>, _> = (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16)).collect();
    String::from_utf8(bytes.map_err(|_| "journal: bad text field")?).map_err(|_| "journal: bad text field".into())
}

fn step_text(s: &Step) -> String {
    match s {
        Step::Stage { part } => format!("stage:{part}"),
        Step::Format { part, cluster, label } => format!("format:{part}:{cluster}:{}", hex(label)),
        Step::Restore { part } => format!("restore:{part}"),
    }
}

fn parse_step(v: &str) -> Result<Step, String> {
    let f: Vec<&str> = v.split(':').collect();
    let g = |s: &str| Guid::parse(s).ok_or_else(|| "journal: bad guid".to_string());
    let n = |s: &str| s.parse::<u64>().map_err(|_| "journal: bad number".to_string());
    match f.as_slice() {
        ["stage", p] => Ok(Step::Stage { part: g(p)? }),
        ["format", p, c, label] => {
            let cluster = n(c)?;
            if !(MIN_CLUSTER..=MAX_CLUSTER).contains(&cluster) || !cluster.is_power_of_two() {
                return Err("journal: bad cluster size".into());
            }
            Ok(Step::Format { part: g(p)?, cluster, label: unhex(label)? })
        }
        ["restore", p] => Ok(Step::Restore { part: g(p)? }),
        _ => Err(format!("journal: bad step {v}")),
    }
}

impl Journal {
    pub fn to_text(&self) -> String {
        let mut s = String::new();
        let _ = writeln!(s, "kind=recluster");
        let _ = writeln!(s, "disk={}", self.disk);
        let _ = writeln!(s, "disk_guid={}", self.disk_guid);
        let _ = writeln!(s, "stage={}", hex(&self.stage));
        let _ = writeln!(s, "stage_id={}", self.stage_id);
        let _ = writeln!(s, "proof={}:{}", self.proof.formatting, self.proof.digest);
        let _ = writeln!(s, "moved={}:{}", self.moved.files, self.moved.bytes);
        let _ = writeln!(s, "done={}", self.done);
        let _ = writeln!(s, "steps={}", self.steps.len());
        for (i, st) in self.steps.iter().enumerate() {
            let _ = writeln!(s, "s{i}={}", step_text(st));
        }
        s
    }

    pub fn from_text(text: &str) -> Result<Journal, String> {
        let mut proof = None;
        let (mut disk, mut disk_guid, mut stage, mut stage_id, mut moved, mut done, mut nsteps) = (None, None, None, None, None, None, None);
        let mut raw: Vec<(usize, String)> = Vec::new();
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            match k {
                "kind" => {
                    if v != "recluster" {
                        return Err("journal: not a recluster journal".into());
                    }
                }
                "disk" => disk = Some(v.parse::<u32>().map_err(|_| "journal: bad disk")?),
                "disk_guid" => disk_guid = Some(Guid::parse(v).ok_or("journal: bad disk_guid")?),
                "stage" => stage = Some(unhex(v)?),
                "proof" => proof = Some(crate::stage::Proof::parse(v)?),
                "stage_id" => stage_id = Some(Guid::parse(v).ok_or("journal: bad stage_id")?),
                "moved" => {
                    let Some((f, b)) = v.split_once(':') else { return Err("journal: bad moved".into()) };
                    moved = Some(Tally {
                        files: f.parse().map_err(|_| "journal: bad moved")?,
                        bytes: b.parse().map_err(|_| "journal: bad moved")?,
                    });
                }
                "done" => done = Some(v.parse::<usize>().map_err(|_| "journal: bad done")?),
                "steps" => nsteps = Some(v.parse::<usize>().map_err(|_| "journal: bad steps")?),
                _ => {
                    if let Some(i) = k.strip_prefix('s').and_then(|r| r.parse::<usize>().ok()) {
                        raw.push((i, v.to_string()));
                    }
                }
            }
        }
        let (Some(disk), Some(disk_guid), Some(stage), Some(stage_id), Some(moved), Some(done), Some(nsteps)) = (disk, disk_guid, stage, stage_id, moved, done, nsteps) else {
            return Err("journal: missing field".into());
        };
        if stage.is_empty() || nsteps == 0 || raw.len() != nsteps || done > nsteps {
            return Err("journal: inconsistent step count".into());
        }
        raw.sort_by_key(|(i, _)| *i);
        if raw.iter().enumerate().any(|(n, (i, _))| n != *i) {
            return Err("journal: steps out of order".into());
        }
        let steps = raw.iter().map(|(_, v)| parse_step(v)).collect::<Result<Vec<_>, _>>()?;
        let proof = proof.ok_or("missing staging proof; resume legacy operations with the original version")?;
        Ok(Journal { disk, disk_guid, stage, stage_id, proof, moved, steps, done })
    }
}

// --- run

/// Host operations: the file system work goes through `fs` over `root` paths
/// (`\\?\Volume{...}` on Windows — the volumes need no letters); `cluster_of`
/// and `format` are the partition-table-free volume ops.
pub trait Ops {
    fn layout(&self) -> Result<Layout, String>;
    /// The volume's root as `fs` paths take it.
    fn root(&self, part: &Guid) -> Result<String, String>;
    fn fs(&mut self) -> &mut dyn Fs;
    fn is_raw(&self, part: &Guid) -> bool;
    /// The cluster size the volume's NTFS boot sector reports; an error is
    /// fine (a crash mid-format leaves a volume with no readable BPB).
    fn cluster_of(&self, part: &Guid) -> Result<u64, String>;
    /// Quick-format the volume as NTFS at `cluster`, label `label`, keeping the
    /// GPT entry and drive letters. Must succeed when the volume is already
    /// formatted or left RAW by an earlier crash.
    fn format(&mut self, part: &Guid, cluster: u64, label: &str) -> Result<(), String>;
}

/// Crash injection for the tests and `--crash-after`: stop just before the Nth
/// step (1-based).
#[derive(Clone, Copy, Debug, Default)]
pub struct Crash {
    pub step: Option<u64>,
}

pub fn validate(j: &Journal, l: &Layout) -> Result<(), String> {
    if l.disk_guid != j.disk_guid {
        return Err("journal's disk GUID does not match; refusing".into());
    }
    for s in j.steps.iter().skip(j.done) {
        let part = match s {
            Step::Stage { part } | Step::Format { part, .. } | Step::Restore { part } => part,
        };
        if l.find_id(part).is_none() {
            return Err(format!("journal's partition {part} is gone"));
        }
    }
    Ok(())
}

/// Runs the journal's remaining steps. `on_step(n, step)` fires before each
/// step (1-based n); `on_progress(done, total)` during a file move.
pub fn run<S: Store, O: Ops>(
    store: &mut S,
    ops: &mut O,
    mut j: Journal,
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
        run_step(store, ops, &mut j, &step, on_progress)?;
        j.done += 1;
        // moved (from a Stage step) and done land in the same durable write
        store.save(&j)?;
    }
    crate::stage::cleanup(ops.fs(), &j.stage, j.stage_id)?;
    store.remove()
}

fn tally_root(fs: &mut dyn Fs, root: &str) -> Result<Tally, String> {
    Ok(fmove::tally(&fs.walk(root, &[STAGE_MARKER])?))
}

use crate::stage::MARKER as STAGE_MARKER;

#[cfg(test)]
fn marker_path(stage: &str) -> String {
    fmove::join(stage, STAGE_MARKER)
}

fn run_step<S: Store, O: Ops>(store: &mut S, ops: &mut O, j: &mut Journal, step: &Step, on_progress: &mut dyn FnMut(Tally, Tally)) -> Result<(), String> {
    match step {
        Step::Stage { part } => {
            let pr = ops.root(part)?;
            let total = fmove::tally(&ops.fs().walk(&pr, crate::splitmerge::ROOT_SKIP)?);
            let fs = ops.fs();
            crate::stage::claim(fs, &j.stage, j.stage_id, &j.proof)?;
            if j.proof.digest.is_empty() {
                j.proof.digest = crate::stage::digest(fs, &pr, crate::splitmerge::ROOT_SKIP, Some(&j.stage))?;
                store.save(j)?;
            }
            fmove::move_tree(fs, &pr, &j.stage, crate::splitmerge::ROOT_SKIP, false, &mut |t| on_progress(t, total))?;
            // what the stage folder holds now — the Format step re-verifies
            // this before it touches the volume
            j.moved = tally_root(ops.fs(), &j.stage)?;
            Ok(())
        }
        Step::Format { part, cluster, label } => {
            crate::stage::check(ops.fs(), &j.stage, j.stage_id)?;
            let staged = tally_root(ops.fs(), &j.stage).map_err(|e| format!("cannot read the stage folder ({e}); refusing to format"))?;
            if staged != j.moved {
                return Err(format!(
                    "the stage folder is not complete ({} files {} bytes, expected {} files {} bytes); refusing to format",
                    staged.files, staged.bytes, j.moved.files, j.moved.bytes
                ));
            }
            let current = ops.cluster_of(part);
            match &current {
                Ok(c) if c == cluster && j.proof.formatting => Ok(()), // an earlier run already formatted
                _ => {
                    if !j.proof.digest.is_empty() {
                        crate::stage::verify(ops.fs(), &j.stage, true, &j.proof)?;
                    }
                    // An interrupted format can leave a RAW volume. The
                    // durable intent alone never excuses a failed listing on
                    // a readable filesystem.
                    let pr = ops.root(part)?;
                    match ops.fs().walk(&pr, crate::splitmerge::ROOT_SKIP) {
                        Ok(left) => {
                            if let Some(e) = left.first() {
                                return Err(format!("refusing to format: {} is still on the volume", fmove::join(&pr, &e.rel)));
                            }
                        }
                        Err(_) if j.proof.formatting && current.is_err() && ops.is_raw(part) => {}
                        Err(e) => return Err(format!("cannot read the source volume ({e}); refusing to format")),
                    }
                    if j.proof.digest.is_empty() {
                        return Err("no staged content digest; refusing to format".into());
                    }
                    j.proof.formatting = true;
                    store.save(j)?;
                    ops.format(part, *cluster, label)?;
                    match ops.cluster_of(part) {
                        Ok(c) if c == *cluster => Ok(()),
                        other => Err(format!("formatted, but the volume reports {:?} bytes/cluster", other.ok())),
                    }
                }
            }
        }
        Step::Restore { part } => {
            let pr = ops.root(part)?;
            let fs = ops.fs();
            crate::stage::check(fs, &j.stage, j.stage_id)
                .map_err(|e| format!("restore incomplete: {e}"))?;
            let total = fmove::tally(&fs.walk(&j.stage, &[STAGE_MARKER])?);
            fmove::move_tree(fs, &j.stage, &pr, &[STAGE_MARKER], false, &mut |t| on_progress(t, total))?;
            crate::stage::verify(fs, &pr, false, &j.proof)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fmove::mem::{MemFs, Node, CRASH};
    use std::collections::HashMap;

    fn g(n: u8) -> Guid {
        let mut b = [0u8; 16];
        b[0] = n;
        b[15] = 0x5a;
        Guid(b)
    }

    fn part(number: u32, start: u64, length: u64, id: Guid) -> Part {
        Part { number, start, length, ptype: guid::BASIC_DATA, id }
    }

    fn root_of(g: &Guid) -> String {
        format!("V{g}")
    }

    fn host() -> Host {
        Host {
            fs: Some("NTFS".into()),
            cur_cluster: Some(4096),
            stage_same: Some(false),
            stage_fs: Some("NTFS".into()),
            stage_free: Some(100 * MIB),
            stage_cluster: 4096,
            used: Tally { files: 3, bytes: 10 * MIB },
            problems: 0,
        }
    }

    fn layout() -> Layout {
        Layout { disk_guid: g(9), usable_start: MIB, usable_end: 100 * MIB, parts: vec![part(1, MIB, 40 * MIB, g(1))] }
    }

    #[test]
    fn plan_ok_and_steps() {
        let p = plan(&layout(), 1, &host(), 65536, "Q:\\stage", "Data");
        assert!(p.ok(), "{:?}", p.checks);
        assert_eq!(
            p.steps,
            vec![
                Step::Stage { part: g(1) },
                Step::Format { part: g(1), cluster: 65536, label: "Data".into() },
                Step::Restore { part: g(1) }
            ]
        );
    }

    #[test]
    fn plan_refusals() {
        let l = layout();
        assert!(!plan(&l, 7, &host(), 65536, "Q:\\s", "").ok(), "part gone");
        for (cluster, why) in [(0u64, "below"), (4097, "not a power of two"), (256, "small"), (128 << 10, "big")] {
            assert!(!plan(&l, 1, &host(), cluster, "Q:\\s", "").ok(), "{why}");
        }
        let mut h = host();
        h.cur_cluster = Some(65536);
        assert!(!plan(&l, 1, &h, 65536, "Q:\\s", "").ok(), "same size");
        let mut h = host();
        h.cur_cluster = None;
        assert!(!plan(&l, 1, &h, 65536, "Q:\\s", "").ok(), "unknown cluster");
        let mut h = host();
        h.fs = Some("FAT32".into());
        assert!(!plan(&l, 1, &h, 65536, "Q:\\s", "").ok(), "FAT32");
        let mut h = host();
        h.stage_same = Some(true);
        assert!(!plan(&l, 1, &h, 65536, "V:\\s", "").ok(), "stage on self");
        let mut h = host();
        h.stage_same = None;
        assert!(!plan(&l, 1, &h, 65536, "Q:\\s", "").ok(), "stage unknown");
        let mut h = host();
        h.stage_fs = Some("exFAT".into());
        assert!(!plan(&l, 1, &h, 65536, "Q:\\s", "").ok(), "stage exFAT");
        let mut h = host();
        h.stage_free = Some(1);
        assert!(!plan(&l, 1, &h, 65536, "Q:\\s", "").ok(), "no space");
        let mut h = host();
        h.stage_free = None;
        assert!(!plan(&l, 1, &h, 65536, "Q:\\s", "").ok(), "space unknown");
        let mut h = host();
        h.problems = 2;
        assert!(!plan(&l, 1, &h, 65536, "Q:\\s", "").ok(), "problems");
        let mut esp = l.clone();
        esp.parts[0].ptype = guid::EFI;
        assert!(!plan(&esp, 1, &host(), 65536, "Q:\\s", "").ok(), "ESP");
    }

    // --- crash-safety over an in-memory world

    #[derive(Clone, Debug)]
    struct World {
        l: Layout,
        fs: MemFs,
        cluster: HashMap<Guid, Option<u64>>,
        /// fail the op with this index (a crash inside the host call)
        crash_op: Option<usize>,
        ops: usize,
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
        fn root(&self, part: &Guid) -> Result<String, String> {
            Ok(root_of(part))
        }
        fn fs(&mut self) -> &mut dyn Fs {
            &mut self.fs
        }
        fn is_raw(&self, part: &Guid) -> bool { self.cluster.get(part) == Some(&None) }
        fn cluster_of(&self, part: &Guid) -> Result<u64, String> {
            self.cluster.get(part).and_then(|c| *c).ok_or_else(|| "no readable BPB".into())
        }
        fn format(&mut self, part: &Guid, cluster: u64, _label: &str) -> Result<(), String> {
            // a crash mid-format leaves a RAW volume: no files, no BPB
            self.tick()?;
            self.cluster.insert(*part, None);
            let pre = root_of(part);
            self.fs.nodes.retain(|k, _| !(k == &pre || k.starts_with(&format!("{pre}\\"))));
            self.tick()?;
            self.fs.nodes.insert(pre.clone(), Node::Dir);
            self.cluster.insert(*part, Some(cluster));
            Ok(())
        }
    }

    #[derive(Default)]
    struct Store {
        saved: Option<Journal>,
        removed: bool,
    }
    impl super::Store for Store {
        fn save(&mut self, j: &Journal) -> Result<(), String> {
            self.saved = Some(Journal::from_text(&j.to_text())?);
            Ok(())
        }
        fn remove(&mut self) -> Result<(), String> {
            self.removed = true;
            Ok(())
        }
    }

    fn world() -> World {
        let a = g(1);
        let ra = root_of(&a);
        let mut fs = MemFs::default();
        fs.nodes.insert("Q:".into(), Node::Dir);
        for (k, v) in [
            (ra.clone(), None),
            (format!("{ra}\\System Volume Information"), None),
            (format!("{ra}\\dir"), None),
            (format!("{ra}\\dir\\a.txt"), Some(vec![1u8; 500])),
            (format!("{ra}\\b.bin"), Some(vec![2u8; 9000])),
            (format!("{ra}\\写真.dat"), Some(vec![3u8; 70])),
        ] {
            fs.nodes.insert(k, v.map(Node::File).unwrap_or(Node::Dir));
        }
        World { l: layout(), fs, cluster: HashMap::from([(a, Some(4096))]), crash_op: None, ops: 0 }
    }

    const STAGE: &str = "Q:\\dm-stage";

    fn journal() -> Journal {
        Journal {
            disk: 1,
            disk_guid: g(9),
            stage: STAGE.into(),
            stage_id: g(7),
            proof: crate::stage::Proof::default(),
            moved: Tally::default(),
            steps: steps(g(1), 65536, "Data"),
            done: 0,
        }
    }

    fn own_stage(w: &mut World, j: &Journal) {
        w.fs.nodes.insert(j.stage.clone(), Node::Dir);
        w.fs.nodes.insert(marker_path(&j.stage), Node::File(j.stage_id.to_string().into_bytes()));
    }

    /// Every file is whole somewhere: on the volume, in the stage folder, or
    /// (mid-move) .dm-partial on the stage. Never "nowhere".
    fn assert_no_loss(w: &World) {
        let pre = root_of(&g(1));
        for name in ["dir\\a.txt", "b.bin", "写真.dat"] {
            let on_p = w.fs.nodes.contains_key(&format!("{pre}\\{name}"));
            let on_stage = w.fs.nodes.contains_key(&format!("{STAGE}\\{name}")) || w.fs.nodes.contains_key(&format!("{STAGE}\\{name}{}", fmove::PARTIAL));
            assert!(on_p || on_stage, "{name} is nowhere: {w:?}");
        }
    }

    #[test]
    fn run_moves_out_formats_and_back() {
        let mut w = world();
        let mut st = Store::default();
        let mut seen = Vec::new();
        run(&mut st, &mut w, journal(), Crash::default(), &mut |n, s| seen.push((n, s.clone())), &mut |_, _| {}).unwrap();
        assert!(st.removed);
        assert_eq!(seen.iter().map(|(n, _)| *n).collect::<Vec<_>>(), [1, 2, 3]);
        assert_eq!(w.cluster[&g(1)], Some(65536));
        let ra = root_of(&g(1));
        assert_eq!(w.fs.nodes.get(&format!("{ra}\\dir\\a.txt")), Some(&Node::File(vec![1u8; 500])));
        assert!(!w.fs.nodes.contains_key(STAGE), "stage folder removed");
        assert!(w.fs.nodes.contains_key(&format!("{ra}\\写真.dat")));
    }

    #[test]
    fn survives_a_crash_anywhere() {
        let base = world();
        // the destination world every crash+resume run must reach
        let mut want = base.clone();
        run(&mut Store::default(), &mut want, journal(), Crash::default(), &mut |_, _| {}, &mut |_, _| {}).unwrap();
        let mut k = 1;
        let mut finished = [false, false];
        while !(finished[0] && finished[1]) {
            for fs_crash in [false, true] {
                let mut w = base.clone();
                if fs_crash { w.fs.budget = Some(k - 1) } else { w.crash_op = Some(k) }
                let mut st = Store::default();
                let j = journal();
                let r = run(&mut st, &mut w, j, Crash::default(), &mut |_, _| {}, &mut |_, _| {});
                assert_no_loss(&w);
                if r.is_ok() {
                    finished[fs_crash as usize] = true;
                    continue;
                }
                assert_eq!(r.unwrap_err(), CRASH, "k={k} fs={fs_crash}");
                w.crash_op = None;
                w.fs.budget = None;
                let j = st.saved.clone().unwrap_or_else(journal);
                let r = run(&mut st, &mut w, j, Crash::default(), &mut |_, _| {}, &mut |_, _| {});
                assert_no_loss(&w);
                r.unwrap_or_else(|e| panic!("k={k} fs={fs_crash}: {e}"));
                assert!(st.removed, "k={k} fs={fs_crash}");
                assert_eq!(w.fs.nodes, want.fs.nodes, "k={k} fs={fs_crash}");
                assert_eq!(w.cluster[&g(1)], Some(65536), "k={k} fs={fs_crash}");
            }
            k += 1;
        }
        assert!(k > 2);
    }

    #[test]
    fn format_refuses_a_damaged_stage() {
        // stage holds only part of the tally when Format runs: refuse
        let mut w = world();
        let mut j = journal();
        j.done = 1;
        j.moved = Tally { files: 3, bytes: 9570 };
        // a run that skipped Stage (hand-made journal): nothing was staged
        let e = run(&mut Store::default(), &mut w, j.clone(), Crash::default(), &mut |_, _| {}, &mut |_, _| {}).unwrap_err();
        assert!(e.contains("cannot read the stage folder"), "{e}");
        assert_eq!(w.cluster[&g(1)], Some(4096), "the volume is untouched");
        // a stage folder that only half-filled refuses too
        own_stage(&mut w, &j);
        let e = run(&mut Store::default(), &mut w, j.clone(), Crash::default(), &mut |_, _| {}, &mut |_, _| {}).unwrap_err();
        assert!(e.contains("not complete"), "{e}");
        assert_eq!(w.cluster[&g(1)], Some(4096));
        // a hand-made journal claiming 0 moved files formats an un-staged
        // volume only if the stage is genuinely empty... but P still holds
        // files, which the walk check refuses
        j.moved = Tally::default();
        own_stage(&mut w, &j);
        let e = run(&mut Store::default(), &mut w, j, Crash::default(), &mut |_, _| {}, &mut |_, _| {}).unwrap_err();
        assert!(e.contains("still on the volume"), "{e}");
        assert_eq!(w.cluster[&g(1)], Some(4096));
    }

    #[test]
    fn refuses_foreign_stage_and_never_formats_on_unreadable_source() {
        let mut w = world();
        let j = journal();
        w.fs.nodes.insert(STAGE.into(), Node::Dir);
        w.fs.nodes.insert(marker_path(STAGE), Node::File(b"someone-else".to_vec()));
        let e = run(&mut Store::default(), &mut w, j.clone(), Crash::default(), &mut |_, _| {}, &mut |_, _| {}).unwrap_err();
        assert!(e.contains("another run"), "{e}");
        assert!(w.fs.nodes.contains_key(&format!("{}\\b.bin", root_of(&g(1)))));

        let mut w = world();
        let mut j = j;
        j.done = 1;
        own_stage(&mut w, &j);
        w.fs.nodes.remove(&root_of(&g(1)));
        let e = run(&mut Store::default(), &mut w, j, Crash::default(), &mut |_, _| {}, &mut |_, _| {}).unwrap_err();
        assert!(e.contains("cannot read the source volume"), "{e}");
        assert_eq!(w.cluster[&g(1)], Some(4096));
    }

    #[test]
    fn missing_stage_needs_the_complete_restored_tally() {
        let mut w = world();
        let mut j = journal();
        j.done = 2;
        j.moved = Tally { files: 3, bytes: 9570 };
        w.fs.nodes.retain(|k, _| !k.starts_with(&format!("{}\\", root_of(&g(1)))) || k.ends_with("b.bin"));
        let e = run(&mut Store::default(), &mut w, j, Crash::default(), &mut |_, _| {}, &mut |_, _| {}).unwrap_err();
        assert!(e.contains("incomplete"), "{e}");
    }

    #[test]
    fn foreign_files_links_and_same_length_corruption_stay_detectable() {
        for node in [Node::Link("other".into()), Node::File(vec![9; 4])] {
            let mut w = world();
            w.fs.nodes.insert(STAGE.into(), Node::Dir);
            w.fs.nodes.insert(format!("{STAGE}\\b.bin.dm-partial"), node);
            let before = w.fs.nodes.clone();
            assert!(run(&mut Store::default(), &mut w, journal(), Crash::default(), &mut |_, _| {}, &mut |_, _| {}).is_err());
            assert_eq!(w.fs.nodes, before);
        }
        for before in [2, 3] {
            let mut w = world();
            let mut st = Store::default();
            assert!(run(&mut st, &mut w, journal(), Crash { step: Some(before) }, &mut |_, _| {}, &mut |_, _| {}).is_err());
            let saved = Journal::from_text(&st.saved.as_ref().unwrap().to_text()).unwrap();
            w.fs.nodes.insert(format!("{STAGE}\\b.bin"), Node::File(vec![0; 9000]));
            assert!(run(&mut st, &mut w, saved, Crash::default(), &mut |_, _| {}, &mut |_, _| {}).is_err());
            assert!(!st.removed && w.fs.nodes.contains_key(&marker_path(STAGE)));
            if before == 2 {
                assert_eq!(w.cluster[&g(1)], Some(4096));
            }
        }
    }

    #[test]
    fn journal_roundtrip_and_refusals() {
        let j = journal();
        let j = Journal { moved: Tally { files: 7, bytes: 100 }, done: 2, ..j };
        assert_eq!(Journal::from_text(&j.to_text()).unwrap(), j);
        let text = j.to_text();
        for (from, to) in [
            ("kind=recluster", "kind=split"),
            ("done=2", "done=9"),
            ("steps=3", "steps=2"),
            ("stage=", "stage=0"),
            ("format:", "format:x"),
            (":65536:", ":1234:"),
            ("moved=7:100", "moved=7"),
        ] {
            assert!(Journal::from_text(&text.replace(from, to)).is_err(), "{from} -> {to}");
        }
        assert!(Journal::from_text(&text.replace("s2=", "s5=")).is_err());
    }

    #[test]
    fn validate_checks_disk_and_parts() {
        let j = journal();
        assert!(validate(&j, &layout()).is_ok());
        let mut other = layout();
        other.disk_guid = g(8);
        assert!(validate(&j, &other).is_err());
        let mut gone = layout();
        gone.parts.clear();
        assert!(validate(&j, &gone).is_err());
    }
}
