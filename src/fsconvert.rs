//! Planning for `partmove fsconvert` (#82): which partitions may be converted
//! FAT/FAT32 -> NTFS in place by Windows' own `convert <X>: /fs:ntfs /x`, and how
//! much headroom the NTFS metadata needs. The convert run itself is main.rs'
//! (a Windows child process over a drive letter); everything decidable — the
//! filesystem rule, the letter requirement, the free-space estimate, the dirty
//! flag — is pure here and tested without Win32. NTFS -> FAT32 is out of scope:
//! there is no in-place way back (a later stage may copy-and-verify instead).

use crate::alloc::{Check, Status};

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
}
