//! Planning for `partmove copy`: one partition's data onto free space of another
//! GPT disk. Win32-free, so every refusal and the write order are covered by tests.
//!
//! The ordering is what makes a crash cheap: the data (and the NTFS
//! hidden-sectors fix inside it) lands in space the plan proved is free, and the
//! GPT entry is written only after the copy is verified — a crash anywhere
//! earlier leaves unallocated garbage, never a mounted half-copy.

use crate::alloc::{Check, Status};
use crate::engine::Layout;
use crate::gpt;
use crate::guid::{self, Guid};
use crate::partops::{self, Letter};

/// The source partition as its GPT entry describes it.
#[derive(Clone, Debug)]
pub struct SrcPart {
    /// 1-based partition number on the source disk
    pub number: u32,
    /// byte offset and length on the source disk
    pub start: u64,
    pub length: u64,
    /// GPT type (kept on the copy), unique id (never copied) and attributes
    pub ptype: Guid,
    pub id: Guid,
    pub attrs: u64,
}

/// Host facts the CLI collects and the plan judges.
#[derive(Clone, Copy, Debug, Default)]
pub struct Host {
    /// the source's first sector carries the -FVE-FS- BitLocker signature: a
    /// sector copy of a mounted encrypted volume would be torn ciphertext
    pub bitlocker: bool,
    /// the first sector parses as NTFS (decides the hidden-sectors fix and the
    /// post-copy filesystem extend)
    pub ntfs: bool,
    /// logical sector sizes of the two disks; every LBA and the bitmap math
    /// assume they are equal (as ssdclone requires)
    pub src_sector: u64,
    pub dst_sector: u64,
}

/// The plan `partmove copy` shows and applies.
#[derive(Clone, Debug)]
pub struct CopyPlan {
    pub src_disk: u32,
    pub src: SrcPart,
    pub dst_disk: u32,
    /// the GPT slot the new partition gets (the first free partition number);
    /// None when the target's table is already full
    pub slot: Option<u32>,
    /// (start, end) on the target; `fixed` tells whether it came from --offset
    pub extent: Option<(u64, u64)>,
    pub fixed: bool,
    /// --size as asked; None = the source's length
    pub requested: Option<u64>,
    /// the length written into the entry (rounded up to a whole MiB when asked)
    pub length: u64,
    /// the source parses as NTFS (host fact, kept for `steps`)
    pub ntfs: bool,
    pub letter: Letter,
    pub checks: Vec<Check>,
}

impl CopyPlan {
    pub fn ok(&self) -> bool {
        self.checks.iter().all(|c| c.status != Status::Fail)
    }

    /// The partition is bigger than the source and the copy is NTFS, so the
    /// filesystem is extended to it after the entry is published.
    pub fn grow_fs(&self) -> bool {
        self.ntfs && self.extent.is_some() && self.length > self.src.length
    }

    /// The GPT entry `Publish` writes; `id` is minted host-side (fresh — a copy
    /// must never carry the source's unique GUID). The source's type and
    /// attributes are kept; the no-automount bit is added for a letterless copy.
    pub fn entry(&self, sector_size: u64, id: Guid) -> Option<gpt::Entry> {
        let (start, end) = self.extent?;
        Some(gpt::Entry {
            index: self.slot? - 1,
            ptype: self.src.ptype,
            id,
            first_lba: start / sector_size,
            last_lba: end / sector_size - 1,
            attrs: self.src.attrs
                | if self.letter == Letter::No {
                    guid::ATTR_NO_AUTOMOUNT
                } else {
                    0
                },
        })
    }
}

/// Plan `partmove copy`. Every refusal is a failed check so the CLI can print the
/// whole list (and the GUI show the checklist) instead of stopping at the first
/// problem.
#[allow(clippy::too_many_arguments)]
pub fn plan(
    src_disk: u32,
    src: &SrcPart,
    dst_disk: u32,
    dst: &Layout,
    size: Option<u64>,
    offset: Option<u64>,
    letter: Letter,
    host: &Host,
) -> CopyPlan {
    let mut checks = Vec::new();
    let mut plan = CopyPlan {
        src_disk,
        src: src.clone(),
        dst_disk,
        slot: None,
        extent: None,
        fixed: offset.is_some(),
        requested: size,
        length: 0,
        ntfs: host.ntfs,
        letter,
        checks: Vec::new(),
    };

    // the same disk cannot be both ends of a copy (that is a `partmove move`)
    if src_disk == dst_disk {
        checks.push(
            Check::new("same_disk", Status::Fail, crate::lang::t("コピー元とコピー先", "Source and target"), "source and target are the same disk")
                .fix(crate::lang::t(
                    "別のディスクをコピー先に指定してください (同一ディスク内の移動は partmove move です)",
                    "give another disk as the target (a move within one disk is partmove move)",
                )),
        );
    }
    // every LBA in the GPT and the NTFS boot sector is in units of the logical
    // sector size; the bitmap math assumes one size on both sides too
    if host.src_sector != host.dst_sector {
        checks.push(Check::new(
            "sector_size",
            Status::Fail,
            crate::lang::t("セクタサイズ", "Sector size"),
            format!(
                "logical sector sizes differ (source {}, target {})",
                host.src_sector, host.dst_sector
            ),
        ));
    }

    // the source entry itself
    if src.ptype == guid::MOVING {
        checks.push(
            Check::new(
                "moving",
                Status::Fail,
                crate::lang::t("移動中のパーティション", "Partition mid-move"),
                crate::lang::t(
                    "partmove の移動が中断したままのパーティションのため、コピーできません",
                    "a partmove move of this partition was interrupted, so it cannot be copied",
                ),
            )
            .fix(crate::lang::t("partmove resume --apply で移動を終わらせてください", "finish the move with partmove resume --apply")),
        );
    }
    if host.bitlocker {
        checks.push(
            Check::new(
                "bitlocker",
                Status::Fail,
                "BitLocker",
                crate::lang::t(
                    "BitLocker で暗号化されたパーティションはコピーできません (暗号化されたままの領域を読むと破損したコピーになります)",
                    "a BitLocker-encrypted partition cannot be copied (reading its still-encrypted range gives a broken copy)",
                ),
            )
            .fix(crate::lang::t("暗号化を解除してからコピーしてください", "decrypt it first, then copy")),
        );
    }
    if host.src_sector != 0 && !src.length.is_multiple_of(host.src_sector) {
        checks.push(Check::new(
            "source",
            Status::Fail,
            crate::lang::t("コピー元", "Source"),
            "the source partition's length is not a whole number of sectors",
        ));
    }
    if matches!(letter, Letter::At(_)) && src.ptype == guid::MSR {
        checks.push(
            Check::new("letter", Status::Fail, crate::lang::t("ドライブ文字", "Drive letter"), "an MSR partition has no volume and takes no letter")
                .fix(crate::lang::t("MSR のコピーでは --letter は付けられません", "--letter cannot be used when copying an MSR")),
        );
    }

    // --size: the partition the copy gets; it has to hold the source's bytes.
    // Bigger than the source is a grow (the NTFS is extended after the copy).
    plan.length = match size {
        None => {
            checks.push(Check::new(
                "size",
                Status::Ok,
                crate::lang::t("サイズ", "Size"),
                crate::tr!("{} (コピー元と同じ)", "{} (same as the source)", partops::mib(src.length)),
            ));
            src.length
        }
        Some(0) => {
            checks.push(
                Check::new("size", Status::Fail, crate::lang::t("サイズ", "Size"), "size is 0")
                    .fix(crate::lang::t("サイズはコピー元以上で指定してください", "give a size of at least the source's")),
            );
            0
        }
        Some(v) if v < src.length => {
            checks.push(
                Check::new(
                    "size",
                    Status::Fail,
                    crate::lang::t("サイズ", "Size"),
                    format!("--size {v} is smaller than the source partition ({})", partops::mib(src.length)),
                )
                .fix(crate::lang::t("コピー元より小さいサイズにはコピーできません", "a copy cannot be smaller than the source")),
            );
            0
        }
        Some(v) => {
            let length = v.div_ceil(partops::ALIGN).saturating_mul(partops::ALIGN);
            if length != v {
                checks.push(Check::new(
                    "size",
                    Status::Warn,
                    crate::lang::t("サイズ", "Size"),
                    format!("{v} bytes is not a whole MiB; rounded up to {}", partops::mib(length)),
                ));
            } else {
                checks.push(Check::new("size", Status::Ok, crate::lang::t("サイズ", "Size"), partops::mib(length)));
            }
            length
        }
    };
    if plan.length > src.length {
        if host.ntfs {
            checks.push(Check::new(
                "grow",
                Status::Ok,
                crate::lang::t("拡張", "Grow"),
                crate::tr!(
                    "コピー後に NTFS を {} へ拡張します (Resize-Partition)",
                    "extends the NTFS to {} after the copy (Resize-Partition)",
                    partops::mib(plan.length)
                ),
            ));
        } else {
            checks.push(Check::new(
                "grow",
                Status::Warn,
                crate::lang::t("拡張", "Grow"),
                crate::lang::t(
                    "コピー元より大きなパーティションを作りますが、ファイルシステムが NTFS ではないため拡張されません",
                    "the partition is made bigger than the source, but its filesystem is not NTFS, so it is not extended",
                ),
            ));
        }
    }

    plan.extent = partops::place(dst, plan.length, offset, &mut checks);

    // a free GPT slot
    plan.slot = partops::first_free_slot(&dst.parts);
    if plan.slot.is_none() {
        checks.push(Check::new(
            "slot",
            Status::Fail,
            crate::lang::t("GPT スロット", "GPT slot"),
            format!("all {} partition entries are in use", partops::MAX_SLOTS),
        ));
    }

    // the crash story, shown with the checks: the entry is the last write
    checks.push(Check::new(
        "commit",
        Status::Ok,
        crate::lang::t("コミットの順序", "Commit order"),
        crate::lang::t(
            "GPT エントリはデータのコピーと検証が終わってから書き込まれます。途中で止まっても中途半端なパーティションは公開されず、未割り当て領域にコピー途中のデータが残るだけです",
            "the GPT entry is written only after the data is copied and verified; a run cut off midway publishes no half-done partition and only leaves partly copied data in unallocated space",
        ),
    ));

    plan.checks = checks;
    plan
}

/// One ordered unit of work in an apply, in execution order. Everything before
/// `Publish` writes only inside the plan's free extent, so a crash before the
/// entry lands leaves unallocated garbage — never a mounted half-copy.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Step {
    /// the data extents: the NTFS volume's used clusters via VSS, or the whole
    /// partition raw
    CopyData,
    /// an NTFS copy's boot sectors point "hidden sectors" at the new start LBA;
    /// skipped for a non-NTFS source
    FixHidden,
    /// the GPT entry lands: the partition exists from this write on
    Publish,
    /// NTFS only, when the copy is bigger than the source: Publish wrote the entry
    /// at the source length, Resize-Partition grows partition + filesystem
    ExtendFs,
}

/// The apply order the CLI follows. The model test crashes between steps.
pub fn steps(p: &CopyPlan) -> Vec<Step> {
    let mut v = vec![Step::CopyData];
    if p.ntfs {
        v.push(Step::FixHidden);
    }
    v.push(Step::Publish);
    if p.grow_fs() {
        v.push(Step::ExtendFs);
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Part;

    const M: u64 = partops::ALIGN;

    fn layout(parts: &[(u64, u64)]) -> Layout {
        Layout {
            disk_guid: Guid([9; 16]),
            usable_start: M,
            usable_end: 4096 * M,
            parts: parts
                .iter()
                .enumerate()
                .map(|(i, &(s, l))| Part {
                    number: i as u32 + 1,
                    start: s,
                    length: l,
                    ptype: guid::BASIC_DATA,
                    id: Guid([i as u8 + 1; 16]),
                })
                .collect(),
        }
    }

    fn src() -> SrcPart {
        SrcPart {
            number: 3,
            start: 4 * M,
            length: 512 * M,
            ptype: guid::BASIC_DATA,
            id: Guid([7; 16]),
            attrs: 0,
        }
    }

    fn host() -> Host {
        Host { bitlocker: false, ntfs: true, src_sector: 512, dst_sector: 512 }
    }

    #[test]
    fn same_size_first_fit() {
        // the first gap (1..256 MiB) is too small; first-fit lands after the part
        let d = layout(&[(256 * M, 512 * M)]);
        let p = plan(0, &src(), 1, &d, None, None, Letter::No, &host());
        assert!(p.ok() && p.extent == Some((768 * M, 768 * M + 512 * M)) && !p.grow_fs());
        let e = p.entry(512, Guid([3; 16])).unwrap();
        assert_eq!((e.first_lba, e.last_lba), (768 * M / 512, (768 * M + 512 * M) / 512 - 1));
        assert_eq!(e.ptype, guid::BASIC_DATA);
        assert_ne!(e.id, p.src.id);
        assert_eq!(e.attrs & guid::ATTR_NO_AUTOMOUNT, guid::ATTR_NO_AUTOMOUNT);
        assert_eq!(steps(&p), vec![Step::CopyData, Step::FixHidden, Step::Publish]);
    }

    #[test]
    fn grown_copy_extends() {
        let d = layout(&[]);
        let p = plan(0, &src(), 1, &d, Some(1024 * M), None, Letter::No, &host());
        assert!(p.ok() && p.grow_fs());
        assert_eq!(
            steps(&p),
            vec![Step::CopyData, Step::FixHidden, Step::Publish, Step::ExtendFs]
        );
        // a non-NTFS source grows the partition but never the filesystem
        let h = Host { ntfs: false, ..host() };
        let p = plan(0, &src(), 1, &d, Some(1024 * M), None, Letter::No, &h);
        assert!(p.ok() && !p.grow_fs());
        assert_eq!(steps(&p), vec![Step::CopyData, Step::Publish]);
    }

    #[test]
    fn refusals() {
        let d = layout(&[]);
        // the same disk at both ends, a smaller --size, and a sector mismatch all refuse
        let p = plan(0, &src(), 0, &d, None, None, Letter::No, &host());
        assert!(!p.ok());
        let p = plan(0, &src(), 1, &d, Some(256 * M), None, Letter::No, &host());
        assert!(!p.ok());
        let h = Host { dst_sector: 4096, ..host() };
        let p = plan(0, &src(), 1, &d, None, None, Letter::No, &h);
        assert!(!p.ok());
        // BitLocker and a mid-move source refuse
        let h = Host { bitlocker: true, ..host() };
        assert!(!plan(0, &src(), 1, &d, None, None, Letter::No, &h).ok());
        let s = SrcPart { ptype: guid::MOVING, ..src() };
        assert!(!plan(0, &s, 1, &d, None, None, Letter::No, &host()).ok());
    }
}
