//! Planning for `partmove check` (#83): which partitions a filesystem check may
//! run on, what a chkdsk exit code means, and the read-only surface scan over a
//! partition's byte range. The chkdsk run itself is main.rs' (it is a Windows
//! child process); everything decidable — the refusal rules, the exit-code
//! mapping, the bad-range accounting — is pure here and tested on a fake disk.

use crate::alloc::{Check, Status};
use crate::bitlocker;
use crate::clone::ReadAt;
use crate::engine::Layout;
use crate::guid::{self, Guid};

/// The unit a `check --surface` pass reads: each block is this many bytes and
/// one that cannot be read becomes one bad range (merged with bad neighbours).
pub const CHUNK: u64 = 1 << 20;

/// What `check` knows about the partition, plus its checklist. `start`/`length`
/// are the byte range a surface pass covers and the target line shows.
#[derive(Clone, Debug)]
pub struct Plan {
    pub num: u32,
    pub part_id: Guid,
    pub start: u64,
    pub length: u64,
    pub checks: Vec<Check>,
}

/// The partition-level checks — existence and type. A partition mid-move is
/// never checked: its volume is deliberately hidden until `resume` finishes.
pub fn plan(l: &Layout, num: u32) -> Plan {
    use crate::lang::t;
    let part = l.find_num(num);
    let mut p = Plan {
        num,
        part_id: part.map(|p| p.id).unwrap_or(Guid([0; 16])),
        start: part.map(|p| p.start).unwrap_or(0),
        length: part.map(|p| p.length).unwrap_or(0),
        checks: Vec::new(),
    };
    match part {
        None => p
            .checks
            .push(Check::new("part", Status::Fail, t("パーティション", "Partition"), "partition not found")),
        Some(part) if part.ptype == guid::MOVING => p.checks.push(
            Check::new(
                "part",
                Status::Fail,
                t("パーティション", "Partition"),
                "partition is marked MOVING: an earlier move is unfinished",
            )
            .fix(t("partmove resume --apply で移動を終わらせてください", "finish the move with partmove resume --apply")),
        ),
        Some(part) => p.checks.push(Check::new(
            "part",
            Status::Ok,
            t("パーティション", "Partition"),
            format!("#{num} ({})", part.ptype.type_name()),
        )),
    }
    p
}

/// Host facts the pure checks need; the CLI collects them once the partition
/// is found. Unknowns fail closed — an unreadable signature or an
/// unidentifiable Windows partition is a failing check, never a skipped one.
#[derive(Clone, Debug)]
pub struct Host {
    /// filesystem name of the volume on the partition ("NTFS", "FAT32", …);
    /// None: no volume covers it or it cannot be queried (RAW, dismounted)
    pub fs: Option<String>,
    /// the volume has at least one drive letter chkdsk can run on; false when
    /// it is mounted at a folder only or nowhere at all (a volume GUID path is
    /// not a target chkdsk accepts)
    pub mounted: bool,
    /// the -FVE-FS- signature on the partition's first sector; Err: the sector
    /// could not be read at all
    pub bitlocker: Result<bool, String>,
    /// for a BitLocker volume: how manage-bde names it and its
    /// Win32_EncryptableVolume state; None when there is no volume to ask
    pub bde: Option<(String, Result<bitlocker::VolumeState, String>)>,
    /// whether the partition holds the running Windows; None: Windows' own
    /// partition could not be identified (this disk is the system disk) —
    /// a repair must then refuse rather than guess
    pub running_windows: Option<bool>,
}

/// The running-Windows check, the same shape in every mode: Fail for a repair
/// (the volume can never be locked while Windows runs off it), a warning for a
/// read-only look — it runs, but the filesystem is live while it is read.
pub fn windows(running: Option<bool>, repair: bool) -> Check {
    use crate::lang::t;
    match (running, repair) {
        (Some(true), true) => Check::new(
            "windows",
            Status::Fail,
            t("実行中の Windows", "Running Windows"),
            t(
                "実行中の Windows のパーティションは修復できません (ボリュームをロックできません)",
                "the running Windows' partition cannot be repaired (its volume can never be locked)",
            ),
        )
        .fix(t(
            "partmove media で作った WinPE から実行するか、Windows 自身に起動時 chkdsk を予約させてください",
            "check it from WinPE media (partmove media) or let Windows schedule the repair at boot",
        )),
        (Some(true), false) => Check::new(
            "windows",
            Status::Warn,
            t("実行中の Windows", "Running Windows"),
            t(
                "実行中の Windows のパーティションです。読み取りだけの確認はできますが、ファイルシステムは生きたままです",
                "the running Windows' partition; a read-only check runs, but the filesystem is live while it is read",
            ),
        ),
        (None, true) => Check::new(
            "windows",
            Status::Fail,
            t("実行中の Windows", "Running Windows"),
            t(
                "実行中の Windows 自身のパーティションを特定できませんでした",
                "cannot identify the running Windows' own partition",
            ),
        ),
        (None, false) => Check::new(
            "windows",
            Status::Warn,
            t("実行中の Windows", "Running Windows"),
            t(
                "実行中の Windows 自身のパーティションを特定できませんでした",
                "cannot identify the running Windows' own partition",
            ),
        ),
        (Some(false), _) => Check::new(
            "windows",
            Status::Ok,
            t("実行中の Windows", "Running Windows"),
            t("実行中の Windows のパーティションではありません", "not the running Windows' partition"),
        ),
    }
}

/// The checks a chkdsk run needs on top of [plan]'s: a mounted NTFS volume, no
/// locked BitLocker, and the running-Windows rule (Fail for --repair). The
/// surface pass shares only the [windows] entry — it reads raw bytes and does
/// not care what filesystem they hold.
pub fn host_checks(p: &Plan, h: &Host, repair: bool) -> Vec<Check> {
    use crate::lang::t;
    let mut v = Vec::new();
    match h.fs.as_deref() {
        Some("NTFS") if h.mounted => v.push(Check::new("fs", Status::Ok, t("ファイルシステム", "Filesystem"), format!("#{}: NTFS", p.num))),
        Some("NTFS") => v.push(
            Check::new(
                "fs",
                Status::Fail,
                t("ファイルシステム", "Filesystem"),
                crate::tr!("#{} は NTFS ですがマウントされていません", "#{} is NTFS but its volume is not mounted", p.num),
            )
            .fix(t(
                "ドライブ文字を割り当ててください (partmove letter <ディスク> <パーティション> --set <文字>)",
                "assign it a drive letter (partmove letter <disk#> <part#> --set <X>)",
            )),
        ),
        f => v.push(
            Check::new(
                "fs",
                Status::Fail,
                t("ファイルシステム", "Filesystem"),
                crate::tr!(
                    "#{} は {} です。chkdsk が扱えるのは NTFS ボリュームだけです",
                    "#{} is {}; chkdsk can only look at an NTFS volume",
                    p.num,
                    f.unwrap_or(t("マウントされていないボリューム", "a volume that is not mounted"))
                ),
            )
            .fix(t(
                "マウントされた NTFS ボリュームを持つパーティションを指定してください (ドライブ文字を割り当てるとマウントされます)",
                "give a partition that holds a mounted NTFS volume (assigning a drive letter mounts one)",
            )),
        ),
    }
    match &h.bitlocker {
        Ok(false) => v.push(Check::new("bitlocker", Status::Ok, "BitLocker", "not present")),
        Err(e) => v.push(Check::new(
            "bitlocker",
            Status::Fail,
            "BitLocker",
            crate::tr!(
                "先頭セクタを読めず BitLocker の有無を確認できませんでした ({e})",
                "could not read the first sector, so whether it uses BitLocker is unknown ({e})"
            ),
        )),
        Ok(true) => {
            let c = match &h.bde {
                // a locked volume reads as no filesystem at all — chkdsk would see garbage
                Some((vol, Ok(s))) if s.locked => Check::new("bitlocker", Status::Fail, "BitLocker", crate::tr!("{vol} は BitLocker でロックされています", "{vol} is locked by BitLocker"))
                    .fix(crate::tr!(
                        "ロックを解除してください (manage-bde -unlock {vol} -RecoveryPassword <回復キー>)",
                        "unlock it (manage-bde -unlock {vol} -RecoveryPassword <recovery key>)"
                    )),
                // mid-conversion the disk is part ciphertext, part plaintext
                Some((vol, Ok(s))) if !matches!(s.conversion, 0 | 1) => Check::new(
                    "bitlocker",
                    Status::Fail,
                    "BitLocker",
                    crate::tr!("{vol} は BitLocker の変換途中です ({}%)", "{vol} is mid-conversion by BitLocker ({}%)", s.percent),
                )
                .fix(crate::tr!("manage-bde -status {vol} が落ち着くまで待ってください", "wait until manage-bde -status {vol} settles")),
                // unlocked and settled: chkdsk sees the decrypted NTFS view, which is the one worth checking
                Some((vol, Ok(_))) => Check::new("bitlocker", Status::Ok, "BitLocker", crate::tr!("{vol}: ロック解除済み (復号したビューを確認します)", "{vol}: unlocked (its decrypted view is checked)")),
                Some((_, Err(e))) => Check::new("bitlocker", Status::Fail, "BitLocker", crate::tr!("BitLocker の状態を確認できませんでした ({e})", "could not check the BitLocker state ({e})")),
                None => Check::new(
                    "bitlocker",
                    Status::Fail,
                    "BitLocker",
                    t(
                        "BitLocker のシグネチャがありますが状態を問い合わせるボリュームがありません",
                        "a BitLocker signature is present but there is no volume to ask for its state",
                    ),
                ),
            };
            v.push(c);
        }
    }
    v.push(windows(h.running_windows, repair));
    v
}

/// What `check` reports for a chkdsk run; the process exits with the same code.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Verdict {
    /// 0: nothing found
    Clean,
    /// 1: errors were found and fixed
    Repaired,
    /// 2: cleanup (garbage collection) is due on the volume
    Cleanup,
    /// 3: errors left over, or the check could not run at all
    Errors,
}

impl Verdict {
    /// chkdsk's process exit code, or None when it gave none (killed). Every
    /// code outside 0..=2 counts as errors — 3 is chkdsk's own "could not
    /// check / fixes not made" and anything stranger is just as untrusted.
    pub fn of(code: Option<i32>) -> Verdict {
        match code {
            Some(0) => Verdict::Clean,
            Some(1) => Verdict::Repaired,
            Some(2) => Verdict::Cleanup,
            _ => Verdict::Errors,
        }
    }
    /// The exit `partmove check` itself leaves.
    pub fn code(self) -> u64 {
        match self {
            Verdict::Clean => 0,
            Verdict::Repaired => 1,
            Verdict::Cleanup => 2,
            Verdict::Errors => 3,
        }
    }
    /// The verdict name in the JSON `check` event.
    pub fn name(self) -> &'static str {
        match self {
            Verdict::Clean => "clean",
            Verdict::Repaired => "repaired",
            Verdict::Cleanup => "cleanup",
            Verdict::Errors => "errors",
        }
    }
    /// The text-mode description of the code.
    pub fn describe(self) -> String {
        use crate::lang::t;
        match self {
            Verdict::Clean => t("問題は見つかりませんでした", "no problems found").into(),
            Verdict::Repaired => t("エラーを修復しました", "errors were found and repaired").into(),
            Verdict::Cleanup => t("クリーンアップが必要です", "disk cleanup is required").into(),
            Verdict::Errors => t("エラーが残っています (または確認を完了できませんでした)", "errors remain (or the check could not complete)").into(),
        }
    }
}

/// One unreadable byte range of a `check --surface` pass, as disk offsets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bad {
    /// absolute byte offset on the disk
    pub offset: u64,
    pub length: u64,
}

/// Read `[start, start + len)` from `d` in CHUNK blocks, read-only; `buf`
/// carries the reads (the caller gives an I/O-aligned one). A block that fails
/// goes into the bad list as its whole range; contiguous bad blocks merge.
/// `progress` gets (bytes tried, len) after every block.
pub fn surface<R: ReadAt>(d: &R, start: u64, len: u64, buf: &mut [u8], mut progress: impl FnMut(u64, u64)) -> Vec<Bad> {
    let mut bad: Vec<Bad> = Vec::new();
    let mut pos = start;
    let end = start.saturating_add(len);
    while pos < end {
        let n = ((end - pos).min(CHUNK).min(buf.len() as u64)) as usize;
        if n == 0 {
            break;
        }
        if d.read_at(pos, &mut buf[..n]).is_err() {
            match bad.last_mut() {
                Some(b) if b.offset + b.length == pos => b.length += n as u64,
                _ => bad.push(Bad { offset: pos, length: n as u64 }),
            }
        }
        pos += n as u64;
        progress(pos - start, len);
    }
    bad
}

/// The tail of a chkdsk run's output: the last `n` non-empty lines — where its
/// verdict and the drive statistics are — for a compact report.
pub fn summary(text: &str, n: usize) -> Vec<String> {
    let v: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    v[v.len().saturating_sub(n)..].iter().map(|s| s.to_string()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Part;
    use proptest::prelude::*;

    fn g(n: u8) -> Guid {
        Guid([n; 16])
    }

    fn part(num: u32, start: u64, len: u64, ty: Guid) -> Part {
        Part { number: num, start, length: len, ptype: ty, id: g(num as u8) }
    }

    const M: u64 = CHUNK;

    fn layout() -> Layout {
        Layout {
            disk_guid: g(0),
            usable_start: 0,
            usable_end: 100 * M,
            parts: vec![
                part(1, 0, 40 * M, guid::BASIC_DATA),
                part(2, 40 * M, 10 * M, guid::RECOVERY),
                part(3, 50 * M, 40 * M, guid::MOVING),
            ],
        }
    }

    fn host(fs: Option<&str>, bitlocker: Result<bool, String>, running: Option<bool>) -> Host {
        Host { fs: fs.map(str::to_string), mounted: true, bitlocker, bde: None, running_windows: running }
    }

    fn status(v: &[Check], id: &str) -> Option<Status> {
        v.iter().find(|c| c.id == id).map(|c| c.status)
    }

    #[test]
    fn plan_refusals() {
        let p = plan(&layout(), 1);
        assert!(p.checks.iter().all(|c| c.status == Status::Ok));
        assert_eq!((p.start, p.length), (0, 40 * M));
        let p = plan(&layout(), 9);
        assert_eq!(status(&p.checks, "part"), Some(Status::Fail));
        let p = plan(&layout(), 3);
        assert_eq!(status(&p.checks, "part"), Some(Status::Fail));
    }

    #[test]
    fn host_checks_matrix() {
        let p = plan(&layout(), 1);
        // mounted NTFS, no BitLocker, not the running Windows
        let v = host_checks(&p, &host(Some("NTFS"), Ok(false), Some(false)), false);
        assert!(v.iter().all(|c| c.status == Status::Ok), "{v:?}");
        // unmounted volume
        let v = host_checks(&p, &host(None, Ok(false), Some(false)), false);
        assert_eq!(status(&v, "fs"), Some(Status::Fail));
        // another filesystem
        let v = host_checks(&p, &host(Some("FAT32"), Ok(false), Some(false)), false);
        assert_eq!(status(&v, "fs"), Some(Status::Fail));
        // NTFS with no drive letter: chkdsk has nothing to run on
        let mut h = host(Some("NTFS"), Ok(false), Some(false));
        h.mounted = false;
        let v = host_checks(&p, &h, false);
        assert_eq!(status(&v, "fs"), Some(Status::Fail));
        // unreadable first sector fails closed
        let v = host_checks(&p, &host(Some("NTFS"), Err("io".into()), Some(false)), false);
        assert_eq!(status(&v, "bitlocker"), Some(Status::Fail));
        // the running Windows' partition: repair refuses, a look only warns
        let v = host_checks(&p, &host(Some("NTFS"), Ok(false), Some(true)), true);
        assert_eq!(status(&v, "windows"), Some(Status::Fail));
        let v = host_checks(&p, &host(Some("NTFS"), Ok(false), Some(true)), false);
        assert_eq!(status(&v, "windows"), Some(Status::Warn));
        // and when Windows' own partition cannot be identified, repair fails closed
        let v = host_checks(&p, &host(Some("NTFS"), Ok(false), None), true);
        assert_eq!(status(&v, "windows"), Some(Status::Fail));
        let v = host_checks(&p, &host(Some("NTFS"), Ok(false), None), false);
        assert_eq!(status(&v, "windows"), Some(Status::Warn));
    }

    #[test]
    fn host_checks_bitlocker() {
        let p = plan(&layout(), 1);
        let st = |conversion: u32, locked: bool| bitlocker::VolumeState { conversion, percent: 0, locked };
        let mut h = host(Some("NTFS"), Ok(true), Some(false));
        // locked: refused, with the unlock command as the fix
        h.bde = Some(("D:".into(), Ok(st(1, true))));
        let v = host_checks(&p, &h, false);
        assert_eq!(status(&v, "bitlocker"), Some(Status::Fail));
        // unlocked and fully encrypted: fine, the decrypted view is checked
        h.bde = Some(("D:".into(), Ok(st(1, false))));
        let v = host_checks(&p, &h, false);
        assert_eq!(status(&v, "bitlocker"), Some(Status::Ok));
        // mid-conversion: refused
        h.bde = Some(("D:".into(), Ok(st(2, false))));
        let v = host_checks(&p, &h, false);
        assert_eq!(status(&v, "bitlocker"), Some(Status::Fail));
        // signature but no volume to query: fail closed
        h.bde = None;
        let v = host_checks(&p, &h, false);
        assert_eq!(status(&v, "bitlocker"), Some(Status::Fail));
        // state query itself failed: fail closed
        h.bde = Some(("D:".into(), Err("cim".into())));
        let v = host_checks(&p, &h, false);
        assert_eq!(status(&v, "bitlocker"), Some(Status::Fail));
    }

    #[test]
    fn verdict_codes() {
        assert_eq!(Verdict::of(Some(0)), Verdict::Clean);
        assert_eq!(Verdict::of(Some(1)), Verdict::Repaired);
        assert_eq!(Verdict::of(Some(2)), Verdict::Cleanup);
        assert_eq!(Verdict::of(Some(3)), Verdict::Errors);
        assert_eq!(Verdict::of(Some(42)), Verdict::Errors);
        assert_eq!(Verdict::of(None), Verdict::Errors);
        assert_eq!(Verdict::Clean.code(), 0);
        assert_eq!(Verdict::Errors.code(), 3);
        for v in [Verdict::Clean, Verdict::Repaired, Verdict::Cleanup, Verdict::Errors] {
            assert!(!v.name().is_empty() && !v.describe().is_empty());
        }
    }

    /// A fake disk: reads fail on the 1 MiB blocks `bad` lists, counted from
    /// `base` (the scan's start offset).
    struct Fake(u64, Vec<bool>);

    impl ReadAt for Fake {
        fn read_at(&self, off: u64, _buf: &mut [u8]) -> Result<(), String> {
            let i = ((off - self.0) / M) as usize;
            if self.1.get(i) == Some(&true) {
                Err("io error".into())
            } else {
                Ok(())
            }
        }
    }

    #[test]
    fn surface_scan() {
        let mut buf = vec![0u8; M as usize];
        // all readable
        let bad = surface(&Fake(0, vec![false; 4]), 0, 4 * M, &mut buf, |_, _| {});
        assert!(bad.is_empty());
        // one bad block, absolute offsets
        let bad = surface(&Fake(M, vec![false, true, false, false]), M, 3 * M, &mut buf, |_, _| {});
        assert_eq!(bad, vec![Bad { offset: 2 * M, length: M }]);
        // neighbours merge into one range
        let bad = surface(&Fake(0, vec![false, true, true, true, false]), 0, 5 * M, &mut buf, |_, _| {});
        assert_eq!(bad, vec![Bad { offset: M, length: 3 * M }]);
        // separated bad blocks stay two ranges
        let bad = surface(&Fake(0, vec![true, false, true]), 0, 3 * M, &mut buf, |_, _| {});
        assert_eq!(bad.len(), 2);
        // a short tail block scans and can be bad
        let bad = surface(&Fake(0, vec![false, true]), 0, M + 512 * 1024, &mut buf, |_, _| {});
        assert_eq!(bad, vec![Bad { offset: M, length: 512 * 1024 }]);
        // progress reached the full length
        let mut last = 0;
        surface(&Fake(0, vec![false; 3]), 0, 3 * M, &mut buf, |done, total| {
            assert_eq!(total, 3 * M);
            last = done;
        });
        assert_eq!(last, 3 * M);
    }

    proptest! {
        #[test]
        fn surface_bad_ranges(blocks in prop::collection::vec(any::<bool>(), 1..64), start in 0..8u64) {
            let len = blocks.len() as u64 * M;
            let mut buf = vec![0u8; M as usize];
            let bad = surface(&Fake(start * M, blocks.clone()), start * M, len, &mut buf, |_, _| {});
            // every reported range is block-aligned, inside the scan, and bad
            let mut covered = 0u64;
            for b in &bad {
                prop_assert!(b.offset >= start * M && b.offset + b.length <= start * M + len);
                prop_assert_eq!((b.offset - start * M) % M, 0);
                prop_assert_eq!(b.length % M, 0);
                prop_assert!(blocks[((b.offset - start * M) / M) as usize]);
                covered += b.length;
            }
            // ranges are sorted and merged (none adjacent), covering every bad block
            for w in bad.windows(2) {
                prop_assert!(w[0].offset + w[0].length < w[1].offset);
            }
            let want: u64 = blocks.iter().filter(|&&b| b).count() as u64 * M;
            prop_assert_eq!(covered, want);
        }
    }

    #[test]
    fn chkdsk_summary() {
        let out = "CHKDSK is verifying files\n\n  done\n\nWindows has scanned the file system and found no problems.\n\nNo further action is required.\n\n";
        let s = summary(out, 2);
        assert_eq!(s, vec!["Windows has scanned the file system and found no problems.", "No further action is required."]);
        assert!(summary("", 3).is_empty());
        assert_eq!(summary("  only  \n", 3), vec!["only"]);
    }
}
