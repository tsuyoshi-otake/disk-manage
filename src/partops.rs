//! Planning for `partmove create` / `delete` / `format`: the free-extent search, the GPT
//! entry a create writes, and the protection refusals the destructive commands apply —
//! all Win32-free, so every decision is covered by tests. win.rs only turns a plan into
//! ioctls (one whole-table write each, like the move's `set_part`).

use crate::alloc::{Check, Status};
use crate::engine::{Layout, Part};
use crate::gpt;
use crate::guid::{self, Guid};

/// Everything this tool creates is 1 MiB aligned and a whole number of MiB long.
pub const ALIGN: u64 = 1 << 20;
/// GPT partition entries per table (the size Windows writes).
pub const MAX_SLOTS: u32 = 128;

pub fn mib(v: u64) -> String {
    format!("{:.1} MiB", v as f64 / ALIGN as f64)
}

/// `create --type`: the GPT type of the new partition.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NewType {
    Data,
    Esp,
    Msr,
    Recovery,
}

impl NewType {
    pub fn parse(s: &str) -> Option<NewType> {
        Some(match s {
            "data" => NewType::Data,
            "esp" => NewType::Esp,
            "msr" => NewType::Msr,
            "recovery" => NewType::Recovery,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            NewType::Data => "data",
            NewType::Esp => "esp",
            NewType::Msr => "msr",
            NewType::Recovery => "recovery",
        }
    }

    pub fn guid(self) -> Guid {
        match self {
            NewType::Data => guid::BASIC_DATA,
            NewType::Esp => guid::EFI,
            NewType::Msr => guid::MSR,
            NewType::Recovery => guid::RECOVERY,
        }
    }

    /// GPT attributes Windows gives these types: MSR and recovery partitions are
    /// platform-required and get no drive letter.
    pub fn attrs(self) -> u64 {
        match self {
            NewType::Data | NewType::Esp => 0,
            NewType::Msr | NewType::Recovery => 0x8000_0000_0000_0001,
        }
    }

    /// The type can hold a filesystem (and so a drive letter).
    pub fn holds_fs(self) -> bool {
        !matches!(self, NewType::Msr)
    }
}

/// `create --fs` / `format --fs`: the filesystem written onto the partition.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fs {
    None,
    Ntfs,
    Fat32,
    Exfat,
}

impl Fs {
    pub fn parse(s: &str) -> Option<Fs> {
        Some(match s {
            "none" => Fs::None,
            "ntfs" => Fs::Ntfs,
            "fat32" => Fs::Fat32,
            "exfat" => Fs::Exfat,
            _ => return None,
        })
    }

    /// The name FormatEx takes; None means "leave unformatted".
    pub fn format_name(self) -> Option<&'static str> {
        match self {
            Fs::None => None,
            Fs::Ntfs => Some("NTFS"),
            Fs::Fat32 => Some("FAT32"),
            Fs::Exfat => Some("EXFAT"),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Fs::None => "none",
            Fs::Ntfs => "ntfs",
            Fs::Fat32 => "fat32",
            Fs::Exfat => "exfat",
        }
    }
}

/// `--letter X` / `--no-letter` / default, for a new partition.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Letter {
    /// whatever Windows decides (a basic partition's volume gets a letter assigned)
    Auto,
    /// no drive letter
    No,
    /// this exact letter
    At(char),
}

impl Letter {
    /// "auto" | "none" | "R:" — for the plan text and the JSON `letter` field.
    pub fn describe(self) -> String {
        match self {
            Letter::Auto => "auto".into(),
            Letter::No => "none".into(),
            Letter::At(c) => format!("{c}:"),
        }
    }
}

/// The plan `create` shows and applies.
#[derive(Clone, Debug)]
pub struct CreatePlan {
    /// the GPT slot the new partition gets (the first free partition number); None when
    /// the table is already full
    pub slot: Option<u32>,
    /// (start, end) chosen; `fixed` tells whether it came from --offset or first-fit
    pub extent: Option<(u64, u64)>,
    pub fixed: bool,
    /// --size as asked (before the MiB round-up)
    pub requested: u64,
    /// the length written into the entry (requested rounded up to a whole MiB)
    pub length: u64,
    pub ptype: NewType,
    pub fs: Fs,
    pub label: Option<String>,
    pub letter: Letter,
    pub checks: Vec<Check>,
}

impl CreatePlan {
    pub fn ok(&self) -> bool {
        self.checks.iter().all(|c| c.status != Status::Fail)
    }

    /// The GPT entry fields a create writes; `id` is minted host-side. first_lba/last_lba
    /// are inclusive, as the on-disk entry wants.
    pub fn entry(&self, sector_size: u64, id: Guid) -> Option<gpt::Entry> {
        const NO_DRIVE_LETTER: u64 = 0x8000_0000_0000_0000;
        let (start, end) = self.extent?;
        // --no-letter is recorded in the entry itself, so the Mount Manager never
        // assigns one (MSR/recovery already carry the bit in their type attrs)
        let attrs = self.ptype.attrs()
            | if self.letter == Letter::No {
                NO_DRIVE_LETTER
            } else {
                0
            };
        Some(gpt::Entry {
            index: self.slot? - 1,
            ptype: self.ptype.guid(),
            id,
            first_lba: start / sector_size,
            last_lba: end / sector_size - 1,
            attrs,
        })
    }
}

/// The lowest 1-based partition number no entry uses; None when all slots are taken.
pub fn first_free_slot(parts: &[Part]) -> Option<u32> {
    (1..=MAX_SLOTS).find(|n| !parts.iter().any(|p| p.number == *n))
}

/// The first `align`-aligned start inside [usable_start, usable_end) where `len` bytes
/// fit without overlapping `parts` ((start, length) pairs in any order), or None.
pub fn first_fit(
    usable_start: u64,
    usable_end: u64,
    parts: &[(u64, u64)],
    len: u64,
    align: u64,
) -> Option<u64> {
    if len == 0 || align == 0 || usable_end <= usable_start {
        return None;
    }
    let mut sorted = parts.to_vec();
    sorted.sort_unstable();
    let fit = |lo: u64, hi: u64| -> Option<u64> {
        let start = lo.checked_add(align - 1)? / align * align;
        (start.checked_add(len)? <= hi).then_some(start)
    };
    let mut cursor = usable_start;
    for &(s, l) in &sorted {
        if s > cursor
            && let Some(start) = fit(cursor, s.min(usable_end))
        {
            return Some(start);
        }
        cursor = cursor.max(s.saturating_add(l));
    }
    fit(cursor, usable_end)
}

/// Plan `partmove create`. Every refusal is a failed check so the CLI can print the
/// whole list (and the GUI show the checklist) instead of stopping at the first problem.
pub fn create_plan(
    l: &Layout,
    size: u64,
    offset: Option<u64>,
    ptype: NewType,
    fs: Fs,
    label: Option<&str>,
    letter: Letter,
) -> CreatePlan {
    let mut checks = Vec::new();
    let mut plan = CreatePlan {
        slot: None,
        extent: None,
        fixed: offset.is_some(),
        requested: size,
        length: 0,
        ptype,
        fs,
        label: label.map(str::to_string),
        letter,
        checks: Vec::new(),
    };

    // --size rounds up to a whole MiB: everything new is MiB-aligned
    let length = size.div_ceil(ALIGN).saturating_mul(ALIGN);
    plan.length = length;
    if size == 0 {
        checks.push(
            Check::new("size", Status::Fail, crate::lang::t("サイズ", "Size"), "size is 0")
                .fix(crate::lang::t("サイズは 1 MiB 以上で指定してください", "give a size of 1 MiB or more")),
        );
    } else if length != size {
        checks.push(Check::new(
            "size",
            Status::Warn,
            crate::lang::t("サイズ", "Size"),
            format!(
                "{size} bytes is not a whole MiB; rounded up to {}",
                mib(length)
            ),
        ));
    } else {
        checks.push(Check::new("size", Status::Ok, crate::lang::t("サイズ", "Size"), mib(length)));
    }

    // filesystem / letter / label against the chosen type
    if !ptype.holds_fs() {
        if fs != Fs::None {
            checks.push(
                Check::new(
                    "type",
                    Status::Fail,
                    crate::lang::t("種類とファイルシステム", "Type and filesystem"),
                    "an MSR partition cannot hold a filesystem",
                )
                .fix(crate::lang::t("--type msr では --fs none にしてください", "use --fs none with --type msr")),
            );
        }
        if letter != Letter::Auto {
            checks.push(
                Check::new(
                    "letter",
                    Status::Fail,
                    crate::lang::t("ドライブ文字", "Drive letter"),
                    "an MSR partition has no volume and takes no letter",
                )
                .fix(crate::lang::t("--type msr では --letter / --no-letter は付けられません", "--letter / --no-letter cannot be used with --type msr")),
            );
        }
    }
    if fs == Fs::None && label.is_some() {
        checks.push(
            Check::new(
                "label",
                Status::Fail,
                crate::lang::t("ラベル", "Label"),
                "--label needs a filesystem",
            )
            .fix(crate::lang::t("--fs も指定してください", "give --fs as well")),
        );
    }
    let warn_fs = match (ptype, fs) {
        (NewType::Esp, Fs::Ntfs | Fs::Exfat) => Some("an ESP is normally FAT32"),
        (NewType::Recovery, Fs::Fat32 | Fs::Exfat) => Some("a recovery partition is normally NTFS"),
        _ => None,
    };
    if let Some(w) = warn_fs {
        checks.push(Check::new(
            "type",
            Status::Warn,
            crate::lang::t("種類とファイルシステム", "Type and filesystem"),
            w,
        ));
    }

    // the extent: an explicit --offset must be aligned and free; without one the
    // first-fit search picks the lowest extent that holds the partition
    plan.extent = place(l, length, offset, &mut checks);

    // a free GPT slot
    plan.slot = first_free_slot(&l.parts);
    if plan.slot.is_none() {
        checks.push(Check::new(
            "slot",
            Status::Fail,
            crate::lang::t("GPT スロット", "GPT slot"),
            format!("all {MAX_SLOTS} partition entries are in use"),
        ));
    }

    plan.checks = checks;
    plan
}

/// The extent a new partition gets: an explicit `offset` must be MiB-aligned, inside
/// the usable range and free; without one the first-fit search picks the lowest
/// extent that holds `length`. Adds the "fit" checks and returns the (start, end)
/// chosen, or None with a Fail check. Shared by `create` and `copy`.
pub fn place(l: &Layout, length: u64, offset: Option<u64>, checks: &mut Vec<Check>) -> Option<(u64, u64)> {
    let parts: Vec<(u64, u64)> = l.parts.iter().map(|p| (p.start, p.length)).collect();
    let extent = match offset {
        Some(o) if length == 0 => {
            let _ = o;
            None
        }
        Some(o) if o % ALIGN != 0 => {
            checks.push(Check::new(
                "fit",
                Status::Fail,
                crate::lang::t("位置", "Position"),
                format!("--offset {o} is not a whole number of MiB"),
            ));
            None
        }
        Some(o) => match o.checked_add(length) {
            None => {
                checks.push(Check::new(
                    "fit",
                    Status::Fail,
                    crate::lang::t("位置", "Position"),
                    "--offset + size overflows",
                ));
                None
            }
            Some(e) if o < l.usable_start || e > l.usable_end => {
                checks.push(Check::new(
                    "fit",
                    Status::Fail,
                    crate::lang::t("位置", "Position"),
                    format!(
                        "{o}..{e} is outside the usable area {}..{}",
                        l.usable_start, l.usable_end
                    ),
                ));
                None
            }
            Some(e) if parts.iter().any(|&(s, len)| o < s + len && s < e) => {
                checks.push(Check::new(
                    "fit",
                    Status::Fail,
                    crate::lang::t("位置", "Position"),
                    format!("{o}..{e} overlaps a partition"),
                ));
                None
            }
            Some(e) => Some((o, e)),
        },
        None => match first_fit(l.usable_start, l.usable_end, &parts, length, ALIGN) {
            Some(o) => Some((o, o + length)),
            None => {
                checks.push(Check::new(
                    "fit",
                    Status::Fail,
                    crate::lang::t("位置", "Position"),
                    format!("no free extent of {} fits", mib(length)),
                ));
                None
            }
        },
    };
    if let Some((o, _)) = extent {
        checks.push(Check::new(
            "fit",
            Status::Ok,
            crate::lang::t("位置", "Position"),
            format!(
                "at {o} ({})",
                if offset.is_some() {
                    "from --offset"
                } else {
                    "first free extent"
                }
            ),
        ));
    }
    extent
}

/// Which of the destructive operations the checks are for (the messages differ).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Op {
    Delete,
    Format,
    Wipe,
    /// fsconvert FAT/FAT32 -> NTFS (issue #82): same protections — the running
    /// Windows' partition and its ESP stay Fail, the rest degrades under
    /// --force-system
    FsConvert,
    /// recluster (issue #84): stages the files, then formats — so the
    /// partition must have a volume, like Format
    Recluster,
    /// restore --part (issue #85): overwrites an existing partition's bytes
    /// with an image — the data is destroyed, like Format
    Restore,
}

/// How an in-use pagefile on the partition's volume shows up.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Pf {
    #[default]
    None,
    /// configured on the volume: in use now, or after the next boot
    Configured,
    /// in use on the volume though no longer configured (a reboot releases it)
    Active,
}

/// Host facts about the partition a delete/format would touch. The CLI collects them
/// (volumes, pagefile state, BitLocker signature, system flags); this module decides.
#[derive(Clone, Copy, Debug, Default)]
pub struct PartStatus {
    /// the partition holds the running Windows — never touched, flag or not
    pub running_windows: bool,
    /// the ESP the running Windows booted from (Get-Partition's IsSystem) — never
    pub system_esp: bool,
    /// Get-Partition's IsBoot — the running Windows again, kept separate for the report
    pub boot: bool,
    /// a pagefile on the volume (needs --force-system)
    pub pagefile: Pf,
    /// the -FVE-FS- signature on the first sector (needs --force-system)
    pub bitlocker: bool,
    /// Windows has a volume on the partition: a delete locks + dismounts it first;
    /// a format needs it (no volume, nothing to format — never)
    pub mounted: bool,
}

/// The checks `delete`/`format` run on the partition. `force` = --force-system was given:
/// ESP/MSR/recovery types, a pagefile and BitLocker then degrade from Fail to Warn. The
/// running Windows' own partition, the ESP it booted from, a partition mid-move, and (for
/// format and fsconvert) a partition with no volume stay Fail — they are never written,
/// flag or not.
pub fn protect_checks(op: Op, ptype: &Guid, st: &PartStatus, force: bool) -> Vec<Check> {
    let act = match op {
        Op::Delete => crate::lang::t("削除", "delete"),
        Op::Format => crate::lang::t("フォーマット", "format"),
        Op::Wipe => crate::lang::t("消去", "wipe"),
        Op::FsConvert => crate::lang::t("変換", "convert"),
        Op::Recluster => crate::lang::t("クラスタサイズ変更", "recluster"),
        Op::Restore => crate::lang::t("上書き復元", "overwrite with the image"),
    };
    let mut v = Vec::new();
    let flag = |id: &'static str, name: &str, detail: String| -> Check {
        if force {
            Check::new(
                id,
                Status::Warn,
                name,
                crate::tr!("{detail} --force-system で強制します", "{detail}; forced by --force-system"),
            )
        } else {
            Check::new(id, Status::Fail, name, detail).fix(crate::tr!(
                "本当に{act}するなら --force-system を付けてください",
                "to {act} it anyway, add --force-system"
            ))
        }
    };

    if st.running_windows || st.boot {
        v.push(Check::new(
            "windows",
            Status::Fail,
            crate::lang::t("実行中の Windows", "Running Windows"),
            crate::tr!(
                "実行中の Windows 自身のパーティションのため、{act}できません",
                "this is the running Windows' own partition, so it cannot {act} it"
            ),
        ));
    }
    if st.system_esp {
        v.push(Check::new(
            "boot_esp",
            Status::Fail,
            crate::lang::t("EFI システムパーティション", "EFI system partition"),
            crate::tr!(
                "この Windows の起動に使っている ESP のため、{act}できません",
                "this is the ESP the running Windows booted from, so it cannot {act} it"
            ),
        ));
    }
    match *ptype {
        t if t == guid::MOVING => v.push(
            Check::new(
                "moving",
                Status::Fail,
                crate::lang::t("移動中のパーティション", "Partition mid-move"),
                crate::tr!(
                    "partmove の移動が中断したままのパーティションのため、{act}できません",
                    "a partmove move of this partition was interrupted, so it cannot {act} it"
                ),
            )
            .fix(crate::lang::t("partmove resume --apply で移動を終わらせてください", "finish the move with partmove resume --apply")),
        ),
        t if t == guid::EFI && !st.system_esp => v.push(flag(
            "esp",
            crate::lang::t("EFI システムパーティション", "EFI system partition"),
            crate::tr!(
                "EFI システムパーティションを{act}します。別の Windows やマルチブート環境の起動に使われていることがあります",
                "this will {act} an EFI system partition; another Windows or a multi-boot setup may boot from it"
            ),
        )),
        t if t == guid::MSR => v.push(flag(
            "msr",
            "MSR",
            crate::tr!(
                "Microsoft 予約パーティションを{act}します。Windows が使う予約領域です",
                "this will {act} the Microsoft reserved partition, space Windows keeps for its own use"
            ),
        )),
        t if t == guid::RECOVERY => v.push(flag(
            "recovery",
            crate::lang::t("回復パーティション", "Recovery partition"),
            crate::tr!(
                "回復パーティションを{act}します。WinRE や OEM の回復環境が残っていることがあります",
                "this will {act} a recovery partition; it may still hold WinRE or an OEM recovery environment"
            ),
        )),
        _ => {}
    }
    if st.bitlocker {
        v.push(flag(
            "bitlocker",
            "BitLocker",
            crate::tr!("BitLocker で暗号化されたパーティションを{act}します", "this will {act} a BitLocker-encrypted partition"),
        ));
    }
    match st.pagefile {
        Pf::Configured => v.push(flag(
            "pagefile",
            crate::lang::t("ページファイル", "Pagefile"),
            crate::lang::t(
                "このボリュームに pagefile.sys が設定されています (再起動後に使われます)",
                "a pagefile.sys is configured on this volume (used after a restart)",
            )
            .into(),
        )),
        Pf::Active => v.push(flag(
            "pagefile",
            crate::lang::t("ページファイル", "Pagefile"),
            crate::lang::t("このボリュームで pagefile.sys が使われています", "a pagefile.sys is in use on this volume").into(),
        )),
        Pf::None => {}
    }
    match (op, st.mounted) {
        (Op::Format | Op::FsConvert | Op::Recluster, false) => v.push(Check::new(
            "volume",
            Status::Fail,
            crate::lang::t("ボリューム", "Volume"),
            crate::tr!(
                "パーティションにボリュームが見つかりません。{act}するボリュームがありません",
                "no volume found on the partition; there is no volume to {act}"
            ),
        )),
        (Op::Delete | Op::Wipe | Op::Restore, true) => v.push(Check::new(
            "volume",
            Status::Ok,
            crate::lang::t("ボリューム", "Volume"),
            crate::lang::t("マウント中のボリュームをロックして dismount します", "locks and dismounts the mounted volume"),
        )),
        _ => {}
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(parts: &[(u64, u64)]) -> Layout {
        Layout {
            disk_guid: Guid([1; 16]),
            usable_start: 1 << 20,
            usable_end: 4096 << 20,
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

    const M: u64 = ALIGN;

    #[test]
    fn first_fit_picks_the_lowest_gap() {
        let l = layout(&[(256 * M, 512 * M), (1024 * M, 256 * M)]);
        let parts: Vec<(u64, u64)> = l.parts.iter().map(|p| (p.start, p.length)).collect();
        // free: 1..256 (255 MiB, the head before the first partition), 768..1024, 1280..4096
        assert_eq!(
            first_fit(l.usable_start, l.usable_end, &parts, 100 * M, M),
            Some(M)
        );
        assert_eq!(
            first_fit(l.usable_start, l.usable_end, &parts, 300 * M, M),
            Some(1280 * M)
        );
        assert_eq!(
            first_fit(l.usable_start, l.usable_end, &parts, 4096 * M, M),
            None
        );
        // a gap smaller than the request is skipped
        assert_eq!(
            first_fit(l.usable_start, l.usable_end, &parts, 256 * M, M),
            Some(768 * M)
        );
    }

    #[test]
    fn first_fit_edges() {
        let l = layout(&[(M, 1023 * M)]);
        let parts: Vec<(u64, u64)> = l.parts.iter().map(|p| (p.start, p.length)).collect();
        // free space only at the end: 1024..4096
        assert_eq!(
            first_fit(l.usable_start, l.usable_end, &parts, 3072 * M, M),
            Some(1024 * M)
        );
        assert_eq!(
            first_fit(l.usable_start, l.usable_end, &parts, 3073 * M, M),
            None
        );
        // nothing free at all
        let full = layout(&[(M, 4095 * M)]);
        let p2: Vec<(u64, u64)> = full.parts.iter().map(|p| (p.start, p.length)).collect();
        assert_eq!(
            first_fit(full.usable_start, full.usable_end, &p2, M, M),
            None
        );
    }

    #[test]
    fn create_plan_explicit_offset() {
        let l = layout(&[(256 * M, 512 * M)]);
        // a hole of 256 MiB at 768..1024
        let p = create_plan(
            &l,
            100 * M,
            Some(800 * M),
            NewType::Data,
            Fs::None,
            None,
            Letter::Auto,
        );
        assert!(p.ok() && p.fixed && p.extent == Some((800 * M, 900 * M)));
        // unaligned offset is refused
        let p = create_plan(
            &l,
            100 * M,
            Some(800 * M + 1),
            NewType::Data,
            Fs::None,
            None,
            Letter::Auto,
        );
        assert!(!p.ok());
        // overlapping offset is refused
        let p = create_plan(
            &l,
            100 * M,
            Some(700 * M),
            NewType::Data,
            Fs::None,
            None,
            Letter::Auto,
        );
        assert!(!p.ok() && p.extent.is_none());
    }

    #[test]
    fn create_plan_type_rules() {
        let l = layout(&[]);
        let ok = create_plan(&l, 16 * M, None, NewType::Msr, Fs::None, None, Letter::Auto);
        assert!(ok.ok());
        for (t, f, lt) in [
            (NewType::Msr, Fs::Ntfs, Letter::Auto),
            (NewType::Msr, Fs::None, Letter::At('R')),
            (NewType::Data, Fs::None, Letter::Auto),
        ] {
            let p = create_plan(
                &l,
                16 * M,
                None,
                t,
                f,
                if lt == Letter::Auto && f == Fs::None {
                    Some("x")
                } else {
                    None
                },
                lt,
            );
            if t == NewType::Data {
                // --fs none with a label is refused
                assert!(!p.ok());
            } else {
                assert!(!p.ok(), "{t:?} {f:?} {lt:?}");
            }
        }
        // ESP formatted NTFS only warns
        let p = create_plan(
            &l,
            100 * M,
            None,
            NewType::Esp,
            Fs::Ntfs,
            None,
            Letter::Auto,
        );
        assert!(p.ok() && p.checks.iter().any(|c| c.status == Status::Warn));
    }

    #[test]
    fn protect_never_rules() {
        let st = PartStatus {
            running_windows: true,
            ..Default::default()
        };
        for op in [Op::Delete, Op::Format] {
            for force in [false, true] {
                let c = protect_checks(op, &guid::BASIC_DATA, &st, force);
                assert!(
                    c.iter()
                        .any(|c| c.id == "windows" && c.status == Status::Fail)
                );
            }
        }
        let st = PartStatus {
            system_esp: true,
            ..Default::default()
        };
        let c = protect_checks(Op::Delete, &guid::EFI, &st, true);
        assert!(
            c.iter()
                .any(|c| c.id == "boot_esp" && c.status == Status::Fail)
        );
        assert!(
            !c.iter().any(|c| c.id == "esp"),
            "the running ESP does not also flag"
        );
    }

    #[test]
    fn protect_flag_rules() {
        for t in [guid::EFI, guid::MSR, guid::RECOVERY] {
            let st = PartStatus::default();
            let c = protect_checks(Op::Delete, &t, &st, false);
            assert!(c.iter().any(|c| c.status == Status::Fail), "{t}");
            let c = protect_checks(Op::Delete, &t, &st, true);
            assert!(
                c.iter().all(|c| c.status != Status::Fail),
                "{t} under --force-system"
            );
            assert!(c.iter().any(|c| c.status == Status::Warn));
        }
        // a plain data partition is fine
        let c = protect_checks(Op::Delete, &guid::BASIC_DATA, &PartStatus::default(), false);
        assert!(c.iter().all(|c| c.status == Status::Ok));
        // MOVING is refused always
        let c = protect_checks(Op::Delete, &guid::MOVING, &PartStatus::default(), true);
        assert!(
            c.iter()
                .any(|c| c.id == "moving" && c.status == Status::Fail)
        );
        // a format without a volume has nothing to write to
        let c = protect_checks(Op::Format, &guid::BASIC_DATA, &PartStatus::default(), true);
        assert!(
            c.iter()
                .any(|c| c.id == "volume" && c.status == Status::Fail)
        );
    }
}
