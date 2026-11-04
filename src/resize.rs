//! Planning for `partmove resize`: shrink or extend one partition in place.
//!
//! The resize itself is Windows' `Resize-Partition` — the same op the allocate
//! composite delegates to for its shrink/extend steps — so it rewrites the GPT
//! entry and the filesystem in one call. Everything decidable from the partition
//! table is pure here (direction, the extend ceiling, MiB alignment, never
//! overlapping the next partition); the filesystem, the BitLocker signature,
//! the real shrink floor and the hibernation state are host facts the CLI fills
//! into [Host] and this module turns into checks. Like delete/format it is a
//! single write: no journal, nothing to resume.

use crate::alloc::{Check, Status};
use crate::bitlocker;
use crate::blockers;
use crate::engine::{Layout, Part};
use crate::guid::{self, Guid};

/// Everything the tool writes stays a whole number of MiB.
pub const ALIGN: u64 = 1 << 20;

fn mib(v: u64) -> String {
    format!("{:.1} MiB", v as f64 / ALIGN as f64)
}

fn gib(v: u64) -> String {
    format!("{:.2} GiB", v as f64 / (1u64 << 30) as f64)
}

/// Which way the partition changes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Dir {
    Shrink,
    Extend,
}

impl Dir {
    pub fn name(self) -> &'static str {
        match self {
            Dir::Shrink => "shrink",
            Dir::Extend => "extend",
        }
    }
}

/// The plan `resize` shows and applies. `dir` is None when the request does not
/// change the partition (or no partition was found) — the checks say why.
#[derive(Clone, Debug)]
pub struct Plan {
    /// partition number (a display label; the apply re-resolves by `part_id`)
    pub num: u32,
    pub part_id: Guid,
    pub old_len: u64,
    /// the requested new length
    pub new_len: u64,
    pub dir: Option<Dir>,
    /// free bytes directly after the partition (to the next partition's start
    /// or the usable end) — the extend ceiling
    pub free_after: u64,
    /// number of the partition bounding `free_after`, when one does
    pub next: Option<u32>,
    pub checks: Vec<Check>,
}

impl Plan {
    pub fn ok(&self) -> bool {
        self.checks.iter().all(|c| c.status != Status::Fail)
    }

    /// `old_len + free_after`: the largest size an extend could take.
    pub fn max_len(&self) -> u64 {
        self.old_len.saturating_add(self.free_after)
    }
}

/// The free bytes directly after `part` (to the next partition's start, or the
/// usable end) and that next partition's number. A later-starting partition
/// that overlaps `part`'s tail clamps the answer to 0, never negative.
fn free_after(l: &Layout, part: &Part) -> (u64, Option<u32>) {
    let end = part.start.saturating_add(part.length);
    let next = l
        .parts
        .iter()
        .filter(|q| q.id != part.id && q.start > part.start)
        .min_by_key(|q| q.start);
    let limit = next.map(|q| q.start).unwrap_or(l.usable_end);
    (limit.saturating_sub(end), next.map(|q| q.number))
}

/// Plan the resize from the table alone. Every refusal is a failed check so the
/// CLI can print the whole list; the host-only checks (filesystem, BitLocker,
/// the real shrink floor) are appended by [host_checks].
pub fn plan(l: &Layout, num: u32, new_len: u64) -> Plan {
    let mut checks = Vec::new();
    let part = l.find_num(num);
    let mut p = Plan {
        num,
        part_id: part.map(|p| p.id).unwrap_or(Guid([0; 16])),
        old_len: part.map(|p| p.length).unwrap_or(0),
        new_len,
        dir: part.and_then(|p| {
            if new_len < p.length {
                Some(Dir::Shrink)
            } else {
                (new_len > p.length).then_some(Dir::Extend)
            }
        }),
        free_after: 0,
        next: None,
        checks: Vec::new(),
    };

    if new_len == 0 || !new_len.is_multiple_of(ALIGN) {
        checks.push(
            Check::new("size", Status::Fail, crate::lang::t("サイズ", "Size"), format!("{new_len} bytes is not a whole number of MiB"))
                .fix(crate::lang::t("サイズは 1 MiB の倍数で指定してください", "give a size that is a multiple of 1 MiB")),
        );
    } else if p.dir.is_none() && part.is_some() {
        checks.push(
            Check::new("size", Status::Fail, crate::lang::t("サイズ", "Size"), "the partition is already that size")
                .fix(crate::lang::t("別のサイズを指定してください", "give a different size")),
        );
    } else {
        checks.push(Check::new("size", Status::Ok, crate::lang::t("サイズ", "Size"), mib(new_len)));
    }

    let Some(part) = part else {
        checks.push(Check::new("part", Status::Fail, crate::lang::t("パーティション", "Partition"), "partition not found"));
        p.checks = checks;
        return p;
    };
    if part.ptype == guid::MOVING {
        checks.push(
            Check::new(
                "part",
                Status::Fail,
                crate::lang::t("パーティション", "Partition"),
                "partition is marked MOVING: an earlier move is unfinished",
            )
            .fix(crate::lang::t("partmove resume --apply で移動を終わらせてください", "finish the move with partmove resume --apply")),
        );
    } else if part.ptype != guid::BASIC_DATA && part.ptype != guid::RECOVERY {
        checks.push(Check::new(
            "part",
            Status::Fail,
            crate::lang::t("パーティション", "Partition"),
            format!("the partition (type {}) cannot hold an NTFS volume that Windows resizes", part.ptype.type_name()),
        ));
    } else {
        checks.push(Check::new("part", Status::Ok, crate::lang::t("パーティション", "Partition"), format!("#{num} ({})", part.ptype.type_name())));
    }

    // the extend ceiling, for the limits line and the JSON plan whatever the direction
    let (free, next) = free_after(l, part);
    p.free_after = free;
    p.next = next;
    if p.dir == Some(Dir::Extend) {
        if new_len <= p.max_len() {
            checks.push(Check::new(
                "room",
                Status::Ok,
                crate::lang::t("拡張先の空き", "Room to extend"),
                format!("{} free directly after the partition", mib(free)),
            ));
        } else {
            let detail = match next {
                Some(n) => format!(
                    "only {} free before partition #{n}; {} requested",
                    mib(free),
                    mib(new_len - part.length)
                ),
                None => format!(
                    "only {} free before the end of the disk; {} requested",
                    mib(free),
                    mib(new_len - part.length)
                ),
            };
            let fix = match next {
                // allocate slides the partitions between target and donor right
                Some(_) => crate::lang::t(
                    "partmove allocate で後ろのパーティションから容量を移せます",
                    "partmove allocate can move space over from a partition after it",
                ),
                // nothing after at all: only a slide of this partition itself
                // can bring the free space behind it
                None => crate::lang::t(
                    "前のほうに空きがあるなら partmove move でこのパーティションをずらしてから拡張してください",
                    "if there is free space before it, slide this partition with partmove move, then extend it",
                ),
            };
            checks.push(Check::new("room", Status::Fail, crate::lang::t("拡張先の空き", "Room to extend"), detail).fix(fix));
        }
    }

    p.checks = checks;
    p
}

/// The hibernation state of the resized volume, as the CLI learned it (only
/// asked when shrinking: an extend moves no file data).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Hibernation {
    /// no live image found, or not asked (extend, or the volume has no letters)
    Clear,
    /// <letter>:\hiberfil.sys is a live hibernation image
    Live(String),
    /// a hiberfil.sys exists but cannot be read — fail closed
    Unreadable(String),
}

/// Host facts the pure checks need; the CLI collects them once the partition is
/// found. Unknowns fail closed — an unreadable signature is a failing check,
/// never a skipped one.
#[derive(Clone, Debug)]
pub struct Host {
    /// filesystem name of the volume on the partition ("NTFS", "FAT32", …);
    /// None when there is no volume or it cannot be queried (RAW)
    pub fs: Option<String>,
    /// the -FVE-FS- signature on the first sector; Err: the sector could not
    /// be read at all
    pub bitlocker: Result<bool, String>,
    /// for a BitLocker volume: how manage-bde names it ("D:" or its volume GUID path) and its
    /// Win32_EncryptableVolume state; None when there is no volume to ask
    pub bde: Option<(String, Result<bitlocker::VolumeState, String>)>,
    /// Get-PartitionSupportedSize (SizeMin, SizeMax); None when never asked
    /// (a non-NTFS partition has no answer worth having)
    pub supported: Option<Result<(u64, u64), String>>,
    /// hibernation on the volume's drive letters (only asked when shrinking)
    pub hibernation: Hibernation,
    /// the shrink-blocker diagnosis: filled only when the request is below
    /// Windows' floor — which immovable things hold it up (issue #13 stage A)
    pub blockers: Option<blockers::Facts>,
}

/// The checks that need host facts. `force` is --force-system: it downgrades
/// BitLocker from Fail to Warn (an unlocked BitLocker volume reads as NTFS and
/// Windows can resize it; a locked one already fails the fs check). Nothing
/// else is overridable.
pub fn host_checks(p: &Plan, h: &Host, force: bool) -> Vec<Check> {
    let mut v = Vec::new();
    match h.fs.as_deref() {
        Some("NTFS") => v.push(Check::new("fs", Status::Ok, crate::lang::t("ファイルシステム", "Filesystem"), format!("#{}: NTFS", p.num))),
        f => v.push(
            Check::new(
                "fs",
                Status::Fail,
                crate::lang::t("ファイルシステム", "Filesystem"),
                crate::tr!(
                    "#{} は {} です。Windows が縮小・拡張できるのは NTFS ボリュームだけです",
                    "#{} is {}; Windows can shrink and extend only NTFS volumes",
                    p.num,
                    f.unwrap_or(crate::lang::t("マウントされていないボリューム", "a volume that is not mounted"))
                ),
            )
            .fix(crate::lang::t("NTFS ボリュームを持つパーティションを指定してください", "give a partition that holds an NTFS volume")),
        ),
    }
    match &h.bitlocker {
        Ok(false) => v.push(Check::new("bitlocker", Status::Ok, "BitLocker", "not present")),
        Ok(true) => {
            // Windows resizes an unlocked BitLocker volume in place, encrypted as it is
            let r = match &h.bde {
                Some((vol, Ok(s))) => bitlocker::check_unlocked_stable(vol, s),
                Some((_, Err(e))) => Err(crate::tr!("BitLocker の状態を確認できませんでした ({e})", "could not check the BitLocker state ({e})")),
                None => Err(crate::lang::t(
                    "BitLocker の状態を確認できませんでした (ボリュームがありません)",
                    "could not check the BitLocker state (there is no volume)",
                )
                .into()),
            };
            match r {
                Ok(()) => v.push(Check::new(
                    "bitlocker",
                    Status::Ok,
                    "BitLocker",
                    crate::lang::t("ロック解除済み。暗号化したまま縮小・拡張します", "unlocked; shrunk or extended while still encrypted"),
                )),
                Err(m) if force => v.push(Check::new("bitlocker", Status::Warn, "BitLocker", crate::tr!("{m} (--force-system で続行)", "{m} (continuing because of --force-system)"))),
                Err(m) => v.push(Check::new("bitlocker", Status::Fail, "BitLocker", m)),
            }
        }
        Err(e) => v.push(Check::new(
            "bitlocker",
            Status::Fail,
            "BitLocker",
            crate::tr!(
                "先頭セクタを読めず BitLocker の有無を確認できませんでした ({e})",
                "could not read the first sector, so whether it uses BitLocker is unknown ({e})"
            ),
        )),
    }
    match p.dir {
        Some(Dir::Shrink) => {
            match &h.supported {
                Some(Ok((min, _))) if p.new_len >= *min => v.push(Check::new(
                    "shrink",
                    Status::Ok,
                    crate::lang::t("縮小可能な量", "Shrinkable space"),
                    format!("{} available, {} requested", mib(p.old_len - *min), mib(p.old_len - p.new_len)),
                )),
                Some(Ok((min, _))) => {
                    v.push(
                        Check::new(
                            "shrink",
                            Status::Fail,
                            crate::lang::t("縮小可能な量", "Shrinkable space"),
                            crate::tr!(
                                "#{} をオンラインで縮められるのは {} までです (要求 {})。ボリュームの後ろのほうに移動できないファイルがあるためです",
                                "#{} can shrink online only down to {} ({} requested); files near the end of the volume cannot be moved",
                                p.num,
                                gib(*min),
                                gib(p.new_len)
                            ),
                        )
                        .fix(crate::tr!(
                            "サイズを {} 以上にしてください。{}",
                            "use a size of {} or more. {}",
                            gib(min.div_ceil(ALIGN) * ALIGN),
                            blockers::REMEDY_HINT
                        )),
                    );
                    // which immovable things hold the floor (pagefile, hiberfil,
                    // shadow storage) — collected by the CLI, diagnosed by blockers.rs
                    if let Some(f) = &h.blockers {
                        v.extend(blockers::checks(f));
                    }
                }
                Some(Err(e)) => v.push(Check::new(
                    "shrink",
                    Status::Fail,
                    crate::lang::t("縮小可能な量", "Shrinkable space"),
                    crate::tr!(
                        "#{} を縮められる量を Windows から取得できませんでした ({e})",
                        "could not get from Windows how far #{} can shrink ({e})",
                        p.num
                    ),
                )),
                // never asked: the fs check already failed
                None => {}
            }
            match &h.hibernation {
                // a shrink relocates filesystem data; resuming the other Windows
                // onto a rearranged volume corrupts it (same class as a move)
                Hibernation::Live(letter) => v.push(
                    Check::new(
                        "hibernation",
                        Status::Fail,
                        crate::lang::t("休止状態", "Hibernation"),
                        crate::tr!(
                            "{letter}\\hiberfil.sys に休止状態のイメージがあります。このボリュームの別の Windows が休止中で、縮小すると再開時に壊れます",
                            "{letter}\\hiberfil.sys holds a hibernation image; another Windows on this volume is hibernated, and a shrink would corrupt it on resume"
                        ),
                    )
                    .fix(crate::lang::t(
                        "その Windows を起動して完全にシャットダウンするか、休止状態を無効にしてください",
                        "boot that Windows and shut it down fully, or turn its hibernation off",
                    )),
                ),
                Hibernation::Unreadable(letter) => v.push(Check::new(
                    "hibernation",
                    Status::Fail,
                    crate::lang::t("休止状態", "Hibernation"),
                    crate::tr!(
                        "{letter}\\hiberfil.sys を読めません。別の Windows が休止中かどうか判定できません",
                        "{letter}\\hiberfil.sys cannot be read, so whether another Windows is hibernated is unknown"
                    ),
                )),
                Hibernation::Clear => {}
            }
        }
        Some(Dir::Extend) => match &h.supported {
            // Windows' ceiling wins over the geometric one when they disagree
            Some(Ok((_, max))) if p.new_len > *max => v.push(Check::new(
                "extend",
                Status::Fail,
                crate::lang::t("拡張可能な量", "Extendable space"),
                crate::tr!(
                    "#{} を Windows が広げられるのは {} までです (要求 {})",
                    "Windows can extend #{} only up to {} ({} requested)",
                    p.num,
                    gib(*max),
                    gib(p.new_len)
                ),
            )),
            Some(Ok((_, max))) => v.push(Check::new(
                "extend",
                Status::Ok,
                crate::lang::t("拡張可能な量", "Extendable space"),
                format!("Windows reports max {}", gib(*max)),
            )),
            // the geometric bound still stands; the op itself enforces the rest
            Some(Err(e)) => v.push(Check::new(
                "extend",
                Status::Warn,
                crate::lang::t("拡張可能な量", "Extendable space"),
                crate::tr!(
                    "拡張できる上限を Windows から取得できませんでした ({e})。配置から計算した上限 {} を使います",
                    "could not get the extend limit from Windows ({e}); using the limit computed from the layout, {}",
                    gib(p.max_len())
                ),
            )),
            None => {}
        },
        None => {}
    }
    v
}

/// Re-resolve the partition by GUID right before the write: its length must
/// still be what the plan saw (or already the goal — a retried --apply is then
/// a no-op), and for an extend the free space after it must still reach the
/// goal. Returns the current partition number, or None when already done.
pub fn before_apply(l: &Layout, plan: &Plan) -> Result<Option<u32>, String> {
    let p = l.find_id(&plan.part_id).ok_or("resize: partition gone")?;
    if p.length == plan.new_len {
        return Ok(None);
    }
    if p.length != plan.old_len {
        return Err(format!(
            "partition length is {} bytes, neither the plan's {} nor the goal {}; refusing",
            p.length, plan.old_len, plan.new_len
        ));
    }
    if plan.dir == Some(Dir::Extend) && plan.new_len > p.length.saturating_add(free_after(l, p).0) {
        return Err("the free space after the partition shrank since the plan; refusing".into());
    }
    Ok(Some(p.number))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn g(n: u8) -> Guid {
        Guid([n; 16])
    }

    fn part(num: u32, start: u64, len: u64, ty: Guid) -> Part {
        Part { number: num, start, length: len, ptype: ty, id: g(num as u8) }
    }

    const M: u64 = ALIGN;

    /// #1 data [0,40), #2 recovery [40,50), #3 data [50,90), free tail to 100.
    fn layout() -> Layout {
        Layout {
            disk_guid: g(0),
            usable_start: 0,
            usable_end: 100 * M,
            parts: vec![
                part(1, 0, 40 * M, guid::BASIC_DATA),
                part(2, 40 * M, 10 * M, guid::RECOVERY),
                part(3, 50 * M, 40 * M, guid::BASIC_DATA),
            ],
        }
    }

    fn fails(p: &Plan, id: &str) -> bool {
        p.checks.iter().any(|c| c.id == id && c.status == Status::Fail)
    }

    #[test]
    fn plan_shrink_and_extend() {
        // shrink #3 40 -> 30
        let p = plan(&layout(), 3, 30 * M);
        assert!(p.ok(), "{:?}", p.checks);
        assert_eq!(p.dir, Some(Dir::Shrink));
        assert_eq!(p.free_after, 10 * M);
        assert_eq!(p.next, None);
        // extend #3 40 -> 45: 10 free after, none requested over
        let p = plan(&layout(), 3, 45 * M);
        assert!(p.ok(), "{:?}", p.checks);
        assert_eq!(p.dir, Some(Dir::Extend));
        assert_eq!(p.max_len(), 50 * M);
        // over the free tail
        let p = plan(&layout(), 3, 51 * M);
        assert!(fails(&p, "room"));
        // #1 is followed immediately by #2: no room at all
        let p = plan(&layout(), 1, 41 * M);
        assert!(fails(&p, "room") && p.next == Some(2));
        // shrink into the exact same boundary is fine
        let p = plan(&layout(), 1, 20 * M);
        assert!(p.ok(), "{:?}", p.checks);
    }

    #[test]
    fn plan_refusals() {
        // not MiB-aligned / zero
        assert!(fails(&plan(&layout(), 3, 30 * M + 1), "size"));
        assert!(fails(&plan(&layout(), 3, 0), "size"));
        // already that size
        assert!(fails(&plan(&layout(), 3, 40 * M), "size"));
        // partition not found
        assert!(fails(&plan(&layout(), 9, 10 * M), "part"));
        // unresizable types, incl. a torn move
        for ty in [guid::EFI, guid::MSR, guid::MOVING, g(99)] {
            let mut l = layout();
            l.parts[2].ptype = ty;
            assert!(fails(&plan(&l, 3, 30 * M), "part"), "{ty}");
        }
        // recovery is resizable (a WinRE partition is NTFS)
        let p = plan(&layout(), 2, 5 * M);
        assert!(!fails(&p, "part"));
    }

    #[test]
    fn plan_next_ignores_table_order() {
        // GPT slot order need not match disk order: #3 before #2 in position
        let mut l = layout();
        l.parts[1].number = 3;
        l.parts[2].number = 2;
        let p = plan(&l, 1, 41 * M);
        // the partition after #1 is the recovery one, numbered 3 in the table
        assert_eq!(p.next, Some(3));
        assert_eq!(p.free_after, 0);
        assert!(fails(&p, "room"));
    }

    #[test]
    fn before_apply_states() {
        let l = layout();
        let p = plan(&l, 3, 30 * M);
        assert_eq!(before_apply(&l, &p).unwrap(), Some(3));
        // already at the goal: idempotent no-op
        let mut l2 = layout();
        l2.parts[2].length = 30 * M;
        assert_eq!(before_apply(&l2, &p).unwrap(), None);
        // an unexpected length refuses
        l2.parts[2].length = 35 * M;
        assert!(before_apply(&l2, &p).is_err());
        // partition gone
        l2.parts.remove(2);
        assert!(before_apply(&l2, &p).is_err());
        // extend: a partition created in the gap shrinks the room
        let l3 = layout();
        let pe = plan(&l3, 3, 48 * M);
        assert_eq!(before_apply(&l3, &pe).unwrap(), Some(3));
        let mut l4 = layout();
        l4.parts.push(part(4, 95 * M, 4 * M, guid::BASIC_DATA));
        assert!(before_apply(&l4, &pe).is_err());
        // a smaller in-between still leaves enough room
        let mut l5 = layout();
        l5.parts.push(part(4, 99 * M, M, guid::BASIC_DATA));
        assert_eq!(before_apply(&l5, &pe).unwrap(), Some(3));
    }
}
