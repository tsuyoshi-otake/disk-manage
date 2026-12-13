//! Planning for `partmove fsconvert` (#82): which partitions may be converted
//! FAT/FAT32 -> NTFS in place by Windows' own `convert <X>: /fs:ntfs /x`, and how
//! much headroom the NTFS metadata needs. The convert run itself is main.rs'
//! (a Windows child process over a drive letter); everything decidable — the
//! filesystem rule, the letter requirement, the free-space estimate, the dirty
//! flag — is pure here and tested without Win32.
//!
//! NTFS -> FAT32 has no in-place converter: it is the `recluster` pattern —
//! every file moves to a verified stage folder on another NTFS volume, the
//! volume is reformatted as FAT32 (same GPT entry, label and letters), and
//! the files move back. FAT32 cannot hold what NTFS can: a file over 4 GiB
//! refuses outright, and alternate streams, non-default ACLs, hard links,
//! junctions, EFS, compression and sparse attributes are lost — the plan
//! refuses unless `--accept-loss` passes, and the drop set goes in the
//! `kind=fsconvert` journal so a resumed run drops the same entries.

use crate::alloc::{Check, Status, MIB};
use crate::engine::Layout;
#[cfg(test)]
use crate::engine::Part;
use crate::fmove::{self, Fs, Tally};
use crate::guid::{self, Guid};
use crate::lang::t;
use crate::tr;
use std::collections::BTreeSet;
use std::fmt::Write as _;

/// The floor of the free-space estimate: convert needs room for the MFT and
/// the other NTFS metadata; a small volume still needs this much slack.
pub const MIN_NEED: u64 = 50 << 20;

/// Estimated free bytes a FAT->NTFS conversion needs on the volume, over what
/// the files already use: ~1% of the used bytes, at least [MIN_NEED].
/// (Microsoft only documents "enough"; convert measures again and refuses on
/// its own when it is short, so a wrong estimate fails safe on its side.)
pub fn need_bytes(used: u64) -> u64 {
    (used / 100).max(MIN_NEED)
}

/// Host facts the pure checks need; the CLI collects them once the partition
/// is found. Unknowns never upgrade a check — an unqueryable dirty flag or
/// free-space figure is a warning, not silence.
#[derive(Clone, Debug)]
pub struct Host {
    /// filesystem name of the volume on the partition ("FAT32", "NTFS", …);
    /// None: no volume covers it or it cannot be queried (RAW, dismounted)
    pub fs: Option<String>,
    /// the volume's first drive letter — the only target `convert` accepts;
    /// None when it has none (a GUID path is not a letter)
    pub letter: Option<String>,
    /// (total, free) bytes of the volume; None when it could not be measured
    pub space: Option<(u64, u64)>,
    /// the volume's dirty flag (FSCTL_IS_VOLUME_DIRTY); None: cannot be read
    pub dirty: Option<bool>,
}

/// The volume-level checks on top of the partition's own ([crate::check::plan])
/// and `partops::protect_checks` (running Windows, ESP/MSR/recovery, BitLocker,
/// pagefile): the filesystem must be FAT or FAT32 — NTFS needs nothing and the
/// others have no converter — the volume must have a drive letter, hold enough
/// free space for the NTFS metadata, and not be dirty.
pub fn host_checks(num: u32, h: &Host) -> Vec<Check> {
    use crate::lang::t;
    let mut v = Vec::new();
    match h.fs.as_deref() {
        Some("FAT" | "FAT32") => v.push(Check::new(
            "fs",
            Status::Ok,
            t("ファイルシステム", "Filesystem"),
            crate::tr!("#{}: {}", "#{}: {}", num, h.fs.as_deref().unwrap_or_default()),
        )),
        Some("NTFS") => v.push(Check::new(
            "fs",
            Status::Fail,
            t("ファイルシステム", "Filesystem"),
            crate::tr!("#{num} はすでに NTFS です。変換する必要がありません", "#{num} is already NTFS; there is nothing to convert"),
        )),
        f => v.push(
            Check::new(
                "fs",
                Status::Fail,
                t("ファイルシステム", "Filesystem"),
                crate::tr!(
                    "#{num} は {} です。convert が扱えるのは FAT / FAT32 だけです",
                    "#{num} is {}; convert only handles FAT / FAT32",
                    f.unwrap_or(t("ボリュームのないパーティション", "a partition with no volume"))
                ),
            )
            .fix(t(
                "exFAT や ReFS から NTFS への変換は、別パーティションへの検証つきコピー方式として今後対応予定です",
                "converting exFAT or ReFS to NTFS is planned as a later stage (a verified copy onto another partition)",
            )),
        ),
    }
    match &h.letter {
        Some(l) => v.push(Check::new(
            "letter",
            Status::Ok,
            t("ドライブ文字", "Drive letter"),
            crate::tr!("{l} で convert が開けます", "convert can open it as {l}"),
        )),
        None => v.push(
            Check::new(
                "letter",
                Status::Fail,
                t("ドライブ文字", "Drive letter"),
                t("ドライブ文字がありません。convert はドライブ文字でしかボリュームを指定できません", "the volume has no drive letter; convert only takes a letter"),
            )
            .fix(t(
                "ドライブ文字を割り当ててください (partmove letter <ディスク> <パーティション> --set <文字>)",
                "assign it a drive letter (partmove letter <disk#> <part#> --set <X>)",
            )),
        ),
    }
    match h.space {
        Some((total, free)) => {
            let need = need_bytes(total.saturating_sub(free));
            if free >= need {
                v.push(Check::new(
                    "space",
                    Status::Ok,
                    t("空き容量", "Free space"),
                    crate::tr!("空き {} (NTFS メタデータの目安 {} 以上)", "{} free (needs ~{} for the NTFS metadata)", crate::partops::mib(free), crate::partops::mib(need)),
                ));
            } else {
                v.push(
                    Check::new(
                        "space",
                        Status::Fail,
                        t("空き容量", "Free space"),
                        crate::tr!(
                            "空きが {} しかありません。NTFS メタデータ用に約 {} 必要です",
                            "only {} free; the NTFS metadata needs about {}",
                            crate::partops::mib(free),
                            crate::partops::mib(need)
                        ),
                    )
                    .fix(t(
                        "ファイルを減らすか、パーティションを拡張して空きを増やしてください (partmove resize <ディスク> <パーティション> --size <大きさ>)",
                        "free up space or grow the partition (partmove resize <disk#> <part#> --size <n>)",
                    )),
                );
            }
        }
        None => v.push(Check::new(
            "space",
            Status::Warn,
            t("空き容量", "Free space"),
            t("空き容量を測れませんでした。convert 自身も足りなければ拒否します", "could not measure the free space; convert refuses on its own when short"),
        )),
    }
    match h.dirty {
        Some(false) => v.push(Check::new(
            "dirty",
            Status::Ok,
            t("ダーティフラグ", "Dirty flag"),
            t("ボリュームはクリーンです", "the volume is clean"),
        )),
        Some(true) => v.push(
            Check::new(
                "dirty",
                Status::Warn,
                t("ダーティフラグ", "Dirty flag"),
                t("ボリュームがダーティです。異常終了かエラーの跡があります", "the volume is dirty — an unclean shutdown or an earlier error"),
            )
            .fix(t(
                "先に partmove check <ディスク> <パーティション> --repair で修復してください",
                "run partmove check <disk#> <part#> --repair first",
            )),
        ),
        None => v.push(Check::new(
            "dirty",
            Status::Warn,
            t("ダーティフラグ", "Dirty flag"),
            t("ダーティフラグを読めませんでした", "could not read the dirty flag"),
        )),
    }
    v
}

// ---- NTFS -> FAT32: the staged conversion (#82, stage 2) ----

/// fmifs' FAT32 ceiling: FormatEx refuses a volume bigger than this.
pub const MAX_FAT32_VOLUME: u64 = 32 << 30;
/// A FAT32 volume needs at least 65525 clusters; with the smallest cluster it
/// can pick, this is the smallest volume it can build.
pub const MIN_FAT32_VOLUME: u64 = 65525 * 512;
/// A FAT32 directory entry's size field is u32 — a file cannot be bigger.
pub const MAX_FAT32_FILE: u64 = u32::MAX as u64;
/// One FAT32 long-name component, in UTF-16 units.
const MAX_COMPONENT: usize = 255;
/// The whole relative path: past MAX_PATH-1 many FAT-era tools misbehave.
const MAX_REL_PATH: usize = 259;

/// Why an entry cannot reach FAT32 with everything it has on NTFS.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum FatKind {
    /// file over 4 GiB — refuses the whole run, even with --accept-loss
    TooBig,
    /// a name FAT cannot hold (reserved character or device name, trailing
    /// dot or space, component over 255 UTF-16 units)
    BadName,
    /// the relative path is past the FAT limit
    LongPath,
    /// alternate data streams are lost (the file itself converts)
    AltStreams,
    /// a non-default ACL is lost (the file itself converts)
    Acl,
    /// each name gets its own copy — the link breaks (the data converts)
    HardLink,
    /// a junction or symlink: dropped, FAT has no links
    Link,
    /// EFS-encrypted: unreadable as plaintext, the file is dropped
    Efs,
    /// the compression attribute is lost (the data converts)
    Compressed,
    /// the sparse attribute is lost — the data materializes in full
    Sparse,
}

impl FatKind {
    /// English machine-ish name, for JSON `why` and the journal.
    pub fn name(&self) -> &'static str {
        match self {
            FatKind::TooBig => "over 4 GiB",
            FatKind::BadName => "name FAT cannot hold",
            FatKind::LongPath => "path too long",
            FatKind::AltStreams => "alternate streams",
            FatKind::Acl => "non-default ACL",
            FatKind::HardLink => "hard link",
            FatKind::Link => "junction/symlink",
            FatKind::Efs => "EFS-encrypted",
            FatKind::Compressed => "compressed",
            FatKind::Sparse => "sparse",
        }
    }
}

/// One entry the conversion loses or drops (the pre-scan lists every one).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FatProblem {
    /// the path relative to the volume root, `\`-separated
    pub rel: String,
    pub kind: FatKind,
}

/// `None` when `name` is a legal FAT file/directory name.
pub fn fat_name_bad(name: &str) -> Option<&'static str> {
    if name.is_empty() {
        return Some("empty name");
    }
    if name.encode_utf16().count() > MAX_COMPONENT {
        return Some("name over 255 characters");
    }
    if name.ends_with([' ', '.']) {
        return Some("ends with a space or a dot");
    }
    for c in name.chars() {
        if c < ' ' || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') {
            return Some("has a character FAT forbids");
        }
    }
    // a device name is reserved, extension or not: CON and CON.txt alike
    let base = name.split('.').next().unwrap_or("");
    if matches!(
        base.to_ascii_uppercase().as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "COM1" | "COM2" | "COM3" | "COM4" | "COM5" | "COM6" | "COM7" | "COM8" | "COM9" | "LPT1" | "LPT2"
            | "LPT3" | "LPT4" | "LPT5" | "LPT6" | "LPT7" | "LPT8" | "LPT9"
    ) {
        return Some("a reserved device name");
    }
    None
}

/// `None` when every component of `rel` is legal and the whole path is short
/// enough. The same check `winfs::scan_fat` and the runtime `carries` share.
pub fn fat_path_bad(rel: &str) -> Option<&'static str> {
    for comp in rel.split('\\') {
        if let Some(w) = fat_name_bad(comp) {
            return Some(w);
        }
    }
    if rel.encode_utf16().count() > MAX_REL_PATH {
        return Some("path too long");
    }
    None
}

/// The rels that cannot reach FAT32 at all — they are dropped at the stage
/// (the source is removed: the accepted loss), lowercase for matching.
pub fn drop_set(losses: &[FatProblem]) -> BTreeSet<String> {
    losses
        .iter()
        .filter(|p| matches!(p.kind, FatKind::BadName | FatKind::LongPath | FatKind::Link | FatKind::Efs))
        .map(|p| p.rel.to_lowercase())
        .collect()
}

/// `rel` or one of its ancestors is in the drop set.
pub fn drop_covers(set: &BTreeSet<String>, rel: &str) -> bool {
    let mut p = rel.to_lowercase();
    loop {
        if set.contains(&p) {
            return true;
        }
        let Some((a, _)) = p.rsplit_once('\\') else { return false };
        p = a.to_string();
    }
}

/// Facts the host measured (src/main.rs) for the NTFS -> FAT32 plan.
/// Option fields fail closed.
#[derive(Clone, Debug)]
pub struct FatHost {
    /// the volume's file system — must be "NTFS"
    pub fs: Option<String>,
    /// the --stage folder sits on the same volume as the partition
    pub stage_same: Option<bool>,
    /// the stage volume's file system (NTFS: the backup keeps streams/ACLs)
    pub stage_fs: Option<String>,
    /// bytes free for this caller on the stage volume
    pub stage_free: Option<u64>,
    /// the stage volume's cluster size (for the space estimate)
    pub stage_cluster: u64,
    /// what the stage will hold: the scan minus the drop set
    pub used: Tally,
    /// fatal move problems (open files, unsupported reparse points)
    pub problems: usize,
    /// files over 4 GiB — refuse even with --accept-loss
    pub big: usize,
    /// every accept-loss item the scan found
    pub losses: Vec<FatProblem>,
    /// --accept-loss passed: the listed losses are accepted
    pub accept_loss: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FcStep {
    /// move the whole volume root into the journal's stage folder
    Stage { part: Guid },
    /// quick-format the volume as FAT32, label `label`
    Format { part: Guid, label: String },
    /// move the stage folder's contents back onto the volume, then remove it
    Restore { part: Guid },
}

fn fc_steps(part: Guid, label: &str) -> Vec<FcStep> {
    vec![
        FcStep::Stage { part },
        FcStep::Format { part, label: label.to_string() },
        FcStep::Restore { part },
    ]
}

#[derive(Clone, Debug)]
pub struct FatPlan {
    pub disk_guid: Guid,
    pub steps: Vec<FcStep>,
    pub checks: Vec<Check>,
    /// what the stage will hold (the scan minus the drop set)
    pub total: Tally,
    /// lowercase rels `carries` drops — goes in the journal
    pub drops: Vec<String>,
}

impl FatPlan {
    pub fn ok(&self) -> bool {
        self.checks.iter().all(|c| c.status != Status::Fail)
    }
}

fn fat_fail(checks: &mut Vec<Check>, id: &'static str, name: &str, detail: String) {
    checks.push(Check::new(id, Status::Fail, name, detail));
}

/// The NTFS -> FAT32 plan for partition `num`: files through `stage`, the
/// volume keeps `label`. Same refusal matrix as `recluster` plus the FAT
/// rules: the volume must fit FormatEx's FAT32 range, nothing over 4 GiB,
/// and the listed losses need `--accept-loss`.
pub fn fat32_plan(l: &Layout, num: u32, h: &FatHost, stage: &str, label: &str) -> FatPlan {
    let mut checks = Vec::new();
    let drops: Vec<String> = drop_set(&h.losses).into_iter().collect();
    let Some(p) = l.find_num(num) else {
        fat_fail(&mut checks, "part", t("パーティション", "Partition"), "partition not found".into());
        return FatPlan { disk_guid: l.disk_guid, steps: Vec::new(), checks, total: h.used, drops };
    };
    if p.ptype == guid::BASIC_DATA {
        checks.push(Check::new("kind", Status::Ok, t("種類", "Kind"), format!("#{num}: basic data")));
    } else {
        checks.push(
            Check::new("kind", Status::Fail, t("種類", "Kind"), tr!("#{num} はデータ パーティションではありません", "#{num} is not a basic data partition"))
                .fix(t("データ パーティションを指定してください", "pick a data partition")),
        );
    }
    match &h.fs {
        Some(fs) if fs == "NTFS" => checks.push(Check::new("fs", Status::Ok, t("ファイルシステム", "File system"), format!("#{num}: NTFS"))),
        Some(fs) if fs == "FAT" || fs == "FAT32" => checks.push(
            Check::new("fs", Status::Fail, t("ファイルシステム", "File system"), tr!("#{num} はすでに {} です。変換する必要がありません", "#{num} is already {}; there is nothing to convert", fs)),
        ),
        other => checks.push(
            Check::new(
                "fs",
                Status::Fail,
                t("ファイルシステム", "File system"),
                tr!("#{num} は {} です", "#{num} is {}", other.clone().unwrap_or_else(|| t("ボリュームなし", "no volume").into())),
            )
            .fix(t("NTFS のパーティションだけを FAT32 に変換できます (FAT32 元なら --to ntfs です)", "only NTFS partitions can be converted to FAT32 (for FAT32, use --to ntfs)")),
        ),
    }
    if p.length > MAX_FAT32_VOLUME {
        checks.push(
            Check::new(
                "size",
                Status::Fail,
                t("ボリュームサイズ", "Volume size"),
                tr!("#{num} は {} GiB です。FormatEx は 32 GiB を超える FAT32 を作れません", "#{num} is {} GiB; FormatEx cannot build a FAT32 over 32 GiB", p.length / (1 << 30)),
            )
            .fix(t("32 GiB 以下に縮小してからやり直してください (partmove resize)", "shrink it to 32 GiB or less first (partmove resize)")),
        );
    } else if p.length < MIN_FAT32_VOLUME {
        checks.push(Check::new(
            "size",
            Status::Fail,
            t("ボリュームサイズ", "Volume size"),
            tr!("#{num} は {} MiB です。FAT32 は最低 65525 クラスタ (約 32 MiB) が必要です", "#{num} is {} MiB; FAT32 needs at least 65525 clusters (about 32 MiB)", p.length / (1 << 20)),
        ));
    } else {
        checks.push(Check::new("size", Status::Ok, t("ボリュームサイズ", "Volume size"), tr!("{} GiB — FAT32 の範囲内", "{} GiB — inside FAT32's range", p.length / (1 << 30))));
    }
    match h.stage_same {
        Some(true) => checks.push(
            Check::new("stage", Status::Fail, t("退避先", "Stage folder"), tr!("{stage} は #{num} 自身のボリューム上にあります", "{stage} is on #{num}'s own volume"))
                .fix(t("別のボリューム上のフォルダを --stage に指定してください", "pick a folder on a different volume for --stage")),
        ),
        Some(false) => {}
        None => fat_fail(&mut checks, "stage", t("退避先", "Stage folder"), tr!("{stage} がどのボリュームにあるか特定できませんでした", "cannot tell which volume holds {stage}")),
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
            .fix(t("NTFS ボリュームを指定してください (代替データストリーム・ACL を完全な形で退避するため)", "pick an NTFS volume (so the staged backup keeps alternate streams and ACLs)")),
        ),
    }
    // the stage copy costs about one cluster and one MFT record per file on top
    // of the data bytes — the same estimate merge/recluster use
    let need = h.used.bytes + h.used.files * (h.stage_cluster + 1024);
    match h.stage_free {
        Some(free) if free >= need => checks.push(Check::new("space", Status::Ok, t("退避先の空き", "Stage space"), tr!("約 {} MiB 必要 / 空き {} MiB", "about {} MiB needed / {} MiB free", need.div_ceil(MIB), free / MIB))),
        Some(free) => checks.push(
            Check::new("space", Status::Fail, t("退避先の空き", "Stage space"), tr!("#{num} のファイルに約 {} MiB 必要ですが、退避先の空きは {} MiB です", "#{num}'s files need about {} MiB but the stage volume has {} MiB free", need.div_ceil(MIB), free / MIB))
                .fix(t("退避先の空きを増やすか、別のボリュームを指定してください", "free up space on the stage volume or pick another one")),
        ),
        None => fat_fail(&mut checks, "space", t("退避先の空き", "Stage space"), tr!("{stage} の空き容量を読めませんでした", "cannot read the free space on {stage}")),
    }
    if h.problems == 0 {
        checks.push(Check::new("files", Status::Ok, t("移すファイル", "Files to move"), t("すべて移せます", "all can be moved")));
    } else {
        checks.push(
            Check::new("files", Status::Fail, t("移すファイル", "Files to move"), tr!("移せないファイルが {} 個あります", "{} files cannot be moved", h.problems))
                .fix(t("使用中のファイルは閉じてください", "close files that are in use")),
        );
    }
    if h.big > 0 {
        // refuses even with --accept-loss: a file that cannot exist on FAT32
        // at all is not a "loss", it is a conversion the run cannot finish
        checks.push(
            Check::new("big", Status::Fail, t("4 GiB を超えるファイル", "Files over 4 GiB"), tr!("4 GiB を超えるファイルが {} 個あります", "{} files are over 4 GiB", h.big))
                .fix(t("FAT32 には置けません。先に別の場所へ移してください", "they cannot exist on FAT32; move them elsewhere first")),
        );
    }
    let counts = |kind: FatKind| h.losses.iter().filter(|p| p.kind == kind).count();
    let kinds = [FatKind::AltStreams, FatKind::Acl, FatKind::HardLink, FatKind::Link, FatKind::Efs, FatKind::Compressed, FatKind::Sparse, FatKind::BadName, FatKind::LongPath];
    let summary: Vec<String> = kinds.iter().filter(|k| counts(**k) > 0).map(|k| format!("{} {}", counts(*k), k.name())).collect();
    if !summary.is_empty() {
        let status = if h.accept_loss { Status::Warn } else { Status::Fail };
        let mut c = Check::new(
            "losses",
            status,
            t("失われるもの", "What is lost"),
            tr!("FAT32 に移せないものが {} 個あります: {}", "{} items cannot convert to FAT32: {}", h.losses.len(), summary.join(", ")),
        );
        if h.accept_loss {
            c = c.fix(t("列挙したものは失われます (--accept-loss)", "the listed items are lost (--accept-loss)"));
        } else {
            c = c.fix(t("構わなければ --accept-loss を付けてください。退避・除去・代替データストリーム無しで進みます", "pass --accept-loss to proceed; the listed items are dropped or lost"));
        }
        checks.push(c);
    }
    FatPlan { disk_guid: l.disk_guid, steps: fc_steps(p.id, label), checks, total: h.used, drops }
}

// --- journal (kind=fsconvert)

/// The durable journal; `drops` are the rels the stage must skip — the
/// accepted losses, recorded so a resumed run drops the same entries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FcJournal {
    pub disk: u32,
    pub disk_guid: Guid,
    pub stage: String,
    /// Fresh per run; the marker in `stage` prevents adopting a foreign folder.
    pub stage_id: Guid,
    pub proof: crate::stage::Proof,
    pub moved: Tally,
    pub steps: Vec<FcStep>,
    pub drops: Vec<String>,
    pub done: usize,
}

pub trait FcStore {
    fn save(&mut self, j: &FcJournal) -> Result<(), String>;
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

fn fc_step_text(s: &FcStep) -> String {
    match s {
        FcStep::Stage { part } => format!("stage:{part}"),
        FcStep::Format { part, label } => format!("format:{part}:fat32:{}", hex(label)),
        FcStep::Restore { part } => format!("restore:{part}"),
    }
}

fn fc_parse_step(v: &str) -> Result<FcStep, String> {
    let f: Vec<&str> = v.split(':').collect();
    let g = |s: &str| Guid::parse(s).ok_or_else(|| "journal: bad guid".to_string());
    match f.as_slice() {
        ["stage", p] => Ok(FcStep::Stage { part: g(p)? }),
        ["format", p, "fat32", label] => Ok(FcStep::Format { part: g(p)?, label: unhex(label)? }),
        ["restore", p] => Ok(FcStep::Restore { part: g(p)? }),
        _ => Err(format!("journal: bad step {v}")),
    }
}

impl FcJournal {
    pub fn to_text(&self) -> String {
        let mut s = String::new();
        let _ = writeln!(s, "kind=fsconvert");
        let _ = writeln!(s, "disk={}", self.disk);
        let _ = writeln!(s, "disk_guid={}", self.disk_guid);
        let _ = writeln!(s, "stage={}", hex(&self.stage));
        let _ = writeln!(s, "stage_id={}", self.stage_id);
        let _ = writeln!(s, "proof={}:{}", self.proof.formatting, self.proof.digest);
        let _ = writeln!(s, "moved={}:{}", self.moved.files, self.moved.bytes);
        let _ = writeln!(s, "done={}", self.done);
        let _ = writeln!(s, "steps={}", self.steps.len());
        for (i, st) in self.steps.iter().enumerate() {
            let _ = writeln!(s, "s{i}={}", fc_step_text(st));
        }
        let _ = writeln!(s, "drops={}", self.drops.len());
        for (i, d) in self.drops.iter().enumerate() {
            let _ = writeln!(s, "d{i}={}", hex(d));
        }
        s
    }

    pub fn from_text(text: &str) -> Result<FcJournal, String> {
        let mut proof = None;
        let (mut disk, mut disk_guid, mut stage, mut stage_id, mut moved, mut done, mut nsteps, mut ndrops) =
            (None, None, None, None, None, None, None, None);
        let mut raw: Vec<(usize, String)> = Vec::new();
        let mut draw: Vec<(usize, String)> = Vec::new();
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            match k {
                "kind" => {
                    if v != "fsconvert" {
                        return Err("journal: not an fsconvert journal".into());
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
                "drops" => ndrops = Some(v.parse::<usize>().map_err(|_| "journal: bad drops")?),
                _ => {
                    if let Some(i) = k.strip_prefix('s').and_then(|r| r.parse::<usize>().ok()) {
                        raw.push((i, v.to_string()));
                    } else if let Some(i) = k.strip_prefix('d').and_then(|r| r.parse::<usize>().ok()) {
                        draw.push((i, v.to_string()));
                    }
                }
            }
        }
        let (Some(disk), Some(disk_guid), Some(stage), Some(stage_id), Some(moved), Some(done), Some(nsteps), Some(ndrops)) =
            (disk, disk_guid, stage, stage_id, moved, done, nsteps, ndrops)
        else {
            return Err("journal: missing field".into());
        };
        if stage.is_empty() || nsteps == 0 || raw.len() != nsteps || done > nsteps || draw.len() != ndrops {
            return Err("journal: inconsistent step count".into());
        }
        raw.sort_by_key(|(i, _)| *i);
        draw.sort_by_key(|(i, _)| *i);
        if raw.iter().enumerate().any(|(n, (i, _))| n != *i) || draw.iter().enumerate().any(|(n, (i, _))| n != *i) {
            return Err("journal: steps out of order".into());
        }
        let steps = raw.iter().map(|(_, v)| fc_parse_step(v)).collect::<Result<Vec<_>, _>>()?;
        let drops = draw.iter().map(|(_, v)| unhex(v)).collect::<Result<Vec<_>, _>>()?;
        let proof = proof.ok_or("missing staging proof; resume legacy operations with the original version")?;
        Ok(FcJournal { disk, disk_guid, stage, stage_id, proof, moved, steps, drops, done })
    }
}

// --- run

/// Host operations for the staged conversion — same shape as `recluster`'s:
/// `fs_of` reports the volume's filesystem name (Err is fine: a crash
/// mid-format leaves a RAW volume), `format` quick-formats it as FAT32.
pub trait FcOps {
    fn layout(&self) -> Result<Layout, String>;
    /// The volume's root as `fs` paths take it.
    fn root(&self, part: &Guid) -> Result<String, String>;
    fn fs(&mut self) -> &mut dyn Fs;
    fn is_raw(&self, part: &Guid) -> bool;
    /// The filesystem the volume reports ("NTFS", "FAT32", …); an error is
    /// fine (a crash mid-format leaves no readable filesystem).
    fn fs_of(&self, part: &Guid) -> Result<String, String>;
    /// Quick-format the volume as FAT32, label `label`, keeping the GPT
    /// entry and drive letters. Must succeed on an already formatted or RAW
    /// volume left by an earlier crash.
    fn format(&mut self, part: &Guid, label: &str) -> Result<(), String>;
}

/// Crash injection for the tests and `--crash-after`: stop just before the Nth
/// step (1-based).
#[derive(Clone, Copy, Debug, Default)]
pub struct FcCrash {
    pub step: Option<u64>,
}

pub fn fc_validate(j: &FcJournal, l: &Layout) -> Result<(), String> {
    if l.disk_guid != j.disk_guid {
        return Err("journal's disk GUID does not match; refusing".into());
    }
    for s in j.steps.iter().skip(j.done) {
        let part = match s {
            FcStep::Stage { part } | FcStep::Format { part, .. } | FcStep::Restore { part } => part,
        };
        if l.find_id(part).is_none() {
            return Err(format!("journal's partition {part} is gone"));
        }
    }
    Ok(())
}

/// Runs the journal's remaining steps — the same durable shape as
/// `recluster::run`: `done` lands in the journal after each step, a crash
/// re-enters the phase `done` names, and every step accepts its own result.
pub fn fc_run<S: FcStore, O: FcOps>(
    store: &mut S,
    ops: &mut O,
    mut j: FcJournal,
    crash: FcCrash,
    on_step: &mut dyn FnMut(u32, &FcStep),
    on_progress: &mut dyn FnMut(Tally, Tally),
) -> Result<(), String> {
    if j.done > j.steps.len() {
        return Err("journal: done beyond steps".into());
    }
    fc_validate(&j, &ops.layout()?)?;
    while j.done < j.steps.len() {
        let n = j.done as u64 + 1;
        if crash.step == Some(n) {
            return Err(crate::engine::SIMULATED_CRASH.into());
        }
        let step = j.steps[j.done].clone();
        on_step(n as u32, &step);
        fc_run_step(store, ops, &mut j, &step, on_progress)?;
        j.done += 1;
        store.save(&j)?;
    }
    crate::stage::cleanup(ops.fs(), &j.stage, j.stage_id)?;
    store.remove()
}

fn fc_tally_root(fs: &mut dyn Fs, root: &str) -> Result<Tally, String> {
    Ok(fmove::tally(&fs.walk(root, &[FC_STAGE_MARKER])?))
}

use crate::stage::MARKER as FC_STAGE_MARKER;

#[cfg(test)]
fn fc_marker_path(stage: &str) -> String {
    fmove::join(stage, FC_STAGE_MARKER)
}

fn fc_run_step<S: FcStore, O: FcOps>(store: &mut S, ops: &mut O, j: &mut FcJournal, step: &FcStep, on_progress: &mut dyn FnMut(Tally, Tally)) -> Result<(), String> {
    match step {
        FcStep::Stage { part } => {
            let pr = ops.root(part)?;
            let total = fmove::tally(&ops.fs().walk(&pr, crate::splitmerge::ROOT_SKIP)?);
            let fs = ops.fs();
            crate::stage::claim(fs, &j.stage, j.stage_id, &j.proof)?;
            if j.proof.digest.is_empty() {
                j.proof.digest = crate::stage::digest(fs, &pr, crate::splitmerge::ROOT_SKIP, Some(&j.stage))?;
                store.save(j)?;
            }
            fmove::move_tree(fs, &pr, &j.stage, crate::splitmerge::ROOT_SKIP, false, &mut |t| on_progress(t, total))?;
            j.moved = fc_tally_root(ops.fs(), &j.stage)?;
            Ok(())
        }
        FcStep::Format { part, label } => {
            crate::stage::check(ops.fs(), &j.stage, j.stage_id)?;
            let staged = fc_tally_root(ops.fs(), &j.stage).map_err(|e| format!("cannot read the stage folder ({e}); refusing to format"))?;
            if staged != j.moved {
                return Err(format!(
                    "the stage folder is not complete ({} files {} bytes, expected {} files {} bytes); refusing to format",
                    staged.files, staged.bytes, j.moved.files, j.moved.bytes
                ));
            }
            let current = ops.fs_of(part);
            match &current {
                Ok(fs) if fs == "FAT32" && j.proof.formatting => Ok(()), // an earlier run already formatted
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
                    ops.format(part, label)?;
                    match ops.fs_of(part) {
                        Ok(fs) if fs == "FAT32" => Ok(()),
                        other => Err(format!("formatted, but the volume reads back as {other:?}")),
                    }
                }
            }
        }
        FcStep::Restore { part } => {
            let pr = ops.root(part)?;
            let fs = ops.fs();
            crate::stage::check(fs, &j.stage, j.stage_id)
                .map_err(|e| format!("restore incomplete: {e}"))?;
            let total = fmove::tally(&fs.walk(&j.stage, &[FC_STAGE_MARKER])?);
            // on the FAT destination `carries` drops a post-scan link too, and
            // `copy` writes the default stream only
            fmove::move_tree(fs, &j.stage, &pr, &[FC_STAGE_MARKER], false, &mut |t| on_progress(t, total))?;
            crate::stage::verify(fs, &pr, false, &j.proof)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn host(fs: Option<&str>, letter: Option<&str>, space: Option<(u64, u64)>, dirty: Option<bool>) -> Host {
        Host { fs: fs.map(str::to_string), letter: letter.map(str::to_string), space, dirty }
    }

    fn status(v: &[Check], id: &str) -> Option<Status> {
        v.iter().find(|c| c.id == id).map(|c| c.status)
    }

    const G: u64 = 1 << 30;

    fn healthy() -> Host {
        host(Some("FAT32"), Some("E:"), Some((4 * G, 2 * G)), Some(false))
    }

    #[test]
    fn host_checks_matrix() {
        // the happy path: FAT32 with a letter, free space and no dirty flag
        let v = host_checks(3, &healthy());
        assert!(v.iter().all(|c| c.status == Status::Ok), "{v:?}");
        // FAT16 is accepted too
        let v = host_checks(3, &host(Some("FAT"), Some("E:"), Some((4 * G, 2 * G)), Some(false)));
        assert_eq!(status(&v, "fs"), Some(Status::Ok));
        // NTFS has nothing to convert; exFAT/ReFS have no converter; no volume at all
        for fs in ["NTFS", "exFAT", "ReFS"] {
            let v = host_checks(3, &host(Some(fs), Some("E:"), Some((4 * G, 2 * G)), Some(false)));
            assert_eq!(status(&v, "fs"), Some(Status::Fail), "{fs}");
        }
        let v = host_checks(3, &host(None, Some("E:"), Some((4 * G, 2 * G)), Some(false)));
        assert_eq!(status(&v, "fs"), Some(Status::Fail));
        // convert takes a letter only
        let v = host_checks(3, &host(Some("FAT32"), None, Some((4 * G, 2 * G)), Some(false)));
        assert_eq!(status(&v, "letter"), Some(Status::Fail));
        // free space: under the estimate refuses, at it passes
        let v = host_checks(3, &host(Some("FAT32"), Some("E:"), Some((4 * G, 30 << 20)), Some(false)));
        assert_eq!(status(&v, "space"), Some(Status::Fail));
        let v = host_checks(3, &host(Some("FAT32"), Some("E:"), None, Some(false)));
        assert_eq!(status(&v, "space"), Some(Status::Warn));
        // a dirty volume only warns — convert still runs, but check first
        let v = host_checks(3, &host(Some("FAT32"), Some("E:"), Some((4 * G, 2 * G)), Some(true)));
        assert_eq!(status(&v, "dirty"), Some(Status::Warn));
        let v = host_checks(3, &host(Some("FAT32"), Some("E:"), Some((4 * G, 2 * G)), None));
        assert_eq!(status(&v, "dirty"), Some(Status::Warn));
        // a warn never upgrades to fail: the happy host stays fail-free
        assert!(!v.iter().any(|c| c.status == Status::Fail));
    }

    #[test]
    fn need_bytes_estimate() {
        assert_eq!(need_bytes(0), MIN_NEED);
        assert_eq!(need_bytes(1 << 20), MIN_NEED);
        assert_eq!(need_bytes(4 * G), MIN_NEED.max(4 * G / 100));
        assert_eq!(need_bytes(u64::MAX), u64::MAX / 100);
    }

    proptest! {
        /// the estimate never dips below the floor and scales with use; it is
        /// also monotone — more used bytes never asks for less room
        #[test]
        fn need_bytes_bounds(used in 0u64..=u64::MAX, more in 0u64..(1 << 40)) {
            prop_assert!(need_bytes(used) >= MIN_NEED);
            prop_assert!(need_bytes(used) >= used / 100);
            prop_assert!(need_bytes(used.saturating_add(more)) >= need_bytes(used));
        }
    }

    // ---- NTFS -> FAT32 tests ----

    fn fhost() -> FatHost {
        FatHost {
            fs: Some("NTFS".into()),
            stage_same: Some(false),
            stage_fs: Some("NTFS".into()),
            stage_free: Some(8 * G),
            stage_cluster: 4096,
            used: Tally { files: 3, bytes: 1024 },
            problems: 0,
            big: 0,
            losses: Vec::new(),
            accept_loss: false,
        }
    }

    fn lay() -> Layout {
        Layout {
            disk_guid: Guid::parse("11111111-2222-3333-4444-555555555555").unwrap(),
            usable_start: 2048,
            usable_end: 1 << 40,
            parts: vec![Part {
                number: 4,
                id: Guid::parse("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee").unwrap(),
                ptype: guid::BASIC_DATA,
                start: 2048,
                length: 4 * G,
            }],
        }
    }

    #[test]
    fn fat_name_legality() {
        for bad in ["CON", "con.txt", "AUX", "nul", "LPT3.d", "file<", "file?", "a|b", "trail.", "trail ", "x:y", "\"q\""] {
            assert!(fat_name_bad(bad).is_some(), "{bad} must be bad");
        }
        for ok in ["normal.txt", "日本語.txt", "COM 1", "con con", "a.b.c", "..a", " name.txt"] {
            assert!(fat_name_bad(ok).is_none(), "{ok} must be legal");
        }
        let long = "a".repeat(MAX_COMPONENT + 1);
        assert!(fat_name_bad(&long).is_some());
        assert!(fat_path_bad("a\\CON\\b.txt").is_some());
        assert!(fat_path_bad("a\\b\\c.txt").is_none());
        let deep = "a\\".repeat(MAX_REL_PATH) + "f.txt";
        assert!(fat_path_bad(&deep).is_some());
    }

    #[test]
    fn fat_plan_refusal_matrix() {
        let l = lay();
        let part = l.parts[0].id;
        // happy path
        let p = fat32_plan(&l, 4, &fhost(), "S:\\stage", "LBL");
        assert!(p.ok(), "{:?}", p.checks);
        assert_eq!(p.steps.len(), 3);
        assert_eq!(p.steps[0], FcStep::Stage { part });

        // source fs gates
        for fs in ["FAT", "FAT32", "exFAT"] {
            let mut h = fhost();
            h.fs = Some(fs.into());
            assert!(!fat32_plan(&l, 4, &h, "S:\\s", "L").ok(), "{fs}");
        }
        let mut h = fhost();
        h.fs = None;
        assert!(!fat32_plan(&l, 4, &h, "S:\\s", "L").ok());

        // size band: too big for FormatEx, too small for FAT32's cluster floor
        for len in [MAX_FAT32_VOLUME + 1, MIN_FAT32_VOLUME - 1] {
            let l2 = Layout {
                disk_guid: l.disk_guid,
                usable_start: 2048,
                usable_end: 1 << 40,
                parts: vec![Part { number: 4, id: part, ptype: guid::BASIC_DATA, start: 2048, length: len }],
            };
            assert!(!fat32_plan(&l2, 4, &h, "S:\\s", "L").ok(), "len {len}");
        }

        // stage rules
        let mut h = fhost();
        h.stage_same = Some(true);
        assert!(!fat32_plan(&l, 4, &h, "S:\\s", "L").ok());
        let mut h = fhost();
        h.stage_fs = Some("FAT32".into());
        assert!(!fat32_plan(&l, 4, &h, "S:\\s", "L").ok());
        let mut h = fhost();
        h.stage_free = Some(0);
        assert!(!fat32_plan(&l, 4, &h, "S:\\s", "L").ok());

        // fatal move problems refuse
        let mut h = fhost();
        h.problems = 2;
        assert!(!fat32_plan(&l, 4, &h, "S:\\s", "L").ok());

        // >4 GiB refuses even WITH --accept-loss
        let mut h = fhost();
        h.big = 1;
        h.accept_loss = true;
        assert!(!fat32_plan(&l, 4, &h, "S:\\s", "L").ok());

        // losses refuse without, warn with --accept-loss
        let mut h = fhost();
        h.losses = vec![
            FatProblem { rel: "a.txt".into(), kind: FatKind::AltStreams },
            FatProblem { rel: "b".into(), kind: FatKind::Link },
        ];
        assert!(!fat32_plan(&l, 4, &h, "S:\\s", "L").ok());
        h.accept_loss = true;
        let p = fat32_plan(&l, 4, &h, "S:\\s", "L");
        assert!(p.ok(), "{:?}", p.checks);
        assert_eq!(p.drops, vec!["b".to_string()]);
    }

    #[test]
    fn fc_journal_roundtrip_and_corruption() {
        let l = lay();
        let j = FcJournal {
            disk: 3,
            disk_guid: l.disk_guid,
            stage: "S:\\fc\\stage".into(),
            stage_id: Guid([7; 16]),
            proof: crate::stage::Proof::default(),
            moved: Tally { files: 2, bytes: 9 },
            steps: fc_steps(l.parts[0].id, "ラベル"),
            drops: vec!["con.txt".into(), "dir\\bad".into()],
            done: 1,
        };
        let got = FcJournal::from_text(&j.to_text()).unwrap();
        assert_eq!(got, j);

        // corruption refuses: wrong kind, missing field, bad step, done>steps
        let t = j.to_text();
        assert!(FcJournal::from_text(&t.replace("kind=fsconvert", "kind=recluster")).is_err());
        assert!(FcJournal::from_text(&t.lines().filter(|l| !l.starts_with("disk=")).collect::<Vec<_>>().join("\n")).is_err());
        assert!(FcJournal::from_text(&t.replacen("stage:", "bogus:", 1)).is_err());
        let mut bad = j.clone();
        bad.done = 9;
        assert!(FcJournal::from_text(&bad.to_text()).is_err());
    }

    // A two-volume in-memory world for the staged conversion: source part is
    // NTFS, the stage volume stays NTFS, `format` wipes the source root and
    // marks it FAT (so links can no longer be carried back).
    struct World {
        lay: Layout,
        part: Guid,
        src: crate::fmove::mem::MemFs,
        fs_name: String,
        formatted: bool,
    }

    impl World {
        fn new() -> World {
            let l = lay();
            let part = l.parts[0].id;
            let root = format!("V{part}");
            let mut src = crate::fmove::mem::MemFs::default();
            src.nodes.insert(root.clone(), crate::fmove::mem::Node::Dir);
            src.nodes.insert(format!("{root}\\keep.txt"), crate::fmove::mem::Node::File(b"k".to_vec()));
            src.nodes.insert(format!("{root}\\con.txt"), crate::fmove::mem::Node::File(b"c".to_vec()));
            src.nodes.insert(format!("{root}\\sub"), crate::fmove::mem::Node::Dir);
            src.nodes.insert(format!("{root}\\sub\\j.txt"), crate::fmove::mem::Node::File(b"j".to_vec()));
            src.nodes.insert(format!("{root}\\goto"), crate::fmove::mem::Node::Link("sub".into()));
            // drop set = the losses the plan accepted: bad name + the link
            src.drops.insert("con.txt".into());
            src.drops.insert("goto".into());
            // the stage folder lives on another NTFS volume
            src.nodes.insert("Q".into(), crate::fmove::mem::Node::Dir);
            src.nodes.insert("Q:\\fc".into(), crate::fmove::mem::Node::Dir);
            World { lay: l, part, src, fs_name: "NTFS".into(), formatted: false }
        }
    }

    struct WorldOps {
        w: World,
    }

    impl FcOps for WorldOps {
        fn layout(&self) -> Result<Layout, String> {
            Ok(self.w.lay.clone())
        }
        fn root(&self, part: &Guid) -> Result<String, String> {
            Ok(format!("V{part}"))
        }
        fn fs(&mut self) -> &mut dyn Fs {
            &mut self.w.src
        }
        fn is_raw(&self, _part: &Guid) -> bool { self.w.fs_name == "RAW" }
        fn fs_of(&self, _part: &Guid) -> Result<String, String> {
            Ok(self.w.fs_name.clone())
        }
        fn format(&mut self, part: &Guid, _label: &str) -> Result<(), String> {
            let root = format!("V{part}");
            // only this volume's contents go — the stage lives on another one
            let prefix = format!("{root}\\");
            self.w.src.nodes.retain(|k, _| !k.starts_with(&prefix));
            self.w.fs_name = "FAT32".into();
            self.w.formatted = true;
            // the volume is now FAT: `carries` must drop links into it
            self.w.src.fat.insert(root);
            Ok(())
        }
    }

    struct MemStore {
        saved: Vec<FcJournal>,
        removed: bool,
    }

    impl FcStore for MemStore {
        fn save(&mut self, j: &FcJournal) -> Result<(), String> {
            self.saved.push(j.clone());
            Ok(())
        }
        fn remove(&mut self) -> Result<(), String> {
            self.removed = true;
            Ok(())
        }
    }

    fn fc_journal(w: &World, stage: &str, done: usize) -> FcJournal {
        FcJournal {
            disk: 0,
            disk_guid: w.lay.disk_guid,
            stage: stage.into(),
            stage_id: Guid([7; 16]),
            proof: crate::stage::Proof::default(),
            moved: Tally::default(),
            steps: fc_steps(w.part, "LBL"),
            drops: vec!["con.txt".into(), "goto".into()],
            done,
        }
    }

    fn fc_own_stage(ops: &mut WorldOps, j: &FcJournal) {
        ops.w.src.nodes.insert(j.stage.clone(), crate::fmove::mem::Node::Dir);
        ops.w.src.nodes.insert(fc_marker_path(&j.stage), crate::fmove::mem::Node::File(j.stage_id.to_string().into_bytes()));
    }

    #[test]
    fn fc_run_full_cycle_and_drops() {
        let w = World::new();
        let stage = "Q:\\fc\\stage";
        let mut store = MemStore { saved: Vec::new(), removed: false };
        let mut ops = WorldOps { w };
        let j = fc_journal(&ops.w, stage, 0);
        fc_run(&mut store, &mut ops, j, FcCrash::default(), &mut |_, _| {}, &mut |_, _| {}).unwrap();
        let root = format!("V{}", ops.w.part);
        // restored files are on the (now FAT32) volume; dropped entries never landed
        assert!(matches!(ops.w.src.nodes[&format!("{root}\\keep.txt")], crate::fmove::mem::Node::File(_)));
        assert!(matches!(ops.w.src.nodes[&format!("{root}\\sub\\j.txt")], crate::fmove::mem::Node::File(_)));
        assert!(!ops.w.src.nodes.contains_key(&format!("{root}\\con.txt")));
        assert!(!ops.w.src.nodes.contains_key(&format!("{root}\\goto")));
        // the stage folder is gone only after the restore verified
        assert!(!ops.w.src.nodes.contains_key(stage));
        assert!(store.removed);
    }

    #[test]
    fn fc_run_crash_everywhere_resumes() {
        // budget counts mutating fs ops; simulate a power cut at every point
        for cuts in 0usize..12 {
            let w = World::new();
            let stage = "Q:\\fc\\s";
            let mut store = MemStore { saved: Vec::new(), removed: false };
            let mut ops = WorldOps { w };
            ops.w.src.budget = Some(cuts);
            let j = fc_journal(&ops.w, stage, 0);
            let _ = fc_run(&mut store, &mut ops, j.clone(), FcCrash::default(), &mut |_, _| {}, &mut |_, _| {});
            // however far it got, resume from the last saved journal completes
            let last = store.saved.last().cloned().unwrap_or(j);
            ops.w.src.budget = None;
            fc_run(&mut store, &mut ops, last, FcCrash::default(), &mut |_, _| {}, &mut |_, _| {}).unwrap_or_else(|e| panic!("cut {cuts}: {e}"));
            let root = format!("V{}", ops.w.part);
            assert!(ops.w.src.nodes.contains_key(&format!("{root}\\keep.txt")), "cut {cuts}");
            assert!(ops.w.src.nodes.contains_key(&format!("{root}\\sub\\j.txt")), "cut {cuts}");
            assert!(!ops.w.src.nodes.contains_key(stage), "cut {cuts}");
        }
    }

    #[test]
    fn fc_keep_marker_until_completion_is_durable() {
        struct FailOnDone(Option<FcJournal>);
        impl FcStore for FailOnDone {
            fn save(&mut self, j: &FcJournal) -> Result<(), String> {
                if j.done == 3 {
                    return Err("lost power before done".into());
                }
                self.0 = Some(FcJournal::from_text(&j.to_text())?);
                Ok(())
            }
            fn remove(&mut self) -> Result<(), String> {
                panic!("removed progress before durable completion")
            }
        }
        let stage = r"Q:\fc\s";
        let mut ops = WorldOps { w: World::new() };
        let j = fc_journal(&ops.w, stage, 0);
        let mut fail = FailOnDone(None);
        let e = fc_run(&mut fail, &mut ops, j, FcCrash::default(), &mut |_, _| {}, &mut |_, _| {}).unwrap_err();
        assert_eq!(e, "lost power before done");
        assert!(ops.w.src.nodes.contains_key(&fc_marker_path(stage)));
        let mut store = MemStore { saved: vec![], removed: false };
        let j = fail.0.unwrap();
        assert_eq!(j.done, 2);
        let keep = format!("V{}\\keep.txt", ops.w.part);
        ops.w.src.nodes.insert(keep.clone(), crate::fmove::mem::Node::File(b"z".to_vec()));
        assert!(fc_run(&mut store, &mut ops, j.clone(), FcCrash::default(), &mut |_, _| {}, &mut |_, _| {}).is_err());
        assert!(!store.removed && ops.w.src.nodes.contains_key(stage));
        ops.w.src.nodes.insert(keep, crate::fmove::mem::Node::File(b"k".to_vec()));
        fc_run(&mut store, &mut ops, j, FcCrash::default(), &mut |_, _| {}, &mut |_, _| {}).unwrap();
        assert!(store.removed && !ops.w.src.nodes.contains_key(stage));
    }

    #[test]
    fn fc_format_refuses_incomplete_stage() {
        let w = World::new();
        let stage = "Q:\\fc\\s";
        let mut store = MemStore { saved: Vec::new(), removed: false };
        let mut ops = WorldOps { w };
        // pretend stage finished but the tally disagrees
        let mut j = fc_journal(&ops.w, stage, 1);
        j.moved = Tally { files: 5, bytes: 5 };
        fc_own_stage(&mut ops, &j);
        ops.w.src.nodes.insert(format!("{stage}\\only.txt"), crate::fmove::mem::Node::File(b"o".to_vec()));
        let err = fc_run(&mut store, &mut ops, j, FcCrash::default(), &mut |_, _| {}, &mut |_, _| {}).unwrap_err();
        assert!(err.contains("refusing to format"), "{err}");
        assert!(!ops.w.formatted);
    }

    #[test]
    fn fc_refuses_foreign_stage_and_unreadable_source() {
        let w = World::new();
        let stage = "Q:\\fc\\s";
        let mut ops = WorldOps { w };
        let j = fc_journal(&ops.w, stage, 0);
        ops.w.src.nodes.insert(stage.into(), crate::fmove::mem::Node::Dir);
        ops.w.src.nodes.insert(fc_marker_path(stage), crate::fmove::mem::Node::File(b"other".to_vec()));
        let e = fc_run(&mut MemStore { saved: Vec::new(), removed: false }, &mut ops, j.clone(), FcCrash::default(), &mut |_, _| {}, &mut |_, _| {}).unwrap_err();
        assert!(e.contains("another run"), "{e}");

        let w = World::new();
        let mut ops = WorldOps { w };
        let j = fc_journal(&ops.w, stage, 1);
        fc_own_stage(&mut ops, &j);
        ops.w.src.nodes.remove(&format!("V{}", ops.w.part));
        let e = fc_run(&mut MemStore { saved: Vec::new(), removed: false }, &mut ops, j, FcCrash::default(), &mut |_, _| {}, &mut |_, _| {}).unwrap_err();
        assert!(e.contains("cannot read the source volume"), "{e}");
        assert!(!ops.w.formatted);
    }

    #[test]
    fn fc_missing_stage_needs_the_complete_restored_tally() {
        let w = World::new();
        let stage = "Q:\\fc\\s";
        let mut ops = WorldOps { w };
        let mut j = fc_journal(&ops.w, stage, 2);
        j.moved = Tally { files: 2, bytes: 2 };
        let root = format!("V{}", ops.w.part);
        ops.w.src.nodes.retain(|k, _| !k.starts_with(&format!("{root}\\")) || k.ends_with("keep.txt"));
        let e = fc_run(&mut MemStore { saved: Vec::new(), removed: false }, &mut ops, j, FcCrash::default(), &mut |_, _| {}, &mut |_, _| {}).unwrap_err();
        assert!(e.contains("incomplete"), "{e}");
    }
}
