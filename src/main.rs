//! partmove: move a GPT partition's data (and table entry) to a new offset on the same disk.
//!
//! Intended use: Windows can only shrink a volume from its end and extend into space directly
//! after it. To grow C: when another partition sits right after it, shrink that partition
//! (diskpart), slide it right with this tool, then extend C: (diskpart).
//!
//! Safety design (see src/engine.rs, spec/PartMove.tla):
//! - dry run unless --apply; --apply shows the disk's model/serial/size/bus/partitions and
//!   waits for a typed confirmation (or --yes), and every --apply run is logged (src/confirm.rs)
//! - refuses the disk holding the running Windows unless --allow-system-disk
//! - before copying, the partition's GPT type is switched to a private GUID so Windows will not
//!   mount it (even after a crash / reboot) while its data is half-moved
//! - copy chunk size never exceeds the move distance, so re-copying the chunk that was in flight
//!   when interrupted is idempotent; progress is journaled after every chunk (`resume`)

#[cfg(test)]
mod preservation_tests;
mod fmt;
mod vss;
mod win;
mod winfs;

use partmove::alloc::{self, AllocJournal, AllocStore};
use partmove::clone::{self, Extent, NtfsGeom};
use partmove::engine::{self, Dev, Journal, JournalStore};
use partmove::lang::t as tl;
use partmove::support::{self, PartType, Style};
use partmove::tr;
use partmove::{attr, bitlocker, blockers, check, confirm, convert, copy, fmove, fsconvert, guid, image, json, media, ntfs, ntfsmap, pagefile, partops, preos, recluster, recover, resize, runlog, schedule, shrink, shrinkrun, splitmerge, sysconvert, wipe};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::exit;
use win::Disk;
use windows_sys::Win32::System::Ioctl::{PARTITION_STYLE_GPT, PARTITION_STYLE_MBR, PARTITION_STYLE_RAW};

const MIB: u64 = 1 << 20;

/// The process exit a command leaves for main to return (check mirrors chkdsk's exit code).
static EXIT_CODE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Temp-write + fsync + durable-rename of a journal text (both journal kinds use it).
fn write_journal(path: &Path, text: &str) -> Result<(), String> {
    use std::io::Write;
    // append ".tmp" (never with_extension: a journal named *.tmp would be the same
    // path, and create() would truncate the live journal)
    let mut tmp = path.to_path_buf().into_os_string();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    {
        let mut f = std::fs::File::create(&tmp).map_err(|e| format!("journal write: {e}"))?;
        f.write_all(text.as_bytes()).map_err(|e| format!("journal write: {e}"))?;
        f.sync_all().map_err(|e| format!("journal sync: {e}"))?;
    }
    // the rename must be durable too: a plain rename can be lost by a power failure,
    // rolling the on-disk journal back to an older state than the copy reached
    win::rename_durable(&tmp, path)
}

struct FileJournal<'a>(&'a Path);

impl JournalStore for FileJournal<'_> {
    fn save(&mut self, j: &Journal) -> Result<(), String> {
        write_journal(self.0, &j.to_text())
    }

    fn remove(&mut self) -> Result<(), String> {
        std::fs::remove_file(self.0).map_err(|e| format!("remove journal: {e}"))
    }
}

struct FileAllocJournal<'a>(&'a Path);

impl AllocStore for FileAllocJournal<'_> {
    fn save(&mut self, j: &AllocJournal) -> Result<(), String> {
        write_journal(self.0, &j.to_text())
    }

    fn remove(&mut self) -> Result<(), String> {
        std::fs::remove_file(self.0).map_err(|e| format!("remove journal: {e}"))
    }
}

struct Opts {
    apply: bool,
    allow_system_disk: bool,
    /// delete/format/set-type/set-attr on a protected partition (ESP, MSR, recovery, pagefile,
    /// BitLocker)
    force_system: bool,
    /// letter --remove
    remove: bool,
    journal: PathBuf,
    crash_after: Option<u64>,
    crash_chunks: Option<u64>,
    /// Identity captured by a GUI dry run.  Only JSON apply requests require
    /// it; an interactive CLI run is still protected by its live prompt.
    expected_device: Option<confirm::ExpectedDevice>,
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    partmove::lang::init(win::ui_language());
    // a fresh run log *under the schedule state root* gets the
    // SYSTEM/Administrators descriptor + BA owner at create — a plain create
    // could leave it owned by a user SID, which the scheduled run's trust
    // check must refuse. A user's own --log file keeps normal inheritance;
    // locking it to SY/BA would make it unreadable to its own owner
    runlog::set_creator(|p| match runlog::default_path("x").parent().and_then(|l| l.parent()) {
        Some(root) if p.starts_with(root) => win::create_append(p).map_err(std::io::Error::other),
        _ => std::fs::OpenOptions::new().create(true).append(true).open(p),
    });
    let args = confirm::init(args).unwrap_or_else(|e| {
        eprintln!("error: {e}");
        exit(2)
    });
    let doc = matches!(
        args.first().map(String::as_str),
        Some("disks" | "list" | "journal" | "pagefile" | "align-check" | "hibernate" | "shadows" | "preos")
    ) || (args.first().map(String::as_str) == Some("schedule") && args.get(1).map(String::as_str) == Some("list"));
    let r = match args.first().map(String::as_str) {
        Some("disks") if args.len() == 1 => cmd_disks(),
        Some("list") if args.len() == 2 => args[1].parse().map_err(|_| "bad disk number".into()).and_then(cmd_list),
        Some("align-check") if args.len() == 2 => args[1].parse().map_err(|_| "bad disk number".into()).and_then(cmd_align_check),
        Some("journal") => cmd_journal(&args[1..]),
        Some("move") => cmd_move(&args[1..]),
        Some("allocate") => cmd_allocate(&args[1..]),
        Some("split") => cmd_split(&args[1..]),
        Some("merge") => cmd_merge(&args[1..]),
        Some("create") => cmd_create(&args[1..]),
        Some("copy") => cmd_copy(&args[1..]),
        Some("convert") => cmd_convert(&args[1..]),
        Some("delete") => cmd_delete(&args[1..]),
        Some("format") => cmd_format(&args[1..]),
        Some("wipe") => cmd_wipe(&args[1..]),
        Some("recover") => cmd_recover(&args[1..]),
        Some("resize") => cmd_resize(&args[1..]),
        Some("check") => cmd_check(&args[1..]),
        Some("ntfs-map") => cmd_ntfs_map(&args[1..]),
        Some("ntfs-shrink") => cmd_ntfs_shrink(&args[1..]),
        Some("fsconvert") => cmd_fsconvert(&args[1..]),
        Some("recluster") => cmd_recluster(&args[1..]),
        Some("backup") => cmd_backup(&args[1..]),
        Some("restore") => cmd_restore(&args[1..]),
        Some("image-info") => cmd_image_info(&args[1..]),
        Some("schedule") => cmd_schedule(&args[1..]),
        Some("resume") => cmd_resume(&args[1..]),
        Some("preos") => cmd_preos(&args[1..]),
        Some("preos-run") => cmd_preos_run(),
        Some("media") => cmd_media(&args[1..]),
        Some("letter") => cmd_letter(&args[1..]),
        Some("label") => cmd_label(&args[1..]),
        Some("set-type") => cmd_set_type(&args[1..]),
        Some("set-attr") => cmd_set_attr(&args[1..]),
        Some("pagefile") => cmd_pagefile(&args[1..]),
        Some("hibernate") => cmd_hibernate(&args[1..]),
        Some("shadows") => cmd_shadows(&args[1..]),
        Some("diag") => cmd_diag(&args[1..]),
        _ => {
            eprintln!(
                "usage:\n  partmove disks [--json]\n  partmove list <disk#> [--json]\n  \
                 partmove align-check <disk#> [--json]\n  \
                 partmove journal [--journal <file>] [--json]\n  \
                 partmove move <disk#> <partition#> (--to <offset> | --by <+/-size>) \
                 [--journal <file>] [--preos] [--apply] [--allow-system-disk] [--json] [--yes] [--log <file>]\n  \
                 partmove preos (--status | --cancel | --rearm) [--json]\n  \
                 partmove preos-run   (inside the staged WinPE image — never on a live Windows)\n  \
                 partmove media (--to <letter>: | --dir <folder> [--iso <file>] | --iso <file>) \
                 [--overwrite] [--apply] [--json] [--yes] [--log <file>]\n  \
                 partmove allocate <disk#> --from <part#> --to <part#> --size <n> \
                 [--journal <file>] [--preos] [--apply] [--allow-system-disk] [--json] [--yes] [--log <file>]\n  \
                 partmove create <disk#> --size <n> [--offset <o>] [--type data|esp|msr|recovery] \
                 [--fs ntfs|fat32|exfat|none] [--label <l>] [--letter <X>|--no-letter] \
                 [--apply] [--allow-system-disk] [--json] [--yes] [--log <file>]\n  \
                 partmove copy <src-disk#> <part#> <dst-disk#> [--offset <o>] [--size <n>] \
                 [--letter <X>] [--no-vss] [--no-verify] [--strict-writers] \
                 [--apply] [--allow-system-disk] [--json] [--yes] [--log <file>]\n  \
                 partmove delete <disk#> <part#> [--force-system] \
                 [--apply] [--allow-system-disk] [--json] [--yes] [--log <file>]\n  \
                 partmove format <disk#> <part#> --fs ntfs|fat32|exfat [--label <l>] [--full] \
                 [--force-system] [--apply] [--allow-system-disk] [--json] [--yes] [--log <file>]\n  \
                 partmove wipe <disk#> [<part#>] [--trim] [--verify] \
                 [--force-system] [--apply] [--allow-system-disk] [--json] [--yes] [--log <file>]\n  \
                 partmove recover <disk#> [--deep] [--apply --pick <n>] \
                 [--allow-system-disk] [--json] [--yes] [--log <file>]\n  \
                 partmove resize <disk#> <part#> (--size <n> | --by <+n|-n>) \
                 [--force-system] [--apply] [--allow-system-disk] [--json] [--yes] [--log <file>]\n  \
                 partmove convert <disk#> --to gpt|mbr [--allow-system-disk] [--apply] [--json] [--yes] [--log <file>]\n  \
                 partmove check <disk#> <part#> [--surface] [--repair] \
                 [--allow-system-disk] [--apply] [--json] [--yes] [--log <file>]\n  \
                 partmove ntfs-map <disk#> <part#> [--json]   (read-only)\n  \
                 partmove ntfs-shrink <disk#> <part#> --size <n> [--journal <file>] [--apply] [--allow-system-disk] [--yes] [--log <file>]\n  \
                 partmove fsconvert <disk#> <part#> --to ntfs|fat32 [--stage <X:\\dir>] [--accept-loss] [--force-system] \
                 [--journal <file>] [--apply] [--allow-system-disk] [--json] [--yes] [--log <file>]\n  \
                 partmove split <disk#> <part#> --dir <folder> [--dir <folder>]... [--label <L>] [--letter <X> | --no-letter] \
                 [--journal <file>] [--apply] [--allow-system-disk] [--json] [--yes] [--log <file>]\n  \
                 partmove merge <disk#> <into part#> <merged part#> \
                 [--journal <file>] [--apply] [--allow-system-disk] [--json] [--yes] [--log <file>]\n  \
                 partmove recluster <disk#> <part#> --cluster <bytes> --stage <X:\\dir> [--force-system] \
                 [--journal <file>] [--apply] [--allow-system-disk] [--json] [--yes] [--log <file>]\n  \
                 partmove backup <disk#> <part#> --to <image-file> [--compress] [--base <earlier-image>] \
                 [--apply] [--allow-system-disk] [--json] [--yes] [--log <file>]\n  \
                 partmove restore <image-file> <disk#> (--part <n> | --new) [--size <n>] [--offset <o>] \
                 [--base <image>] [--keep-guids] [--force-system] [--apply] [--allow-system-disk] [--json] [--yes] [--log <file>]\n  \
                 partmove image-info <image-file> [--verify] [--base <image>] [--json]\n  \
                 partmove schedule add <disk#> <part#> --dir <folder> \
                 --every daily|weekly:<mon,tue,...> --at HH:MM [--full-every N] [--keep-chains K] \
                 [--compress] [--name <id>] [--apply] [--json] [--yes] [--log <file>]\n  \
                 partmove schedule list [--json]\n  \
                 partmove schedule remove <name> [--apply] [--json] [--yes]\n  \
                 partmove schedule run <name> [--apply] [--json] [--yes] [--log <file>]\n  \
                 partmove resume [--journal <file>] [--apply] [--allow-system-disk] [--json] [--yes] [--log <file>]\n  \
                 partmove letter <disk#> <partition#> (--set <X> | --remove) \
                 [--apply] [--allow-system-disk] [--json] [--yes] [--log <file>]\n  \
                 partmove label <disk#> <partition#> <label> \
                 [--apply] [--allow-system-disk] [--json] [--yes] [--log <file>]\n  \
                 partmove set-type <disk#> <partition#> --type <data|recovery|esp|msr|GUID|0xHH> \
                 [--force-system] [--apply] [--allow-system-disk] [--json] [--yes] [--log <file>]\n  \
                 partmove set-attr <disk#> <partition#> [--hidden on|off] [--read-only on|off] \
                 [--no-automount on|off] [--active on|off] [--force-system] [--apply] [--allow-system-disk] [--json] [--yes] [--log <file>]\n  \
                 partmove pagefile [--off <drive>]... [--apply] [--json] [--yes] [--log <file>]\n\
                 partmove hibernate [--off] [--apply] [--json] [--yes] [--log <file>]\n\
                 partmove shadows [--delete <volume>]... [--apply] [--json] [--yes] [--log <file>]\n\
                 partmove diag [--out <zip>] [--json]   (problem-report bundle; read-only)\n\
                 sizes: bytes or with K/M/G/T suffix (binary). Dry run unless --apply.\n\
                 allocate takes --size bytes of free space off --from and gives them to --to \
                 (unallocated space in between counts first; Windows shrinks and extends, \
                 partmove slides the partitions that still have to move).\n\
                 create makes a GPT partition in free space (the lowest extent of --size, or --offset; \
                 everything stays 1 MiB aligned) and formats it unless --fs none.\n\
                 copy copies one partition to free space on another disk (same placement as create). \
                 A mounted NTFS source is read from a VSS snapshot, copying the used clusters only; \
                 --size larger than the source grows the copy's NTFS. The new entry gets a fresh GUID \
                 and is written only after the copy verifies.\n\
                 delete/format refuse ESP, MSR and recovery partitions, a partition with a pagefile \
                 or BitLocker, unless --force-system — and never the running Windows' own partition \
                 or the ESP it booted from. format is a quick format unless --full.\n\
                 wipe zero-fills a partition's byte range (its GPT entry stays; wipe follows \
                 delete's refusal rules) or, without <part#>, the whole disk including its table — \
                 never the running Windows' disk, whatever the flags. --verify reads every byte \
                 back, --trim issues a device TRIM when the device reports support (unsupported is \
                 reported, not fatal).\n\
                 recover scans unallocated space for deleted NTFS/FAT32/exFAT partitions — 1 MiB-aligned \
                 offsets first, every sector with --deep; never inside existing partitions, never \
                 writing unless --apply --pick recreates a candidate as a basic-data GPT entry.\n\
                 align-check reports partitions off a 1 MiB / 4 KiB boundary and the move that \
                 would align each (read-only).\n\
                 letter --set makes its letter the volume's only one; --remove drops all of them. \
                 The running Windows' letter and pagefile drives cannot be removed.\n\
                 set-type / set-attr edit the GPT entry: ESP, MSR and the system disk's recovery \
                 partitions need --force-system; the running Windows' own partition and a MOVING one are \
                 never changed. These refuse MBR disks (GPT only).\n\
                 resize shrinks or extends one NTFS partition in place (filesystem and GPT entry \
                 together): shrink down to Windows' floor of immovable files, extend only into the \
                 free space directly after — to grow a partition by taking space from a later one, \
                 use allocate. Sizes stay 1 MiB aligned.\n\
                 check runs chkdsk on a partition's volume without repairs by default and \
                 exits with its code (0 clean, 1 repaired, 2 cleanup due, 3 errors); --surface \
                 instead reads the partition's whole range in 1 MiB blocks and lists the \
                 unreadable ranges, --repair runs chkdsk /f and needs --apply (never the \
                 running Windows' partition).\n\
                 ntfs-map reads a partition's whole NTFS off the raw sectors (the volume locked and \
                 dismounted meanwhile; never the running Windows') and checks every attribute run \
                 against $Bitmap and the volume's health; exits 0 clean, 2 not quiescent \
                 (pending work, an unclean log, a hibernation image), 3 inconsistent.\n\
                 ntfs-shrink shrinks a partition and its NTFS offline to --size, moving every allocated \
                 cluster past the new end below it (files Windows cannot move included): the volume is \
                 locked and dismounted throughout, must be clean and quiescent with no shadow copies, \
                 and the journal (plus <journal>.plan) must be on another volume. A crash resumes via `resume`.\n\
                 fsconvert converts a FAT/FAT32 partition's volume to NTFS in place via \
                 Windows' own convert /fs:ntfs (needs a drive letter and free space for the \
                 NTFS metadata). That direction is one-way — there is no in-place path back.\n\
                 --to fat32 instead stages every file on another NTFS volume (--stage), \
                 reformats the volume FAT32 and moves the files back. Files over 4 GiB are \
                 refused outright; streams, ACLs, links, EFS, compression and sparse state \
                 are listed as losses and need --accept-loss. A crash resumes via `resume`.\n\
                 convert switches a data disk between MBR and GPT without touching partition data \
                 (every partition keeps its byte range); re-running it finishes a crashed \
                 conversion. On the disk that runs Windows, `convert <disk> --to gpt \
                 --allow-system-disk` hands the MBR -> GPT conversion to Windows' own \
                 mbr2gpt.exe, with our checks before and verification after — the disk then \
                 boots UEFI only (the firmware switch is yours; GPT -> MBR on it is refused).\n\
                 pagefile lists the pagefiles; --off takes them off a drive (a system-managed one goes on the \
                 system drive if none is left), effective after a restart.\n\
                 hibernate --off deletes the running Windows' hiberfil.sys through \
                 CallNtPowerInformation (hibernation and fast startup off, effective at once).\n\
                 shadows lists the volumes holding System Restore shadow storage; --delete removes every \
                 shadow copy stored on that volume — the restore points are destroyed.\n\
                 media writes bootable WinPE media (UEFI x64): onto a FAT32 volume you prepared (--to E:), \
                 into an empty or new folder (--dir, for you to burn or convert), or into an .iso via the \
                 ADK's oscdimg (--iso, with or without --dir). The image is the local winre.wim with \
                 partmove.exe and ssdclone.exe on PATH; booting it opens a shell — it never runs a queued \
                 move or reboots by itself.\n\
                 --json gives machine output (docs/json-protocol.md); with --apply it requires --yes.\n\
                 --apply shows the disk and asks you to type the last 4 characters of its serial number (or its \
                 size), --yes skips that. Each --apply run is logged to --log <file> \
                 (default %ProgramData%\\disk-manage\\logs\\partmove.log)."
            );
            exit(2);
        }
    };
    runlog::finish(&r);
    match r {
        Ok(()) => exit(EXIT_CODE.load(std::sync::atomic::Ordering::Relaxed) as i32),
        Err(e) if e == engine::SIMULATED_CRASH => {
            eprintln!("\n{e}");
            exit(99);
        }
        Err(e) => {
            if json::enabled() {
                // listing commands fail with an error document, run commands with an
                // error event as the last line
                if doc {
                    json::emit(&json::error_doc(&e));
                } else {
                    json::emit(&json::error_event(&e));
                }
            }
            eprintln!("error: {e}");
            exit(1);
        }
    }
}

fn parse_size(s: &str) -> Option<i64> {
    let (neg, s) = match s.as_bytes().first()? {
        b'-' => (true, &s[1..]),
        b'+' => (false, &s[1..]),
        _ => (false, s),
    };
    let s = s.trim_end_matches(['B', 'b']).trim_end_matches(['i']);
    let (num, mul) = match s.chars().last()? {
        'K' | 'k' => (&s[..s.len() - 1], 1i64 << 10),
        'M' | 'm' => (&s[..s.len() - 1], 1 << 20),
        'G' | 'g' => (&s[..s.len() - 1], 1 << 30),
        'T' | 't' => (&s[..s.len() - 1], 1 << 40),
        _ => (s, 1),
    };
    let v = num.parse::<i64>().ok()?.checked_mul(mul)?;
    Some(if neg { -v } else { v })
}

fn parse_opts(args: &[String]) -> Result<(Opts, Vec<(String, String)>), String> {
    let mut o = Opts {
        apply: false,
        allow_system_disk: false,
        force_system: false,
        remove: false,
        journal: PathBuf::from("partmove.journal"),
        crash_after: None,
        crash_chunks: None,
        expected_device: None,
    };
    let mut kv = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--apply" => o.apply = true,
            "--allow-system-disk" => o.allow_system_disk = true,
            "--force-system" => o.force_system = true,
            "--remove" => o.remove = true,
            "--expect-device" => {
                let v = args.get(i + 1).ok_or("--expect-device needs a value")?;
                o.expected_device = Some(confirm::ExpectedDevice::parse(v)?);
                i += 1;
            }
            // valueless per-command flags ride along in kv as (flag, "")
            k @ ("--no-letter" | "--quick" | "--full" | "--no-vss" | "--no-verify" | "--strict-writers" | "--trim" | "--verify" | "--deep" | "--preos" | "--status" | "--cancel" | "--rearm" | "--overwrite" | "--surface" | "--repair" | "--accept-loss" | "--compress" | "--new" | "--keep-guids") => {
                kv.push((k.to_string(), String::new()))
            }
            k @ ("--journal" | "--to" | "--by" | "--from" | "--size" | "--offset" | "--type" | "--fs" | "--label" | "--letter"
            | "--crash-after" | "--crash-chunks" | "--set" | "--hidden" | "--read-only" | "--no-automount" | "--pick"
            | "--dir" | "--iso" | "--out" | "--cluster" | "--stage" | "--part" | "--active" | "--base"
            | "--every" | "--at" | "--full-every" | "--keep-chains" | "--name") =>
            {
                let v = args.get(i + 1).ok_or(format!("{k} needs a value"))?.clone();
                match k {
                    "--journal" => o.journal = PathBuf::from(v),
                    "--crash-after" => o.crash_after = Some(v.parse().map_err(|_| "bad --crash-after")?),
                    "--crash-chunks" => o.crash_chunks = Some(v.parse().map_err(|_| "bad --crash-chunks")?),
                    _ => kv.push((k.to_string(), v)),
                }
                i += 1;
            }
            other => kv.push(("".into(), other.to_string())),
        }
        i += 1;
    }
    Ok((o, kv))
}

/// JSON apply requests from the GUI carry its dry-run identity.  Older JSON
/// callers keep working by comparing this process's plan-time and write-time
/// handles; interactive CLI invocations are also protected by `confirm::gate`.
fn check_expected_device(o: &Opts, planned: &confirm::DiskIdentity, actual: &confirm::DiskIdentity) -> Result<(), String> {
    if o.apply {
        match &o.expected_device {
            Some(expected) => expected.matches(actual)?,
            None => confirm::ExpectedDevice::from_identity(planned).matches(actual)?,
        }
    }
    Ok(())
}

fn mib(v: u64) -> String {
    format!("{:.1} MiB", v as f64 / MIB as f64)
}

fn gib(v: u64) -> String {
    format!("{:.2} GiB", v as f64 / (1u64 << 30) as f64)
}

/// (bytes the system drive takes on, its free bytes) when PagingFiles goes from
/// `configured` to `after`.
fn system_room(configured: &[String], after: &[String], off: &[String], system: &str) -> Result<(u64, u64), String> {
    let need = pagefile::system_need(&win::pagefile_usage()?, configured, after, off, system);
    let (_, free) = win::volume_space(system).ok_or_else(|| format!("cannot read the free space of {system}"))?;
    Ok((need, free))
}

fn room_short(system: &str, need: u64, free: u64) -> String {
    tr!(
        "{system} の空きが足りません (新しいページファイルに約 {} と余裕 {} が要りますが、空きは {} です)",
        "not enough free space on {system} (the new pagefile needs about {} plus {} of headroom, but only {} is free)",
        gib(need),
        gib(pagefile::ROOM_MARGIN),
        gib(free)
    )
}

/// `diag [--out <zip>]` (#62): what a problem report needs, in one zip. Read-only: it runs
/// listings (its own `disks`/`list`/`preos --status`, bcdedit /enum all, reagentc /info,
/// manage-bde -status, Get-Partition/Get-Volume) and copies the run logs, the journals and the
/// PreOS queue files. Every file passes through partmove::diag::redact before it is written.
fn cmd_diag(args: &[String]) -> Result<(), String> {
    use partmove::diag::{self, Entry, Secrets};
    use std::process::Command;
    use std::time::Duration;
    let (_o, kv) = parse_opts(args)?;
    if let Some((k, v)) = kv.iter().find(|(k, _)| k != "--out") {
        return Err(format!("diag: unexpected {}", if k.is_empty() { v } else { k }));
    }
    let time = now_iso();
    let out = kv.iter().find(|(k, _)| k == "--out").map_or_else(|| PathBuf::from(diag::zip_name(&time)), |(_, v)| PathBuf::from(v));
    let out = std::path::absolute(&out).map_err(|e| format!("{}: {e}", out.display()))?;
    if out.exists() {
        return Err(format!("{} exists: choose another --out", out.display()));
    }
    let mut secrets = Secrets { user: std::env::var("USERNAME").ok(), computer: std::env::var("COMPUTERNAME").ok(), ..Default::default() };
    let mut disks = Vec::new();
    for n in 0..=63 {
        if let Ok(Some(d)) = Disk::open_if_exists(n) {
            disks.push(n);
            let s = d.identity().serial.trim().to_string();
            if !s.is_empty() {
                secrets.serials.push(s);
            }
        }
    }
    let tmp = std::env::temp_dir().join(format!("disk-manage-diag-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;

    let mut entries: Vec<Entry> = Vec::new();
    let mut put = |name: &str, what: &str, text: Result<String, String>| {
        let result = text.and_then(|t| {
            let t = diag::redact(&t, &secrets);
            let p = tmp.join(name);
            if let Some(d) = p.parent() {
                std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
            }
            std::fs::write(&p, &t).map(|_| t.len() as u64).map_err(|e| e.to_string())
        });
        entries.push(Entry { name: name.into(), what: what.into(), result });
    };
    // our own listings: UTF-8 already
    let me = std::env::current_exe().map_err(|e| format!("current exe: {e}"))?;
    let own = |a: &[&str]| -> Result<String, String> {
        let o = partmove::deadline::output(Command::new(&me).args(a), Some(Duration::from_secs(400))).map_err(|e| e.to_string())?;
        let mut t = String::from_utf8_lossy(&o.stdout).into_owned();
        t += &String::from_utf8_lossy(&o.stderr);
        if !o.status.success() {
            t += &format!("\n(exit {})\n", o.status.code().unwrap_or(-1));
        }
        Ok(t)
    };
    // Windows' tools write the OEM code page: PowerShell decodes it and writes UTF-8 to a file
    let scratch = tmp.join("~out.txt");
    let ps = |body: &str| -> Result<String, String> {
        let f = scratch.display().to_string().replace('\'', "''");
        win::powershell_within(
            &format!("$t = & {{ {body} }} 2>&1 | Out-String -Width 300; [IO.File]::WriteAllText('{f}', $t)"),
            Some(Duration::from_secs(120)),
        )?;
        let t = std::fs::read_to_string(&scratch).map_err(|e| e.to_string());
        let _ = std::fs::remove_file(&scratch);
        t
    };

    let system = format!(
        "$cv = Get-ItemProperty 'HKLM:\\SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion'; \
         'partmove: {}'; \"windows: $($cv.ProductName) $($cv.DisplayVersion) build $($cv.CurrentBuild).$($cv.UBR)\"; \
         'winpe: {}'; \"firmware: $env:firmware_type\"; \
         \"elevated: $(([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole('Administrators'))\"; \
         \"culture: $((Get-Culture).Name)\"",
        env!("CARGO_PKG_VERSION"),
        win::is_winpe()
    );
    put("system.txt", "partmove version, Windows build, firmware, elevation", ps(&system));
    put("disks.txt", "partmove disks", own(&["disks"]));
    put("disks.json", "partmove disks --json", own(&["disks", "--json"]));
    for n in &disks {
        put(&format!("list-{n}.txt"), &format!("partmove list {n}"), own(&["list", &n.to_string()]));
    }
    put("preos-status.txt", "partmove preos --status", own(&["preos", "--status"]));
    put("bcdedit-enum-all.txt", "bcdedit /enum all", ps("bcdedit /enum all"));
    put("reagentc-info.txt", "reagentc /info", ps("reagentc /info"));
    put("manage-bde-status.txt", "manage-bde -status (BitLocker)", ps("manage-bde -status"));
    put(
        "partitions.txt",
        "Get-Partition",
        ps("Get-Partition | Format-Table -AutoSize DiskNumber, PartitionNumber, DriveLetter, Offset, Size, Type, GptType, IsSystem, IsBoot, IsHidden"),
    );
    put(
        "volumes.txt",
        "Get-Volume",
        ps("Get-Volume | Format-Table -AutoSize DriveLetter, FileSystemLabel, FileSystem, DriveType, HealthStatus, SizeRemaining, Size"),
    );

    // files: the logs, the journals and state next to them, and the PreOS queue
    const MAX: u64 = 8 << 20;
    let mut copy = |src: &Path, name: String, what: &str| {
        let text = match std::fs::metadata(src) {
            Ok(m) if m.len() > MAX => std::fs::read(src).map(|b| {
                // a long log: its end is what matters
                let cut = b.len() - MAX as usize;
                format!("(first {cut} bytes left out)\n{}", String::from_utf8_lossy(&b[cut..]))
            }),
            Ok(_) => std::fs::read(src).map(|b| String::from_utf8_lossy(&b).into_owned()),
            Err(e) => Err(e),
        };
        put(&name, what, text.map_err(|e| format!("{}: {e}", src.display())));
    };
    let pd = programdata_dir();
    for (dir, prefix, what) in [(pd.join("logs"), "logs", "run log"), (pd.clone(), "programdata", "journal / state file")] {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_file())) {
            copy(&e.path(), format!("{prefix}/{}", e.file_name().to_string_lossy()), what);
        }
    }
    if Path::new("partmove.journal").is_file() {
        copy(Path::new("partmove.journal"), "cwd/partmove.journal".into(), "journal in the current folder");
    }
    match load_state() {
        Ok(Some(st)) => match mount_queue(&st) {
            Ok((dir, d, p)) => {
                if let Ok(rd) = std::fs::read_dir(&dir) {
                    for e in rd.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_file())) {
                        copy(&e.path(), format!("preos-queue/{}", e.file_name().to_string_lossy()), "PreOS queue file (ESP)");
                    }
                }
                unmount_queue(d, p);
            }
            Err(e) => put("preos-queue", "PreOS queue folder (ESP)", Err(e)),
        },
        Ok(None) => {}
        Err(e) => put("preos-queue", "PreOS queue folder (ESP)", Err(e)),
    }

    let manifest = diag::manifest(env!("CARGO_PKG_VERSION"), &time, &entries);
    std::fs::write(tmp.join("manifest.txt"), &manifest).map_err(|e| format!("manifest: {e}"))?;
    let q = |p: &Path| p.display().to_string().replace('\'', "''");
    let zipped = win::powershell_within(
        &format!("Compress-Archive -Path '{}\\*' -DestinationPath '{}'", q(&tmp), q(&out)),
        Some(Duration::from_secs(300)),
    );
    let _ = std::fs::remove_dir_all(&tmp);
    zipped.map_err(|e| format!("zip {}: {e}", out.display()))?;
    if json::enabled() {
        json::emit(&json::diag_event(&out.display().to_string(), &entries));
    } else {
        print!("{manifest}");
        println!("\nwritten: {}", out.display());
        println!("attach it to a new issue: https://github.com/tsuyoshi-otake/disk-manage/issues/new");
    }
    Ok(())
}

/// Every PhysicalDrive number that answers, for `disks`. Human mode renders the identity
/// block; --json mode describes each disk fully. A disk that exists but cannot be read is
/// an entry with `error`, not a failure of the whole command.
fn cmd_disks() -> Result<(), String> {
    if json::enabled() {
        let sys = win::system_disk().ok();
        // volume enumeration is fail-open for a listing: if it fails the disks still
        // come out, just with volume:null everywhere, and the reason in volumes_error
        let (vols, vols_err) = match win::volumes() {
            Ok(v) => (v, None),
            Err(e) => (Vec::new(), Some(e)),
        };
        let mut disks = Vec::new();
        for n in 0..=63 {
            match Disk::open_if_exists(n) {
                Ok(None) => {}
                Ok(Some(d)) => disks.push(describe_disk(&d, &vols, sys).to_json(false)),
                Err(e) => disks.push(json::DiskInfo { number: n, error: Some(e), ..Default::default() }.to_json(false)),
            }
        }
        let mut o = json::doc();
        o.opt_num("system_disk", sys.map(u64::from))
            .opt_str("volumes_error", vols_err.as_deref())
            .arr("disks", disks);
        json::emit(&o);
        return Ok(());
    }
    for n in 0..=63 {
        if let Some(d) = Disk::open_if_exists(n)? {
            let id = d.identity();
            println!("{}", id.summary("disk"));
            for p in &id.parts {
                println!("    #{:<3} {:<8} {:>11} @ {:>11}  {}", p.number, p.kind, mib(p.length), mib(p.start), p.mount);
            }
        }
    }
    Ok(())
}

/// Everything `disks`/`list` reports about one open disk.
fn describe_disk(d: &Disk, vols: &[win::Volume], sys: Option<u32>) -> json::DiskInfo {
    let id = d.identity();
    let mut info = json::DiskInfo {
        number: d.number,
        model: id.model(),
        serial: id.serial.trim().to_string(),
        bus: id.bus.clone(),
        size: d.size,
        sector_size: d.sector_size,
        physical_sector_size: d.physical_sector_size(),
        system: sys == Some(d.number),
        // File Backed Virtual / Virtual: VHDs, VM disks, loop devices
        virtual_: matches!(id.bus_type, 14 | 15),
        // removable media, or on a USB/SD/MMC bus (the GUI's "USB" badge)
        removable: id.removable || matches!(id.bus_type, 7 | 12 | 13) || id.adapter_bus_type.is_some_and(|a| matches!(a, 7 | 12 | 13)),
        ..Default::default()
    };
    let l = match d.full_layout() {
        Ok(l) => l,
        Err(e) => {
            info.error = Some(e.clone());
            info.style = "unknown".into();
            info.source_error = Some(e.clone());
            info.target_error = Some(format!("cannot read the target's partition table: {e}"));
            return info;
        }
    };
    info.style = match l.style as i32 {
        PARTITION_STYLE_GPT => "gpt",
        PARTITION_STYLE_MBR => "mbr",
        PARTITION_STYLE_RAW => "raw",
        _ => "unknown",
    }
    .into();
    let style = match info.style.as_str() {
        "gpt" => Style::Gpt,
        "mbr" => Style::Mbr,
        _ => Style::Raw,
    };
    let types: Vec<PartType> = l
        .parts
        .iter()
        .filter_map(|p| match style {
            Style::Gpt => Some(PartType::Gpt(p.ptype)),
            Style::Mbr => Some(PartType::Mbr(p.mbr_type)),
            Style::Raw => None,
        })
        .collect();
    info.source_error = support::check_source(d.number, style, &types).err();
    info.source_ok = info.source_error.is_none();
    // same order as ssdclone: the system disk can never be the target, then the basic-disk
    // check, then the partition table must be empty
    info.target_error = if info.system {
        Some(format!("disk {} holds the running Windows; it cannot be the target", d.number))
    } else {
        support::check_target(d.number, &types).err().or_else(|| {
            (!l.parts.is_empty()).then(|| {
                let name = match l.style as i32 {
                    PARTITION_STYLE_MBR => "MBR",
                    PARTITION_STYLE_GPT => "GPT",
                    PARTITION_STYLE_RAW => "RAW",
                    _ => "unknown",
                };
                let list = l.parts.iter().map(|p| format!("{}..{}", gib(p.start), gib(p.start + p.length))).collect::<Vec<_>>().join(", ");
                format!(
                    "target disk {} has a {} partition table ({}); wipe it first (diskpart: select disk {}, clean)",
                    d.number, name, list, d.number
                )
            })
        })
    };
    info.target_ok = info.target_error.is_none();
    if style == Style::Gpt {
        info.usable_start = Some(l.usable_start);
        info.usable_end = Some(l.usable_end);
    }
    // list partitions whatever the style: the home screen shows MBR disks' contents too.
    // For an MBR disk the table is parsed once so the type byte / logical /
    // active (boot flag) of each partition can go out alongside it.
    let mbr = if style == Style::Mbr {
        match convert::inspect(d) {
            Ok(convert::Table::Mbr(t)) => Some(t),
            _ => None,
        }
    } else {
        None
    };
    info.parts = l.parts.iter().map(|p| describe_part(d, p, vols, mbr.as_ref())).collect();
    info
}

/// One partition for the disk object: its BitLocker header (first sector read, no
/// PowerShell), the Windows volume covering it when there is one, and — on an
/// MBR disk — its type byte / logical / active flags from the parsed table.
fn describe_part(d: &Disk, p: &win::RawPart, vols: &[win::Volume], mbr: Option<&convert::MbrTable>) -> json::PartInfo {
    let boot = {
        let mut b = vec![0u8; 512];
        Dev::read_at(d, p.start, &mut b).ok().map(|_| b)
    };
    let volume = win::find_volume(vols, d.number, p.start).map(|v| {
        let (label, fs) = win::volume_info(&v.dev).unwrap_or_default();
        let (capacity, free) = win::volume_space(&v.dev).map_or((None, None), |(t, f)| (Some(t), Some(f)));
        json::VolInfo { path: format!("{}\\", v.dev), letters: win::volume_letters(&v.dev), label, fs, capacity, free }
    });
    let mp = mbr.and_then(|m| m.part_at(p.start, p.length, d.sector_size as u64));
    json::PartInfo {
        number: p.number,
        ptype: p.ptype,
        id: p.id,
        name: p.name.clone(),
        start: p.start,
        length: p.length,
        attrs: p.attrs,
        bitlocker: boot.map(|b| bitlocker::is_encrypted(&b)),
        mbr_type: mp.map(|x| x.mbr_type),
        logical: mp.map(|x| x.logical),
        active: mp.map(|x| x.boot),
        volume,
    }
}

/// `journal`: is there an interrupted move or allocate in the journal file?
fn cmd_journal(args: &[String]) -> Result<(), String> {
    let (o, kv) = parse_opts(args)?;
    if !kv.is_empty() {
        return Err("journal takes no positional arguments".into());
    }
    let text = match std::fs::read_to_string(&o.journal) {
        Ok(t) => Some(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("{}: {e}", o.journal.display())),
    };
    match &text {
        Some(t) if t.starts_with("kind=split") || t.starts_with("kind=merge") => match splitmerge::SmJournal::from_text(t) {
            Ok(j) => {
                let l = Disk::open(j.disk, false).and_then(|d| d.layout()).ok();
                let num = |g: &guid::Guid| l.as_ref().and_then(|l| l.find_id(g)).map(|p| p.number);
                if json::enabled() {
                    json::emit(&json::sm_journal_doc(&j, &num));
                } else {
                    println!("journal {}: {} disk {}, step {}/{} done", o.journal.display(), j.kind.name(), j.disk, j.done, j.steps.len());
                }
            }
            Err(e) => {
                if json::enabled() {
                    let mut o = json::doc();
                    o.bool("exists", true).str("error", &e);
                    json::emit(&o);
                } else {
                    println!("journal {} does not parse: {e}", o.journal.display());
                }
            }
        },
        Some(t) if t.starts_with("kind=recluster") => match recluster::Journal::from_text(t) {
            Ok(j) => {
                let l = Disk::open(j.disk, false).and_then(|d| d.layout()).ok();
                let num = |g: &guid::Guid| l.as_ref().and_then(|l| l.find_id(g)).map(|p| p.number);
                if json::enabled() {
                    json::emit(&json::rc_journal_doc(&j, &num));
                } else {
                    println!("journal {}: recluster disk {}, step {}/{} done", o.journal.display(), j.disk, j.done, j.steps.len());
                }
            }
            Err(e) => {
                if json::enabled() {
                    let mut o = json::doc();
                    o.bool("exists", true).str("error", &e);
                    json::emit(&o);
                } else {
                    println!("journal {} does not parse: {e}", o.journal.display());
                }
            }
        },
        Some(t) if t.starts_with("kind=fsconvert") => match fsconvert::FcJournal::from_text(t) {
            Ok(j) => {
                let l = Disk::open(j.disk, false).and_then(|d| d.layout()).ok();
                let num = |g: &guid::Guid| l.as_ref().and_then(|l| l.find_id(g)).map(|p| p.number);
                if json::enabled() {
                    json::emit(&json::fc_journal_doc(&j, &num));
                } else {
                    println!("journal {}: fsconvert disk {}, step {}/{} done", o.journal.display(), j.disk, j.done, j.steps.len());
                }
            }
            Err(e) => {
                if json::enabled() {
                    let mut o = json::doc();
                    o.bool("exists", true).str("error", &e);
                    json::emit(&o);
                } else {
                    println!("journal {} does not parse: {e}", o.journal.display());
                }
            }
        },
        Some(t) if t.starts_with("kind=ntfs-shrink\n") || t.starts_with("kind=ntfs-shrink\r\n") => match shrinkrun::State::from_text(t) {
            Ok(s) => {
                let phase = s.phase.as_str();
                if json::enabled() {
                    let mut d = json::doc();
                    d.bool("exists", true)
                        .str("kind", "ntfs-shrink")
                        .str("disk_guid", &s.disk_guid.to_string())
                        .str("part_id", &s.part_id.to_string())
                        .num("start", s.start)
                        .num("old_length", s.old_length)
                        .num("new_length", s.new_length)
                        .str("phase", phase)
                        .num("done", s.done as u64)
                        .num("fin", s.fin as u64)
                        .bool("wal", s.wal.is_some());
                    json::emit(&d);
                } else {
                    println!(
                        "journal {}: ntfs-shrink partition {} {} -> {}, phase={phase} done={} fin={}",
                        o.journal.display(),
                        s.part_id,
                        mib(s.old_length),
                        mib(s.new_length),
                        s.done,
                        s.fin
                    );
                }
            }
            Err(e) => {
                if json::enabled() {
                    let mut o = json::doc();
                    o.bool("exists", true).str("error", &e);
                    json::emit(&o);
                } else {
                    println!("journal {} does not parse: {e}", o.journal.display());
                }
            }
        },
        Some(t) if t.starts_with("kind=alloc") => match AllocJournal::from_text(t) {
            Ok(j) => {
                if json::enabled() {
                    json::emit(&json::alloc_journal_doc(&j));
                } else {
                    let num = |want: &str| j.steps.iter().find_map(|s| if s.kind() == want { Some(s.num()) } else { None }).unwrap_or(0);
                    println!(
                        "journal {}: allocate disk {}, {} #{} -> #{}, step {}/{} done",
                        o.journal.display(),
                        j.disk,
                        gib(j.size),
                        num("shrink"),
                        num("extend"),
                        j.done,
                        j.steps.len()
                    );
                }
            }
            Err(e) => {
                if json::enabled() {
                    let mut o = json::doc();
                    o.bool("exists", true).str("error", &e);
                    json::emit(&o);
                } else {
                    println!("journal {} does not parse: {e}", o.journal.display());
                }
            }
        },
        _ => {
            let (j, perr) = match &text {
                Some(t) => match Journal::from_text(t) {
                    Ok(j) => (Some(j), None),
                    Err(e) => (None, Some(e)),
                },
                None => (None, None),
            };
            if json::enabled() {
                json::emit(&json::journal_doc(j.as_ref(), perr.as_deref()));
            } else {
                match (&j, &perr) {
                    (Some(j), _) => println!(
                        "journal {}: disk {} partition {} phase={:?} done={}/{}",
                        o.journal.display(),
                        j.disk,
                        j.part_id,
                        j.phase,
                        mib(j.done),
                        mib(j.copy_total())
                    ),
                    (None, Some(e)) => println!("journal {} does not parse: {e}", o.journal.display()),
                    (None, None) => println!("no journal at {}", o.journal.display()),
                }
            }
        }
    }
    Ok(())
}

fn cmd_list(disk: u32) -> Result<(), String> {
    if json::enabled() {
        return cmd_list_json(disk);
    }
    let d = Disk::open(disk, false)?;
    let l = d.layout()?;
    println!(
        "disk {disk}: {} bytes/sector, usable {} .. {}{}",
        d.sector_size,
        mib(l.usable_start),
        mib(l.usable_end),
        if win::system_disk().ok() == Some(disk) { "  [SYSTEM DISK]" } else { "" }
    );
    // the extra columns are fail-open: a volume that cannot be queried simply
    // shows less, like --json's volume:null
    let vols = win::volumes().unwrap_or_default();
    let raws = d.full_layout().map(|l| l.parts).unwrap_or_default();
    let mut parts = l.parts.clone();
    parts.sort_by_key(|p| p.start);
    let mut cursor = l.usable_start;
    for p in &parts {
        if p.start > cursor + MIB {
            println!("        free   {:>12} .. {:>12}  ({})", mib(cursor), mib(p.start), mib(p.start - cursor));
        }
        let mut tail = String::new();
        if let Some(v) = win::find_volume(&vols, disk, p.start) {
            let letters = win::volume_letters(&v.dev);
            let mount = if letters.is_empty() {
                "(no letter)".to_string()
            } else {
                letters.iter().map(|l| format!("{l}\\")).collect::<Vec<_>>().join(" ")
            };
            let _ = write!(tail, "  {mount}");
            if let Some((label, fs)) = win::volume_info(&v.dev) {
                let _ = write!(tail, "  {} \"{}\"", if fs.is_empty() { "no-fs" } else { fs.as_str() }, label);
            }
            if let Some((total, free)) = win::volume_space(&v.dev) {
                let _ = write!(tail, "  {} used / {} free", gib(total - free), gib(free));
            }
        }
        if let Some(r) = raws.iter().find(|q| q.number == p.number && q.attrs != 0) {
            let _ = write!(tail, "  attrs:{}", attr::attrs_names(r.attrs));
        }
        let mut boot = [0u8; 512];
        if Dev::read_at(&d, p.start, &mut boot).is_ok() && bitlocker::is_encrypted(&boot) {
            tail += "  bitlocker";
        }
        println!(
            "  #{:<3} {:<6} {:>12} .. {:>12}  ({})  {}{}",
            p.number,
            p.ptype.type_name(),
            mib(p.start),
            mib(p.start + p.length),
            mib(p.length),
            p.id,
            tail
        );
        cursor = cursor.max(p.start + p.length);
    }
    if l.usable_end > cursor + MIB {
        println!("        free   {:>12} .. {:>12}  ({})", mib(cursor), mib(l.usable_end), mib(l.usable_end - cursor));
    }
    Ok(())
}

/// `list --json`: the disk object of `disks`, plus `free` gaps inside the usable range.
/// Like the text form, it refuses a disk partmove cannot work on (not basic GPT).
fn cmd_list_json(disk: u32) -> Result<(), String> {
    let d = Disk::open(disk, false)?;
    let sys = win::system_disk().ok();
    let (vols, vols_err) = match win::volumes() {
        Ok(v) => (v, None),
        Err(e) => (Vec::new(), Some(e)),
    };
    let mut info = describe_disk(&d, &vols, sys);
    if let Some(e) = &info.source_error {
        return Err(e.clone());
    }
    if let (Some(us), Some(ue)) = (info.usable_start, info.usable_end) {
        let parts: Vec<(u64, u64)> = info.parts.iter().map(|p| (p.start, p.length)).collect();
        info.free = Some(json::free_gaps(us, ue, &parts, MIB));
    }
    let mut o = json::doc();
    o.set("disk", info.to_json(true)).opt_str("volumes_error", vols_err.as_deref());
    json::emit(&o);
    Ok(())
}

fn cmd_move(args: &[String]) -> Result<(), String> {
    let (o, kv) = parse_opts(args)?;
    let pos: Vec<&String> = kv.iter().filter(|(k, _)| k.is_empty()).map(|(_, v)| v).collect();
    if pos.len() != 2 {
        return Err("need <disk#> <partition#>".into());
    }
    let disk: u32 = pos[0].parse().map_err(|_| "bad disk number")?;
    let pnum: u32 = pos[1].parse().map_err(|_| "bad partition number")?;
    if json::enabled() && o.apply && !confirm::yes() {
        return Err("--json with --apply requires --yes (the GUI does the confirmation); nothing was written".into());
    }
    if o.journal.exists() {
        return Err(format!("journal {} exists: an earlier move is unfinished, use `resume`", o.journal.display()));
    }
    check_system_disk(disk, &o)?;

    let d = Disk::open(disk, false)?;
    let l = d.layout()?;
    let p = l.parts.iter().find(|p| p.number == pnum).ok_or(format!("partition {pnum} not found"))?;
    // BitLocker's driver blocks raw writes into an encrypted volume: only the PreOS image,
    // which runs without it, moves one (bitlocker::move_refusal). An unreadable first
    // sector fails closed
    let mut boot = [0u8; 512];
    Dev::read_at(&d, p.start, &mut boot).map_err(|e| format!("partition #{pnum}: first sector unreadable ({e})"))?;
    if bitlocker::is_encrypted(&boot) {
        let dev = win::volume_at(disk, p.start)?;
        let name = dev.as_ref().and_then(|v| win::volume_letters(v).into_iter().next()).unwrap_or(format!("#{pnum}"));
        if !kv.iter().any(|(k, _)| k == "--preos") {
            return Err(bitlocker::move_refusal(&name));
        }
        // an unlocked, settled volume only: mid-conversion BitLocker keeps rewriting it,
        // and a locked one cannot be vouched for (windows.txt)
        let dev = dev.ok_or(tr!("{name}: BitLocker の状態を確認できませんでした (ボリュームがありません)", "{name}: cannot check the BitLocker state (no volume)"))?;
        bitlocker::check_unlocked_stable(&name, &win::bde_state(&dev)?)?;
        // the running Windows' own volume must unlock at the next boot without a prompt
        if win::system_partition() == Some((disk, p.start)) && win::bde_protected(&dev)? == Some(true) {
            return Err(bitlocker::protection_refusal(&name));
        }
        json::info(&tr!(
            "{name} は BitLocker で暗号化されています: 起動時実行で、暗号化したまま丸ごと移動します",
            "{name} is encrypted with BitLocker: the boot-time run (PreOS) moves it whole, still encrypted"
        ));
    }
    let new_start = match (kv.iter().find(|(k, _)| k == "--to"), kv.iter().find(|(k, _)| k == "--by")) {
        (Some((_, v)), None) => parse_size(v).filter(|v| *v >= 0).ok_or("bad --to")? as u64,
        (None, Some((_, v))) => {
            let by = parse_size(v).ok_or("bad --by")?;
            p.start.checked_add_signed(by).ok_or("--by out of range")?
        }
        _ => return Err("give exactly one of --to / --by".into()),
    };
    let j = engine::plan(disk, &l, d.sector_size(), pnum, new_start, engine::MAX_CHUNK)?;
    if new_start % MIB != 0 {
        json::warn(&format!("target {new_start} is not 1 MiB aligned"));
    }
    let plan = format!(
        "plan: disk {disk} partition #{pnum} ({}, {}) {} -> {}  ({} {}), chunk {}",
        p.ptype.type_name(),
        mib(p.length),
        mib(p.start),
        mib(new_start),
        if new_start > p.start { "right" } else { "left" },
        mib(new_start.abs_diff(p.start)),
        mib(j.chunk)
    );
    let id = d.identity();
    let preos = kv.iter().any(|(k, _)| k == "--preos");
    // #99: what PreOS will be able to check about hibernation is settled now — on
    // the plan too, so the GUI shows a failed check with its remedy
    let checks = if preos { preos_hiber_checks() } else { Vec::new() };
    if json::enabled() {
        let mut o = json::move_plan(disk, Some(pnum), &p.id, &p.ptype, p.start, new_start, p.length, j.chunk, new_start % MIB == 0, &id, None);
        if preos {
            json::plan_checks(&mut o, &checks);
        }
        json::emit(&o);
    } else {
        println!("{plan}");
        print!("{}", id.render("target"));
    }
    preos_gate(&checks)?;
    if !o.apply {
        if json::enabled() {
            json::emit(&json::dry_run());
        } else {
            println!("dry run: nothing written (add --apply)");
        }
        return Ok(());
    }
    confirm::gate("partmove", &[("target", &id)], &[plan])?;
    drop(d);
    if preos {
        return preos_reserve(&j, &l, pnum);
    }
    run(j, &o)
}

/// `allocate`: take --size bytes off --from — minus what the unallocated gaps in
/// between already provide — slide the partitions that still have to move, and
/// give the space to --to. The pure step list + journal live in src/alloc.rs;
/// this command adds the host-only checks and the Win32 work.
fn cmd_allocate(args: &[String]) -> Result<(), String> {
    let (o, kv) = parse_opts(args)?;
    let pos: Vec<&String> = kv.iter().filter(|(k, _)| k.is_empty()).map(|(_, v)| v).collect();
    let get = |k: &str| kv.iter().find(|(key, _)| key == k).map(|(_, v)| v.as_str());
    if pos.len() != 1 {
        return Err("need <disk#> --from <part#> --to <part#> --size <n>".into());
    }
    let disk: u32 = pos[0].parse().map_err(|_| "bad disk number")?;
    let donor: u32 = get("--from").ok_or("need --from <part#>")?.parse().map_err(|_| "bad --from")?;
    let target: u32 = get("--to").ok_or("need --to <part#>")?.parse().map_err(|_| "bad --to")?;
    let size = {
        let v = get("--size").ok_or("need --size <n>")?;
        let s = parse_size(v).ok_or("bad --size")?;
        if s <= 0 {
            return Err("bad --size".into());
        }
        s as u64
    };
    if json::enabled() && o.apply && !confirm::yes() {
        return Err("--json with --apply requires --yes (the GUI does the confirmation); nothing was written".into());
    }
    if o.journal.exists() {
        return Err(format!("journal {} exists: an earlier operation is unfinished, use `resume`", o.journal.display()));
    }
    check_system_disk(disk, &o)?;

    let d = Disk::open(disk, false)?;
    let l = d.layout()?;
    let vols = win::volumes()?;
    let (winre, winre_err) = winre_for(disk, &l, donor, target, size);
    let mut p = alloc::plan(&l, donor, target, size, winre);
    if let Some(e) = winre_err {
        p.checks.push(
            alloc::Check::new("winre", alloc::Status::Fail, "WinRE", e)
                .fix(tl(
                    "reagentc が使えないため、移動する回復パーティションが実行中の WinRE か判定できません",
                    "reagentc is not available, so it cannot tell whether the moving recovery partition holds the running WinRE",
                )),
        );
    }
    let preos = kv.iter().any(|(k, _)| k == "--preos");
    if p.steps.iter().any(|s| matches!(s, alloc::Step::WinreDisable { .. })) {
        if preos {
            // a queue cannot carry the Winre* bracket — there is no reagentc in
            // PreOS. The user takes WinRE down first, the same end state the
            // online run's bracket produces
            p.checks.push(
                alloc::Check::new(
                    "winre",
                    alloc::Status::Fail,
                    "WinRE",
                    tr!(
                        "移動する回復パーティションが実行中の WinRE ですが、PreOS に reagentc はなく WinRE の無効化・再有効化をキューに入れられません",
                        "the moving recovery partition is the live WinRE, but PreOS has no reagentc, so disabling and re-enabling it cannot be queued"
                    ),
                )
                .fix(tl(
                    "先に reagentc /disable を実行してから予約し直してください。実行後、移動した回復パーティションで reagentc /setreimage ... /enable として再有効化します",
                    "run reagentc /disable first, then reserve again; afterwards re-enable it at the moved recovery partition (reagentc /setreimage ... /enable)",
                )),
            );
        } else {
            p.checks.push(alloc::Check::new(
                "winre",
                alloc::Status::Ok,
                "WinRE",
                "the live WinRE partition moves; it is disabled first, re-enabled and verified after",
            ));
        }
    }
    let max_size = host_checks(&d, &l, &vols, &mut p, preos);
    if preos {
        p.checks.extend(preos_hiber_checks());
    }
    let id = d.identity();
    if json::enabled() {
        json::emit(&json::alloc_plan(disk, &p, max_size, &id, o.apply, None));
    } else {
        print_alloc_plan(&p, max_size, preos);
        print!("{}", id.render("target"));
    }
    if !p.ok() {
        let c = p.checks.iter().find(|c| c.status == alloc::Status::Fail).unwrap();
        return Err(format!("pre-check failed: {} — {}", c.name, c.detail));
    }
    if !o.apply {
        if json::enabled() {
            json::emit(&json::dry_run());
        } else {
            println!("dry run: nothing written (add --apply)");
        }
        return Ok(());
    }
    let plan_line = format!("allocate disk {disk}: take {} from #{donor}, give to #{target}", gib(size));
    confirm::gate("partmove", &[("target", &id)], &[plan_line])?;
    drop(d);
    if preos {
        return preos_reserve_alloc(&p, disk, &l);
    }
    run_alloc(p.journal(disk), &o)
}

/// The partition number of the running Windows' WinRE when it actually moves on
/// the system disk (for plan()'s disable/enable bracket). Second value is a
/// refusal reason when a moving recovery partition's WinRE status is unknown.
fn winre_for(disk: u32, l: &engine::Layout, donor: u32, target: u32, size: u64) -> (Option<u32>, Option<String>) {
    let (a, b) = match (l.find_num(target), l.find_num(donor)) {
        (Some(a), Some(b)) if a.start < b.start => (a, b),
        _ => return (None, None),
    };
    // only a recovery partition that actually moves can be the live WinRE
    let recovery_moves = alloc::slide(l, a, b, size).0.iter().any(|(p, s)| *s > 0 && p.ptype == guid::RECOVERY);
    if !recovery_moves {
        return (None, None);
    }
    match win::system_disk() {
        Ok(n) if n == disk => match win::winre_location() {
            Ok(loc) => (loc.filter(|(wd, _)| *wd == disk).map(|(_, pn)| pn), None),
            Err(e) => (
                None,
                Some(tr!(
                    "Windows 回復環境 (WinRE) の状態を取得できませんでした ({e})。システム ディスクの回復パーティションは、状態が分からないまま動かせません",
                    "cannot read the Windows Recovery Environment (WinRE) state ({e}); a recovery partition on the system disk cannot move while its state is unknown"
                )),
            ),
        },
        // another Windows' recovery partition is plain data as far as reagentc is concerned
        _ => (None, None),
    }
}

/// The checks only the host can answer (volumes, pagefiles, BitLocker, shrinkable
/// space); appends them to the plan and returns the donor's shrinkable bytes.
/// `preos` is --preos: the plan is queued, not run online. One check only binds
/// a live Windows and is downgraded — the running Windows' own partition can
/// move (PreOS moves it). Everything else still binds, the shrink floor
/// included: the donor shrink itself runs online while the queue is reserved
/// (#86), so its floor is the same as an online run's. Kept checks:
/// pagefile/hibernation refusals, BitLocker (a moved encrypted partition still
/// refuses; an encrypted donor follows the host resize rule — the shrink is
/// online; an encrypted target refuses — the image cannot extend ciphertext),
/// and everything else.
fn host_checks(d: &Disk, l: &engine::Layout, vols: &[win::Volume], p: &mut alloc::Plan, preos: bool) -> Option<u64> {
    use alloc::{Check, Status};
    if p.steps.is_empty() {
        return None; // nonsense geometry: nothing host-side is worth querying
    }
    let part = |num: u32| l.find_num(num).unwrap();
    let vol = |num: u32| win::find_volume(vols, d.number, part(num).start);
    let letters = |num: u32| vol(num).map(|v| win::volume_letters(&v.dev)).unwrap_or_default();
    let fs = |num: u32| vol(num).and_then(|v| win::volume_info(&v.dev)).map(|(_, fs)| fs);

    // what the donor actually has to release: 0 when the gaps cover the request
    // (no shrink step, so the donor needs no resizable volume at all)
    let shrink_amt = p.size.saturating_sub(p.free);
    // donor must shrink and target must extend: both need a mounted NTFS volume
    let fs_list = if shrink_amt > 0 {
        vec![(p.donor, "donor_fs", tl("縮小側", "shrink side")), (p.target, "target_fs", tl("拡張側", "extend side"))]
    } else {
        vec![(p.target, "target_fs", tl("拡張側", "extend side"))]
    };
    for (num, id, name) in fs_list {
        let f = fs(num);
        if f.as_deref() == Some("NTFS") {
            p.checks.push(Check::new(id, Status::Ok, tr!("{name}のファイルシステム", "File system of the {name}"), format!("#{num}: NTFS")));
        } else {
            p.checks.push(
                Check::new(
                    id,
                    Status::Fail,
                    tr!("{name}のファイルシステム", "File system of the {name}"),
                    tr!(
                        "#{num} は {} です。Windows が縮小・拡張できるのは NTFS ボリュームだけです",
                        "#{num} is {}; Windows can shrink and extend NTFS volumes only",
                        f.as_deref().unwrap_or(tl("マウントされていないボリューム", "an unmounted volume"))
                    ),
                )
                .fix(tl("NTFS ボリュームを持つパーティションを指定してください", "choose a partition that holds an NTFS volume")),
            );
        }
    }

    // BitLocker (the FVE header on the first sector): a moved volume refuses (BitLocker's
    // driver blocks raw writes into it, see bitlocker::move_refusal); the donor and the
    // target are resized by Windows in place, which works encrypted once they are unlocked
    let encrypted = |num: u32| {
        let mut b = [0u8; 512];
        // fail closed: an unreadable first sector could be a BitLocker volume
        Dev::read_at(d, part(num).start, &mut b).map(|_| bitlocker::is_encrypted(&b))
    };
    let resized: Vec<u32> = if shrink_amt > 0 { vec![p.donor, p.target] } else { vec![p.target] };
    let mut bde_ok = Vec::new();
    let mut bde_fail = Vec::new();
    for &num in p.moves.iter().chain(&resized) {
        let moved = p.moves.contains(&num);
        match encrypted(num) {
            Ok(false) => {}
            Err(e) => bde_fail.push(tr!(
                "#{num}: 先頭セクタを読めず BitLocker の有無を確認できませんでした ({e})",
                "#{num}: cannot read the first sector to check for BitLocker ({e})"
            )),
            Ok(true) => {
                let r = if moved {
                    let name = vol(num).and_then(|v| win::volume_letters(&v.dev).into_iter().next());
                    Err(bitlocker::move_refusal(&name.unwrap_or(format!("#{num}"))))
                } else if preos && num == p.target {
                    // the extend runs inside the image and WinPE has no
                    // BitLocker driver: FSCTL_EXTEND_VOLUME cannot reach
                    // ciphertext. Only the target lands here — the donor's
                    // shrink runs online on the host while reserving (#86), so
                    // an encrypted donor follows the host rule below.
                    Err(tl(
                        "暗号化されたボリュームは PreOS で拡張できません (BitLocker のドライバがありません)。先に解除してください",
                        "an encrypted volume cannot be extended in PreOS (there is no BitLocker driver); decrypt it first",
                    )
                    .into())
                } else {
                    match vol(num).map(bde_query) {
                        Some((name, Ok(s))) => bitlocker::check_unlocked_stable(&name, &s),
                        Some((_, Err(e))) => Err(tr!("BitLocker の状態を確認できませんでした ({e})", "cannot check the BitLocker state ({e})")),
                        None => Err(tl("BitLocker のボリュームがロックされているか、マウントされていません", "the BitLocker volume is locked or not mounted").into()),
                    }
                };
                match r {
                    Ok(()) => bde_ok.push(format!("#{num}")),
                    Err(m) => bde_fail.push(format!("#{num}: {m}")),
                }
            }
        }
    }
    if !bde_fail.is_empty() {
        p.checks.push(Check::new("bitlocker", Status::Fail, "BitLocker", bde_fail.join(" / ")));
    } else if bde_ok.is_empty() {
        p.checks.push(Check::new("bitlocker", Status::Ok, "BitLocker", "not present on moved or resized partitions"));
    } else {
        p.checks.push(Check::new(
            "bitlocker",
            Status::Ok,
            "BitLocker",
            tr!(
                "{} は暗号化したまま縮小・拡張します (Windows が行います)",
                "{} stay encrypted while Windows shrinks or extends them",
                bde_ok.join(", ")
            ),
        ));
    }

    // the running Windows' own partition can never be locked long enough to move
    let sys = win::system_partition();
    let sys_hit: Vec<String> = p
        .moves
        .iter()
        .filter(|&&num| sys == Some((d.number, part(num).start)))
        .map(|n| format!("#{n}"))
        .collect();
    if sys_hit.is_empty() {
        p.checks.push(Check::new("system", Status::Ok, tl("実行中の Windows", "Running Windows"), "not moved"));
    } else if preos {
        p.checks.push(Check::new(
            "system",
            Status::Warn,
            tl("実行中の Windows", "Running Windows"),
            tr!(
                "{} は起動中の Windows 自身のパーティションです。PreOS で動かします (実行中はブートエントリを PreOS に固定します)",
                "{} is the running Windows' own partition; it moves in PreOS (the boot default pins to PreOS while it is in flight)",
                sys_hit.join(", ")
            ),
        ));
    } else {
        p.checks.push(
            Check::new(
                "system",
                Status::Fail,
                tl("実行中の Windows", "Running Windows"),
                tr!(
                    "{} は起動中の Windows 自身のパーティションのため、動かせません",
                    "{} is the running Windows' own partition and cannot move",
                    sys_hit.join(", ")
                ),
            )
            .fix(tl(
                "Windows が使用中のため、起動中は動かせません。--preos を付けると起動時実行 (PreOS) に予約できます",
                "Windows is using it, so it cannot move while Windows runs; --preos queues it for a boot-time (PreOS) run instead",
            )),
        );
    }

    // every drive letter on a moved partition: pagefiles block the lock, a live
    // hibernation image would corrupt a resumed other-Windows
    let moved_letters: Vec<(u32, String)> =
        p.moves.iter().flat_map(|&n| letters(n).into_iter().map(move |l| (n, l))).collect();
    let letters_only: Vec<String> = moved_letters.iter().map(|(_, l)| l.to_ascii_uppercase()).collect();
    let label = |ls: &[String]| {
        ls.iter()
            .map(|l| match moved_letters.iter().find(|(_, ml)| ml.eq_ignore_ascii_case(l)) {
                Some((n, _)) => format!("#{n} ({l})"),
                None => l.clone(),
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    let sysdrive = win::system_drive().unwrap_or_else(|_| "C:".into());
    match win::pagefile_state() {
        Ok((active, configured)) => match pagefile::classify(&active, &configured, &letters_only) {
            pagefile::State::Clear => {
                p.checks.push(Check::new("pagefile", Status::Ok, tl("ページファイル", "Pagefile"), "not on moved volumes"))
            }
            pagefile::State::Configured(ls) => {
                let c = Check::new(
                    "pagefile",
                    Status::Fail,
                    tl("ページファイル", "Pagefile"),
                    tr!(
                        "{} に Windows のページファイル (pagefile.sys) が設定されています。使用中のページファイルはボリュームをロックできないため、このパーティションは動かせません",
                        "{} has a Windows pagefile (pagefile.sys) configured; a volume with a pagefile in use cannot be locked, so this partition cannot move",
                        label(&ls)
                    ),
                );
                let after = pagefile::without(&configured, &ls, &sysdrive);
                let fix = tr!(
                    "ページファイルを {sysdrive} へ移して Windows を再起動してください (GUI では下のボタン、コマンドでは partmove pagefile --off {} --apply)",
                    "move the pagefile to {sysdrive} and restart Windows (the button below in the GUI, or partmove pagefile --off {} --apply on the command line)",
                    ls.join(" --off ")
                );
                // the button only where the move fits; an unreadable size is left to
                // `partmove pagefile --apply`, which fails closed on it
                p.checks.push(match system_room(&configured, &after, &ls, &sysdrive) {
                    Ok((need, free)) if !pagefile::room_ok(need, free) => c.fix(tr!(
                        "{}。{sysdrive} の空きを増やしてから、ページファイルを移して Windows を再起動してください",
                        "{}; free up space on {sysdrive}, then move the pagefile and restart Windows",
                        room_short(&sysdrive, need, free)
                    )),
                    Ok((need, free)) if need > 0 => c
                        .fix(tr!(
                            "{fix}。{sysdrive} の空き {} のうち約 {} を使います",
                            "{fix} ({sysdrive} has {} free; this uses about {})",
                            gib(free),
                            gib(need)
                        ))
                        .action(alloc::Action::PagefileOff(ls)),
                    _ => c.fix(fix).action(alloc::Action::PagefileOff(ls)),
                });
            }
            pagefile::State::RebootPending(ls) => p.checks.push(
                Check::new(
                    "pagefile",
                    Status::Fail,
                    tl("ページファイル", "Pagefile"),
                    tr!(
                        "{} から外す設定は済んでいますが、再起動するまでは使用中のままです",
                        "the pagefile is already removed from {} in the settings, but stays in use until Windows restarts",
                        label(&ls)
                    ),
                )
                .fix(tl("Windows を再起動してから、もう一度チェックしてください", "restart Windows, then check again"))
                .action(alloc::Action::Reboot),
            ),
        },
        Err(e) => p.checks.push(Check::new(
            "pagefile",
            Status::Warn,
            tl("ページファイル", "Pagefile"),
            tr!(
                "ページファイルの設定を読めませんでした ({e})。移動時にボリュームをロックできず失敗することがあります",
                "cannot read the pagefile settings ({e}); the move may fail when it cannot lock the volume"
            ),
        )),
    }
    for (n, letter) in &moved_letters {
        let n = *n;
        if win::root_file_exists(letter, "pagefile.sys")
            && !p.checks.iter().any(|c| c.id == "pagefile" && c.status == Status::Fail)
        {
            p.checks.push(Check::new(
                "pagefile_sys",
                Status::Warn,
                "pagefile.sys",
                tr!(
                    "{letter}\\pagefile.sys がありますが、ページファイルとしては設定されていません (古い残りです。ボリュームといっしょに移動します)",
                    "{letter}\\pagefile.sys exists but is not configured as a pagefile (a leftover; it moves with the volume)"
                ),
            ));
        }
        match win::hibernation_active(letter) {
            Ok(Some(true)) => {
                let _ = n;
                p.checks.push(
                    Check::new(
                        "hibernation",
                        Status::Fail,
                        tl("休止状態", "Hibernation"),
                        tr!(
                            "{letter}\\hiberfil.sys に休止状態のイメージがあります。このボリュームの別の Windows が休止中で、動かすと再開時に壊れます",
                            "{letter}\\hiberfil.sys holds a hibernation image: another Windows on this volume is hibernated, and moving it would corrupt that Windows when it resumes"
                        ),
                    )
                    .fix(tl(
                        "その Windows を起動して完全にシャットダウンするか、休止状態を無効にしてください",
                        "start that Windows and shut it down fully, or turn hibernation off",
                    )),
                );
            }
            Ok(Some(false)) => p.checks.push(Check::new(
                "hibernation",
                Status::Warn,
                tl("休止状態", "Hibernation"),
                tr!(
                    "{letter}\\hiberfil.sys がありますが、休止中のイメージではありません (ボリュームといっしょに移動します)",
                    "{letter}\\hiberfil.sys exists but holds no hibernation image (it moves with the volume)"
                ),
            )),
            Ok(None) => {}
            Err(e) => p.checks.push(Check::new(
                "hibernation",
                Status::Fail,
                tl("休止状態", "Hibernation"),
                tr!(
                    "{letter}\\hiberfil.sys を読めません ({e})。別の Windows が休止中かどうか判定できません",
                    "cannot read {letter}\\hiberfil.sys ({e}); cannot tell whether another Windows is hibernated"
                ),
            )),
        }
        if win::root_file_exists(letter, "swapfile.sys") {
            p.checks.push(Check::new(
                "swapfile",
                Status::Warn,
                "swapfile.sys",
                tr!(
                    "{letter}\\swapfile.sys があります (その Windows の起動中だけ使われます)",
                    "{letter}\\swapfile.sys exists (used only while that Windows runs)"
                ),
            ));
        }
    }

    // how far Windows will shrink the donor (immovable files included); its
    // verdict only gates the plan when the gaps cannot cover the request, but
    // the room itself still caps how large --size could be (room + free)
    match win::partition_supported_size(d.number, p.donor) {
        Ok((min, _max)) => {
            let room = part(p.donor).length.saturating_sub(min);
            if shrink_amt == 0 {
                // the gaps cover it: the donor stays untouched whatever room says
            } else if shrink_amt <= room {
                p.checks.push(Check::new(
                    "shrink",
                    Status::Ok,
                    tl("縮小可能な量", "Shrinkable space"),
                    format!("{} available, {} requested", mib(room), mib(shrink_amt)),
                ));
            } else {
                // the request is over the online floor: name the immovable things
                // that hold it (pagefile, hiberfil, shadow storage) so the user can
                // remove them and re-measure — issue #13 stage A
                p.checks.push(
                    Check::new(
                        "shrink",
                        Status::Fail,
                        tl("縮小可能な量", "Shrinkable space"),
                        tr!(
                            "#{} をオンラインで縮められるのは {} までです (空きを引いてなお {} 必要)。ボリュームの後ろのほうに移動できないファイルがあるためです",
                            "#{} can shrink online by at most {} ({} is still needed after the free space); files near the end of the volume cannot be moved",
                            p.donor,
                            gib(room),
                            gib(shrink_amt)
                        ),
                    )
                    .fix(tr!(
                        "サイズを {} 以下にしてください。{}",
                        "use a size of {} or less. {}",
                        gib(room + p.free),
                        blockers::REMEDY_HINT
                    )),
                );
                if let Some(v) = vol(p.donor) {
                    p.checks.extend(blockers::checks(&blocker_facts(v, &sysdrive)));
                }
            }
            Some(room + p.free)
        }
        Err(e) => {
            if shrink_amt > 0 {
                p.checks.push(Check::new(
                    "shrink",
                    if preos { Status::Warn } else { Status::Fail },
                    tl("縮小可能な量", "Shrinkable space"),
                    if preos {
                        // unmeasurable is not unshrinkable: the reservation's
                        // online shrink tries anyway and aborts cleanly — the
                        // disk is untouched until it succeeds
                        tr!(
                            "#{} を縮められる量を Windows から取得できませんでした ({e})。予約時のオンライン縮小がそのまま試行します",
                            "cannot get from Windows how far #{} can shrink ({e}); the reservation's online shrink tries anyway",
                            p.donor
                        )
                    } else {
                        tr!("#{} を縮められる量を Windows から取得できませんでした ({e})", "cannot get from Windows how far #{} can shrink ({e})", p.donor)
                    },
                ));
            }
            (p.free > 0).then_some(p.free)
        }
    }
}

/// Host operations for the composite: NTFS resizes go to Windows itself
/// (Resize-Partition), WinRE to reagentc.
struct HostOps<'a> {
    d: &'a Disk,
}

impl alloc::Ops for HostOps<'_> {
    fn resize(&mut self, part: &guid::Guid, new_len: u64) -> Result<(), String> {
        // the journal stores GUIDs; resolve the number fresh from the current layout
        let l = Dev::layout(self.d)?;
        let p = l.find_id(part).ok_or("resize: partition gone")?;
        if p.length == new_len {
            // resize_step calls us here only when the filesystem is still
            // short: the partition already reaches — extend just the fs. Rare
            // on the host (a crash inside Resize-Partition between its halves);
            // the PreOS path splits the two deliberately.
            return extend_fs_volume(self.d.number, p.start, new_len, self.d.sector_size as u64);
        }
        win::resize_partition(self.d.number, p.number, new_len)
    }
    fn winre(&mut self, enable: bool, num: u32) -> Result<(), String> {
        win::winre_set(enable, enable.then_some((self.d.number, num)))
    }
}

/// The filesystem half of an extend once the partition itself reaches
/// `new_len`: wait for the volume and its NTFS to (re)mount, give it a letter
/// when automount did not, then FSCTL_EXTEND_VOLUME. Shared by the host's
/// resize redo and the PreOS extend (#86); restore --part does the same dance.
fn extend_fs_volume(disk: u32, start: u64, new_len: u64, ss: u64) -> Result<(), String> {
    let d2 = Disk::open(disk, false)?;
    d2.refresh();
    let Some(dev) = win::wait_volume(disk, start)? else {
        return Err("the resized volume never surfaced; extend its NTFS later".into());
    };
    let mut fs_up = false;
    for _ in 0..40 {
        if let Some((_, fs)) = win::volume_info(&dev)
            && fs.eq_ignore_ascii_case("ntfs")
        {
            fs_up = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    if !fs_up {
        return Err("the resized volume's NTFS never mounted; extend it later".into());
    }
    let mut letters = win::volume_letters(&dev);
    if letters.is_empty()
        && let Some(c) = win::free_letters().into_iter().next()
    {
        win::assign_letter(&dev, c)?;
        letters = win::volume_letters(&dev);
    }
    let c = letters.first().cloned().ok_or("the volume never got a letter to extend through")?;
    win::extend_volume(&format!("\\\\.\\{c}"), new_len / ss)
}

/// What a step does, for the text plan and the step log lines. Under --preos
/// the shrink runs online while the queue is reserved (the staged image has no
/// NTFS shrink — diskpart's failed there, #86) and the extend runs in the
/// image as a GPT-entry length write plus FSCTL_EXTEND_VOLUME.
fn step_desc(s: &alloc::Step, preos: bool) -> String {
    match s {
        alloc::Step::WinreDisable { num, .. } => {
            format!("reagentc /disable   (recovery partition #{num} is the live WinRE)")
        }
        alloc::Step::Shrink { num, from_len, new_len, .. } => {
            let via = if preos { "NTFS resize online, before the queue" } else { "NTFS resize" };
            format!("shrink #{num}: {} -> {}   ({via})", gib(*from_len), gib(*new_len))
        }
        alloc::Step::Move { num, from, to, .. } => {
            format!("move #{num} right {}   (journaled copy)", gib(to - from))
        }
        alloc::Step::WinreEnable { num, .. } => {
            format!("reagentc /setreimage + /enable    (recovery partition #{num} at its new home; Winre.wim copied back first if /disable took it off)")
        }
        alloc::Step::Extend { num, from_len, new_len, .. } => {
            let via = if preos { "GPT entry + FSCTL_EXTEND_VOLUME in the image" } else { "NTFS resize" };
            format!("extend #{num}: {} -> {}   ({via})", gib(*from_len), gib(*new_len))
        }
        alloc::Step::NtfsShrink { num, from_len, new_len, .. } => {
            format!("offline NTFS shrink #{num}: {} -> {}   (clusters moved below the new end)", gib(*from_len), gib(*new_len))
        }
        alloc::Step::Files { num, src, dst, .. } => {
            let src = if src.is_empty() { "(whole volume)".to_string() } else { format!("\\{src}") };
            format!("move files {src} -> #{num} \\{dst}   (copy, SHA-256 compare, then delete the source)")
        }
        alloc::Step::Delete { num, len, .. } => format!("delete #{num} ({})", gib(*len)),
        alloc::Step::Create { num, len, .. } => format!("create #{num} ({})   (made on the host while reserving)", gib(*len)),
    }
}

fn print_alloc_plan(p: &alloc::Plan, max_size: Option<u64>, preos: bool) {
    let taken = p.size.saturating_sub(p.free);
    if p.free > 0 && taken > 0 {
        println!(
            "plan: take {} off #{} plus {} of unallocated space between the partitions, give {} to #{}",
            mib(taken), p.donor, mib(p.free), mib(p.size), p.target
        );
    } else if p.free > 0 {
        println!(
            "plan: use {} of unallocated space between the partitions, give {} to #{} (#{} stays untouched)",
            mib(p.free.min(p.size)), mib(p.size), p.target, p.donor
        );
    } else {
        println!("plan: take {} off #{}, give to #{}", gib(p.size), p.donor, p.target);
    }
    for c in &p.checks {
        let mark = match c.status {
            alloc::Status::Ok => "ok",
            alloc::Status::Warn => "!!",
            alloc::Status::Fail => "XX",
        };
        println!("  [{mark}] {}: {}{}{}", c.name, c.detail, if c.fix.is_empty() { "" } else { " — " }, c.fix);
    }
    if let Some(m) = max_size {
        if p.free > 0 {
            println!("  the request can be at most {} ({} already unallocated, the rest off the donor)", gib(m), mib(p.free));
        } else {
            println!("  the donor can release at most {}", gib(m));
        }
    }
    for (i, s) in p.steps.iter().enumerate() {
        println!("  {:>2}. {}", i + 1, step_desc(s, preos));
    }
}

/// Run (or resume) an allocate composite to completion.
fn run_alloc(j: AllocJournal, o: &Opts) -> Result<(), String> {
    let d = Disk::open(j.disk, true)?;
    let total_steps = j.steps.len() as u64;
    // a move's copy total is its partition length only until its engine journal (a
    // resume) or its first progress event says what the NTFS bitmap actually left
    // to copy; the totals below are refined to the real bytes as that is learned
    let move_len = |s: &alloc::Step| match s {
        alloc::Step::Move { length, .. } => Some(*length),
        _ => None,
    };
    let total_copy = std::cell::Cell::new(j.steps.iter().filter_map(move_len).sum::<u64>());
    // moves before the resume point already copied their bytes
    let copied = std::cell::Cell::new(
        j.steps[..j.done.min(j.steps.len())]
            .iter()
            .filter_map(move_len)
            .sum::<u64>(),
    );
    // the move in flight: its partition length until the real copy total is known
    let cur_len = std::cell::Cell::new(0u64);
    let cur_total = std::cell::Cell::new(0u64);
    let init_inner = j.inner.clone();
    let t0 = std::time::Instant::now();
    let last_emit = std::cell::Cell::new(std::time::Instant::now());
    let last_pct = std::cell::Cell::new(u64::MAX);
    let mut seeded = false;
    let mut on_step = |n: u32, s: &alloc::Step, done: bool| {
        if json::enabled() {
            json::emit(&json::alloc_step(n as u64, total_steps, s, done));
        } else {
            eprintln!("step {n}/{total_steps}: {} {}", step_desc(s, false), if done { "done" } else { "running" });
        }
        if let alloc::Step::Move { length, .. } = s {
            if done {
                // a move that reported no progress (resumed at its finish phase) counts
                // at its last known total, else its full length
                copied.set(
                    copied.get()
                        + if cur_total.get() > 0 {
                            cur_total.get()
                        } else {
                            *length
                        },
                );
                cur_total.set(0);
                cur_len.set(0);
            } else {
                cur_len.set(*length);
                cur_total.set(0);
                // a move resumed mid-copy already knows its real copy list
                if !seeded {
                    seeded = true;
                    if let Some(inner) = &init_inner {
                        let t = inner.copy_total();
                        cur_total.set(t);
                        total_copy.set(total_copy.get() - (length - t));
                    }
                }
            }
        }
    };
    let mut on_progress = |n: u64, done: u64, total: u64| {
        if cur_total.get() != total {
            // first report of this move's real copy total: refine the estimate that
            // was planned as the whole partition length
            if cur_total.get() == 0 && total <= cur_len.get() {
                total_copy.set(total_copy.get() - (cur_len.get() - total));
            }
            cur_total.set(total);
        }
        if json::enabled() {
            if done == total || last_emit.get().elapsed().as_millis() >= 250 {
                last_emit.set(std::time::Instant::now());
                let rate = ((copied.get() + done) as f64 / t0.elapsed().as_secs_f64().max(0.001)) as u64;
                json::emit(&json::alloc_progress(n, done, total, copied.get() + done, total_copy.get(), rate));
            }
        } else {
            let pct = done * 100 / total;
            if pct != last_pct.get() {
                last_pct.set(pct);
                let rate = (copied.get() + done) as f64 / MIB as f64 / t0.elapsed().as_secs_f64().max(0.001);
                eprint!("\rcopy {pct:>3}%  {}  {rate:.0} MiB/s   ", mib(done));
            }
        }
    };
    let r = {
        let mut ops = HostOps { d: &d };
        alloc::run(&d, &mut FileAllocJournal(&o.journal), &mut ops, j, alloc::Crash { step: o.crash_after, chunks: o.crash_chunks }, &mut on_step, &mut on_progress)
    };
    if !json::enabled() {
        eprintln!();
    }
    r?;
    if json::enabled() {
        json::emit(&json::alloc_done(t0.elapsed().as_secs()));
    } else {
        println!("done in {}s", t0.elapsed().as_secs());
    }
    Ok(())
}

/// `resume` on an allocate journal: re-emit the plan (with done_steps) then run.
fn resume_alloc(j: AllocJournal, o: &Opts) -> Result<(), String> {
    check_system_disk(j.disk, o)?;
    let d = Disk::open(j.disk, false)?;
    let id = d.identity();
    let l = d.layout()?;
    // display labels come from the GUIDs, not the step list: a plan whose gaps
    // covered the request has no shrink step to find the donor by
    let num_of = |g| l.parts.iter().find(|p| p.id == g).map(|p| p.number).unwrap_or(0);
    let shrunk: u64 = j
        .steps
        .iter()
        .find_map(|s| match s {
            alloc::Step::Shrink { from_len, new_len, .. } => Some(from_len - new_len),
            _ => None,
        })
        .unwrap_or(0);
    let plan = alloc::Plan {
        disk_guid: j.disk_guid,
        size: j.size,
        target: num_of(j.target),
        donor: num_of(j.donor),
        target_id: j.target,
        donor_id: j.donor,
        free: j.size.saturating_sub(shrunk),
        steps: j.steps.clone(),
        moves: j
            .steps
            .iter()
            .filter_map(|s| match s {
                alloc::Step::Move { num, .. } => Some(*num),
                _ => None,
            })
            .collect(),
        between: vec![],
        checks: vec![],
    };
    let text = format!("resume allocate disk {}: step {}/{}", j.disk, j.done, j.steps.len());
    if json::enabled() {
        json::emit(&json::alloc_plan(j.disk, &plan, None, &id, o.apply, Some(j.done)));
    } else {
        println!("{text}");
        print_alloc_plan(&plan, None, false);
        print!("{}", id.render("target"));
    }
    if !o.apply {
        if json::enabled() {
            json::emit(&json::dry_run());
        } else {
            println!("dry run: nothing written (add --apply)");
        }
        return Ok(());
    }
    confirm::gate("partmove", &[("target", &id)], &[text])?;
    drop(d);
    run_alloc(j, o)
}

/// `pagefile`: where Windows keeps its pagefiles, and with `--off <X:>` take them off those
/// drives (the PagingFiles registry value; a system-managed one on the system drive when
/// none is left). Windows applies the change at the next boot: allocate refuses to move a
/// volume whose pagefile is in use until then.
/// What can hold an online shrink back on `v` — the immovable things a failed
/// Get-PartitionSupportedSize floor points at (issue #13 stage A). Only called
/// when a shrink already refused: every query here (pagefile usage, hiberfil,
/// VSS diff areas) is a cost paid on the failure path alone.
fn blocker_facts(v: &win::Volume, sysdrive: &str) -> blockers::Facts {
    let letters: Vec<String> = win::volume_letters(&v.dev).into_iter().map(|l| l.to_ascii_uppercase()).collect();
    let (pf_state, pagefile_bytes) = match win::pagefile_state() {
        Ok((active, configured)) => {
            let state = pagefile::classify(&active, &configured, &letters);
            // the usage query is only worth spawning when a pagefile is actually
            // on this volume — its size goes into the blocker row
            let bytes = match &state {
                pagefile::State::Clear => None,
                _ => win::pagefile_usage().ok().map(|u| {
                    u.iter()
                        .filter(|(p, _)| pagefile::letter(p).is_some_and(|l| letters.contains(&l)))
                        .map(|(_, mb)| mb << 20)
                        .sum()
                }),
            };
            (Ok(state), bytes)
        }
        Err(e) => (Err(e), None),
    };
    let mut hiberfil = blockers::Hiberfil::Absent;
    for l in &letters {
        match win::hibernation_active(l) {
            Ok(Some(live)) => {
                hiberfil = blockers::Hiberfil::Present {
                    letter: l.clone(),
                    bytes: win::root_file_len(l, "hiberfil.sys").unwrap_or(0),
                    live,
                };
                break;
            }
            Ok(None) => {}
            Err(_) => {
                hiberfil = blockers::Hiberfil::Unreadable { letter: l.clone(), bytes: win::root_file_len(l, "hiberfil.sys") };
                break;
            }
        }
    }
    blockers::Facts {
        volume: v.dev.clone(),
        letters,
        system_drive: sysdrive.to_string(),
        pagefile: pf_state,
        pagefile_bytes,
        hiberfil,
        shadow: vss::shadow_storage_on(&v.dev),
    }
}

fn cmd_pagefile(args: &[String]) -> Result<(), String> {
    let mut off: Vec<String> = Vec::new();
    let mut apply = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--apply" => apply = true,
            "--off" => {
                let v = args.get(i + 1).ok_or("--off needs a drive letter")?;
                let l = pagefile::parse_letter(v).ok_or_else(|| format!("bad drive letter {v:?}"))?;
                if !off.contains(&l) {
                    off.push(l);
                }
                i += 1;
            }
            other => return Err(format!("pagefile: unexpected argument {other:?}")),
        }
        i += 1;
    }
    if apply && off.is_empty() {
        return Err("--apply needs --off <drive>".into());
    }
    let system = win::system_drive()?;
    if off.contains(&system) {
        return Err(format!("{system} is the system drive: the pagefile moves to it, not off it"));
    }
    let (active, configured) = win::pagefile_state()?;
    let after = if off.is_empty() { configured.clone() } else { pagefile::without(&configured, &off, &system) };
    if !off.is_empty() && after == configured {
        return Err(format!(
            "no pagefile is configured on {}: nothing to change{}",
            off.join(", "),
            if pagefile::reboot_pending(&active, &configured, &system) { " (restart Windows to release the one in use)" } else { "" }
        ));
    }
    let (need, free) = if off.is_empty() { (0, None) } else {
        let (n, f) = system_room(&configured, &after, &off, &system)?;
        (n, Some(f))
    };
    if let Some(f) = free.filter(|f| apply && !pagefile::room_ok(need, *f)) {
        return Err(tr!(
            "{}。{system} の空きを増やしてからやり直してください (設定は変えていません)",
            "{}; free up space on {system} and try again (no setting was changed)",
            room_short(&system, need, f)
        ));
    }
    let applied = if apply {
        let line = format!("PagingFiles: [{}] -> [{}]", configured.join("; "), after.join("; "));
        confirm::gate_setting("partmove", std::slice::from_ref(&line))?;
        win::set_paging_files(&after)?;
        let (_, now) = win::pagefile_state()?;
        if now != after {
            return Err(format!("PagingFiles reads back as [{}], expected [{}]", now.join("; "), after.join("; ")));
        }
        runlog::note(&["PagingFiles written; takes effect at the next boot".into()]);
        true
    } else {
        false
    };
    let now = if applied { &after } else { &configured };
    let pending = pagefile::reboot_pending(&active, now, &system);
    let strs = |v: &[String]| v.iter().map(|s| json::Val::Str(s.clone())).collect();
    if json::enabled() {
        let mut o = json::doc();
        o.str("system", &system)
            .arr("active", strs(&active))
            .arr("configured", strs(&configured))
            .arr("after", strs(&after))
            .num("system_need", need)
            .opt_num("system_free", free)
            .bool("applied", applied)
            .bool("reboot_required", pending);
        json::emit(&o);
    } else {
        println!("in use:     {}", if active.is_empty() { "(none)".into() } else { active.join(", ") });
        println!("configured: {}", if configured.is_empty() { "(none)".into() } else { configured.join(", ") });
        if !off.is_empty() {
            println!("after --off {}: {}", off.join(" "), after.join(", "));
            if let Some(f) = free {
                println!("{system} free:   {} (a new pagefile takes about {})", gib(f), gib(need));
            }
        }
        if applied {
            println!("written. Restart Windows for it to take effect.");
        } else if !off.is_empty() {
            println!("dry run: nothing changed (add --apply)");
        } else if pending {
            println!("a pagefile in use is no longer configured: restart Windows to release it");
        }
    }
    Ok(())
}

/// `partmove hibernate [--off] [--apply]`: report the running Windows'
/// hiberfil.sys, or with --off delete it through
/// CallNtPowerInformation(SystemReserveHiberFile) — the documented API behind
/// `powercfg /h off`, so no shell-out and no reboot. A shrink-blocker check
/// offers this when hiberfil.sys sits on the system volume.
fn cmd_hibernate(args: &[String]) -> Result<(), String> {
    let mut off = false;
    let mut apply = false;
    for a in args {
        match a.as_str() {
            "--off" => off = true,
            "--apply" => apply = true,
            other => return Err(format!("hibernate: unexpected argument {other:?}")),
        }
    }
    if apply && !off {
        return Err("--apply needs --off".into());
    }
    let system = win::system_drive()?;
    let path = format!("{system}\\hiberfil.sys");
    let exists = Path::new(&path).exists();
    let size = std::fs::metadata(&path).ok().map(|m| m.len());
    if off && !exists {
        return Err(format!("{path} does not exist: nothing to change"));
    }
    let applied = if apply {
        confirm::gate_setting("partmove", &[format!("hibernate off: delete {path} (disables fast startup too)")])?;
        win::hibernation_reserve(false)?;
        if Path::new(&path).exists() {
            return Err(format!("SystemReserveHiberFile returned but {path} still exists"));
        }
        runlog::note(&[format!("{path} deleted; hibernation disabled")]);
        true
    } else {
        false
    };
    if json::enabled() {
        let mut o = json::doc();
        o.str("system", &system)
            .str("path", &path)
            .bool("exists", exists)
            .opt_num("size", size)
            .bool("applied", applied);
        json::emit(&o);
    } else {
        match (exists, size) {
            (true, Some(n)) => println!("{path}: {n} bytes (hibernation file)"),
            (true, None) => println!("{path}: present, size unreadable"),
            _ => println!("{path}: absent (hibernation off)"),
        }
        if applied {
            println!("deleted. Hibernation and fast startup are off; no restart needed.");
        } else if off {
            println!("dry run: nothing changed (add --apply)");
        }
    }
    Ok(())
}

/// `partmove shadows [--delete <vol>]... [--apply]`: which volumes host System
/// Restore shadow storage (VSS diff areas), and how much sits on each. With
/// --delete, every shadow copy stored on the volume is deleted — restore
/// points are destroyed — through the VSS COM API (no vssadmin). A
/// shrink-blocker check offers this when diff areas cap the shrink.
fn cmd_shadows(args: &[String]) -> Result<(), String> {
    let mut dels: Vec<String> = Vec::new();
    let mut apply = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--apply" => apply = true,
            "--delete" => {
                let v = args.get(i + 1).ok_or("--delete needs a volume")?;
                dels.push(v.clone());
                i += 1;
            }
            other => return Err(format!("shadows: unexpected argument {other:?}")),
        }
        i += 1;
    }
    if apply && dels.is_empty() {
        return Err("--apply needs --delete <volume>".into());
    }
    // a drive letter resolves to the volume's \\?\Volume{guid} device path —
    // the JSON action always carries the path
    let resolve = |name: &str| -> Result<String, String> {
        if let Some(l) = pagefile::parse_letter(name) {
            let vols = win::volumes()?;
            for v in &vols {
                if win::volume_letters(&v.dev).iter().any(|x| x.eq_ignore_ascii_case(&l)) {
                    return Ok(v.dev.clone());
                }
            }
            return Err(format!("no volume mounted at {l}"));
        }
        if name.starts_with(r"\\?\Volume{") || name.starts_with(r"\\.\Volume{") {
            return Ok(name.trim_end_matches('\\').to_string());
        }
        Err(format!("bad volume {name:?}: give a drive letter or \\\\?\\Volume{{guid}}"))
    };
    let dels: Vec<String> = dels.iter().map(|d| resolve(d)).collect::<Result<_, _>>()?;
    // listing mode asks every volume; --delete asks only its targets
    let devs: Vec<String> = if dels.is_empty() {
        win::volumes()?.into_iter().map(|v| v.dev).collect()
    } else {
        dels.clone()
    };
    let label = |dev: &str| match win::volume_letters(dev).first() {
        Some(l) => l.clone(),
        None => dev.to_string(),
    };
    if apply {
        confirm::gate_setting(
            "partmove",
            &dels
                .iter()
                .map(|d| format!("delete every shadow copy (restore point) stored on {}", label(d)))
                .collect::<Vec<_>>(),
        )?;
    }
    let mut rows = Vec::new();
    for dev in &devs {
        rows.push((dev.clone(), vss::shadow_storage_on(dev)));
    }
    let mut deleted = 0usize;
    if apply {
        for dev in &dels {
            deleted += vss::delete_shadows_on(dev)?;
        }
        runlog::note(&[format!("deleted {deleted} shadow copies on {}", dels.join(", "))]);
    }
    if json::enabled() {
        let mut o = json::doc();
        o.arr(
            "volumes",
            rows.iter()
                .map(|(dev, r)| {
                    let letters = win::volume_letters(dev).into_iter().map(json::Val::Str).collect();
                    let mut fields = vec![
                        ("volume".into(), json::Val::Str(dev.to_string())),
                        ("letters".into(), json::Val::Arr(letters)),
                    ];
                    match r {
                        Ok(s) => fields.extend([
                            ("snapshots".into(), json::Val::Num(s.snapshots as u64)),
                            ("used".into(), json::Val::Num(s.used)),
                            ("allocated".into(), json::Val::Num(s.allocated)),
                            ("maximum".into(), json::Val::Num(s.maximum)),
                        ]),
                        Err(e) => fields.push(("error".into(), json::Val::Str(e.clone()))),
                    }
                    json::Val::Obj(fields)
                })
                .collect(),
        )
        .bool("applied", apply)
        .num("deleted", deleted as u64);
        json::emit(&o);
    } else {
        for (dev, r) in &rows {
            match r {
                Ok(s) if s.snapshots > 0 || s.allocated > 0 => println!(
                    "{}: {} shadow copies, {} in use (allocated {}, max {})",
                    label(dev),
                    s.snapshots,
                    gib(s.used),
                    gib(s.allocated),
                    if s.maximum == u64::MAX { "no cap".into() } else { gib(s.maximum) },
                ),
                Ok(_) => println!("{}: no shadow storage", label(dev)),
                Err(e) => println!("{}: {e}", label(dev)),
            }
        }
        if apply {
            println!("deleted {deleted} shadow copies");
        } else if !dels.is_empty() {
            println!("dry run: nothing deleted (add --apply)");
        }
    }
    Ok(())
}

fn cmd_resume(args: &[String]) -> Result<(), String> {
    let (o, _) = parse_opts(args)?;
    if json::enabled() && o.apply && !confirm::yes() {
        return Err("--json with --apply requires --yes (the GUI does the confirmation); nothing was written".into());
    }
    let text = std::fs::read_to_string(&o.journal).map_err(|e| format!("{}: {e}", o.journal.display()))?;
    if text.starts_with("kind=split") || text.starts_with("kind=merge") {
        return resume_sm(splitmerge::SmJournal::from_text(&text)?, &o);
    }
    if text.starts_with("kind=recluster") {
        return resume_rc(recluster::Journal::from_text(&text)?, &o);
    }
    if text.starts_with("kind=fsconvert") {
        return resume_fc(fsconvert::FcJournal::from_text(&text)?, &o);
    }
    if text.starts_with("kind=ntfs-shrink-plan") {
        return Err(format!("{} is an ntfs-shrink plan; resume takes the journal next to it", o.journal.display()));
    }
    if text.starts_with("kind=ntfs-shrink") {
        return resume_shrink(&text, &o);
    }
    if text.starts_with("kind=alloc") {
        return resume_alloc(AllocJournal::from_text(&text)?, &o);
    }
    let j = Journal::from_text(&text)?;
    check_system_disk(j.disk, &o)?;
    let plan = format!("resume: disk {} partition {} phase={:?} done={}/{}", j.disk, j.part_id, j.phase, mib(j.done), mib(j.copy_total()));
    let d = Disk::open(j.disk, false)?;
    let id = d.identity();
    if json::enabled() {
        // the partition number is not in the journal; find it by its id. kind/type_name
        // describe orig_type: the partition's real type once the move finishes
        let pnum = d.layout().ok().and_then(|l| l.parts.into_iter().find(|p| p.id == j.part_id)).map(|p| p.number);
        json::emit(&json::move_plan(
            j.disk,
            pnum,
            &j.part_id,
            &j.orig_type,
            j.old_start,
            j.new_start,
            j.length,
            j.chunk,
            j.new_start % MIB == 0,
            &id,
            Some((j.phase, j.done)),
        ));
    } else {
        println!("{plan}");
        print!("{}", id.render("target"));
    }
    if !o.apply {
        if json::enabled() {
            json::emit(&json::dry_run());
        } else {
            println!("dry run: nothing written (add --apply)");
        }
        return Ok(());
    }
    confirm::gate("partmove", &[("target", &id)], &[plan])?;
    run(j, &o)
}

// ---- split / merge (#17) ----
// The pure plans, the journal and the step runner are src/splitmerge.rs, the file
// move is src/fmove.rs over winfs::WinFs. What is here: argument parsing, the
// host facts (volumes, NTFS, protection status, folder scans, the shrink floor,
// free space), the plan output, the gate, and the Windows side of each step.

struct FileSmJournal<'a>(&'a Path);

impl splitmerge::SmStore for FileSmJournal<'_> {
    fn save(&mut self, j: &splitmerge::SmJournal) -> Result<(), String> {
        write_journal(self.0, &j.to_text())
    }
    fn remove(&mut self) -> Result<(), String> {
        std::fs::remove_file(self.0).map_err(|e| format!("remove journal: {e}"))
    }
}

struct SmHostOps {
    disk: u32,
    fs: winfs::WinFs,
}

impl splitmerge::Ops for SmHostOps {
    fn layout(&self) -> Result<engine::Layout, String> {
        Disk::open(self.disk, false)?.layout()
    }
    fn resize(&mut self, part: &guid::Guid, new_len: u64) -> Result<(), String> {
        let l = self.layout()?;
        let p = l.find_id(part).ok_or("resize: partition gone")?;
        win::resize_partition(self.disk, p.number, new_len)?;
        runlog::note(&[format!("resized partition #{} to {new_len} bytes", p.number)]);
        Ok(())
    }
    fn create(&mut self, part: &guid::Guid, start: u64, len: u64, label: &str, letter: Option<char>) -> Result<(), String> {
        {
            let d = Disk::open(self.disk, true)?;
            let l = d.layout()?;
            if l.find_id(part).is_none() {
                let slot = partops::first_free_slot(&l.parts).ok_or("the GPT has no free entry")?;
                d.create_partition(&win::NewPart { number: slot, start, length: len, ptype: guid::BASIC_DATA, id: *part, attrs: 0 })?;
                runlog::note(&[format!("created partition #{slot}: {len} bytes at {start}")]);
            }
        }
        let dev = win::wait_volume(self.disk, start)?.ok_or("partition created, but Windows never surfaced its volume")?;
        // a crash between the entry and the format leaves a RAW volume: format it now.
        // Nothing has moved yet at this point (moves start only after this step is done).
        if win::volume_info(&dev).map(|(_, fs)| fs) != Some("NTFS".to_string()) {
            fmt::format(&fmt_root(&dev), "NTFS", (!label.is_empty()).then_some(label), true, false, 0, fmt_progress())?;
            if !json::enabled() {
                eprintln!();
            }
            runlog::note(&["formatted NTFS".to_string()]);
        }
        if let Some(c) = letter {
            win::assign_letter(&dev, c)?;
        }
        Ok(())
    }
    fn delete(&mut self, part: &guid::Guid) -> Result<(), String> {
        let d = Disk::open(self.disk, true)?;
        let l = d.layout()?;
        let p = l.find_id(part).ok_or("delete: partition gone")?.clone();
        let vols = win::volumes()?;
        if win::find_volume(&vols, self.disk, p.start).is_some() {
            d.lock_volume(p.start, p.length)?;
        }
        d.delete_partition(&p.id)?;
        runlog::note(&[format!("deleted partition #{}", p.number)]);
        Ok(())
    }
    fn root(&self, part: &guid::Guid) -> Result<String, String> {
        let l = self.layout()?;
        let p = l.find_id(part).ok_or("partition gone")?;
        let vols = win::volumes()?;
        let v = win::find_volume(&vols, self.disk, p.start).ok_or(format!("partition #{} has no volume", p.number))?;
        Ok(v.dev.trim_end_matches('\\').to_string())
    }
    fn fs(&mut self) -> &mut dyn fmove::Fs {
        &mut self.fs
    }
    fn reserve(&mut self, steps: &[alloc::Step], done: usize) -> Result<(), String> {
        // `split --preos` (#86): the shrink and create already ran on this
        // host — the queue records them done and carries only the file moves
        let l = self.layout()?;
        let mut q = preos::Journal::initial(self.disk, l.disk_guid, win::new_guid()?, steps.to_vec());
        q.done = done;
        preos_reserve_or_reuse(&q, &l)
    }
}

/// The mounted NTFS volume of `p`, as a `\\?\Volume{...}` root without the
/// trailing backslash; a Fail check when there is none.
fn ntfs_root(d: &Disk, p: &engine::Part, vols: &[win::Volume], id: &'static str, checks: &mut Vec<alloc::Check>) -> Option<String> {
    use alloc::{Check, Status};
    let Some(v) = win::find_volume(vols, d.number, p.start) else {
        checks.push(Check::new(id, Status::Fail, tl("ファイルシステム", "File system"), tr!("#{} にボリュームがありません", "#{} has no volume", p.number)));
        return None;
    };
    match win::volume_info(&v.dev) {
        Some((_, fs)) if fs == "NTFS" => {
            checks.push(Check::new(id, Status::Ok, tl("ファイルシステム", "File system"), format!("#{}: NTFS", p.number)));
            Some(v.dev.trim_end_matches('\\').to_string())
        }
        other => {
            checks.push(
                Check::new(id, Status::Fail, tl("ファイルシステム", "File system"), tr!("#{} は {} です", "#{} is {}", p.number, other.map(|(_, f)| f).unwrap_or_else(|| "RAW".into())))
                    .fix(tl("NTFS のパーティションだけを分割・結合できます", "only NTFS partitions can be split or merged")),
            );
            None
        }
    }
}

/// The scan's refusals as one Fail check (and the list for --json).
fn problem_check(problems: &[winfs::Problem], checks: &mut Vec<alloc::Check>) -> Vec<(String, String)> {
    use alloc::{Check, Status};
    let list: Vec<(String, String)> = problems.iter().map(|p| (p.path.clone(), p.why.clone())).collect();
    if problems.is_empty() {
        checks.push(Check::new("files", Status::Ok, tl("移すファイル", "Files to move"), tl("すべて移せます", "all can be moved")));
    } else {
        let head: Vec<String> = problems.iter().take(5).map(|p| format!("{} ({})", p.path, p.why)).collect();
        checks.push(
            Check::new("files", Status::Fail, tl("移すファイル", "Files to move"), tr!("移せないファイルが {} 個あります: {}", "{} files cannot be moved: {}", problems.len(), head.join("; ")))
                .fix(tl(
                    "使用中のファイルは閉じてください。暗号化 (EFS)・ハードリンク・クラウドなどの特殊なファイルは、先に別の場所へ移してください",
                    "close files that are in use; move special files (EFS-encrypted, hard links, cloud placeholders) elsewhere first",
                )),
        );
    }
    list
}

/// --preos (#86): what only an open handle stops moves in PreOS, where nothing
/// runs — those come back as a Warn and the rest as refusals. Also adds the
/// hibernation checks any PreOS reservation needs.
fn preos_busy(problems: Vec<winfs::Problem>, checks: &mut Vec<alloc::Check>) -> Vec<winfs::Problem> {
    use alloc::{Check, Status};
    let (busy, rest): (Vec<_>, Vec<_>) = problems.into_iter().partition(winfs::Problem::in_use);
    if !busy.is_empty() {
        let head: Vec<&str> = busy.iter().take(5).map(|p| p.path.as_str()).collect();
        checks.push(Check::new(
            "busy",
            Status::Warn,
            tl("使用中のファイル", "Files in use"),
            tr!("{} 個は使用中です。PreOS で移します: {}", "{} are in use: PreOS moves them: {}", busy.len(), head.join("; ")),
        ));
    }
    checks.extend(preos_hiber_checks());
    rest
}

/// `partmove split <disk#> <part#> --dir <folder> [--dir …] [--label L] [--letter X | --no-letter]`.
fn cmd_split(args: &[String]) -> Result<(), String> {
    use alloc::{Check, Status};
    let (o, kv) = parse_opts(args)?;
    let pos: Vec<&String> = kv.iter().filter(|(k, _)| k.is_empty()).map(|(_, v)| v).collect();
    let get = |k: &str| kv.iter().find(|(key, _)| key == k).map(|(_, v)| v.as_str());
    if pos.len() != 2 {
        return Err("need <disk#> <part#> --dir <folder> [--dir <folder>]…".into());
    }
    let disk: u32 = pos[0].parse().map_err(|_| "bad disk number")?;
    let pnum: u32 = pos[1].parse().map_err(|_| "bad partition number")?;
    let dirs: Vec<&str> = kv.iter().filter(|(k, _)| k == "--dir").map(|(_, v)| v.as_str()).collect();
    let preos = kv.iter().any(|(k, _)| k == "--preos");
    if json::enabled() && preos {
        return Err("split --preos has no --json output yet".into());
    }
    if json::enabled() && o.apply && !confirm::yes() {
        return Err("--json with --apply requires --yes (the GUI does the confirmation); nothing was written".into());
    }
    if o.journal.exists() {
        return Err(format!("journal {} exists: an earlier operation is unfinished, use `resume`", o.journal.display()));
    }
    check_system_disk(disk, &o)?;
    let d = Disk::open(disk, false)?;
    let l = d.layout()?;
    let p = l.find_num(pnum).ok_or(format!("partition {pnum} not found"))?.clone();
    let vols = win::volumes()?;
    let mut checks = Vec::new();
    let (st, extra) = part_status(&d, &p, &vols);
    checks.extend(extra);
    if st.running_windows {
        if preos {
            // the folders are checked one by one below (#86): the volume layout
            // Windows boots from and the profile roots refuse, a user's own
            // folders may go to the new partition
            checks.push(Check::new(
                "windows",
                Status::Warn,
                tl("実行中の Windows", "Running Windows"),
                tl("実行中の Windows のパーティションです。ファイルは PreOS で移します", "the running Windows' partition: its files move in PreOS"),
            ));
        } else {
            checks.push(
                Check::new("windows", Status::Fail, tl("実行中の Windows", "Running Windows"), tl("実行中の Windows のパーティションは分割できません", "the running Windows' partition cannot be split"))
                    .fix(tl("データ パーティションを指定するか、--preos で次回再起動時に予約してください", "pick a data partition, or use --preos to queue the move for the next restart")),
            );
        }
    }
    let root = ntfs_root(&d, &p, &vols, "fs", &mut checks);
    let letters: Vec<String> = root.as_deref().map(win::volume_letters).unwrap_or_default();
    // a profile or known folder redirected onto this partition strands a login
    // just like the system volume's own would — resolve where Windows keeps
    // them and refuse those paths below, whatever partition they are on
    let (profiles, known) = match (dirs.is_empty(), letters.first()) {
        (false, Some(_)) => win::profile_paths()?,
        _ => (Vec::new(), Vec::new()),
    };
    // --dir takes "D:\Photos" (a letter of this partition) or "Photos" (from its root)
    let mut folders = Vec::new();
    let mut problems = Vec::new();
    let mut refused: Vec<String> = Vec::new();
    for raw in &dirs {
        let rel = match raw.split_once(':') {
            Some((drive, rest)) => {
                if !letters.iter().any(|l| l.eq_ignore_ascii_case(&format!("{drive}:"))) {
                    return Err(format!("{raw} is not on partition #{pnum}"));
                }
                rest.trim_matches('\\').to_string()
            }
            None => raw.trim_matches('\\').to_string(),
        };
        if st.running_windows
            && let Some(why) = splitmerge::c_folder_refusal(&rel)
        {
            refused.push(why);
        }
        // and the machine's real profile/known-folder paths, on any volume:
        // the root itself, anything holding it, AppData, a known folder root
        if let Some(l) = letters.first()
            && let Some(why) = splitmerge::profile_refusal(&format!("{l}\\{rel}"), &profiles, &known)
        {
            refused.push(why);
        }
        if let Some(r) = &root {
            let full = fmove::join(r, &rel);
            if rel.is_empty() || !std::fs::metadata(&full).map(|m| m.is_dir()).unwrap_or(false) {
                return Err(format!("{raw}: not a folder on partition #{pnum}"));
            }
            let (entries, probs) = winfs::scan(&full, &[])?;
            problems.extend(probs);
            folders.push(splitmerge::Folder { rel, tally: fmove::tally(&entries) });
        }
    }
    if preos {
        problems = preos_busy(problems, &mut checks);
    }
    if !refused.is_empty() {
        checks.push(
            Check::new("dirs", Status::Fail, tl("移せないフォルダ", "Folders that cannot move"), refused.join("; "))
                .fix(tl("ドライブ ルート直下のフォルダか、ユーザーの既知のフォルダの中のフォルダを指定してください", "pick a folder at the drive root or inside a user's known folder")),
        );
    }
    let list = problem_check(&problems, &mut checks);
    let (min_len, cluster) = match &root {
        Some(r) => (win::partition_supported_size(disk, pnum).map(|(min, _)| min).unwrap_or(p.length), winfs::space(r)?.1),
        None => (p.length, 4096),
    };
    let letter = if kv.iter().any(|(k, _)| k == "--no-letter") {
        None
    } else if let Some(v) = get("--letter") {
        let c = v.trim_end_matches(':').chars().next().filter(|c| c.is_ascii_alphabetic() && v.trim_end_matches(':').len() == 1).ok_or("bad --letter")?.to_ascii_uppercase();
        if !win::free_letters().contains(&c) {
            return Err(format!("drive letter {c}: is in use"));
        }
        Some(c)
    } else {
        win::free_letters().into_iter().find(|&c| c >= 'D')
    };
    let label = get("--label").map(str::to_string).unwrap_or_else(|| {
        folders.first().map(|f| f.rel.rsplit('\\').next().unwrap_or("").chars().take(32).collect()).unwrap_or_default()
    });
    let new_id = win::new_guid()?;
    let mut plan = splitmerge::plan_split(&l, pnum, &folders, min_len, cluster, new_id, &label, letter);
    plan.checks.splice(0..0, checks);
    if preos {
        splitmerge::as_preos_plan(&mut plan, p.id, p.length, new_id);
    }
    sm_finish(
        disk,
        &d,
        &l,
        plan,
        &list,
        &o,
        &format!(
            "split disk {disk}: folders of #{pnum} to a new partition{}",
            if preos { ", the moves at the next restart (PreOS)" } else { "" }
        ),
    )
}

/// `partmove merge <disk#> <A#> <B#>`: B's files into `A:\_merged_<label>`, B deleted, A extended.
fn cmd_merge(args: &[String]) -> Result<(), String> {
    use alloc::{Check, Status};
    let (o, kv) = parse_opts(args)?;
    let pos: Vec<&String> = kv.iter().filter(|(k, _)| k.is_empty()).map(|(_, v)| v).collect();
    if pos.len() != 3 {
        return Err("need <disk#> <into part#> <merged part#>".into());
    }
    let disk: u32 = pos[0].parse().map_err(|_| "bad disk number")?;
    let a: u32 = pos[1].parse().map_err(|_| "bad partition number")?;
    let b: u32 = pos[2].parse().map_err(|_| "bad partition number")?;
    if json::enabled() && o.apply && !confirm::yes() {
        return Err("--json with --apply requires --yes (the GUI does the confirmation); nothing was written".into());
    }
    if o.journal.exists() {
        return Err(format!("journal {} exists: an earlier operation is unfinished, use `resume`", o.journal.display()));
    }
    check_system_disk(disk, &o)?;
    let d = Disk::open(disk, false)?;
    let l = d.layout()?;
    let pa = l.find_num(a).ok_or(format!("partition {a} not found"))?.clone();
    let pb = l.find_num(b).ok_or(format!("partition {b} not found"))?.clone();
    let vols = win::volumes()?;
    let mut checks = Vec::new();
    // B is deleted: delete's whole protection matrix applies (running Windows, the boot
    // ESP, pagefile, BitLocker, …). A only grows and receives files.
    let (st_b, extra) = part_status(&d, &pb, &vols);
    checks.extend(extra);
    checks.extend(partops::protect_checks(partops::Op::Delete, &pb.ptype, &st_b, false));
    let ra = ntfs_root(&d, &pa, &vols, "fs_a", &mut checks);
    let rb = ntfs_root(&d, &pb, &vols, "fs_b", &mut checks);
    let preos = kv.iter().any(|(k, _)| k == "--preos");
    let (mut used, mut problems) = (fmove::Tally::default(), Vec::new());
    if let Some(r) = &rb {
        let (entries, probs) = winfs::scan(r, splitmerge::ROOT_SKIP)?;
        used = fmove::tally(&entries);
        problems = probs;
    }
    // --preos (#86): what only an open handle stops moves in PreOS, where
    // nothing runs; it scans again there and refuses before the first file
    if preos {
        problems = preos_busy(problems, &mut checks);
        // the image has no BitLocker driver: an encrypted volume reads as
        // ciphertext there — files cannot move and the extend cannot run.
        // Refuse before anything is queued (fail closed on an unreadable
        // first sector)
        let mut bde_fail = Vec::new();
        for p in [&pa, &pb] {
            let mut boot = [0u8; 512];
            match Dev::read_at(&d, p.start, &mut boot).map(|_| bitlocker::is_encrypted(&boot)) {
                Ok(false) => {}
                Ok(true) => bde_fail.push(tr!(
                    "#{} は BitLocker で暗号化されています: PreOS には BitLocker のドライバがありません。先に解除してください",
                    "#{} is encrypted with BitLocker: PreOS has no BitLocker driver; decrypt it first",
                    p.number
                )),
                Err(e) => bde_fail.push(tr!(
                    "#{}: 先頭セクタを読めず BitLocker の有無を確認できませんでした ({e})",
                    "#{}: cannot read the first sector to check for BitLocker ({e})",
                    p.number
                )),
            }
        }
        if !bde_fail.is_empty() {
            checks.push(Check::new("bitlocker", Status::Fail, "BitLocker", bde_fail.join(" / ")));
        }
    }
    let list = problem_check(&problems, &mut checks);
    let (a_free, cluster) = match &ra {
        Some(r) => winfs::space(r)?,
        None => (0, 4096),
    };
    // `_merged_<B's label>`, numbered on when A already has one
    let label = rb.as_deref().and_then(win::volume_info).map(|(lab, _)| lab).unwrap_or_default();
    let base = splitmerge::merged_name(&label, b);
    let folder = match &ra {
        Some(r) => (1..)
            .map(|i| if i == 1 { base.clone() } else { format!("{base}_{i}") })
            .find(|n| !Path::new(&fmove::join(r, n)).exists())
            .unwrap_or(base),
        None => base,
    };
    if ra.is_some() {
        checks.push(Check::new("folder", Status::Ok, tl("移し先", "Destination"), tr!("#{a} の \\{folder}", "\\{folder} on #{a}")));
    }
    let mut plan = splitmerge::plan_merge(&l, a, b, &folder, a_free, used, cluster);
    plan.checks.splice(0..0, checks);
    if preos {
        return merge_preos(disk, &d, &l, &pa, &pb, &folder, plan, &o);
    }
    sm_finish(disk, &d, &l, plan, &list, &o, &format!("merge disk {disk}: #{b} into #{a} (\\{folder})"))
}

/// `merge --preos` (#86): the same plan queued as Files, Delete, Extend for
/// the next restart's PreOS. A stays bootable throughout (files land on it,
/// it only grows), so no boot pin.
#[allow(clippy::too_many_arguments)]
fn merge_preos(disk: u32, d: &Disk, l: &engine::Layout, pa: &engine::Part, pb: &engine::Part, folder: &str, plan: splitmerge::Plan, o: &Opts) -> Result<(), String> {
    if json::enabled() {
        return Err("merge --preos has no --json output yet".into());
    }
    let new_len = plan
        .steps
        .iter()
        .find_map(|s| match s {
            splitmerge::Step::Resize { part, new_len } if *part == pa.id => Some(*new_len),
            _ => None,
        })
        .ok_or("merge plan has no extend")?;
    let steps = vec![
        alloc::Step::Files { num: pa.number, from: pb.id, src: String::new(), to: pa.id, dst: folder.to_string() },
        alloc::Step::Delete { num: pb.number, part: pb.id, start: pb.start, len: pb.length },
        alloc::Step::Extend { num: pa.number, part: pa.id, from_len: pa.length, new_len },
    ];
    let line = format!("plan: disk {disk}: #{} into #{} (\\{folder}) at the next restart (PreOS)", pb.number, pa.number);
    println!("{line}");
    for (i, s) in steps.iter().enumerate() {
        println!("  {}. {}", i + 1, step_desc(s, true));
    }
    println!("  {} files, {}", plan.total.files, mib(plan.total.bytes));
    print_checks(&plan.checks);
    let id = d.identity();
    print!("{}", id.render("target"));
    if let Some(e) = first_fail(&plan.checks) {
        return Err(e);
    }
    if !o.apply {
        dry_run();
        return Ok(());
    }
    confirm::gate("partmove", &[("target", &id)], &[line])?;
    let q = preos::Journal::initial(disk, l.disk_guid, win::new_guid()?, steps);
    preos_reserve_plan(&q, l, None)
}

fn sm_num(l: &engine::Layout) -> impl Fn(&guid::Guid) -> Option<u32> + '_ {
    move |g| l.find_id(g).map(|p| p.number)
}

fn sm_desc(s: &splitmerge::Step, l: &engine::Layout) -> String {
    use splitmerge::Step;
    let n = |g: &guid::Guid| l.find_id(g).map(|p| format!("#{}", p.number)).unwrap_or_else(|| "(new)".into());
    match s {
        Step::Resize { part, new_len } => tr!("{} を {} にする", "resize {} to {}", n(part), mib(*new_len)),
        Step::Create { start, len, label, letter, .. } => tr!(
            "新しい NTFS パーティション {} ({} 位置 {}) を作り、{} にする",
            "create a new NTFS partition {} ({} at {}), {}",
            if label.is_empty() { "-".to_string() } else { label.clone() },
            mib(*len),
            mib(*start),
            letter.map(|c| format!("{c}:")).unwrap_or_else(|| tl("ドライブ文字なし", "no drive letter").into())
        ),
        Step::Move { from, src, to, dst } => {
            tr!("{}:\\{} のファイルを {}:\\{} へ移す", "move the files of {}:\\{} to {}:\\{}", n(from), src, n(to), dst)
        }
        Step::Delete { part } => tr!("{} を削除する", "delete {}", n(part)),
        Step::Reserve { files, .. } => tr!(
            "{} 個のフォルダの移動を次回再起動時 (PreOS) に予約する",
            "queue the move of {} folders for the next restart (PreOS)",
            files.len()
        ),
    }
}

/// Plan output, the dry-run stop, the gate, then the run.
fn sm_finish(disk: u32, d: &Disk, l: &engine::Layout, plan: splitmerge::Plan, problems: &[(String, String)], o: &Opts, plan_line: &str) -> Result<(), String> {
    let id = d.identity();
    if json::enabled() {
        json::emit(&json::sm_plan(disk, &plan, &sm_num(l), problems, &id, o.apply, None));
    } else {
        println!("{plan_line}");
        for (i, s) in plan.steps.iter().enumerate() {
            println!("  {}. {}", i + 1, sm_desc(s, l));
        }
        println!("  {} files, {}", plan.total.files, mib(plan.total.bytes));
        print_checks(&plan.checks);
        print!("{}", id.render("target"));
    }
    if let Some(e) = first_fail(&plan.checks) {
        return Err(e);
    }
    if !o.apply {
        dry_run();
        return Ok(());
    }
    confirm::gate("partmove", &[("target", &id)], &[plan_line.to_string()])?;
    // a split --preos plan ends in a reserve step: an existing queue, a
    // hibernated Windows or no safe queue site must refuse before the
    // shrink/create below change the disk — the reserve step itself would
    // only find out after (allocate --preos does the same early pass, #86)
    if let Some(splitmerge::Step::Reserve { from, to, files, .. }) = plan.steps.last() {
        let n = sm_num(l);
        let steps: Vec<alloc::Step> = files
            .iter()
            .map(|(src, dst)| alloc::Step::Files { num: n(from).unwrap_or(0), from: *from, src: src.clone(), to: *to, dst: dst.clone() })
            .collect();
        let q = preos::Journal::initial(disk, l.disk_guid, win::new_guid()?, steps);
        preos_reserve_checks(&q, l, false)?;
    }
    let j = splitmerge::SmJournal { kind: plan.kind, disk, disk_guid: plan.disk_guid, steps: plan.steps, done: 0 };
    // the journal exists before the first step, so a crash anywhere is resumable
    write_journal(&o.journal, &j.to_text())?;
    run_sm(j, o)
}

fn run_sm(j: splitmerge::SmJournal, o: &Opts) -> Result<(), String> {
    let total = j.steps.len() as u64;
    let mut ops = SmHostOps { disk: j.disk, fs: winfs::WinFs::new()? };
    let t0 = std::time::Instant::now();
    let cur = std::cell::Cell::new(0u64);
    let last = std::cell::Cell::new(std::time::Instant::now());
    let mut on_step = |n: u32, s: &splitmerge::Step| {
        cur.set(n as u64);
        if json::enabled() {
            json::emit(&json::sm_step(n as u64, total, s, false));
        } else {
            eprintln!("step {n}/{total}: {:?}", s);
        }
        runlog::note(&[format!("step {n}/{total}: {s:?}")]);
    };
    let mut on_progress = |done: fmove::Tally, all: fmove::Tally| {
        if done != all && last.get().elapsed().as_millis() < 250 {
            return;
        }
        last.set(std::time::Instant::now());
        let rate = (done.bytes as f64 / t0.elapsed().as_secs_f64().max(0.001)) as u64;
        if json::enabled() {
            json::emit(&json::sm_progress(cur.get(), done.files, all.files, done.bytes, all.bytes, rate));
        } else {
            eprint!("\r{}/{} files  {} / {}   ", done.files, all.files, mib(done.bytes), mib(all.bytes));
        }
    };
    let r = splitmerge::run(&mut FileSmJournal(&o.journal), &mut ops, j, splitmerge::Crash { step: o.crash_after }, &mut on_step, &mut on_progress);
    if !json::enabled() {
        eprintln!();
    }
    r?;
    if json::enabled() {
        json::emit(&json::alloc_done(t0.elapsed().as_secs()));
    } else {
        println!("done in {}s", t0.elapsed().as_secs());
    }
    Ok(())
}

/// `resume` on a split/merge journal: show what is left, gate, run.
fn resume_sm(j: splitmerge::SmJournal, o: &Opts) -> Result<(), String> {
    check_system_disk(j.disk, o)?;
    let d = Disk::open(j.disk, false)?;
    let l = d.layout()?;
    splitmerge::validate(&j, &l)?;
    let id = d.identity();
    let plan = splitmerge::Plan { kind: j.kind, disk_guid: j.disk_guid, steps: j.steps.clone(), checks: Vec::new(), total: fmove::Tally::default() };
    let line = format!("resume {} on disk {}: step {}/{}", j.kind.name(), j.disk, j.done + 1, j.steps.len());
    if json::enabled() {
        json::emit(&json::sm_plan(j.disk, &plan, &sm_num(&l), &[], &id, o.apply, Some(j.done)));
    } else {
        println!("{line}");
        for (i, s) in j.steps.iter().enumerate() {
            println!("  {}. {}{}", i + 1, sm_desc(s, &l), if i < j.done { " (done)" } else { "" });
        }
        print!("{}", id.render("target"));
    }
    if !o.apply {
        dry_run();
        return Ok(());
    }
    confirm::gate("partmove", &[("target", &id)], &[line])?;
    drop(d);
    run_sm(j, o)
}

// ---- recluster (#84) ----
// The pure plan, the journal and the step runner are src/recluster.rs. What is
// here: argument parsing, the host facts (NTFS boot-sector cluster size,
// volumes, free space, the file scan), the plan output, the gate, and the
// Windows side of each step (FormatEx at the new cluster size).

struct FileRcJournal<'a>(&'a Path);

impl recluster::Store for FileRcJournal<'_> {
    fn save(&mut self, j: &recluster::Journal) -> Result<(), String> {
        write_journal(self.0, &j.to_text())
    }
    fn remove(&mut self) -> Result<(), String> {
        std::fs::remove_file(self.0).map_err(|e| format!("remove journal: {e}"))
    }
}

struct RcHostOps {
    disk: u32,
    fs: winfs::WinFs,
    removable: bool,
}

impl recluster::Ops for RcHostOps {
    fn layout(&self) -> Result<engine::Layout, String> {
        Disk::open(self.disk, false)?.layout()
    }
    fn root(&self, part: &guid::Guid) -> Result<String, String> {
        let l = self.layout()?;
        let p = l.find_id(part).ok_or("partition gone")?;
        let vols = win::volumes()?;
        let v = win::find_volume(&vols, self.disk, p.start).ok_or(format!("partition #{} has no volume", p.number))?;
        Ok(v.dev.trim_end_matches('\\').to_string())
    }
    fn fs(&mut self) -> &mut dyn fmove::Fs {
        &mut self.fs
    }
    fn is_raw(&self, part: &guid::Guid) -> bool {
        self.root(part).is_ok_and(|root| winfs::is_raw(&root))
    }
    fn cluster_of(&self, part: &guid::Guid) -> Result<u64, String> {
        let l = self.layout()?;
        let p = l.find_id(part).ok_or("partition gone")?;
        let d = Disk::open(self.disk, false)?;
        let mut b = [0u8; 512];
        Dev::read_at(&d, p.start, &mut b)?;
        NtfsGeom::parse(&b).map(|g| g.cluster_size).ok_or_else(|| "not an NTFS boot sector".into())
    }
    fn format(&mut self, part: &guid::Guid, cluster: u64, label: &str) -> Result<(), String> {
        let root = self.root(part)?;
        fmt::format(&fmt_root(&root), "NTFS", (!label.is_empty()).then_some(label), true, self.removable, cluster as u32, fmt_progress())?;
        if !json::enabled() {
            eprintln!();
        }
        runlog::note(&[format!("formatted NTFS at {cluster} bytes/cluster")]);
        Ok(())
    }
}

fn rc_desc(s: &recluster::Step, l: &engine::Layout) -> String {
    use recluster::Step;
    let n = |g: &guid::Guid| l.find_id(g).map(|p| format!("#{}", p.number)).unwrap_or_else(|| "(gone)".into());
    match s {
        Step::Stage { part } => tr!("{} の全ファイルを退避フォルダへ移す", "move every file on {} to the stage folder", n(part)),
        Step::Format { part, cluster, label } => tr!(
            "{} を NTFS {} バイト/クラスタで再フォーマットする (ラベル {})",
            "reformat {} as NTFS at {} bytes/cluster (label {})",
            n(part),
            cluster,
            if label.is_empty() { "-".to_string() } else { label.clone() }
        ),
        Step::Restore { part } => tr!("退避フォルダの中身を {} へ戻す", "move the stage folder's contents back to {}", n(part)),
    }
}

/// `partmove recluster <disk#> <part#> --cluster <bytes> --stage <X:\dir>`:
/// change an NTFS volume's cluster size by staging its files on another
/// volume, reformatting, and moving them back.
fn cmd_recluster(args: &[String]) -> Result<(), String> {
    let (o, kv) = parse_opts(args)?;
    let pos: Vec<&String> = kv.iter().filter(|(k, _)| k.is_empty()).map(|(_, v)| v).collect();
    let get = |k: &str| kv.iter().find(|(key, _)| key == k).map(|(_, v)| v.as_str());
    if pos.len() != 2 {
        return Err("need <disk#> <part#> --cluster <bytes> --stage <X:\\dir>".into());
    }
    let disk: u32 = pos[0].parse().map_err(|_| "bad disk number")?;
    let pnum: u32 = pos[1].parse().map_err(|_| "bad partition number")?;
    let new_cluster: u64 = match get("--cluster") {
        Some(v) => v.parse().map_err(|_| "bad --cluster (bytes, e.g. 4096 or 65536)")?,
        None => return Err("need --cluster <bytes>".into()),
    };
    let stage = match get("--stage") {
        Some(v) => v.trim_end_matches('\\').to_string(),
        None => return Err("need --stage <X:\\dir>".into()),
    };
    // --stage names a folder on a different volume: a drive-letter path or a
    // \\?\Volume{guid}\ path, never a volume root (it is removed when done)
    let stage_root = stage_volume_root(&stage).ok_or("bad --stage: give an absolute path like X:\\dir")?;
    if stage_root == stage {
        return Err("bad --stage: name a folder, not the volume root".into());
    }
    if json::enabled() && o.apply && !confirm::yes() {
        return Err("--json with --apply requires --yes (the GUI does the confirmation); nothing was written".into());
    }
    if o.journal.exists() {
        return Err(format!("journal {} exists: an earlier operation is unfinished, use `resume`", o.journal.display()));
    }
    check_system_disk(disk, &o)?;
    let d = Disk::open(disk, false)?;
    let l = d.layout()?;
    let p = l.find_num(pnum).ok_or(format!("partition {pnum} not found"))?.clone();
    let vols = win::volumes()?;
    let mut checks = Vec::new();
    let (st, extra) = part_status(&d, &p, &vols);
    checks.extend(extra);
    checks.extend(partops::protect_checks(partops::Op::Recluster, &p.ptype, &st, o.force_system));
    // the fs check itself is the plan's (it carries the "fsconvert first"
    // remedy); here we only need the volume's root for paths
    let root = win::find_volume(&vols, disk, p.start).map(|v| v.dev.trim_end_matches('\\').to_string());
    let p_letters: Vec<String> = root.as_deref().map(win::volume_letters).unwrap_or_default();
    // the journal must survive the format: refuse it on the partition's own
    // letters or inside the stage folder
    let jpath = o.journal.to_string_lossy().to_ascii_lowercase();
    if p_letters.iter().any(|l| jpath.starts_with(&l.to_ascii_lowercase())) || jpath.starts_with(&stage.to_ascii_lowercase()) {
        return Err("the journal file must not be on the partition or inside --stage".into());
    }
    // current cluster size from the NTFS boot sector (None: unreadable/RAW)
    let cur_cluster = root.as_ref().and_then(|_| {
        let mut b = [0u8; 512];
        Dev::read_at(&d, p.start, &mut b).ok().and_then(|_| NtfsGeom::parse(&b)).map(|g| g.cluster_size)
    });
    // which volume holds --stage: its own drive letter, a \\?\Volume{guid}
    // root, or P itself (when P holds the letter the stage path names)
    let stage_same: Option<bool> = if stage_root.starts_with("\\\\?\\") {
        root.as_deref().map(|r| stage_root.trim_end_matches('\\').eq_ignore_ascii_case(r))
    } else {
        Some(p_letters.iter().any(|l| l.eq_ignore_ascii_case(stage_root.trim_end_matches('\\'))))
    };
    // the stage volume's fs and free space, through the volume the root names
    let stage_dev = stage_dev(&vols, &stage_root, disk);
    let stage_fs = stage_dev.as_deref().and_then(|dev| win::volume_info(dev).map(|(_, fs)| fs));
    let (stage_free, stage_cluster) = match stage_dev.as_deref().and_then(win::volume_space) {
        Some((_, free)) => (Some(free), winfs::space(&stage_root).map(|(_, c)| c).unwrap_or(4096)),
        None => (None, 4096),
    };
    let fs = root.as_deref().and_then(|r| win::volume_info(r).map(|(_, f)| f));
    let (mut used, mut problems) = (fmove::Tally::default(), Vec::new());
    if let Some(r) = &root
        && fs.as_deref() == Some("NTFS")
    {
        let (entries, probs) = winfs::scan(r, splitmerge::ROOT_SKIP)?;
        used = fmove::tally(&entries);
        problems = probs;
    }
    let plist: Vec<(String, String)> = problems.iter().map(|p| (p.path.clone(), p.why.clone())).collect();
    let label = root.as_deref().and_then(win::volume_info).map(|(lab, _)| lab).unwrap_or_default();
    let host = recluster::Host { fs,
        cur_cluster,
        stage_same,
        stage_fs,
        stage_free,
        stage_cluster,
        used,
        problems: problems.len(),
    };
    let mut plan = recluster::plan(&l, pnum, &host, new_cluster, &stage, &label);
    plan.checks.splice(0..0, checks);
    rc_finish(disk, &d, &l, plan, pnum, new_cluster, cur_cluster, &stage, &plist, &o)
}

/// The volume root a `--stage` path lives on: `X:\` for a letter path, the
/// `\\?\Volume{guid}` prefix for a device path. None when it is not absolute.
fn stage_volume_root(stage: &str) -> Option<String> {
    let s = stage.trim_end_matches('\\');
    let (root, folder) = if let Some(drive) = s.as_bytes().first().filter(|b| b.is_ascii_alphabetic())
        && let Some(folder) = s[1..].strip_prefix(":\\")
    {
        (format!("{}:\\", drive.to_ascii_uppercase() as char), folder)
    } else {
        const PREFIX: &str = r"\\?\Volume{";
        if !s.get(..PREFIX.len())?.eq_ignore_ascii_case(PREFIX) {
            return None;
        }
        let (id, folder) = s[PREFIX.len()..].split_once("}\\")?;
        let guid = guid::Guid::parse(id)?;
        (format!("{PREFIX}{guid}}}"), folder)
    };
    if folder.split('\\').any(|p| matches!(p, "" | "." | "..") || p.contains(['/', ':'])) {
        return None;
    }
    Some(root)
}

#[cfg(test)]
mod stage_volume_root_tests {
    use super::stage_volume_root;

    #[test]
    fn parses_only_absolute_drive_and_volume_guid_stage_paths() {
        let cases = [
            (r"D:\stage", Some("D:\\")),
            (r"d:\stage\nested\\", Some("D:\\")),
            ("D:\\", None),
            (r"D:\日本語", Some("D:\\")),
            (r"D:\a\..", None),
            (r"あ:\abc", None),
            (r"D:relative", None),
            (r"\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}\stage", Some(r"\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}")),
            (r"\\?\volume{01234567-89AB-CDEF-0123-456789ABCDEF}\stage\nested", Some(r"\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}")),
            (r"\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}", None),
            (r"\\?\VOLUME{01234567-89ab-cdef-0123-456789abcdef}\", None),
            (r"\\?\Volume{}\stage", None),
            (r"\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}suffix", None),
            (r"\\?\Volume{日本語}\stage", None),
            (r"\\?\Volumë{日本語}\stage", None),
            (r"relative\stage", None),
        ];
        for (input, expected) in cases {
            assert_eq!(stage_volume_root(input).as_deref(), expected, "{input}");
        }
    }
}

/// The volume device the stage root names: by letter for `X:\`, by device path
/// for `\\?\Volume{...}` — never a volume on `disk` other than the target's
/// (stage_same already separates them; a letter on another disk is fine).
fn stage_dev(vols: &[win::Volume], stage_root: &str, _disk: u32) -> Option<String> {
    if stage_root.starts_with("\\\\?\\") {
        return vols.iter().map(|v| v.dev.trim_end_matches('\\').to_string()).find(|d| d.eq_ignore_ascii_case(stage_root.trim_end_matches('\\')));
    }
    let letter = stage_root.trim_end_matches('\\').to_ascii_uppercase();
    vols.iter().find(|v| win::volume_letters(&v.dev).iter().any(|l| l.eq_ignore_ascii_case(&letter))).map(|v| v.dev.trim_end_matches('\\').to_string())
}

/// Plan output, the dry-run stop, the gate, then the run.
#[allow(clippy::too_many_arguments)]
fn rc_finish(
    disk: u32,
    d: &Disk,
    l: &engine::Layout,
    plan: recluster::Plan,
    pnum: u32,
    new_cluster: u64,
    cur_cluster: Option<u64>,
    stage: &str,
    problems: &[(String, String)],
    o: &Opts,
) -> Result<(), String> {
    let id = d.identity();
    let num = |g: &guid::Guid| l.find_id(g).map(|p| p.number);
    let line = format!("recluster disk {disk}: partition #{pnum} to {new_cluster} bytes/cluster via {stage}");
    if json::enabled() {
        json::emit(&json::rc_plan(disk, pnum, &plan, &num, stage, cur_cluster, new_cluster, problems, &id, o.apply, None));
    } else {
        println!("{line}");
        for (i, s) in plan.steps.iter().enumerate() {
            println!("  {}. {}", i + 1, rc_desc(s, l));
        }
        println!("  {} files, {}", plan.total.files, mib(plan.total.bytes));
        print_checks(&plan.checks);
        print!("{}", id.render("target"));
    }
    if let Some(e) = first_fail(&plan.checks) {
        return Err(e);
    }
    if !o.apply {
        dry_run();
        return Ok(());
    }
    confirm::gate(
        "partmove",
        &[("target", &id)],
        std::slice::from_ref(&format!("{line} — reformats #{pnum}; the files live in {stage} until they are moved back")),
    )?;
    let j = recluster::Journal {
        disk,
        disk_guid: plan.disk_guid,
        stage: stage.to_string(),
        stage_id: win::new_guid()?,
        proof: partmove::stage::Proof::default(),
        moved: fmove::Tally::default(),
        steps: plan.steps,
        done: 0,
    };
    write_journal(&o.journal, &j.to_text())?;
    run_rc(j, o)
}

fn run_rc(j: recluster::Journal, o: &Opts) -> Result<(), String> {
    let total = j.steps.len() as u64;
    let removable = Disk::open(j.disk, false).map(|d| d.identity().removable).unwrap_or(false);
    let mut ops = RcHostOps { disk: j.disk, fs: winfs::WinFs::new()?, removable };
    let t0 = std::time::Instant::now();
    let cur = std::cell::Cell::new(0u64);
    let last = std::cell::Cell::new(std::time::Instant::now());
    let mut on_step = |n: u32, s: &recluster::Step| {
        cur.set(n as u64);
        if json::enabled() {
            json::emit(&json::rc_step(n as u64, total, s, false));
        } else {
            eprintln!("step {n}/{total}: {:?}", s);
        }
        runlog::note(&[format!("step {n}/{total}: {s:?}")]);
    };
    let mut on_progress = |done: fmove::Tally, all: fmove::Tally| {
        if done != all && last.get().elapsed().as_millis() < 250 {
            return;
        }
        last.set(std::time::Instant::now());
        let rate = (done.bytes as f64 / t0.elapsed().as_secs_f64().max(0.001)) as u64;
        if json::enabled() {
            json::emit(&json::sm_progress(cur.get(), done.files, all.files, done.bytes, all.bytes, rate));
        } else {
            eprint!("\r{}/{} files  {} / {}   ", done.files, all.files, mib(done.bytes), mib(all.bytes));
        }
    };
    let r = recluster::run(&mut FileRcJournal(&o.journal), &mut ops, j, recluster::Crash { step: o.crash_after }, &mut on_step, &mut on_progress);
    if !json::enabled() {
        eprintln!();
    }
    r?;
    if json::enabled() {
        json::emit(&json::alloc_done(t0.elapsed().as_secs()));
    } else {
        println!("done in {}s", t0.elapsed().as_secs());
    }
    Ok(())
}

/// `resume` on a recluster journal: show what is left, gate, run.
fn resume_rc(j: recluster::Journal, o: &Opts) -> Result<(), String> {
    check_system_disk(j.disk, o)?;
    let d = Disk::open(j.disk, false)?;
    let l = d.layout()?;
    recluster::validate(&j, &l)?;
    let id = d.identity();
    let num = |g: &guid::Guid| l.find_id(g).map(|p| p.number);
    let line = format!("resume recluster on disk {}: step {}/{}", j.disk, j.done + 1, j.steps.len());
    if json::enabled() {
        let pnum = j.steps.first().map(|s| match s {
            recluster::Step::Stage { part } | recluster::Step::Format { part, .. } | recluster::Step::Restore { part } => num(part).unwrap_or(0),
        });
        let cluster = j.steps.iter().find_map(|s| if let recluster::Step::Format { cluster, .. } = s { Some(*cluster) } else { None }).unwrap_or(0);
        let plan = recluster::Plan { disk_guid: j.disk_guid, steps: j.steps.clone(), checks: Vec::new(), total: j.moved };
        json::emit(&json::rc_plan(j.disk, pnum.unwrap_or(0), &plan, &num, &j.stage, None, cluster, &[], &id, o.apply, Some(j.done)));
    } else {
        println!("{line}");
        for (i, s) in j.steps.iter().enumerate() {
            println!("  {}. {}{}", i + 1, rc_desc(s, &l), if i < j.done { " (done)" } else { "" });
        }
        print!("{}", id.render("target"));
    }
    if !o.apply {
        dry_run();
        return Ok(());
    }
    confirm::gate("partmove", &[("target", &id)], &[line])?;
    drop(d);
    run_rc(j, o)
}

fn check_system_disk(disk: u32, o: &Opts) -> Result<(), String> {
    // fail closed: when we cannot tell which disk the OS is on, do not guess
    if win::system_disk()? == disk && !o.allow_system_disk {
        return Err(format!("disk {disk} holds the running Windows; refusing without --allow-system-disk"));
    }
    Ok(())
}

// ---- the small write commands (letter / label / set-type / set-attr) ----

/// The letters of `ls` that must not be unmounted: the running Windows' own
/// drive letter and every letter a pagefile sits on (a live pagefile keeps its
/// volume open; unmounting the system letter strands the boot).
fn protected_letters(ls: &[String]) -> Result<Vec<String>, String> {
    if ls.is_empty() {
        return Ok(Vec::new());
    }
    let (active, configured) = win::pagefile_state()?;
    let pf: Vec<String> = active.iter().chain(&configured).filter_map(|e| pagefile::letter(e)).collect();
    Ok(attr::letters_protected(ls, &win::system_drive()?, &pf))
}

const LETTER_PROTECTED: &str =
    "a drive letter of the running Windows or of a drive that holds a pagefile cannot be removed";

/// What `attr_head` hands back: options, key/value+positional args, disk, partition.
type AttrHead = (Opts, Vec<(String, String)>, u32, u32);

/// The common head of the small write commands: `pos_count` positional args
/// (disk and partition are the first two), the --json/--apply/--yes rule, the
/// live-journal refusal and the system-disk guard.
fn attr_head(args: &[String], pos_count: usize, usage: &str) -> Result<AttrHead, String> {
    let (o, kv) = parse_opts(args)?;
    let pos: Vec<&String> = kv.iter().filter(|(k, _)| k.is_empty()).map(|(_, v)| v).collect();
    if pos.len() != pos_count {
        return Err(usage.into());
    }
    let disk: u32 = pos[0].parse().map_err(|_| "bad disk number")?;
    let pnum: u32 = pos[1].parse().map_err(|_| "bad partition number")?;
    if json::enabled() && o.apply && !confirm::yes() {
        return Err("--json with --apply requires --yes (the GUI does the confirmation); nothing was written".into());
    }
    if o.journal.exists() {
        return Err(format!("journal {} exists: an earlier move is unfinished, use `resume`", o.journal.display()));
    }
    check_system_disk(disk, &o)?;
    Ok((o, kv, disk, pnum))
}

/// The common tail: the plan is already out. A no-change request ends with
/// `done` right away (no gate, no write), a dry run with `dry_run`, and --apply
/// passes the confirmation gate before `f` performs the write.
fn attr_tail(
    o: &Opts,
    op: &str,
    id: &confirm::DiskIdentity,
    plan: &str,
    changed: bool,
    f: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let t0 = std::time::Instant::now();
    if !changed {
        if json::enabled() {
            json::emit(&json::attr_done(op, 0));
        } else {
            println!("nothing to change");
        }
        return Ok(());
    }
    if !o.apply {
        if json::enabled() {
            json::emit(&json::dry_run());
        } else {
            println!("dry run: nothing written (add --apply)");
        }
        return Ok(());
    }
    confirm::gate("partmove", &[("target", id)], &[plan.to_string()])?;
    f()?;
    if json::enabled() {
        json::emit(&json::attr_done(op, t0.elapsed().as_secs()));
    } else {
        println!("done");
    }
    Ok(())
}

/// `letter`: give a partition's volume a drive letter, or take its letters
/// away. --set makes the letter the volume's only mount point (mounted first,
/// the others dropped after — the volume is never letterless mid-op); --remove
/// drops every letter of the volume. The running Windows' drive letter and
/// pagefile drives cannot be removed.
fn cmd_letter(args: &[String]) -> Result<(), String> {
    let (o, kv, disk, pnum) = attr_head(args, 2, "need <disk#> <partition#> (--set <X> | --remove)")?;
    let set = kv.iter().find(|(k, _)| k == "--set").map(|(_, v)| v.as_str());
    let want = match (set, o.remove) {
        (Some(v), false) => Some(pagefile::parse_letter(v).ok_or_else(|| format!("bad drive letter {v:?}"))?),
        (None, true) => None,
        _ => return Err("give exactly one of --set <X> / --remove".into()),
    };
    let d = Disk::open(disk, false)?;
    let l = d.layout()?;
    let p = l.find_num(pnum).ok_or(format!("partition {pnum} not found"))?;
    let vols = win::volumes()?;
    let v = win::find_volume(&vols, disk, p.start)
        .ok_or("partition has no Windows volume: there is nothing to give a letter to")?;
    let letters = win::volume_letters(&v.dev);
    let cur = if letters.is_empty() { "(no letter)".to_string() } else { letters.join(" ") };
    let id = d.identity();

    if let Some(x) = &want {
        let changed = !(letters.len() == 1 && letters[0].eq_ignore_ascii_case(x));
        if changed {
            // the letter must be free or already this volume's: reassigning a letter
            // that belongs to another volume would steal its mount
            if let Some((l, owner)) = vols
                .iter()
                .filter(|w| w.dev != v.dev)
                .flat_map(|w| win::volume_letters(&w.dev).into_iter().map(move |l| (l, w.dev.clone())))
                .find(|(l, _)| l.eq_ignore_ascii_case(x))
            {
                return Err(format!("{l} is already mounted on {owner}"));
            }
        }
        // --set also drops the volume's other letters: they get the same
        // keep-out as --remove (system letter, pagefile drives)
        let drop = letters.iter().filter(|l| !l.eq_ignore_ascii_case(x)).cloned().collect::<Vec<_>>();
        let blocked = protected_letters(&drop)?;
        if !blocked.is_empty() {
            return Err(format!("--set {x} cannot remove {}: {LETTER_PROTECTED}", blocked.join(", ")));
        }
        let plan = format!("letter: disk {disk} partition #{pnum} {cur} -> {x}");
        if json::enabled() {
            json::emit(&json::attr_plan("letter", disk, pnum, &p.id, &id, o.apply, changed, |f| {
                f.str("action", "set")
                    .str("letter", x)
                    .arr("letters_before", letters.iter().map(|l| json::Val::Str(l.clone())).collect())
                    .str("volume", &format!("{}\\", v.dev));
            }));
        } else {
            println!("{plan}");
            print!("{}", id.render("target"));
        }
        let dev = v.dev.clone();
        let x = x.clone();
        attr_tail(&o, "letter", &id, &plan, changed, move || {
            // a volume takes one drive letter only (a second is refused with
            // ERROR_DIR_NOT_EMPTY): take the old ones off first, and put the first one
            // back if the new letter will not mount
            for old in &drop {
                win::unmount_letter(old)?;
            }
            if let Err(e) = win::mount_volume(&dev, &x) {
                return Err(match drop.first() {
                    Some(old) => match win::mount_volume(&dev, old) {
                        Ok(()) => format!("{e} (the volume is back on {old})"),
                        Err(e2) => format!("{e}; putting it back on {old} failed too: {e2}"),
                    },
                    None => e,
                });
            }
            let now = win::volume_letters(&dev);
            if now != [x.clone()] {
                return Err(format!("the mount point did not stick (letters now: {})", now.join(" ")));
            }
            Ok(())
        })
    } else {
        // --remove drops every letter of the volume; the ones that must stay
        // (the running Windows' letter, pagefile drives) refuse the whole op
        let changed = !letters.is_empty();
        let blocked = protected_letters(&letters)?;
        if !blocked.is_empty() {
            return Err(format!("cannot remove {}: {LETTER_PROTECTED}", blocked.join(", ")));
        }
        let plan = format!("letter: disk {disk} partition #{pnum} remove {cur}");
        if json::enabled() {
            json::emit(&json::attr_plan("letter", disk, pnum, &p.id, &id, o.apply, changed, |f| {
                f.str("action", "remove")
                    .arr("letters_before", letters.iter().map(|l| json::Val::Str(l.clone())).collect())
                    .str("volume", &format!("{}\\", v.dev));
            }));
        } else {
            println!("{plan}");
            print!("{}", id.render("target"));
        }
        let dev = v.dev.clone();
        attr_tail(&o, "letter", &id, &plan, changed, move || {
            for l in &letters {
                win::unmount_letter(l)?;
            }
            let now = win::volume_letters(&dev);
            if !now.is_empty() {
                return Err(format!("letters remain: {}", now.join(" ")));
            }
            Ok(())
        })
    }
}

/// `label`: rename a volume's filesystem label (SetVolumeLabelW). The rules are
/// the filesystem's: NTFS takes 32 characters, FAT 11 without the DOS-reserved
/// set. An empty label clears it.
fn cmd_label(args: &[String]) -> Result<(), String> {
    let (o, kv, disk, pnum) = attr_head(args, 3, "need <disk#> <partition#> <label>")?;
    let pos: Vec<&String> = kv.iter().filter(|(k, _)| k.is_empty()).map(|(_, v)| v).collect();
    let label = pos[2].clone();
    let d = Disk::open(disk, false)?;
    let l = d.layout()?;
    let p = l.find_num(pnum).ok_or(format!("partition {pnum} not found"))?;
    let vols = win::volumes()?;
    let v = win::find_volume(&vols, disk, p.start).ok_or("partition has no Windows volume: there is nothing to label")?;
    let (old, fs) = win::volume_info(&v.dev).ok_or("the volume has no readable filesystem: cannot label it")?;
    attr::check_label(&fs, &label)?;
    // FAT/FAT32 store labels upper-cased (exFAT and NTFS keep the case): compare with
    // what the volume will actually hold
    let stored = if fs.eq_ignore_ascii_case("FAT") || fs.eq_ignore_ascii_case("FAT32") {
        label.to_ascii_uppercase()
    } else {
        label.clone()
    };
    let changed = stored != old;
    let plan = format!("label: disk {disk} partition #{pnum} ({fs}) \"{old}\" -> \"{label}\"");
    let id = d.identity();
    if json::enabled() {
        json::emit(&json::attr_plan("label", disk, pnum, &p.id, &id, o.apply, changed, |f| {
            f.str("old_label", &old).str("label", &label).str("fs", &fs).str("volume", &format!("{}\\", v.dev));
        }));
    } else {
        println!("{plan}");
        print!("{}", id.render("target"));
    }
    let dev = v.dev.clone();
    attr_tail(&o, "label", &id, &plan, changed, move || {
        win::set_volume_label(&dev, &label)?;
        let now = win::volume_info(&dev).map(|(l, _)| l).unwrap_or_default();
        if now != stored {
            return Err(format!("the label reads back as {now:?}"));
        }
        Ok(())
    })
}

/// The shared guard of `set-type` / `set-attr` on a partition: the running
/// Windows' own partition and a mid-move MOVING type are refused, boot
/// machinery (ESP/MSR) and a recovery partition on the system disk need
/// --force-system.
fn check_attr_guard(disk: u32, pnum: u32, start: u64, cur: guid::Guid, o: &Opts, what: &str) -> Result<(), String> {
    if cur == guid::MOVING {
        return Err(format!("partition #{pnum} is marked MOVING: an earlier move is unfinished, use `resume`"));
    }
    let sys_part = win::system_partition() == Some((disk, start));
    let sys_recovery = win::system_disk().ok() == Some(disk) && cur == guid::RECOVERY;
    match attr::guard(cur, sys_part, sys_recovery) {
        attr::Guard::Refuse => Err(format!("partition #{pnum} holds the running Windows: its {what} is never changed")),
        attr::Guard::Force if !o.force_system => Err(format!(
            "partition #{pnum} is {}: changing the {what} of boot machinery or the system's recovery partition needs --force-system",
            cur.type_name()
        )),
        _ => Ok(()),
    }
}

/// `set-type`: rewrite a partition's type — the GPT type GUID on a GPT disk
/// (the same path `move` retags through, with the same read-back check), or
/// the MBR type byte on an MBR disk (one patched sector, read-back verified).
fn cmd_set_type(args: &[String]) -> Result<(), String> {
    let (o, kv, disk, pnum) = attr_head(args, 2, "need <disk#> <partition#> --type <data|recovery|esp|msr|GUID|0xHH>")?;
    let tstr = match kv.iter().find(|(k, _)| k == "--type") {
        Some((_, v)) => v.clone(),
        None => return Err("need --type <data|recovery|esp|msr|GUID|0xHH>".into()),
    };
    let d = Disk::open(disk, false)?;
    match d.full_layout()?.style as i32 {
        PARTITION_STYLE_MBR => cmd_set_type_mbr(&d, disk, pnum, &tstr, &o),
        PARTITION_STYLE_GPT => cmd_set_type_gpt(&d, disk, pnum, &tstr, &o),
        _ => Err(format!("disk {disk} has no partition table")),
    }
}

/// `set-type` on a GPT disk.
fn cmd_set_type_gpt(d: &Disk, disk: u32, pnum: u32, tstr: &str, o: &Opts) -> Result<(), String> {
    let new_t = attr::parse_type(tstr).ok_or_else(|| format!("bad --type {tstr:?}"))?;
    if new_t == guid::MOVING {
        return Err(format!("{} is reserved for partitions mid-move", guid::MOVING));
    }
    let l = d.layout()?;
    let p = l.find_num(pnum).ok_or(format!("partition {pnum} not found"))?;
    let cur = p.ptype;
    check_attr_guard(disk, pnum, p.start, cur, o, "type")?;
    let changed = new_t != cur;
    let plan = format!("set-type: disk {disk} partition #{pnum} {} ({cur}) -> {} ({new_t})", cur.type_name(), new_t.type_name());
    let id = d.identity();
    if json::enabled() {
        json::emit(&json::attr_plan("set_type", disk, pnum, &p.id, &id, o.apply, changed, |f| {
            f.str("from_type", &cur.to_string())
                .str("to_type", &new_t.to_string())
                .str("from_name", cur.type_name())
                .str("to_name", new_t.type_name());
        }));
    } else {
        println!("{plan}");
        print!("{}", id.render("target"));
    }
    let (start, pid) = (p.start, p.id);
    attr_tail(o, "set_type", &id, &plan, changed, move || {
        let dw = Disk::open(disk, true)?;
        Dev::set_part(&dw, &pid, start, new_t)
    })
}

/// `set-type` on an MBR disk: patch the entry's type byte in its table sector —
/// LBA 0 for a primary, its EBR for a logical — as a single write, verified by
/// re-reading the sector and re-parsing the table (`apply_mbr_write`).
fn cmd_set_type_mbr(d: &Disk, disk: u32, pnum: u32, tstr: &str, o: &Opts) -> Result<(), String> {
    let new_t = attr::parse_mbr_type(tstr)
        .ok_or_else(|| format!("bad --type {tstr:?} for an MBR disk (a hex byte like 0x07, or data|esp|recovery)"))?;
    let convert::Table::Mbr(m) = convert::inspect(d)? else {
        return Err(format!("disk {disk} does not read as a basic MBR disk"));
    };
    let (fl, part) = find_mbr_part(
        d,
        &m,
        pnum,
        format!("partition #{pnum} is the extended container: changing its type would orphan the logical partitions"),
    )?;
    let rp = fl.parts.iter().find(|q| q.number == pnum).unwrap();
    check_mbr_type_guard(disk, pnum, rp.start, part.mbr_type, o)?;
    let plan = convert::mbr_type_write(&m, part, new_t)?;
    let cur = part.mbr_type;
    let changed = plan.changed();
    // BitLocker is a warning, not a refusal — the byte changes how Windows
    // lists the volume, not the data
    let mut boot = [0u8; 512];
    let warn = if Dev::read_at(d, rp.start, &mut boot).is_ok() && bitlocker::is_encrypted(&boot) {
        "the volume is BitLocker-encrypted: the type byte changes how Windows lists it, not the data"
    } else {
        ""
    };
    let plan_txt = format!(
        "set-type: disk {disk} partition #{pnum} 0x{cur:02x} ({}) -> 0x{new_t:02x} ({})",
        attr::mbr_type_name(cur),
        attr::mbr_type_name(new_t)
    );
    let id = d.identity();
    if json::enabled() {
        json::emit(&json::attr_plan("set_type", disk, pnum, &rp.id, &id, o.apply, changed, |f| {
            f.str("table", "mbr")
                .str("from_type", &format!("0x{cur:02x}"))
                .str("to_type", &format!("0x{new_t:02x}"))
                .str("from_name", attr::mbr_type_name(cur))
                .str("to_name", attr::mbr_type_name(new_t));
            if !warn.is_empty() {
                f.str("warning", warn);
            }
        }));
    } else {
        println!("{plan_txt}");
        if !warn.is_empty() {
            println!("warning: {warn}");
        }
        print!("{}", id.render("target"));
    }
    attr_tail(o, "set_type", &id, &plan_txt, changed, move || {
        let dw = Disk::open(disk, true)?;
        apply_mbr_write(&dw, &m, &plan)
    })
}

/// The MBR counterpart of `check_attr_guard`: the running Windows' own
/// partition is never retyped; an ESP-type (0xEF) partition or a recovery
/// partition (0x27) on the system disk needs --force-system.
fn check_mbr_type_guard(disk: u32, pnum: u32, start: u64, cur: u8, o: &Opts) -> Result<(), String> {
    if win::system_partition() == Some((disk, start)) {
        return Err(format!("partition #{pnum} holds the running Windows: its type is never changed"));
    }
    let sys_recovery = win::system_disk().ok() == Some(disk) && cur == 0x27;
    if (cur == 0xEF || sys_recovery) && !o.force_system {
        return Err(format!(
            "partition #{pnum} is {}: changing the type of boot machinery or the system's recovery partition needs --force-system",
            attr::mbr_type_name(cur)
        ));
    }
    Ok(())
}

/// Map a Windows partition number on an MBR disk to its drive-layout row and
/// its parsed table part. The extended container — Windows numbers it like a
/// partition — is not in `m.parts`; naming it refuses with `container_err`,
/// since touching its entry would orphan the logical chain.
fn find_mbr_part<'m>(
    d: &Disk,
    m: &'m convert::MbrTable,
    pnum: u32,
    container_err: String,
) -> Result<(win::RawLayout, &'m convert::Part), String> {
    let fl = d.full_layout()?;
    let ss = d.sector_size as u64;
    let rp = fl.parts.iter().find(|p| p.number == pnum).ok_or(format!("partition {pnum} not found"))?;
    if let Some((es, el)) = m.extended
        && es * ss == rp.start
        && el * ss == rp.length
    {
        return Err(container_err);
    }
    let p = m
        .parts
        .iter()
        .find(|p| p.start_lba == rp.start / ss && p.len_lba == rp.length / ss)
        .ok_or("the MBR table and the Windows partition list disagree; re-run")?;
    Ok((fl, p))
}

/// Patch `plan.edits` into sector `plan.lba` of an MBR disk, with the
/// before/after invariants the MBR attribute commands promise: the table must
/// still equal the plan's parse (fail closed on a concurrent change), the
/// read-back sector must match the patched image byte-for-byte — signature,
/// positions, lengths and EBR links are preserved by construction — and the
/// re-parsed table must keep the same geometry.
fn apply_mbr_write(d: &Disk, before: &convert::MbrTable, plan: &convert::MbrAttr) -> Result<(), String> {
    let convert::Table::Mbr(now) = convert::inspect(d)? else {
        return Err("the disk no longer reads as MBR".into());
    };
    if !convert::same_table(&now, before) {
        return Err("the partition table changed since the plan was made; re-run".into());
    }
    let cur = convert::Sectors::sector(d, plan.lba)?;
    let want = convert::patch(&cur, &plan.edits);
    convert::Sectors::write_at(d, plan.lba, &want)?;
    d.refresh();
    if convert::Sectors::sector(d, plan.lba)? != want {
        return Err("the sector read back differs from what was written".into());
    }
    match convert::inspect(d)? {
        convert::Table::Mbr(after) if convert::same_geometry(before, &after) => Ok(()),
        _ => Err("the write moved the table (signature/positions/lengths): the disk needs checking".into()),
    }
}

/// `set-attr`: set or clear attribute flags — the GPT bits a basic data
/// partition knows (hidden / read-only / no-automount — bits 62/60/63; every
/// other bit is kept, so a recovery partition's 0x8000000000000001 stays
/// intact) or, on an MBR disk, the active boot flag (`--active on|off`).
fn cmd_set_attr(args: &[String]) -> Result<(), String> {
    let (o, kv, disk, pnum) =
        attr_head(args, 2, "need <disk#> <partition#> [--hidden on|off] [--read-only on|off] [--no-automount on|off] [--active on|off]")?;
    let mut changes: Vec<(&'static str, u64, bool)> = Vec::new();
    for (k, flag, bit) in [
        ("--hidden", "hidden", guid::ATTR_HIDDEN),
        ("--read-only", "read_only", guid::ATTR_READ_ONLY),
        ("--no-automount", "no_automount", guid::ATTR_NO_AUTOMOUNT),
    ] {
        if let Some((_, v)) = kv.iter().find(|(k2, _)| k2 == k) {
            let on = attr::parse_on_off(v).ok_or_else(|| format!("bad {k} value {v:?} (want on|off)"))?;
            changes.push((flag, bit, on));
        }
    }
    let active = kv
        .iter()
        .find(|(k, _)| k == "--active")
        .map(|(_, v)| attr::parse_on_off(v).ok_or_else(|| format!("bad --active value {v:?} (want on|off)")))
        .transpose()?;
    if changes.is_empty() && active.is_none() {
        return Err("nothing to change: give at least one of --hidden/--read-only/--no-automount/--active".into());
    }
    let d = Disk::open(disk, false)?;
    match d.full_layout()?.style as i32 {
        PARTITION_STYLE_MBR => {
            if !changes.is_empty() {
                return Err("hidden/read-only/no-automount are GPT attribute bits; an MBR disk takes only --active".into());
            }
            cmd_set_attr_mbr(&d, disk, pnum, active.unwrap(), &o)
        }
        PARTITION_STYLE_GPT => {
            if active.is_some() {
                return Err("--active is an MBR boot flag; GPT partitions have no active flag".into());
            }
            cmd_set_attr_gpt(&d, disk, pnum, changes, &o)
        }
        _ => Err(format!("disk {disk} has no partition table")),
    }
}

/// `set-attr` on a GPT disk.
fn cmd_set_attr_gpt(d: &Disk, disk: u32, pnum: u32, changes: Vec<(&'static str, u64, bool)>, o: &Opts) -> Result<(), String> {
    let l = d.layout()?;
    let p = l.find_num(pnum).ok_or(format!("partition {pnum} not found"))?;
    let cur_attrs = d.full_layout()?.parts.iter().find(|q| q.number == pnum).map(|q| q.attrs).unwrap_or(0);
    check_attr_guard(disk, pnum, p.start, p.ptype, o, "attributes")?;
    let new_attrs = changes.iter().fold(cur_attrs, |a, (_, bit, on)| attr::set_bit(a, *bit, *on));
    let changed = new_attrs != cur_attrs;
    let desc = changes.iter().map(|(n, _, on)| format!("{n} {}", if *on { "on" } else { "off" })).collect::<Vec<_>>().join(", ");
    let plan = format!("set-attr: disk {disk} partition #{pnum} attrs {cur_attrs:#018x} -> {new_attrs:#018x} ({desc})");
    let id = d.identity();
    if json::enabled() {
        json::emit(&json::attr_plan("set_attr", disk, pnum, &p.id, &id, o.apply, changed, |f| {
            f.str("from_attrs", &format!("{cur_attrs:#018x}"))
                .str("to_attrs", &format!("{new_attrs:#018x}"))
                .obj("changes", |c| {
                    for (n, _, on) in &changes {
                        c.bool(n, *on);
                    }
                });
        }));
    } else {
        println!("{plan}");
        print!("{}", id.render("target"));
    }
    let pid = p.id;
    attr_tail(o, "set_attr", &id, &plan, changed, move || {
        let dw = Disk::open(disk, true)?;
        dw.set_attrs(&pid, new_attrs)
    })
}

/// `set-attr --active` on an MBR disk: the four slots' boot flags in a single
/// LBA-0 write (the target on, every other primary off — BIOS boots at most
/// one). The disk that runs Windows is refused outright, --allow-system-disk
/// or not: a wrong flag makes the machine unbootable.
fn cmd_set_attr_mbr(d: &Disk, disk: u32, pnum: u32, on: bool, o: &Opts) -> Result<(), String> {
    if win::system_disk()? == disk {
        return Err(format!("disk {disk} holds the running Windows: its active flags are never changed"));
    }
    let convert::Table::Mbr(m) = convert::inspect(d)? else {
        return Err(format!("disk {disk} does not read as a basic MBR disk"));
    };
    let (fl, part) = find_mbr_part(
        d,
        &m,
        pnum,
        format!("partition #{pnum} is the extended container: it has no active flag to change"),
    )?;
    let plan = convert::mbr_active_write(&m, part, on)?;
    let changed = plan.changed();
    // name the primaries the write also clears, by their Windows numbers
    let ss = d.sector_size as u64;
    let clears: Vec<u32> = plan
        .cleared
        .iter()
        .filter_map(|&slot| {
            let p = m.parts.iter().find(|p| p.slot == Some(slot))?;
            fl.parts.iter().find(|q| q.start == p.start_lba * ss).map(|q| q.number)
        })
        .collect();
    let cur = part.boot;
    let mut plan_txt = format!(
        "set-attr: disk {disk} partition #{pnum} active {} -> {}",
        if cur { "on" } else { "off" },
        if on { "on" } else { "off" }
    );
    if !clears.is_empty() {
        let _ = write!(
            plan_txt,
            "; also turns off the active flag of #{}",
            clears.iter().map(u32::to_string).collect::<Vec<_>>().join(", #")
        );
    }
    let rp = fl.parts.iter().find(|q| q.number == pnum).unwrap();
    let id = d.identity();
    if json::enabled() {
        json::emit(&json::attr_plan("set_attr", disk, pnum, &rp.id, &id, o.apply, changed, |f| {
            f.str("table", "mbr").obj("changes", |c| {
                c.bool("active", on);
            });
            if !clears.is_empty() {
                f.arr("clears_active", clears.iter().map(|&n| json::Val::Num(n as u64)).collect());
            }
        }));
    } else {
        println!("{plan_txt}");
        print!("{}", id.render("target"));
    }
    attr_tail(o, "set_attr", &id, &plan_txt, changed, move || {
        let dw = Disk::open(disk, true)?;
        apply_mbr_write(&dw, &m, &plan)
    })
}

/// An offset residue for `align-check` (KiB when it divides evenly, else bytes).
fn off_str(v: u64) -> String {
    if v >= MIB {
        mib(v)
    } else if v.is_multiple_of(1024) {
        format!("{} KiB", v / 1024)
    } else {
        format!("{v} bytes")
    }
}

/// `align-check`: report partitions whose start is off a 1 MiB boundary (and
/// whether it is at least on a 4 KiB one), with the `move` that would fix each
/// where the slide fits. Read-only.
fn cmd_align_check(disk: u32) -> Result<(), String> {
    let d = Disk::open(disk, false)?;
    let l = d.layout()?;
    let aligns = attr::align_check(&l);
    if json::enabled() {
        json::emit(&json::align_doc(disk, d.sector_size, &aligns));
        return Ok(());
    }
    println!("disk {disk}: {} bytes/sector", d.sector_size);
    let mut bad = 0u32;
    for a in &aligns {
        if a.off_mib == 0 {
            println!("  #{:<3} {:>12}   aligned", a.number, mib(a.start));
            continue;
        }
        bad += 1;
        let kib = if a.off_4k == 0 { ", still 4 KiB aligned".to_string() } else { format!(" and off 4 KiB by {}", off_str(a.off_4k)) };
        println!("  #{:<3} {:>12}   off 1 MiB alignment by {}{}", a.number, mib(a.start), off_str(a.off_mib), kib);
        match a.fix_to {
            Some(f) => println!("        fix: partmove move {disk} {} --to {f}", a.number),
            None => println!("        no free space beside it to slide into"),
        }
    }
    if bad == 0 {
        println!("all partitions are 1 MiB aligned");
    } else {
        println!("{bad} partition{} not 1 MiB aligned", if bad == 1 { " is" } else { "s are" });
    }
    Ok(())
}

fn run(j: Journal, o: &Opts) -> Result<(), String> {
    let d = Disk::open(j.disk, true)?;
    let new_start = j.new_start;
    let t0 = std::time::Instant::now();
    let mut last_pct = u64::MAX;
    let mut last_emit = std::time::Instant::now();
    let mut progress = |done: u64, len: u64| {
        if json::enabled() {
            // progress events are throttled to ~4/s, plus one at 100%
            if done == len || last_emit.elapsed().as_millis() >= 250 {
                last_emit = std::time::Instant::now();
                let rate = (done as f64 / t0.elapsed().as_secs_f64().max(0.001)) as u64;
                json::emit(&json::move_progress(done, len, rate));
            }
        } else {
            let pct = done * 100 / len;
            if pct != last_pct {
                last_pct = pct;
                let rate = done as f64 / MIB as f64 / t0.elapsed().as_secs_f64().max(0.001);
                eprint!("\rcopy {pct:>3}%  {}  {rate:.0} MiB/s   ", mib(done));
            }
        }
    };
    engine::run(&d, &mut FileJournal(&o.journal), j, o.crash_after, &mut progress)?;
    if json::enabled() {
        json::emit(&json::move_done(new_start, t0.elapsed().as_secs()));
    } else {
        eprintln!();
        println!("done: partition now at {}", mib(new_start));
    }
    Ok(())
}

// ---- create / delete / format ----
// The planning (free-extent search, the GPT entry to write, and the protection
// refusals) is pure in src/partops.rs; what is here is argument parsing, the host
// facts a pure plan cannot see (volumes, system flags, pagefile, BitLocker), the
// dry-run output, and the apply — one layout write per command, no journal: unlike
// a move there is no multi-second copy to interrupt.

fn dry_run() {
    if json::enabled() {
        json::emit(&json::dry_run());
    } else {
        println!("dry run: nothing written (add --apply)");
    }
}

fn done(t0: std::time::Instant) {
    if json::enabled() {
        json::emit(&json::alloc_done(t0.elapsed().as_secs()));
    } else {
        println!("done in {}s", t0.elapsed().as_secs());
    }
}

/// The first failing check as the command's error, like cmd_allocate's refusal.
fn first_fail(checks: &[alloc::Check]) -> Option<String> {
    checks
        .iter()
        .find(|c| c.status == alloc::Status::Fail)
        .map(|c| format!("pre-check failed: {} — {}", c.name, c.detail))
}

fn print_checks(checks: &[alloc::Check]) {
    for c in checks {
        let mark = match c.status {
            alloc::Status::Ok => "ok",
            alloc::Status::Warn => "!!",
            alloc::Status::Fail => "XX",
        };
        println!(
            "  [{mark}] {}: {}{}{}",
            c.name,
            c.detail,
            if c.fix.is_empty() { "" } else { " — " },
            c.fix
        );
    }
}

/// The path FormatEx takes for a volume: its letter when one is mounted, else the
/// \\?\Volume{guid} name itself (a fresh volume may have no letter yet).
fn fmt_root(dev: &str) -> String {
    match win::volume_letters(dev).first() {
        Some(l) => l.clone(),
        None => dev.trim_end_matches('\\').to_string(),
    }
}

/// The FormatEx progress callback for text and --json output.
fn fmt_progress() -> impl FnMut(u32) {
    let mut last = u32::MAX;
    move |pct| {
        if pct == last {
            return;
        }
        last = pct;
        if json::enabled() {
            json::emit(&json::format_progress(pct));
        } else {
            eprint!("\rformat {pct:>3}%   ");
        }
    }
}

/// The byte-progress callback of wipe/verify/scan: throttled JSON events in
/// --json mode, a stderr percentage line otherwise (progress lines are English).
fn phase_progress(phase: &'static str) -> impl FnMut(u64, u64) {
    let t0 = std::time::Instant::now();
    let mut last_pct = u64::MAX;
    let mut last_emit = std::time::Instant::now();
    move |done: u64, total: u64| {
        if json::enabled() {
            // ~4/s, plus one at 100% (the move engine's throttle)
            if done == total || last_emit.elapsed().as_millis() >= 250 {
                last_emit = std::time::Instant::now();
                let rate = (done as f64 / t0.elapsed().as_secs_f64().max(0.001)) as u64;
                json::emit(&json::phased_progress(phase, done, total, rate));
            }
        } else {
            let pct = done * 100 / total.max(1);
            if pct != last_pct {
                last_pct = pct;
                let rate = done as f64 / MIB as f64 / t0.elapsed().as_secs_f64().max(0.001);
                eprint!("\r{phase} {pct:>3}%  {}  {rate:.0} MiB/s   ", mib(done));
            }
        }
    }
}

/// A BitLocker volume as manage-bde takes it (its first drive letter, else its volume GUID
/// path) and its Win32_EncryptableVolume state.
fn bde_query(v: &win::Volume) -> (String, Result<bitlocker::VolumeState, String>) {
    let name = win::volume_letters(&v.dev).into_iter().next().unwrap_or_else(|| format!("{}\\", v.dev.trim_end_matches('\\')));
    let state = win::bde_state(&v.dev);
    (name, state)
}

/// Everything the OS knows about the partition `delete`/`format` must refuse or
/// dismount: where the running Windows is, Get-Partition's system flags, the volume
/// covering it, the BitLocker signature on its first sector, and the pagefile state of
/// its letters. Unknowns fail closed — an unreadable flag is a failing check, not a
/// skipped one.
fn part_status(
    d: &Disk,
    p: &engine::Part,
    vols: &[win::Volume],
) -> (partops::PartStatus, Vec<alloc::Check>) {
    use alloc::{Check, Status};
    let mut st = partops::PartStatus::default();
    let mut extra = Vec::new();
    match win::system_partition() {
        Some((disk, start)) => st.running_windows = disk == d.number && start == p.start,
        None if win::system_disk().ok() == Some(d.number) => extra.push(Check::new(
            "windows",
            Status::Fail,
            tl("実行中の Windows", "Running Windows"),
            tl("実行中の Windows 自身のパーティションを特定できませんでした", "cannot identify the running Windows' own partition"),
        )),
        None => {}
    }
    match win::partition_flags(d.number, p.number) {
        Ok((system, boot)) => {
            st.system_esp = system;
            st.boot = boot;
        }
        Err(e) => extra.push(Check::new(
            "flags",
            Status::Fail,
            tl("パーティションの属性", "Partition attributes"),
            tr!("Get-Partition で属性を取得できませんでした ({e})", "cannot read the attributes with Get-Partition ({e})"),
        )),
    }
    let vol = win::find_volume(vols, d.number, p.start);
    st.mounted = vol.is_some();
    let mut b = [0u8; 512];
    // fail closed: an unreadable first sector could be a BitLocker volume
    match Dev::read_at(d, p.start, &mut b) {
        Ok(_) => st.bitlocker = bitlocker::is_encrypted(&b),
        Err(e) => extra.push(Check::new(
            "bitlocker",
            Status::Fail,
            "BitLocker",
            tr!(
                "先頭セクタを読めず BitLocker の有無を確認できませんでした ({e})",
                "cannot read the first sector to check for BitLocker ({e})"
            ),
        )),
    }
    if let Some(v) = vol {
        let letters: Vec<String> = win::volume_letters(&v.dev)
            .iter()
            .map(|l| l.to_ascii_uppercase())
            .collect();
        if !letters.is_empty() {
            match win::pagefile_state() {
                Ok((active, configured)) => {
                    st.pagefile = match pagefile::classify(&active, &configured, &letters) {
                        pagefile::State::Clear => partops::Pf::None,
                        pagefile::State::Configured(_) => partops::Pf::Configured,
                        pagefile::State::RebootPending(_) => partops::Pf::Active,
                    };
                }
                // a pagefile blocks the volume lock, not the check: an unreadable state
                // is a warning — the lock attempt reports the real refusal if one is there
                Err(e) => extra.push(Check::new(
                    "pagefile",
                    Status::Warn,
                    tl("ページファイル", "Pagefile"),
                    tr!("ページファイルの設定を読めませんでした ({e})", "cannot read the pagefile settings ({e})"),
                )),
            }
        }
    }
    (st, extra)
}

// ---- convert ----
// `partmove convert <disk#> --to gpt|mbr`: switch a data disk's partition-table
// style without touching partition contents. The parsing, type maps, refusal
// rules and the crash-safe write order are pure in src/convert.rs; what is here
// is argument parsing, the host facts a pure plan cannot see (Windows' own
// partition numbering, Get-Partition's system flags, BitLocker, pagefile), the
// dry-run output, and the apply. There is no journal and no `resume` path —
// the disk itself records where the conversion got to, so re-running `convert`
// after a crash re-derives the plan and finishes it.

/// `convert <disk#> --to gpt|mbr`.
fn cmd_convert(args: &[String]) -> Result<(), String> {
    let (o, kv) = parse_opts(args)?;
    let pos: Vec<&String> = kv.iter().filter(|(k, _)| k.is_empty()).map(|(_, v)| v).collect();
    let get = |k: &str| kv.iter().find(|(key, _)| key == k).map(|(_, v)| v.as_str());
    if pos.len() != 1 {
        return Err("need <disk#> --to gpt|mbr".into());
    }
    let disk: u32 = pos[0].parse().map_err(|_| "bad disk number")?;
    let to = convert::Target::parse(get("--to").ok_or("need --to gpt|mbr")?).ok_or("--to must be gpt or mbr")?;
    if json::enabled() && o.apply && !confirm::yes() {
        return Err("--json with --apply requires --yes (the GUI does the confirmation); nothing was written".into());
    }
    // the disk holding the running Windows converts only through
    // `convert <disk> --to gpt --allow-system-disk`, where mbr2gpt.exe does the
    // actual conversion; every other system-disk direction and the flag on a
    // data disk are refused
    let sys = win::system_disk()?;
    if disk == sys {
        if to == convert::Target::Mbr {
            return Err(tl(
                "実行中の Windows のディスクを GPT -> MBR には変換できません: Windows 11 は UEFI/GPT 前提で、BIOS 用ブートコードを書く標準ツールがありません",
                "the running Windows' disk cannot be converted GPT -> MBR: Windows 11 is UEFI/GPT-only and no supported tool writes BIOS boot code",
            ).into());
        }
        if !o.allow_system_disk {
            return Err(tr!(
                "disk {disk} は実行中の Windows のディスクです — GPT 化には --allow-system-disk が必要です (変換自体は Windows 標準の mbr2gpt.exe が実行します)",
                "disk {disk} holds the running Windows — converting it to GPT needs --allow-system-disk (Windows' own mbr2gpt.exe does the conversion)"
            ));
        }
        return cmd_sysconvert(disk, &o, &kv);
    }
    if o.allow_system_disk {
        return Err(tl(
            "--allow-system-disk は実行中の Windows のディスク専用です",
            "--allow-system-disk is for the disk that holds the running Windows only",
        ).into());
    }

    let d = Disk::open(disk, false)?;
    let mut mint = || win::new_guid();
    let mut plan = convert::plan(&d, disk, to, &mut mint)?;
    convert_host_checks(&d, &mut plan)?;
    let id = d.identity();
    let plan_line = convert::describe(disk, &plan);
    if json::enabled() {
        json::emit(&json::convert_plan(disk, &plan, d.sector_size as u64, o.apply, &id));
    } else {
        println!("{plan_line}");
        print!("{}", convert::plan_lines(&plan, d.sector_size as u64));
        print_checks(&plan.checks);
        print!("{}", id.render("target"));
    }
    if let Some(e) = first_fail(&plan.checks) {
        return Err(e);
    }
    if plan.already && plan.writes.is_empty() {
        // e.g. `-> gpt` on a disk that already is one
        if json::enabled() {
            json::emit(&json::alloc_done(0));
        } else {
            println!("nothing to do");
        }
        return Ok(());
    }
    if !o.apply {
        dry_run();
        return Ok(());
    }
    confirm::gate("partmove", &[("target", &id)], std::slice::from_ref(&plan_line))?;
    drop(d);
    run_convert(disk, &plan, &o)
}

/// The checks only the host can answer for `convert`: renumber the plan to the
/// partition numbers Windows reports, refuse the partitions the running
/// Windows flagged (its boot ESP or its own volume), flag BitLocker volumes
/// (contents convert byte-for-byte), and refuse a pagefile on a volume the
/// style flip re-enumerates. Unknowns fail closed, like part_status.
fn convert_host_checks(d: &Disk, plan: &mut convert::Plan) -> Result<(), String> {
    use alloc::{Check, Status};
    let ss = d.sector_size as u64;
    let l = d.full_layout()?;
    for p in plan.parts.iter_mut().chain(plan.dropped.iter_mut()) {
        match l
            .parts
            .iter()
            .find(|r| r.start == p.start_lba * ss && r.length == p.len_lba * ss)
        {
            Some(r) => p.number = r.number,
            None => {
                return Err(format!(
                    "partition at sector {} is not in Windows' partition list",
                    p.start_lba
                ));
            }
        }
    }
    for p in plan.parts.iter().chain(plan.dropped.iter()) {
        match win::partition_flags(d.number, p.number) {
            Ok((true, _)) => plan.checks.push(Check::new(
                "esp",
                Status::Fail,
                tl("使用中の ESP", "ESP in use"),
                format!("partition #{} is the ESP this Windows booted from", p.number),
            )),
            Ok((_, true)) => plan.checks.push(Check::new(
                "windows",
                Status::Fail,
                tl("実行中の Windows", "Running Windows"),
                format!("partition #{} holds the running Windows", p.number),
            )),
            Ok(_) => {}
            Err(e) => plan.checks.push(Check::new(
                "flags",
                Status::Fail,
                tl("パーティションの属性", "Partition attributes"),
                tr!("Get-Partition で属性を取得できませんでした ({e})", "cannot read the attributes with Get-Partition ({e})"),
            )),
        }
    }
    let locked: Vec<String> = plan
        .parts
        .iter()
        .filter(|p| {
            let mut b = [0u8; 512];
            Dev::read_at(d, p.start_lba * ss, &mut b)
                .map(|_| bitlocker::is_encrypted(&b))
                .unwrap_or(false)
        })
        .map(|p| format!("#{}", p.number))
        .collect();
    if !locked.is_empty() {
        plan.checks.push(Check::new(
            "bitlocker",
            Status::Warn,
            "BitLocker",
            tr!(
                "{} は BitLocker ボリュームです。内容はバイト単位でそのまま変換されますが、ボリューム ID が変わるためドライブ文字が変わることがあります",
                "BitLocker volumes {}: the contents convert byte for byte, but the volume IDs change, so drive letters may change",
                locked.join(", ")
            ),
        ));
    }
    // a pagefile on a volume this disk carries: the volumes are re-enumerated
    // by the style flip, and an in-use pagefile must not hold one open
    let vols = win::volumes()?;
    let letters: Vec<String> = plan
        .parts
        .iter()
        .filter_map(|p| win::find_volume(&vols, d.number, p.start_lba * ss))
        .flat_map(|v| win::volume_letters(&v.dev))
        .map(|l| l.to_ascii_uppercase())
        .collect();
    match win::pagefile_state() {
        Ok((active, configured)) => match pagefile::classify(&active, &configured, &letters) {
            pagefile::State::Clear => {}
            pagefile::State::Configured(ls) | pagefile::State::RebootPending(ls) => plan.checks.push(Check::new(
                "pagefile",
                Status::Fail,
                tl("ページファイル", "Pagefile"),
                tr!(
                    "{} にページファイルが設定されています。使用中のページファイルを持つボリュームがあるディスクは変換できません",
                    "{} has a pagefile configured; a disk with a volume whose pagefile is in use cannot be converted",
                    ls.join(", ")
                ),
            )),
        },
        Err(e) => plan.checks.push(Check::new(
            "pagefile",
            Status::Warn,
            tl("ページファイル", "Pagefile"),
            tr!("ページファイルの設定を読めませんでした ({e})", "cannot read the pagefile settings ({e})"),
        )),
    }
    Ok(())
}

/// Apply a convert plan: the sector writes in plan order, then
/// IOCTL_DISK_UPDATE_PROPERTIES and a layout re-read to prove Windows now sees
/// the new style and every partition landed as planned. The table is written
/// through raw sector I/O rather than IOCTL_DISK_SET_DRIVE_LAYOUT_EX on purpose:
/// the ioctl can change entries but cannot express what the crash-safe order
/// needs — the protective MBR, the backup GPT, a chosen disk GUID / MBR
/// signature, and a commit point that is exactly one sector.
fn run_convert(disk: u32, plan: &convert::Plan, o: &Opts) -> Result<(), String> {
    let d = Disk::open(disk, true)?;
    let t0 = std::time::Instant::now();
    convert::apply(&d, &plan.writes, o.crash_after, &mut |done, total| {
        if json::enabled() {
            json::emit(&json::convert_progress(done, total));
        }
    })?;
    if !json::enabled() {
        eprintln!("wrote {} sectors; verifying", plan.writes.len());
    }
    d.refresh();
    verify_convert(&d, plan)?;
    runlog::note(&[format!("{} finished; verified through Windows", convert::describe(disk, plan))]);
    done(t0);
    Ok(())
}

/// Re-read the layout through Windows and compare it to the plan: the style
/// must be the target's and every partition must sit where the plan put it.
fn verify_convert(d: &Disk, plan: &convert::Plan) -> Result<(), String> {
    let ss = d.sector_size as u64;
    let want = match plan.to {
        convert::Target::Gpt => PARTITION_STYLE_GPT,
        convert::Target::Mbr => PARTITION_STYLE_MBR,
    };
    // the new style and the new partition objects enumerate asynchronously
    // after UPDATE_PROPERTIES — wait for both before comparing
    let mut l = d.full_layout()?;
    for _ in 0..30 {
        if l.style as i32 == want && l.parts.len() == plan.parts.len() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
        l = d.full_layout()?;
    }
    if l.style as i32 != want {
        return Err("Windows still shows the old partition style after the rewrite".into());
    }
    for p in &plan.parts {
        let Some(r) = l
            .parts
            .iter()
            .find(|r| r.start == p.start_lba * ss && r.length == p.len_lba * ss)
        else {
            return Err(format!("partition #{} did not come back after the conversion", p.number));
        };
        let wrong = match plan.to {
            convert::Target::Gpt => r.ptype != p.gpt_type,
            convert::Target::Mbr => r.mbr_type != p.mbr_type,
        };
        if wrong {
            return Err(format!("partition #{} came back with the wrong type", p.number));
        }
    }
    if l.parts.len() != plan.parts.len() {
        return Err(format!(
            "Windows reports {} partitions after the conversion, expected {}",
            l.parts.len(),
            plan.parts.len()
        ));
    }
    Ok(())
}

// ---- system-disk MBR -> GPT via mbr2gpt.exe (issue #87) ----

/// `convert <sysdisk> --to gpt --allow-system-disk`: the pre-flight plan, the
/// gate, then `mbr2gpt /convert /disk:N /allowFullOS /logs:<dir>` — the table
/// bytes are written only by Microsoft's tool; partmove checks, logs and
/// verifies around it. Everything we cannot learn lands as a Fail check.
fn cmd_sysconvert(disk: u32, o: &Opts, kv: &[(String, String)]) -> Result<(), String> {
    if kv.iter().any(|(k, _)| k == "--preos") {
        return Err(tl(
            "システムディスクの変換に --preos はありません (実行中の OS から mbr2gpt.exe が処理します)",
            "--preos does not apply to a system-disk conversion (mbr2gpt.exe runs from the live OS)",
        )
        .into());
    }
    if o.crash_after.is_some() || o.crash_chunks.is_some() {
        return Err("--crash-after/--crash-chunks cannot inject a crash into mbr2gpt.exe".into());
    }
    let d = Disk::open(disk, false)?;
    let ss = d.sector_size as u64;
    let total = d.size / ss;
    let id = d.identity();
    match convert::inspect(&d)? {
        convert::Table::Foreign(w) => Err(format!("disk {disk}: {w}")),
        convert::Table::Gpt(_) => {
            // already GPT: same nothing-to-do shape as the data path
            let plan = sysconvert::Plan {
                already: true,
                parts: Vec::new(),
                os_num: 0,
                sys_num: 0,
                esp_bytes: 0,
                checks: vec![alloc::Check::new(
                    "style",
                    alloc::Status::Ok,
                    tl("パーティション形式", "Partition style"),
                    tr!("disk {disk} はすでに GPT です", "disk {disk} is already GPT"),
                )],
            };
            let line = sysconvert::describe(disk, &plan);
            if json::enabled() {
                json::emit(&json::sysconvert_plan(disk, &plan, ss, o.apply, &id));
                json::emit(&json::alloc_done(0));
            } else {
                println!("{line}");
                println!("nothing to do");
            }
            Ok(())
        }
        convert::Table::Mbr(mut m) => {
            // give the partitions their Windows numbers and the GPT types they
            // would carry (shown in the plan, checked by verify_after)
            let l = d.full_layout()?;
            for p in m.parts.iter_mut() {
                p.number = l
                    .parts
                    .iter()
                    .find(|r| r.start == p.start_lba * ss && r.length == p.len_lba * ss)
                    .map(|r| r.number)
                    .ok_or_else(|| format!("partition at sector {} is not in Windows' partition list", p.start_lba))?;
                if let Some(g) = convert::mbr_to_gpt_type(p.mbr_type) {
                    p.gpt_type = g;
                }
            }
            let f = sysconvert_host_facts(&d, &m, ss)?;
            let suspended: Vec<String> = f
                .bde
                .as_ref()
                .map(|v| v.iter().filter(|(_, b)| *b == sysconvert::Bde::Suspended).map(|(n, _)| n.clone()).collect())
                .unwrap_or_default();
            let mut checks = sysconvert::checks(&f, &m, ss, total, disk);
            // /validate never writes — run it whenever nothing already failed
            if !checks.iter().any(|c| c.status == alloc::Status::Fail) {
                let vdir = std::env::temp_dir().join(format!("partmove-mbr2gpt-validate-{}", std::process::id()));
                std::fs::create_dir_all(&vdir).map_err(|e| format!("{}: {e}", vdir.display()))?;
                match win::mbr2gpt(&sysconvert::args(sysconvert::Op::Validate, disk, &vdir)) {
                    Ok((rc, out)) => {
                        let tail = out_tail(&out);
                        if json::enabled() {
                            json::emit(&json::mbr2gpt_event("validate", rc, 0, &vdir.display().to_string(), &tail));
                        }
                        checks.push(sysconvert::validate_check(rc, &tail, &vdir));
                    }
                    Err(e) => checks.push(alloc::Check::new(
                        "validate",
                        alloc::Status::Fail,
                        "mbr2gpt /validate",
                        format!("cannot run mbr2gpt.exe: {e}"),
                    )),
                }
            }
            let plan = sysconvert::Plan {
                already: false,
                os_num: f.os_part.unwrap_or(0),
                sys_num: m.parts.iter().find(|p| p.boot).map(|p| p.number).unwrap_or(0),
                esp_bytes: sysconvert::esp_bytes(ss),
                parts: m.parts,
                checks,
            };
            let line = sysconvert::describe(disk, &plan);
            if json::enabled() {
                json::emit(&json::sysconvert_plan(disk, &plan, ss, o.apply, &id));
            } else {
                println!("{line}");
                print!("{}", sysconvert::plan_lines(&plan, ss));
                print_checks(&plan.checks);
                print!("{}", id.render("target"));
            }
            if let Some(e) = first_fail(&plan.checks) {
                return Err(e);
            }
            if !o.apply {
                dry_run();
                return Ok(());
            }
            confirm::gate("partmove", &[("target", &id)], std::slice::from_ref(&line))?;
            drop(d);
            run_sysconvert(disk, &plan, &suspended, ss)
        }
    }
}

/// The host facts src/sysconvert.rs's checklist decides from. Everything is
/// best-effort: a fact Windows will not tell us lands as None, which the
/// checks turn into a Fail (fail closed).
fn sysconvert_host_facts(d: &Disk, m: &convert::MbrTable, ss: u64) -> Result<sysconvert::HostFacts, String> {
    let disk = d.number;
    let mut f = sysconvert::HostFacts {
        firmware: win::firmware_type().ok().map(|s| sysconvert::Firmware::parse(&s)),
        ..Default::default()
    };
    // the running Windows' partition, and the active/system one
    let (sd, soff) = win::system_partition().ok_or("cannot tell the partition Windows runs from")?;
    if sd != disk {
        return Err(format!("the running Windows' partition is on disk {sd}, not disk {disk}"));
    }
    let os = m.parts.iter().find(|p| p.start_lba * ss == soff);
    f.os_part = os.map(|p| p.number);
    let sys_num = m.parts.iter().find(|p| p.boot).map(|p| p.number);
    if let Some(n) = f.os_part {
        f.os_flags = win::partition_flags(disk, n).ok();
    }
    if let Some(n) = sys_num {
        f.sys_flags = win::partition_flags(disk, n).ok();
    }
    // the BCD default entry must point back at the running Windows
    f.bcd_os = match win::bcd_default_osdevice() {
        Ok(dev) => Some(win::bcd_partition_ref(&dev).is_some_and(|(dd, oo)| dd == disk && oo == soff)),
        Err(_) => None,
    };
    if let Some(n) = f.os_part {
        f.os_shrinkable = win::partition_supported_size(disk, n)
            .ok()
            .map(|(min, _)| (os.unwrap().len_lba * ss).saturating_sub(min));
    }
    // BitLocker on this disk's volumes: only partitions carrying the FVE
    // header are queried; one that cannot be resolved to a volume fails closed
    if let Ok(vols) = win::volumes() {
        let mut list = Vec::new();
        for p in &m.parts {
            let mut b = [0u8; 512];
            let enc = Dev::read_at(d, p.start_lba * ss, &mut b).map(|_| bitlocker::is_encrypted(&b)).unwrap_or(false);
            if !enc {
                continue;
            }
            let Some(v) = win::find_volume(&vols, disk, p.start_lba * ss) else {
                list.push((format!("#{}", p.number), sysconvert::Bde::Unknown));
                continue;
            };
            let name = win::volume_letters(&v.dev).first().cloned().unwrap_or_else(|| v.dev.trim_end_matches('\\').to_string());
            let cls = match (win::bde_state(&v.dev), win::bde_protected(&v.dev)) {
                (Ok(st), Ok(pr)) => sysconvert::bde_classify(&st, pr),
                _ => sysconvert::Bde::Unknown,
            };
            list.push((name, cls));
        }
        f.bde = Some(list);
    }
    f.preos = match load_state() {
        Ok(Some(_)) => Some(true),
        Ok(None) => Some(false),
        Err(_) => None,
    };
    f.tool = win::mbr2gpt_path().map(|p| p.display().to_string());
    f.build = win::windows_build().ok();
    // fast startup is a hazard: a hybrid "shutdown" hibernates the kernel, and
    // the resumed kernel would see the old MBR disk
    let fs = win::fast_startup().ok().flatten();
    let drv = win::system_drive().ok();
    let hb_file = drv.as_deref().map(|s| win::root_file_exists(s, "hiberfil.sys")).unwrap_or(false);
    let hb_img = drv.as_deref().and_then(|s| win::hibernation_active(s).ok().flatten());
    f.fast_start = if fs.is_none() && hb_img.is_none() && !hb_file {
        None
    } else {
        Some(fs.unwrap_or(false) || hb_file || hb_img.unwrap_or(false))
    };
    Ok(f)
}

/// The apply half: run `mbr2gpt /convert`, then prove what the disk became.
/// A failed rc still gets the layout re-read — the honest answer is "still
/// MBR (boots BIOS as before)" or "already GPT (UEFI only from now)", never a
/// guessed state.
fn run_sysconvert(disk: u32, plan: &sysconvert::Plan, suspended: &[String], ss: u64) -> Result<(), String> {
    let dir = programdata_dir().join("mbr2gpt").join(format!(
        "{}",
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let args = sysconvert::args(sysconvert::Op::Convert, disk, &dir);
    let exe = win::mbr2gpt_path().map(|p| p.display().to_string()).unwrap_or_else(|| "mbr2gpt.exe".into());
    runlog::note(&[format!("running: {} {}", exe, args.join(" "))]);
    let t0 = std::time::Instant::now();
    let (rc, out) = win::mbr2gpt(&args)?;
    let secs = t0.elapsed().as_secs();
    let tail = out_tail(&out);
    if json::enabled() {
        json::emit(&json::mbr2gpt_event("convert", rc, secs, &dir.display().to_string(), &tail));
    } else {
        eprint!("{out}");
        eprintln!("mbr2gpt: exit {rc} ({})", sysconvert::rc_text(rc));
    }
    runlog::note(&[
        format!("{exe} -> exit {rc} ({}), {secs}s; logs {}", sysconvert::rc_text(rc), dir.display()),
        format!("output tail: {tail}"),
    ]);
    // whatever the code says, ask Windows what the disk is now
    let d = Disk::open(disk, false)?;
    d.refresh();
    let after = convert::inspect(&d)?;
    if rc != 0 && rc != 100 {
        let state = match &after {
            convert::Table::Mbr(_) => tl("まだ MBR です (これまでどおり BIOS で起動できます)", "still MBR — it still boots BIOS as before"),
            convert::Table::Gpt(_) => tl("すでに GPT です — このディスクは UEFI でしか起動しません", "already GPT — it boots UEFI only now"),
            convert::Table::Foreign(_) => tl("読み取れない状態です", "an unreadable state"),
        };
        return Err(tr!(
            "mbr2gpt は終了コード {rc} ({}) で失敗しました。ディスクの実状態: {state}。詳しいログ: {}",
            "mbr2gpt failed with exit {rc} ({}). The disk now reads as: {state}. Logs: {}",
            sysconvert::rc_text(rc),
            dir.display()
        ));
    }
    // rc 0/100: the disk must now read GPT and the partitions verify
    let convert::Table::Gpt(g) = &after else {
        return Err("mbr2gpt reported success but Windows does not read the disk as GPT".into());
    };
    match sysconvert::verify_after(&plan.parts, &g.parts, plan.os_num, ss) {
        Ok(()) => {
            if json::enabled() {
                json::emit(&json::sysconvert_verify(true, "layout verified"));
            } else {
                eprintln!("verified: GPT layout, partitions preserved, ESP in place");
            }
        }
        Err(e) => {
            if json::enabled() {
                json::emit(&json::sysconvert_verify(false, &e));
            }
            return Err(tr!("変換後の検証に失敗しました: {e}", "post-conversion verification failed: {e}"));
        }
    }
    runlog::note(&[tl("検証済み: GPT、パーティション位置・ESP 確認", "verified: GPT, partition starts preserved, ESP in place").to_string()]);
    // the old system partition's number on the new GPT (Windows renumbers it)
    let sys_start = plan.parts.iter().find(|p| p.number == plan.sys_num).map(|p| p.start_lba * ss);
    let new_sys = match (sys_start, d.full_layout()) {
        (Some(s), Ok(l)) => l.parts.iter().find(|r| r.start == s).map_or(plan.sys_num, |r| r.number),
        _ => plan.sys_num,
    };
    let steps = sysconvert::next_steps(disk, new_sys, suspended, rc == 100);
    if !json::enabled() {
        for s in &steps {
            println!("{s}");
        }
    }
    runlog::note(&steps);
    done(t0);
    Ok(())
}

/// The last non-empty lines of a subprocess' combined output, one line, for a
/// check detail / the run log.
fn out_tail(out: &str) -> String {
    out.lines()
        .filter(|l| !l.trim().is_empty())
        .rev()
        .take(8)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join(" / ")
}

fn cmd_create(args: &[String]) -> Result<(), String> {
    let (o, kv) = parse_opts(args)?;
    let pos: Vec<&String> = kv
        .iter()
        .filter(|(k, _)| k.is_empty())
        .map(|(_, v)| v)
        .collect();
    let get = |k: &str| kv.iter().find(|(key, _)| key == k).map(|(_, v)| v.as_str());
    let has = |k: &str| kv.iter().any(|(key, _)| key == k);
    if pos.len() != 1 {
        return Err("need <disk#> --size <n>".into());
    }
    let disk: u32 = pos[0].parse().map_err(|_| "bad disk number")?;
    let size = {
        let v = get("--size").ok_or("need --size <n>")?;
        let s = parse_size(v).ok_or("bad --size")?;
        if s <= 0 {
            return Err("bad --size".into());
        }
        s as u64
    };
    let offset = match get("--offset") {
        Some(v) => Some(parse_size(v).filter(|v| *v >= 0).ok_or("bad --offset")? as u64),
        None => None,
    };
    let ptype = match get("--type") {
        Some(t) => partops::NewType::parse(t).ok_or("bad --type (want data|esp|msr|recovery)")?,
        None => partops::NewType::Data,
    };
    let fs = match get("--fs") {
        Some(f) => partops::Fs::parse(f).ok_or("bad --fs (want ntfs|fat32|exfat|none)")?,
        None => match ptype {
            partops::NewType::Esp => partops::Fs::Fat32,
            partops::NewType::Msr => partops::Fs::None,
            _ => partops::Fs::Ntfs,
        },
    };
    let label = get("--label").map(str::to_string);
    let letter = match (get("--letter"), has("--no-letter")) {
        (Some(_), true) => return Err("give only one of --letter / --no-letter".into()),
        (Some(v), false) => {
            let l = pagefile::parse_letter(v).ok_or("bad --letter (want e.g. --letter R)")?;
            partops::Letter::At(l.chars().next().unwrap())
        }
        (None, true) => partops::Letter::No,
        (None, false) => partops::Letter::Auto,
    };
    if let partops::Letter::At(c) = letter
        && !win::free_letters().contains(&c.to_ascii_uppercase())
    {
        return Err(format!("{c}: is in use by another volume"));
    }
    if json::enabled() && o.apply && !confirm::yes() {
        return Err("--json with --apply requires --yes (the GUI does the confirmation); nothing was written".into());
    }
    check_system_disk(disk, &o)?;

    let d = Disk::open(disk, false)?;
    let l = d.layout()?;
    let plan = partops::create_plan(&l, size, offset, ptype, fs, label.as_deref(), letter);
    // minted now so the dry run shows the exact entry the apply would write
    let pid = win::new_guid()?;
    let id = d.identity();
    let plan_line = format!(
        "create disk {disk}: partition #{} {}, {} at {}, fs {}, label {}, letter {}",
        plan.slot
            .map(|s| s.to_string())
            .unwrap_or_else(|| "?".into()),
        plan.ptype.name(),
        mib(plan.length),
        plan.extent
            .map(|(s, _)| mib(s))
            .unwrap_or_else(|| "?".into()),
        plan.fs.name(),
        plan.label.as_deref().unwrap_or("(none)"),
        plan.letter.describe()
    );
    if json::enabled() {
        json::emit(&json::create_plan(disk, &plan, &pid, o.apply, &id));
    } else {
        println!("{plan_line}");
        println!("      id {pid}");
        print_checks(&plan.checks);
        print!("{}", id.render("target"));
    }
    if let Some(e) = first_fail(&plan.checks) {
        return Err(e);
    }
    if !o.apply {
        dry_run();
        return Ok(());
    }
    confirm::gate("partmove", &[("target", &id)], &[plan_line])?;
    drop(d);
    run_create(disk, &plan, &pid, id.removable)
}

/// Apply a create plan: write the GPT slot, wait for the volume Windows surfaces,
/// format it when the plan wants a filesystem, and sort out its drive letter.
fn run_create(
    disk: u32,
    plan: &partops::CreatePlan,
    pid: &guid::Guid,
    removable: bool,
) -> Result<(), String> {
    let d = Disk::open(disk, true)?;
    let e = plan
        .entry(d.sector_size(), *pid)
        .ok_or("plan has no extent")?;
    let np = win::NewPart {
        number: plan.slot.ok_or("plan has no slot")?,
        start: e.first_lba * d.sector_size(),
        length: plan.length,
        ptype: e.ptype,
        id: e.id,
        attrs: e.attrs,
    };
    let t0 = std::time::Instant::now();
    d.create_partition(&np)?;
    runlog::note(&[format!(
        "created partition #{}: {} {} bytes at {}",
        np.number, np.ptype, np.length, np.start
    )]);

    // partition arrival is asynchronous; MSR never gets a volume at all
    let dev = if plan.ptype.holds_fs() {
        win::wait_volume(disk, np.start)?
    } else {
        None
    };
    if let Some(name) = plan.fs.format_name() {
        let dev = dev
            .as_deref()
            .ok_or("partition created, but Windows never surfaced its volume")?;
        fmt::format(
            &fmt_root(dev),
            name,
            plan.label.as_deref(),
            true,
            removable,
            0,
            fmt_progress(),
        )?;
        if !json::enabled() {
            eprintln!();
        }
        runlog::note(&[format!("formatted {name}")]);
    }
    match plan.letter {
        partops::Letter::At(c) => {
            let dev = dev
                .as_deref()
                .ok_or("partition created, but Windows never surfaced its volume")?;
            win::assign_letter(dev, c)?;
            runlog::note(&[format!("letter {c}: assigned")]);
        }
        partops::Letter::Auto => {
            // automount usually beats us to it; assign the first free letter only when
            // nothing turned up (an unformatted volume gets one the same way). Types whose
            // GPT attributes say "no drive letter" (recovery) stay without one, and A:/B:
            // are skipped like Windows does.
            if let Some(dev) = dev.as_deref()
                && np.attrs & (1 << 63) == 0
                && win::volume_letters(dev).is_empty()
                && let Some(&c) = win::free_letters().iter().find(|&&c| c >= 'C')
            {
                win::assign_letter(dev, c)?;
                runlog::note(&[format!("letter {c}: assigned")]);
            }
        }
        partops::Letter::No => {}
    }
    done(t0);
    Ok(())
}

fn cmd_delete(args: &[String]) -> Result<(), String> {
    let (o, kv) = parse_opts(args)?;
    let pos: Vec<&String> = kv
        .iter()
        .filter(|(k, _)| k.is_empty())
        .map(|(_, v)| v)
        .collect();
    if pos.len() != 2 {
        return Err("need <disk#> <part#>".into());
    }
    let disk: u32 = pos[0].parse().map_err(|_| "bad disk number")?;
    let pnum: u32 = pos[1].parse().map_err(|_| "bad partition number")?;
    if json::enabled() && o.apply && !confirm::yes() {
        return Err("--json with --apply requires --yes (the GUI does the confirmation); nothing was written".into());
    }
    check_system_disk(disk, &o)?;

    let d = Disk::open(disk, false)?;
    let l = d.layout()?;
    let p = l
        .find_num(pnum)
        .ok_or(format!("partition {pnum} not found"))?
        .clone();
    let vols = win::volumes()?;
    let (st, mut checks) = part_status(&d, &p, &vols);
    checks.extend(partops::protect_checks(
        partops::Op::Delete,
        &p.ptype,
        &st,
        o.force_system,
    ));
    let id = d.identity();
    let plan_line = format!(
        "delete disk {disk}: partition #{pnum} ({}, {} at {})",
        p.ptype.type_name(),
        mib(p.length),
        mib(p.start)
    );
    if json::enabled() {
        json::emit(&json::delete_plan(disk, &p, &checks, o.apply, &id));
    } else {
        println!("{plan_line}");
        print_checks(&checks);
        print!("{}", id.render("target"));
    }
    if let Some(e) = first_fail(&checks) {
        return Err(e);
    }
    if !o.apply {
        dry_run();
        return Ok(());
    }
    confirm::gate(
        "partmove",
        &[("target", &id)],
        std::slice::from_ref(&plan_line),
    )?;
    drop(d);
    let t0 = std::time::Instant::now();
    let d = Disk::open(disk, true)?;
    if st.mounted {
        // the volume has to go down before its GPT entry; the handles lock_volume
        // stashes on the Disk keep it down through the write
        d.lock_volume(p.start, p.length)?;
    }
    d.delete_partition(&p.id)?;
    runlog::note(&[plan_line]);
    done(t0);
    Ok(())
}

fn cmd_format(args: &[String]) -> Result<(), String> {
    let (o, kv) = parse_opts(args)?;
    let pos: Vec<&String> = kv
        .iter()
        .filter(|(k, _)| k.is_empty())
        .map(|(_, v)| v)
        .collect();
    let get = |k: &str| kv.iter().find(|(key, _)| key == k).map(|(_, v)| v.as_str());
    let has = |k: &str| kv.iter().any(|(key, _)| key == k);
    if pos.len() != 2 {
        return Err("need <disk#> <part#> --fs ntfs|fat32|exfat".into());
    }
    let disk: u32 = pos[0].parse().map_err(|_| "bad disk number")?;
    let pnum: u32 = pos[1].parse().map_err(|_| "bad partition number")?;
    let fs = match get("--fs") {
        Some(f) => partops::Fs::parse(f).ok_or("bad --fs (want ntfs|fat32|exfat)")?,
        None => return Err("need --fs ntfs|fat32|exfat".into()),
    };
    if fs == partops::Fs::None {
        return Err("format needs a filesystem; 'none' is only for create".into());
    }
    let label = get("--label").map(str::to_string);
    let quick = match (has("--quick"), has("--full")) {
        (true, true) => return Err("give only one of --quick / --full".into()),
        (_, full) => !full,
    };
    if json::enabled() && o.apply && !confirm::yes() {
        return Err("--json with --apply requires --yes (the GUI does the confirmation); nothing was written".into());
    }
    check_system_disk(disk, &o)?;

    let d = Disk::open(disk, false)?;
    let l = d.layout()?;
    let p = l
        .find_num(pnum)
        .ok_or(format!("partition {pnum} not found"))?
        .clone();
    let vols = win::volumes()?;
    let (st, mut checks) = part_status(&d, &p, &vols);
    checks.extend(partops::protect_checks(
        partops::Op::Format,
        &p.ptype,
        &st,
        o.force_system,
    ));
    let vol = win::find_volume(&vols, disk, p.start).map(|v| v.dev.clone());
    let id = d.identity();
    let plan_line = format!(
        "format disk {disk}: partition #{pnum} ({}, {} at {}) -> {}{}",
        p.ptype.type_name(),
        mib(p.length),
        mib(p.start),
        fs.name(),
        if quick { " quick" } else { " full" }
    );
    if json::enabled() {
        json::emit(&json::format_plan(
            disk,
            &p,
            fs.name(),
            label.as_deref(),
            quick,
            &checks,
            o.apply,
            &id,
        ));
    } else {
        println!("{plan_line}");
        print_checks(&checks);
        print!("{}", id.render("target"));
    }
    if let Some(e) = first_fail(&checks) {
        return Err(e);
    }
    if !o.apply {
        dry_run();
        return Ok(());
    }
    confirm::gate(
        "partmove",
        &[("target", &id)],
        std::slice::from_ref(&plan_line),
    )?;
    drop(d);
    let vol = vol.ok_or("the partition's volume is gone")?;
    let t0 = std::time::Instant::now();
    fmt::format(
        &fmt_root(&vol),
        fs.format_name().unwrap(),
        label.as_deref(),
        quick,
        id.removable,
        0,
        fmt_progress(),
    )?;
    if !json::enabled() {
        eprintln!();
    }
    runlog::note(&[plan_line]);
    done(t0);
    Ok(())
}

/// `resize`: shrink or extend one NTFS partition in place. The plan is pure in
/// src/resize.rs; here are the host facts it cannot see (filesystem, BitLocker,
/// Windows' own shrink floor, hibernation), the limits in the dry run, and the
/// apply — a single Resize-Partition, the same op allocate's shrink/extend
/// steps use, which rewrites the GPT entry and the filesystem in one call.
/// One write, so no journal.
fn cmd_resize(args: &[String]) -> Result<(), String> {
    let (o, kv) = parse_opts(args)?;
    let pos: Vec<&String> = kv
        .iter()
        .filter(|(k, _)| k.is_empty())
        .map(|(_, v)| v)
        .collect();
    let get = |k: &str| kv.iter().find(|(key, _)| key == k).map(|(_, v)| v.as_str());
    if pos.len() != 2 {
        return Err(
            "need <disk#> <part#> (--size <n> | --by <+n|-n>); to grow a partition by taking space from a later one, use allocate"
                .into(),
        );
    }
    let disk: u32 = pos[0].parse().map_err(|_| "bad disk number")?;
    let pnum: u32 = pos[1].parse().map_err(|_| "bad partition number")?;
    // Ok = absolute --size, Err = signed --by delta
    let req = match (get("--size"), get("--by")) {
        (Some(v), None) => parse_size(v).filter(|v| *v >= 0).map(|v| Ok(v as u64)).ok_or("bad --size")?,
        (None, Some(v)) => parse_size(v).map(Err).ok_or("bad --by")?,
        _ => return Err("give exactly one of --size / --by".into()),
    };
    if json::enabled() && o.apply && !confirm::yes() {
        return Err("--json with --apply requires --yes (the GUI does the confirmation); nothing was written".into());
    }
    // an unfinished move / allocate owns the layout until it is resumed
    if o.journal.exists() {
        return Err(format!("journal {} exists: an earlier operation is unfinished, use `resume`", o.journal.display()));
    }
    check_system_disk(disk, &o)?;

    let d = Disk::open(disk, false)?;
    let l = d.layout()?;
    let p = l
        .find_num(pnum)
        .ok_or(format!("partition {pnum} not found"))?
        .clone();
    let new_len = match req {
        Ok(v) => v,
        Err(by) => p.length.checked_add_signed(by).ok_or("--by out of range")?,
    };
    let mut plan = resize::plan(&l, pnum, new_len);

    // host facts: the volume's filesystem, the first-sector BitLocker
    // signature, Windows' own floor/ceiling, hibernation when shrinking a
    // lettered volume (a shrink rearranges file data; an extend does not)
    let vols = win::volumes()?;
    let vol = win::find_volume(&vols, disk, p.start);
    let fs = vol.and_then(|v| win::volume_info(&v.dev)).map(|(_, fs)| fs);
    let bitlocker = {
        let mut b = [0u8; 512];
        Dev::read_at(&d, p.start, &mut b).map(|_| bitlocker::is_encrypted(&b))
    };
    let bde = match (&bitlocker, vol) {
        (Ok(true), Some(v)) => Some(bde_query(v)),
        _ => None,
    };
    // queried for a no-change request too: `--by 0` is the bounds probe the GUI
    // reads min_length / max_length from (Get-PartitionSupportedSize only reads)
    let supported = match fs.as_deref() {
        Some("NTFS") => Some(win::partition_supported_size(disk, pnum)),
        _ => None,
    };
    let mut hibernation = resize::Hibernation::Clear;
    if plan.dir == Some(resize::Dir::Shrink)
        && let Some(v) = vol
    {
        for letter in win::volume_letters(&v.dev) {
            match win::hibernation_active(&letter) {
                Ok(Some(true)) => {
                    hibernation = resize::Hibernation::Live(letter);
                    break;
                }
                Ok(_) => {}
                Err(_) => {
                    hibernation = resize::Hibernation::Unreadable(letter);
                    break;
                }
            }
        }
    }
    // when the request dips under Windows' online floor, diagnose which immovable
    // things hold it up (issue #13 stage A) — the queries only run on the failure path
    let blockers = match (plan.dir, &supported) {
        (Some(resize::Dir::Shrink), Some(Ok((min, _)))) if new_len < *min => {
            let sysdrive = win::system_drive().unwrap_or_else(|_| "C:".into());
            vol.map(|v| blocker_facts(v, &sysdrive))
        }
        _ => None,
    };
    let host = resize::Host { fs, bitlocker, bde, supported, hibernation, blockers };
    plan.checks.extend(resize::host_checks(&plan, &host, o.force_system));

    let (min_len, max_len) = match &host.supported {
        Some(Ok((min, max))) => (Some(*min), plan.max_len().min(*max)),
        _ => (None, plan.max_len()),
    };
    let plan_line = format!(
        "resize disk {disk}: {} #{pnum}: {} -> {}   (Resize-Partition)",
        plan.dir.map(|d| d.name()).unwrap_or("resize"),
        gib(p.length),
        gib(new_len)
    );
    let id = d.identity();
    if json::enabled() {
        json::emit(&json::resize_plan(disk, &p, &plan, min_len, max_len, o.apply, &id));
    } else {
        println!("{plan_line}");
        println!(
            "  limits: current {}, min {} (immovable files), max {} ({} free after)",
            gib(p.length),
            min_len.map(gib).unwrap_or_else(|| "?".into()),
            gib(max_len),
            gib(plan.free_after)
        );
        print_checks(&plan.checks);
        print!("{}", id.render("target"));
    }
    if let Some(e) = first_fail(&plan.checks) {
        return Err(e);
    }
    if !o.apply {
        dry_run();
        return Ok(());
    }
    confirm::gate("partmove", &[("target", &id)], std::slice::from_ref(&plan_line))?;
    drop(d);
    let t0 = std::time::Instant::now();
    // Resize-Partition needs no disk handle; the layout is re-read only to
    // re-resolve the partition by GUID and re-check the plan's assumptions
    let d = Disk::open(disk, false)?;
    let l = d.layout()?;
    if let Some(n) = resize::before_apply(&l, &plan)? {
        win::resize_partition(disk, n, plan.new_len)?;
        let now = d
            .layout()?
            .find_id(&plan.part_id)
            .map(|p| p.length)
            .ok_or("resize: partition gone")?;
        if now != plan.new_len {
            return Err(format!(
                "Resize-Partition returned but the partition reads back as {now} bytes, expected {}",
                plan.new_len
            ));
        }
    }
    runlog::note(&[plan_line]);
    done(t0);
    Ok(())
}

// ---- copy: one partition to free space on another disk ----

const RUN: u64 = 4 * MIB;

/// Where a copy reads from.
enum CopySrc {
    /// the source disk itself (a raw copy)
    Disk,
    /// a VSS snapshot device of the source's mounted NTFS volume
    Snap(win::RawVol),
}

/// One source partition's copy: extents from `src`, target ranges to blank, raw
/// extents from the source disk — the three lanes ssdclone's PartPlan has.
struct VolCopy {
    method: &'static str,
    src: CopySrc,
    extents: Vec<Extent>,
    zero: Vec<Extent>,
    raw_tail: Vec<Extent>,
    /// what `unstable_files` left out, for the plan output
    left_out: Vec<String>,
    /// the mounted NTFS volume to read from a snapshot, while it is not in a
    /// snapshot set yet
    volume: Option<String>,
    /// estimated copy bytes for a VSS copy before its snapshot exists
    est: Option<u64>,
}

/// One source partition's copy plan: the extent lanes the run copies, or — when
/// the source is a mounted NTFS and no snapshot exists yet — a placeholder that
/// names the volume in `volume` and estimates the copy from the live bitmap.
/// `dst_start` is the byte offset the partition gets on the target disk.
fn plan_volume(src: &Disk, sp: &copy::SrcPart, dst_start: u64, vss_on: bool, set: Option<&vss::SnapshotSet>) -> Result<VolCopy, String> {
    let ss = src.sector_size as u64;
    let raw = |method: &'static str| VolCopy {
        method,
        src: CopySrc::Disk,
        extents: Vec::new(),
        zero: Vec::new(),
        raw_tail: clone::whole(sp.length, RUN)
            .into_iter()
            .map(|(o, l)| Extent { src: sp.start + o, dst: dst_start + o, len: l })
            .collect(),
        left_out: Vec::new(),
        volume: None,
        est: None,
    };
    let boot = win::read_sector(src, sp.start, ss.max(512))?;
    let mounted = win::volume_at(src.number, sp.start)?;
    let Some(geom) = NtfsGeom::parse(&boot) else {
        return Ok(raw(if mounted.is_some() { "raw (mounted, not NTFS: copied live)" } else { "raw" }));
    };
    let Some(volume) = mounted.filter(|_| vss_on) else {
        return Ok(raw("raw (NTFS, no snapshot)"));
    };
    let Some(set) = set else {
        // pre-snapshot placeholder: name the volume, estimate the copy bytes from
        // the live bitmap (writes until the snapshot change the real number)
        let mut p = raw("NTFS via VSS, allocated clusters");
        p.volume = Some(volume.clone());
        if let Ok(snap) = win::RawVol::open(&volume)
            && let Ok((mut bitmap, clusters)) = snap.bitmap()
            && clusters <= geom.clusters()
            && clusters * geom.cluster_size <= sp.length
        {
            for (name, runs, zero) in win::unstable_files(&volume).unwrap_or_default() {
                clone::mark_runs(&mut bitmap, clusters, &runs, false);
                let bytes = runs.iter().map(|r| r.1).sum::<u64>() * geom.cluster_size;
                p.left_out.push(format!("{name} {}{}", gib(bytes), if zero { " (zeroed)" } else { "" }));
            }
            p.est = Some(clone::runs_from_bitmap(&bitmap, clusters, geom.cluster_size, u64::MAX).iter().map(|r| r.1).sum());
        }
        return Ok(p);
    };
    let dev = set.device(&volume).ok_or(format!("{volume}: not in the VSS snapshot set"))?;
    let snap = win::RawVol::open(dev)?;
    let (mut bitmap, clusters) = snap.bitmap()?;
    if clusters > geom.clusters() || clusters * geom.cluster_size > sp.length {
        return Err(format!("{volume}: bitmap covers {clusters} clusters, boot sector says {}", geom.clusters()));
    }
    let mut zero_map = vec![0u8; bitmap.len()];
    let mut left_out = Vec::new();
    for (name, runs, zero) in win::unstable_files(dev)? {
        clone::mark_runs(&mut bitmap, clusters, &runs, false);
        if zero {
            clone::mark_runs(&mut zero_map, clusters, &runs, true);
        }
        let bytes = runs.iter().map(|r| r.1).sum::<u64>() * geom.cluster_size;
        left_out.push(format!("{name} {}{}", gib(bytes), if zero { " (zeroed)" } else { "" }));
    }
    let to_extents = |map: &[u8]| -> Vec<Extent> {
        clone::runs_from_bitmap(map, clusters, geom.cluster_size, RUN)
            .into_iter()
            .map(|(o, l)| Extent { src: o, dst: dst_start + o, len: l })
            .collect()
    };
    // past the last cluster: the backup boot sector (static, read from the disk itself)
    let tail = clusters * geom.cluster_size;
    let raw_tail = clone::whole(sp.length - tail, RUN)
        .into_iter()
        .map(|(o, l)| Extent { src: sp.start + tail + o, dst: dst_start + tail + o, len: l })
        .collect();
    Ok(VolCopy {
        method: "NTFS via VSS, allocated clusters",
        src: CopySrc::Snap(snap),
        extents: to_extents(&bitmap),
        zero: to_extents(&zero_map),
        raw_tail,
        left_out,
        volume: None,
        est: None,
    })
}

/// `partmove copy <src-disk#> <part#> <dst-disk#>`: one partition onto free space
/// of another GPT disk. The data lands first and is verified; the GPT entry is
/// the last write, so an interrupted run leaves at most unallocated garbage —
/// re-running overwrites it.
fn cmd_copy(args: &[String]) -> Result<(), String> {
    let (o, kv) = parse_opts(args)?;
    let pos: Vec<&String> = kv
        .iter()
        .filter(|(k, _)| k.is_empty())
        .map(|(_, v)| v)
        .collect();
    let get = |k: &str| kv.iter().find(|(key, _)| key == k).map(|(_, v)| v.as_str());
    let has = |k: &str| kv.iter().any(|(key, _)| key == k);
    if pos.len() != 3 {
        return Err("need <src-disk#> <part#> <dst-disk#> [--offset <o>] [--size <n>]".into());
    }
    let src_disk: u32 = pos[0].parse().map_err(|_| "bad disk number")?;
    let pnum: u32 = pos[1].parse().map_err(|_| "bad partition number")?;
    let dst_disk: u32 = pos[2].parse().map_err(|_| "bad disk number")?;
    let offset = match get("--offset") {
        Some(v) => Some(parse_size(v).filter(|v| *v >= 0).ok_or("bad --offset")? as u64),
        None => None,
    };
    let size = match get("--size") {
        Some(v) => Some(parse_size(v).filter(|v| *v >= 0).ok_or("bad --size")? as u64),
        None => None,
    };
    let letter = match (get("--letter"), has("--no-letter")) {
        (Some(_), true) => return Err("give only one of --letter / --no-letter".into()),
        (Some(v), false) => {
            let l = pagefile::parse_letter(v).ok_or("bad --letter (want e.g. --letter R)")?;
            partops::Letter::At(l.chars().next().unwrap())
        }
        // a copy takes no letter unless asked (automount is kept off in the entry)
        (None, _) => partops::Letter::No,
    };
    if let partops::Letter::At(c) = letter
        && !win::free_letters().contains(&c.to_ascii_uppercase())
    {
        return Err(format!("{c}: is in use by another volume"));
    }
    let vss_on = !has("--no-vss");
    let verify = !has("--no-verify");
    let strict = has("--strict-writers");
    if json::enabled() && o.apply && !confirm::yes() {
        return Err("--json with --apply requires --yes (the GUI does the confirmation); nothing was written".into());
    }
    // an unfinished move / allocate owns the layout until it is resumed
    if o.journal.exists() {
        return Err(format!("journal {} exists: an earlier operation is unfinished, use `resume`", o.journal.display()));
    }
    // only the target side needs the flag; the source is read-only (copying the
    // running Windows' partition is the point of the VSS path)
    check_system_disk(dst_disk, &o)?;

    let src = Disk::open(src_disk, false)?; // read-only: the source is never written
    let dst = Disk::open(dst_disk, false)?;
    // basic GPT on both ends (no MBR, dynamic or Storage Spaces)
    src.check_source()?;
    dst.check_source()?;
    let ss = src.sector_size as u64;

    // the source partition, with its GPT attributes (engine::Layout drops them)
    let raw = src.full_layout()?;
    let sp = raw
        .parts
        .iter()
        .find(|p| p.number == pnum)
        .map(|p| copy::SrcPart {
            number: p.number,
            start: p.start,
            length: p.length,
            ptype: p.ptype,
            id: p.id,
            attrs: p.attrs,
        })
        .ok_or(format!("partition {pnum} not found"))?;
    // host facts: the first sector's BitLocker signature and filesystem
    let boot = win::read_sector(&src, sp.start, ss.max(512))?;
    let host = copy::Host {
        bitlocker: bitlocker::is_encrypted(&boot),
        ntfs: NtfsGeom::parse(&boot).is_some(),
        src_sector: ss,
        dst_sector: dst.sector_size as u64,
    };
    let dl = dst.layout()?;
    let plan = copy::plan(src_disk, &sp, dst_disk, &dl, size, offset, letter, &host);
    // minted now so the dry run shows the exact entry the apply would write
    let pid = win::new_guid()?;

    // the copy method for the plan: a VSS copy is estimated from the live bitmap
    // (its snapshot does not exist until the gate has passed)
    let mut vp = match plan.extent {
        Some((dst_start, _)) => Some(plan_volume(&src, &sp, dst_start, vss_on, None)?),
        None => None,
    };
    let (method, kind, bytes) = vp
        .as_ref()
        .map(|p| {
            let kind = if p.volume.is_some() || matches!(p.src, CopySrc::Snap(_)) { "vss" } else { "raw" };
            let bytes = if kind == "raw" { Some(p.raw_tail.iter().map(|x| x.len).sum()) } else { p.est };
            (p.method, kind, bytes)
        })
        .unwrap_or(("unknown", "raw", None));

    let (src_id, dst_id) = (src.identity(), dst.identity());
    let plan_line = format!(
        "copy disk {src_disk} #{}: {} {} -> disk {dst_disk} #{} {} at {}, {}, letter {}",
        sp.number,
        sp.ptype.type_name(),
        gib(sp.length),
        plan.slot.map(|s| s.to_string()).unwrap_or_else(|| "?".into()),
        mib(plan.length),
        plan.extent.map(|(s, _)| mib(s)).unwrap_or_else(|| "?".into()),
        method,
        plan.letter.describe()
    );
    if json::enabled() {
        // the identities go out in the plan event; the human block still helps on stderr
        eprintln!("{}", src_id.summary("source"));
        eprint!("{}", dst_id.render("target"));
        json::emit(&json::copy_plan(
            &src_id,
            &dst_id,
            &plan,
            &pid,
            vss_on,
            verify,
            method,
            kind,
            bytes,
            &vp.as_ref().map(|p| p.left_out.clone()).unwrap_or_default(),
            o.apply,
        ));
    } else {
        println!("{plan_line}");
        println!("      new id {pid} (the source's {} is not reused)", sp.id);
        if let Some(p) = &vp
            && !p.left_out.is_empty()
        {
            println!("        not copied (not frozen by VSS): {}", p.left_out.join(", "));
        }
        print_checks(&plan.checks);
        println!("{}", src_id.summary("source"));
        print!("{}", dst_id.render("target"));
    }
    if let Some(e) = first_fail(&plan.checks) {
        return Err(e);
    }
    if !o.apply {
        dry_run();
        return Ok(());
    }
    confirm::gate("partmove", &[("source", &src_id), ("target", &dst_id)], std::slice::from_ref(&plan_line))?;
    let t0 = std::time::Instant::now();
    win::enable_backup_privilege(); // to list the snapshots' System Volume Information
    let dst_w = Disk::open(dst_disk, true)?;
    // the layout is re-read to prove the plan's assumptions still hold: the
    // extent must still be free and the slot still open
    {
        let now = dst_w.layout()?;
        let again = copy::plan(src_disk, &sp, dst_disk, &now, size, offset, letter, &host);
        if !again.ok() || again.extent != plan.extent || again.slot != plan.slot {
            return Err("the target's layout changed since the plan; re-run".into());
        }
    }
    let (dst_start, _) = plan.extent.ok_or("plan has no extent")?;
    let e = plan.entry(ss, pid).ok_or("plan has no extent")?;
    // snapshot the mounted NTFS source (after the gate, like ssdclone: a refused
    // prompt leaves nothing behind), then plan the real extents from it
    let mut set = None;
    if let Some(p) = &vp
        && let Some(volume) = p.volume.clone()
    {
        let s = set.insert(vss::snapshot_set(&[volume], strict)?);
        vp = Some(plan_volume(&src, &sp, dst_start, vss_on, Some(s))?);
    }
    let vp = vp.ok_or("plan has no extent")?;

    // CopyData: snapshot clusters (or the raw disk), the ranges to blank, the raw tail
    let mut buf = win::AlignedBuf::new(RUN as usize);
    let mut vbuf = win::AlignedBuf::new(RUN as usize);
    let total: u64 = vp.extents.iter().chain(&vp.zero).chain(&vp.raw_tail).map(|x| x.len).sum();
    let t = std::time::Instant::now();
    let mut last_emit: Option<std::time::Instant> = None;
    let mut prog = |done: u64| {
        if json::enabled() {
            // ~4 progress events per second per the protocol, plus the final 100 % one
            if done == total || last_emit.is_none_or(|x| x.elapsed().as_millis() >= 250) {
                last_emit = Some(std::time::Instant::now());
                let rate = (done as f64 / t.elapsed().as_secs_f64().max(0.001)) as u64;
                json::emit(&json::clone_progress(sp.number, done, total, done, total, rate));
            }
        } else {
            let rate = done as f64 / MIB as f64 / t.elapsed().as_secs_f64().max(0.001);
            eprint!("\r  {} copied, {rate:.0} MiB/s   ", gib(done));
        }
    };
    {
        let mut parts: Vec<(&dyn clone::ReadAt, &[Extent])> = Vec::new();
        if let CopySrc::Snap(s) = &vp.src {
            parts.push((s, &vp.extents));
        }
        parts.push((&clone::Zeros, &vp.zero));
        parts.push((&src, &vp.raw_tail));
        let mut done = 0;
        for (from, extents) in parts {
            let base = done;
            done += clone::copy_extents(from, &dst_w, extents, buf.as_mut(), vbuf.as_mut(), verify, &mut |n| prog(base + n))?;
        }
    }
    // FixHidden: the partition sits at a new offset, so its NTFS boot sectors
    // point "hidden sectors" at the new start LBA
    if plan.ntfs {
        win::fix_hidden_sectors(&dst_w, &e, ss)?;
    }
    if json::enabled() {
        json::emit(&json::partition_done(sp.number, verify));
    } else {
        eprintln!("\r  {} done{}                              ", gib(total), if verify { ", verified" } else { "" });
    }
    drop(vp); // close the snapshot device before the set is released
    if let Some(s) = set {
        match s.complete() {
            Ok(writers) => writers.iter().filter(|w| !w.ok()).for_each(|w| json::warn(&format!("VSS writer {w}"))),
            Err(e) => json::warn(&e),
        }
    }

    // Publish: the commit point — the GPT entry lands only now. A grown copy is
    // published at the source length first: Resize-Partition then grows the
    // partition and the NTFS together (it refuses a partition already that size)
    let np = win::NewPart {
        number: e.index + 1,
        start: e.first_lba * ss,
        length: if plan.grow_fs() { plan.src.length } else { plan.length },
        ptype: e.ptype,
        id: e.id,
        attrs: e.attrs,
    };
    dst_w.create_partition(&np)?;
    runlog::note(&[plan_line, format!("created partition #{}: {} {} bytes at {}", np.number, np.ptype, np.length, np.start)]);

    // after publish: extend the filesystem when the partition is bigger, then the letter
    if plan.grow_fs() || matches!(plan.letter, partops::Letter::At(_)) {
        let dev = win::wait_volume(dst_disk, np.start)?
            .ok_or("partition written, but Windows never surfaced its volume (extend the NTFS / assign the letter later)")?;
        if plan.grow_fs() {
            // published at the source length; Resize-Partition grows the partition
            // and the copied NTFS (boot sector total sectors) to the planned length
            win::resize_partition(dst_disk, np.number, plan.length)?;
            let b = win::read_sector(&dst_w, np.start, ss.max(512))?;
            let g = NtfsGeom::parse(&b).ok_or("partition written, but the copied NTFS does not read back")?;
            if g.total_sectors * g.bytes_per_sector + g.bytes_per_sector < plan.length {
                return Err(format!(
                    "partition written, but the NTFS did not extend (extend it later: Resize-Partition -DiskNumber {dst_disk} -PartitionNumber {})",
                    np.number
                ));
            }
            runlog::note(&[format!("extended NTFS to {} bytes", plan.length)]);
        }
        if let partops::Letter::At(c) = plan.letter {
            win::assign_letter(&dev, c)?;
            runlog::note(&[format!("letter {c}: assigned")]);
        }
    }
    if json::enabled() {
        json::emit(&json::copy_done(t0.elapsed().as_secs()));
    } else {
        println!("done in {}s", t0.elapsed().as_secs());
    }
    Ok(())
}

// ---- backup / restore / image-info (#85) ----
// `backup <disk#> <part#> --to <image> [--compress]`: one NTFS partition's used
// clusters (a mounted source through a VSS snapshot — the running C: included —
// else a raw $Bitmap walk) into a .pmimg file: head + extent table + body +
// SHA-256 trailer. Written to <image>.tmp, re-read + verified, then a durable
// rename — the same .tmp/verify/rename commit as a journal or the media payloads.
// `restore <image> <disk#> (--part <n> | --new)`: the image's extents land in a
// new partition (copy's publish order: data first, GPT entry last) or overwrite
// an existing partition under delete/format's protection rules; the image's
// SHA-256 is verified before any byte is written.
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};

/// One extent of a backup image: partition-relative range plus which reader
/// its bytes come from (the VSS snapshot of a mounted NTFS, the source disk
/// itself for the static tail, or zeros for an unfrozen unstable file).
struct ImgExt {
    off: u64,
    len: u64,
    stored: u64,
    src: ImgSrc,
}

#[derive(Clone, Copy, PartialEq)]
enum ImgSrc {
    /// read from the VSS snapshot device (partition-relative)
    Snap,
    /// read from the source disk at part_start + off
    Disk,
    /// no bytes stored — a zero-fill extent on restore
    Zero,
}

/// No usable bitmap means one whole-partition copy, including the boot
/// sector at the end. Only a bitmap-based copy needs a separate tail.
fn raw_image_extents(length: u64, clusters: u64, cs: u64, bitmap: Option<(Vec<u8>, u64)>) -> Vec<ImgExt> {
    let mut out = Vec::new();
    let mut tail = 0;
    if let Some((map, n)) = bitmap
        && n == clusters && n.div_ceil(8) <= map.len() as u64
        && let Some(end) = n.checked_mul(cs).filter(|&end| end <= length)
    {
        out.extend(clone::runs_from_bitmap(&map, n, cs, RUN).into_iter()
            .map(|(off, len)| ImgExt { off, len, stored: 0, src: ImgSrc::Disk }));
        tail = end;
    }
    out.extend(clone::whole(length - tail, RUN).into_iter()
        .map(|(off, len)| ImgExt { off: tail + off, len, stored: 0, src: ImgSrc::Disk }));
    out
}

/// The image extents for a source partition. `snap` is the VSS snapshot device
/// of the mounted volume (None pre-snapshot — then only the estimate is
/// meaningful) or the marker to use the raw-disk bitmap. `left_out` names the
/// unstable files excluded, for the plan text.
fn backup_extents(
    src: &Disk,
    sp: &copy::SrcPart,
    ss: u64,
    geom: &NtfsGeom,
    snap: Option<(&win::RawVol, &str)>,
    raw_bitmap: bool,
    left_out: &mut Vec<String>,
) -> Result<Vec<ImgExt>, String> {
    let clusters = geom.clusters();
    let cs = geom.cluster_size;
    let Some((snap, dev)) = snap else {
        let bitmap = if raw_bitmap {
            let mut rd = |off: u64, buf: &mut [u8]| clone::ReadAt::read_at(src, sp.start + off, buf);
            ntfs::raw_bitmap(&mut rd, ss)?
        } else {
            None
        };
        return Ok(raw_image_extents(sp.length, clusters, cs, bitmap));
    };
    let (mut bitmap, bclusters) = snap.bitmap()?;
    if bclusters > clusters || bclusters.div_ceil(8) > bitmap.len() as u64 {
        return Err(format!("snapshot bitmap covers {bclusters} clusters, boot sector says {clusters}"));
    }
    let tail = clusters.checked_mul(cs).filter(|&end| end <= sp.length).ok_or("NTFS extends past partition")?;
    let mk = |map: &[u8], tag: ImgSrc| -> Vec<ImgExt> {
        clone::runs_from_bitmap(map, bclusters, cs, RUN)
            .into_iter()
            .map(|(o, l)| ImgExt { off: o, len: l, stored: 0, src: tag })
            .collect()
    };
    let mut zero_map = vec![0u8; bitmap.len()];
    for (name, runs, zero) in win::unstable_files(dev)? {
        clone::mark_runs(&mut bitmap, bclusters, &runs, false);
        if zero {
            clone::mark_runs(&mut zero_map, bclusters, &runs, true);
        }
        let bytes = runs.iter().map(|r| r.1).sum::<u64>() * cs;
        left_out.push(format!("{name} {}{}", gib(bytes), if zero { " (zeroed)" } else { "" }));
    }
    let mut out = mk(&bitmap, ImgSrc::Snap);
    out.extend(mk(&zero_map, ImgSrc::Zero));
    out.extend(clone::whole(sp.length - tail, RUN).into_iter()
        .map(|(off, len)| ImgExt { off: tail + off, len, stored: 0, src: ImgSrc::Disk }));
    out.sort_by_key(|e| e.off);
    Ok(out)
}

/// Streamed `image::verify_file` over an open image file.
fn img_read(f: &mut std::fs::File) -> impl FnMut(u64, &mut [u8]) -> Result<(), String> + '_ {
    move |off: u64, buf: &mut [u8]| -> Result<(), String> {
        f.seek(SeekFrom::Start(off))
            .and_then(|_| f.read_exact(buf))
            .map_err(|e| format!("image read: {e}"))
    }
}

/// Open + structurally parse one image file (cheap — the trailer is read, not
/// proven; apply re-verifies every member before writing).
fn parse_image_file(p: &std::path::Path) -> Result<image::Image, String> {
    let mut f = std::fs::File::open(p).map_err(|e| format!("{}: {e}", p.display()))?;
    let len = f.metadata().map_err(|e| format!("{}: {e}", p.display()))?.len();
    image::parse_image(&mut img_read(&mut f), len).map_err(|e| format!("{}: {e}", p.display()))
}

/// Walk an incremental image's recorded base links back to its full root: the
/// tip's own link is the explicit `--base` when given, else the file name the
/// image recorded; deeper links always resolve the recorded name inside the
/// child's own folder. Returns the chain oldest-first, tip last — parsed, not
/// yet proven (apply re-verifies every member before writing a byte).
fn resolve_chain(tip_path: &std::path::Path, base_override: Option<&str>) -> Result<Vec<(PathBuf, image::Image)>, String> {
    let mut out: Vec<(PathBuf, image::Image)> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut cur_path = tip_path.to_path_buf();
    loop {
        let img = parse_image_file(&cur_path)?;
        if !seen.insert(img.trailer) {
            return Err("the base chain loops on itself".into());
        }
        let incremental = img.is_incremental();
        out.push((cur_path.clone(), img));
        if !incremental {
            break; // reached the chain's full root
        }
        let img = &out.last().unwrap().1;
        let h2 = img.h2.as_ref().ok_or("an incremental image without a version-2 head")?;
        let parent_path = if let (1, Some(bo)) = (out.len(), base_override) {
            PathBuf::from(bo)
        } else {
            let name = String::from_utf8(h2.name.clone()).map_err(|_| format!("{}: recorded base name is not UTF-8", cur_path.display()))?;
            if name.is_empty() || std::path::Path::new(&name).file_name().and_then(|s| s.to_str()) != Some(name.as_str()) {
                return Err(format!("{}: recorded base name {name:?} is not a plain file name", cur_path.display()));
            }
            cur_path.parent().map(|d| d.join(&name)).unwrap_or_else(|| PathBuf::from(&name))
        };
        let parent = parse_image_file(&parent_path)?;
        if !image::same_source(&img.head, &parent.head) {
            return Err(format!("{}: a different partition or geometry than {}", parent_path.display(), cur_path.display()));
        }
        if !image::link_ok(img, &parent) {
            return Err(format!("{}: not the recorded base of {} (id or trailer-hash mismatch)", parent_path.display(), cur_path.display()));
        }
        cur_path = parent_path;
    }
    out.reverse();
    Ok(out)
}

/// `backup_used_estimate`'s result: (method label, used bytes, run count,
/// unstable files left out).
type UsedEst = (&'static str, Option<u64>, Option<u64>, Vec<String>);

/// The plan-time used-bytes estimate for a backup: a mounted NTFS is estimated
/// from its live volume bitmap minus unstable files (the real extent list is
/// computed after the gate, from the snapshot itself); an unmounted NTFS from
/// its raw $Bitmap; anything else counts as the whole partition (the checks
/// refuse it anyway). `schedule run` shares this so its space check matches.
fn backup_used_estimate(
    src: &Disk,
    sp: &copy::SrcPart,
    ss: u64,
    geom: &Option<NtfsGeom>,
    mounted: &Option<String>,
) -> Result<UsedEst, String> {
    let mut left_out = Vec::new();
    let (mut used_est, mut n_est) = (None, None);
    let mut method = "raw";
    if let (Some(g), Some(m)) = (geom, mounted) {
        method = "NTFS via VSS, allocated clusters";
        if let Ok(snapvol) = win::RawVol::open(m)
            && let Ok((mut bitmap, bclusters)) = snapvol.bitmap()
            && bclusters <= g.clusters()
            && bclusters * g.cluster_size <= sp.length
        {
            for (name, runs, zero) in win::unstable_files(m).unwrap_or_default() {
                clone::mark_runs(&mut bitmap, bclusters, &runs, false);
                let bytes = runs.iter().map(|r| r.1).sum::<u64>() * g.cluster_size;
                left_out.push(format!("{name} {}{}", gib(bytes), if zero { " (zeroed)" } else { "" }));
            }
            let runs = clone::runs_from_bitmap(&bitmap, bclusters, g.cluster_size, RUN);
            used_est = Some(runs.iter().map(|r| r.1).sum());
            n_est = Some((runs.len() + clone::whole(sp.length - bclusters * g.cluster_size, RUN).len()) as u64);
        }
    } else if let Some(g) = geom {
        method = "NTFS raw bitmap, allocated clusters";
        let exts = backup_extents(src, sp, ss, g, None, true, &mut left_out)?;
        used_est = Some(exts.iter().map(|e| e.len).sum());
        n_est = Some(exts.len() as u64);
    }
    Ok((method, used_est, n_est, left_out))
}

/// Keep the complete dependency chain open without delete/write sharing
/// through publication. This also protects aliases during the final rename.
fn backup_base(base: &str, output: &Path) -> Result<(image::Image, Vec<std::fs::File>), String> {
    use std::os::windows::fs::OpenOptionsExt;
    let out = match output.canonicalize() {
        Ok(path) => Some(path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("{}: {e}", output.display())),
    };
    let mut chain = resolve_chain(Path::new(base), None)?;
    let mut guards = Vec::new();
    for (path, img) in &chain {
        let mut f = std::fs::OpenOptions::new().read(true).share_mode(1) // FILE_SHARE_READ
            .open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let real = path.canonicalize().map_err(|e| format!("{}: {e}", path.display()))?;
        if out.as_ref().is_some_and(|p| p.as_os_str().eq_ignore_ascii_case(real.as_os_str())) {
            return Err(format!("{}: {}", path.display(), tl("出力先がベースまたはその祖先です", "output would overwrite the base or an ancestor")));
        }
        // Check that the handle still refers to the chain we just resolved.
        let len = f.metadata().map_err(|e| e.to_string())?.len();
        if image::parse_image(&mut img_read(&mut f), len)?.trailer != img.trailer {
            return Err(format!("{} changed while opening the backup chain", path.display()));
        }
        guards.push(f);
    }
    Ok((chain.pop().unwrap().1, guards))
}

fn new_image_temp(path: &Path) -> Result<std::fs::File, String> {
    std::fs::OpenOptions::new().read(true).write(true).create_new(true).open(path)
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// `partmove backup`: the checks/plan, then a VSS (or raw-bitmap) read of the
/// used clusters into the image file. The source is opened read-only and is
/// never written.
fn cmd_backup(args: &[String]) -> Result<(), String> {
    let (o, kv) = parse_opts(args)?;
    let pos: Vec<&String> = kv.iter().filter(|(k, _)| k.is_empty()).map(|(_, v)| v).collect();
    let get = |k: &str| kv.iter().find(|(key, _)| key == k).map(|(_, v)| v.as_str());
    let has = |k: &str| kv.iter().any(|(key, _)| key == k);
    if pos.len() != 2 {
        return Err("need <disk#> <part#> --to <image-file> [--compress] [--base <earlier-image>]".into());
    }
    let disk: u32 = pos[0].parse().map_err(|_| "bad disk number")?;
    let pnum: u32 = pos[1].parse().map_err(|_| "bad partition number")?;
    let file = get("--to").ok_or("need --to <image-file>")?;
    let compress = has("--compress");
    let strict = has("--strict-writers");
    let base_file = get("--base");
    if json::enabled() && o.apply && !confirm::yes() {
        return Err("--json with --apply requires --yes (the GUI does the confirmation); nothing was written".into());
    }

    let src = Disk::open(disk, false)?; // read-only: the source is never written
    src.check_source()?;
    let ss = src.sector_size as u64;
    let raw = src.full_layout()?;
    let rp = raw.parts.iter().find(|p| p.number == pnum).ok_or(format!("partition {pnum} not found"))?;
    let sp = copy::SrcPart {
        number: rp.number, start: rp.start, length: rp.length,
        ptype: rp.ptype, id: rp.id, attrs: rp.attrs,
    };
    let l = src.layout()?;
    let ep = l.find_num(pnum).ok_or(format!("partition {pnum} not found"))?.clone();
    let boot = win::read_sector(&src, sp.start, ss.max(512))?;
    let geom = NtfsGeom::parse(&boot);
    let mounted = win::volume_at(disk, sp.start)?;
    // the image file: resolve its volume for the on-source + free-space checks
    let fpath = PathBuf::from(file);
    let dest_vol = win::volume_of_path(&fpath).map_err(|e| format!("output {file}: {e}"))?;
    let dest_free = win::volume_space(&dest_vol).map(|(_, f)| f);
    let out_on_source = mounted.as_deref() == Some(dest_vol.as_str());

    // the method string + estimate come from the shared estimator
    let (method, used_est, n_est, mut left_out) = backup_used_estimate(&src, &sp, ss, &geom, &mounted)?;
    let bs = image::block_size(geom.map(|g| g.cluster_size).unwrap_or(ss));
    let est = image::estimate(used_est.unwrap_or(sp.length), n_est.unwrap_or(sp.length.div_ceil(RUN)), compress, bs, sp.length);
    let facts = image::SrcFacts {
        ntfs: geom.is_some(),
        moving: sp.ptype == guid::MOVING,
        bitlocker: bitlocker::is_encrypted(&boot),
        out_on_source,
        dest_free,
        est,
    };
    let mut checks = image::backup_checks(pnum, &facts);
    // --base: the plan only probes the named image's structure; the apply pass
    // proves it fully before the new link is written
    if let Some(bf) = base_file {
        let probe_head = image::Head {
            version: image::VERSION, compressed: false, incremental: false,
            sector_size: ss,
            bps: geom.map(|g| g.bytes_per_sector).unwrap_or(0),
            cluster: geom.map(|g| g.cluster_size).unwrap_or(0),
            total_sectors: geom.map(|g| g.total_sectors).unwrap_or(0),
            disk_guid: raw.disk_guid, part_guid: sp.id, ptype: sp.ptype, attrs: sp.attrs,
            part_length: sp.length, data_bytes: 0,
        };
        let row = backup_base(bf, &fpath).and_then(|(bi, _)| {
            if image::same_source(&bi.head, &probe_head) { Ok(bi) } else { Err(tl("別のパーティションかジオメトリが違います", "a different partition or different geometry").to_string()) }
        });
        match row {
            Ok(bi) => {
                let kind = if bi.is_incremental() { tl("増分", "incremental") } else { tl("全量", "full") };
                let nblocks = bi.h2.as_ref().map(|h| h.num_blocks).unwrap_or_else(|| image::num_blocks(bi.head.part_length, bs));
                checks.push(alloc::Check::new("base", alloc::Status::Ok, tl("ベースイメージ", "Base image"), tr!("{kind}、{nblocks} ブロック", "{kind} image, {nblocks} blocks")));
            }
            Err(e) => checks.push(
                alloc::Check::new("base", alloc::Status::Fail, tl("ベースイメージ", "Base image"), e)
                    .fix(tl("同じパーティションの既存イメージを --base に指定してください", "--base needs an existing image of this same partition")),
            ),
        }
    }
    let src_id = src.identity();
    let plan_line = format!(
        "backup disk {disk} #{}: {} {} -> {file} ({}, ~{})",
        sp.number, sp.ptype.type_name(), gib(sp.length), method, partops::mib(est)
    );
    if json::enabled() {
        json::emit(&json::backup_plan(&src_id, disk, &ep, file, compress, est, used_est, method, &left_out, &checks, o.apply, base_file));
    } else {
        println!("{plan_line}");
        if !left_out.is_empty() {
            println!("        not imaged (not frozen by VSS): {}", left_out.join(", "));
        }
        print_checks(&checks);
        println!("{}", src_id.summary("source"));
    }
    if let Some(e) = first_fail(&checks) {
        return Err(e);
    }
    if !o.apply {
        dry_run();
        return Ok(());
    }
    confirm::gate("partmove", &[("source", &src_id)], std::slice::from_ref(&plan_line))?;
    let t0 = std::time::Instant::now();
    let (flen, total) = backup_apply(&src, &sp, geom, mounted, compress, strict, file, base_file, raw.disk_guid, pnum, &mut left_out, None)?;
    runlog::note(&[plan_line, format!("wrote {flen} bytes image to {file}")]);
    if json::enabled() {
        json::emit(&json::backup_done(t0.elapsed().as_secs(), flen, file));
    } else {
        println!("\r  {} -> {file} done in {}s                              ", gib(total), t0.elapsed().as_secs());
    }
    Ok(())
}

/// A scheduled run's re-check of its destination, on the new image file's handle.
type Recheck<'a> = &'a dyn Fn(&std::fs::File) -> Result<(), String>;

/// The apply half of `backup` and `schedule run`: snapshot (or raw-bitmap) the
/// source's extents, diff them against a proven `--base` when the new image is
/// an incremental, write the whole image to `<file>.tmp`, re-read and verify it,
/// and only then durably rename it over `file`. Returns (image file bytes,
/// stored data bytes). Checks and the confirmation gate are the caller's.
/// `sched` is a scheduled run's: the `.tmp` is born SYSTEM/Administrators-only,
/// and the callback re-proves the destination on the new file's handle before
/// its first byte (the snapshot and an incremental's hash pass can take minutes
/// after the caller's checks).
#[allow(clippy::too_many_arguments)]
fn backup_apply(
    src: &Disk,
    sp: &copy::SrcPart,
    geom: Option<NtfsGeom>,
    mounted: Option<String>,
    compress: bool,
    strict: bool,
    file: &str,
    base_file: Option<&str>,
    disk_guid: guid::Guid,
    pnum: u32,
    left_out: &mut Vec<String>,
    sched: Option<Recheck<'_>>,
) -> Result<(u64, u64), String> {
    let protect = sched.is_some();
    let ss = src.sector_size as u64;
    let bs = image::block_size(geom.map(|g| g.cluster_size).unwrap_or(ss));
    win::enable_backup_privilege(); // to list the snapshots' System Volume Information

    // snapshot the mounted NTFS source (after the gate, like ssdclone: a refused
    // prompt leaves nothing behind), then plan the real extents from it
    let mut set = None;
    let mut snap: Option<(win::RawVol, String)> = None;
    if geom.is_some() && mounted.is_some() {
        let volume = mounted.clone().unwrap();
        set = Some(vss::snapshot_set(std::slice::from_ref(&volume), strict)?);
        let dev = set.as_ref().unwrap().device(&volume)
            .ok_or(format!("{volume}: not in the VSS snapshot set"))?
            .to_string();
        snap = Some((win::RawVol::open(&dev)?, dev));
    }
    let mut exts = backup_extents(src, sp, ss, geom.as_ref().unwrap_or(&NtfsGeom {
        bytes_per_sector: ss, cluster_size: ss, total_sectors: sp.length / ss,
    }), snap.as_ref().map(|(v, d)| (v, d.as_str())), mounted.is_none() && geom.is_some(), left_out)?;

    // the map geometry: fixed-size blocks of stored semantics, one SHA-256
    // each, so the next incremental can diff without reading the base's bytes
    let nb = image::num_blocks(sp.length, bs);
    let mut buf = win::AlignedBuf::new(RUN as usize);

    // --base: prove the base whole before it anchors the new link. A version-2
    // base carries its map; a version-1 base's is re-derived from the stored
    // extents — either way the diff below never reads the base's bytes again.
    let mut base_map: Option<image::BlockMap> = None;
    let mut base_id = guid::Guid([0; 16]);
    let mut base_sha = [0u8; 32];
    let mut base_name = Vec::new();
    let mut base_guards = Vec::new();
    if let Some(bf) = base_file {
        let (tip, guards) = backup_base(bf, Path::new(file))?;
        base_guards = guards;
        let bfile = base_guards.last_mut().unwrap();
        if tip.head.disk_guid != disk_guid || tip.head.part_guid != sp.id || tip.head.part_length != sp.length {
            return Err("base no longer matches the source partition".into());
        }
        let blen = bfile.metadata().map_err(|e| format!("base {bf}: {e}"))?.len();
        let bi = image::verify_file(&mut img_read(bfile), blen).map_err(|e| format!("base {bf}: {e}"))?;
        base_map = Some(match &bi.map {
            Some(m) => m.clone(),
            None => image::map_from_extents(&mut img_read(bfile), &bi.exts, &|i| bi.extent_pos(i), bi.head.compressed, bs, sp.length)?,
        });
        base_id = bi.id();
        base_sha = bi.trailer;
        base_name = std::path::Path::new(bf)
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| format!("base {bf}: no usable file name"))?
            .as_bytes()
            .to_vec();
    }

    // incremental: one hashing pass over the live domain bytes picks the
    // blocks to store — every used block whose stored semantics changed or
    // became used. Blocks that went free store nothing; the map says so.
    let mut map_now: Option<image::BlockMap> = None;
    let mut wexts: Vec<ImgExt> = Vec::new();
    if let Some(bm) = &base_map {
        let mut hasher = image::BlockHasher::new(bs, sp.length);
        for e in &exts {
            match e.src {
                ImgSrc::Zero => hasher.feed_zero(e.off, e.len),
                _ => {
                    let b = &mut buf.as_mut()[..e.len as usize];
                    match e.src {
                        ImgSrc::Snap => clone::ReadAt::read_at(&snap.as_ref().unwrap().0, e.off, b)?,
                        _ => clone::ReadAt::read_at(src, sp.start + e.off, b)?,
                    }
                    hasher.feed(e.off, b);
                }
            }
        }
        let cur = hasher.finish();
        let src_kind = if snap.is_some() { ImgSrc::Snap } else { ImgSrc::Disk };
        wexts = cur
            .changed_from(bm)
            .into_iter()
            .map(|b| ImgExt { off: b * bs, len: bs.min(sp.length - b * bs), stored: 0, src: src_kind })
            .collect();
        map_now = Some(cur);
    }
    let incr = base_map.is_some();
    // a full writes the piece extents themselves (and keeps `exts` untouched);
    // an incremental writes whole changed blocks but still needs `exts` — the
    // pieces — to zero every uncovered range inside each stored block
    let mut wexts = if incr { wexts } else { std::mem::take(&mut exts) };

    // head + table are known (num_extents, data_bytes) before the body lands
    let n = wexts.len() as u64;
    let data_bytes: u64 = wexts.iter().map(|e| e.len).sum();
    let head = image::Head {
        version: image::VERSION,
        compressed: compress,
        incremental: incr,
        sector_size: ss,
        bps: geom.map(|g| g.bytes_per_sector).unwrap_or(0),
        cluster: geom.map(|g| g.cluster_size).unwrap_or(0),
        total_sectors: geom.map(|g| g.total_sectors).unwrap_or(0),
        disk_guid,
        part_guid: sp.id,
        ptype: sp.ptype,
        attrs: sp.attrs,
        part_length: sp.length,
        data_bytes,
    };
    let h2 = image::Head2 {
        id: win::new_guid()?,
        base_id,
        base_sha,
        block_size: bs,
        num_blocks: nb,
        name: base_name,
        created: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
    };

    // write <file>.tmp: head + head2 + name, the body after the table region
    // (each extent's stored bytes recorded as it lands), then the table, the
    // block maps and the SHA-256 trailer
    let table_off = image::HEAD as u64 + image::preamble_len(&h2);
    let tmppath = PathBuf::from(format!("{file}.tmp"));
    let mut f = if protect {
        // a scheduled image can hold admin-only content (C:'s SAM): the file
        // must be ours from birth — never a pre-existing file's DACL, and the
        // descriptor lands at CREATE, so a watcher grabbing a read handle
        // before a later re-DACL cannot keep reading. Where the volume cannot
        // persist ACLs (FAT/exFAT — `add` warns) it is created without one.
        let vol = win::volume_of_path(&tmppath).map_err(|e| format!("{}: {e}", tmppath.display()))?;
        if win::volume_acls(&vol).map_err(|e| format!("{vol}: {e}"))? {
            win::create_secure(&tmppath)?
        } else {
            new_image_temp(&tmppath)?
        }
    } else {
        new_image_temp(&tmppath)?
    };
    if let Some(recheck) = sched
        && let Err(e) = recheck(&f)
    {
        drop(f);
        let _ = std::fs::remove_file(&tmppath);
        return Err(e);
    }
    f.write_all(&image::head_bytes(&head, n)).map_err(|e| format!("image write: {e}"))?;
    f.write_all(&image::head2_bytes(&h2)).map_err(|e| format!("image write: {e}"))?;
    f.write_all(&h2.name).map_err(|e| format!("image write: {e}"))?;
    f.seek(SeekFrom::Start(table_off + n * image::SLOT as u64))
        .map_err(|e| format!("image write: {e}"))?;
    let mut table = Vec::with_capacity(n as usize);
    let mut done: u64 = 0;
    let total = data_bytes;
    let t = std::time::Instant::now();
    let mut last_emit: Option<std::time::Instant> = None;
    let mut hasher = image::BlockHasher::new(bs, sp.length);
    // for the incremental's whole-block reads, `pi` walks the piece list in
    // step: pieces and stored blocks are both ascending
    let mut pi = 0usize;
    for e in &mut wexts {
        let stored = if incr {
            // a whole map block: read it, then keep only the real pieces —
            // every uncovered range is zeros, the exact domain bytes the map
            // hashed (zero-runs included)
            let b = &mut buf.as_mut()[..e.len as usize];
            match e.src {
                ImgSrc::Snap => clone::ReadAt::read_at(&snap.as_ref().unwrap().0, e.off, b)?,
                _ => clone::ReadAt::read_at(src, sp.start + e.off, b)?,
            }
            while pi < exts.len() && exts[pi].off + exts[pi].len <= e.off {
                pi += 1;
            }
            let mut cur = e.off;
            let mut pj = pi;
            while pj < exts.len() && exts[pj].off < e.off + e.len {
                let p = &exts[pj];
                if p.src != ImgSrc::Zero {
                    let s = p.off.max(e.off);
                    let en = (p.off + p.len).min(e.off + e.len);
                    if cur < s {
                        b[(cur - e.off) as usize..(s - e.off) as usize].fill(0);
                    }
                    if en > cur {
                        cur = en;
                    }
                }
                pj += 1;
            }
            if cur < e.off + e.len {
                b[(cur - e.off) as usize..e.len as usize].fill(0);
            }
            image::encode_extent(b, compress)
        } else if e.src == ImgSrc::Zero {
            hasher.feed_zero(e.off, e.len);
            Vec::new()
        } else {
            let b = &mut buf.as_mut()[..e.len as usize];
            match e.src {
                ImgSrc::Snap => clone::ReadAt::read_at(&snap.as_ref().unwrap().0, e.off, b)?,
                _ => clone::ReadAt::read_at(src, sp.start + e.off, b)?,
            }
            hasher.feed(e.off, b);
            image::encode_extent(b, compress)
        };
        e.stored = stored.len() as u64;
        f.write_all(&stored).map_err(|e| format!("image write: {e}"))?;
        table.push(image::ExtentEnt { off: e.off, len: e.len, stored: e.stored });
        done += e.len;
        if json::enabled() {
            if done == total || last_emit.is_none_or(|x| x.elapsed().as_millis() >= 250) {
                last_emit = Some(std::time::Instant::now());
                let rate = (done as f64 / t.elapsed().as_secs_f64().max(0.001)) as u64;
                json::emit(&json::clone_progress(pnum, done, total, done, total, rate));
            }
        } else {
            let rate = done as f64 / MIB as f64 / t.elapsed().as_secs_f64().max(0.001);
            eprint!("\r  {} imaged, {rate:.0} MiB/s   ", gib(done));
        }
    }
    let map = match map_now {
        Some(m) => m,
        None => hasher.finish(),
    };
    f.seek(SeekFrom::Start(table_off)).map_err(|e| format!("image write: {e}"))?;
    f.write_all(&image::table_bytes(&table)).map_err(|e| format!("image write: {e}"))?;
    f.seek(SeekFrom::End(0)).map_err(|e| format!("image write: {e}"))?;
    f.write_all(&map.bytes()).map_err(|e| format!("image write: {e}"))?;
    // the trailer hashes every byte before it
    f.seek(SeekFrom::Start(0)).map_err(|e| format!("image write: {e}"))?;
    let mut hash = partmove::preos::Sha256::default();
    let mut hb = vec![0u8; 4 << 20];
    loop {
        let rd = f.read(&mut hb).map_err(|e| format!("image write: {e}"))?;
        if rd == 0 { break; }
        hash.update(&hb[..rd]);
    }
    let digest = hash.finish();
    f.seek(SeekFrom::End(0)).map_err(|e| format!("image write: {e}"))?;
    f.write_all(&digest).map_err(|e| format!("image write: {e}"))?;
    f.sync_all().map_err(|e| format!("image write: {e}"))?;
    drop(f);

    // re-read + verify the .tmp: only a whole, hash-clean image earns the final name
    let fpath = PathBuf::from(file);
    let vres = (|| -> Result<u64, String> {
        let mut vf = std::fs::File::open(&tmppath).map_err(|e| format!("{}: {e}", tmppath.display()))?;
        let len = vf.metadata().map_err(|e| format!("image stat: {e}"))?.len();
        image::verify_file(&mut img_read(&mut vf), len).map(|_| len)
    })();
    let flen = match vres {
        Ok(flen) => {
            win::rename_durable(&tmppath, &fpath)?;
            drop(base_guards);
            flen
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmppath); // leave no final image on failed verification
            drop(snap);
            if let Some(s) = set { drop(s); }
            return Err(format!("image verification failed; nothing was written to {file}: {e}"));
        }
    };
    drop(snap);
    if let Some(s) = set {
        match s.complete() {
            Ok(writers) => writers.iter().filter(|w| !w.ok()).for_each(|w| json::warn(&format!("VSS writer {w}"))),
            Err(e) => json::warn(&e),
        }
    }
    Ok((flen, total))
}

/// `partmove restore`: verify the image, then write its extents into the target
/// and read every one back; the GPT entry (for --new) is the commit point.
fn cmd_restore(args: &[String]) -> Result<(), String> {
    let (o, kv) = parse_opts(args)?;
    let pos: Vec<&String> = kv.iter().filter(|(k, _)| k.is_empty()).map(|(_, v)| v).collect();
    let get = |k: &str| kv.iter().find(|(key, _)| key == k).map(|(_, v)| v.as_str());
    let has = |k: &str| kv.iter().any(|(key, _)| key == k);
    if pos.len() != 2 {
        return Err("need <image-file> <disk#> (--part <n> | --new) [--size <n>] [--offset <o>] [--keep-guids]".into());
    }
    let file = pos[0].as_str();
    let disk: u32 = pos[1].parse().map_err(|_| "bad disk number")?;
    let mode = match (get("--part"), has("--new")) {
        (Some(v), false) => image::Mode::Part(v.parse().map_err(|_| "bad --part")?),
        (None, true) => image::Mode::New,
        (None, false) => return Err("need --part <n> or --new".into()),
        (Some(_), true) => return Err("give only one of --part / --new".into()),
    };
    let size = match get("--size") {
        Some(v) => Some(parse_size(v).filter(|v| *v >= 0).ok_or("bad --size")? as u64),
        None => None,
    };
    let offset = match get("--offset") {
        Some(v) => Some(parse_size(v).filter(|v| *v >= 0).ok_or("bad --offset")? as u64),
        None => None,
    };
    let keep_guids = has("--keep-guids");
    let base_override = get("--base");
    if json::enabled() && o.apply && !confirm::yes() {
        return Err("--json with --apply requires --yes (the GUI does the confirmation); nothing was written".into());
    }
    check_system_disk(disk, &o)?;

    // structural check of the image before any plan — and, for an incremental,
    // of the whole chain it names back to its full root
    let mut f0 = std::fs::File::open(file).map_err(|e| format!("{file}: {e}"))?;
    let flen = f0.metadata().map_err(|e| format!("image stat: {e}"))?.len();
    if flen < (image::HEAD + image::TRAILER) as u64 {
        return Err(format!("{file}: not a partmove image (too small)"));
    }
    let tip = image::parse_image(&mut img_read(&mut f0), flen).map_err(|e| format!("{file}: {e}"))?;
    let head = tip.head.clone();
    let exts = tip.exts.clone();
    let (mut chain, mut chain_err): (Vec<(PathBuf, image::Image)>, Option<String>) = (vec![(PathBuf::from(file), tip)], None);
    if head.incremental {
        match resolve_chain(&PathBuf::from(file), base_override) {
            Ok(c) => chain = c,
            Err(e) => chain_err = Some(e),
        }
    } else if base_override.is_some() {
        chain_err = Some("--base only makes sense for an incremental image".into());
    }

    let d = Disk::open(disk, false)?;
    d.check_source()?;
    let ss = d.sector_size as u64;
    if head.sector_size != ss {
        return Err(format!("image is from a {}-byte-sector disk, target has {ss}", head.sector_size));
    }
    let l = d.layout()?;
    // `restore_plan` validates the writable extent, but for --part the entry
    // itself is also an invariant: another partition can have the same byte
    // range after a table rewrite.  Keep all four stable facts for the final
    // write-handle recheck below.
    let planned_part = match mode {
        image::Mode::Part(n) => l.find_num(n).map(|p| (l.disk_guid, p.id, p.start, p.length)),
        image::Mode::New => None,
    };
    // --keep-guids collision scan: every attached disk's part ids + disk guids
    let (mut att_parts, mut att_disks) = (Vec::new(), Vec::new());
    if keep_guids {
        for n in 0..64 {
            if let Ok(Some(dd)) = Disk::open_if_exists(n)
                && let Ok(dl) = dd.layout()
            {
                att_disks.push(dl.disk_guid);
                att_parts.extend(dl.parts.iter().map(|p| p.id));
            }
        }
    }
    let mut plan = image::restore_plan(&head, disk, &l, mode, size, offset, keep_guids, &att_parts, &att_disks);
    // the chain check lands in plan.checks so the JSON plan carries it too
    if head.incremental || base_override.is_some() {
        match &chain_err {
            Some(e) => plan.checks.push(alloc::Check::new("chain", alloc::Status::Fail, tl("イメージチェーン", "Image chain"), e.clone())),
            None => {
                let n = chain.len();
                let root = chain.first().map(|(p, _)| p.display().to_string()).unwrap_or_default();
                plan.checks.push(alloc::Check::new("chain", alloc::Status::Ok, tl("イメージチェーン", "Image chain"), tr!("{n} イメージ（最古 {root}）", "{n} images (oldest {root})")));
            }
        }
    }
    // the image's own partition GUID is reused only under --keep-guids
    let new_id = if keep_guids { head.part_guid } else { win::new_guid()? };
    let ntfs = head.bps != 0;
    let mut all_checks = plan.checks.clone();
    // --part adds the overwrite protections of delete/format
    if let image::Mode::Part(pn) = mode
        && let Some(p) = l.find_num(pn)
    {
        let vols = win::volumes()?;
        let (st, extra) = part_status(&d, p, &vols);
        all_checks.extend(extra);
        all_checks.extend(partops::protect_checks(partops::Op::Restore, &p.ptype, &st, o.force_system));
    }
    let dst_id = d.identity();
    let tgt_start = plan.target_start();
    let plan_line = format!(
        "restore {file} -> disk {disk} {} ({} at {}, image {})",
        match mode { image::Mode::New => format!("new #{}", plan.slot.map(|s| s.to_string()).unwrap_or_else(|| "?".into())),
                       image::Mode::Part(n) => format!("#{n}") },
        mib(plan.length), tgt_start.map(mib).unwrap_or_else(|| "?".into()), mib(head.part_length)
    );
    if json::enabled() {
        json::emit(&json::restore_plan(&dst_id, &head, &plan, file, Some(new_id), ntfs, o.apply));
    } else {
        println!("{plan_line}");
        if matches!(mode, image::Mode::New) {
            println!("      new id {new_id} (the image's {} is {}reused)", head.part_guid, if keep_guids { "" } else { "not " });
        }
        print_checks(&all_checks);
        print!("{}", dst_id.render("target"));
    }
    if let Some(e) = first_fail(&all_checks) {
        return Err(e);
    }
    if !o.apply {
        dry_run();
        return Ok(());
    }
    check_expected_device(&o, &dst_id, &dst_id)?;
    confirm::gate("partmove", &[("target", &dst_id)], std::slice::from_ref(&plan_line))?;
    let t0 = std::time::Instant::now();

    // verify every chain file — SHA-256 trailer + every block chain — before
    // a byte is written; one missing, corrupt or mislinked member refuses
    // here, untouched
    let mut files: Vec<std::fs::File> = Vec::with_capacity(chain.len());
    let mut vchain: Vec<image::Image> = Vec::with_capacity(chain.len());
    for (p, _) in &chain {
        let mut pf = std::fs::File::open(p).map_err(|e| format!("{}: {e}", p.display()))?;
        let plen = pf.metadata().map_err(|e| format!("{}: {e}", p.display()))?.len();
        let vi = image::verify_file(&mut img_read(&mut pf), plen)
            .map_err(|e| format!("{}: refusing to restore from a corrupt image: {e}", p.display()))?;
        files.push(pf);
        vchain.push(vi);
    }
    for w in vchain.windows(2) {
        if !image::same_source(&w[0].head, &w[1].head) || !image::link_ok(&w[1], &w[0]) {
            return Err("the verified image chain does not link; nothing was written".into());
        }
    }

    // an incremental tip: resolve which chain member supplies each block —
    // the newest image holding it wins; a version-1 root's map is re-derived
    let mut writes: Option<Vec<image::Write>> = None;
    if head.incremental {
        let bs = vchain.last().unwrap().h2.as_ref().map(|h| h.block_size).ok_or("incremental without a version-2 head")?;
        let mut maps: Vec<image::BlockMap> = Vec::with_capacity(vchain.len());
        for (i, vi) in vchain.iter().enumerate() {
            maps.push(match &vi.map {
                Some(m) => m.clone(),
                None => image::map_from_extents(&mut img_read(&mut files[i]), &vi.exts, &|k| vi.extent_pos(k), vi.head.compressed, bs, head.part_length)?,
            });
        }
        let refs: Vec<&image::Image> = vchain.iter().collect();
        let mrefs: Vec<&image::BlockMap> = maps.iter().collect();
        writes = Some(image::resolve(&refs, &mrefs, bs, head.part_length).map_err(|e| format!("image chain: {e}"))?);
    }

    // the layout is re-read to prove the plan's assumptions still hold: for
    // --new the extent must still be free and the slot open; for --part the
    // partition's bounds must not have moved
    let dst_w = Disk::open(disk, true)?;
    {
        let now = dst_w.layout()?;
        check_expected_device(&o, &dst_id, &dst_w.identity())?;
        if let Some((disk_guid, part_id, start, length)) = planned_part {
            let current = now.find_num(match mode { image::Mode::Part(n) => n, image::Mode::New => unreachable!() });
            if now.disk_guid != disk_guid
                || current.map(|p| (p.id, p.start, p.length)) != Some((part_id, start, length))
            {
                return Err("the target partition identity changed since the plan; re-run".into());
            }
        }
        let again = image::restore_plan(&head, disk, &now, mode, size, offset, keep_guids, &att_parts, &att_disks);
        if !again.ok() || again.extent != plan.extent || again.slot != plan.slot || again.target_start() != plan.target_start() {
            return Err("the target's layout changed since the plan; re-run".into());
        }
    }
    let tgt_start = tgt_start.ok_or("plan has no target extent")?;

    // --part: take the partition's mounted volume down before the raw overwrite
    if matches!(mode, image::Mode::Part(_)) {
        dst_w.lock_volume(tgt_start, plan.length)?;
    }

    // WriteData: each piece lands at its partition-relative offset, decoded
    // (or zero-filled) and read back for comparison. For an incremental tip
    // each block's newest supplier across the chain provides the bytes.
    let total = writes.as_ref().map(|ws| ws.iter().map(|w| w.len).sum()).unwrap_or(head.data_bytes);
    let t = std::time::Instant::now();
    let mut last_emit: Option<std::time::Instant> = None;
    let mut done: u64 = 0;
    // (image index, extent index, slice into the decoded extent, target off, len)
    let pieces: Vec<(usize, usize, u64, u64, u64)> = match &writes {
        Some(ws) => ws.iter().map(|w| (w.img, w.ext, w.slice, w.off, w.len)).collect(),
        None => exts.iter().enumerate().map(|(i, e)| (chain.len() - 1, i, 0, e.off, e.len)).collect(),
    };
    for (img_i, ext_i, slice, woff, wlen) in pieces {
        let img = &vchain[img_i];
        let e = &img.exts[ext_i];
        let pos = img.extent_pos(ext_i);
        let mut stored = vec![0u8; e.stored as usize];
        files[img_i].seek(SeekFrom::Start(pos)).and_then(|_| files[img_i].read_exact(&mut stored))
            .map_err(|err| format!("{}: {err}", chain[img_i].0.display()))?;
        let raw = image::decode_extent(&stored, e.len, img.head.compressed)
            .map_err(|err| format!("extent at {}: {err}", e.off))?;
        let body = &raw[slice as usize..(slice + wlen) as usize];
        win::write_aligned(&dst_w, tgt_start + woff, body)?;
        // read back and compare — the write is verified piece by piece
        let back = win::read_sector(&dst_w, tgt_start + woff, wlen)?;
        if back != body {
            return Err(format!("verify failed: extent at partition offset {woff}"));
        }
        done += wlen;
        if json::enabled() {
            if done == total || last_emit.is_none_or(|x| x.elapsed().as_millis() >= 250) {
                last_emit = Some(std::time::Instant::now());
                let rate = (done as f64 / t.elapsed().as_secs_f64().max(0.001)) as u64;
                json::emit(&json::clone_progress(0, done, total, done, total, rate));
            }
        } else {
            let rate = done as f64 / MIB as f64 / t.elapsed().as_secs_f64().max(0.001);
            eprint!("\r  {} restored, {rate:.0} MiB/s   ", gib(done));
        }
    }
    if !json::enabled() {
        eprintln!("\r  {} written, verified                              ", gib(total));
    }

    // FixHidden: the NTFS boot sectors point "hidden sectors" at the new start
    let e = partmove::gpt::Entry {
        index: plan.slot.map(|s| s - 1).unwrap_or(0),
        ptype: head.ptype,
        id: new_id,
        first_lba: tgt_start / ss,
        last_lba: (tgt_start + plan.length) / ss - 1,
        attrs: head.attrs,
    };
    if ntfs {
        win::fix_hidden_sectors(&dst_w, &e, ss)?;
    }

    // Publish (--new): the GPT entry lands only now — the commit point. A grown
    // restore publishes at the image's partition length first: Resize-Partition
    // then grows partition and NTFS together.
    if matches!(mode, image::Mode::New) {
        let np = win::NewPart {
            number: plan.slot.unwrap(),
            start: tgt_start,
            length: if plan.grow_fs(ntfs) { head.part_length } else { plan.length },
            ptype: head.ptype,
            id: new_id,
            attrs: head.attrs,
        };
        dst_w.create_partition(&np)?;
        runlog::note(&[plan_line, format!("created partition #{}: {} {} bytes at {}", np.number, np.ptype, np.length, np.start)]);
        if plan.grow_fs(ntfs) {
            win::resize_partition(disk, np.number, plan.length)?;
            let b = win::read_sector(&dst_w, np.start, ss.max(512))?;
            let g = NtfsGeom::parse(&b).ok_or("partition written, but the restored NTFS does not read back")?;
            if g.total_sectors * g.bytes_per_sector + g.bytes_per_sector < plan.length {
                return Err(format!(
                    "partition written, but the NTFS did not extend (extend it later: Resize-Partition -DiskNumber {disk} -PartitionNumber {})",
                    np.number
                ));
            }
            runlog::note(&[format!("extended NTFS to {} bytes", plan.length)]);
        }
    } else {
        // --part: the existing GPT entry stays; a bigger partition wants the
        // restored NTFS extended once the volume is back up
        drop(dst_w);
        if plan.grow_fs(ntfs) {
            // The volume was locked + dismounted for the raw writes, but the
            // fs mount that surfaces afterwards can still be the pre-write
            // filesystem (a lazy dismount that never completed): extending
            // then sees an fs already at the partition size and refuses with
            // ERROR_INVALID_PARAMETER. Lock + dismount once more so the next
            // mount re-reads the restored boot sector.
            {
                let dl = Disk::open(disk, false)?;
                dl.lock_volume(tgt_start, plan.length)?;
            }
            let d2 = Disk::open(disk, false)?;
            d2.refresh();
            if let Some(dev) = win::wait_volume(disk, tgt_start)? {
                // the volume object surfaces before the filesystem mounts —
                // wait for the NTFS to be recognized before extending through it
                let mut fs_up = false;
                for _ in 0..40 {
                    if let Some((_, fs)) = win::volume_info(&dev)
                        && fs.eq_ignore_ascii_case("ntfs")
                    {
                        fs_up = true;
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(250));
                }
                if !fs_up {
                    return Err("data written, but the restored NTFS never remounted (extend it later)".into());
                }
                // FSCTL_EXTEND_VOLUME goes to the filesystem driver — the
                // letter path (\\.\X:) reaches it; assign one if automount
                // has not surfaced one yet
                let mut letters = win::volume_letters(&dev);
                if letters.is_empty()
                    && let Some(c) = win::free_letters().into_iter().next()
                {
                    win::assign_letter(&dev, c)?;
                    letters = win::volume_letters(&dev);
                }
                let c = letters.first().cloned()
                    .ok_or("the volume never got a letter to extend through")?;
                win::extend_volume(&format!("\\\\.\\{c}"), plan.length / ss)?;
            } else {
                return Err("data written, but Windows never surfaced the volume (extend the NTFS later)".into());
            }
            runlog::note(&[format!("extended NTFS to {} bytes", plan.length)]);
        }
        runlog::note(&[plan_line]);
    }
    if json::enabled() {
        json::emit(&json::restore_done(t0.elapsed().as_secs()));
    } else {
        println!("done in {}s", t0.elapsed().as_secs());
    }
    Ok(())
}

/// `partmove image-info`: head facts (and, with --verify, the full SHA-256 +
/// block-chain walk) — read-only, never touches a disk.
fn cmd_image_info(args: &[String]) -> Result<(), String> {
    let (_o, kv) = parse_opts(args)?;
    let pos: Vec<&String> = kv.iter().filter(|(k, _)| k.is_empty()).map(|(_, v)| v).collect();
    let get = |k: &str| kv.iter().find(|(key, _)| key == k).map(|(_, v)| v.as_str());
    let has = |k: &str| kv.iter().any(|(key, _)| key == k);
    if pos.len() != 1 {
        return Err("need <image-file> [--verify] [--base <image>]".into());
    }
    let file = pos[0].as_str();
    let verify = has("--verify");
    let base_override = get("--base");
    let tip = parse_image_file(std::path::Path::new(file))?;
    if !tip.is_incremental() && base_override.is_some() {
        return Err("--base only makes sense for an incremental image".into());
    }
    // an incremental lists the chain it restores through; --base redirects the
    // tip's own link
    let chain = if tip.is_incremental() {
        resolve_chain(std::path::Path::new(file), base_override)?
    } else {
        vec![(PathBuf::from(file), tip)]
    };

    // --verify proves every member's trailer (each one's own SHA-256 is the
    // link the next child records)
    let mut shas: Vec<Option<String>> = vec![None; chain.len()];
    let mut vsec: Option<u64> = None;
    if verify {
        let tv = std::time::Instant::now();
        for (i, (p, _)) in chain.iter().enumerate() {
            let mut f = std::fs::File::open(p).map_err(|e| format!("{}: {e}", p.display()))?;
            let len = f.metadata().map_err(|e| format!("{}: {e}", p.display()))?.len();
            let vi = image::verify_file(&mut img_read(&mut f), len)
                .map_err(|e| format!("{}: verification failed: {e}", p.display()))?;
            shas[i] = Some(vi.trailer.iter().map(|b| format!("{b:02x}")).collect::<String>());
        }
        vsec = Some(tv.elapsed().as_secs());
    }

    if json::enabled() {
        println!("{}", json::image_doc(&chain, &shas, vsec).render());
    } else {
        for (i, (p, img)) in chain.iter().enumerate() {
            let head = &img.head;
            let flen = img.file_len();
            let kind = if img.is_incremental() { "incremental" } else { "full" };
            println!("image {} ({}):", p.display(), kind);
            println!("  version {}  {}  sector {}", head.version, if head.compressed { "deflate" } else { "raw" }, head.sector_size);
            if let Some(h2) = &img.h2 {
                println!("  id {}  created {}", h2.id, h2.created);
                if img.is_incremental() {
                    println!(
                        "  base {} ({})",
                        String::from_utf8_lossy(&h2.name),
                        if h2.base_id == guid::Guid([0; 16]) { "version-1, linked by hash" } else { "id linked" }
                    );
                }
                if let Some(m) = &img.map {
                    println!("  map {} blocks of {} bytes, {} used", m.used.len(), h2.block_size, m.used.iter().filter(|&&u| u).count());
                }
            }
            println!("  source disk {}  partition {}", head.disk_guid, head.part_guid);
            println!("  type {} ({})  attrs {:#x}", head.ptype, head.ptype.type_name(), head.attrs);
            println!("  partition length {}  data {}", mib(head.part_length), mib(head.data_bytes));
            if head.bps != 0 {
                println!("  NTFS {} bps  {} cluster  {} total sectors", head.bps, head.cluster, head.total_sectors);
            }
            println!("  {} extents  {} bytes on disk", img.exts.len(), flen);
            if let Some(s) = &shas[i] {
                println!("  sha256 {s}  (verified in {}s)", vsec.unwrap_or(0));
            }
            if i == 0 && chain.len() > 1 {
                println!("chain:");
            }
        }
        if chain.len() > 1 {
            println!("  {} images, oldest first — the last is the restore tip", chain.len());
        }
    }
    Ok(())
}

// ---- schedule: SYSTEM-run backups on the Windows Task Scheduler (#85) ----
//
// `schedule add` writes a `kind=schedule` definition into
// %ProgramData%\disk-manage\schedules\<name>.txt (protected DACL: only SYSTEM
// and Administrators) and registers `\disk-manage\backup-<name>` to run
// `schedule run <name> --apply --yes` as SYSTEM. A definition a normal user
// could edit would let them aim a SYSTEM image anywhere, so `run` re-checks
// the directory's and file's owner and DACL before trusting a byte of it.

fn schedules_dir() -> PathBuf {
    programdata_dir().join("schedules")
}

fn cmd_schedule(args: &[String]) -> Result<(), String> {
    match args.first().map(String::as_str) {
        Some("add") => cmd_sched_add(&args[1..]),
        Some("list") => cmd_sched_list(&args[1..]),
        Some("remove") => cmd_sched_remove(&args[1..]),
        Some("run") => cmd_sched_run(&args[1..]),
        _ => Err(
            "need add <disk#> <part#> --dir <folder> --every daily|weekly:<mon,..> --at HH:MM | list | remove <name> | run <name>"
                .into(),
        ),
    }
}

fn now_epoch() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// `path` created with CREATE_NEW (fails if it exists) + contents + fsync —
/// never opens a file someone else made, and `win::create_secure` puts the
/// SYSTEM/Administrators descriptor + BA owner on it at birth: no inherited
/// DACL window, no user-SID owner where the host's default-owner policy would
/// give one. Callers remove same-named leftovers first; a leftover that won't
/// delete fails the operation.
fn write_new(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    let mut f = win::create_secure(path)?;
    f.write_all(bytes).map_err(|e| format!("{}: {e}", path.display()))?;
    f.sync_all().map_err(|e| format!("{}: {e}", path.display()))
}

/// The destination folders SYSTEM's writes go through: `dir` and every folder
/// above it up to the volume root (excluded: a root cannot be renamed or
/// replaced). Each must be a plain folder, never a junction or a mounted
/// folder. On a volume that keeps ACLs, each must also be changeable only by
/// SYSTEM/Administrators. Whoever can rename one of them can swap a junction
/// in, and the next run would carry the image (a C: image holds the SAM hive)
/// to a volume they control.
fn sched_dest_chain(dir: &Path, acls: bool) -> Result<(), String> {
    for p in schedule::dest_chain(dir) {
        win::trusted_dir(p, acls)?;
    }
    Ok(())
}

/// The volume (`\\?\Volume{..}`) `dir`'s drive root is on, and whether it keeps
/// ACLs. Probed at the root, never through `dir` itself: once
/// `sched_dest_chain` has proven there is no junction or mounted folder on the
/// way, the root's volume is the folder's volume, and a junction at `dir` is
/// then reported as one instead of as an unknown volume.
fn sched_dest_volume(dir: &Path) -> Result<(String, bool), String> {
    let vol = win::volume_of_path(schedule::dest_root(dir))?;
    let acls = win::volume_acls(&vol).map_err(|e| format!("{vol}: {e}"))?;
    Ok((vol, acls))
}

/// The destination carries the key `add` left there (`def.dest_key` is its
/// SHA-256). A volume GUID is public, and a byte copy of the volume, or a
/// stick crafted with its partition GUID, comes up under the same one. The
/// key cannot be copied without admin rights here. Called after
/// `sched_dest_chain`: on an ACL volume nobody but SYSTEM/Administrators can
/// swap the file between these checks and the read.
fn sched_dest_key(dir: &Path, def: &schedule::Def, acls: bool) -> Result<(), String> {
    let p = dir.join(schedule::key_file(&def.name));
    let refuse = |why: &str| {
        format!(
            "--dir {}: {why}; this is not the destination the schedule was added with, refusing to write there (remove the schedule and add it again if the destination was replaced)",
            def.dir
        )
    };
    match std::fs::symlink_metadata(&p) {
        Ok(m) if m.is_file() && !win::is_reparse(&p)? => {}
        Ok(_) => return Err(refuse(&format!("{} is not a plain file", p.display()))),
        Err(_) => return Err(refuse(&format!("the schedule's key {} is missing", p.display()))),
    }
    if acls {
        win::acl_check(&p)?;
    }
    // bounded: on FAT anyone can make the file any size
    let mut key = Vec::with_capacity(schedule::KEY_LEN + 1);
    std::fs::File::open(&p)
        .and_then(|f| std::io::Read::read_to_end(&mut std::io::Read::take(f, schedule::KEY_LEN as u64 + 1), &mut key))
        .map_err(|e| format!("{}: {e}", p.display()))?;
    if key.len() != schedule::KEY_LEN || schedule::key_hash(&key) != def.dest_key {
        return Err(refuse(&format!("the schedule's key {} does not match", p.display())));
    }
    Ok(())
}

/// The schedule's image candidates: direct children of `def.dir` named
/// `<name>-*.pmimg`, regular files (no reparse points), whose heads parse and
/// name this schedule's disk + partition GUIDs — and, on a volume that keeps
/// ACLs (`acls`), whose owner/DACL pass `acl_check`. Everything else is
/// ignored, and therefore never deletable. Own `<name>-*.pmimg.tmp` debris is
/// removed.
fn sched_candidates(def: &schedule::Def, acls: bool) -> Result<Vec<(PathBuf, image::Image)>, String> {
    let dir = PathBuf::from(&def.dir);
    let entries = std::fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut out = Vec::new();
    for e in entries {
        let e = e.map_err(|e| format!("{}: {e}", dir.display()))?;
        let name = e.file_name().to_string_lossy().into_owned();
        let ft = e.file_type().map_err(|e| format!("{name}: {e}"))?;
        if !ft.is_file() || ft.is_symlink() {
            continue;
        }
        // reparse points beyond symlinks (junctions can't be files, but dedup
        // stubs/cloud placeholders can): never treat one as an image — or as
        // deletable debris
        use std::os::windows::fs::MetadataExt;
        let md = e.metadata().map_err(|e| format!("{name}: {e}"))?;
        if md.file_attributes() & 0x400 != 0 {
            // FILE_ATTRIBUTE_REPARSE_POINT
            continue;
        }
        // scheduled images are born O:BA with the SYSTEM/Administrators-only
        // DACL; a file anyone else could write (planted, or copied in) is never
        // a base and never deleted, not even as debris
        if acls && win::acl_check(&e.path()).is_err() {
            continue;
        }
        if schedule::owns_tmp(&def.name, &name) {
            let _ = std::fs::remove_file(e.path()); // our own partial image debris
            continue;
        }
        if !schedule::owns_file(&def.name, &name) {
            continue;
        }
        let img = match parse_image_file(&e.path()) {
            Ok(i) => i,
            Err(_) => continue, // not an image — never a retention candidate
        };
        if img.head.disk_guid != def.disk_guid || img.head.part_guid != def.part_guid {
            continue; // another source's image
        }
        out.push((e.path(), img));
    }
    Ok(out)
}

/// The (disk number, partition) the definition's GUIDs currently resolve to —
/// numbers change, GUIDs do not. Exactly one must match.
fn sched_find_source(def: &schedule::Def) -> Result<(u32, copy::SrcPart), String> {
    let mut hits = Vec::new();
    for n in 0..=63 {
        let Some(d) = Disk::open_if_exists(n)? else { continue };
        let Ok(raw) = d.full_layout() else { continue };
        if raw.disk_guid != def.disk_guid {
            continue;
        }
        if let Some(p) = raw.parts.iter().find(|p| p.id == def.part_guid) {
            hits.push((n, copy::SrcPart { number: p.number, start: p.start, length: p.length, ptype: p.ptype, id: p.id, attrs: p.attrs }));
        }
    }
    match hits.len() {
        1 => Ok(hits.remove(0)),
        0 => Err(format!(
            "no partition matches the schedule's disk/partition GUIDs ({} / {}) — the drive may be detached",
            def.disk_guid, def.part_guid
        )),
        n => Err(format!("{n} partitions match the schedule's GUIDs — ambiguous source")),
    }
}

fn cmd_sched_add(args: &[String]) -> Result<(), String> {
    let (o, kv) = parse_opts(args)?;
    let pos: Vec<&String> = kv.iter().filter(|(k, _)| k.is_empty()).map(|(_, v)| v).collect();
    let get = |k: &str| kv.iter().find(|(key, _)| key == k).map(|(_, v)| v.as_str());
    let has = |k: &str| kv.iter().any(|(key, _)| key == k);
    if pos.len() != 2 {
        return Err("need <disk#> <part#> --dir <folder> --every daily|weekly:<mon,..> --at HH:MM [--full-every N] [--keep-chains K] [--compress] [--name <id>]".into());
    }
    let disk: u32 = pos[0].parse().map_err(|_| "bad disk number")?;
    let pnum: u32 = pos[1].parse().map_err(|_| "bad partition number")?;
    let dir = get("--dir").ok_or("need --dir <folder>")?;
    let every = schedule::parse_every(get("--every").ok_or("need --every daily|weekly:<mon,..>")?)?;
    let at = schedule::parse_at(get("--at").ok_or("need --at HH:MM")?)?;
    let full_every = match get("--full-every") {
        Some(s) => s.parse::<u64>().map_err(|_| "bad --full-every")?,
        None => schedule::DEF_FULL_EVERY,
    };
    let keep = match get("--keep-chains") {
        Some(s) => s.parse::<u64>().map_err(|_| "bad --keep-chains")?,
        None => schedule::DEF_KEEP,
    };
    let name = get("--name").map(str::to_string).unwrap_or_else(|| format!("d{disk}p{pnum}"));
    if json::enabled() && o.apply && !confirm::yes() {
        return Err("--json with --apply requires --yes (the GUI does the confirmation); nothing was written".into());
    }

    // the source's GUIDs are what the task trusts later — resolve them now
    let src = Disk::open(disk, false)?;
    src.check_source()?;
    let raw = src.full_layout()?;
    let rp = raw.parts.iter().find(|p| p.number == pnum).ok_or(format!("partition {pnum} not found"))?;
    let mut def = schedule::Def {
        name: name.clone(),
        disk_guid: raw.disk_guid,
        part_guid: rp.id,
        dir: dir.to_string(),
        dest_volume: String::new(), // set by the destination check below
        dest_key: String::new(),    // set at --apply, once the key is written
        every,
        at,
        full_every,
        keep_chains: keep,
        compress: has("--compress"),
        created: now_epoch(),
    };
    def.validate()?;

    let sdir = schedules_dir();
    let defpath = sdir.join(format!("{name}.txt"));
    let tname = schedule::task_name(&name);
    let mut checks = Vec::new();
    match win::normalized_exe().and_then(|e| {
        let pf = win::program_files()?;
        if schedule::under_dir(&e.to_string_lossy(), &pf.to_string_lossy()) {
            Ok(e.to_string_lossy().into_owned())
        } else {
            Err(format!("{} is not under {}", e.display(), pf.display()))
        }
    }) {
        Ok(e) => checks.push(alloc::Check::new("exe", alloc::Status::Ok, tl("実行ファイル", "Executable"), e)),
        Err(e) => checks.push(
            alloc::Check::new("exe", alloc::Status::Fail, tl("実行ファイル", "Executable"), e)
                .fix(tl("インストール済みの partmove.exe (%ProgramFiles% 配下) から実行してください", "run the installed partmove.exe (under %ProgramFiles%)")),
        ),
    }
    if defpath.exists() {
        checks.push(alloc::Check::new("name", alloc::Status::Fail, tl("名前", "Name"), format!("definition {} already exists", defpath.display())));
    } else {
        checks.push(alloc::Check::new("name", alloc::Status::Ok, tl("名前", "Name"), name.clone()));
    }
    match win::task_exists(&tname) {
        Ok(true) => checks.push(alloc::Check::new("task", alloc::Status::Fail, tl("タスク", "Task"), format!("{tname} already exists"))),
        Ok(false) => checks.push(alloc::Check::new("task", alloc::Status::Ok, tl("タスク", "Task"), tname.clone())),
        Err(e) => checks.push(alloc::Check::new("task", alloc::Status::Fail, tl("タスク", "Task"), e)),
    }
    // The destination. SYSTEM writes images there and deletes retired chains,
    // so the folder and every folder above it must be changeable only by
    // SYSTEM/Administrators: otherwise a user can swap a junction in (see
    // sched_dest_chain). A new folder is created by add, born that way, inside
    // a parent chain that already is. An existing folder must already be
    // that way, because add never re-DACLs it: its contents may be anyone's.
    let dirp = PathBuf::from(&def.dir);
    let dir_exists = std::fs::symlink_metadata(&dirp).is_ok();
    let probe = if dir_exists { Some(dirp.clone()) } else { dirp.parent().filter(|p| p.is_dir()).map(Path::to_path_buf) };
    let mut dest_acls = None; // Some(volume keeps ACLs) once the chain checks out
    match probe {
        None => checks.push(
            alloc::Check::new("dir", alloc::Status::Fail, tl("保存先", "Folder"), format!("{}: neither it nor its parent folder exists", def.dir))
                .fix(tl("親フォルダを先に作ってください", "create the parent folder first")),
        ),
        Some(probe) => {
            // a volume without persisted ACLs (FAT/exFAT) cannot carry the
            // SYSTEM/Administrators DACL the scheduled images get: warn, not
            // fail. A volume we cannot even identify (a share, a subst drive)
            // is one the run could not use either. The volume GUID is what the
            // definition records: the run writes only to that volume.
            let acls = sched_dest_volume(&probe).and_then(|(v, a)| {
                if !schedule::valid_volume(&v) {
                    return Err(format!("{v}: not a volume GUID path"));
                }
                def.dest_volume = v;
                Ok(a)
            });
            let acl_item = match &acls {
                Ok(true) => alloc::Check::new("dir-acl", alloc::Status::Ok, tl("保存先の ACL", "Folder ACLs"), tl("対応 (イメージは SYSTEM/Administrators 限定で保護)", "supported (scheduled images get a SYSTEM/Administrators-only DACL)").to_string()),
                Ok(false) => alloc::Check::new("dir-acl", alloc::Status::Warn, tl("保存先の ACL", "Folder ACLs"), tl("このボリュームは ACL を持てません", "the volume cannot hold ACLs").to_string())
                    .fix(tl("そのドライブにアクセスできる人は誰でもイメージを読み書き・削除できます", "anyone who can open the drive can read, replace or delete the images")),
                Err(e) => alloc::Check::new("dir-acl", alloc::Status::Fail, tl("保存先の ACL", "Folder ACLs"), e.clone())
                    .fix(tl("ローカルのボリューム上のフォルダを指定してください", "use a folder on a local volume")),
            };
            if let Ok(acls) = acls {
                match sched_dest_chain(&probe, acls) {
                    Ok(()) => {
                        dest_acls = Some(acls);
                        let note = match (dir_exists, acls) {
                            (false, true) => tl("add が作成、SYSTEM/Administrators だけが変更可", "created by add, changeable only by SYSTEM/Administrators"),
                            (false, false) => tl("add が作成", "created by add"),
                            (true, true) => tl("SYSTEM/Administrators だけが変更可", "changeable only by SYSTEM/Administrators"),
                            (true, false) => tl("既存のフォルダ", "existing folder"),
                        };
                        checks.push(alloc::Check::new("dir", alloc::Status::Ok, tl("保存先", "Folder"), format!("{} ({note})", def.dir)));
                    }
                    Err(e) => checks.push(alloc::Check::new("dir", alloc::Status::Fail, tl("保存先", "Folder"), e).fix(if dir_exists {
                        tl(
                            "まだ無いフォルダを指定してください (add が SYSTEM/Administrators 限定で作ります)。既存のフォルダを使うなら、それと親フォルダを SYSTEM/Administrators だけが変更できるようにしてください",
                            "name a folder that does not exist yet (add creates it SYSTEM/Administrators-only), or restrict this one and its parents to SYSTEM/Administrators",
                        )
                    } else {
                        tl(
                            "SYSTEM/Administrators だけが変更できるフォルダの下にしてください (ドライブ直下なら作れます)",
                            "put it under folders only SYSTEM/Administrators can change (directly under a drive root works)",
                        )
                    })),
                }
            }
            checks.push(acl_item);
        }
    }

    // backup's own source pre-checks: a definition the run would refuse every
    // night (non-NTFS, BitLocker, mid-move, --dir on the source itself) fails
    // at add. Destination space is a run-time fact and is not judged here.
    {
        let ss = src.sector_size as u64;
        let boot = win::read_sector(&src, rp.start, ss.max(512))?;
        let mounted = win::volume_at(disk, rp.start)?;
        let facts = image::SrcFacts {
            ntfs: NtfsGeom::parse(&boot).is_some(),
            moving: rp.ptype == guid::MOVING,
            bitlocker: bitlocker::is_encrypted(&boot),
            out_on_source: mounted.is_some()
                && win::volume_of_path(&PathBuf::from(&def.dir)).ok().as_deref() == mounted.as_deref(),
            ..Default::default()
        };
        // "space" is a run-time check (its free-space measurement isn't made
        // here) — a warn on every add would be noise
        checks.extend(image::backup_checks(pnum, &facts).into_iter().filter(|c| c.id != "space"));
    }

    let next = schedule::next_run(&def.every, def.at, &win::local_now());
    let next_s = format!("{:04}-{:02}-{:02} {:02}:{:02}", next.y, next.mo, next.d, next.h, next.mi);
    let src_id = src.identity();
    let plan_line = format!(
        "schedule {name}: {} at {:02}:{:02} -> {} (task {}; a full backup every {} run{}; keep {} chain{})",
        def.every.text(),
        at.0,
        at.1,
        def.dir,
        tname,
        def.full_every,
        if def.full_every == 1 { "" } else { "s" },
        def.keep_chains,
        if def.keep_chains == 1 { "" } else { "s" }
    );
    if json::enabled() {
        json::emit(&json::schedule_plan(&def, &tname, &next_s, &defpath.to_string_lossy(), &checks, o.apply));
    } else {
        println!("{plan_line}");
        if !def.dest_volume.is_empty() {
            println!("        on volume {}", def.dest_volume);
        }
        println!("        next run {next_s}");
        print_checks(&checks);
        println!("{}", src_id.summary("source"));
    }
    if let Some(e) = first_fail(&checks) {
        return Err(e);
    }
    if !o.apply {
        dry_run();
        return Ok(());
    }
    confirm::gate("partmove", &[("source", &src_id)], std::slice::from_ref(&plan_line))?;

    // before secure_dir touches anything: a junction planted at any of these
    // (a regular user can create %ProgramData%\disk-manage as one) would aim
    // SYSTEM's later writes at its *target* — refuse reparse points up front
    // (secure_dir re-checks on its own handle), and prove the root really
    // sits directly under %ProgramData%
    let root = programdata_dir();
    let logs = runlog::default_path("partmove").parent().map(Path::to_path_buf).unwrap_or_else(|| root.join("logs"));
    let pd = std::env::var_os("ProgramData").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
    if root.parent() != Some(pd.as_path()) {
        return Err(format!("{}: not directly under %ProgramData%", root.display()));
    }
    for p in [&root, &sdir, &logs] {
        // symlink_metadata, not exists(): a dangling junction still shows
        if std::fs::symlink_metadata(p).is_ok() && win::is_reparse(p)? {
            return Err(format!("{}: a reparse point cannot hold schedule state", p.display()));
        }
    }
    // everything SYSTEM later reads or writes through gets the protected DACL:
    // %ProgramData%\disk-manage, schedules, logs — children inherit at create
    win::secure_dir(&root)?;
    win::secure_dir(&sdir)?;
    win::secure_dir(&logs)?;
    // a partmove.log written by an earlier admin run predates the protected
    // DACL (and a creator-owner policy leaves it owned by a user SID): check
    // it is trustworthy, then normalize owner/DACL to the file's SD — or
    // refuse, since `run` refuses to append to anything else
    let log = logs.join("partmove.log");
    if std::fs::symlink_metadata(&log).is_ok() {
        if win::is_reparse(&log)? {
            return Err(format!("{}: a reparse point cannot hold schedule state", log.display()));
        }
        if win::link_count(&log)? != 1 {
            return Err(format!("{}: shared by another name; refusing to trust it", log.display()));
        }
        win::secure_file(&log)?;
    }
    // the destination: a new folder is created now, born SYSTEM/Administrators-
    // only (failing if someone made it first), then the whole chain is proven
    // again on handles. The check pass above set dest_acls, or it failed.
    let dest_acls = dest_acls.ok_or_else(|| format!("{}: destination not checked", def.dir))?;
    if !dir_exists {
        win::create_dir_secure(&dirp)?;
    }
    sched_dest_chain(&dirp, dest_acls)?;
    // the destination key: 32 random bytes, born SYSTEM/Administrators-only
    // (CREATE_NEW; a leftover from an earlier add is replaced), whose SHA-256
    // the definition records. The run checks the volume and then this key. A
    // stick crafted with the volume's GUID cannot carry the key, because it
    // cannot be read off this host without admin rights.
    let keyp = dirp.join(schedule::key_file(&name));
    if std::fs::symlink_metadata(&keyp).is_ok() {
        std::fs::remove_file(&keyp).map_err(|e| format!("{}: {e}", keyp.display()))?;
    }
    let mut key = [0u8; schedule::KEY_LEN];
    win::random_bytes(&mut key)?;
    write_new(&keyp, &key)?;
    if dest_acls {
        win::acl_check(&keyp)?;
    }
    def.dest_key = schedule::key_hash(&key);

    // never open a file that already exists: same-named leftovers (a planted
    // DACL would carry over to our content) are deleted first — a leftover
    // that refuses to delete fails the add. symlink_metadata, not exists(): a
    // dangling link would pass exists() and then be created through
    let deftmp = PathBuf::from(format!("{}.tmp", defpath.display()));
    let xmlpath = sdir.join(format!("{name}.task.xml"));
    for p in [&defpath, &deftmp, &xmlpath] {
        if std::fs::symlink_metadata(p).is_ok() {
            std::fs::remove_file(p).map_err(|e| format!("{}: {e}", p.display()))?;
        }
    }
    // the definition: CREATE_NEW .tmp + durable rename, then prove its ACL —
    // an ACL that does not verify deletes the file and fails the add
    write_new(&deftmp, def.text().as_bytes())?;
    win::rename_durable(&deftmp, &defpath)?;
    if let Err(e) = win::acl_check(&defpath) {
        let _ = std::fs::remove_file(&defpath);
        return Err(e);
    }
    // the task XML schtasks reads: CREATE_NEW at the final path, ACL-checked
    // before it is handed over — never renamed into place, never pre-existing
    let exe = win::normalized_exe().map_err(|e| format!("exe: {e}"))?.to_string_lossy().into_owned();
    let xml = schedule::task_xml(&exe, &def, &next);
    // schtasks' /XML input is UTF-16: BOM + little-endian
    let mut xbytes = vec![0xFF, 0xFE];
    for u in xml.encode_utf16() {
        xbytes.extend(u.to_le_bytes());
    }
    write_new(&xmlpath, &xbytes)?;
    if let Err(e) = win::acl_check(&xmlpath) {
        let _ = std::fs::remove_file(&xmlpath);
        return Err(e);
    }
    let (rc, out) = win::schtasks(&["/Create", "/TN", &tname, "/XML", &xmlpath.to_string_lossy()])?;
    let _ = std::fs::remove_file(&xmlpath);
    if rc != 0 {
        return Err(format!("schtasks /Create failed (exit {rc}): {}", out.trim()));
    }
    runlog::note(&[plan_line, format!("wrote {} and registered {tname}", defpath.display())]);
    done(std::time::Instant::now());
    Ok(())
}

/// One `schedule list` entry: the parsed definition (+ task existence + the
/// last-run record) or the reason it is invalid.
fn sched_list_entries() -> Result<Vec<json::SchedEntry>, String> {
    let sdir = schedules_dir();
    let mut out = Vec::new();
    if sdir.is_dir() {
        let mut names: Vec<String> = Vec::new();
        for e in std::fs::read_dir(&sdir).map_err(|e| format!("{}: {e}", sdir.display()))? {
            let e = e.map_err(|e| format!("{}: {e}", sdir.display()))?;
            let name = e.file_name().to_string_lossy().into_owned();
            if let Some(stem) = name.strip_suffix(".txt")
                && schedule::valid_name(stem)
            {
                names.push(stem.to_string());
            }
        }
        names.sort();
        for stem in names {
            let p = sdir.join(format!("{stem}.txt"));
            let r = (|| -> Result<schedule::Def, String> {
                let t = std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))?;
                schedule::Def::parse(&t)
            })();
            let task = win::task_exists(&schedule::task_name(&stem)).unwrap_or(false);
            // the last-run record: absent or unreadable parses as None — the
            // definition's own validity decides the row, not the log
            let last = std::fs::read_to_string(sdir.join(format!("{stem}.last.txt")))
                .ok()
                .and_then(|t| schedule::Last::parse(&t).ok());
            out.push((stem, r.map(|d| (d, task, last))));
        }
    }
    Ok(out)
}

fn cmd_sched_list(_args: &[String]) -> Result<(), String> {
    let entries = sched_list_entries()?;
    if json::enabled() {
        json::emit(&json::schedule_list(&entries, &win::local_now()));
        return Ok(());
    }
    if entries.is_empty() {
        println!("no schedules");
        return Ok(());
    }
    for (stem, r) in &entries {
        match r {
            Ok((d, task, last)) => {
                let next = schedule::next_run(&d.every, d.at, &win::local_now());
                println!(
                    "{stem}: {} {}:{:02} -> {} (full every {}, keep {}){}",
                    d.every.text(),
                    d.at.0,
                    d.at.1,
                    d.dir,
                    d.full_every,
                    d.keep_chains,
                    if *task { "" } else { "  [no task]" }
                );
                println!("        on volume {}", d.dest_volume);
                println!("        next run {:04}-{:02}-{:02} {:02}:{:02}", next.y, next.mo, next.d, next.h, next.mi);
                if let Some(l) = last {
                    println!("        last: {} {} at {}{}{}", l.state, l.kind, runlog::utc(l.ended), if l.file.is_empty() { String::new() } else { format!(" -> {}", l.file) }, if l.error.is_empty() { String::new() } else { format!(" — {}", l.error) });
                }
            }
            Err(e) => println!("{stem}: invalid definition — {e}"),
        }
    }
    Ok(())
}

fn cmd_sched_remove(args: &[String]) -> Result<(), String> {
    let (o, kv) = parse_opts(args)?;
    let pos: Vec<&String> = kv.iter().filter(|(k, _)| k.is_empty()).map(|(_, v)| v).collect();
    if pos.len() != 1 {
        return Err("need <name>".into());
    }
    let name = pos[0].as_str();
    if !schedule::valid_name(name) {
        return Err(format!("bad schedule name {name:?}"));
    }
    if json::enabled() && o.apply && !confirm::yes() {
        return Err("--json with --apply requires --yes (the GUI does the confirmation); nothing was written".into());
    }
    let sdir = schedules_dir();
    let defpath = sdir.join(format!("{name}.txt"));
    let tname = schedule::task_name(name);
    let has_def = defpath.exists();
    let has_task = win::task_exists(&tname)?;
    if !has_def && !has_task {
        return Err(format!("no schedule {name:?} (no definition, no task)"));
    }
    let mut plan = vec![format!("remove schedule {name}")];
    if has_task {
        plan.push(format!("  delete task {tname}"));
    }
    if has_def {
        plan.push(format!("  delete {}", defpath.display()));
    }
    plan.push(tl("  イメージファイルは一切削除しません", "  image files are never deleted").to_string());
    if json::enabled() {
        json::emit(&json::schedule_decision(name, "remove", None, &defpath.to_string_lossy(), 0, 0, &[], o.apply));
    } else {
        for l in &plan {
            println!("{l}");
        }
    }
    if !o.apply {
        dry_run();
        return Ok(());
    }
    // the source disk may be gone by now: gate on its identity when it can be
    // resolved, else on the generic setting prompt
    let src_id = std::fs::read_to_string(&defpath)
        .ok()
        .and_then(|t| schedule::Def::parse(&t).ok())
        .and_then(|d| sched_find_source(&d).ok())
        .and_then(|(n, _)| Disk::open_if_exists(n).ok().flatten())
        .map(|d| d.identity());
    match &src_id {
        Some(id) => confirm::gate("partmove", &[("schedule", id)], &plan)?,
        None => confirm::gate_setting("partmove", &plan)?,
    }
    if has_task {
        let (rc, out) = win::schtasks(&["/Delete", "/TN", &tname, "/F"])?;
        if rc != 0 {
            return Err(format!("schtasks /Delete failed (exit {rc}): {}", out.trim()));
        }
    }
    if has_def {
        std::fs::remove_file(&defpath).map_err(|e| format!("{}: {e}", defpath.display()))?;
        let _ = std::fs::remove_file(sdir.join(format!("{name}.last.txt")));
        let _ = std::fs::remove_file(sdir.join(format!("{name}.lock")));
    }
    runlog::note(&[format!("removed schedule {name} (task and definition; images untouched)")]);
    done(std::time::Instant::now());
    Ok(())
}

fn cmd_sched_run(args: &[String]) -> Result<(), String> {
    let (o, kv) = parse_opts(args)?;
    let pos: Vec<&String> = kv.iter().filter(|(k, _)| k.is_empty()).map(|(_, v)| v).collect();
    if pos.len() != 1 {
        return Err("need <name>".into());
    }
    let name = pos[0].as_str();
    if !schedule::valid_name(name) {
        return Err(format!("bad schedule name {name:?}"));
    }
    if json::enabled() && o.apply && !confirm::yes() {
        return Err("--json with --apply requires --yes (the GUI does the confirmation); nothing was written".into());
    }
    let started = now_epoch();
    let sdir = schedules_dir();
    let defpath = sdir.join(format!("{name}.txt"));
    let lastpath = sdir.join(format!("{name}.last.txt"));

    // every --apply run records its outcome in last.txt; a dry run writes nothing
    let r = sched_run_body(name, &sdir, &defpath, o.apply);
    if o.apply {
        let (state, kind, file, bytes, deleted, error) = match &r {
            Ok((kind, file, bytes, deleted)) => ("ok", *kind, file.clone(), *bytes, deleted.clone(), String::new()),
            Err(e) => ("error", "none", String::new(), 0, Vec::new(), e.clone()),
        };
        let last = schedule::Last { state, started, ended: now_epoch(), kind, file, bytes, deleted, error };
        // last.txt lands only when the path is still ours at write time: a
        // reparse point substituted for root/schedules since the trust check
        // must not get a SYSTEM rename through it. ACL-caused failures still
        // record — only a swapped directory suppresses the write.
        let root = sdir.parent().unwrap_or(sdir.as_path());
        let trust = [root, sdir.as_path()].iter().all(|p| {
            std::fs::symlink_metadata(p).is_ok() && !win::is_reparse(p).unwrap_or(true)
        });
        if !trust {
            eprintln!("warning: {}: parent became a reparse point; last record not written", lastpath.display());
            return r.map(|_| ());
        }
        // a fresh .tmp under CREATE_NEW — a planted one must never be opened
        let ltmp = PathBuf::from(format!("{}.tmp", lastpath.display()));
        if std::fs::symlink_metadata(&ltmp).is_ok() {
            let _ = std::fs::remove_file(&ltmp);
        }
        if let Err(e) = write_new(&ltmp, last.text().as_bytes()).and_then(|()| win::rename_durable(&ltmp, &lastpath)) {
            eprintln!("warning: {}: {e}", lastpath.display());
        }
    }
    r.map(|_| ())
}

/// The locked, ACL-checked body of `schedule run`. Returns the backup kind, the
/// written file, its bytes and the retention-deleted names on success.
fn sched_run_body(
    name: &str,
    sdir: &Path,
    defpath: &Path,
    apply: bool,
) -> Result<(&'static str, String, u64, Vec<String>), String> {
    // the task runs as SYSTEM, so every path SYSTEM reads or writes through is
    // checked before the definition is even opened: %ProgramData%\disk-manage,
    // schedules, logs (the run log's home), the definition — none may be a
    // reparse point (a planted junction would redirect SYSTEM's I/O) and none
    // may be writable by anyone but SYSTEM/Administrators. `logs` may not exist
    // yet; a checked root makes a fresh one safe.
    let root = programdata_dir();
    let logs = runlog::default_path("partmove").parent().map(Path::to_path_buf).unwrap_or_else(|| root.join("logs"));
    // the run log itself, when it exists: SYSTEM appends to it, so it must not
    // be a reparse point, must carry the trusted DACL — and must have exactly
    // one directory entry: a planted hard link would make SYSTEM append to a
    // file it never chose
    let log = logs.join("partmove.log");
    // symlink_metadata, not exists(): a dangling junction/link still shows
    // and is then refused below — exists() follows and would hide it
    let mut chain = vec![root.as_path(), sdir, defpath];
    if std::fs::symlink_metadata(&logs).is_ok() {
        chain.push(&logs);
    }
    if std::fs::symlink_metadata(&log).is_ok() {
        chain.push(log.as_path());
    }
    for p in &chain {
        if win::is_reparse(p)? {
            return Err(format!("{}: a reparse point cannot hold schedule state", p.display()));
        }
        win::acl_check(p)?;
    }
    if std::fs::symlink_metadata(&log).is_ok() && win::link_count(&log)? != 1 {
        return Err(format!("{}: shared by another name; refusing to append", log.display()));
    }
    let _lock = win::sched_lock(&sdir.join(format!("{name}.lock")))?;
    let text = std::fs::read_to_string(defpath).map_err(|e| format!("{}: {e}", defpath.display()))?;
    let def = schedule::Def::parse(&text)?;
    if def.name != name {
        return Err(format!("{}: definition names itself {:?}, not {name:?}", defpath.display(), def.name));
    }
    // the destination, before anything there is read or deleted. Its drive
    // letter must still name the volume add vetted: a user who can plug in a
    // stick can give it the letter while the real one is away. Then the
    // chain: add created or vetted it, but a folder someone else can change
    // today could have a junction swapped in, and the image would follow it
    // to their volume
    let dest_dir = PathBuf::from(&def.dir);
    let (dest_vol, dest_acls) = sched_dest_volume(&dest_dir).map_err(|e| format!("--dir {}: {e}", def.dir))?;
    if !dest_vol.eq_ignore_ascii_case(&def.dest_volume) {
        return Err(format!(
            "--dir {}: the drive now holds volume {dest_vol}, not {} that the schedule was added with; refusing to write there (remove the schedule and add it again to use this volume)",
            def.dir, def.dest_volume
        ));
    }
    sched_dest_chain(&dest_dir, dest_acls)?;
    sched_dest_key(&dest_dir, &def, dest_acls)?;

    let (dnum, sp) = sched_find_source(&def)?;
    let src = Disk::open(dnum, false)?;
    src.check_source()?;
    let ss = src.sector_size as u64;
    let boot = win::read_sector(&src, sp.start, ss.max(512))?;
    let geom = NtfsGeom::parse(&boot);
    let mounted = win::volume_at(dnum, sp.start)?;

    // the live source head, for the "geometry changed -> full" test
    let live_head = image::Head {
        version: image::VERSION,
        compressed: false,
        incremental: false,
        sector_size: ss,
        bps: geom.map(|g| g.bytes_per_sector).unwrap_or(0),
        cluster: geom.map(|g| g.cluster_size).unwrap_or(0),
        total_sectors: geom.map(|g| g.total_sectors).unwrap_or(0),
        disk_guid: def.disk_guid,
        part_guid: def.part_guid,
        ptype: sp.ptype,
        attrs: sp.attrs,
        part_length: sp.length,
        data_bytes: 0,
    };

    let files = sched_candidates(&def, dest_acls)?;
    let mut cands: Vec<schedule::Cand> = files
        .iter()
        .enumerate()
        .map(|(i, (p, img))| schedule::Cand {
            name: p.file_name().and_then(|s| s.to_str()).unwrap_or(""),
            idx: i,
            img,
        })
        .collect();
    let mut chs = schedule::chains(&cands);
    let cur = schedule::current(&cands, &chs);
    // geometry moved since the chain tip? then a new full, not an incremental
    let geom_ok = match cur {
        Some(ci) => image::same_source(&cands[schedule::base_of(&chs, ci)].img.head, &live_head),
        None => true,
    };
    let kind = schedule::next_kind(&chs, cur, def.full_every, geom_ok);
    let full = kind == schedule::Next::Full;

    let (base_path, out_file) = if full {
        (None, schedule::out_name(&def.name, &schedule::stamp(&win::local_now()), true))
    } else {
        let tip = schedule::base_of(&chs, cur.unwrap());
        (Some(files[cands[tip].idx].0.clone()), schedule::out_name(&def.name, &schedule::stamp(&win::local_now()), false))
    };

    // the hypothetical post-run chains: a full starts a fresh chain, an
    // incremental extends the current one — so a dry run previews retention too.
    // The synthetic member marks "the file this run writes", always the newest.
    let mut simg = cur
        .map(|ci| cands[schedule::base_of(&chs, ci)].img.clone())
        .unwrap_or_else(|| image::Image { head: live_head.clone(), h2: None, map: None, exts: Vec::new(), trailer: [0; 32] });
    if simg.h2.is_none() {
        simg.h2 = Some(image::Head2 {
            id: guid::Guid([0; 16]),
            base_id: guid::Guid([0; 16]),
            base_sha: [0; 32],
            block_size: 0,
            num_blocks: 0,
            name: Vec::new(),
            created: 0,
        });
    }
    simg.h2.as_mut().unwrap().created = now_epoch() + 1;
    let synth_idx = cands.len();
    cands.push(schedule::Cand { name: &out_file, idx: usize::MAX, img: &simg });
    if full {
        chs.push(schedule::Chain { members: vec![synth_idx], whole: true });
    } else {
        chs[cur.unwrap()].members.push(synth_idx);
    }
    // retention only ever fires on a new full (verified+published below), so an
    // incremental run previews and performs no deletion
    let dels: Vec<(PathBuf, String)> = if full {
        schedule::retain(&cands, &chs, def.keep_chains as usize)
            .into_iter()
            .filter(|&m| m != synth_idx)
            .filter_map(|m| files.get(cands[m].idx).map(|p| (p.0.clone(), cands[m].name.to_string())))
            .collect()
    } else {
        Vec::new()
    };

    let out_path = PathBuf::from(&def.dir).join(&out_file);
    if std::fs::symlink_metadata(&out_path).is_ok() {
        return Err(format!("{} already exists — refusing to overwrite a scheduled image", out_path.display()));
    }

    // safety checks like `backup`'s (destination room, source writable state);
    // the space estimate is the shared one — live bitmap / raw $Bitmap, not
    // the whole partition length
    let dest_free = win::volume_space(&dest_vol).map(|(_, f)| f);
    let out_on_source = mounted.as_deref() == Some(dest_vol.as_str());
    let (_method, used_est, n_est, mut left_out) = backup_used_estimate(&src, &sp, ss, &geom, &mounted)?;
    let bs = image::block_size(geom.map(|g| g.cluster_size).unwrap_or(ss));
    let est = image::estimate(used_est.unwrap_or(sp.length), n_est.unwrap_or(sp.length.div_ceil(RUN)), def.compress, bs, sp.length);
    let facts = image::SrcFacts {
        ntfs: geom.is_some(),
        moving: sp.ptype == guid::MOVING,
        bitlocker: bitlocker::is_encrypted(&boot),
        out_on_source,
        dest_free,
        est,
    };
    let mut checks = image::backup_checks(sp.number, &facts);
    if let Some(bp) = &base_path {
        checks.push(alloc::Check::new(
            "base",
            alloc::Status::Ok,
            tl("ベースイメージ", "Base image"),
            bp.file_name().and_then(|s| s.to_str()).unwrap_or("?").to_string(),
        ));
    }

    let kind_s = if full { "full" } else { "incr" };
    let src_id = src.identity();
    let plan_line = format!(
        "schedule {name}: {} backup disk {dnum} #{} {} -> {} ({} chains kept of {}, base {})",
        kind_s,
        sp.number,
        gib(sp.length),
        out_path.display(),
        def.keep_chains,
        chs.len(),
        base_path.as_ref().and_then(|p| p.file_name().and_then(|s| s.to_str())).unwrap_or("-")
    );
    let del_names: Vec<String> = dels.iter().map(|(_, n)| n.clone()).collect();
    if json::enabled() {
        json::emit(&json::schedule_decision(
            name,
            kind_s,
            base_path.as_ref().and_then(|p| p.file_name().and_then(|s| s.to_str())),
            &out_path.to_string_lossy(),
            chs.len() as u64,
            def.keep_chains,
            &del_names,
            apply,
        ));
    } else {
        println!("{plan_line}");
        for (i, ch) in chs.iter().enumerate() {
            println!(
                "        chain {}: {} image{}{}",
                i + 1,
                ch.members.len(),
                if ch.members.len() == 1 { "" } else { "s" },
                if ch.whole { "" } else { "  (broken)" }
            );
        }
        if !del_names.is_empty() {
            println!("        retention deletes: {}", del_names.join(", "));
        }
        print_checks(&checks);
        println!("{}", src_id.summary("source"));
    }
    if let Some(e) = first_fail(&checks) {
        return Err(e);
    }
    if !apply {
        dry_run();
        return Ok((if full { "full" } else { "incr" }, out_file.clone(), 0, del_names));
    }
    confirm::gate("partmove", &[("source", &src_id)], std::slice::from_ref(&plan_line))?;

    // the snapshot and an incremental's hash pass come between the checks
    // above and the image's first byte: a stick swapped in meanwhile must get
    // none of it. The new file's own handle names the volume it is really on,
    // the letter must still name that volume, and the key proves it is this
    // destination (a byte copy has the GUID, never the key). A swap after
    // this leaves the handle on a volume that is gone: writes fail, never move
    let recheck = |f: &std::fs::File| -> Result<(), String> {
        let on = win::volume_of_handle(f)?;
        let (now, acls) = sched_dest_volume(&dest_dir).map_err(|e| format!("--dir {}: {e}", def.dir))?;
        if !on.eq_ignore_ascii_case(&def.dest_volume) || !now.eq_ignore_ascii_case(&def.dest_volume) {
            return Err(format!(
                "--dir {}: the destination changed during the run (the image file is on {on}, the drive holds {now}, the schedule was added with {}); nothing was written",
                def.dir, def.dest_volume
            ));
        }
        sched_dest_chain(&dest_dir, acls)?;
        sched_dest_key(&dest_dir, &def, acls)
    };
    let t0 = std::time::Instant::now();
    let (flen, _total) = backup_apply(
        &src,
        &sp,
        geom,
        mounted,
        def.compress,
        false,
        &out_path.to_string_lossy(),
        base_path.as_ref().and_then(|p| p.to_str()),
        def.disk_guid,
        sp.number,
        &mut left_out,
        Some(&recheck),
    )?;

    // retention only after a new FULL is verified and published: it retires the
    // older chains. An incremental run never deletes.
    let mut deleted = Vec::new();
    if full {
        for (p, n) in &dels {
            std::fs::remove_file(p).map_err(|e| format!("retention delete {n}: {e}"))?;
            deleted.push(n.clone());
        }
    }
    runlog::note(&[plan_line, format!("wrote {flen} bytes to {}", out_path.display()), format!("deleted: {}", deleted.join(", "))]);
    if json::enabled() {
        json::emit(&json::backup_done(t0.elapsed().as_secs(), flen, &out_path.to_string_lossy()));
    } else {
        println!("  {} -> {} done", gib(flen), out_path.display());
    }
    Ok((kind_s, out_file, flen, deleted))
}

// Validate wipe's narrow grammar before the shared parser sees it.  `parse_opts`
// understands every command's flags, so accepting `--part 2` here would make
// a user intend a partition wipe but leave `pnum` absent (whole disk).
fn check_wipe_args(args: &[String]) -> Result<(), String> {
    let mut seen = std::collections::HashSet::new();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        let needs_value = matches!(arg.as_str(), "--expect-device" | "--crash-after");
        if matches!(arg.as_str(), "--apply" | "--allow-system-disk" | "--force-system" | "--trim" | "--verify") || needs_value {
            if !seen.insert(arg.as_str()) {
                return Err(format!("wipe option {arg} was given more than once"));
            }
            if needs_value {
                let value = args.get(i + 1).ok_or_else(|| format!("wipe option {arg} needs a value"))?;
                if value.starts_with("--") {
                    return Err(format!("wipe option {arg} needs a value"));
                }
                i += 1;
            }
        } else if arg.starts_with("--") {
            return Err(format!("wipe does not support {arg}"));
        }
        i += 1;
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn wipe_rejects_other_commands_options_before_opening_a_disk() {
    let args = |xs: &[&str]| xs.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
    for bad in [
        args(&["7", "--part", "2"]),
        args(&["7", "--size", "1G"]),
        args(&["7", "--journal", "x"]),
        args(&["7", "--verify", "--verify"]),
        args(&["7", "--expect-device", "v2:1::-:-", "--expect-device", "v2:1::-:-"]),
    ] {
        assert!(check_wipe_args(&bad).is_err(), "{bad:?}");
    }
    assert!(check_wipe_args(&args(&["7", "2", "--trim", "--verify", "--crash-after", "1"])).is_ok());
}

// `wipe <disk#> [<part#>] [--trim] [--verify]`: zero-fill one partition's byte
// range — its GPT entry stays, the table is never written, so a crash mid-wipe
// cannot damage it — or, without <part#>, the whole disk, table included (the
// zero-fill writes front to back, so a whole-disk wipe destroys the table first:
// a crash must not leave a valid table above half-wiped partitions). Wiping is
// idempotent, so it carries no journal — a crashed run is simply run again.
fn cmd_wipe(args: &[String]) -> Result<(), String> {
    check_wipe_args(args)?;
    let (o, kv) = parse_opts(args)?;
    let pos: Vec<&String> = kv.iter().filter(|(k, _)| k.is_empty()).map(|(_, v)| v).collect();
    let has = |k: &str| kv.iter().any(|(key, _)| key == k);
    if pos.is_empty() || pos.len() > 2 {
        return Err("need <disk#> [<part#>] [--trim] [--verify]".into());
    }
    let disk: u32 = pos[0].parse().map_err(|_| "bad disk number")?;
    let pnum: Option<u32> = pos
        .get(1)
        .map(|v| v.parse::<u32>().map_err(|_| "bad partition number"))
        .transpose()?;
    let (trim_flag, verify_flag) = (has("--trim"), has("--verify"));
    if json::enabled() && o.apply && !confirm::yes() {
        return Err("--json with --apply requires --yes (the GUI does the confirmation); nothing was written".into());
    }
    if o.journal.exists() {
        return Err(format!("journal {} exists: an earlier operation is unfinished, use `resume`", o.journal.display()));
    }
    if pnum.is_some() {
        // partition wipes follow delete's --allow-system-disk rule; a whole-disk
        // wipe is refused on the system disk unconditionally — the disk_checks
        // "windows" entry is a Fail no flag downgrades, so it never reaches here
        check_system_disk(disk, &o)?;
    }
    // Preserve this write-capable handle from planning through confirmation
    // and the first byte.  A target without a serial or GPT GUID cannot be
    // safely reopened by a potentially reused disk number.
    let d = Disk::open(disk, o.apply)?;
    let vols = win::volumes()?;
    let mut checks = Vec::new();
    let (part, start, length) = match pnum {
        Some(n) => {
            let p = d.layout()?.find_num(n).ok_or(format!("partition {n} not found"))?.clone();
            let (st, mut c) = part_status(&d, &p, &vols);
            c.extend(partops::protect_checks(partops::Op::Wipe, &p.ptype, &st, o.force_system));
            checks.append(&mut c);
            (Some(p.clone()), p.start, p.length)
        }
        None => {
            // the whole disk: every volume on it is locked+dismounted first (a
            // live pagefile cannot be), the BitLocker signatures are counted,
            // and the system disk is refused outright
            let system = win::system_disk()? == disk;
            let on_disk: Vec<&win::Volume> = vols.iter().filter(|v| v.extents.iter().any(|&(dd, _, _)| dd == disk)).collect();
            let letters: Vec<String> = on_disk
                .iter()
                .flat_map(|v| win::volume_letters(&v.dev))
                .map(|l| l.to_ascii_uppercase())
                .collect();
            let (pagefiles, pf_err) = match win::pagefile_state() {
                Ok((active, configured)) => {
                    let pf: Vec<String> = active.iter().chain(&configured).filter_map(|e| pagefile::letter(e)).collect();
                    (letters.iter().filter(|l| pf.contains(l)).cloned().collect(), None)
                }
                // a pagefile blocks the volume lock, not the check: warn and let the
                // lock attempt report the real refusal if one is there
                Err(e) => (Vec::new(), Some(e)),
            };
            let (mut bitlocked, mut unreadable) = (0usize, 0usize);
            if let Ok(fl) = d.full_layout() {
                for p in &fl.parts {
                    let mut b = [0u8; 512];
                    match partmove::clone::ReadAt::read_at(&d, p.start, &mut b) {
                        Ok(()) if bitlocker::is_encrypted(&b) => bitlocked += 1,
                        Err(_) => unreadable += 1,
                        _ => {}
                    }
                }
            }
            checks.extend(wipe::disk_checks(system, on_disk.len(), &pagefiles, bitlocked, o.force_system));
            if let Some(e) = pf_err {
                checks.push(alloc::Check::new(
                    "pagefile",
                    alloc::Status::Warn,
                    tl("ページファイル", "Pagefile"),
                    tr!("ページファイルの設定を読めませんでした ({e})", "cannot read the pagefile settings ({e})"),
                ));
            }
            if unreadable > 0 {
                checks.push(alloc::Check::new(
                    "bitlocker",
                    alloc::Status::Warn,
                    "BitLocker",
                    tr!(
                        "{unreadable} 個のパーティションの先頭セクタを読めず BitLocker の有無を確認できませんでした",
                        "cannot read the first sector of {unreadable} partition(s) to check for BitLocker"
                    ),
                ));
            }
            (None, 0, d.size)
        }
    };
    let id = d.identity();
    let plan_line = match &part {
        Some(p) => format!(
            "wipe disk {disk}: partition #{} ({}, {} at {}){}{}",
            p.number,
            p.ptype.type_name(),
            mib(p.length),
            mib(p.start),
            if verify_flag { " +verify" } else { "" },
            if trim_flag { " +trim" } else { "" }
        ),
        None => format!(
            "wipe disk {disk}: whole disk ({} — every byte, partition table included){}{}",
            gib(length),
            if verify_flag { " +verify" } else { "" },
            if trim_flag { " +trim" } else { "" }
        ),
    };
    if json::enabled() {
        json::emit(&json::wipe_plan(disk, part.as_ref(), start, length, verify_flag, trim_flag, &checks, o.apply, &id));
    } else {
        println!("{plan_line}");
        print_checks(&checks);
        print!("{}", id.render("target"));
    }
    if let Some(e) = first_fail(&checks) {
        return Err(e);
    }
    if !o.apply {
        dry_run();
        return Ok(());
    }
    check_expected_device(&o, &id, &id)?;
    confirm::gate("partmove", &[("target", &id)], std::slice::from_ref(&plan_line))?;
    // The handle binds the physical device. A partition can still change
    // while the operator is reading the confirmation prompt.
    check_expected_device(&o, &id, &d.identity())?;
    if let Some(ref p) = part && d.layout()?.find_num(p.number) != Some(p) {
        return Err("wipe partition changed since the plan; re-run".into());
    }
    // every volume overlapping the wiped range is locked and dismounted for the
    // whole operation — the handles lock_volume stashes on the Disk hold them
    // through the writes, the verify pass and the TRIM
    d.lock_volume(start, length)?;
    let t0 = std::time::Instant::now();
    let mut zeros = d.buffer(engine::MAX_CHUNK as usize);
    wipe::run(&d, start, length, zeros.as_mut(), o.crash_after, &mut phase_progress("wipe"))?;
    if verify_flag {
        if !json::enabled() {
            eprintln!();
        }
        let mut buf = d.buffer(engine::MAX_CHUNK as usize);
        wipe::verify(&d, start, length, buf.as_mut(), &mut phase_progress("verify"))?;
    }
    // --trim is best effort by design: the zero-fill already did the data
    // destruction; a device that answers "no TRIM" (or a failed DSM) is reported
    // and the wipe still counts as done
    let trim_state = if !trim_flag {
        None
    } else {
        Some(match d.trim_supported() {
            Some(true) => match d.trim(start, length) {
                Ok(()) => "done",
                Err(e) => {
                    json::warn(&format!("trim failed: {e}"));
                    "failed"
                }
            },
            _ => {
                json::warn("trim: the device does not report TRIM support, skipping");
                "unsupported"
            }
        })
    };
    if !json::enabled() && trim_state == Some("done") {
        eprintln!("\ntrim issued");
    }
    if part.is_none() {
        // the table reads as cleared only after Windows re-enumerates the disk
        d.refresh();
    }
    if !json::enabled() {
        eprintln!();
    }
    runlog::note(&[plan_line]);
    if json::enabled() {
        json::emit(&json::wipe_done(t0.elapsed().as_secs(), verify_flag, trim_state));
    } else {
        println!("done in {}s", t0.elapsed().as_secs());
    }
    Ok(())
}

// ---- PreOS execution (issue #14) ----
// The host reserves a move: the consented step list is written as a signed
// queue on a partition disjoint from every range it writes, a WinRE-derived
// image with partmove injected is staged, and a copied BCD entry is armed for a
// single boot. `preos-run` inside that image replays the queue through the same
// journaled engine, writes result.txt and reboots. Everything deciding is in
// partmove::preos; here is the file/BCD/DISM plumbing.

struct FilePreosJournal<'a>(&'a Path);

impl preos::Store for FilePreosJournal<'_> {
    fn save(&mut self, j: &preos::Journal) -> Result<(), String> {
        write_journal(self.0, &j.to_signed())
    }

    fn remove(&mut self) -> Result<(), String> {
        std::fs::remove_file(self.0).map_err(|e| format!("remove journal: {e}"))
    }
}

fn programdata_dir() -> PathBuf {
    PathBuf::from(std::env::var("ProgramData").unwrap_or_else(|_| r"C:\ProgramData".into())).join("disk-manage")
}

fn preos_state_path() -> PathBuf {
    programdata_dir().join("preos-state.txt")
}

fn save_state(st: &preos::HostState) -> Result<(), String> {
    std::fs::create_dir_all(programdata_dir()).map_err(|e| format!("{}: {e}", programdata_dir().display()))?;
    write_journal(&preos_state_path(), &st.to_text())
}

fn load_state() -> Result<Option<preos::HostState>, String> {
    let p = preos_state_path();
    if !p.exists() {
        return Ok(None);
    }
    let t = std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))?;
    preos::HostState::from_text(&t).map(Some)
}

/// The current UTC instant for result.txt.
fn now_iso() -> String {
    let s = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    preos::iso8601(s)
}

/// (disk number, GPT layout) of every disk that answers. Disk numbers have gaps;
/// a disk that opens but is not GPT can hold no queue files and matches no queue
/// GUID, so it is skipped rather than fatal — but an entirely unreadable set is.
fn all_layouts() -> Result<Vec<(u32, engine::Layout)>, String> {
    let mut out = Vec::new();
    for n in 0..64 {
        if let Ok(d) = Disk::open(n, false)
            && let Ok(l) = d.layout()
        {
            out.push((n, l));
        }
    }
    if out.is_empty() {
        Err("no GPT disk could be read".into())
    } else {
        Ok(out)
    }
}

/// Every partition that could hold the queue files, classified for preos::pick.
fn preos_sites(layouts: &[(u32, engine::Layout)]) -> Vec<preos::Site> {
    layouts
        .iter()
        .flat_map(|(n, l)| {
            l.parts.iter().filter_map(move |p| {
                preos::Class::of(&p.ptype).map(|class| preos::Site {
                    disk: *n,
                    disk_guid: l.disk_guid,
                    class,
                    part_id: p.id,
                    number: p.number,
                    start: p.start,
                    length: p.length,
                })
            })
        })
        .collect()
}

/// (current disk number, partition number, byte offset) of the partition a
/// HostState names — GUIDs, because disk numbers shift across boots.
fn find_part(disk_guid: &guid::Guid, part: &guid::Guid) -> Result<Option<(u32, u32, u64)>, String> {
    for (n, l) in all_layouts()? {
        if l.disk_guid != *disk_guid {
            continue;
        }
        if let Some(p) = l.find_id(part) {
            return Ok(Some((n, p.number, p.start)));
        }
    }
    Ok(None)
}

/// Mount the partition holding the queue dir at a scratch directory and return
/// (dir, disk, part); unmount with unmount_queue.
fn mount_queue(st: &preos::HostState) -> Result<(PathBuf, u32, u32), String> {
    let (disk, part, _) = find_part(&st.queue_disk_guid, &st.queue_part)?.ok_or("the partition that held the queue is gone")?;
    let mp = programdata_dir().join("preos-qmount");
    let _ = std::fs::remove_dir_all(&mp);
    std::fs::create_dir_all(&mp).map_err(|e| format!("{}: {e}", mp.display()))?;
    win::mount_dir(disk, part, &mp)?;
    Ok((mp.join(preos::DIR), disk, part))
}

fn unmount_queue(disk: u32, part: u32) {
    let _ = win::unmount_dir(disk, part, &programdata_dir().join("preos-qmount"));
    let _ = std::fs::remove_dir_all(programdata_dir().join("preos-qmount"));
}

/// `move --preos`/`allocate --preos`: the confirmed plan becomes a PreOS queue
/// instead of running now. All checks run on the host before anything is
/// staged; the queue exists first, then the image, then the BCD entry — a
/// failure anywhere rolls the whole reservation back (preos_cleanup is
/// idempotent). `system` is the GUID of the running Windows' own partition when
/// a queued step touches it: that step gets the boot default pinned while it
/// is in flight (#63).
fn preos_reserve_plan(q: &preos::Journal, l: &engine::Layout, system: Option<&guid::Guid>) -> Result<(), String> {
    let (writes, sites, site) = preos_reserve_checks(q, l, true)?;
    match preos_reserve_inner(q, &site, system, &writes, &sites) {
        Err(e) => {
            if let Ok(Some(st)) = load_state() {
                let _ = preos_cleanup(&st);
                // a rolled-back reservation is no queue: the next one must not be refused
                let _ = std::fs::remove_file(preos_state_path());
            }
            Err(e)
        }
        Ok(()) => Ok(()),
    }
}

/// What `preos_reserve_checks` settles: the pending steps' write ranges, the
/// candidate sites, and the one picked for the queue.
type ReserveSite = (Vec<(u64, u64)>, Vec<preos::Site>, preos::Site);

/// The reservation's refusals that write nothing — an unfinished queue, a write
/// over the ESP/MSR, no safe place for the queue — and the site it picks (a
/// queue PreOS finished ok is history and is cleared here). allocate --preos
/// runs them before its online shrink as well, so they refuse with the disk
/// unchanged. `validate`: false only for that early pass — the queue still
/// holds the shrink pending, which `Journal::validate` refuses by design; the
/// queue is validated after the shrink, on the post-shrink layout.
fn preos_reserve_checks(q: &preos::Journal, l: &engine::Layout, validate: bool) -> Result<ReserveSite, String> {
    // the plan's hibernation checks ran before the confirmation, which can wait
    // indefinitely: a disk with a hibernated Windows attached meanwhile must
    // refuse before the first write — clearing a finished queue below mounts
    // and deletes, and allocate's online shrink follows this early pass
    preos_gate(&preos_hiber_checks())?;
    if let Some(st) = load_state()? {
        // a queue PreOS finished successfully is history: clear it and go on.
        // Anything else (queued, interrupted, failed) is the user's to look at
        let done = mount_queue(&st).ok().is_some_and(|(dir, d, p)| {
            let (_, result) = read_queue_dir(&dir);
            let pending = !matches!(read_preos_progress(&dir), Ok(None)) || preos_shrink_journal(&dir.join(preos::SHRINK_FILE)).is_some();
            unmount_queue(d, p);
            !pending && result.is_some_and(|r| r.ok)
        });
        if !done {
            return Err("a PreOS queue already exists: `partmove preos --status` shows it, `--cancel` removes it".into());
        }
        preos_cleanup(&st)?;
        std::fs::remove_file(preos_state_path()).map_err(|e| format!("{}: {e}", preos_state_path().display()))?;
    }
    // same validation PreOS repeats before its first write: catch a stale plan now
    if validate {
        q.validate(l)?;
    }
    let writes = q.written_ranges(l);
    if let Some(p) = preos::system_part(l, &writes) {
        return Err(format!(
            "the operation would write over partition #{} ({}): that cannot be queued for PreOS",
            p.number,
            p.ptype.type_name()
        ));
    }
    let layouts = all_layouts()?;
    // the PreOS image has no BitLocker driver: an encrypted partition cannot hold the queue
    // (an unreadable first sector counts as one)
    let sites: Vec<preos::Site> = preos_sites(&layouts)
        .into_iter()
        .filter(|s| {
            let mut b = [0u8; 512];
            Disk::open(s.disk, false).and_then(|d| Dev::read_at(&d, s.start, &mut b)).is_ok_and(|_| !bitlocker::is_encrypted(&b))
        })
        .collect();
    let site = preos::pick(q.disk, &writes, &sites)
        .ok_or("no partition is outside the operation's write ranges and unencrypted: nowhere safe to keep the queue")?
        .clone();
    Ok((writes, sites, site))
}

fn preos_reserve(j: &Journal, l: &engine::Layout, pnum: u32) -> Result<(), String> {
    let q = preos::Journal::initial(
        j.disk,
        j.disk_guid,
        win::new_guid()?,
        vec![alloc::Step::Move { num: pnum, part: j.part_id, orig_type: j.orig_type, from: j.old_start, to: j.new_start, length: j.length }],
    );
    // a C: move gets the boot default pinned while it is in flight (#63)
    let system = (win::system_partition() == Some((j.disk, j.old_start))).then_some(&j.part_id);
    // an encrypted C: gets here only with its protectors suspended (cmd_move)
    preos_reserve_plan(&q, l, system)
}

/// `allocate --preos` (#86): the donor shrink runs online right here —
/// Resize-Partition shrinks even the running C:, while the staged image's
/// diskpart was seen to fail on an NTFS shrink with no diagnosable output.
/// Order: (the confirmation gate and the host checks already ran) the
/// write-free reservation refusals on the whole plan → shrink →
/// re-read the layout and verify the result → write the queue with the shrink
/// recorded done (`Journal::validate`'s done-prefix model expects exactly
/// that) → stage the image → arm the boot, last. A failure after the shrink
/// leaves the freed space unallocated and the queue unarmed — the error says
/// so and how to go on. The moves and the extend stay queued for the image.
fn preos_reserve_alloc(p: &alloc::Plan, disk: u32, l: &engine::Layout) -> Result<(), String> {
    let mut q = preos::Journal::initial(disk, p.disk_guid, win::new_guid()?, p.steps.clone());
    // alloc plans shrink only the donor, as the first step — run it online.
    // Every step the host finishes is journaled done so the queue carries only
    // what PreOS can run.
    // an unfinished queue, an ESP/MSR write or no safe site refuses now, before
    // the shrink changes the disk (q.done is still 0: the whole plan's write
    // ranges cover the post-shrink ones, so what passes here passes again below;
    // validate waits for the post-shrink layout)
    preos_reserve_checks(&q, l, false)?;
    let mut l = l.clone();
    if let Some(alloc::Step::Shrink { num, part, new_len, from_len }) = q.steps.first().cloned() {
        println!(
            "shrinking #{num} online first ({} -> {}): the PreOS image cannot shrink NTFS",
            gib(from_len),
            gib(new_len)
        );
        win::resize_partition(disk, num, new_len).map_err(|e| {
            format!(
                "the online donor shrink failed: {e}\nnothing was queued or armed — the disk is unchanged; \
                 retry `partmove allocate` online or reduce --size"
            )
        })?;
        // verify against the real table, then queue on the post-shrink layout
        l = Dev::layout(&Disk::open(disk, false)?)?;
        let now = l.find_id(&part).map(|p| p.length).unwrap_or(0);
        if now != new_len {
            return Err(format!(
                "the shrink left #{num} at {} bytes, expected {new_len}\nthe freed space stays unallocated and nothing was queued or armed; \
                 run `partmove resize` to grow the partition back, or reserve again",
                now
            ));
        }
        q.done = 1;
    }
    // the boot default pins while a step works on the running Windows' own
    // partition — mid-move that partition cannot boot Windows (#63)
    let system = match win::system_partition() {
        Some((sd, sstart)) if sd == disk => l
            .parts
            .iter()
            .find(|p| p.start == sstart)
            .map(|p| p.id)
            .filter(|id| q.steps.iter().any(|s| *s.part_guid() == *id)),
        _ => None,
    };
    let r = preos_reserve_plan(&q, &l, system.as_ref());
    if q.done > 0 && let Err(e) = &r {
        // the donor already gave its space back: say so, say it is free and
        // safe, and say how to go on — nothing is armed
        return Err(format!(
            "{e}\nthe donor shrink already ran online: #{num_or} is smaller now and the freed space sits unallocated — \
             nothing was armed and no reboot will run the rest. `partmove resize` grows it back, or reserve the allocate again.",
            num_or = p.donor,
        ));
    }
    r
}

/// windows.txt (#99): the running Windows' system partition by disk and
/// partition GUID, whether its hiberfil.sys exists now, and the other BitLocker
/// partitions checked for a hibernated Windows — what PreOS checks before its
/// first write. The encrypted scan runs again here, so a volume locked since the
/// pre-check refuses the reservation instead of going unlisted.
fn preos_windows_ref() -> Result<String, String> {
    let (disk, start) = win::system_partition()
        .ok_or("cannot find the running Windows' system partition, so PreOS could not check that Windows is not hibernated")?;
    let l = Dev::layout(&Disk::open(disk, false)?)?;
    let p = l
        .parts
        .iter()
        .find(|p| p.start == start)
        .ok_or("the running Windows' system partition is not in its disk's GPT, so PreOS could not check that Windows is not hibernated")?;
    let hiberfil = win::root_file_exists(&win::system_drive()?, "hiberfil.sys");
    let (c, other, checked) = preos_encrypted_scan();
    preos_gate(&[c, other])?;
    Ok(preos::WindowsRef { disk: l.disk_guid, part: p.id, hiberfil, checked }.to_text())
}

/// The PreOS pre-checks as a gate: a Fail refuses, a Warn is printed.
fn preos_gate(checks: &[alloc::Check]) -> Result<(), String> {
    for c in checks {
        match c.status {
            alloc::Status::Fail => return Err(format!("pre-check failed: {} — {} ({})", c.name, c.detail, c.fix)),
            alloc::Status::Warn => json::warn(&c.detail),
            alloc::Status::Ok => {}
        }
    }
    Ok(())
}

/// #99, while reserving: every BitLocker partition but the running Windows' own
/// system partition (preos_hiber_checks has its rule). PreOS cannot read any of
/// them — the image has no BitLocker driver — so each is checked here for a
/// hibernated Windows: unlocked with no hibernation image passes, and windows.txt
/// lists it. Locked, unreadable, holding an image, or on a disk without a GPT
/// (windows.txt names partitions by GUID) fails. PreOS refuses an encrypted
/// partition the list does not name, so this only spares a refusal at boot.
///
/// The plain volumes are checked here too (the second Check): a hibernated
/// Windows on one would be caught at boot, but by then the reservation has
/// already written its queue, image and BCD entry (and `allocate --preos` has
/// shrunk the donor) under it. A disk that cannot be inventoried fails both:
/// whatever it holds goes unchecked.
fn preos_encrypted_scan() -> (alloc::Check, alloc::Check, Vec<(guid::Guid, guid::Guid)>) {
    use alloc::{Check, Status};
    let sys = win::system_partition();
    let (mut checked, mut bad, mut plain_bad) = (Vec::new(), Vec::new(), Vec::new());
    let disks = win::disk_numbers().unwrap_or_else(|e| {
        bad.push(tr!("ディスクの一覧を取得できません ({e})", "cannot list the disks ({e})"));
        Vec::new()
    });
    for n in disks {
        let d = match Disk::open_if_exists(n) {
            Ok(Some(d)) => d,
            Ok(None) => continue,
            // an empty card-reader slot fails already at open (the geometry ioctl)
            Err(e) if win::no_media(&e) => continue,
            Err(e) => {
                bad.push(tr!("disk {n}: 開けません ({e})", "disk {n}: cannot open it ({e})"));
                continue;
            }
        };
        let l = match d.full_layout() {
            Ok(l) => l,
            // an empty card-reader slot: no medium, no volume
            Err(e) if win::no_media(&e) => continue,
            Err(e) => {
                bad.push(tr!("disk {n}: パーティションを読めません ({e})", "disk {n}: cannot read its partitions ({e})"));
                continue;
            }
        };
        for p in &l.parts {
            if sys == Some((n, p.start)) {
                continue;
            }
            let mut b = [0u8; 512];
            let read = Dev::read_at(&d, p.start, &mut b);
            let gpt = l.style as i32 == PARTITION_STYLE_GPT;
            let at = win::volume_at(n, p.start);
            let dev = at.as_ref().ok().cloned().flatten();
            let name = match dev.as_deref().and_then(|v| win::volume_letters(v).into_iter().next()) {
                Some(letter) => format!("{letter} (disk {n} #{})", p.number),
                None => format!("disk {n} #{}", p.number),
            };
            if read.is_ok() {
                // masked by a PreOS move in flight (only PreOS moves an encrypted
                // volume): nothing can mount it, so nothing ran from it since the
                // reservation that queued the move checked it — a rearm keeps it listed
                if gpt && &b[3..11] == engine::MASKED_FVE {
                    checked.push((l.disk_guid, p.id));
                    continue;
                }
                if !bitlocker::is_encrypted(&b) {
                    // a plain volume: PreOS reads its hiberfil.sys at boot as well.
                    // Windows only runs from NTFS, so an NTFS partition with no
                    // volume to read it through (an offline disk) is unverified;
                    // MSR, a FAT ESP or a masked boot sector cannot hold one
                    let ntfs = &b[3..11] == b"NTFS    ";
                    match (&at, dev.as_deref()) {
                        (Err(e), _) if ntfs => plain_bad.push(tr!("{name}: ボリュームを確認できません ({e})", "{name}: cannot find its volume ({e})")),
                        (_, None) if ntfs => plain_bad.push(tr!(
                            "{name}: NTFS ですがボリュームとして見えていない (オフラインのディスク?) ため、hiberfil.sys を読めません",
                            "{name}: NTFS with no volume surfaced (an offline disk?), so its hiberfil.sys cannot be read"
                        )),
                        (_, Some(v)) => match win::hiberfil_header(v) {
                            Ok(Some(sig)) if preos::hiber_image(&sig) => plain_bad.push(tr!(
                                "{name} の hiberfil.sys に休止イメージがあります (その Windows は休止中です)",
                                "{name}: its hiberfil.sys holds a hibernation image (that Windows is hibernated)"
                            )),
                            Ok(_) => {}
                            Err(e) => plain_bad.push(tr!("{name}: hiberfil.sys を読めません ({e})", "{name}: cannot read its hiberfil.sys ({e})")),
                        },
                        _ => {}
                    }
                    continue;
                }
            }
            // fail closed: an unreadable first sector could be BitLocker's
            if let Err(e) = read {
                bad.push(tr!("{name}: 先頭セクタを読めません ({e})", "{name}: its first sector is unreadable ({e})"));
                continue;
            }
            if !gpt {
                bad.push(tr!(
                    "{name}: GPT でないディスクにあるため、起動時実行で照合できません",
                    "{name}: on a disk without a GPT, so PreOS could not tell it was checked"
                ));
                continue;
            }
            let state = dev.as_deref().ok_or_else(|| tl("ボリュームがありません", "no volume").to_string()).and_then(|v| Ok((v, win::bde_state(v)?)));
            match state {
                Ok((_, s)) if s.locked => bad.push(tr!("{name} はロックされています", "{name} is locked")),
                // a check now cannot vouch for a Windows on it: it could be started
                // from another boot entry and hibernated before PreOS runs, and
                // PreOS cannot read it. Only data volumes are vouched for
                Ok((v, _)) if Path::new(&format!("{v}\\Windows\\System32\\ntoskrnl.exe")).exists() => bad.push(tr!(
                    "{name} には Windows がインストールされています。予約のあとで起動して休止しても、起動時実行からは見えません",
                    "{name} holds a Windows installation: it could be started and hibernated after this check, and PreOS cannot see that"
                )),
                Ok((v, _)) => match win::hiberfil_header(v) {
                    Ok(Some(sig)) if preos::hiber_image(&sig) => bad.push(tr!(
                        "{name} の hiberfil.sys に休止イメージがあります (その Windows は休止中です)",
                        "{name}: its hiberfil.sys holds a hibernation image (that Windows is hibernated)"
                    )),
                    Ok(_) => checked.push((l.disk_guid, p.id)),
                    Err(e) => bad.push(tr!("{name}: hiberfil.sys を読めません ({e})", "{name}: cannot read its hiberfil.sys ({e})")),
                },
                Err(e) => bad.push(tr!("{name}: 状態を確認できませんでした ({e})", "{name}: cannot check its state ({e})")),
            }
        }
    }
    let name = tl("暗号化ボリュームの休止状態", "Hibernation on encrypted volumes");
    let c = if bad.is_empty() {
        let detail = match checked.len() {
            0 => tl("ほかに BitLocker のボリュームはありません", "no other BitLocker volume").to_string(),
            k => tr!("BitLocker のボリューム {k} 個を確認しました。休止中の Windows はありません", "{k} BitLocker volume(s) checked: no hibernated Windows on them"),
        };
        Check::new("preos_encrypted", Status::Ok, name, detail)
    } else {
        Check::new(
            "preos_encrypted",
            Status::Fail,
            name,
            tr!(
                "起動時実行 (BitLocker ドライバーなし) は暗号化ボリュームを読めないため、休止中の Windows がないことを予約時に確かめます: {}",
                "PreOS (no BitLocker driver) cannot read an encrypted volume, so reserving checks each for a hibernated Windows: {}",
                bad.join("; ")
            ),
        )
        .fix(tl(
            "ロックを解除するか (manage-bde -unlock <ドライブ> -RecoveryPassword <回復キー>)、休止中の Windows を起動して完全にシャットダウンするか (shutdown /s /t 0)、そのディスクを取り外してから予約し直してください",
            "unlock it (manage-bde -unlock <drive> -RecoveryPassword <recovery key>), start the hibernated Windows and shut it down fully (shutdown /s /t 0), or detach that disk, then reserve again",
        ))
    };
    let name = tl("ほかのボリュームの休止状態", "Hibernation on other volumes");
    let other = if plain_bad.is_empty() {
        Check::new("preos_other_hiber", Status::Ok, name, tl("休止中の Windows はありません", "no hibernated Windows"))
    } else {
        Check::new(
            "preos_other_hiber",
            Status::Fail,
            name,
            tr!(
                "休止中の Windows の下では、予約の書き込みも起動時実行もできません: {}",
                "neither the reservation's writes nor PreOS may run under a hibernated Windows: {}",
                plain_bad.join("; ")
            ),
        )
        .fix(tl(
            "休止中の Windows を起動して完全にシャットダウンするか (shutdown /s /t 0)、そのディスクを取り外してから予約し直してください",
            "start the hibernated Windows and shut it down fully (shutdown /s /t 0), or detach that disk, then reserve again",
        ))
    };
    (c, other, checked)
}

/// #99, while reserving: PreOS refuses to write under a hibernated Windows, but
/// it can only tell when it can read the system volume — the image has no
/// BitLocker driver. An encrypted system volume therefore needs hibernation
/// off (no hiberfil.sys: a shut down cannot hibernate); anywhere else
/// hibernation or fast startup only warns that the run needs a restart.
fn preos_hiber_checks() -> Vec<alloc::Check> {
    use alloc::{Action, Check, Status};
    let name = tl("休止状態", "Hibernation");
    let (Some((disk, start)), Ok(letter)) = (win::system_partition(), win::system_drive()) else {
        return vec![Check::new(
            "preos_hibernation",
            Status::Fail,
            name,
            tl(
                "実行中の Windows のシステムパーティションが見つからないため、起動時実行で Windows が休止中でないことを確かめられません",
                "cannot find the running Windows' system partition, so PreOS could not check that Windows is not hibernated",
            ),
        )];
    };
    let mut b = [0u8; 512];
    // fail closed: an unreadable first sector could be BitLocker's
    let encrypted = Disk::open(disk, false).and_then(|d| Dev::read_at(&d, start, &mut b)).map_or(true, |_| bitlocker::is_encrypted(&b));
    let hiberfil = win::root_file_exists(&letter, "hiberfil.sys");
    let fast = win::fast_startup().ok().flatten() == Some(true);
    let c = if encrypted && hiberfil {
        Check::new(
            "preos_hibernation",
            Status::Fail,
            name,
            tr!(
                "{letter} は BitLocker で暗号化されていて、起動時実行 (BitLocker ドライバーなし) からは hiberfil.sys を読めません。予約のあとで「シャットダウン」すると、休止中の Windows の下で実行してしまうおそれがあります",
                "{letter} is encrypted with BitLocker, and PreOS (no BitLocker driver) cannot read its hiberfil.sys: after a shut down with fast startup the run could write under a hibernated Windows"
            ),
        )
        .fix(tl(
            "休止状態を無効にしてから予約してください (partmove hibernate --off --apply。高速スタートアップも無効になります。終わったら powercfg /h on で戻せます)",
            "turn hibernation off, then reserve again (partmove hibernate --off --apply; fast startup goes off with it, and powercfg /h on turns it back on afterwards)",
        ))
        .action(Action::HibernateOff)
    } else if hiberfil || fast {
        Check::new(
            "preos_hibernation",
            Status::Warn,
            name,
            tl(
                "休止状態 (高速スタートアップ) が有効です。予約したら「シャットダウン」ではなく「再起動」で実行してください。シャットダウンすると Windows が休止し、起動時実行は何も書かずに止まります",
                "hibernation (fast startup) is on: run the reservation with a restart, not a shut down — a shut down hibernates Windows, and PreOS then stops without writing anything",
            ),
        )
    } else {
        Check::new("preos_hibernation", Status::Ok, name, tl("休止状態は無効です", "hibernation is off"))
    };
    let (enc, other, _) = preos_encrypted_scan();
    vec![c, enc, other]
}

fn preos_reserve_inner(
    q: &preos::Journal,
    site: &preos::Site,
    system: Option<&guid::Guid>,
    writes: &[(u64, u64)],
    sites: &[preos::Site],
) -> Result<(), String> {
    // write-free, so a failure leaves nothing behind
    let wref = preos_windows_ref()?;
    let mut st = preos::HostState {
        queue_part: site.part_id,
        queue_disk_guid: site.disk_guid,
        queue_start: site.start,
        queue_length: site.length,
        wim_disk_guid: guid::Guid([0; 16]),
        wim_part: guid::Guid([0; 16]),
        wim_start: 0,
        wim_path: String::new(),
        bcd: String::new(),
    };
    // the state file exists from the first side effect on, so --cancel and the
    // rollback path above can always find what a half-done reservation made
    save_state(&st)?;
    let mp = programdata_dir().join("preos-qmount");
    let _ = std::fs::remove_dir_all(&mp);
    std::fs::create_dir_all(&mp).map_err(|e| format!("{}: {e}", mp.display()))?;
    let r = (|| {
        win::mount_dir(site.disk, site.number, &mp)?;
        let dir = mp.join(preos::DIR);
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        write_journal(&dir.join(preos::QUEUE_FILE), &q.to_signed())?;
        write_journal(&dir.join(preos::WINDOWS_FILE), &wref)
    })();
    let _ = win::unmount_dir(site.disk, site.number, &mp);
    let _ = std::fs::remove_dir_all(&mp);
    r?;
    let (wpart, wdguid, wstart, wpath, resumable) = preos_stage_wim(q.disk, writes, sites)?;
    st.wim_disk_guid = wdguid;
    st.wim_part = wpart;
    st.wim_start = wstart;
    st.wim_path = wpath;
    save_state(&st)?;
    // a C: move gets the boot default pinned while it is in flight (#63) — only when
    // the image is somewhere a half-moved C: does not take with it. Either way PreOS
    // learns where the image is, to delete it once the run is ok (#75)
    let pin = system.filter(|_| resumable);
    with_part_mounted(site.disk, site.number, "preos-qmount", |m| {
        let dir = m.join(preos::DIR);
        write_journal(&dir.join(preos::IMAGE_FILE), &preos::image_ref(&st.wim_disk_guid, &st.wim_part, &st.wim_path))?;
        match pin {
            Some(g) => write_journal(&dir.join(preos::SYSTEM_FILE), &g.to_string()),
            None => Ok(()),
        }
    })?;
    if system.is_some() && !resumable {
        json::warn(&format!(
            "no room for the PreOS image outside {}: a power loss while it moves needs the WinPE media (`partmove media`) to finish",
            win::system_drive()?
        ));
    }
    let (wd, _pn, woff) = find_part(&st.wim_disk_guid, &st.wim_part)?.ok_or("the staged image's partition is gone")?;
    let loc = win::volume_device(wd, woff)?.ok_or("the staged image's volume has no device path")?;
    st.bcd = preos_arm(&loc, &st.wim_path)?;
    save_state(&st)?;
    // armed last: from here on the next restart runs the queue — the state file
    // already knows the entry so --cancel can disarm + delete it
    win::bcd_arm(&st.bcd)?;
    if json::enabled() {
        json::emit(&json::preos_queue(q));
        json::emit(&json::preos_queued(&q.id, site.class.name(), site.disk, site.number, &st.wim_path, &st.bcd));
    } else {
        println!(
            "queued for PreOS: queue on disk {} partition #{} ({}), image at {}",
            site.disk,
            site.number,
            site.class.name(),
            st.wim_path
        );
        println!("the next restart boots the staged recovery image once, runs the move, and reboots back into Windows");
        println!("restart, do not shut down: with fast startup on, a shut down hibernates Windows and PreOS then writes nothing");
    }
    Ok(())
}

/// `split --preos`' queue step on the host (#86): an earlier reserve cut after
/// it wrote the queue left one behind — the same operation's queue is reused
/// and only the arming redone (same disk GUID, steps and done; the id is a
/// fresh random each rebuild so it cannot be compared). A queue a run already
/// started (its journal.txt exists) or a different one is the usual refusal;
/// a finished one's leftovers go the way `preos_reserve_checks` clears them.
fn preos_reserve_or_reuse(q: &preos::Journal, l: &engine::Layout) -> Result<(), String> {
    if let Some(st) = load_state()? {
        let found = mount_queue(&st).ok().map(|(dir, d, p)| {
            let (queue, result) = read_queue_dir(&dir);
            let pending = !matches!(read_preos_progress(&dir), Ok(None)) || preos_shrink_journal(&dir.join(preos::SHRINK_FILE)).is_some();
            unmount_queue(d, p);
            (queue, pending, result)
        });
        match found {
            Some((Some(qq), journal, result)) => {
                if result.is_none()
                    && !journal
                    && qq.inner.is_none()
                    && qq.disk_guid == q.disk_guid
                    && qq.steps == q.steps
                    && qq.done == q.done
                {
                    match preos_rearm_queue(&st, q, l) {
                        Err(e) => {
                            // the same rollback a failed fresh reservation gets:
                            // the queue and what armed it go, the sm journal's
                            // reserve step stays pending for the next resume
                            if let Ok(Some(st)) = load_state() {
                                let _ = preos_cleanup(&st);
                                let _ = std::fs::remove_file(preos_state_path());
                            }
                            return Err(e);
                        }
                        ok => return ok,
                    }
                }
                if !journal && result.is_some_and(|r| r.ok) {
                    // a finished reservation's leftovers: clear and start fresh
                    preos_cleanup(&st)?;
                    std::fs::remove_file(preos_state_path()).map_err(|e| format!("{}: {e}", preos_state_path().display()))?;
                } else {
                    return Err("a PreOS queue already exists: `partmove preos --status` shows it, `--cancel` removes it".into());
                }
            }
            _ => return Err("a PreOS queue already exists: `partmove preos --status` shows it, `--cancel` removes it".into()),
        }
    }
    preos_reserve_plan(q, l, None)
}

/// Whether the staged PreOS image the state file names is still there — checked
/// before a cut reservation is re-armed (a durable rename wrote it whole, so
/// existence is completeness).
fn wim_present(st: &preos::HostState) -> Result<bool, String> {
    if st.wim_path.is_empty() || st.wim_part == guid::Guid([0; 16]) {
        return Ok(false);
    }
    let Some((d, p, _)) = find_part(&st.wim_disk_guid, &st.wim_part)? else { return Ok(false) };
    with_part_mounted(d, p, "preos-wmount", |m| Ok(m.join(st.wim_path.trim_start_matches('\\')).exists()))
}

/// The second half of a reservation, for a queue an earlier `split --preos`
/// reserve already wrote to its partition (#86): the same write-free refusals
/// run again (the gate, the queue's own validation on the live disk), then
/// windows.txt is refreshed, the image is staged when the state file never
/// recorded one or it went missing, and the BCD entry is made or re-armed.
fn preos_rearm_queue(st: &preos::HostState, q: &preos::Journal, l: &engine::Layout) -> Result<(), String> {
    preos_gate(&preos_hiber_checks())?;
    q.validate(l)?;
    let writes = q.written_ranges(l);
    if let Some(p) = preos::system_part(l, &writes) {
        return Err(format!(
            "the operation would write over partition #{} ({}): that cannot be queued for PreOS",
            p.number,
            p.ptype.type_name()
        ));
    }
    let sites: Vec<preos::Site> = preos_sites(&all_layouts()?)
        .into_iter()
        .filter(|s| {
            let mut b = [0u8; 512];
            Disk::open(s.disk, false).and_then(|d| Dev::read_at(&d, s.start, &mut b)).is_ok_and(|_| !bitlocker::is_encrypted(&b))
        })
        .collect();
    let mut st = st.clone();
    let wref = preos_windows_ref()?;
    let (disk, number, _) = find_part(&st.queue_disk_guid, &st.queue_part)?.ok_or("the queue's partition is gone")?;
    with_part_mounted(disk, number, "preos-qmount", |m| {
        write_journal(&m.join(preos::DIR).join(preos::WINDOWS_FILE), &wref)
    })?;
    if !wim_present(&st)? {
        let (wpart, wdguid, wstart, wpath, _resumable) = preos_stage_wim(q.disk, &writes, &sites)?;
        st.wim_disk_guid = wdguid;
        st.wim_part = wpart;
        st.wim_start = wstart;
        st.wim_path = wpath;
        save_state(&st)?;
    }
    with_part_mounted(disk, number, "preos-qmount", |m| {
        write_journal(&m.join(preos::DIR).join(preos::IMAGE_FILE), &preos::image_ref(&st.wim_disk_guid, &st.wim_part, &st.wim_path))
    })?;
    if st.bcd.is_empty() {
        let (wd, _pn, woff) = find_part(&st.wim_disk_guid, &st.wim_part)?.ok_or("the staged image's partition is gone")?;
        let loc = win::volume_device(wd, woff)?.ok_or("the staged image's volume has no device path")?;
        st.bcd = preos_arm(&loc, &st.wim_path)?;
        save_state(&st)?;
    }
    win::bcd_arm(&st.bcd)?;
    if json::enabled() {
        let class = sites.iter().find(|s| s.part_id == st.queue_part).map(|s| s.class.name()).unwrap_or("data");
        json::emit(&json::preos_queue(q));
        json::emit(&json::preos_queued(&q.id, class, disk, number, &st.wim_path, &st.bcd));
    } else {
        println!("queued for PreOS: queue on disk {disk} partition #{number}, image at {}", st.wim_path);
        println!("the next restart boots the staged recovery image once, runs the operation, and reboots back into Windows");
        println!("restart, do not shut down: with fast startup on, a shut down hibernates Windows and PreOS then writes nothing");
    }
    Ok(())
}

// ---- recover ----
// `recover <disk#> [--deep] [--apply --pick <n>]`: a read-only scan of the
// disk's free space for deleted NTFS/FAT32/exFAT volumes; --apply --pick writes
// one candidate back as a basic-data GPT entry through create_partition. The
// detection and validation are pure in src/recover.rs — what is here is the
// gap walk, the block reads, and the apply.

/// The disk as recover::inspect reads it: its probes ask for a few bytes at
/// arbitrary offsets ("FILE" at an MFT record), which a raw disk handle
/// refuses — so every read is widened to whole sectors and the slice cut out.
struct SectorReads<'a>(&'a Disk);

impl clone::ReadAt for SectorReads<'_> {
    fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<(), String> {
        let ss = self.0.sector_size as u64;
        let lo = off / ss * ss;
        let hi = (off + buf.len() as u64).div_ceil(ss) * ss;
        let mut b = vec![0u8; (hi - lo) as usize];
        Dev::read_at(self.0, lo, &mut b)?;
        let skip = (off - lo) as usize;
        buf.copy_from_slice(&b[skip..skip + buf.len()]);
        Ok(())
    }
}

fn cmd_recover(args: &[String]) -> Result<(), String> {
    let (o, kv) = parse_opts(args)?;
    let pos: Vec<&String> = kv.iter().filter(|(k, _)| k.is_empty()).map(|(_, v)| v).collect();
    let get = |k: &str| kv.iter().find(|(key, _)| key == k).map(|(_, v)| v.as_str());
    let has = |k: &str| kv.iter().any(|(key, _)| key == k);
    if pos.len() != 1 {
        return Err("need <disk#> [--deep] [--apply --pick <n>]".into());
    }
    let disk: u32 = pos[0].parse().map_err(|_| "bad disk number")?;
    let deep = has("--deep");
    let pick = get("--pick").map(|v| v.parse::<u64>().map_err(|_| "bad --pick")).transpose()?;
    match (o.apply, pick) {
        (true, None) => return Err("--apply needs --pick <n>".into()),
        (false, Some(_)) => return Err("--pick only goes with --apply".into()),
        _ => {}
    }
    if json::enabled() && o.apply && !confirm::yes() {
        return Err("--json with --apply requires --yes (the GUI does the confirmation); nothing was written".into());
    }
    if o.apply {
        if o.journal.exists() {
            return Err(format!("journal {} exists: an earlier operation is unfinished, use `resume`", o.journal.display()));
        }
        // the scan is read-only on any disk; writing an entry follows create's rule
        check_system_disk(disk, &o)?;
    }
    let d = Disk::open(disk, false)?;
    let l = d.layout()?;
    let ss = d.sector_size();
    let parts: Vec<(u64, u64)> = l.parts.iter().map(|p| (p.start, p.length)).collect();
    // candidates only ever come out of unallocated space — existing partitions'
    // bytes are never even looked at
    let gaps = json::free_gaps(l.usable_start, l.usable_end, &parts, ss);
    let total: u64 = gaps.iter().map(|g| g.1).sum();
    if !json::enabled() {
        println!("disk {disk}: scanning {} of unallocated space{}", gib(total), if deep { " (deep)" } else { "" });
    }
    let mut cands = Vec::new();
    let mut scanned = 0u64;
    let mut progress = phase_progress("scan");
    for &(gs, glen) in &gaps {
        if deep {
            // block-wise read of the whole gap, one signature test per sector
            let mut buf = d.buffer(engine::MAX_CHUNK as usize);
            let mut pos = gs;
            let end = gs + glen;
            while pos < end {
                let n = ((end - pos).min(engine::MAX_CHUNK)) as usize;
                Dev::read_at(&d, pos, &mut buf.as_mut()[..n])?;
                for i in (0..n).step_by(ss as usize) {
                    let b = &buf.as_mut()[i..(i + ss as usize).min(n)];
                    if recover::looks_like(b).is_some()
                        && let Some(c) = recover::inspect(&SectorReads(&d), ss, pos + i as u64, d.size)
                    {
                        cands.push(c);
                    }
                }
                pos += n as u64;
                scanned += n as u64;
                progress(scanned, total);
            }
        } else {
            let mut covered = 0u64;
            for off in recover::scan_positions(gs, glen, ss, false) {
                let mut b = vec![0u8; ss as usize];
                if Dev::read_at(&d, off, &mut b).is_ok()
                    && recover::looks_like(&b).is_some()
                    && let Some(c) = recover::inspect(&SectorReads(&d), ss, off, d.size)
                {
                    cands.push(c);
                }
                covered = covered.max((off + ss - gs).min(glen));
                progress(scanned + covered, total);
            }
            scanned += covered;
        }
    }
    let cands = recover::dedup(cands);
    if !json::enabled() {
        eprintln!();
    }
    if json::enabled() {
        json::emit(&json::recover_candidates(disk, deep, scanned, &cands));
    } else if cands.is_empty() {
        println!("no deleted partitions found{}", if deep { "" } else { " (try --deep for a full sector scan)" });
    } else {
        for (i, c) in cands.iter().enumerate() {
            let conf = match c.confidence {
                recover::Confidence::High => "high",
                recover::Confidence::Low => "low",
            };
            println!(
                "  #{}  {:<5}  {} at {}  {}  {}{}",
                i + 1,
                c.fs.name(),
                mib(c.length),
                mib(c.start),
                c.label.as_deref().unwrap_or("-"),
                conf,
                if c.via_backup { "  (via backup boot sector)" } else { "" }
            );
            if !c.notes.is_empty() {
                println!("        {}", c.notes.join(", "));
            }
        }
    }
    if !o.apply {
        if json::enabled() {
            json::emit(&json::dry_run());
        } else {
            println!("read-only scan; nothing written (restore one with --apply --pick <n>)");
        }
        return Ok(());
    }
    let pick = pick.unwrap();
    let Some(c) = pick.checked_sub(1).and_then(|i| cands.get(i as usize)) else {
        return Err(format!("--pick {pick}: {} candidate(s) found", cands.len()));
    };
    let checks = recover::restore_checks(&l, ss, c);
    let slot = partops::first_free_slot(&l.parts);
    // minted at plan time so the plan shows the exact entry that will be written
    let pid = win::new_guid()?;
    let id = d.identity();
    let plan_line = format!(
        "recover disk {disk}: candidate #{pick} ({} {} at {}) -> GPT slot {}",
        c.fs.name(),
        mib(c.length),
        mib(c.start),
        slot.map(|s| s.to_string()).unwrap_or_else(|| "?".into())
    );
    if json::enabled() {
        json::emit(&json::recover_plan(disk, pick, c, slot, &pid, &checks, o.apply, &id));
    } else {
        println!("{plan_line}");
        print_checks(&checks);
        print!("{}", id.render("target"));
    }
    if let Some(e) = first_fail(&checks) {
        return Err(e);
    }
    // unreachable while restore_checks has a slot check; fail closed anyway
    let slot = slot.ok_or("no free GPT slot")?;
    confirm::gate("partmove", &[("target", &id)], std::slice::from_ref(&plan_line))?;
    drop(d);
    let t0 = std::time::Instant::now();
    let d = Disk::open(disk, true)?;
    // a fresh unique GUID on a basic-data entry: create_partition re-reads the
    // table and writes the whole layout, so a table that changed since the plan
    // errors out rather than clobbering the wrong slot
    d.create_partition(&win::NewPart {
        number: slot,
        start: c.start,
        length: c.length,
        ptype: guid::BASIC_DATA,
        id: pid,
        attrs: 0,
    })?;
    runlog::note(&[plan_line]);
    if json::enabled() {
        json::emit(&json::attr_done("recover", t0.elapsed().as_secs()));
    } else {
        println!("done in {}s", t0.elapsed().as_secs());
    }
    Ok(())
}

// ---- check: chkdsk against a partition's volume, or a raw surface scan ----

/// Run chkdsk on `target` (a drive letter or a volume GUID path); a repair
/// adds `/f /x` — /x answers the "force a dismount?" prompt there is no console
/// for. Returns the verdict its exit code maps to and the tail of its output.
fn chkdsk(target: &str, repair: bool) -> Result<(check::Verdict, Vec<String>), String> {
    use std::process::Command;
    let mut c = Command::new("chkdsk");
    c.arg(target);
    if repair {
        c.arg("/f").arg("/x");
    }
    let out = partmove::deadline::output(&mut c, None).map_err(|e| format!("chkdsk {target}: {e}"))?;
    let text = win::oem_text(&out.stdout) + &win::oem_text(&out.stderr);
    Ok((check::Verdict::of(out.status.code()), check::summary(&text, 4)))
}

/// `check <disk#> <part#> [--surface] [--repair]`.
fn cmd_check(args: &[String]) -> Result<(), String> {
    let (o, kv) = parse_opts(args)?;
    let pos: Vec<&String> = kv.iter().filter(|(k, _)| k.is_empty()).map(|(_, v)| v).collect();
    let has = |k: &str| kv.iter().any(|(key, _)| key == k);
    if pos.len() != 2 {
        return Err("need <disk#> <part#> [--surface] [--repair]".into());
    }
    let disk: u32 = pos[0].parse().map_err(|_| "bad disk number")?;
    let pnum: u32 = pos[1].parse().map_err(|_| "bad partition number")?;
    let surface = has("--surface");
    let repair = has("--repair");
    if surface && repair {
        return Err("--surface does not go with --repair".into());
    }
    if o.apply && !repair {
        return Err("--apply only goes with --repair".into());
    }
    if o.apply && !confirm::yes() {
        // a repair always writes: require the token outright, in text mode too
        return Err("--repair --apply requires --yes; nothing was written".into());
    }
    if o.apply {
        // an unfinished move / allocate owns the layout until it is resumed
        if o.journal.exists() {
            return Err(format!("journal {} exists: an earlier operation is unfinished, use `resume`", o.journal.display()));
        }
        check_system_disk(disk, &o)?;
    }
    let d = Disk::open(disk, false)?;
    let l = d.layout()?;
    let p = l.find_num(pnum).ok_or(format!("partition {pnum} not found"))?.clone();
    let running_windows = match win::system_partition() {
        Some((dsk, st)) => Some(dsk == disk && st == p.start),
        None if win::system_disk().ok() == Some(disk) => None,
        None => Some(false),
    };
    let mut plan = check::plan(&l, pnum);
    // the volume chkdsk runs on: its first letter, else the volume GUID path
    let (mut volume, mut fs) = (None, None);
    if !surface {
        let vols = win::volumes()?;
        let vol = win::find_volume(&vols, disk, p.start);
        fs = vol.and_then(|v| win::volume_info(&v.dev)).map(|(_, fs)| fs);
        let signed = {
            let mut b = [0u8; 512];
            Dev::read_at(&d, p.start, &mut b).map(|_| bitlocker::is_encrypted(&b))
        };
        let bde = match (&signed, vol) {
            (Ok(true), Some(v)) => Some(bde_query(v)),
            _ => None,
        };
        let letters: Vec<String> = vol.map(|v| win::volume_letters(&v.dev)).unwrap_or_default();
        let host = check::Host { fs: fs.clone(), mounted: !letters.is_empty(), bitlocker: signed, bde, running_windows };
        plan.checks.extend(check::host_checks(&plan, &host, repair));
        // only a letter is a target chkdsk accepts; the GUID path still shows in the plan
        volume = vol.map(|v| letters.first().cloned().unwrap_or_else(|| format!("{}\\", v.dev.trim_end_matches('\\'))));
    } else {
        plan.checks.push(check::windows(running_windows, false));
    }
    let id = d.identity();
    let how = match (surface, repair) {
        (true, _) => format!("surface scan of {} (read-only)", mib(p.length)),
        (false, true) => format!("chkdsk {} /f /x (repair)", volume.as_deref().unwrap_or("?")),
        (false, false) => format!("chkdsk {} (read-only)", volume.as_deref().unwrap_or("?")),
    };
    let plan_line = format!("check disk {disk}: partition #{pnum} — {how}");
    if json::enabled() {
        json::emit(&json::check_plan(disk, &p, surface, repair, volume.as_deref(), fs.as_deref(), &plan.checks, o.apply, &id));
    } else {
        println!("{plan_line}");
        print_checks(&plan.checks);
        print!("{}", id.render("target"));
    }
    if let Some(e) = first_fail(&plan.checks) {
        return Err(e);
    }
    if surface {
        let t0 = std::time::Instant::now();
        let mut buf = d.buffer(check::CHUNK as usize);
        let progress = phase_progress("surface");
        let bad = check::surface(&d, p.start, p.length, buf.as_mut(), progress);
        if json::enabled() {
            json::emit(&json::surface_result(p.length, &bad));
        } else {
            eprintln!();
            if bad.is_empty() {
                println!("surface: {} scanned, all readable ({}s)", mib(p.length), t0.elapsed().as_secs());
            } else {
                println!("surface: {} scanned, {} bad range(s) ({}s):", mib(p.length), bad.len(), t0.elapsed().as_secs());
                for b in &bad {
                    println!("  unreadable at {} ({})", mib(b.offset), mib(b.length));
                }
            }
        }
        EXIT_CODE.store(if bad.is_empty() { 0 } else { 3 }, std::sync::atomic::Ordering::Relaxed);
        return Ok(());
    }
    let target = volume.ok_or("check: no volume to run chkdsk on")?;
    if !repair {
        let t0 = std::time::Instant::now();
        let (v, summary) = chkdsk(&target, false)?;
        if json::enabled() {
            json::emit(&json::check_result(false, &target, v, &summary));
        } else {
            println!("chkdsk {target} -> {}: {}", v.code(), v.describe());
            for l in &summary {
                println!("  {l}");
            }
            println!("done in {}s", t0.elapsed().as_secs());
        }
        EXIT_CODE.store(v.code(), std::sync::atomic::Ordering::Relaxed);
        return Ok(());
    }
    if !o.apply {
        dry_run();
        return Ok(());
    }
    confirm::gate("partmove", &[("target", &id)], std::slice::from_ref(&plan_line))?;
    let t0 = std::time::Instant::now();
    let (v, summary) = chkdsk(&target, true)?;
    if json::enabled() {
        json::emit(&json::check_result(true, &target, v, &summary));
    } else {
        println!("chkdsk {target} /f /x -> {}: {}", v.code(), v.describe());
        for l in &summary {
            println!("  {l}");
        }
    }
    runlog::note(&[plan_line, format!("chkdsk {target} /f /x -> {}", v.code())]);
    if json::enabled() {
        json::emit(&json::attr_done("check", t0.elapsed().as_secs()));
    } else {
        println!("done in {}s", t0.elapsed().as_secs());
    }
    EXIT_CODE.store(v.code(), std::sync::atomic::Ordering::Relaxed);
    Ok(())
}

// ---- ntfs-map: the whole-volume NTFS map, read off the raw sectors (#13) ----

/// `ntfs-map <disk#> <part#>`: walk the partition's NTFS straight off the
/// disk — every in-use MFT record and every attribute run — and check the map
/// against $Bitmap and the volume's health, the ground the offline shrink
/// builds on. Read-only: the volume is locked + dismounted for the walk so
/// nothing changes under it (a lock refused because files are open fails the
/// run), and Windows remounts it on the next access once the handles close.
fn cmd_ntfs_map(args: &[String]) -> Result<(), String> {
    let (o, kv) = parse_opts(args)?;
    let pos: Vec<&String> = kv.iter().filter(|(k, _)| k.is_empty()).map(|(_, v)| v).collect();
    if pos.len() != 2 || kv.iter().any(|(k, _)| !k.is_empty()) {
        return Err("need <disk#> <part#>".into());
    }
    if o.apply {
        return Err("ntfs-map only reads: there is nothing to --apply".into());
    }
    let disk: u32 = pos[0].parse().map_err(|_| "bad disk number")?;
    let pnum: u32 = pos[1].parse().map_err(|_| "bad partition number")?;
    let d = Disk::open(disk, false)?;
    let l = d.layout()?;
    let p = l.find_num(pnum).ok_or(format!("partition {pnum} not found"))?.clone();
    let ss = d.sector_size as u64;
    let running_windows = match win::system_partition() {
        Some((dsk, st)) => Some(dsk == disk && st == p.start),
        None if win::system_disk().ok() == Some(disk) => None,
        None => Some(false),
    };
    let mut boot = vec![0u8; ss as usize];
    let boot = Dev::read_at(&d, p.start, &mut boot).map(|_| boot);
    let mut plan = check::plan(&l, pnum);
    plan.checks.extend(ntfsmap::host_checks(pnum, &ntfsmap::Host { boot, length: p.length, sector: ss, running_windows }));
    let id = d.identity();
    if json::enabled() {
        json::emit(&json::ntfs_map_plan(disk, &p, &plan.checks, &id));
    } else {
        println!(
            "{}",
            tr!(
                "ntfs-map ディスク {disk}: パーティション #{pnum} — NTFS 全体のマップを生セクタから読む (読み取りのみ。読む間ボリュームをロックしてマウント解除する)",
                "ntfs-map disk {disk}: partition #{pnum} — the whole NTFS map off the raw sectors (read-only; the volume is locked and dismounted while it is read)"
            )
        );
        print_checks(&plan.checks);
        print!("{}", id.render("target"));
    }
    if let Some(e) = first_fail(&plan.checks) {
        return Err(e);
    }
    let t0 = std::time::Instant::now();
    // every volume on the range, locked + dismounted until `d` drops: the walk
    // must see metadata nothing is changing, flushed and closed cleanly
    Dev::lock_volume(&d, p.start, p.length)?;
    let (map, problems, h, health) = {
        let mut rd = |off: u64, buf: &mut [u8]| {
            if off.checked_add(buf.len() as u64).is_none_or(|end| end > p.length) {
                return Err(format!("read at {off} runs past the partition's end"));
            }
            clone::ReadAt::read_at(&d, p.start + off, buf)
        };
        let map = ntfsmap::read_map(&mut rd, ss)?;
        let bitmap = ntfsmap::volume_bitmap(&mut rd, &map)?;
        let problems = ntfsmap::check(&map, &bitmap);
        let h = ntfsmap::health(&mut rd, &map);
        let health = ntfsmap::health_problems(&h, preos::hiber_image);
        (map, problems, h, health)
    };
    drop(d);
    let s = ntfsmap::summary(&map);
    let v = ntfsmap::Verdict::of(&problems, &health);
    if json::enabled() {
        json::emit(&json::ntfs_map_result(&map, &s, &h, &problems, &health, v));
    } else {
        let g = &map.geom;
        let ver = map.volume_info.map(|(a, b, _)| format!("NTFS {a}.{b}")).unwrap_or_else(|| "NTFS".into());
        println!(
            "{}",
            tr!(
                "{ver}: クラスタ {} B × {}、MFT レコード {} B × {}",
                "{ver}: {} B × {} clusters, {} B × {} MFT records",
                g.cluster,
                g.clusters,
                g.rec_size,
                map.mft_records
            )
        );
        println!(
            "{}",
            tr!(
                "  使用中のレコード {} (うち拡張レコード {})、属性セグメント {}、ラン {} (スパース {})",
                "  in-use records {} ({} extension records), attribute segments {}, runs {} ({} sparse)",
                s.records,
                s.extension_records,
                s.segments,
                s.runs,
                s.sparse_runs
            )
        );
        println!(
            "{}",
            tr!(
                "  データのあるクラスタ {} ({})、最も後ろのデータはクラスタ {} まで ({})",
                "  clusters holding data {} ({}); the last one ends at cluster {} ({})",
                s.owned,
                mib(s.owned * g.cluster),
                s.high,
                mib(s.high * g.cluster)
            )
        );
        if problems.is_empty() {
            println!("{}", tl("マップ: 整合 — 割り当て済みのクラスタはすべてちょうど 1 つの属性に属する", "map: consistent — every allocated cluster belongs to exactly one attribute"));
        } else {
            println!("{}", tr!("マップ: 不整合 {} 件:", "map: {} inconsistencies:", problems.len()));
            for e in &problems {
                println!("  {e}");
            }
        }
        if health.is_empty() {
            println!("{}", tl("状態: 静止 — 保留中の処理なし、$LogFile は正常に閉じている、休止イメージなし", "health: quiescent — nothing pending, $LogFile closed cleanly, no hibernation image"));
        } else {
            println!("{}", tr!("状態: {} 件:", "health: {} problems:", health.len()));
            for e in &health {
                println!("  {e}");
            }
        }
        println!("{} ({}s)", tr!("判定: {} (終了コード {})", "verdict: {} (exit code {})", v.name(), v.code()), t0.elapsed().as_secs());
    }
    EXIT_CODE.store(v.code(), std::sync::atomic::Ordering::Relaxed);
    Ok(())
}

// ---- ntfs-shrink: the offline NTFS shrink (#13 stage B) ----

/// The raw disk as src/shrinkrun.rs writes it: the handle is unbuffered, so
/// every transfer goes through a sector-aligned buffer.
struct ShrinkDev<'a>(&'a Disk);

impl shrinkrun::Dev for ShrinkDev<'_> {
    fn sector_size(&self) -> u64 {
        Dev::sector_size(self.0)
    }
    fn layout(&self) -> Result<engine::Layout, String> {
        Dev::layout(self.0)
    }
    fn set_part(&self, id: &guid::Guid, length: u64, ptype: guid::Guid) -> Result<(), String> {
        self.0.set_part_length_type(id, length, ptype)
    }
    fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<(), String> {
        let mut b = win::AlignedBuf::new(buf.len());
        Dev::read_at(self.0, off, b.as_mut())?;
        buf.copy_from_slice(b.as_mut());
        Ok(())
    }
    fn write_at(&self, off: u64, buf: &[u8]) -> Result<(), String> {
        let mut b = win::AlignedBuf::new(buf.len());
        b.as_mut().copy_from_slice(buf);
        Dev::write_at(self.0, off, b.as_mut())
    }
    fn flush(&self) -> Result<(), String> {
        Dev::flush(self.0)
    }
}

/// The shrink's journal (`--journal`) and its plan file beside it
/// (`<journal>.plan`): both durable renames, neither on the volume shrunk.
struct FileShrinkStore {
    state: PathBuf,
    plan: PathBuf,
}

impl FileShrinkStore {
    fn new(journal: &Path) -> FileShrinkStore {
        let mut plan = journal.as_os_str().to_owned();
        plan.push(".plan");
        FileShrinkStore { state: journal.to_path_buf(), plan: PathBuf::from(plan) }
    }
}

impl shrinkrun::Store for FileShrinkStore {
    fn save_plan(&mut self, text: &str) -> Result<(), String> {
        write_journal(&self.plan, text)
    }
    fn save(&mut self, st: &shrinkrun::State) -> Result<(), String> {
        write_journal(&self.state, &st.to_text())
    }
    fn remove(&mut self) -> Result<(), String> {
        // the state first: a plan file with no state is inert
        std::fs::remove_file(&self.state).map_err(|e| format!("remove journal: {e}"))?;
        std::fs::remove_file(&self.plan).map_err(|e| format!("remove plan file: {e}"))
    }
}

/// The journal must outlive the volume's dismount: refuse it on the volume
/// being shrunk (another volume of the same disk is fine — the shrink only
/// writes inside its own partition).
fn shrink_journal_check(journal: &Path, target_vol: &str) -> Result<(), String> {
    let abs = std::path::absolute(journal).map_err(|e| format!("{}: {e}", journal.display()))?;
    let dir = abs.parent().ok_or("the journal path has no folder")?;
    let v = win::volume_of_path(dir)?;
    if v.eq_ignore_ascii_case(target_vol.trim_end_matches('\\')) {
        return Err(tr!(
            "ジャーナル {} が縮小するボリューム上にあります。別のボリュームを --journal で指定してください",
            "the journal {} is on the volume being shrunk; give --journal on another volume",
            abs.display()
        ));
    }
    Ok(())
}

fn shrink_progress() -> impl FnMut(usize, usize) {
    let mut last = usize::MAX;
    move |done, total| {
        let pct = (done * 100).checked_div(total).unwrap_or(100);
        if pct != last {
            last = pct;
            eprint!("\rshrink {pct:>3}%  extent {done}/{total}   ");
        }
    }
}

/// `ntfs-shrink <disk#> <part#> --size <n>`: shrink a partition's NTFS (and
/// the partition) offline to `--size` bytes, moving every allocated cluster
/// past the new end into free space below it — files Windows' own shrink
/// cannot move included (#13). The volume is locked + dismounted for the
/// whole run; the engine is src/shrinkrun.rs, the plan src/shrink.rs.
fn cmd_ntfs_shrink(args: &[String]) -> Result<(), String> {
    let (o, kv) = parse_opts(args)?;
    let pos: Vec<&String> = kv.iter().filter(|(k, _)| k.is_empty()).map(|(_, v)| v).collect();
    let get = |k: &str| kv.iter().find(|(key, _)| key == k).map(|(_, v)| v.as_str());
    if pos.len() != 2 || kv.iter().any(|(k, _)| !k.is_empty() && k != "--size" && k != "--preos") {
        return Err("need <disk#> <part#> --size <n> [--preos]".into());
    }
    if json::enabled() {
        return Err("ntfs-shrink has no --json output yet".into());
    }
    let disk: u32 = pos[0].parse().map_err(|_| "bad disk number")?;
    let pnum: u32 = pos[1].parse().map_err(|_| "bad partition number")?;
    let new_len = match get("--size").map(parse_size) {
        Some(Some(s)) if s > 0 => s as u64,
        Some(_) => return Err("bad --size".into()),
        None => return Err("need --size <n> (the partition's new length)".into()),
    };
    // --preos: the shrink runs in the staged image, where nothing has the
    // volume open — C: included. Its journal lives next to the queue
    let preos = kv.iter().any(|(k, _)| k == "--preos");
    if !preos && o.journal.exists() {
        return Err(format!("journal {} exists: an earlier operation is unfinished, use `resume`", o.journal.display()));
    }
    check_system_disk(disk, &o)?;
    let d = Disk::open(disk, o.apply && !preos)?;
    let l = d.layout()?;
    let p = l.find_num(pnum).ok_or(format!("partition {pnum} not found"))?.clone();
    // PreOS reads a partition already at new_len as a shrink that finished
    if new_len >= p.length {
        return Err(format!("--size {new_len} is not smaller than the partition ({} bytes)", p.length));
    }
    let ss = Dev::sector_size(&d);
    let running_windows = match win::system_partition() {
        _ if preos => Some(false),
        Some((dsk, st)) => Some(dsk == disk && st == p.start),
        None if win::system_disk().ok() == Some(disk) => None,
        None => Some(false),
    };
    let mut boot = vec![0u8; ss as usize];
    let boot = Dev::read_at(&d, p.start, &mut boot).map(|_| boot);
    let mut plan = check::plan(&l, pnum);
    plan.checks.extend(ntfsmap::host_checks(pnum, &ntfsmap::Host { boot, length: p.length, sector: ss, running_windows }));
    let vols = win::volumes()?;
    let vol = win::find_volume(&vols, disk, p.start).map(|v| v.dev.clone());
    plan.checks.push(shrink_shadow_check(vol.as_deref()));
    let (reserve, keep) = shrink_reserve_check(vol.as_deref(), new_len);
    plan.checks.push(reserve);
    if !preos && let Some(v) = &vol {
        shrink_journal_check(&o.journal, v)?;
    }
    if preos {
        plan.checks.extend(preos_hiber_checks());
    }
    let id = d.identity();
    println!(
        "{}",
        tr!(
            "ntfs-shrink ディスク {disk}: パーティション #{pnum} を {} から {} へ (NTFS をオフラインで縮小。実行中はボリュームをロックしてマウント解除する)",
            "ntfs-shrink disk {disk}: partition #{pnum} from {} to {} (the NTFS is shrunk offline; the volume is locked and dismounted throughout)",
            mib(p.length),
            mib(new_len)
        )
    );
    print_checks(&plan.checks);
    print!("{}", id.render("target"));
    if let Some(e) = first_fail(&plan.checks) {
        return Err(e);
    }
    if preos {
        // the live volume cannot be locked (C: never can): estimate from a
        // racy read. PreOS plans again from the quiescent volume and refuses
        // there with nothing written
        match shrink_estimate(&d, p.start, p.length, new_len) {
            Ok(Ok((n, bytes))) => println!(
                "{}",
                tr!(
                    "見積もり (稼働中の読み取り): {n} 個のエクステント ({}) を新しい末尾の手前へ移動",
                    "estimate (live read): {n} extents ({}) to move below the new end",
                    mib(bytes)
                )
            ),
            Ok(Err(e)) => return Err(e),
            Err(e) => println!(
                "{}",
                tr!(
                    "  [!!] 稼働中のボリュームから見積もれませんでした ({e})。PreOS が静止したボリュームで計画し、無理なら何も書かずに拒否します",
                    "  [!!] could not estimate from the live volume ({e}); PreOS plans from the quiescent volume and refuses there without writing"
                )
            ),
        }
        let line = format!("plan: disk {disk} partition #{pnum} {} -> {}, offline NTFS shrink at the next restart (PreOS)", mib(p.length), mib(new_len));
        println!("{line}");
        if !o.apply {
            dry_run();
            return Ok(());
        }
        confirm::gate("partmove", &[("target", &id)], &[line])?;
        drop(d);
        let q = preos::Journal::initial(
            disk,
            l.disk_guid,
            win::new_guid()?,
            vec![alloc::Step::NtfsShrink { num: pnum, part: p.id, from_len: p.length, new_len }],
        );
        // C: cannot boot while it is shrunk: the boot default pins to the image (#63)
        let system = (win::system_partition() == Some((disk, p.start))).then_some(&p.id);
        return preos_reserve_plan(&q, &l, system);
    }
    // locked + dismounted from the walk to the end: the map the plan is made
    // from must still be the volume the engine rewrites
    // a snapshot taken between the check and the lock would break too, so
    // look again right before it. Not after: VSS answers OBJECT_NOT_FOUND for
    // a locked volume, dismounted or not (seen on Windows 11); the lock then
    // keeps any new snapshot out
    shrink_shadow_recheck(vol.as_deref())?;
    Dev::lock_volume(&d, p.start, p.length)?;
    let (sp, job) = shrink_walk_plan(&d, p.start, p.length, new_len, keep)?;
    let cs = job.cluster;
    if !new_len.is_multiple_of(MIB) {
        println!("{}", tl("  [!!] --size が 1 MiB 境界ではありません", "  [!!] --size is not 1 MiB aligned"));
    }
    // the count names $MFT/$MFTMirr's moves too — their clusters move like
    // any extent's, the boot sector's pointers just follow them
    let moves = sp.steps.len() + sp.mirr_move.is_some() as usize + sp.mft_move.is_some() as usize;
    let line = format!(
        "plan: disk {disk} partition #{pnum} {} -> {}, {} extents ({}) to move below the new end",
        mib(p.length),
        mib(new_len),
        moves,
        mib(sp.moved() * cs)
    );
    println!("{line}");
    if !o.apply {
        dry_run();
        return Ok(());
    }
    confirm::gate("partmove", &[("target", &id)], &[line])?;
    let mut store = FileShrinkStore::new(&o.journal);
    let st = shrinkrun::begin(&mut store, &l, &p.id, &job)?;
    let t0 = std::time::Instant::now();
    shrinkrun::run(&ShrinkDev(&d), &mut store, &job, &job.to_text(), st, o.crash_after, &mut shrink_progress())?;
    drop(d);
    eprintln!();
    runlog::note(&[format!("shrank partition #{pnum} to {new_len} bytes ({moves} extents moved)")]);
    println!("{}", tr!("完了: パーティションは {} ({}s)", "done: the partition is {} ({}s)", mib(new_len), t0.elapsed().as_secs()));
    Ok(())
}

/// The `--preos` estimate: the map and $Bitmap read off the live volume, no
/// consistency or quiescence checks (a mounted volume passes neither), then
/// the plan. Err: the read itself failed (the estimate is skipped); Ok(Err):
/// the planner refuses (no room, $MFT in the way) — PreOS would too.
fn shrink_estimate(d: &Disk, start: u64, len: u64, new_len: u64) -> Result<Result<(usize, u64), String>, String> {
    let mut rd = |off: u64, buf: &mut [u8]| {
        if off.checked_add(buf.len() as u64).is_none_or(|end| end > len) {
            return Err(format!("read at {off} runs past the partition's end"));
        }
        clone::ReadAt::read_at(d, start + off, buf)
    };
    let map = ntfsmap::read_map(&mut rd, Dev::sector_size(d))?;
    let bm = ntfsmap::volume_bitmap(&mut rd, &map)?;
    // a live volume changes under the read: an inconsistency is the race,
    // not the volume (plan() would refuse it)
    if let Some(p) = ntfsmap::check(&map, &bm).first() {
        return Err(format!("the live read is inconsistent: {p}"));
    }
    let cs = map.geom.cluster;
    if !new_len.is_multiple_of(cs) {
        return Ok(Err(format!("the new size must be a multiple of the cluster size ({cs} B)")));
    }
    Ok(shrink::plan(&map, &bm, new_len / cs).map(|p| (p.steps.len() + p.mirr_move.is_some() as usize + p.mft_move.is_some() as usize, p.moved() * cs)))
}

/// `shrinkrun::walk_plan` over the partition at `start` (raw reads, bounded by
/// its `len` bytes).
fn shrink_walk_plan(d: &Disk, start: u64, len: u64, new_len: u64, keep: u64) -> Result<(shrink::Plan, shrinkrun::Job), String> {
    let mut rd = |off: u64, buf: &mut [u8]| {
        if off.checked_add(buf.len() as u64).is_none_or(|end| end > len) {
            return Err(format!("read at {off} runs past the partition's end"));
        }
        clone::ReadAt::read_at(d, start + off, buf)
    };
    shrinkrun::walk_plan(&mut rd, Dev::sector_size(d), len, new_len, keep)
}

/// The clusters the shrunk volume must keep free, from the mounted volume
/// (NTFS's TotalReserved: Windows' reserved storage). Unknown fails closed.
fn shrink_keep(vol: Option<&str>) -> Result<(win::NtfsCounts, u64), String> {
    let v = vol.ok_or("the partition has no volume, so its reserved clusters cannot be read")?;
    let c = win::ntfs_cluster_counts(v)?;
    // a Windows on it must still be able to write once it boots
    let windows = Path::new(&format!("{}\\Windows\\System32\\ntoskrnl.exe", v.trim_end_matches('\\'))).exists();
    let keep = shrinkrun::keep_clusters(c.reserved, c.cluster, windows);
    Ok((c, keep))
}

/// The reserve check on the live volume (its used count is live too: PreOS
/// checks again on the quiescent map), and the keep that the plan carries.
fn shrink_reserve_check(vol: Option<&str>, new_len: u64) -> (alloc::Check, u64) {
    let (c, keep) = match shrink_keep(vol) {
        Ok(x) => x,
        Err(e) => return (alloc::Check::new("reserve", alloc::Status::Fail, tl("予約領域", "reserve"), tr!("予約済みクラスタを読めませんでした ({e})", "could not read the reserved clusters ({e})")), 0),
    };
    let what = tl("予約領域", "reserve");
    let check = match shrinkrun::room_check(c.total - c.free, new_len / c.cluster, keep, c.cluster) {
        Ok(()) => alloc::Check::new(
            "reserve",
            alloc::Status::Ok,
            what,
            tr!(
                "縮小後も {} (NTFS の予約 {} を含む) が空きとして残ります",
                "{} stays free after the shrink (NTFS's reserve, {}, included)",
                mib(keep * c.cluster),
                mib(c.reserved * c.cluster)
            ),
        ),
        Err(e) => alloc::Check::new("reserve", alloc::Status::Fail, what, e),
    };
    (check, keep)
}

/// volsnap tracks cluster offsets: moving clusters breaks snapshots of the
/// volume and snapshots whose diff area lives on it alike.
fn shrink_shadow_check(vol: Option<&str>) -> alloc::Check {
    let Some(v) = vol else {
        return alloc::Check::new("shadow", alloc::Status::Fail, "VSS", tl("パーティションにボリュームがなく、シャドウ コピーを確認できません", "the partition has no volume, so its shadow copies cannot be checked"));
    };
    match vss::shadow_ties(v) {
        Ok((0, 0)) => alloc::Check::new("shadow", alloc::Status::Ok, "VSS", tl("シャドウ コピーなし", "no shadow copies")),
        Ok((of, on)) => {
            let mut fix = Vec::new();
            if of > 0 {
                fix.push(tl("このボリュームのスナップショットは vssadmin delete shadows /for=<ドライブ>: で削除", "delete the snapshots of this volume with vssadmin delete shadows /for=<drive>:"));
            }
            if on > 0 {
                fix.push(tl("ここに差分データを置くスナップショットは partmove shadows --delete <ドライブ> で削除", "delete the snapshots storing diff data here with partmove shadows --delete <drive>"));
            }
            alloc::Check::new(
                "shadow",
                alloc::Status::Fail,
                "VSS",
                tr!(
                    "このボリュームのシャドウ コピー {of} 個 / ここに差分データを置くシャドウ コピー {on} 個。オフライン縮小はクラスタを動かすので、どちらも壊れます",
                    "{of} shadow copies of this volume / {on} shadow copies with their diff data on it: the offline shrink moves clusters, which breaks both"
                ),
            )
            .fix(format!("{} {}", fix.join(tl("、", "; ")), tl("(復元ポイントは失われます)", "(the restore points are lost)")))
        }
        Err(e) => alloc::Check::new("shadow", alloc::Status::Fail, "VSS", tr!("シャドウ コピーを確認できませんでした ({e})", "could not check the shadow copies ({e})")),
    }
}

fn shrink_shadow_recheck(vol: Option<&str>) -> Result<(), String> {
    let c = [shrink_shadow_check(vol)];
    match first_fail(&c) {
        Some(e) => {
            print_checks(&c);
            Err(e)
        }
        None => Ok(()),
    }
}

/// `resume` on an ntfs-shrink journal: find the disk by its GUID, gate, run.
fn resume_shrink(text: &str, o: &Opts) -> Result<(), String> {
    if json::enabled() {
        return Err("ntfs-shrink has no --json output yet".into());
    }
    let st = shrinkrun::State::from_text(text)?;
    let mut store = FileShrinkStore::new(&o.journal);
    let plan_text = std::fs::read_to_string(&store.plan).map_err(|e| format!("{}: {e}", store.plan.display()))?;
    let job = shrinkrun::Job::from_text(&plan_text)?;
    let mut found = None;
    for n in win::disk_numbers()? {
        if let Some(d) = Disk::open_if_exists(n)?
            && Dev::layout(&d).is_ok_and(|l| l.disk_guid == st.disk_guid)
        {
            found = Some(n);
            break;
        }
    }
    let disk = found.ok_or(format!("no disk has the journal's GUID {}", st.disk_guid))?;
    check_system_disk(disk, o)?;
    let d = Disk::open(disk, o.apply)?;
    let id = d.identity();
    let line = format!(
        "resume: ntfs-shrink disk {disk} partition {} {} -> {}, phase {}, {}/{} extents, finish step {}",
        st.part_id,
        mib(st.old_length),
        mib(st.new_length),
        st.phase.as_str(),
        st.done,
        job.steps.len(),
        st.fin
    );
    println!("{line}");
    print!("{}", id.render("target"));
    if !o.apply {
        dry_run();
        return Ok(());
    }
    confirm::gate("partmove", &[("target", &id)], &[line])?;
    // whatever mounted the range since (a finished primary is NTFS again; a
    // Hide crash may have left the volume mountable all along). The journal
    // must not sit on it — the lock would trap it
    let vols = win::volumes()?;
    let vol = win::find_volume(&vols, disk, st.start).map(|v| v.dev.clone());
    // Hide re-plans from a volume that was mountable: a snapshot taken
    // meanwhile would break once its clusters move
    let hide_vol = vol.as_deref().filter(|_| st.phase == shrinkrun::Phase::Hide);
    if let Some(v) = &vol {
        shrink_journal_check(&o.journal, v)?;
    }
    if hide_vol.is_some() {
        shrink_shadow_recheck(hide_vol)?;
    }
    // past the GPT write only the journal is left, and Windows may have the
    // shrunk volume mounted with files open: no lock for that
    let gpt_landed = st.phase == shrinkrun::Phase::Finish
        && Dev::layout(&d)?.find_id(&st.part_id).is_some_and(|p| p.start == st.start && p.length == st.new_length && p.ptype == st.orig_type);
    if !gpt_landed {
        Dev::lock_volume(&d, st.start, st.old_length)?;
    }
    let new_len = st.new_length;
    let dev = ShrinkDev(&d);
    let (job, plan_text, st) = if st.phase == shrinkrun::Phase::Hide {
        shrinkrun::rehide(&dev, &mut store, st, &plan_text)?
    } else {
        (job, plan_text, st)
    };
    shrinkrun::run(&dev, &mut store, &job, &plan_text, st, o.crash_after, &mut shrink_progress())?;
    drop(d);
    eprintln!();
    runlog::note(&[format!("resumed shrink finished: {new_len} bytes")]);
    println!("{}", tr!("完了: パーティションは {}", "done: the partition is {}", mib(new_len)));
    Ok(())
}

// ---- fsconvert: FAT/FAT32 -> NTFS in place, via Windows' convert.exe ----

/// `fsconvert <disk#> <part#> --to ntfs`: run `convert <X>: /fs:ntfs /x` on the
/// partition's volume. The plan and refusal rules are src/fsconvert.rs on top
/// of partops::protect_checks (Op::FsConvert); what is here: argument parsing,
/// the host facts, the one-way confirmation (NTFS never converts back to
/// FAT32), the child run, and the filesystem read-back.
fn cmd_fsconvert(args: &[String]) -> Result<(), String> {
    use std::process::Command;
    let (o, kv) = parse_opts(args)?;
    let pos: Vec<&String> = kv.iter().filter(|(k, _)| k.is_empty()).map(|(_, v)| v).collect();
    let get = |k: &str| kv.iter().find(|(key, _)| key == k).map(|(_, v)| v.as_str());
    if pos.len() != 2 {
        return Err("need <disk#> <part#> --to ntfs".into());
    }
    let disk: u32 = pos[0].parse().map_err(|_| "bad disk number")?;
    let pnum: u32 = pos[1].parse().map_err(|_| "bad partition number")?;
    let to = get("--to").ok_or("need --to ntfs|fat32")?;
    match to {
        "ntfs" => {}
        "fat32" => {
            let stage = match get("--stage") {
                Some(v) => v.trim_end_matches('\\').to_string(),
                None => return Err("need --stage <X:\\dir> for NTFS -> FAT32".into()),
            };
            return cmd_fat32(&o, disk, pnum, &stage, kv.iter().any(|(k, _)| k == "--accept-loss"));
        }
        _ => return Err("--to must be ntfs or fat32".into()),
    }
    if get("--stage").is_some() || kv.iter().any(|(k, _)| k == "--accept-loss") {
        return Err("--stage and --accept-loss belong to --to fat32".into());
    }
    if json::enabled() && o.apply && !confirm::yes() {
        return Err("--json with --apply requires --yes (the GUI does the confirmation); nothing was written".into());
    }
    if o.apply {
        // an unfinished move / allocate owns the layout until it is resumed
        if o.journal.exists() {
            return Err(format!("journal {} exists: an earlier operation is unfinished, use `resume`", o.journal.display()));
        }
        check_system_disk(disk, &o)?;
    }
    let d = Disk::open(disk, false)?;
    let l = d.layout()?;
    let p = l.find_num(pnum).ok_or(format!("partition {pnum} not found"))?.clone();
    let vols = win::volumes()?;
    let mut plan = check::plan(&l, pnum);
    let (st, extra) = part_status(&d, &p, &vols);
    plan.checks.extend(extra);
    plan.checks.extend(partops::protect_checks(partops::Op::FsConvert, &p.ptype, &st, o.force_system));
    let vol = win::find_volume(&vols, disk, p.start);
    let (label, fs) = vol.and_then(|v| win::volume_info(&v.dev)).map(|(a, b)| (Some(a), Some(b))).unwrap_or((None, None));
    let letter = vol.and_then(|v| win::volume_letters(&v.dev).into_iter().next());
    let space = vol.and_then(|v| win::volume_space(&v.dev));
    let dirty = vol.and_then(|v| win::volume_dirty(&v.dev).ok());
    let host = fsconvert::Host { fs: fs.clone(), letter: letter.clone(), space, dirty };
    plan.checks.extend(fsconvert::host_checks(pnum, &host));
    let used_free = space.map(|(total, free)| (total.saturating_sub(free), free));
    let need = used_free.map(|(u, _)| fsconvert::need_bytes(u));
    let id = d.identity();
    let plan_line = format!(
        "fsconvert disk {disk}: partition #{pnum} — {} -> NTFS, one-way (convert {} /fs:ntfs /x)",
        fs.as_deref().unwrap_or("?"),
        letter.as_deref().unwrap_or("?")
    );
    if json::enabled() {
        json::emit(&json::fsconvert_plan(
            disk,
            &p,
            letter.as_deref(),
            fs.as_deref(),
            used_free.map(|v| v.0),
            used_free.map(|v| v.1),
            need,
            &plan.checks,
            o.apply,
            &id,
        ));
    } else {
        println!("{plan_line}");
        print_checks(&plan.checks);
        print!("{}", id.render("target"));
    }
    if let Some(e) = first_fail(&plan.checks) {
        return Err(e);
    }
    if !o.apply {
        dry_run();
        return Ok(());
    }
    let target = letter.ok_or("fsconvert: the volume has no drive letter")?;
    confirm::gate("partmove", &[("target", &id)], std::slice::from_ref(&plan_line))?;
    let t0 = std::time::Instant::now();
    if json::enabled() {
        // convert prints no progress — an indeterminate progress event lets the
        // GUI show the conversion is running
        json::emit(&json::phased_progress("convert", 0, 0, 0));
    }
    // convert asks for the current volume label on stdin — answer it in the OEM
    // codepage (a labelled volume with no answer fails the label check); /x
    // answers the force-dismount question by doing it
    let input = win::oem_bytes(&format!("{}\r\n", label.unwrap_or_default()));
    let mut c = Command::new("convert");
    c.arg(&target).arg("/fs:ntfs").arg("/x");
    let out = partmove::deadline::output_in(&mut c, &input, None).map_err(|e| format!("convert {target}: {e}"))?;
    let text = win::oem_text(&out.stdout) + &win::oem_text(&out.stderr);
    let summary = check::summary(&text, 6);
    let code = out.status.code();
    // read the filesystem name back: a code-0 run must report NTFS now
    let fs_after = vol.and_then(|v| win::volume_info(&v.dev)).map(|(_, f)| f);
    if json::enabled() {
        json::emit(&json::fsconvert_result(&target, code, fs_after.as_deref(), t0.elapsed().as_secs(), &summary));
    } else {
        for l in &summary {
            println!("  {l}");
        }
    }
    if code != Some(0) {
        return Err(format!(
            "convert {target} exited with code {}",
            code.map(|c| c.to_string()).unwrap_or_else(|| "?".into())
        ));
    }
    if fs_after.as_deref() != Some("NTFS") {
        return Err(format!("convert {target} reported success but the volume reads back as {fs_after:?}"));
    }
    runlog::note(&[plan_line, format!("convert {target} /fs:ntfs /x -> 0")]);
    if json::enabled() {
        json::emit(&json::attr_done("fsconvert", t0.elapsed().as_secs()));
    } else {
        println!("done in {}s", t0.elapsed().as_secs());
    }
    Ok(())
}

// ---- NTFS -> FAT32: the staged conversion (#82, stage 2) ----
// Same shape as recluster: the verified stage folder holds everything, the
// volume is reformatted FAT32 by FormatEx (GPT entry, label and letters
// untouched), and the contents move back. `kind=fsconvert` journal drives
// `resume`; the drop set inside it records the accepted losses.

struct FileFcJournal<'a>(&'a Path);

impl fsconvert::FcStore for FileFcJournal<'_> {
    fn save(&mut self, j: &fsconvert::FcJournal) -> Result<(), String> {
        write_journal(self.0, &j.to_text())
    }
    fn remove(&mut self) -> Result<(), String> {
        std::fs::remove_file(self.0).map_err(|e| format!("remove journal: {e}"))
    }
}

struct FcHostOps {
    disk: u32,
    fs: winfs::WinFs,
    removable: bool,
}

impl fsconvert::FcOps for FcHostOps {
    fn layout(&self) -> Result<engine::Layout, String> {
        Disk::open(self.disk, false)?.layout()
    }
    fn root(&self, part: &guid::Guid) -> Result<String, String> {
        let l = self.layout()?;
        let p = l.find_id(part).ok_or("partition gone")?;
        let vols = win::volumes()?;
        let v = win::find_volume(&vols, self.disk, p.start).ok_or(format!("partition #{} has no volume", p.number))?;
        Ok(v.dev.trim_end_matches('\\').to_string())
    }
    fn fs(&mut self) -> &mut dyn fmove::Fs {
        &mut self.fs
    }
    fn is_raw(&self, part: &guid::Guid) -> bool {
        self.root(part).is_ok_and(|root| winfs::is_raw(&root))
    }
    fn fs_of(&self, part: &guid::Guid) -> Result<String, String> {
        let root = self.root(part)?;
        win::volume_info(&root).map(|(_, f)| f).ok_or_else(|| format!("cannot read the filesystem of {root}"))
    }
    fn format(&mut self, part: &guid::Guid, label: &str) -> Result<(), String> {
        let root = self.root(part)?;
        fmt::format(&fmt_root(&root), "FAT32", (!label.is_empty()).then_some(label), true, self.removable, 0, fmt_progress())?;
        if !json::enabled() {
            eprintln!();
        }
        runlog::note(&["formatted FAT32 (fsconvert)".to_string()]);
        Ok(())
    }
}

fn fc_desc(s: &fsconvert::FcStep, l: &engine::Layout) -> String {
    use fsconvert::FcStep;
    let n = |g: &guid::Guid| l.find_id(g).map(|p| format!("#{}", p.number)).unwrap_or_else(|| "(gone)".into());
    match s {
        FcStep::Stage { part } => tr!("{} の全ファイルを退避フォルダへ移す", "move every file on {} to the stage folder", n(part)),
        FcStep::Format { part, label } => tr!(
            "{} を FAT32 で再フォーマットする (ラベル {})",
            "reformat {} as FAT32 (label {})",
            n(part),
            if label.is_empty() { "-".to_string() } else { label.clone() }
        ),
        FcStep::Restore { part } => tr!("退避フォルダの中身を {} へ戻す", "move the stage folder's contents back to {}", n(part)),
    }
}

/// `partmove fsconvert <disk#> <part#> --to fat32 --stage <X:\dir>
/// [--accept-loss]` — NTFS -> FAT32 via a verified stage folder.
fn cmd_fat32(o: &Opts, disk: u32, pnum: u32, stage: &str, accept_loss: bool) -> Result<(), String> {
    // --stage names a folder on a different volume: a drive-letter path or a
    // \\?\Volume{guid}\ path, never a volume root (it is removed when done)
    let stage_root = stage_volume_root(stage).ok_or("bad --stage: give an absolute path like X:\\dir")?;
    if stage_root == stage {
        return Err("bad --stage: name a folder, not the volume root".into());
    }
    if json::enabled() && o.apply && !confirm::yes() {
        return Err("--json with --apply requires --yes (the GUI does the confirmation); nothing was written".into());
    }
    if o.journal.exists() {
        return Err(format!("journal {} exists: an earlier operation is unfinished, use `resume`", o.journal.display()));
    }
    check_system_disk(disk, o)?;
    let d = Disk::open(disk, false)?;
    let l = d.layout()?;
    let p = l.find_num(pnum).ok_or(format!("partition {pnum} not found"))?.clone();
    let vols = win::volumes()?;
    let mut checks = check::plan(&l, pnum).checks;
    let (st, extra) = part_status(&d, &p, &vols);
    checks.extend(extra);
    checks.extend(partops::protect_checks(partops::Op::FsConvert, &p.ptype, &st, o.force_system));
    let root = win::find_volume(&vols, disk, p.start).map(|v| v.dev.trim_end_matches('\\').to_string());
    let p_letters: Vec<String> = root.as_deref().map(win::volume_letters).unwrap_or_default();
    // the journal must survive the format: refuse it on the partition's own
    // letters or inside the stage folder
    let jpath = o.journal.to_string_lossy().to_ascii_lowercase();
    if p_letters.iter().any(|l| jpath.starts_with(&l.to_ascii_lowercase())) || jpath.starts_with(&stage.to_ascii_lowercase()) {
        return Err("the journal file must not be on the partition or inside --stage".into());
    }
    // which volume holds --stage: its own drive letter, a \\?\Volume{guid}
    // root, or P itself (when P holds the letter the stage path names)
    let stage_same: Option<bool> = if stage_root.starts_with("\\\\?\\") {
        root.as_deref().map(|r| stage_root.trim_end_matches('\\').eq_ignore_ascii_case(r))
    } else {
        Some(p_letters.iter().any(|l| l.eq_ignore_ascii_case(stage_root.trim_end_matches('\\'))))
    };
    let stage_dev = stage_dev(&vols, &stage_root, disk);
    let stage_fs = stage_dev.as_deref().and_then(|dev| win::volume_info(dev).map(|(_, fs)| fs));
    let (stage_free, stage_cluster) = match stage_dev.as_deref().and_then(win::volume_space) {
        Some((_, free)) => (Some(free), winfs::space(&stage_root).map(|(_, c)| c).unwrap_or(4096)),
        None => (None, 4096),
    };
    let fs = root.as_deref().and_then(|r| win::volume_info(r).map(|(_, f)| f));
    // the pre-scan always runs before apply: every loss is listed, the >4 GiB
    // files refuse outright, the fatal move problems come back as `problems`
    let (mut losses, mut problems, mut carriable) = (Vec::new(), Vec::new(), Vec::new());
    if let Some(r) = &root
        && fs.as_deref() == Some("NTFS")
    {
        let (entries, ls, probs) = winfs::scan_fat(r, splitmerge::ROOT_SKIP)?;
        (losses, problems) = (ls, probs);
        carriable = entries;
    }
    let drops = fsconvert::drop_set(&losses);
    let used = fmove::tally(&carriable.iter().filter(|e| !fsconvert::drop_covers(&drops, &e.rel)).cloned().collect::<Vec<_>>());
    let plist: Vec<(String, String)> = problems.iter().map(|p| (p.path.clone(), p.why.clone())).collect();
    let label = root.as_deref().and_then(win::volume_info).map(|(lab, _)| lab).unwrap_or_default();
    let host = fsconvert::FatHost {
        fs,
        stage_same,
        stage_fs,
        stage_free,
        stage_cluster,
        used,
        problems: problems.len(),
        big: losses.iter().filter(|p| p.kind == fsconvert::FatKind::TooBig).count(),
        losses,
        accept_loss,
    };
    let mut plan = fsconvert::fat32_plan(&l, pnum, &host, stage, &label);
    plan.checks.splice(0..0, checks);
    let id = d.identity();
    let num = |g: &guid::Guid| l.find_id(g).map(|p| p.number);
    let line = format!("fsconvert disk {disk}: partition #{pnum} — NTFS -> FAT32 via {stage}");
    if json::enabled() {
        json::emit(&json::fc_plan(disk, pnum, &plan, &num, stage, &host.losses, &plist, accept_loss, &id, o.apply, None));
    } else {
        println!("{line}");
        for (i, s) in plan.steps.iter().enumerate() {
            println!("  {}. {}", i + 1, fc_desc(s, &l));
        }
        println!("  {} files, {}", plan.total.files, mib(plan.total.bytes));
        if !host.losses.is_empty() {
            for p in &host.losses {
                println!("  loss: {} ({})", p.rel, p.kind.name());
            }
        }
        for (path, why) in &plist {
            println!("  refuse: {path} ({why})");
        }
        print_checks(&plan.checks);
        print!("{}", id.render("target"));
    }
    if let Some(e) = first_fail(&plan.checks) {
        return Err(e);
    }
    if !o.apply {
        dry_run();
        return Ok(());
    }
    confirm::gate(
        "partmove",
        &[("target", &id)],
        std::slice::from_ref(&format!("{line} — reformats #{pnum} as FAT32; the files live in {stage} until they are moved back")),
    )?;
    let j = fsconvert::FcJournal {
        disk,
        disk_guid: plan.disk_guid,
        stage: stage.to_string(),
        stage_id: win::new_guid()?,
        proof: partmove::stage::Proof::default(),
        moved: fmove::Tally::default(),
        steps: plan.steps,
        drops: plan.drops,
        done: 0,
    };
    write_journal(&o.journal, &j.to_text())?;
    run_fc(j, o)
}

fn run_fc(j: fsconvert::FcJournal, o: &Opts) -> Result<(), String> {
    let total = j.steps.len() as u64;
    let removable = Disk::open(j.disk, false).map(|d| d.identity().removable).unwrap_or(false);
    let mut wfs = winfs::WinFs::new()?;
    wfs.set_drops(j.drops.iter().cloned().collect());
    let mut ops = FcHostOps { disk: j.disk, fs: wfs, removable };
    let t0 = std::time::Instant::now();
    let cur = std::cell::Cell::new(0u64);
    let last = std::cell::Cell::new(std::time::Instant::now());
    let mut on_step = |n: u32, s: &fsconvert::FcStep| {
        cur.set(n as u64);
        if json::enabled() {
            json::emit(&json::fc_step(n as u64, total, s, false));
        } else {
            eprintln!("step {n}/{total}: {:?}", s);
        }
        runlog::note(&[format!("step {n}/{total}: {s:?}")]);
    };
    let mut on_progress = |done: fmove::Tally, all: fmove::Tally| {
        if done != all && last.get().elapsed().as_millis() < 250 {
            return;
        }
        last.set(std::time::Instant::now());
        let rate = (done.bytes as f64 / t0.elapsed().as_secs_f64().max(0.001)) as u64;
        if json::enabled() {
            json::emit(&json::sm_progress(cur.get(), done.files, all.files, done.bytes, all.bytes, rate));
        } else {
            eprint!("\r{}/{} files  {} / {}   ", done.files, all.files, mib(done.bytes), mib(all.bytes));
        }
    };
    let r = fsconvert::fc_run(&mut FileFcJournal(&o.journal), &mut ops, j, fsconvert::FcCrash { step: o.crash_after }, &mut on_step, &mut on_progress);
    if !json::enabled() {
        eprintln!();
    }
    r?;
    if json::enabled() {
        json::emit(&json::alloc_done(t0.elapsed().as_secs()));
    } else {
        println!("done in {}s", t0.elapsed().as_secs());
    }
    Ok(())
}

/// `resume` on an fsconvert journal: show what is left, gate, run.
fn resume_fc(j: fsconvert::FcJournal, o: &Opts) -> Result<(), String> {
    check_system_disk(j.disk, o)?;
    let d = Disk::open(j.disk, false)?;
    let l = d.layout()?;
    fsconvert::fc_validate(&j, &l)?;
    let id = d.identity();
    let num = |g: &guid::Guid| l.find_id(g).map(|p| p.number);
    let line = format!("resume fsconvert on disk {}: step {}/{}", j.disk, j.done + 1, j.steps.len());
    if json::enabled() {
        let pnum = j.steps.first().map(|s| match s {
            fsconvert::FcStep::Stage { part } | fsconvert::FcStep::Format { part, .. } | fsconvert::FcStep::Restore { part } => num(part).unwrap_or(0),
        });
        let plan = fsconvert::FatPlan { disk_guid: j.disk_guid, steps: j.steps.clone(), checks: Vec::new(), total: j.moved, drops: j.drops.clone() };
        json::emit(&json::fc_plan(j.disk, pnum.unwrap_or(0), &plan, &num, &j.stage, &[], &[], false, &id, o.apply, Some(j.done)));
    } else {
        println!("{line}");
        for (i, s) in j.steps.iter().enumerate() {
            println!("  {}. {}{}", i + 1, fc_desc(s, &l), if i < j.done { " (done)" } else { "" });
        }
        print!("{}", id.render("target"));
    }
    if !o.apply {
        dry_run();
        return Ok(());
    }
    confirm::gate("partmove", &[("target", &id)], &[line])?;
    drop(d);
    run_fc(j, o)
}

/// Copy the registered WinRE boot entry onto our own one-shot entry pointing at
/// the staged image. {default} and the WinRE entry itself are never written;
/// the caller does the `bcd_arm` after its state file knows the new entry.
/// Returns the new entry's {guid}.
fn preos_arm(locator: &str, wim_path: &str) -> Result<String, String> {
    let winre = win::bcd_winre_entry()?.ok_or(
        "no registered WinRE boot entry to copy; enable WinRE (reagentc /enable) or create Windows PE \
         media with the ADK and boot it manually",
    )?;
    let (dev, osdev) = win::bcd_devices(&winre)?;
    // ramdisk=[<locator>]<path>,{options-guid}: keep the options object the
    // registered WinRE uses, point locator+path at the staged image
    let rd = |v: &str| -> Result<String, String> {
        if !v.starts_with("ramdisk=[") {
            return Err(format!("the WinRE entry's device is not a ramdisk: {v}"));
        }
        let (_, rest) = v.split_once(']').ok_or_else(|| "the WinRE entry's ramdisk value is malformed".to_string())?;
        let (_, opts) = rest.split_once(',').ok_or_else(|| "the WinRE entry's ramdisk value is malformed".to_string())?;
        Ok(format!("ramdisk=[{locator}]{wim_path},{opts}"))
    };
    let (newdev, newos) = (rd(&dev)?, rd(&osdev)?);
    let e = win::bcd_copy(&winre, preos::BCD_DESC)?;
    if let Err(err) = win::bcd_set(&e, "device", &newdev).and_then(|()| win::bcd_set(&e, "osdevice", &newos)) {
        let _ = win::bcd_delete(&e);
        return Err(err);
    }
    Ok(e)
}

/// Same temp + fsync + durable-rename as write_journal, for the WIM payload.
fn copy_durable(src: &Path, dst: &Path) -> Result<(), String> {
    let mut tmp = dst.to_path_buf().into_os_string();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    std::fs::copy(src, &tmp).map_err(|e| format!("copy {}: {e}", src.display()))?;
    // FlushFileBuffers needs a handle with write access
    std::fs::OpenOptions::new()
        .write(true)
        .open(&tmp)
        .and_then(|f| f.sync_all())
        .map_err(|e| format!("sync {}: {e}", tmp.display()))?;
    win::rename_durable(&tmp, dst)
}

/// The refusal PreOS staging and `media` print when no winre.wim exists to
/// derive from — the ADK path is the fallback either way (issue #14).
const WINRE_MISSING: &str = "no local Windows Recovery Environment: the staged image needs winre.wim. \
    Create Windows PE media with the ADK instead (`copype amd64 <dir>` then `MakeWinPEMedia`), inject \
    partmove.exe and the launch files by hand, and boot it once — v1 refuses what it cannot stage \
    automatically";

/// The winre.wim copy -> DISM mount -> inject -> commit pipeline the PreOS
/// reservation and `media` share (issue #14). A mount a cut-short earlier run
/// left behind is discarded first; a failed `inject` unmounts with /Discard so
/// a half-edited image is never committed. Returns (the staged WIM, the
/// registered WinRE's (disk, partition) — for callers that place on it).
fn stage_wim(
    work: &Path,
    wim_name: &str,
    inject: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<(PathBuf, Option<(u32, u32)>), String> {
    // an earlier staging cut short (crash, power loss) can leave the image
    // mounted, which also keeps the work dir from being removed
    win::dism_discard_stale(&work.join("mnt"));
    match std::fs::remove_dir_all(work) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("clear {}: {e}", work.display())),
    }
    std::fs::create_dir_all(work).map_err(|e| format!("{}: {e}", work.display()))?;
    let staged = work.join(wim_name);
    // the source: where reagentc says the enabled WinRE lives (on a recovery
    // partition, \Recovery\WindowsRE), or the copy a disabled WinRE leaves in
    // the running Windows
    let re = win::winre_location()?;
    match re {
        Some((disk, part)) => {
            let dir = win::winre_dir()?.unwrap_or_else(|| r"Recovery\WindowsRE".into());
            with_part_mounted(disk, part, "wim-src", |m| {
                std::fs::copy(m.join(&dir).join("winre.wim"), &staged)
                    .map(|_| ())
                    .map_err(|e| format!("copy {dir}\\winre.wim off the recovery partition: {e}"))
            })?;
        }
        None => {
            let src = PathBuf::from(format!(r"{}\Windows\System32\Recovery\Winre.wim", win::system_drive()?));
            if !src.exists() {
                return Err(WINRE_MISSING.into());
            }
            std::fs::copy(&src, &staged).map_err(|e| format!("copy {}: {e}", src.display()))?;
        }
    }
    // the copy keeps winre.wim's hidden + system attributes; the staged image
    // is our own file (and lands on the user's media as a plain boot.wim)
    win::set_normal_attributes(&staged)?;
    let mnt = work.join("mnt");
    std::fs::create_dir_all(&mnt).map_err(|e| format!("{e}"))?;
    win::dism_mount(&staged, &mnt)?;
    let inject = inject(&mnt);
    // a failed injection must not leave a half-edited image mounted
    let un = win::dism_unmount(&mnt, inject.is_ok());
    inject.and(un)?;
    Ok((staged, re))
}

/// The PreOS injection set: the exe at the image root (X:\partmove.exe) and the
/// launch files — byte-for-byte `preos::WINPESHL_INI`/`STARTNET_CMD`.
fn inject_preos(mnt: &Path) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| format!("current exe: {e}"))?;
    // WinPE has no VC++ runtime: the injected exe must be the
    // static-CRT build, same as the release zip ships
    std::fs::copy(&exe, mnt.join("partmove.exe")).map_err(|e| format!("inject partmove.exe: {e}"))?;
    let sys32 = mnt.join(r"Windows\System32");
    std::fs::write(sys32.join("winpeshl.ini"), preos::WINPESHL_INI).map_err(|e| format!("winpeshl.ini: {e}"))?;
    // the fallback launcher: if winpeshl.ini is ignored startnet.cmd
    // runs instead, and a dead end still reboots back to Windows
    std::fs::write(sys32.join("startnet.cmd"), preos::STARTNET_CMD).map_err(|e| format!("startnet.cmd: {e}"))?;
    pe_without_fvevol(mnt)
}

/// Both images run moves of BitLocker partitions, which BitLocker's own driver would
/// refuse (see win::pe_disable_fvevol).
fn pe_without_fvevol(mnt: &Path) -> Result<(), String> {
    let changed = win::pe_disable_fvevol(mnt)?;
    json::info(&format!(
        "image: BitLocker driver (fvevol) disabled{}",
        if changed.is_empty() { String::new() } else { format!(", filter removed from {}", changed.join(", ")) }
    ));
    Ok(())
}

/// Stage the PreOS image where the queue never writes, so a power loss mid-move
/// can still boot it (#63): the WinRE partition, else the Windows volume, else
/// another NTFS/FAT data partition (the operation's disk first). Returns (partition,
/// disk GUID, offset, path, resumable); not resumable = only the C: being moved had
/// room — it is used anyway, and a run cut off mid-move then needs the media.
fn preos_stage_wim(op_disk: u32, writes: &[(u64, u64)], sites: &[preos::Site]) -> Result<(guid::Guid, guid::Guid, u64, String, bool), String> {
    let work = programdata_dir().join("preos-wim");
    let (staged, re) = stage_wim(&work, preos::WIM_NAME, inject_preos)?;
    let sysdrive = win::system_drive()?;
    let need = std::fs::metadata(&staged).map_err(|e| format!("{}: {e}", staged.display()))?.len() + 64 * MIB;
    let written = |disk: u32, start: u64, len: u64| disk == op_disk && preos::overlaps(writes, start, len);
    // a mounted candidate: a filesystem bootmgr reads a ramdisk from, and the room
    let place = |disk: u32, part: u32, rel: &Path| {
        with_part_mounted(disk, part, "preos-dst", |m| {
            let root = m.display().to_string();
            // a recovery partition is often sized for winre.wim alone
            if !win::volume_info(&root).is_some_and(|(_, fs)| matches!(fs.as_str(), "NTFS" | "FAT32" | "FAT"))
                || win::volume_space(&root).is_none_or(|(_, free)| free < need)
            {
                return Ok(false);
            }
            std::fs::create_dir_all(m.join(rel)).map_err(|e| format!("{e}"))?;
            copy_durable(&staged, &m.join(rel.join(preos::WIM_NAME)))?;
            Ok(true)
        })
    };
    if let Some((disk, part)) = re {
        let l = Disk::open(disk, false)?.layout()?;
        let p = l.parts.iter().find(|p| p.number == part).ok_or("the WinRE partition vanished")?;
        let rel = PathBuf::from(r"Recovery\disk-manage");
        if !written(disk, p.start, p.length) && place(disk, part, &rel)? {
            return Ok((p.id, l.disk_guid, p.start, format!("\\{}", rel.join(preos::WIM_NAME).display()), true));
        }
    }
    let (sdisk, sstart) = win::system_partition().ok_or("cannot find the partition of the running Windows")?;
    let sl = Disk::open(sdisk, false)?.layout()?;
    let sp = sl.parts.iter().find(|p| p.start == sstart).ok_or("the Windows partition is not in the layout")?;
    let rel = PathBuf::from("disk-manage");
    let on_c = || -> Result<bool, String> {
        if win::volume_space(&sysdrive).is_none_or(|(_, f)| f < need) {
            return Ok(false);
        }
        let dir = PathBuf::from(format!("{sysdrive}\\")).join(&rel);
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        copy_durable(&staged, &dir.join(preos::WIM_NAME))?;
        Ok(true)
    };
    let c_written = written(sdisk, sp.start, sp.length);
    if !c_written && on_c()? {
        return Ok((sp.id, sl.disk_guid, sp.start, format!("\\{}", rel.join(preos::WIM_NAME).display()), true));
    }
    let mut others: Vec<&preos::Site> = sites
        .iter()
        .filter(|s| s.class == preos::Class::Data && !(s.disk == sdisk && s.start == sstart) && !written(s.disk, s.start, s.length))
        .collect();
    others.sort_by_key(|s| (s.disk != op_disk, s.disk, s.start));
    for s in others {
        if place(s.disk, s.number, &rel)? {
            return Ok((s.part_id, s.disk_guid, s.start, format!("\\{}", rel.join(preos::WIM_NAME).display()), true));
        }
    }
    if c_written && on_c()? {
        return Ok((sp.id, sl.disk_guid, sp.start, format!("\\{}", rel.join(preos::WIM_NAME).display()), false));
    }
    Err(format!("no room for the PreOS image ({} MiB) on the recovery partition, {sysdrive} or another partition", need / MIB))
}

/// Run `f` with partition `part` of `disk` mounted at a scratch folder under
/// ProgramData (`name`); the folder is unmounted and removed whatever `f` returns.
fn with_part_mounted<T>(disk: u32, part: u32, name: &str, f: impl FnOnce(&Path) -> Result<T, String>) -> Result<T, String> {
    let mount = programdata_dir().join(name);
    let _ = std::fs::remove_dir_all(&mount);
    std::fs::create_dir_all(&mount).map_err(|e| format!("{}: {e}", mount.display()))?;
    let r = win::mount_dir(disk, part, &mount).and_then(|()| {
        let r = f(&mount);
        let _ = win::unmount_dir(disk, part, &mount);
        r
    });
    let _ = std::fs::remove_dir_all(&mount);
    r
}

/// Best-effort undo of everything a reservation created: disarm the one-shot
/// boot, delete the copied BCD entry, remove the staged WIM and the queue dir.
/// Missing pieces are already done — this is idempotent, and it is also the
/// rollback path of a half-failed reservation.
fn preos_cleanup(st: &preos::HostState) -> Result<(), String> {
    // the bootsequence may already have been consumed by a boot; deleting a
    // missing value is a no-op we do not surface
    let _ = win::bcd_disarm();
    if !st.bcd.is_empty() {
        // a run cut off with C: in flight left the default pinned to our entry (#63):
        // give it back (saved default, else the running Windows) before the entry goes
        if win::bcd_default().ok().flatten().is_some_and(|d| d.eq_ignore_ascii_case(&st.bcd)) {
            let saved = mount_queue(st).ok().and_then(|(dir, d, p)| {
                let t = std::fs::read_to_string(dir.join(preos::PIN_FILE)).ok();
                unmount_queue(d, p);
                t
            });
            let _ = win::bcd_set_default(saved.as_deref().map_or("{current}", str::trim));
        }
        let _ = win::bcd_delete(&st.bcd);
    }
    if !st.wim_path.is_empty()
        && st.wim_part != guid::Guid([0; 16])
        && let Ok(Some((d, p, _))) = find_part(&st.wim_disk_guid, &st.wim_part)
    {
        let mp = programdata_dir().join("preos-wmount");
        let _ = std::fs::remove_dir_all(&mp);
        if std::fs::create_dir_all(&mp).is_ok() && win::mount_dir(d, p, &mp).is_ok() {
            let f = mp.join(st.wim_path.trim_start_matches('\\'));
            let _ = std::fs::remove_file(&f);
            let _ = std::fs::remove_dir(f.parent().unwrap_or(&mp));
            let _ = win::unmount_dir(d, p, &mp);
        }
        let _ = std::fs::remove_dir_all(&mp);
    }
    if st.queue_part != guid::Guid([0; 16])
        && let Ok((dir, d, p)) = mount_queue(st)
    {
        let _ = std::fs::remove_dir_all(&dir);
        unmount_queue(d, p);
    }
    Ok(())
}

/// `partmove preos (--status | --cancel | --rearm)`
fn cmd_preos(args: &[String]) -> Result<(), String> {
    let (_o, kv) = parse_opts(args)?;
    let has = |k: &str| kv.iter().any(|(f, _)| f == k);
    match (has("--status"), has("--cancel"), has("--rearm")) {
        // read-only, and the GUI waits on it: it must answer even while Windows is still busy
        // after a power loss (#60)
        (true, false, false) => partmove::deadline::within("preos --status", std::time::Duration::from_secs(300), preos_status),
        (false, true, false) => preos_cancel(),
        (false, false, true) => preos_rearm(),
        _ => Err("usage: partmove preos (--status | --cancel | --rearm)".into()),
    }
}

/// Append a timestamped line to the queue dir's run.log; best effort, synced so
/// it survives the same power loss the journal does.
fn preos_log(dir: &Path, msg: &str) {
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join(preos::LOG_FILE)) {
        let _ = writeln!(f, "{} {msg}", now_iso());
        let _ = f.sync_all();
    }
}

/// Only a missing entry means a fresh run. In particular, a sharing
/// violation or bad UTF-8 must never authorize a reset or cancellation.
fn read_preos_progress(dir: &Path) -> Result<Option<String>, String> {
    let path = dir.join(preos::JOURNAL_FILE);
    match std::fs::read_to_string(&path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound
            && std::fs::symlink_metadata(&path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) => Ok(None),
        Err(e) => Err(format!("cannot read {}: {e}. Restore access before retrying", path.display())),
    }
}

/// The plan and result are advisory. Read progress separately and fail closed.
fn read_queue_dir(dir: &Path) -> (Option<preos::Journal>, Option<preos::Outcome>) {
    let q = std::fs::read_to_string(dir.join(preos::QUEUE_FILE)).ok().and_then(|t| preos::Journal::from_signed(&t).ok());
    let r = std::fs::read_to_string(dir.join(preos::RESULT_FILE)).ok().and_then(|t| preos::Outcome::from_text(&t).ok());
    (q, r)
}

fn preos_status() -> Result<(), String> {
    use partmove::deadline::stage;
    stage("reading the PreOS state file");
    let Some(st) = load_state()? else {
        if json::enabled() {
            json::emit(&json::preos_status("idle", None, false, None, None));
        } else {
            println!("no PreOS queue");
        }
        return Ok(());
    };
    stage("bcdedit /enum {bootmgr}");
    let armed = win::bcd_bootsequence()?;
    // C: in flight: PreOS made its entry the boot default (#63)
    let pinned = !st.bcd.is_empty() && win::bcd_default().ok().flatten().is_some_and(|d| d.eq_ignore_ascii_case(&st.bcd));
    stage("finding and mounting the queue partition");
    let (dir, d, p) = mount_queue(&st)?;
    stage("reading the queue files");
    let (queue, result) = read_queue_dir(&dir);
    let log = std::fs::read_to_string(dir.join(preos::LOG_FILE)).ok();
    let progress = read_preos_progress(&dir);
    let shrink = preos_shrink_journal(&dir.join(preos::SHRINK_FILE));
    stage("unmounting the queue partition");
    unmount_queue(d, p);
    let progress = progress?;
    let journal = progress.is_some();
    let flying = preos::move_in_flight(progress.as_deref(), shrink.as_deref());
    stage("printing the status");
    // a result ends the story; a journal means a run started and never finished
    let status = match (&queue, journal, &result) {
        (_, _, Some(r)) if r.ok => "done",
        (_, _, Some(_)) => "failed",
        (Some(_), true, None) => "interrupted",
        (Some(_), false, None) => "queued",
        _ => "missing",
    };
    if json::enabled() {
        json::emit(&json::preos_status(status, queue.as_ref(), journal, result.as_ref(), armed.as_deref()));
        return Ok(());
    }
    match status {
        "done" => println!("PreOS run finished{}", result.map(|r| format!(" at {}", r.time)).unwrap_or_default()),
        "failed" => {
            println!("PreOS run failed: {}", result.map(|r| r.message).unwrap_or_default());
            if flying {
                println!("a move is half done (its partition stays hidden): fix the cause, then");
                println!("`partmove preos --rearm` and restart to finish it (--cancel is refused)");
            }
        }
        "interrupted" => {
            println!("the PreOS run was interrupted (power loss or reboot); the journal is intact");
            if armed.is_some() {
                println!("PreOS re-armed itself: the next restart resumes it");
            } else if pinned {
                println!("the boot default points at the PreOS image while C: moves: the next restart resumes it");
            } else {
                println!("run `partmove preos --rearm` and restart again to resume it");
            }
        }
        "queued" => {
            let what = match queue.as_ref().map(|q| q.steps.as_slice()) {
                Some([alloc::Step::Move { .. }]) | None => "a move",
                Some(_) => "an operation",
            };
            if armed.is_some() {
                println!("{what} is queued for PreOS and the next restart is armed");
                println!("restart Windows to run it (restart, not shut down: with fast startup on, a shut down hibernates");
                println!("Windows and PreOS then writes nothing), or `partmove preos --cancel` to undo the reservation");
            } else {
                // the armed boot was spent without a run: most likely a shut down
                // with fast startup, which PreOS refuses without writing (#99)
                println!("{what} is queued for PreOS, but the boot reserved for it has been used without running it");
                println!("(after a shut down with fast startup, PreOS writes nothing under the hibernated Windows):");
                println!("`partmove preos --rearm`, then restart (not shut down) — or `partmove preos --cancel`");
            }
        }
        _ => println!("the reservation's queue file is gone or unreadable; `partmove preos --cancel` cleans up"),
    }
    if let Some(log) = log.filter(|l| !l.trim().is_empty()) {
        println!("PreOS run log:");
        for line in log.lines() {
            println!("  {line}");
        }
    }
    Ok(())
}

fn preos_cancel() -> Result<(), String> {
    let Some(st) = load_state()? else {
        return Err("no PreOS queue to cancel".into());
    };
    let (dir, d, p) = mount_queue(&st)?;
    let journal = read_preos_progress(&dir);
    let shrink = preos_shrink_journal(&dir.join(preos::SHRINK_FILE));
    unmount_queue(d, p);
    if let Some(why) = preos::cancel_refusal(journal?.as_deref(), shrink.as_deref()) {
        return Err(why.into());
    }
    preos_cleanup(&st)?;
    let _ = std::fs::remove_file(preos_state_path());
    if json::enabled() {
        json::emit(&json::event("cancelled"));
    } else {
        println!("PreOS queue cancelled");
    }
    Ok(())
}

/// `preos --rearm`: an interrupted PreOS run consumed its one-shot boot; arm the
/// same staged image again so the next restart resumes the journal.
fn preos_rearm() -> Result<(), String> {
    let mut st = load_state()?.ok_or("no PreOS queue to rearm")?;
    // #99: hibernation and the encrypted volumes are checked as when reserving,
    // and windows.txt is written afresh — PreOS goes by this Windows' state now,
    // not the reservation's (hibernation turned on since an encrypted C: was
    // reserved refuses here; a volume unlocked since passes)
    preos_gate(&preos_hiber_checks())?;
    let wref = preos_windows_ref()?;
    let (dir, d, p) = mount_queue(&st)?;
    if let Err(e) = write_journal(&dir.join(preos::WINDOWS_FILE), &wref) {
        unmount_queue(d, p);
        return Err(e);
    }
    let (queue, result) = read_queue_dir(&dir);
    let journal = read_preos_progress(&dir).inspect_err(|_| unmount_queue(d, p))?;
    let shrink = preos_shrink_journal(&dir.join(preos::SHRINK_FILE));
    // a failed run with nothing in flight (a step refused: #86's file moves,
    // or a shrink's plan check) re-arms only while the queue still validates
    // against the live disk. Include steps already finished on recovery
    // media before another interruption (spec/PreOS.tla ReadFailure).
    let queue_valid = queue.as_ref().and_then(|q| q.resume_from(journal.as_deref()).ok()).is_some_and(|q| {
        all_layouts()
            .ok()
            .and_then(|ls| ls.into_iter().find(|(_, l)| l.disk_guid == q.disk_guid).map(|(_, l)| l))
            .is_some_and(|l| q.validate(&l).is_ok())
    });
    // a failed run that left a move in flight is re-armed too (--cancel refuses
    // it): its result.txt goes, so the next run's result is the one reported
    let drop_result = match preos::rearm_plan(result.as_ref(), journal.as_deref(), shrink.as_deref(), queue_valid) {
        Ok(true) if queue.is_some() => std::fs::remove_file(dir.join(preos::RESULT_FILE))
            .map(|()| true)
            .map_err(|e| format!("{}: {e}", preos::RESULT_FILE)),
        r => r,
    };
    if drop_result.is_ok() {
        // a person re-arming starts a fresh count of PreOS's own re-arms
        let _ = std::fs::remove_file(dir.join(preos::BOOTS_FILE));
        // default.txt names the default the pin replaced; when that is the
        // default now, no pin is in effect (cut off before it took) and the
        // file is stale. PreOS reads the file as "pinned here" and does not
        // enforce its hibernation check then (#99), so it goes — a C: step
        // pins afresh
        let pin = dir.join(preos::PIN_FILE);
        if let Ok(saved) = std::fs::read_to_string(&pin)
            && let Ok(Some(d)) = win::bcd_default()
            && d.eq_ignore_ascii_case(saved.trim())
        {
            let _ = std::fs::remove_file(&pin);
        }
    }
    unmount_queue(d, p);
    drop_result?;
    let q = queue.ok_or("the queue file is gone or corrupt; --cancel and run `move --preos` again")?;
    let (wd, _wp, woff) = find_part(&st.wim_disk_guid, &st.wim_part)?.ok_or("the staged image's partition is gone")?;
    let loc = win::volume_device(wd, woff)?.ok_or("the staged image's volume has no device path")?;
    // the consumed boot's entry lingers in the store; replace, don't accumulate
    if !st.bcd.is_empty() {
        let _ = win::bcd_delete(&st.bcd);
    }
    st.bcd = preos_arm(&loc, &st.wim_path)?;
    save_state(&st)?;
    win::bcd_arm(&st.bcd)?;
    let msg = format!("armed again: the next restart resumes the PreOS run at step {}/{}", q.done, q.steps.len());
    if json::enabled() {
        let mut o = json::event("armed");
        o.str("message", &msg);
        json::emit(&o);
    } else {
        println!("{msg}");
    }
    Ok(())
}

/// `preos-run`, inside the staged WinPE only: find the one queue, replay it
/// through the shared engine next to its journal, record result.txt, reboot.
/// Nothing is ever asked here — consent happened at the host's --apply gate.
fn cmd_preos_run() -> Result<(), String> {
    if !win::is_winpe() {
        return Err("preos-run only runs inside the staged WinPE image".into());
    }
    let r = preos_run_inner();
    match &r {
        Ok(()) => println!("preos-run: done"),
        Err(e) => println!("preos-run: {e}"),
    }
    // every exit path reboots: a dead end must return to normal Windows
    if let Err(e) = win::wpeutil_reboot() {
        println!("preos-run: wpeutil reboot failed: {e}");
    }
    r
}

fn preos_run_inner() -> Result<(), String> {
    // WinPE letters only volumes it automounts — the ESP/recovery partition that
    // may hold the queue is letterless; lend it a free letter for the scan
    let mut free = win::free_letters();
    let mut roots: Vec<(win::Volume, String)> = Vec::new();
    for v in win::volumes()? {
        let root = match win::volume_letters(&v.dev).first().cloned() {
            Some(l) => format!("{l}\\"),
            None => match free.pop() {
                Some(l) if win::assign_letter(&v.dev, l).is_ok() => format!("{l}:\\"),
                _ => continue,
            },
        };
        roots.push((v, root));
    }
    // exactly one volume may hold \disk-manage\preos\queue.txt (design rule)
    let queues: Vec<usize> = (0..roots.len())
        .filter(|&i| PathBuf::from(&roots[i].1).join(preos::DIR).join(preos::QUEUE_FILE).exists())
        .collect();
    match queues.len() {
        0 => {
            // a pin that outlived its run (cut off between the result and the unpin)
            // must not send every later boot back here
            for (_, root) in &roots {
                let d = PathBuf::from(root).join(preos::DIR);
                if d.join(preos::PIN_FILE).exists() {
                    preos_unpin(&d);
                }
            }
            println!("preos-run: no queue found; rebooting");
            return Ok(());
        }
        1 => {}
        n => return Err(format!("{n} volumes hold a queue; refusing to pick one")),
    }
    let (vol, dir) = (&roots[queues[0]].0, PathBuf::from(&roots[queues[0]].1).join(preos::DIR));
    let result_at = dir.join(preos::RESULT_FILE);
    // #99: before this boot writes anything, refuse while a Windows is
    // hibernated — on resume it trusts the partition table and file-system
    // caches in its memory over the disk. The refusal writes nothing at all,
    // not even result.txt: the queue volume (often the ESP) is one that
    // Windows had mounted, and its stale FAT/MFT could cross-link a file made
    // here. Nothing is armed either, so the next boot resumes that Windows
    // with its disks as it left them; `preos --status` then shows the queue
    // reserved but not armed, and `--rearm` + a restart runs it. The one
    // exception is the reserving Windows' own volume while C: moves: the boot
    // default is pinned here (#63), so a refusal would come back on every boot,
    // and the boot that pinned passed this check — no Windows starts from a
    // half-moved C: since. Another Windows can hibernate after the pin, so
    // what concerns any other volume refuses even then
    let pinned = preos_pin_holds(&dir);
    let (hiber_refusal, hiber_seen) = preos_hibernation(&roots, &dir, pinned);
    if let Some(msg) = &hiber_refusal {
        return Err(format!("{msg} [{hiber_seen}]"));
    }
    let armed = preos_self_arm(&dir);
    preos_log(&dir, &format!("hibernation check{}: {hiber_seen}", if pinned { " (C: moves: its own volume is not checked)" } else { "" }));
    // the run ended (either way) — no more boots into PreOS: disarm and give the
    // boot default back before the result, so a result is never followed by a
    // stray re-run
    let end = || {
        if armed && let Err(e) = win::bcd_disarm() {
            preos_log(&dir, &format!("could not disarm the next boot: {e}"));
        }
        preos_unpin(&dir);
        let _ = std::fs::remove_file(dir.join(preos::BOOTS_FILE));
    };
    // a C: move pins the boot default to this entry while it is in flight (#63) —
    // past the boot limit too: a Windows on a half-moved C: cannot start anyway.
    // Only the staged image pins (the media has no entry of its own)
    let system = std::fs::read_to_string(dir.join(preos::SYSTEM_FILE)).ok().and_then(|t| guid::Guid::parse(t.trim()));
    let pin = system.map(|s| (s, win::bcd_self_entry(preos::BCD_DESC).ok()));
    // a rejected queue still leaves result.txt so `preos --status` reports it
    let fail = |msg: String| -> Result<(), String> {
        end();
        let r = preos::Outcome {
            id: guid::Guid([0; 16]),
            ok: false,
            time: now_iso(),
            steps_done: 0,
            steps_total: 0,
            message: msg.clone(),
        };
        let _ = write_journal(&result_at, &r.to_text());
        Err(msg)
    };
    let qt = match std::fs::read_to_string(dir.join(preos::QUEUE_FILE)) {
        Ok(t) => t,
        Err(e) => return fail(format!("cannot read the queue: {e}")),
    };
    let q = match preos::Journal::from_signed(&qt) {
        Ok(q) => q,
        Err(e) => return fail(format!("queue rejected: {e}")),
    };
    let r = preos_run_validated(&q, vol, &dir, pin);
    let (ok, msg) = match &r {
        Ok(()) => (true, String::new()),
        Err(e) => (false, e.clone()),
    };
    // steps_done comes from the journal that remains, not from the error
    let done = std::fs::read_to_string(dir.join(preos::JOURNAL_FILE))
        .ok()
        .and_then(|t| preos::Journal::from_signed(&t).ok())
        .map(|j| j.done)
        .unwrap_or(q.done);
    preos_log(&dir, &if ok { "result: ok".to_string() } else { format!("result: failed: {msg}") });
    let outcome = preos::Outcome { id: q.id, ok, time: now_iso(), steps_done: done, steps_total: q.steps.len(), message: msg };
    end();
    write_journal(&result_at, &outcome.to_text())?;
    if ok {
        // the run is over: the queue must never replay on a stray later boot
        let unqueued = std::fs::remove_file(dir.join(preos::QUEUE_FILE)).is_ok();
        if unqueued {
            preos_unstage(&dir);
        }
    }
    r
}

/// #99: what PreOS can see about hibernation, read-only — the reserving
/// Windows' system volume (windows.txt, matched by GUID to a mounted volume,
/// else why it is not mounted) and every other mounted volume's hiberfil.sys.
/// Returns the refusal, if any, and a one-line account for the log.
fn preos_hibernation(roots: &[(win::Volume, String)], dir: &Path, pinned: bool) ->(Option<String>, String) {
    let mut seen = Vec::new();
    let mut hiber = |root: &str| match win::hiberfil_header(root.trim_end_matches('\\')) {
        Ok(None) => preos::Hiber::Absent,
        Ok(Some(sig)) => {
            // the raw signature, so the log shows what a real Windows leaves there
            let shown: String = sig.iter().map(|&b| if b.is_ascii_graphic() { b as char } else { '.' }).collect();
            seen.push(format!("{root}hiberfil.sys={shown}"));
            if preos::hiber_image(&sig) { preos::Hiber::Image } else { preos::Hiber::Clear }
        }
        Err(e) => {
            seen.push(format!("{root}hiberfil.sys unreadable ({e})"));
            preos::Hiber::Unreadable(e)
        }
    };
    let wref = std::fs::read_to_string(dir.join(preos::WINDOWS_FILE)).ok().and_then(|t| preos::WindowsRef::parse(&t));
    // (disk number, partition number, byte offset) of the system partition
    let at = wref.as_ref().and_then(|w| find_part(&w.disk, &w.part).ok().flatten());
    let mut system = None;
    let mut others = Vec::new();
    for (v, root) in roots {
        let h = hiber(root);
        if at.is_some_and(|(d, _, off)| v.extents.iter().any(|&(vd, vo, _)| vd == d && vo == off)) {
            system = Some(preos::SystemVol::Mounted { root: root.clone(), hiber: h });
        } else {
            others.push((root.clone(), h));
        }
    }
    let system = system.unwrap_or_else(|| match (&wref, at) {
        (None, _) => preos::SystemVol::Unknown,
        (Some(_), None) => preos::SystemVol::Missing,
        (Some(w), Some((d, _, off))) => {
            let (pg, hiberfil) = (w.part, w.hiberfil);
            // attached but not mounted here: encrypted (the image has no
            // BitLocker driver), mid-move, or neither — fail closed on a read error
            let Ok(disk) = Disk::open(d, false) else { return preos::SystemVol::Unmounted };
            if disk.layout().ok().and_then(|l| l.find_id(&pg).map(|p| p.ptype)) == Some(guid::MOVING) {
                return preos::SystemVol::Moving;
            }
            let mut b = [0u8; 512];
            match Dev::read_at(&disk, off, &mut b) {
                Ok(()) if bitlocker::is_encrypted(&b) => preos::SystemVol::Encrypted { hiberfil },
                _ => preos::SystemVol::Unmounted,
            }
        }
    });
    // the BitLocker side: this image mounts no encrypted volume, so each one must
    // be the system partition (its rule above) or one the host checked while
    // reserving. A disk that is there but cannot be listed fails closed: a
    // hibernated Windows on it would go unseen
    let (mut found, mut uninventoried) = (Vec::new(), Vec::new());
    let disks = win::disk_numbers().unwrap_or_else(|e| {
        uninventoried.push(format!("the disk list (cannot list the disks: {e})"));
        Vec::new()
    });
    for n in disks {
        let d = match Disk::open_if_exists(n) {
            Ok(Some(d)) => d,
            Ok(None) => continue,
            // an empty card-reader slot fails already at open (the geometry ioctl)
            Err(e) if win::no_media(&e) => continue,
            Err(e) => {
                uninventoried.push(format!("disk {n} (cannot open it: {e})"));
                continue;
            }
        };
        let l = match d.full_layout() {
            Ok(l) => l,
            Err(e) if win::no_media(&e) => continue,
            Err(e) => {
                uninventoried.push(format!("disk {n} (cannot read its partitions: {e})"));
                continue;
            }
        };
        for p in &l.parts {
            let mut b = [0u8; 512];
            found.push(preos::Found {
                name: format!("disk {n} #{}", p.number),
                ids: (l.style as i32 == PARTITION_STYLE_GPT).then_some((l.disk_guid, p.id)),
                encrypted: Dev::read_at(&d, p.start, &mut b).map_or(true, |_| bitlocker::is_encrypted(&b)),
            });
        }
    }
    let unchecked = preos::unchecked_encrypted(wref.as_ref(), &found);
    let encrypted = found.iter().filter(|f| f.encrypted).count();
    if encrypted > 0 {
        seen.push(format!("{encrypted} encrypted partition(s), unchecked: {}", if unchecked.is_empty() { "none".into() } else { unchecked.join(", ") }));
    }
    if !uninventoried.is_empty() {
        seen.push(format!("uninventoried: {}", uninventoried.join(", ")));
    }
    let account = format!("system {system:?}{}{}", if seen.is_empty() { "" } else { "; " }, seen.join(", "));
    (preos::hibernation_refusal(&system, &others, &unchecked, &uninventoried, pinned), account)
}

/// The run is ok and unqueued, so nothing can boot or re-arm the staged image any more:
/// delete it (#75; it is in RAM by now, and may sit on the user's data partition).
/// Only a path preos::IMAGE_PATHS allows, on the partition image.txt names
/// (spec/PreOS.tla Unstage). A failure is logged, never the run's result. The volumes
/// are enumerated afresh: the image may sit on a partition this run just moved.
fn preos_unstage(dir: &Path) {
    let Ok(t) = std::fs::read_to_string(dir.join(preos::IMAGE_FILE)) else { return };
    let Some((disk_guid, part, path)) = preos::parse_image_ref(&t) else {
        return preos_log(dir, &format!("image.txt not understood, image left in place: {}", t.trim()));
    };
    let root = find_part(&disk_guid, &part).ok().flatten().and_then(|(d, _, off)| {
        let v = win::volumes().ok()?.into_iter().find(|v| v.extents.iter().any(|&(vd, vo, _)| vd == d && vo == off))?;
        match win::volume_letters(&v.dev).first() {
            Some(l) => Some(format!("{l}\\")),
            None => {
                let l = win::free_letters().pop()?;
                win::assign_letter(&v.dev, l).ok()?;
                Some(format!("{l}:\\"))
            }
        }
    });
    let Some(root) = root else {
        return preos_log(dir, &format!("the image's partition has no volume here; {path} left in place"));
    };
    let f = PathBuf::from(&root).join(path.trim_start_matches('\\'));
    match std::fs::remove_file(&f) {
        Ok(()) => {
            let _ = std::fs::remove_dir(f.parent().unwrap_or(&f));
            let _ = std::fs::remove_file(dir.join(preos::IMAGE_FILE));
            preos_log(dir, &format!("image {} deleted", f.display()));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let _ = std::fs::remove_file(dir.join(preos::IMAGE_FILE));
        }
        Err(e) => preos_log(dir, &format!("could not delete the image {}: {e}", f.display())),
    }
}

/// Count this PreOS boot in boots.txt (durably, before anything else) and, up to
/// preos::MAX_BOOTS, arm the next restart back into this same image: a power
/// loss mid-run then resumes by itself instead of leaving it to the user —
/// which for a C: move would mean the WinPE media, as Windows cannot boot from
/// it half moved (spec/PreOS.tla SelfArm). Returns whether it armed.
fn preos_self_arm(dir: &Path) -> bool {
    let saved = std::fs::read_to_string(dir.join(preos::BOOTS_FILE)).ok();
    let (n, arm) = preos::next_boot(saved.as_deref());
    let max = preos::MAX_BOOTS;
    if let Err(e) = write_journal(&dir.join(preos::BOOTS_FILE), &n.to_string()) {
        preos_log(dir, &format!("boot {n}/{max}: cannot record the boot count ({e}); not re-arming"));
        return false;
    }
    if !arm {
        preos_log(
            dir,
            &format!("boot {n}/{max}: not re-arming (limit); if this run is cut off too, `partmove preos --rearm` from Windows (a C: move in flight keeps booting here: the boot default stays pinned)"),
        );
        return false;
    }
    match win::bcd_arm_self(preos::BCD_DESC) {
        Ok(id) => {
            preos_log(dir, &format!("boot {n}/{max}: armed {id} so a power loss resumes here"));
            true
        }
        Err(e) => {
            preos_log(dir, &format!("boot {n}/{max}: not re-armed: {e}"));
            false
        }
    }
}

/// Before the step that moves C:, make the staged entry {bootmgr}'s default (the old
/// default saved first, durably): a power loss while WinPE itself boots — after the
/// one-shot is consumed, before preos-run re-arms — then still comes back here instead
/// of to a Windows that cannot start from a half-moved C: (spec/PreOS.tla PinBoot,
/// #63). A resumed step finds the pin in place. Best effort: without it the run goes
/// on as before.
fn preos_pin(dir: &Path, entry: &str) {
    if dir.join(preos::PIN_FILE).exists() {
        return;
    }
    let old = match win::bcd_default() {
        Ok(Some(old)) => old,
        Ok(None) => return preos_log(dir, "boot default: none set; not pinning"),
        Err(e) => return preos_log(dir, &format!("boot default unreadable ({e}); not pinning")),
    };
    if old.eq_ignore_ascii_case(entry) {
        return;
    }
    if let Err(e) = write_journal(&dir.join(preos::PIN_FILE), &old) {
        return preos_log(dir, &format!("cannot save the boot default ({e}); not pinning"));
    }
    match win::bcd_pin(entry) {
        Ok(()) => preos_log(dir, &format!("boot default {old} -> {entry} while C: moves")),
        Err(e) => {
            let _ = std::fs::remove_file(dir.join(preos::PIN_FILE));
            preos_log(dir, &format!("could not pin the boot default: {e}"));
        }
    }
}

/// Whether the pin is in effect, not just recorded: {bootmgr}'s default is the entry
/// this boot came from. default.txt alone proves nothing — an unpin cut off after the
/// default was restored leaves it, and so does a rearm that could not read the default.
/// Anything unknown is "not pinned" (#99: the pin is what waives the hibernation check).
fn preos_pin_holds(dir: &Path) -> bool {
    dir.join(preos::PIN_FILE).exists()
        && matches!(
            (win::bcd_self_entry(preos::BCD_DESC), win::bcd_default()),
            (Ok(e), Ok(Some(d))) if d.eq_ignore_ascii_case(&e)
        )
}

/// Put the boot default `preos_pin` saved back (spec/PreOS.tla Unpin). The file goes
/// only once that worked, so a later PreOS boot or the host can try again.
fn preos_unpin(dir: &Path) {
    let Ok(old) = std::fs::read_to_string(dir.join(preos::PIN_FILE)) else { return };
    let old = old.trim();
    match win::bcd_unpin(old, preos::BCD_DESC) {
        Ok(()) => {
            let _ = std::fs::remove_file(dir.join(preos::PIN_FILE));
            preos_log(dir, &format!("boot default back to {old}"));
        }
        Err(e) => preos_log(dir, &format!("could not restore the boot default {old}: {e}")),
    }
}

/// shrink.txt as `move_in_flight` takes it: present but unreadable (or not
/// UTF-8) is still a shrink in flight — only a missing file is none, so
/// --cancel can never clean up the journal a MOVING partition needs.
fn preos_shrink_journal(path: &Path) -> Option<String> {
    match std::fs::read(path) {
        Ok(b) => Some(String::from_utf8_lossy(&b).into_owned()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => Some(format!("unreadable: {e}")),
    }
}

/// The resize ops available inside the staged WinRE-derived image: no
/// PowerShell, and diskpart's NTFS shrink was seen to fail there with no
/// diagnosable output — so PreOS never resizes through diskpart (#86). The
/// donor shrink ran online on the host while the queue was reserved (the
/// queue records it done; a pending one is refused by `Journal::validate`
/// before this can run). What is left for the image is the extend: one
/// `IOCTL_DISK_SET_DRIVE_LAYOUT_EX` for the GPT entry's length while the
/// volume is down, then `FSCTL_EXTEND_VOLUME` once it resurfaces — the flow
/// restore --part proved on VHDX.
/// WinRE steps never reach this (a queue carrying one is refused at parse).
/// A partition's volume root in the image, resolved by disk + offset (WinPE's
/// volume GUIDs are not the host's).
fn preos_root(d: &Disk, part: &guid::Guid) -> Result<String, String> {
    let l = Dev::layout(d)?;
    let p = l.find_id(part).ok_or(format!("partition {part} is gone"))?;
    let vols = win::volumes()?;
    let v = win::find_volume(&vols, d.number, p.start).ok_or(format!("partition #{} has no volume in PreOS", p.number))?;
    Ok(v.dev.trim_end_matches('\\').to_string())
}

struct PreosOps<'a> {
    d: &'a Disk,
    /// the queue directory: an `NtfsShrink` step keeps its journal there
    dir: &'a Path,
}

impl alloc::Ops for PreosOps<'_> {
    fn resize(&mut self, part: &guid::Guid, new_len: u64) -> Result<(), String> {
        let l = Dev::layout(self.d)?;
        let p = l.find_id(part).ok_or("resize: partition gone")?;
        if p.length > new_len {
            // a shrink is a host-side step, done before the queue exists —
            // this is a stale or crafted queue; fail closed, touch nothing
            return Err("a shrink is a host-side step: the queue should have recorded it done".into());
        }
        if p.length < new_len {
            // the grown range must still be free (#99): a partition made there
            // after the queue was written would be overwritten by the grown fs
            if let Some(e) = preos::extend_refusal(&l, part, new_len) {
                return Err(e);
            }
            // grow the GPT entry in one layout write while the volume is down —
            // delete_partition documents the same lock/dismount-first rule. The
            // lock rides on a second handle so releasing it lets the volume
            // resurface for the filesystem extend below.
            let dl = Disk::open(self.d.number, false)?;
            dl.lock_volume(p.start, p.length)?;
            let w = self.d.set_part_length(part, new_len);
            drop(dl);
            w?;
        }
        // p.length == new_len here — whether we just wrote it or a crash
        // already had. resize_step calls us only when the fs is still short:
        // mount-wait + FSCTL_EXTEND_VOLUME finish the step (and make it
        // idempotent: a rerun after a crash between the halves redoes just
        // this extend).
        extend_fs_volume(self.d.number, p.start, new_len, self.d.sector_size as u64)
    }
    fn winre(&mut self, _: bool, _: u32) -> Result<(), String> {
        Err("reagentc is not available in PreOS".into())
    }
    /// splitmerge's Move step in the image (#86): scan again first — a hard
    /// link, EFS file or odd reparse point that appeared after the
    /// reservation refuses before a single file moves — and check the room.
    fn files(&mut self, from: &guid::Guid, src: &str, to: &guid::Guid, dst: &str) -> Result<(), String> {
        let (sr, dr) = (preos_root(self.d, from)?, preos_root(self.d, to)?);
        let s = fmove::join(&sr, src);
        let d = fmove::join(&dr, dst);
        let (skip, remove_root) = if src.is_empty() { (splitmerge::ROOT_SKIP, false) } else { (&[][..], true) };
        let mut fs = winfs::WinFs::new()?;
        if !fmove::Fs::exists(&fs, &s)? {
            // a split folder an earlier boot finished moving
            return if remove_root && fmove::Fs::exists(&fs, &d)? { Ok(()) } else { Err(format!("{s} is gone")) };
        }
        let (entries, problems) = winfs::scan(&s, skip)?;
        if let Some(p) = problems.first() {
            return Err(format!("{} files cannot be moved, nothing was moved (the first: {} — {})", problems.len(), p.path, p.why));
        }
        let total = fmove::tally(&entries);
        let (free, cluster) = winfs::space(&dr)?;
        // a resumed run may find part of the tree already at the destination:
        // published files cost nothing more and a `.dm-partial`'s bytes come
        // back before its file's fresh copy — neither counts against free
        let dst: std::collections::HashMap<String, u64> = if fmove::Fs::exists(&fs, &d)? {
            winfs::scan(&d, skip)?
                .0
                .into_iter()
                .filter(|e| e.kind != fmove::Kind::Dir)
                .map(|e| (e.rel, e.size))
                .collect()
        } else {
            std::collections::HashMap::new()
        };
        let (need, freed) = fmove::remaining_need(&entries, &dst, cluster + 1024);
        if need > free.saturating_add(freed) {
            return Err(format!("the files need about {} but the destination has {} free; nothing was moved", mib(need), mib(free)));
        }
        preos_log(self.dir, &format!("moving {} files ({}) from {s} to {d}", total.files, mib(total.bytes)));
        let dir = self.dir;
        let mut last = 0u64;
        fmove::move_tree(&mut fs, &s, &d, skip, remove_root, &mut |t| {
            if t.files >= last + 1000 || t.files == total.files {
                last = t.files;
                preos_log(dir, &format!("moved {}/{} files ({})", t.files, total.files, mib(t.bytes)));
            }
        })?;
        Ok(())
    }
    /// #86: every queued file move is scanned before the first one runs — a
    /// later folder's refusal (an immovable file, no room) must not strand
    /// folders already moved. The per-step scan in `files` stays for resume.
    fn files_preflight(&mut self, pending: &[&alloc::Step]) -> Result<(), String> {
        let fs = winfs::WinFs::new()?;
        // room needed per destination root (all folders usually share one)
        let mut need: Vec<(String, u64)> = Vec::new();
        for step in pending {
            let alloc::Step::Files { from, src, to, .. } = *step else { continue };
            let (sr, dr) = (preos_root(self.d, from)?, preos_root(self.d, to)?);
            let s = fmove::join(&sr, src);
            if !fmove::Fs::exists(&fs, &s)? {
                continue; // a folder an earlier boot already moved
            }
            let skip = if src.is_empty() { splitmerge::ROOT_SKIP } else { &[][..] };
            let (entries, problems) = winfs::scan(&s, skip)?;
            if let Some(p) = problems.first() {
                return Err(format!("{} files cannot be moved, nothing was moved (the first: {} — {})", problems.len(), p.path, p.why));
            }
            let t = fmove::tally(&entries);
            let (_, cluster) = winfs::space(&dr)?;
            match need.iter_mut().find(|(r, _)| r == &dr) {
                Some((_, n)) => *n += t.bytes + t.files * (cluster + 1024),
                None => need.push((dr, t.bytes + t.files * (cluster + 1024))),
            }
        }
        for (dr, n) in &need {
            let (free, _) = winfs::space(dr)?;
            if *n > free {
                return Err(format!("the files need about {} but the destination has {} free; nothing was moved", mib(*n), mib(free)));
            }
        }
        Ok(())
    }
    /// delete_step calls this with the partition where the queue says: it
    /// must hold nothing but splitmerge::ROOT_SKIP.
    fn delete(&mut self, part: &guid::Guid) -> Result<(), String> {
        let root = preos_root(self.d, part)?;
        let fs = winfs::WinFs::new()?;
        let left = fmove::Fs::walk(&fs, &root, splitmerge::ROOT_SKIP)?;
        if let Some(e) = left.first() {
            return Err(format!("refusing to delete: {} is still on it ({} entries left)", fmove::join(&root, &e.rel), left.len()));
        }
        let l = Dev::layout(self.d)?;
        let p = l.find_id(part).ok_or("delete: partition gone")?.clone();
        self.d.lock_volume(p.start, p.length)?;
        self.d.delete_partition(&p.id)?;
        preos_log(self.dir, &format!("deleted partition #{}", p.number));
        Ok(())
    }
    /// The offline shrink of a volume nothing in PreOS has open (C: included).
    /// shrink.txt is its journal: present, the run resumes it; absent, a
    /// partition at `new_len` already finished (the journal goes only after the
    /// GPT write), at `from_len` is planned now — from the locked volume, so a
    /// refusal (no room, $MFT in the way, a VSS store) writes nothing.
    fn ntfs_shrink(&mut self, part: &guid::Guid, from_len: u64, new_len: u64) -> Result<(), String> {
        let mut store = FileShrinkStore::new(&self.dir.join(preos::SHRINK_FILE));
        let dev = ShrinkDev(self.d);
        let dir = self.dir;
        let mut progress = |done: usize, total: usize| {
            if done == total || done.is_multiple_of(64) {
                preos_log(dir, &format!("shrink extent {done}/{total}"));
            }
        };
        if let Ok(text) = std::fs::read_to_string(&store.state) {
            let st = shrinkrun::State::from_text(&text)?;
            if st.part_id != *part || st.old_length != from_len || st.new_length != new_len {
                return Err("shrink.txt belongs to another shrink than the queued step; refusing".into());
            }
            let plan_text = std::fs::read_to_string(&store.plan).map_err(|e| format!("{}: {e}", store.plan.display()))?;
            let job = shrinkrun::Job::from_text(&plan_text)?;
            let landed = st.phase == shrinkrun::Phase::Finish
                && Dev::layout(self.d)?.find_id(part).is_some_and(|p| p.length == new_len && p.ptype == st.orig_type);
            if !landed {
                Dev::lock_volume(self.d, st.start, st.old_length)?;
            }
            preos_log(dir, &format!("shrink resumes: phase {}, {}/{} extents, finish step {}", st.phase.as_str(), st.done, job.steps.len(), st.fin));
            let (job, plan_text, st) =
                if st.phase == shrinkrun::Phase::Hide { shrinkrun::rehide(&dev, &mut store, st, &plan_text)? } else { (job, plan_text, st) };
            return shrinkrun::run(&dev, &mut store, &job, &plan_text, st, None, &mut progress);
        }
        let l = Dev::layout(self.d)?;
        let p = l.find_id(part).ok_or("ntfs shrink: partition gone")?.clone();
        if p.length == new_len {
            return Ok(());
        }
        if p.length != from_len {
            return Err(format!("the partition is {} bytes, neither the queued {from_len} nor {new_len}; refusing", p.length));
        }
        // the reserve (Windows' reserved storage) is only known to the
        // mounted NTFS: read it before the lock, and refuse when it cannot be
        let vols = win::volumes()?;
        let vol = win::find_volume(&vols, self.d.number, p.start).map(|v| v.dev.clone());
        let (_, keep) = shrink_keep(vol.as_deref()).map_err(|e| format!("ntfs shrink: {e}"))?;
        Dev::lock_volume(self.d, p.start, p.length)?;
        let (sp, job) = shrink_walk_plan(self.d, p.start, p.length, new_len, keep)?;
        preos_log(dir, &format!("shrink planned: {} extents to move below the new end, {} MiB kept free", sp.steps.len() + sp.mirr_move.is_some() as usize + sp.mft_move.is_some() as usize, (keep * job.cluster) >> 20));
        let st = shrinkrun::begin(&mut store, &l, part, &job)?;
        shrinkrun::run(&dev, &mut store, &job, &job.to_text(), st, None, &mut progress)
    }
}

/// Everything after the queue parsed: match the disk by GUID, re-verify the
/// journal partition's disjointness, resume or start the moves. `pin`: the C:
/// partition the queue moves and this boot's staged entry, for preos_pin.
fn preos_run_validated(q: &preos::Journal, vol: &win::Volume, dir: &Path, pin: Option<(guid::Guid, Option<String>)>) -> Result<(), String> {
    let disks = all_layouts()?;
    let (dnum, l) = disks
        .iter()
        .find(|(_, l)| l.disk_guid == q.disk_guid)
        .map(|(n, l)| (*n, l))
        .ok_or("the disk the queue belongs to is not attached")?;
    // an existing journal.txt continues an interrupted run — signed, same queue
    // id, and still consistent with the disk. Resume before validating: the
    // recorded `done` explains what the layout already shows — a completed or
    // in-flight delete drops its partition, which the fresh queue's own
    // validate (done == 0) would refuse.
    let saved = read_preos_progress(dir)?;
    let j = q.resume_from(saved.as_deref())?;
    j.validate(l)?;
    // the queue/journal live on this volume's extent of the op disk — it must
    // still be outside every range the pending moves write (re-verified here,
    // as the design requires, not just at queue time)
    let (_, off, len) = *vol
        .extents
        .iter()
        .find(|(d, _, _)| *d == dnum)
        .ok_or("the queue's volume has no extent on the queued disk")?;
    if preos::overlaps(&j.written_ranges(l), off, len) {
        return Err("the queue's own partition now overlaps a write range; refusing".into());
    }
    preos_log(
        dir,
        &format!(
            "start at step {}/{}: {}",
            j.done,
            j.steps.len(),
            match &j.inner {
                Some(i) => format!(
                    "move in flight, phase={:?} chunk={} done={}/{} extents={}",
                    i.phase,
                    i.chunk,
                    i.done,
                    i.copy_total(),
                    i.extents.as_ref().map_or(0, |e| e.len())
                ),
                None => "no move in flight".into(),
            }
        ),
    );
    let d = Disk::open(dnum, true)?;
    let n = j.steps.len();
    let mut on_step = |i: u32, s: &alloc::Step, done: bool| {
        let line = format!("step {i}/{n}: {} {}", step_desc(s, true), if done { "done" } else { "running" });
        println!("{line}");
        preos_log(dir, &line);
        // spec/PreOS.tla PinBoot / Unpin: the boot default is ours while C: is in flight
        if let Some((sys, entry)) = &pin
            && s.part_guid() == sys
        {
            if !done {
                if let Some(entry) = entry {
                    preos_pin(dir, entry);
                }
            } else {
                preos_unpin(dir);
            }
        }
    };
    let mut last = u64::MAX;
    let mut on_progress = |_i: u64, done: u64, total: u64| {
        let pct = done * 100 / total;
        if pct != last {
            last = pct;
            println!("copy {pct}%");
            // coarse: each line is a synced write next to the journal
            if pct.is_multiple_of(5) {
                preos_log(dir, &format!("copy {pct}% ({done}/{total})"));
            }
        }
    };
    let mut ops = PreosOps { d: &d, dir };
    preos::run(&d, &mut FilePreosJournal(&dir.join(preos::JOURNAL_FILE)), &mut ops, &j, alloc::Crash { step: None, chunks: None }, &mut on_step, &mut on_progress)
}

// ---- WinPE boot media (issue #14): partmove media ----

const MEDIA_USAGE: &str =
    "usage: partmove media (--to <letter>: | --dir <folder> [--iso <file>] | --iso <file>) [--overwrite]";

/// What differs per destination kind: the facts the check ran on, where the
/// tree's root is, and which disk the confirm gate shows.
enum MediaDest {
    /// --to <letter>: an existing FAT32 volume (a USB stick the user formatted)
    Volume { facts: media::Volume, root: PathBuf, shown: String, disk: u32 },
    /// --dir <folder> (or --iso alone, whose tree root is the staging dir)
    Folder { facts: media::Folder, root: PathBuf, shown: String, disk: u32 },
}

impl MediaDest {
    fn check(&self, wim: u64) -> Result<(), String> {
        match self {
            MediaDest::Volume { facts, .. } => media::check_volume(facts, wim),
            MediaDest::Folder { facts, .. } => media::check_folder(facts, wim),
        }
    }
    fn root(&self) -> &Path {
        match self {
            MediaDest::Volume { root, .. } | MediaDest::Folder { root, .. } => root,
        }
    }
    fn shown(&self) -> &str {
        match self {
            MediaDest::Volume { shown, .. } | MediaDest::Folder { shown, .. } => shown,
        }
    }
    fn disk(&self) -> u32 {
        match self {
            MediaDest::Volume { disk, .. } | MediaDest::Folder { disk, .. } => *disk,
        }
    }
    fn free(&self) -> u64 {
        match self {
            MediaDest::Volume { facts, .. } => facts.free,
            MediaDest::Folder { facts, .. } => facts.free,
        }
    }
    fn kind(&self) -> &'static str {
        match self {
            MediaDest::Volume { .. } => "volume",
            MediaDest::Folder { .. } => "dir",
        }
    }
}

/// An `--iso` request: the file it lands at, the tools that build it (None is
/// a refusal, not a skip), and the free space of its volume.
struct MediaIso {
    path: PathBuf,
    free: u64,
    disk: u32,
    oscdimg: Option<PathBuf>,
    efisys: Option<PathBuf>,
}

impl MediaIso {
    fn check(&self, wim: u64, overwrite: bool) -> Result<(), String> {
        if self.oscdimg.is_none() {
            return Err("--iso needs the ADK's oscdimg.exe: not found in the ADK Deployment Tools dir \
                        or on PATH (nothing is downloaded — install the Windows ADK or use --dir \
                        and build the ISO yourself)"
                .into());
        }
        if self.efisys.is_none() {
            return Err("--iso needs the UEFI boot image efisys.bin: not found under \
                        %SystemRoot%\\Boot\\DVD\\EFI or next to oscdimg.exe"
                .into());
        }
        media::check_iso(self.path.exists(), overwrite, self.free, wim)
    }
}

/// The winre.wim `stage_wim` will copy, as (display path, byte length): same
/// resolution (registered location first, the System32 copy else) so the plan
/// shows the real source and its size.
fn winre_wim_info() -> Result<(String, u64), String> {
    match win::winre_location()? {
        Some((disk, part)) => {
            let dir = win::winre_dir()?.unwrap_or_else(|| r"Recovery\WindowsRE".into());
            let rel = PathBuf::from(&dir).join("winre.wim");
            let len = with_part_mounted(disk, part, "media-src", |m| {
                std::fs::metadata(m.join(&rel))
                    .map(|m| m.len())
                    .map_err(|e| format!("{}: {e}", m.join(&rel).display()))
            })?;
            Ok((format!("harddisk{disk}\\partition{part}\\{}", rel.display()), len))
        }
        None => {
            let src = PathBuf::from(format!(r"{}\Windows\System32\Recovery\Winre.wim", win::system_drive()?));
            if !src.is_file() {
                return Err(WINRE_MISSING.into());
            }
            let len = std::fs::metadata(&src).map_err(|e| format!("{}: {e}", src.display()))?.len();
            Ok((src.display().to_string(), len))
        }
    }
}

/// `win::volume_of_path` for a possibly not-yet-existing path (a --dir the run
/// creates, an --iso file): an existing ancestor decides the volume.
fn volume_for_path(path: &Path) -> Result<String, String> {
    let mut p = path;
    loop {
        match win::volume_of_path(p) {
            Ok(v) => return Ok(v),
            // a real lookup failure on an existing path is the error to surface
            Err(e) if p.exists() => return Err(e),
            Err(_) => {}
        }
        p = p.parent().ok_or_else(|| format!("cannot find the volume of {}", path.display()))?;
    }
}

/// The Volume holding `dev` (a \\?\Volume{guid} path) in `vols`.
fn volume_by_dev<'a>(vols: &'a [win::Volume], dev: &str, what: &str) -> Result<&'a win::Volume, String> {
    vols.iter()
        .find(|v| v.dev.eq_ignore_ascii_case(dev))
        .ok_or_else(|| format!("the volume of {what} is not a local volume"))
}

/// Whether `v` covers the partition the PreOS queue lives on (from the host
/// state file); false when no queue exists.
fn volume_holds_queue(v: &win::Volume) -> Result<bool, String> {
    let Some(st) = load_state()? else { return Ok(false) };
    if st.queue_part == guid::Guid([0; 16]) {
        return Ok(false);
    }
    let Some((d, _p, off)) = find_part(&st.queue_disk_guid, &st.queue_part)? else { return Ok(false) };
    Ok(v.extents.iter().any(|&(ed, o, n)| ed == d && o <= off && off < o + n))
}

/// The --dir facts (other entries, existing media files): a folder must be
/// empty or new, or hold only a previous media build (--overwrite rebuilds it).
fn dir_facts(root: &Path) -> Result<(bool, bool), String> {
    if !root.exists() {
        return Ok((false, false));
    }
    if !root.is_dir() {
        return Err(format!("{} is not a folder", root.display()));
    }
    let media_files = media::FILES.iter().any(|f| root.join(f).exists() || root.join(format!("{f}.tmp")).exists());
    fn walk(dir: &Path, rel: &str, other: &mut bool) -> Result<(), String> {
        for e in std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))? {
            let e = e.map_err(|e| format!("{}: {e}", dir.display()))?;
            let name = e.file_name().to_string_lossy().into_owned();
            let rel = if rel.is_empty() { name } else { format!("{rel}\\{name}") };
            let path = e.path();
            let is_dir = e.file_type().map_err(|err| format!("{}: {err}", path.display()))?.is_dir();
            if media::outside_tree(&rel, is_dir) {
                *other = true;
                return Ok(());
            }
            if is_dir {
                walk(&path, &rel, other)?;
            }
        }
        Ok(())
    }
    let mut other = false;
    walk(root, "", &mut other)?;
    Ok((other, media_files))
}

/// The ADK's oscdimg.exe: the standard Deployment Tools install dir first,
/// then PATH — local installs only, nothing is ever downloaded.
fn oscdimg() -> Option<PathBuf> {
    let kits = PathBuf::from(std::env::var("ProgramFiles(x86)").unwrap_or_else(|_| r"C:\Program Files (x86)".into()));
    let adk = kits.join(r"Windows Kits\10\Assessment and Deployment Kit\Deployment Tools\amd64\Oscdimg\oscdimg.exe");
    if adk.is_file() {
        return Some(adk);
    }
    std::env::var_os("PATH").and_then(|p| std::env::split_paths(&p).map(|d| d.join("oscdimg.exe")).find(|f| f.is_file()))
}

/// The UEFI El Torito boot image: the copy Windows keeps under
/// %SystemRoot%\Boot\DVD\EFI\<lang> (en-US first, any locale after), else the
/// ADK's efisys.bin next to oscdimg.exe.
fn efisys_bin() -> Option<PathBuf> {
    let sysroot = PathBuf::from(std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into()));
    let dvd = sysroot.join(r"Boot\DVD\EFI");
    let enus = dvd.join(r"en-US\efisys.bin");
    if enus.is_file() {
        return Some(enus);
    }
    if let Ok(rd) = std::fs::read_dir(&dvd) {
        for e in rd.flatten() {
            let p = e.path().join("efisys.bin");
            if p.is_file() {
                return Some(p);
            }
        }
    }
    oscdimg().and_then(|o| o.parent().map(|p| p.join("efisys.bin"))).filter(|p| p.is_file())
}

/// Bytes the media files (and stale .tmp siblings) under `root` take — what an
/// --overwrite run frees by deleting them before it writes.
fn media_reclaim(root: &Path) -> u64 {
    media::FILES
        .iter()
        .flat_map(|f| [root.join(f), root.join(format!("{f}.tmp"))])
        .filter_map(|p| std::fs::metadata(p).ok())
        .map(|m| m.len())
        .sum()
}

/// The media injection set: both tools into \Windows\System32 (PATH covers
/// it), the banner at the image root (X:\media-banner.cmd), and the two
/// launchers — an interactive shell, never an auto-run queue or a reboot.
fn inject_media(mnt: &Path) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| format!("current exe: {e}"))?;
    // WinPE has no VC++ runtime: both exes must be the static-CRT builds,
    // same as the release zip ships
    let ss = exe.with_file_name("ssdclone.exe");
    if !ss.is_file() {
        return Err(format!("ssdclone.exe is not next to {}; the media carries both tools", exe.display()));
    }
    let sys32 = mnt.join(r"Windows\System32");
    std::fs::copy(&exe, sys32.join("partmove.exe")).map_err(|e| format!("inject partmove.exe: {e}"))?;
    std::fs::copy(&ss, sys32.join("ssdclone.exe")).map_err(|e| format!("inject ssdclone.exe: {e}"))?;
    std::fs::write(sys32.join("winpeshl.ini"), media::WINPESHL_INI).map_err(|e| format!("winpeshl.ini: {e}"))?;
    std::fs::write(sys32.join("startnet.cmd"), media::STARTNET_CMD).map_err(|e| format!("startnet.cmd: {e}"))?;
    // the VMware test's keyboardless hook: only when whoever builds the media
    // asks for it (tests\vmware\media-test.ps1 sets the variable), never by default
    let hook = std::env::var_os("PARTMOVE_MEDIA_TEST_HOOK").is_some_and(|v| v == "1");
    std::fs::write(mnt.join("media-banner.cmd"), media::banner_cmd(env!("CARGO_PKG_VERSION"), hook))
        .map_err(|e| format!("media-banner.cmd: {e}"))?;
    // the media resumes moves PreOS left half done, BitLocker ones included
    pe_without_fvevol(mnt)
}

/// `partmove media` (issue #14): hand-booted WinPE media — the file tree onto a
/// FAT32 volume, into a folder, or into an .iso via oscdimg. Everything
/// host-side is gathered up front so the dry run shows the real plan.
fn cmd_media(args: &[String]) -> Result<(), String> {
    let (o, kv) = parse_opts(args)?;
    let get = |k: &str| kv.iter().find(|(key, _)| key == k).map(|(_, v)| v.as_str());
    let (to, dir, iso) = (get("--to"), get("--dir"), get("--iso"));
    match (to.is_some(), dir.is_some(), iso.is_some()) {
        (true, false, false) | (false, true, _) | (false, false, true) => {}
        _ => return Err(MEDIA_USAGE.into()),
    }
    if kv.iter().any(|(k, _)| k.is_empty()) {
        return Err(MEDIA_USAGE.into());
    }
    let overwrite = kv.iter().any(|(k, _)| k == "--overwrite");
    if !media::arch_supported(std::env::consts::ARCH) {
        return Err("boot media is UEFI x64 only; this build cannot make it".into());
    }
    if json::enabled() && o.apply && !confirm::yes() {
        return Err("--json with --apply requires --yes (the GUI does the confirmation); nothing was written".into());
    }
    if !win::is_elevated() {
        return Err("media needs an elevated prompt (DISM mounts the image); nothing was written".into());
    }

    // every source the tree needs, resolved before a byte is staged
    let (wim_src, wim_len) = winre_wim_info()?;
    let sysroot = PathBuf::from(std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into()));
    let bootmgfw = sysroot.join(r"Boot\EFI\bootmgfw.efi");
    let bootsdi = sysroot.join(r"Boot\DVD\EFI\boot.sdi");
    for p in [&bootmgfw, &bootsdi] {
        if !p.is_file() {
            return Err(format!("{} is missing; boot media cannot be built without it", p.display()));
        }
    }
    let exe = std::env::current_exe().map_err(|e| format!("current exe: {e}"))?;
    if !exe.with_file_name("ssdclone.exe").is_file() {
        return Err(format!("ssdclone.exe is not next to {}; the media carries both tools", exe.display()));
    }
    let flen = |p: &Path| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
    // the staged image is the source wim plus the injected exes and scripts;
    // the second free-space check (before copying) uses the real size
    let est_wim = wim_len + flen(&exe) + flen(&exe.with_file_name("ssdclone.exe"));

    let vols = win::volumes()?;
    let dest = if let Some(l) = to {
        let letter = pagefile::parse_letter(l).ok_or("--to needs a drive letter (E:)")?;
        let root = format!("{letter}\\");
        let v = vols
            .iter()
            .find(|v| win::volume_letters(&v.dev).iter().any(|x| x.eq_ignore_ascii_case(&letter)))
            .ok_or(format!("no volume mounted at {root}"))?;
        let (_, fs) = win::volume_info(&v.dev).unwrap_or_else(|| (String::new(), String::new()));
        // fail closed: a volume on the system disk must be refused, not assumed
        let sys_disk = win::system_disk()?;
        let on_system = v.extents.iter().any(|(d, _, _)| *d == sys_disk);
        let (_, free) = win::volume_space(&v.dev).ok_or(format!("cannot read the free space of {root}"))?;
        let existing: Vec<String> = media::FILES
            .iter()
            .filter(|f| Path::new(&root).join(f).exists())
            .map(|f| f.to_string())
            .collect();
        let disk = v.extents.first().map(|e| e.0).ok_or(format!("{root} has no disk extents"))?;
        let reclaim = media_reclaim(Path::new(&root));
        MediaDest::Volume {
            facts: media::Volume {
                fs,
                on_system_disk: on_system,
                holds_queue: volume_holds_queue(v)?,
                free,
                existing,
                reclaim,
                overwrite,
            },
            root: PathBuf::from(&root),
            shown: root,
            disk,
        }
    } else {
        let (root, shown) = match dir {
            Some(d) => {
                // the volume lookups below need an absolute path; a relative
                // one is against the cwd
                let root = std::path::absolute(PathBuf::from(d)).map_err(|e| format!("{d}: {e}"))?;
                let shown = root.display().to_string();
                (root, shown)
            }
            // --iso alone: the tree is assembled under the staging work dir
            // and removed when the .iso is written
            None => (programdata_dir().join("media").join("out"), "(the staging dir — removed after)".into()),
        };
        let dev = volume_for_path(&root)?;
        let v = volume_by_dev(&vols, &dev, &shown)?;
        let (_, free) = win::volume_space(&v.dev).ok_or(format!("cannot read the free space of {shown}"))?;
        let (other, media_files) = if dir.is_some() { dir_facts(&root)? } else { (false, false) };
        let disk = v.extents.first().map(|e| e.0).ok_or(format!("the volume of {shown} has no disk extents"))?;
        MediaDest::Folder {
            facts: media::Folder { other, media_files, overwrite, free, reclaim: media_reclaim(&root) },
            root,
            shown,
            disk,
        }
    };
    let iso = match iso {
        Some(p) => {
            let path = PathBuf::from(p);
            if !path.is_absolute() {
                return Err("--iso needs an absolute path".into());
            }
            match path.parent() {
                Some(parent) if parent.is_dir() => {}
                _ => return Err(format!("the folder of {} does not exist", path.display())),
            }
            let dev = volume_for_path(&path)?;
            let v = volume_by_dev(&vols, &dev, p)?;
            let (_, free) = win::volume_space(&v.dev).ok_or(format!("cannot read the free space of {p}"))?;
            let disk = v.extents.first().map(|e| e.0).ok_or(format!("the volume of {p} has no disk extents"))?;
            Some(MediaIso { path, free, disk, oscdimg: oscdimg(), efisys: efisys_bin() })
        }
        None => None,
    };

    // the plan: the four files in write order, sizes and free space
    let files: Vec<(&str, u64, String)> = vec![
        (media::FILES[0], flen(&bootmgfw), bootmgfw.display().to_string()),
        (media::FILES[1], flen(&bootsdi), bootsdi.display().to_string()),
        (media::FILES[2], est_wim, format!("{wim_src} (staged)")),
        (media::FILES[3], 0, "generated (bcdedit /createstore)".into()),
    ];
    let total: u64 = files.iter().map(|f| f.1).sum();
    let check = dest.check(est_wim).and_then(|()| match &iso {
        Some(i) => i.check(est_wim, overwrite),
        None => Ok(()),
    });

    // the gate shows the disk the biggest write lands on: the .iso's volume
    // when one is built, else the tree's
    let gate_disk = iso.as_ref().map(|i| i.disk).unwrap_or_else(|| dest.disk());
    let gd = Disk::open(gate_disk, false)?;
    let id = gd.identity();
    // what the plan names as the destination: the .iso for --iso alone (the
    // staging dir is scratch), the tree's root otherwise
    let target_desc = match dir.is_some() || to.is_some() {
        true => dest.shown().to_string(),
        false => iso.as_ref().map(|i| i.path.display().to_string()).unwrap_or_else(|| dest.shown().to_string()),
    };
    if json::enabled() {
        let fj: Vec<(&str, u64, &str)> = files.iter().map(|(p, s, src)| (*p, *s, src.as_str())).collect();
        json::emit(&json::media_plan(
            match iso.is_some() && dir.is_none() && to.is_none() {
                true => "iso",
                false => dest.kind(),
            },
            &target_desc,
            &wim_src,
            wim_len,
            &fj,
            total,
            dest.free(),
            iso.as_ref().map(|i| i.path.display().to_string()).as_deref(),
            iso.as_ref().and_then(|i| i.oscdimg.as_ref()).map(|p| p.display().to_string()).as_deref(),
            &id,
            o.apply,
        ));
    } else {
        println!("media: bootable WinPE media (UEFI x64)");
        println!("  source : {wim_src} ({})", mib(wim_len));
        println!("  inject : partmove.exe + ssdclone.exe on PATH, cmd shell (no queue runs)");
        for (rel, size, src) in &files {
            println!("    \\{rel:<28} {:>9}  <- {src}", if *size == 0 { "built".to_string() } else { mib(*size) });
        }
        println!("  write  : {} ({} free)", dest.shown(), gib(dest.free()));
        if let Some(i) = &iso {
            match &i.oscdimg {
                Some(osc) => println!("  iso    : {} via {}", i.path.display(), osc.display()),
                None => println!("  iso    : {} (oscdimg.exe not found)", i.path.display()),
            }
        }
        print!("{}", id.render("target"));
    }
    check?;
    if !o.apply {
        if json::enabled() {
            json::emit(&json::dry_run());
        } else {
            println!("dry run: nothing written (add --apply)");
        }
        return Ok(());
    }
    let plan_line = format!("media {} <- {} ({})", target_desc, wim_src, mib(total));
    confirm::gate("partmove", &[("target", &id)], std::slice::from_ref(&plan_line))?;
    drop(gd);

    let t0 = std::time::Instant::now();
    let work = programdata_dir().join("media");
    let r = media_apply(&work, &dest, iso.as_ref(), overwrite, &bootmgfw, &bootsdi);
    // the staging dir is scratch — cleaned on success and failure alike
    let _ = std::fs::remove_dir_all(&work);
    r?;
    runlog::note(&[plan_line]);
    done(t0);
    Ok(())
}

/// The --apply work after the gate: stage the image, build the store in the
/// work dir, copy the tree (BCD last), then the .iso.
fn media_apply(
    work: &Path,
    dest: &MediaDest,
    iso: Option<&MediaIso>,
    overwrite: bool,
    bootmgfw: &Path,
    bootsdi: &Path,
) -> Result<(), String> {
    println!("staging the image (DISM mount, inject, commit)...");
    let (staged, _re) = stage_wim(&work.join("wim"), "boot.wim", inject_media)?;
    let staged_len = std::fs::metadata(&staged).map_err(|e| format!("{}: {e}", staged.display()))?.len();
    // the free-space rule again, now against the real staged size
    dest.check(staged_len)?;
    if let Some(i) = iso {
        i.check(staged_len, overwrite)?;
    }
    let bcd = work.join("bcd");
    let store = bcd.display().to_string();
    println!("building the media's boot store...");
    win::bcd_media(&store, &media::bcd_createstore(&store))?;
    for cmd in media::bcd_commands(&store) {
        win::bcd_media(&store, &cmd)?;
    }
    let root = dest.root();
    // the --iso-alone tree root lives under the scratch dir: a cut-short
    // earlier run's leftovers must not leak into the next .iso
    if root.starts_with(work) {
        let _ = std::fs::remove_dir_all(root);
    }
    // --overwrite: the old BCD goes first, so from here until the new one
    // lands last the tree does not boot at all (never an old store over a
    // half-replaced image); each old file then goes just before its
    // replacement is written, which is what lets a stick that holds one image
    // take the next (the free-space check counted those bytes)
    let remove = |p: &Path| match std::fs::remove_file(p) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("remove {}: {e}", p.display())),
    };
    if overwrite {
        remove(&root.join(media::FILES[3]))?;
    }
    for f in media::FILES {
        let dst = root.join(f);
        if let Some(p) = dst.parent() {
            std::fs::create_dir_all(p).map_err(|e| format!("{}: {e}", p.display()))?;
        }
        if overwrite {
            remove(&root.join(format!("{f}.tmp")))?;
            remove(&dst)?;
        }
        let src = match f {
            r"EFI\Boot\bootx64.efi" => bootmgfw,
            r"boot\boot.sdi" => bootsdi,
            r"sources\boot.wim" => &staged,
            _ => &bcd,
        };
        println!("writing {}", dst.display());
        copy_durable(src, &dst)?;
    }
    if let Some(i) = iso {
        // an .iso goes through a .tmp name like every other payload file: a
        // half-built image never lands at the real name
        let mut tmp = i.path.clone().into_os_string();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        let _ = std::fs::remove_file(&tmp);
        let osc = i.oscdimg.as_deref().ok_or("oscdimg.exe was not found")?;
        let efi = i.efisys.as_deref().ok_or("efisys.bin was not found")?;
        let args = media::oscdimg_args(&root.display().to_string(), &efi.display().to_string(), &tmp.display().to_string());
        println!("oscdimg {}", args.join(" "));
        win::oscdimg(osc, &args)?;
        win::rename_durable(&tmp, &i.path)?;
    }
    Ok(())
}

