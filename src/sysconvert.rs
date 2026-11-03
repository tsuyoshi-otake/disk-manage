//! `partmove convert <disk#> --to gpt --allow-system-disk` on the disk that
//! holds the running Windows (issue #87, system half). The conversion itself
//! is Windows' own `%windir%\System32\mbr2gpt.exe` — partmove owns the
//! pre-flight checks, the confirmation gate, the run log, the post-conversion
//! verification and the next-steps guidance; the table bytes are written only
//! by Microsoft.
//!
//! This module is the Win32-free part: it decides from facts main.rs gathers,
//! so every rule is unit-tested against in-memory tables.
//!
//! The rules are Microsoft's documented prerequisites for `/allowFullOS`
//! (learn.microsoft.com/windows/deployment/mbr-to-gpt): MBR style, at most 3
//! primary partitions, no extended/logical partitions, exactly one active
//! partition, both GPT metadata areas free, every type byte Windows maps,
//! BIOS firmware, enough room to shrink the OS partition for the new FAT32
//! ESP (100 MiB on <=512e, 260 MiB on 4Kn), and a BitLocker state that is
//! either clear or suspended. Unknowns fail closed: a fact the host cannot
//! read is a Fail check, not a skipped one.

use crate::alloc::{Check, Status};
use crate::bitlocker;
use crate::convert::{self, Part};
use crate::gpt::Entry;
use crate::guid;
use crate::lang::t;
use crate::support;
use crate::tr;
use std::fmt::Write as _;

const MIB: u64 = 1 << 20;

/// The mbr2gpt phase being run. `/validate` never writes to the disk.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Op {
    Validate,
    Convert,
}

/// The firmware the running Windows booted under (GetFirmwareType).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Firmware {
    Bios,
    Uefi,
    Unknown,
}

impl Firmware {
    /// `$env:firmware_type`'s wording ("UEFI"/"BIOS"/anything else).
    pub fn parse(s: &str) -> Firmware {
        match s.trim().to_ascii_lowercase().as_str() {
            "uefi" => Firmware::Uefi,
            "bios" | "legacy" => Firmware::Bios,
            _ => Firmware::Unknown,
        }
    }
}

/// How the conversion treats one BitLocker volume (Microsoft: a suspended
/// volume converts; protection on refuses).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Bde {
    /// not encrypted / fully decrypted
    Clear,
    /// fully encrypted, protectors suspended — convertible, with a warning
    Suspended,
    /// protection on — refuses
    Protected,
    /// encryption/decryption in flight — refuses
    Converting,
    /// locked — refuses (unreadable, unshrinkable)
    Locked,
    /// a state we cannot classify — refuses closed
    Unknown,
}

/// Classify from the Win32_EncryptableVolume facts: `protected` is
/// GetProtectionStatus (None = not a BitLocker volume at all).
pub fn bde_classify(st: &bitlocker::VolumeState, protected: Option<bool>) -> Bde {
    match st.conversion {
        // protection on while fully decrypted is odd, but the protector flag
        // is what blocks mbr2gpt — treat it as protected
        0 if protected == Some(true) => Bde::Protected,
        0 => Bde::Clear,
        1 if st.locked => Bde::Locked,
        1 => match protected {
            Some(true) => Bde::Protected,
            Some(false) => Bde::Suspended,
            None => Bde::Unknown,
        },
        2..=5 => Bde::Converting,
        _ => Bde::Unknown,
    }
}

/// Bytes mbr2gpt carves off the OS partition for the new FAT32 ESP:
/// 100 MiB on <=512-byte sectors, 260 MiB on 4Kn (documented).
pub fn esp_bytes(sector_size: u64) -> u64 {
    (if sector_size >= 4096 { 260 } else { 100 }) * MIB
}

/// Headroom on top of the ESP the shrink check asks for (alignment, GPT
/// move-around slack — mbr2gpt will refuse itself if it cannot make room).
pub const SHRINK_SLACK: u64 = 32 * MIB;

/// How far above the bare ESP size the OS shrink may go in post-verification
/// (mbr2gpt rounds the shrink; it is never more than this over).
pub const SHRINK_TOL: u64 = 32 * MIB;

/// The argument list: `/validate|/convert /disk:<n> /allowFullOS /logs:<dir>`.
/// `/allowFullOS` is mandatory for a conversion launched from the running OS
/// (and makes mbr2gpt shrink the OS partition for a fresh ESP rather than
/// reusing the old system partition).
pub fn args(op: Op, disk: u32, logs: &std::path::Path) -> Vec<String> {
    vec![
        match op {
            Op::Validate => "/validate".to_string(),
            Op::Convert => "/convert".to_string(),
        },
        format!("/disk:{disk}"),
        "/allowFullOS".to_string(),
        format!("/logs:{}", logs.display()),
    ]
}

/// What an mbr2gpt exit code means, (ja, en) — both are asserted by tests.
pub fn rc_meaning(rc: i32) -> (&'static str, &'static str) {
    match rc {
        0 => ("成功", "success"),
        1 => ("ユーザーによるキャンセル", "cancelled by the user"),
        2 => ("内部エラー", "internal error"),
        3 => ("初期化に失敗", "initialization failed"),
        4 => ("コマンドライン引数が不正", "invalid command-line arguments"),
        5 => ("ディスクジオメトリの読み取りに失敗", "error reading disk geometry"),
        6 => ("ディスク上のボリュームが暗号化されている", "one or more volumes on the disk are encrypted"),
        7 => ("ディスクレイアウトが変換に適さない", "the disk layout is unsuitable for conversion"),
        8 => ("EFI システムパーティションを作成できなかった", "cannot create the EFI system partition"),
        9 => ("ブートファイルを更新できなかった", "cannot install/update the boot files"),
        10 => ("GPT レイアウトを適用できなかった", "cannot apply the GPT layout"),
        100 => (
            "GPT 化は成功したが BCD の一部を復元できなかった",
            "converted to GPT but some BCD entries could not be restored",
        ),
        _ => ("不明な終了コード", "unknown exit code"),
    }
}

/// The localized meaning for a check detail / log line.
pub fn rc_text(rc: i32) -> String {
    let (ja, en) = rc_meaning(rc);
    t(ja, en).to_string()
}

/// Host facts the checks need, gathered by main.rs. `None` = Windows could not
/// tell — every None lands as a Fail check (fail closed).
#[derive(Default)]
pub struct HostFacts {
    /// GetFirmwareType / $env:firmware_type of the running boot
    pub firmware: Option<Firmware>,
    /// Windows partition number of the running Windows' partition on this disk
    pub os_part: Option<u32>,
    /// Get-Partition flags (IsSystem, IsBoot) of the OS partition
    pub os_flags: Option<(bool, bool)>,
    /// Get-Partition flags of the MBR active partition (expect IsSystem)
    pub sys_flags: Option<(bool, bool)>,
    /// {bootmgr}'s default entry's osdevice resolves to the OS partition
    pub bcd_os: Option<bool>,
    /// bytes the OS partition can shrink (partition length - SizeMin)
    pub os_shrinkable: Option<u64>,
    /// BitLocker classification per encrypted volume on the disk
    pub bde: Option<Vec<(String, Bde)>>,
    /// a PreOS queue is reserved
    pub preos: Option<bool>,
    /// %windir%\System32\mbr2gpt.exe (the path, when present)
    pub tool: Option<String>,
    /// Windows build number (>= 15063 ships mbr2gpt)
    pub build: Option<u32>,
    /// fast startup on (HiberbootEnabled) or a hibernation file/image present
    pub fast_start: Option<bool>,
}

/// The plan of `convert <sysdisk> --to gpt --allow-system-disk`: the MBR
/// partitions as Windows numbers them, the OS/active identities, the ESP size
/// mbr2gpt will carve, and the checklist.
pub struct Plan {
    /// the disk is already GPT — nothing to do
    pub already: bool,
    /// MBR partitions, offset order, Windows partition numbers
    pub parts: Vec<Part>,
    /// partition number of the running Windows' partition
    pub os_num: u32,
    /// partition number of the active (boot/system) partition
    pub sys_num: u32,
    /// bytes of ESP mbr2gpt will create (esp_bytes(sector_size))
    pub esp_bytes: u64,
    pub checks: Vec<Check>,
}

/// Every check except `validate` (which main.rs appends after actually running
/// `mbr2gpt /validate`). `m` is the disk's own MBR parse; `f` the host facts.
pub fn checks(f: &HostFacts, m: &convert::MbrTable, ss: u64, total: u64, disk: u32) -> Vec<Check> {
    let mut c = Vec::new();
    c.push(Check::new(
        "style",
        Status::Ok,
        t("パーティション形式", "Partition style"),
        tr!(
            "システムディスク {disk} は MBR ({} パーティション) — mbr2gpt.exe で GPT 化し、以後 UEFI 起動のみ",
            "system disk {disk} is MBR ({} partition(s)) — mbr2gpt.exe converts it to GPT; UEFI boot only afterwards",
            m.parts.len()
        ),
    ));

    // ---- Microsoft's documented MBR prerequisites, from our own parse ----
    for p in &m.parts {
        if let Some((what, _why)) = support::foreign(support::PartType::Mbr(p.mbr_type)) {
            c.push(Check::new(
                "contents",
                Status::Fail,
                t("サポート外の形式", "Unsupported format"),
                format!("partition #{} is {what}", p.number),
            ));
        }
    }
    let primaries = m.parts.iter().filter(|p| !p.logical).count();
    c.push(Check::new(
        "count",
        if primaries <= 3 { Status::Ok } else { Status::Fail },
        t("パーティション数", "Partition count"),
        tr!(
            "基本パーティション {primaries} 個 (mbr2gpt は 3 個まで)",
            "{primaries} primary partition(s); mbr2gpt allows at most 3"
        ),
    ));
    let logicals = m.parts.iter().filter(|p| p.logical).count();
    c.push(Check::new(
        "extended",
        if m.extended.is_none() && logicals == 0 { Status::Ok } else { Status::Fail },
        t("拡張/論理パーティション", "Extended/logical partitions"),
        tr!(
            "拡張コンテナ: {}、論理パーティション {} 個 — mbr2gpt は拡張パーティションのあるディスクを変換できません",
            "extended container present: {}, logical partitions: {} — mbr2gpt cannot convert a disk that has them",
            m.extended.is_some(),
            logicals
        ),
    ));
    let nactive = m.parts.iter().filter(|p| p.boot).count();
    c.push(Check::new(
        "active",
        if nactive == 1 { Status::Ok } else { Status::Fail },
        t("アクティブパーティション", "Active partition"),
        tr!(
            "アクティブ (0x80) フラグは {nactive} 個 (ちょうど 1 個のシステムパーティションが必要)",
            "{nactive} partition(s) carry the 0x80 active flag; exactly one (the system partition) is required"
        ),
    ));
    for p in &m.parts {
        if convert::mbr_to_gpt_type(p.mbr_type).is_none() {
            c.push(Check::new(
                "type",
                Status::Fail,
                t("未対応のパーティション種別", "Unsupported partition type"),
                format!(
                    "partition #{} has MBR type 0x{:02x}, which Windows does not map to a GPT type",
                    p.number, p.mbr_type
                ),
            ));
        }
    }
    match convert::usable(ss, total) {
        Some((first, last)) => {
            for p in &m.parts {
                if p.start_lba < first {
                    c.push(
                        Check::new(
                            "gpt-area",
                            Status::Fail,
                            t("GPT 領域との重複", "Overlap with GPT areas"),
                            format!(
                                "partition #{} starts at sector {}, inside the GPT's first {first} sectors",
                                p.number, p.start_lba
                            ),
                        )
                        .fix(tr!(
                            "パーティション #{} の先頭が GPT の領域と {} バイト重なっています — このままでは変換できません (MBR のパーティションは partmove move では動かせません)",
                            "partition #{}'s start overlaps the GPT area by {} bytes — this layout cannot be converted as is (partmove move does not move MBR partitions)",
                            p.number,
                            (first - p.start_lba) * ss
                        )),
                    );
                }
                if p.end_lba() > last + 1 {
                    c.push(
                        Check::new(
                            "gpt-area",
                            Status::Fail,
                            t("GPT 領域との重複", "Overlap with GPT areas"),
                            format!(
                                "partition #{} ends at sector {}, inside the backup GPT's {} sectors",
                                p.number,
                                p.end_lba(),
                                total - 1 - last
                            ),
                        )
                        .fix(tr!(
                            "先にパーティション #{} の末尾を {} バイト以上縮めてください (ディスクの管理の「ボリュームの縮小」か diskpart の shrink。partmove resize は MBR ディスクを扱いません)",
                            "shrink partition #{}'s tail by at least {} bytes first (Disk Management's Shrink Volume, or diskpart shrink; partmove resize does not handle MBR disks)",
                            p.number,
                            (p.end_lba() - (last + 1)) * ss
                        )),
                    );
                }
            }
        }
        None => c.push(Check::new(
            "gpt-area",
            Status::Fail,
            t("GPT 領域", "GPT areas"),
            t("ディスクが小さすぎて GPT を置けません", "the disk is too small to hold a GPT"),
        )),
    }

    // ---- host facts (fail closed on None) ----
    c.push(Check::new(
        "sysdisk",
        Status::Ok,
        t("対象ディスク", "Target disk"),
        tr!("disk {disk} は実行中の Windows のディスク", "disk {disk} holds the running Windows"),
    ));
    match (f.os_part, f.os_flags) {
        (Some(n), Some((_, true))) => c.push(Check::new(
            "ospart",
            Status::Ok,
            t("実行中の Windows パーティション", "Running Windows partition"),
            tr!("パーティション #{n} (IsBoot)", "partition #{n} (IsBoot)"),
        )),
        (Some(n), Some((s, b))) => c.push(Check::new(
            "ospart",
            Status::Fail,
            t("実行中の Windows パーティション", "Running Windows partition"),
            tr!(
                "パーティション #{n} のフラグが異常です (IsSystem={s} IsBoot={b})",
                "partition #{n} has unexpected flags (IsSystem={s} IsBoot={b})"
            ),
        )),
        (Some(n), None) => c.push(Check::new(
            "ospart",
            Status::Fail,
            t("実行中の Windows パーティション", "Running Windows partition"),
            tr!("パーティション #{n} の Get-Partition フラグを読めませんでした", "cannot read partition #{n}'s Get-Partition flags"),
        )),
        (None, _) => c.push(Check::new(
            "ospart",
            Status::Fail,
            t("実行中の Windows パーティション", "Running Windows partition"),
            t(
                "このディスク上に実行中の Windows のパーティションを特定できませんでした",
                "cannot identify the running Windows' partition on this disk",
            ),
        )),
    }
    match f.sys_flags {
        Some((true, _)) => c.push(Check::new(
            "sysvol",
            Status::Ok,
            t("システムパーティション", "System partition"),
            t(
                "アクティブなパーティションが Windows のブート (IsSystem) パーティション",
                "the active partition is Windows' IsSystem (boot) partition",
            ),
        )),
        Some((false, _)) => c.push(Check::new(
            "sysvol",
            Status::Fail,
            t("システムパーティション", "System partition"),
            t(
                "アクティブな MBR パーティションは Windows の IsSystem パーティションではありません",
                "the active MBR partition is not the one Windows reports IsSystem",
            ),
        )),
        None => c.push(Check::new(
            "sysvol",
            Status::Fail,
            t("システムパーティション", "System partition"),
            t(
                "アクティブなパーティションの Get-Partition フラグを読めませんでした",
                "cannot read the active partition's Get-Partition flags",
            ),
        )),
    }
    match f.bcd_os {
        Some(true) => c.push(Check::new(
            "bcd",
            Status::Ok,
            "BCD",
            t("既定ブートエントリは実行中の Windows を指しています", "the default boot entry points at the running Windows"),
        )),
        Some(false) => c.push(Check::new(
            "bcd",
            Status::Fail,
            "BCD",
            t(
                "BCD の既定エントリは実行中の Windows パーティションを指していません (マルチブート/壊れた BCD)",
                "the BCD default entry does not point at the running Windows partition (multi-boot or damaged BCD)",
            ),
        )),
        None => c.push(Check::new("bcd", Status::Fail, "BCD", t("BCD の既定エントリを読めませんでした", "cannot read the BCD default entry"))),
    }
    match f.firmware {
        Some(Firmware::Bios) => c.push(Check::new(
            "firmware",
            Status::Ok,
            t("ファームウェア", "Firmware"),
            t("現在の起動は BIOS (Legacy) — 変換の対象", "the running boot is BIOS (Legacy) — convertible"),
        )),
        Some(Firmware::Uefi) => c.push(Check::new(
            "firmware",
            Status::Fail,
            t("ファームウェア", "Firmware"),
            t("すでに UEFI 起動です — mbr2gpt は BIOS 起動のシステム専用", "already booted UEFI — mbr2gpt is for BIOS-booted systems"),
        )),
        _ => c.push(Check::new(
            "firmware",
            Status::Fail,
            t("ファームウェア", "Firmware"),
            t(
                "ファームウェア種別を読めませんでした (GetFirmwareType) — 拒否",
                "cannot read the firmware type (GetFirmwareType) — refusing",
            ),
        )),
    }
    let esp = esp_bytes(ss);
    let need = esp + SHRINK_SLACK;
    match f.os_shrinkable {
        Some(sh) if sh >= need => c.push(Check::new(
            "esp",
            Status::Ok,
            t("ESP 用の縮小量", "Room for the ESP"),
            tr!(
                "OS パーティションは {} 縮められます (ESP {} + 余裕 {})",
                "the OS partition can shrink {} (ESP {} + {} headroom)",
                mib(sh),
                mib(esp),
                mib(SHRINK_SLACK)
            ),
        )),
        Some(sh) => c.push(
            Check::new(
                "esp",
                Status::Fail,
                t("ESP 用の縮小量", "Room for the ESP"),
                tr!(
                    "OS パーティションは {} しか縮められません (ESP {} + 余裕 {} が必要)",
                    "the OS partition can only shrink {}; the ESP needs {} plus {} headroom",
                    mib(sh),
                    mib(esp),
                    mib(SHRINK_SLACK)
                ),
            )
            .fix(t(
                "C: の空きを増やすかディスクを整理してから再試行してください",
                "free space inside C: or clean the disk up and retry",
            )),
        ),
        None => c.push(Check::new(
            "esp",
            Status::Fail,
            t("ESP 用の縮小量", "Room for the ESP"),
            t("OS パーティションの縮小可能量を読めませんでした", "cannot read how far the OS partition can shrink"),
        )),
    }
    match &f.bde {
        None => c.push(Check::new(
            "bitlocker",
            Status::Fail,
            "BitLocker",
            t("ボリューム一覧か BitLocker 状態を読めませんでした", "cannot enumerate volumes or read the BitLocker state"),
        )),
        Some(vols) => {
            let mut worst = Status::Ok;
            let mut detail = Vec::new();
            let mut fix = String::new();
            for (name, b) in vols {
                match b {
                    Bde::Protected => {
                        worst = Status::Fail;
                        detail.push(tr!("{name} は保護が有効", "{name} has protection on"));
                        fix = tr!(
                            "先に保護を中断してください: Suspend-BitLocker -MountPoint {name} -RebootCount 0 (または manage-bde -protectors -disable {name})",
                            "suspend protection first: Suspend-BitLocker -MountPoint {name} -RebootCount 0 (or manage-bde -protectors -disable {name})"
                        );
                    }
                    Bde::Converting => {
                        worst = Status::Fail;
                        detail.push(tr!("{name} は暗号化/解除の途中", "{name} is mid-encryption/decryption"));
                    }
                    Bde::Locked => {
                        worst = Status::Fail;
                        detail.push(tr!("{name} はロック中", "{name} is locked"));
                    }
                    Bde::Unknown => {
                        worst = Status::Fail;
                        detail.push(tr!("{name} の状態不明", "{name}'s state is unknown"));
                    }
                    Bde::Suspended => {
                        if worst == Status::Ok {
                            worst = Status::Warn;
                        }
                        detail.push(tr!(
                            "{name} は保護が中断中 — 変換できますが、UEFI 切替後に保護機能を削除・再作成して再開が必要",
                            "{name}'s protection is suspended — convertible; after the UEFI switch delete and recreate the protectors, then resume"
                        ));
                    }
                    Bde::Clear => {}
                }
            }
            if detail.is_empty() {
                detail.push(t("暗号化ボリュームなし", "no encrypted volumes").to_string());
            }
            let mut chk = Check::new("bitlocker", worst, "BitLocker", detail.join("; "));
            if !fix.is_empty() {
                chk = chk.fix(fix);
            }
            c.push(chk);
        }
    }
    match f.preos {
        Some(false) => c.push(Check::new("preos", Status::Ok, "PreOS", t("起動時実行の予約なし", "no PreOS queue reserved"))),
        Some(true) => c.push(
            Check::new(
                "preos",
                Status::Fail,
                "PreOS",
                t(
                    "起動時実行 (PreOS) のキューが予約されています — そのままでは変換できません",
                    "a PreOS queue is reserved — conversion cannot proceed while it is",
                ),
            )
            .fix(t("`partmove preos --cancel` で取り消してください", "cancel it first: `partmove preos --cancel`")),
        ),
        None => c.push(Check::new(
            "preos",
            Status::Fail,
            "PreOS",
            t("PreOS の予約状態を読めませんでした", "cannot read the PreOS reservation state"),
        )),
    }
    match (&f.tool, f.build) {
        (Some(path), b) => c.push(Check::new(
            "tool",
            Status::Ok,
            "mbr2gpt.exe",
            tr!("{path} (Windows ビルド {})", "{path} (Windows build {})", b.map_or_else(|| "?".to_string(), |b| b.to_string())),
        )),
        (None, _) => c.push(Check::new(
            "tool",
            Status::Fail,
            "mbr2gpt.exe",
            t(
                "%windir%\\System32\\mbr2gpt.exe がありません (Windows 10 1703 以降が必要)",
                "no %windir%\\System32\\mbr2gpt.exe (needs Windows 10 1703+)",
            ),
        )),
    }
    match f.fast_start {
        Some(true) => c.push(
            Check::new(
                "faststart",
                Status::Warn,
                t("高速スタートアップ", "Fast startup"),
                t(
                    "高速スタートアップ/休止ファイルが有効 — 「シャットダウン」はカーネルを休眠します",
                    "fast startup/hibernation is on — a plain \"shut down\" hibernates the kernel",
                ),
            )
            .fix(t(
                "再起動 (`shutdown /r /t 0`) するか `powercfg /h off` 後に `shutdown /s /t 0` で完全シャットダウンしてください",
                "do a full shutdown: `shutdown /r /t 0`, or `powercfg /h off` then `shutdown /s /t 0`",
            )),
        ),
        Some(false) => c.push(Check::new(
            "faststart",
            Status::Ok,
            t("高速スタートアップ", "Fast startup"),
            t("高速スタートアップなし・休止イメージなし", "fast startup off, no hibernation image"),
        )),
        None => c.push(
            Check::new(
                "faststart",
                Status::Warn,
                t("高速スタートアップ", "Fast startup"),
                t(
                    "高速スタートアップの状態を読めませんでした — 念のため完全シャットダウンしてください",
                    "cannot read the fast-startup state — do a full shutdown anyway",
                ),
            )
            .fix(t("`shutdown /r /t 0` (再起動は常に完全)", "`shutdown /r /t 0` (a restart is always a full cycle)")),
        ),
    }
    c.push(Check::new(
        "uefi-switch",
        Status::Warn,
        t("ファームウェア切替", "Firmware switch"),
        t(
            "変換後のディスクは UEFI でしか起動しません — 再起動前にファームウェアを UEFI (CSM/Legacy 無効) に切り替えてください。UEFI 非対応の機種では起動しなくなります",
            "the converted disk boots UEFI only — switch the firmware to UEFI (CSM/Legacy off) before restarting; a BIOS-only machine will not boot",
        ),
    ));
    c.push(Check::new(
        "mode",
        Status::Ok,
        t("変換の実行", "Conversion run"),
        tr!(
            "実行: mbr2gpt.exe /convert /disk:{disk} /allowFullOS /logs:<dir> (/allowFullOS は稼働中 OS からの実行に必須)",
            "will run: mbr2gpt.exe /convert /disk:{disk} /allowFullOS /logs:<dir> (/allowFullOS is required when launched from the running OS)"
        ),
    ));
    c
}

/// The check appended after `mbr2gpt /validate` actually ran (dry run or
/// apply): rc must be 0; the detail carries the rc and the log tail.
pub fn validate_check(rc: i32, out_tail: &str, logs: &std::path::Path) -> Check {
    let (st, head) = if rc == 0 {
        (
            Status::Ok,
            tr!("成功 (終了コード 0)", "passed (exit 0)"),
        )
    } else {
        (
            Status::Fail,
            tr!(
                "終了コード {rc} — {}",
                "exit {rc} — {}",
                rc_text(rc)
            ),
        )
    };
    let mut detail = head;
    if !out_tail.is_empty() {
        let _ = write!(detail, "; {}", out_tail);
    }
    let _ = write!(detail, " (logs: {})", logs.display());
    Check::new("validate", st, "mbr2gpt /validate", detail)
}

/// Post-conversion verification (pure): `before` are the disk's MBR partitions
/// (Windows numbers), `after` the GPT entries Windows now reports. The rules
/// from the issue spec: every old partition keeps its start; every length is
/// unchanged except the OS partition, which shrinks by about the ESP; exactly
/// one new ESP appears inside the OS partition's old range; 0x27 keeps its
/// recovery type + attributes; the old system partition becomes basic data;
/// nothing overlaps.
pub fn verify_after(before: &[Part], after: &[Entry], os_num: u32, ss: u64) -> Result<(), String> {
    let os = before
        .iter()
        .find(|p| p.number == os_num)
        .ok_or("internal: the OS partition is missing from the pre-conversion table")?;
    let esp = esp_bytes(ss) / ss; // sectors
    let tol = SHRINK_TOL / ss;
    for p in before {
        let Some(e) = after.iter().find(|e| e.first_lba == p.start_lba) else {
            return Err(format!("partition #{} (start LBA {}) is gone after the conversion", p.number, p.start_lba));
        };
        let new_len = e.last_lba + 1 - e.first_lba;
        if p.number == os_num {
            if new_len > p.len_lba {
                return Err("the OS partition grew during the conversion".into());
            }
            let shrunk = p.len_lba - new_len;
            if !(esp..=esp + tol).contains(&shrunk) {
                return Err(format!(
                    "the OS partition shrank by {} MiB; expected about {} MiB for the ESP",
                    shrunk * ss / MIB,
                    esp * ss / MIB
                ));
            }
        } else if new_len != p.len_lba {
            return Err(format!(
                "partition #{} changed length ({} -> {} MiB)",
                p.number,
                p.len_lba * ss / MIB,
                new_len * ss / MIB
            ));
        }
        let want = convert::mbr_to_gpt_type(p.mbr_type).unwrap_or(guid::BASIC_DATA);
        if e.ptype != want {
            return Err(format!("partition #{} has the wrong GPT type ({})", p.number, e.ptype));
        }
        if p.mbr_type == 0x27 && e.attrs != guid::ATTR_RECOVERY {
            return Err(format!("partition #{} is recovery but lost its attributes ({:#x})", p.number, e.attrs));
        }
    }
    // new entries: ESP (exactly one, inside the OS partition's old range) and
    // possibly an MSR — anything else is a failure
    let news: Vec<&Entry> = after.iter().filter(|e| !before.iter().any(|p| p.start_lba == e.first_lba)).collect();
    let esps: Vec<&&Entry> = news.iter().filter(|e| e.ptype == guid::EFI).collect();
    if esps.len() != 1 {
        return Err(format!("expected exactly one new ESP after the conversion, found {}", esps.len()));
    }
    let esp_e = esps[0];
    if esp_e.first_lba < os.start_lba || esp_e.last_lba >= os.end_lba() {
        return Err("the new ESP is not inside the OS partition's old range".into());
    }
    for e in &news {
        if e.ptype != guid::EFI && e.ptype != guid::MSR {
            return Err(format!("an unexpected new partition appeared (type {})", e.ptype));
        }
    }
    let mut sorted: Vec<&Entry> = after.iter().collect();
    sorted.sort_by_key(|e| e.first_lba);
    for w in sorted.windows(2) {
        if w[0].last_lba >= w[1].first_lba {
            return Err(format!(
                "converted partitions overlap (LBA {}-{} and {}-{})",
                w[0].first_lba, w[0].last_lba, w[1].first_lba, w[1].last_lba
            ));
        }
    }
    Ok(())
}

/// `partmove convert`'s one-line description for the gate and the run log.
pub fn describe(disk: u32, p: &Plan) -> String {
    if p.already {
        tr!("disk {disk} はすでに GPT", "disk {disk} is already GPT")
    } else {
        tr!(
            "convert disk {disk}: MBR -> GPT (システムディスク — mbr2gpt.exe が実行、以後 UEFI 起動のみ)",
            "convert disk {disk}: MBR -> GPT (system disk — mbr2gpt.exe runs it; UEFI boot only afterwards)"
        )
    }
}

/// `partmove convert`'s detail lines for the text plan.
pub fn plan_lines(p: &Plan, ss: u64) -> String {
    let mut s = String::new();
    if p.already {
        let _ = writeln!(s, "  (already GPT — nothing to change)");
        return s;
    }
    for part in &p.parts {
        let kind = format!("0x{:02x} -> {}", part.mbr_type, part.gpt_type.type_name());
        let mark = if part.number == p.os_num {
            "  (OS partition — shrinks for the ESP)"
        } else if part.boot {
            "  (active system partition — becomes a plain data partition)"
        } else {
            ""
        };
        let _ = writeln!(
            s,
            "  #{:<3} {:<24} {} @ {}{}",
            part.number,
            kind,
            mib(part.len_lba * ss),
            mib(part.start_lba * ss),
            mark
        );
    }
    let _ = writeln!(s, "  + new efi    {} carved off partition #{} by mbr2gpt", mib(p.esp_bytes), p.os_num);
    let _ = writeln!(s, "  execution : mbr2gpt.exe /convert /disk:<n> /allowFullOS /logs:<dir>");
    let _ = writeln!(s, "  after this the disk boots UEFI only — switch the firmware before restarting");
    s
}

/// What the user must do next (printed after a successful run). `sys_num` is
/// the old system partition's number on the converted disk (the GPT renumbers);
/// `suspended` are BitLocker volumes left suspended; `bcd_partial` is
/// mbr2gpt's rc 100.
pub fn next_steps(disk: u32, sys_num: u32, suspended: &[String], bcd_partial: bool) -> Vec<String> {
    let mut v = Vec::new();
    v.push(tr!(
        "次の手順: 再起動前にファームウェアの設定を UEFI 起動 (CSM/Legacy 無効) に切り替えてください — 変換後のディスクは BIOS では起動しません",
        "Next: switch the firmware to UEFI boot (CSM/Legacy off) before restarting — the converted disk does not boot BIOS"
    ));
    v.push(tr!(
        "完全シャットダウンは `shutdown /r /t 0` (再起動は常に完全) か、高速スタートアップ有効時は `powercfg /h off` 後に `shutdown /s /t 0`",
        "a full shutdown is `shutdown /r /t 0` (a restart is always full), or with fast startup on, `powercfg /h off` then `shutdown /s /t 0`"
    ));
    for v_ in suspended {
        v.push(tr!(
            "{v_} の BitLocker は中断したままです。UEFI 起動後、既存の保護機能を削除して作り直し、再開してください \
             (manage-bde -protectors -get {v_} で保護機能を確認、削除・再作成後に Resume-BitLocker {v_})",
            "BitLocker on {v_} is still suspended. After the UEFI boot, delete the existing protectors and create new ones, then resume \
             (list them with manage-bde -protectors -get {v_}; delete and recreate, then Resume-BitLocker {v_})"
        ));
    }
    v.push(tr!(
        "旧システムパーティション (#{sys_num}) は起動に使われず、ドライブ文字が付くことがあります。不要なら `partmove letter {disk} {sys_num} --remove --apply --allow-system-disk` で外せます",
        "the old system partition (#{sys_num}) is no longer used to boot and may get a drive letter; remove it with `partmove letter {disk} {sys_num} --remove --apply --allow-system-disk` if unwanted"
    ));
    if bcd_partial {
        v.push(tr!(
            "注意: mbr2gpt は GPT 化に成功したものの BCD の一部を復元できませんでした — 再起動前に `bcdedit /enum all` を確認してください",
            "warning: mbr2gpt converted to GPT but could not restore some BCD entries — check `bcdedit /enum all` before restarting"
        ));
    }
    v
}

fn mib(v: u64) -> String {
    format!("{:.1} MiB", v as f64 / MIB as f64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::convert::{MbrTable, Part};
    use crate::guid::Guid;

    fn mbr_part(number: u32, start: u64, len: u64, mbr_type: u8, boot: bool, logical: bool) -> Part {
        Part {
            number,
            start_lba: start,
            len_lba: len,
            mbr_type,
            gpt_type: convert::mbr_to_gpt_type(mbr_type).unwrap_or(guid::BASIC_DATA),
            logical,
            boot,
            slot: None,
            ebr: None,
        }
    }

    /// A healthy BIOS system disk: System Reserved 500 MB active, Windows 30 GB,
    /// recovery 1 GB (0x27), all inside the usable GPT area of a 32 GB / 512e disk.
    fn sys_mbr() -> MbrTable {
        let ss = 512;
        let _ = ss;
        MbrTable {
            signature: 0x1234_5678,
            slots: [None, None, None, None],
            parts: vec![
                mbr_part(1, 2048, 1_024_000, 0x07, true, false),      // 500 MiB, active
                mbr_part(2, 1_026_048, 62_000_000, 0x07, false, false), // ~30 GiB Windows
                mbr_part(3, 63_026_048, 2_097_152, 0x27, false, false), // 1 GiB recovery
            ],
            ebr_lbas: vec![],
            extended: None,
        }
    }

    fn good_facts() -> HostFacts {
        HostFacts {
            firmware: Some(Firmware::Bios),
            os_part: Some(2),
            os_flags: Some((false, true)),
            sys_flags: Some((true, false)),
            bcd_os: Some(true),
            os_shrinkable: Some(10 << 30),
            bde: Some(vec![]),
            preos: Some(false),
            tool: Some(r"C:\Windows\System32\mbr2gpt.exe".to_string()),
            build: Some(22631),
            fast_start: Some(false),
        }
    }

    fn fails(c: &[Check]) -> Vec<&'static str> {
        c.iter().filter(|c| c.status == Status::Fail).map(|c| c.id).collect()
    }

    #[test]
    fn args_built() {
        let a = args(Op::Validate, 3, std::path::Path::new(r"C:\Temp\m2g"));
        assert_eq!(a, vec!["/validate", "/disk:3", "/allowFullOS", "/logs:C:\\Temp\\m2g"]);
        let b = args(Op::Convert, 0, std::path::Path::new(r"D:\x y"));
        assert_eq!(b[0], "/convert");
        assert_eq!(b[1], "/disk:0");
        assert_eq!(b[2], "/allowFullOS");
        assert_eq!(b[3], "/logs:D:\\x y");
    }

    #[test]
    fn rc_meanings() {
        for rc in [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 100] {
            let (ja, en) = rc_meaning(rc);
            assert_ne!(en, "unknown exit code", "rc {rc}");
            assert!(!ja.is_empty());
        }
        assert_eq!(rc_meaning(42).1, "unknown exit code");
        assert_eq!(rc_meaning(7).1, "the disk layout is unsuitable for conversion");
        assert_eq!(rc_text(0), "成功"); // tests default to Japanese (before lang::init)
    }

    #[test]
    fn firmware_parsing() {
        assert_eq!(Firmware::parse("UEFI"), Firmware::Uefi);
        assert_eq!(Firmware::parse("uefi\n"), Firmware::Uefi);
        assert_eq!(Firmware::parse("BIOS"), Firmware::Bios);
        assert_eq!(Firmware::parse("Legacy"), Firmware::Bios);
        assert_eq!(Firmware::parse(""), Firmware::Unknown);
        assert_eq!(Firmware::parse("weird"), Firmware::Unknown);
    }

    #[test]
    fn bde_classification() {
        let st = |c: u32, locked: bool| bitlocker::VolumeState { conversion: c, percent: 0, locked };
        assert_eq!(bde_classify(&st(0, false), None), Bde::Clear);
        assert_eq!(bde_classify(&st(0, false), Some(false)), Bde::Clear);
        assert_eq!(bde_classify(&st(0, false), Some(true)), Bde::Protected);
        assert_eq!(bde_classify(&st(1, false), Some(true)), Bde::Protected);
        assert_eq!(bde_classify(&st(1, false), Some(false)), Bde::Suspended);
        assert_eq!(bde_classify(&st(1, false), None), Bde::Unknown);
        assert_eq!(bde_classify(&st(1, true), Some(true)), Bde::Locked);
        assert_eq!(bde_classify(&st(1, true), Some(false)), Bde::Locked);
        assert_eq!(bde_classify(&st(2, false), Some(false)), Bde::Converting);
        assert_eq!(bde_classify(&st(5, false), Some(false)), Bde::Converting);
        assert_eq!(bde_classify(&st(9, false), Some(false)), Bde::Unknown);
    }

    #[test]
    fn esp_size() {
        assert_eq!(esp_bytes(512), 100 * MIB);
        assert_eq!(esp_bytes(4096), 260 * MIB);
    }

    #[test]
    fn checks_clean() {
        let m = sys_mbr();
        let c = checks(&good_facts(), &m, 512, 67_108_864, 0);
        assert_eq!(fails(&c), Vec::<&'static str>::new(), "unexpected fails: {c:?}");
        let warns: Vec<_> = c.iter().filter(|c| c.status == Status::Warn).map(|c| c.id).collect();
        assert_eq!(warns, vec!["uefi-switch"]);
    }

    #[test]
    fn checks_fail_closed() {
        let m = sys_mbr();
        let mut f = good_facts();
        f.firmware = None;
        f.os_part = None;
        f.sys_flags = None;
        f.bcd_os = None;
        f.os_shrinkable = None;
        f.bde = None;
        f.preos = None;
        f.tool = None;
        f.fast_start = None;
        let c = checks(&f, &m, 512, 67_108_864, 0);
        let fs = fails(&c);
        for id in ["ospart", "sysvol", "bcd", "firmware", "esp", "bitlocker", "preos", "tool"] {
            assert!(fs.contains(&id), "missing fail for {id}");
        }
        assert!(c.iter().any(|c| c.id == "faststart" && c.status == Status::Warn));
    }

    #[test]
    fn checks_mbr_prereqs() {
        // >3 primaries
        let mut m = sys_mbr();
        m.parts.push(mbr_part(4, 65_500_000, 1_000_000, 0x07, false, false));
        let c = checks(&good_facts(), &m, 512, 67_108_864, 0);
        assert!(fails(&c).contains(&"count"));

        // extended/logicals
        let mut m = sys_mbr();
        m.extended = Some((65_000_000, 2_000_000));
        m.parts.push(mbr_part(5, 65_001_000, 1_000_000, 0x07, false, true));
        let c = checks(&good_facts(), &m, 512, 67_108_864, 0);
        assert!(fails(&c).contains(&"extended"));

        // zero active
        let mut m = sys_mbr();
        m.parts[0].boot = false;
        assert!(fails(&checks(&good_facts(), &m, 512, 67_108_864, 0)).contains(&"active"));
        // two actives
        let mut m = sys_mbr();
        m.parts[1].boot = true;
        assert!(fails(&checks(&good_facts(), &m, 512, 67_108_864, 0)).contains(&"active"));

        // unknown type
        let mut m = sys_mbr();
        m.parts[2].mbr_type = 0x12;
        assert!(fails(&checks(&good_facts(), &m, 512, 67_108_864, 0)).contains(&"type"));

        // LDM
        let mut m = sys_mbr();
        m.parts[2].mbr_type = 0x42;
        assert!(fails(&checks(&good_facts(), &m, 512, 67_108_864, 0)).contains(&"contents"));

        // last partition reaches into the backup GPT area
        let mut m = sys_mbr();
        m.parts[2].len_lba = 67_108_864 - m.parts[2].start_lba - 1; // leaves only LBA-1 for the table
        assert!(fails(&checks(&good_facts(), &m, 512, 67_108_864, 0)).contains(&"gpt-area"));
    }

    #[test]
    fn checks_host_facts() {
        let m = sys_mbr();
        // UEFI firmware refuses
        let mut f = good_facts();
        f.firmware = Some(Firmware::Uefi);
        assert!(fails(&checks(&f, &m, 512, 67_108_864, 0)).contains(&"firmware"));
        // unknown firmware refuses
        f.firmware = Some(Firmware::Unknown);
        assert!(fails(&checks(&f, &m, 512, 67_108_864, 0)).contains(&"firmware"));
        // BCD pointing elsewhere refuses
        let mut f = good_facts();
        f.bcd_os = Some(false);
        assert!(fails(&checks(&f, &m, 512, 67_108_864, 0)).contains(&"bcd"));
        // not enough shrink room
        let mut f = good_facts();
        f.os_shrinkable = Some(50 * MIB);
        assert!(fails(&checks(&f, &m, 512, 67_108_864, 0)).contains(&"esp"));
        // PreOS queued
        let mut f = good_facts();
        f.preos = Some(true);
        assert!(fails(&checks(&f, &m, 512, 67_108_864, 0)).contains(&"preos"));
        // OS partition not flagged IsBoot
        let mut f = good_facts();
        f.os_flags = Some((false, false));
        assert!(fails(&checks(&f, &m, 512, 67_108_864, 0)).contains(&"ospart"));
        // active partition is not Windows' IsSystem
        let mut f = good_facts();
        f.sys_flags = Some((false, false));
        assert!(fails(&checks(&f, &m, 512, 67_108_864, 0)).contains(&"sysvol"));
    }

    #[test]
    fn checks_bitlocker() {
        let m = sys_mbr();
        let mut f = good_facts();
        f.bde = Some(vec![("C:".into(), Bde::Protected)]);
        let c = checks(&f, &m, 512, 67_108_864, 0);
        let b = c.iter().find(|c| c.id == "bitlocker").unwrap();
        assert_eq!(b.status, Status::Fail);
        assert!(b.fix.contains("protectors -disable") || b.fix.contains("Suspend-BitLocker"));

        f.bde = Some(vec![("C:".into(), Bde::Suspended)]);
        let c = checks(&f, &m, 512, 67_108_864, 0);
        assert_eq!(c.iter().find(|c| c.id == "bitlocker").unwrap().status, Status::Warn);
        assert!(!fails(&c).contains(&"bitlocker"));

        f.bde = Some(vec![("C:".into(), Bde::Converting)]);
        assert!(fails(&checks(&f, &m, 512, 67_108_864, 0)).contains(&"bitlocker"));
        f.bde = Some(vec![("C:".into(), Bde::Locked)]);
        assert!(fails(&checks(&f, &m, 512, 67_108_864, 0)).contains(&"bitlocker"));
        f.bde = Some(vec![("C:".into(), Bde::Unknown)]);
        assert!(fails(&checks(&f, &m, 512, 67_108_864, 0)).contains(&"bitlocker"));
    }

    #[test]
    fn validate_result() {
        let ok = validate_check(0, "", std::path::Path::new(r"C:\x"));
        assert_eq!(ok.status, Status::Ok);
        assert!(!ok.detail.contains("mbr2gpt"), "the title already names the tool: {}", ok.detail);
        let bad = validate_check(7, "some tail", std::path::Path::new(r"C:\x"));
        assert_eq!(bad.status, Status::Fail);
        assert!(bad.detail.contains("unsuitable") || bad.detail.contains("適さない"));
    }

    fn gpt_entry(first_lba: u64, last_lba: u64, ptype: Guid, attrs: u64) -> Entry {
        Entry { index: 0, ptype, id: Guid::from_str_const("00000000-0000-0000-0000-000000000000"), first_lba, last_lba, attrs }
    }

    /// The after-conversion GPT layout matching sys_mbr(): same starts, OS
    /// shrunk by ~100 MiB, ESP in the freed tail of the old OS range.
    fn converted(parts: &[Part], os_num: u32, ss: u64) -> Vec<Entry> {
        let esp = esp_bytes(ss) / ss;
        let mut v: Vec<Entry> = parts
            .iter()
            .map(|p| {
                let (len, ty, attrs) = if p.number == os_num {
                    (p.len_lba - esp, convert::mbr_to_gpt_type(p.mbr_type).unwrap(), 0)
                } else {
                    (
                        p.len_lba,
                        convert::mbr_to_gpt_type(p.mbr_type).unwrap(),
                        if p.mbr_type == 0x27 { guid::ATTR_RECOVERY } else { 0 },
                    )
                };
                gpt_entry(p.start_lba, p.start_lba + len - 1, ty, attrs)
            })
            .collect();
        let os = parts.iter().find(|p| p.number == os_num).unwrap();
        v.push(gpt_entry(os.end_lba() - esp, os.end_lba() - 1, guid::EFI, 0));
        v
    }

    #[test]
    fn verify_ok() {
        let parts = sys_mbr().parts;
        let after = converted(&parts, 2, 512);
        assert!(verify_after(&parts, &after, 2, 512).is_ok(), "{}", verify_after(&parts, &after, 2, 512).unwrap_err());
        // an MSR appearing too is fine
        let mut after = converted(&parts, 2, 512);
        after.push(gpt_entry(34, 2000, guid::MSR, 0));
        assert!(verify_after(&parts, &after, 2, 512).is_ok());
    }

    #[test]
    fn verify_failures() {
        let parts = sys_mbr().parts;
        let ss = 512;
        let esp = esp_bytes(ss) / ss;

        // a partition vanished
        let mut after = converted(&parts, 2, ss);
        after.remove(0);
        assert!(verify_after(&parts, &after, 2, ss).is_err());

        // a start moved
        let mut after = converted(&parts, 2, ss);
        after[0].first_lba += 2048;
        after[0].last_lba += 2048;
        assert!(verify_after(&parts, &after, 2, ss).is_err());

        // a non-OS length changed
        let mut after = converted(&parts, 2, ss);
        after[0].last_lba -= 100;
        assert!(verify_after(&parts, &after, 2, ss).is_err());

        // the OS shrank too little for the ESP
        let mut after = converted(&parts, 2, ss);
        let osi = 1;
        after[osi].last_lba += esp / 2; // shrunk only ~50 MiB
        assert!(verify_after(&parts, &after, 2, ss).is_err());

        // recovery lost its type
        let mut after = converted(&parts, 2, ss);
        after[2].ptype = guid::BASIC_DATA;
        assert!(verify_after(&parts, &after, 2, ss).is_err());

        // recovery lost its attributes
        let mut after = converted(&parts, 2, ss);
        after[2].attrs = 0;
        assert!(verify_after(&parts, &after, 2, ss).is_err());

        // no ESP
        let mut after = converted(&parts, 2, ss);
        after.retain(|e| e.ptype != guid::EFI);
        assert!(verify_after(&parts, &after, 2, ss).is_err());

        // two ESPs
        let mut after = converted(&parts, 2, ss);
        after.push(gpt_entry(34, 40, guid::EFI, 0));
        assert!(verify_after(&parts, &after, 2, ss).is_err());

        // ESP outside the OS partition's old range
        let mut after = converted(&parts, 2, ss);
        let os = parts.iter().find(|p| p.number == 2).unwrap();
        let e = after.iter_mut().find(|e| e.ptype == guid::EFI).unwrap();
        e.first_lba = os.end_lba() + 100;
        e.last_lba = os.end_lba() + 100 + esp - 1;
        assert!(verify_after(&parts, &after, 2, ss).is_err());

        // an unexpected new partition type
        let mut after = converted(&parts, 2, ss);
        after.push(gpt_entry(34, 40, guid::BASIC_DATA, 0));
        assert!(verify_after(&parts, &after, 2, ss).is_err());

        // overlapping entries
        let mut after = converted(&parts, 2, ss);
        after[1].last_lba = after.last().unwrap().first_lba + 10;
        assert!(verify_after(&parts, &after, 2, ss).is_err());
    }

    #[test]
    fn steps_guidance() {
        let s = next_steps(0, 1, &["C:".to_string()], false);
        let flat = s.join("\n");
        assert!(flat.contains("UEFI"));
        assert!(flat.contains("shutdown"));
        assert!(flat.contains("protectors"));
        assert!(flat.contains("#1"));
        assert!(flat.contains("partmove letter 0 1 --remove --apply --allow-system-disk"));
        assert!(!flat.contains("BCD の一部"));
        let s = next_steps(0, 1, &[], true);
        assert!(s.join("\n").contains("BCD の一部"));
    }
}
