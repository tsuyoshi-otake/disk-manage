//! ssdclone: clone a GPT disk (typically the running Windows system disk) to another disk.
//!
//! - true clone: disk GUID, partition GUIDs, offsets and attributes are kept, so BCD and
//!   MountedDevices keep pointing at the right partitions; swap the disks and boot.
//! - the source is opened read-only; a failed or interrupted clone is simply re-run.
//! - NTFS volumes are read from one VSS snapshot set (all frozen at the same instant, with the
//!   VSS writers involved, see src/vss.rs) and only allocated clusters are copied; other
//!   partitions (ESP, MSR) are copied raw. Files the snapshot does not freeze (VSS store, paging
//!   files) are left out, see `unstable_files`.
//! - the target GPT is rebuilt for the target's size (backup header at its end) and written
//!   last; everything copied is read back and compared unless --no-verify.
//! - --grow-c writes the partitions after C: at the end of a larger target instead (same
//!   GUIDs, sizes and order; `layout::grow_after`), so C: can be extended after the swap.

#[path = "../win.rs"]
mod win;
#[path = "../vss.rs"]
mod vss;

use partmove::bitlocker;
use partmove::clone::{self, Extent, NtfsGeom};
use partmove::engine::Dev;
use partmove::gpt;
use partmove::support;
use partmove::layout;
use partmove::{confirm, json, runlog};
use std::process::{exit, Command};
use win::{AlignedBuf, Disk, RawVol};

const MIB: u64 = 1 << 20;
const RUN: u64 = 4 * MIB;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args = confirm::init(args).unwrap_or_else(|e| {
        eprintln!("error: {e}");
        exit(2)
    });
    let flag = |f: &str| args.iter().any(|a| a == f);
    let pos: Vec<&String> = args.iter().filter(|a| !a.starts_with("--")).collect();
    let r = match pos.first().map(|s| s.as_str()) {
        Some("clone") if pos.len() == 3 => match (pos[1].parse(), pos[2].parse()) {
            (Ok(s), Ok(d)) => cmd_clone(
                s,
                d,
                Opts {
                    apply: flag("--apply"),
                    vss: !flag("--no-vss"),
                    verify: !flag("--no-verify"),
                    strict: flag("--strict-writers"),
                    grow_c: flag("--grow-c"),
                    decrypt: flag("--decrypt"),
                },
            ),
            _ => Err("bad disk number".into()),
        },
        _ => {
            eprintln!(
                "usage:\n  ssdclone clone <src disk#> <dst disk#> [--apply] [--no-vss] [--no-verify] [--strict-writers] \
                 [--grow-c] [--decrypt] [--yes] [--json] [--log <file>]\n\
                 Dry run unless --apply. The target must have no volumes (diskpart: clean).\n\
                 --strict-writers: abort if a VSS writer fails (default: warn, its data is then crash-consistent).\n\
                 --grow-c: on a larger target, move the partitions after C: to its end, so C: can be extended.\n\
                 --decrypt: copy unlocked BitLocker volumes as plain (unencrypted) NTFS.\n\
                 --json gives machine output (docs/json-protocol.md); with --apply it requires --yes.\n\
                 --apply shows the target disk and asks you to type the last 4 characters of its serial number \
                 (or its size), --yes skips that. Each --apply run is logged to --log <file> \
                 (default %ProgramData%\\disk-manage\\logs\\ssdclone.log)."
            );
            exit(2);
        }
    };
    runlog::finish(&r);
    if let Err(e) = r {
        if json::enabled() {
            json::emit(&json::error_event(&e));
        }
        eprintln!("error: {e}");
        exit(1);
    }
}

fn gib(v: u64) -> String {
    format!("{:.2} GiB", v as f64 / (1u64 << 30) as f64)
}

/// What `ssdclone clone` was asked to do.
struct Opts {
    apply: bool,
    vss: bool,
    verify: bool,
    /// a failed VSS writer aborts instead of warning
    strict: bool,
    grow_c: bool,
    decrypt: bool,
}

/// Run a PowerShell snippet, preferring PowerShell 7. A script that ran and failed is NOT
/// re-run under the other interpreter: a script need not be idempotent. Only a spawn failure
/// falls through.
fn powershell(script: &str) -> Result<String, String> {
    let mut last = String::new();
    for exe in ["pwsh", "powershell"] {
        match Command::new(exe).args(["-NoProfile", "-NonInteractive", "-Command", script]).output() {
            Ok(o) if o.status.success() => return Ok(String::from_utf8_lossy(&o.stdout).trim().to_string()),
            Ok(o) => return Err(format!("{exe}: {}", String::from_utf8_lossy(&o.stderr).trim())),
            Err(e) => last = format!("{exe}: {e}"),
        }
    }
    Err(last)
}

enum Src {
    Disk,
    /// a snapshot device from the `vss::SnapshotSet`
    Snap(RawVol),
}

const VIA_VSS: &str = "NTFS via VSS, allocated clusters";
const VIA_VSS_DECRYPTED: &str = "NTFS via VSS, allocated clusters, BitLocker -> UNENCRYPTED";

struct PartPlan {
    entry: gpt::Entry,
    offset: u64,
    len: u64,
    method: &'static str,
    src: Src,
    /// extents from `src` (offsets relative to it), target ranges to blank, raw extents from
    /// the source disk
    extents: Vec<Extent>,
    zero: Vec<Extent>,
    raw_tail: Vec<Extent>,
    /// written after everything else: the backup boot sector a --decrypt target cannot copy
    tail_fix: Option<(u64, Vec<u8>)>,
    /// what `unstable_files` left out, for the plan output
    left_out: Vec<String>,
    /// the mounted NTFS volume to read from a snapshot, while it is not in a snapshot set yet
    volume: Option<String>,
    /// estimated copy bytes for a VSS partition before its snapshot exists (for the JSON
    /// plan event; the real number comes from the snapshot bitmap)
    est: Option<u64>,
}

/// Files whose clusters a VSS snapshot does not freeze, so two reads through the snapshot can
/// differ: VSS does not copy-on-write its own store (System Volume Information\
/// *{3808876b-c176-4e48-b7ae-04046e6cc752}, which may also hold other volumes' stores), and
/// Windows does not preserve paging-file contents in snapshots. None of them is copied. The VSS
/// store and hiberfil.sys are zeroed on the target (no stale shadow copies, no stale resume
/// image); the paging files are left as they are (Windows never reads old contents back).
/// Returns (name, runs, zero on target).
fn unstable_files(dev: &str) -> Result<Vec<(String, Vec<(u64, u64)>, bool)>, String> {
    const VSS_STORE: &str = "{3808876b-c176-4e48-b7ae-04046e6cc752}";
    let mut names: Vec<(String, bool)> =
        vec![("pagefile.sys".into(), false), ("swapfile.sys".into(), false), ("hiberfil.sys".into(), true)];
    let svi = format!("{dev}\\System Volume Information");
    match std::fs::read_dir(&svi) {
        Ok(dir) => {
            for f in dir {
                let f = f.map_err(|e| format!("{svi}: {e}"))?.file_name().to_string_lossy().to_string();
                if f.to_ascii_lowercase().ends_with(VSS_STORE) {
                    names.push((format!("System Volume Information\\{f}"), true));
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("{svi}: {e} (needs an elevated prompt, for SeBackupPrivilege)")),
    }
    let mut out = Vec::new();
    for (name, zero) in names {
        if let Some(runs) = win::file_runs(&format!("{dev}\\{name}"))? {
            out.push((name, runs, zero));
        }
    }
    Ok(out)
}

fn read_sector(d: &Disk, off: u64, len: u64) -> Result<Vec<u8>, String> {
    let mut b = AlignedBuf::new(len as usize);
    Dev::read_at(d, off, b.as_mut())?;
    Ok(b.as_mut().to_vec())
}

fn write_aligned(d: &Disk, off: u64, data: &[u8]) -> Result<(), String> {
    let mut b = AlignedBuf::new(data.len());
    b.as_mut().copy_from_slice(data);
    Dev::write_at(d, off, b.as_mut())
}

/// Without a snapshot set, a mounted NTFS volume gets a placeholder plan that names it in
/// `volume`; with the set, it is planned from its snapshot.
fn plan_partition(
    src: &Disk,
    e: &gpt::Entry,
    ss: u64,
    o: &Opts,
    set: Option<&vss::SnapshotSet>,
) -> Result<PartPlan, String> {
    let offset = e.first_lba * ss;
    let len = (e.last_lba - e.first_lba + 1) * ss;
    let whole = |at: u64, n: u64| -> Vec<Extent> {
        clone::whole(n, RUN).into_iter().map(|(o, l)| Extent { src: at + o, dst: at + o, len: l }).collect()
    };
    let raw = |method| PartPlan {
        entry: e.clone(),
        offset,
        len,
        method,
        src: Src::Disk,
        extents: Vec::new(),
        zero: Vec::new(),
        raw_tail: whole(offset, len),
        tail_fix: None,
        left_out: Vec::new(),
        volume: None,
        est: None,
    };
    let boot = read_sector(src, offset, ss.max(512))?;
    let encrypted = bitlocker::is_encrypted(&boot);
    if encrypted && !o.decrypt {
        return Err(format!("partition #{} is BitLocker-encrypted", e.index + 1)); // see encrypted_partitions
    }
    let mounted = win::volume_at(src.number, offset)?;
    // The disk holds ciphertext, but an unlocked BitLocker volume reads as plain NTFS through its
    // volume device and its VSS snapshots (fvevol presents the decrypted view, boot sector included).
    let boot = match (&mounted, encrypted) {
        (Some(v), true) => {
            // the state was already checked, but it could have changed since: re-check this volume
            let enc = bitlocker::Encrypted { partition: e.index + 1, volume: format!("{v}\\") };
            bitlocker::check_decryptable(&enc, &bde_state(v)?)?;
            read_head(&RawVol::open(v)?, ss.max(512))?
        }
        (None, true) => return Err(format!("partition #{} is BitLocker-encrypted and has no volume", e.index + 1)),
        (_, false) => boot,
    };
    let Some(geom) = NtfsGeom::parse(&boot) else {
        if encrypted {
            return Err(format!("partition #{}: the unlocked BitLocker volume is not NTFS", e.index + 1));
        }
        return Ok(raw(if mounted.is_some() { "raw (mounted, not NTFS: copied live)" } else { "raw" }));
    };
    let Some(volume) = mounted.filter(|_| o.vss) else {
        if encrypted {
            return Err("--decrypt reads BitLocker volumes through a VSS snapshot; drop --no-vss".into());
        }
        return Ok(raw("raw (NTFS, no snapshot)"));
    };
    let method = if encrypted { VIA_VSS_DECRYPTED } else { VIA_VSS };
    let Some(set) = set else {
        let mut p = PartPlan { method, volume: Some(volume.clone()), ..raw("") };
        estimate_vss(&mut p, &volume, &geom, len);
        return Ok(p);
    };
    let dev = set.device(&volume).ok_or(format!("{volume}: not in the VSS snapshot set"))?;
    let snap = RawVol::open(dev)?;
    if encrypted && NtfsGeom::parse(&read_head(&snap, ss.max(512))?) != Some(geom) {
        return Err(format!("{volume}: the snapshot does not read as the same plain NTFS volume"));
    }
    let (mut bitmap, clusters) = snap.bitmap()?;
    if clusters > geom.clusters() || clusters * geom.cluster_size > len {
        return Err(format!("{volume}: bitmap covers {clusters} clusters, boot sector says {}", geom.clusters()));
    }
    let mut zero_map = vec![0u8; bitmap.len()];
    let mut left_out = Vec::new();
    for (name, runs, zero) in unstable_files(dev)? {
        clone::mark_runs(&mut bitmap, clusters, &runs, false);
        if zero {
            clone::mark_runs(&mut zero_map, clusters, &runs, true);
        }
        let bytes = runs.iter().map(|r| r.1).sum::<u64>() * geom.cluster_size;
        left_out.push(format!("{name} {}{}", gib(bytes), if zero { " (zeroed)" } else { "" }));
    }
    let extents_of = |map: &[u8]| -> Vec<Extent> {
        clone::runs_from_bitmap(map, clusters, geom.cluster_size, RUN)
            .into_iter()
            .map(|(o, l)| Extent { src: o, dst: offset + o, len: l })
            .collect()
    };
    // past the last cluster: the backup boot sector (static, read from the disk itself)
    let tail = clusters * geom.cluster_size;
    let mut zero = extents_of(&zero_map);
    let mut raw_tail = whole(offset + tail, len - tail);
    let mut tail_fix = None;
    if encrypted {
        // On the disk the tail is ciphertext, and the decrypted view stops at the last NTFS
        // cluster: a read past it fails, and a plain target must not get the FVE metadata that
        // fills the rest anyway. Zero all of it, and write the backup boot sector (a copy of
        // the boot sector, kept at the NTFS volume's last sector) ourselves.
        zero.extend(raw_tail.drain(..));
        let ntfs_end = (geom.total_sectors + 1) * geom.bytes_per_sector;
        let back = ntfs_end.checked_sub(geom.bytes_per_sector);
        if let Some(back) = back.filter(|b| *b <= len && b % ss == 0 && geom.bytes_per_sector as usize <= boot.len()) {
            tail_fix = Some((offset + back, boot[..geom.bytes_per_sector as usize].to_vec()));
        }
    }
    Ok(PartPlan {
        entry: e.clone(),
        offset,
        len,
        method,
        src: Src::Snap(snap),
        extents: extents_of(&bitmap),
        zero,
        raw_tail,
        tail_fix,
        left_out,
        volume: None,
        est: None,
    })
}

/// `copy_bytes` for the JSON plan event before a snapshot exists: the live volume's bitmap,
/// minus what `unstable_files` will leave out. An estimate — writes between now and the
/// snapshot change it — and None when the bitmap cannot be read. `left_out` names the files
/// the same way the real plan does.
fn estimate_vss(p: &mut PartPlan, volume: &str, geom: &NtfsGeom, len: u64) {
    let Ok(snap) = RawVol::open(volume) else { return };
    let Ok((mut bitmap, clusters)) = snap.bitmap() else { return };
    if clusters > geom.clusters() || clusters * geom.cluster_size > len {
        return;
    }
    for (name, runs, zero) in unstable_files(volume).unwrap_or_default() {
        clone::mark_runs(&mut bitmap, clusters, &runs, false);
        let bytes = runs.iter().map(|r| r.1).sum::<u64>() * geom.cluster_size;
        p.left_out.push(format!("{name} {}{}", gib(bytes), if zero { " (zeroed)" } else { "" }));
    }
    p.est = Some(clone::runs_from_bitmap(&bitmap, clusters, geom.cluster_size, u64::MAX).iter().map(|r| r.1).sum());
}

/// Snapshot all `volumes` in one set and report the writers. A failed writer only means its data
/// is crash-consistent (what the clone would be without writers, and what the application has to
/// survive after a power cut anyway), so that is a warning unless `strict`.
fn snapshot_set(volumes: &[String], strict: bool) -> Result<vss::SnapshotSet, String> {
    let set = vss::SnapshotSet::create(volumes, vss::CONTEXT)?;
    let failed: Vec<&vss::Writer> = set.writers.iter().filter(|w| !w.ok()).collect();
    if json::enabled() {
        json::emit(&json::vss_event(&set.id, volumes.len(), set.writers.len(), &failed.iter().map(ToString::to_string).collect::<Vec<_>>()));
        for w in &failed {
            json::warn(&format!("VSS writer {w}"));
        }
    } else {
        println!(
            "VSS snapshot set {{{}}}: {} volumes frozen at one instant, {} writers, {} failed",
            set.id,
            volumes.len(),
            set.writers.len(),
            failed.len()
        );
        for w in &failed {
            eprintln!("{}: VSS writer {w}", if strict { "error" } else { "warning" });
        }
    }
    if !failed.is_empty() {
        if strict {
            return Err("VSS writers failed (--strict-writers): snapshot set discarded".into());
        }
        json::warn("the data of the failed writers is copied crash-consistent, not application-consistent");
    }
    Ok(set)
}

/// --grow-c: the target layout with the partitions after C: moved to the target's end.
fn grow_layout(src_no: u32, hdr: &gpt::Header, entries: &[gpt::Entry], ss: u64, dst_lba: u64) -> Result<Vec<gpt::Entry>, String> {
    let c = match win::system_partition() {
        Some((disk, off)) if disk == src_no => entries.iter().find(|e| e.first_lba * ss == off),
        _ => None,
    }
    .ok_or(format!("--grow-c: the running Windows (C:) is not on disk {src_no}"))?;
    let (first, last) = gpt::target_usable(hdr, ss, dst_lba)?;
    let placed = layout::grow_after(entries, c.index, MIB / ss, hdr.last_usable, first, last)?;
    let after = |es: &[gpt::Entry]| es.iter().filter(|e| e.first_lba > c.first_lba).map(|e| e.first_lba).min();
    let free = after(&placed).unwrap_or(last + 1) - (c.last_lba + 1);
    match (after(&entries), after(&placed)) {
        (Some(a), Some(b)) if a != b => json::info(&format!(
            "--grow-c: the partitions after C: (#{}) move {} towards the end; {} free right after C:",
            c.index + 1,
            gib((b - a) * ss),
            gib(free * ss)
        )),
        _ => json::info(&format!("--grow-c: nothing to move (target not larger, or C: is last); {} free right after C:", gib(free * ss))),
    }
    Ok(placed)
}

/// The boot sectors of an NTFS volume that moved (the first sector, and the backup at the
/// volume's end) still carry the source's start in "hidden sectors"; point them at the new one.
fn fix_hidden_sectors(dst: &Disk, e: &gpt::Entry, ss: u64) -> Result<(), String> {
    let start = e.first_lba * ss;
    let Some(geom) = NtfsGeom::parse(&read_sector(dst, start, ss)?) else { return Ok(()) };
    let mut at = vec![start, e.last_lba * ss];
    let backup = start + geom.total_sectors * geom.bytes_per_sector;
    if backup % ss == 0 && backup < e.last_lba * ss {
        at.push(backup);
    }
    for off in at {
        let mut s = read_sector(dst, off, ss)?;
        if layout::set_hidden_sectors(&mut s, e.first_lba) {
            write_aligned(dst, off, &s)?;
            if read_sector(dst, off, ss)? != s {
                return Err(format!("verify failed: boot sector at target offset {off}"));
            }
        }
    }
    Ok(())
}

fn read_head(r: &dyn clone::ReadAt, len: u64) -> Result<Vec<u8>, String> {
    let mut b = AlignedBuf::new(len as usize);
    r.read_at(0, b.as_mut())?;
    Ok(b.as_mut().to_vec())
}

/// Conversion and lock state of the volume at a volume GUID path (Win32_EncryptableVolume).
fn bde_state(guid_path: &str) -> Result<bitlocker::VolumeState, String> {
    let out = powershell(&format!(
        "$v = Get-CimInstance -Namespace root/cimv2/Security/MicrosoftVolumeEncryption -ClassName Win32_EncryptableVolume | \
         Where-Object {{ $_.DeviceID.TrimEnd('\\') -eq '{guid_path}' }}; \
         if (-not $v) {{ throw 'no Win32_EncryptableVolume for it' }}; \
         $c = Invoke-CimMethod -InputObject $v -MethodName GetConversionStatus; \
         $l = Invoke-CimMethod -InputObject $v -MethodName GetLockStatus; \
         \"$($c.ConversionStatus)|$($c.EncryptionPercentage)|$($l.LockStatus)\""
    ))
    .map_err(|e| format!("BitLocker state of {guid_path}: {e}"))?;
    bitlocker::VolumeState::parse(out.lines().last().unwrap_or(""))
        .ok_or_else(|| format!("BitLocker state of {guid_path}: unexpected output {out:?}"))
}

/// Source partitions with a BitLocker volume header, named the way manage-bde takes them, with
/// their volume GUID paths.
fn encrypted_partitions(src: &Disk, entries: &[gpt::Entry], ss: u64) -> Result<Vec<(bitlocker::Encrypted, Option<String>)>, String> {
    let mut out = Vec::new();
    for e in entries {
        let offset = e.first_lba * ss;
        if !bitlocker::is_encrypted(&read_sector(src, offset, ss.max(512))?) {
            continue;
        }
        // a drive root ("C:\"), not a folder mount point on some other volume
        let letter = win::volume_label_for(src.number, offset)
            .and_then(|l| l.split(' ').find(|p| p.len() == 3 && p.ends_with(":\\")).map(|p| p[..2].to_string()));
        let guid_path = win::volume_at(src.number, offset)?;
        let volume = match (letter, &guid_path) {
            (Some(l), _) => l,
            (None, Some(g)) => format!("{g}\\"),
            (None, None) => "<volume>".into(),
        };
        out.push((bitlocker::Encrypted { partition: e.index + 1, volume }, guid_path));
    }
    Ok(out)
}

fn cmd_clone(src_no: u32, dst_no: u32, o: Opts) -> Result<(), String> {
    let Opts { apply, vss, verify, grow_c, decrypt, .. } = o;
    if src_no == dst_no {
        return Err("source and target are the same disk".into());
    }
    if json::enabled() && apply && !confirm::yes() {
        return Err("--json with --apply requires --yes (the GUI does the confirmation); nothing was written".into());
    }
    if win::system_disk()? == dst_no {
        return Err(format!("disk {dst_no} holds the running Windows; it cannot be the target"));
    }
    win::enable_backup_privilege(); // to list the snapshots' System Volume Information
    let src = Disk::open(src_no, false)?; // read-only: the source is never written
    let dst = Disk::open(dst_no, apply)?;
    // basic GPT only (no MBR, dynamic or Storage Spaces), and the same logical sector size
    src.check_source()?;
    dst.check_target()?;
    // the target must be truly empty: a Linux/NAS/Storage Spaces disk shows no Windows
    // volumes but still has partition entries worth refusing to overwrite
    let (style, parts) = dst.partition_map().map_err(|e| format!("cannot read the target's partition table: {e}"))?;
    if !parts.is_empty() {
        let name = |s: u32| match s {
            0 => "MBR",
            1 => "GPT",
            2 => "RAW",
            _ => "unknown",
        };
        let list: Vec<String> = parts.iter().map(|(o, l)| format!("{}..{}", gib(*o), gib(o + l))).collect();
        return Err(format!(
            "target disk {dst_no} has a {} partition table ({}); wipe it first (diskpart: select disk {dst_no}, clean)",
            name(style),
            list.join(", ")
        ));
    }
    let ss = src.sector_size as u64;
    support::check_sector_sizes(ss, dst.sector_size as u64)?;

    let hdr = gpt::Header::parse(&read_sector(&src, ss, ss)?).map_err(|e| format!("source GPT: {e}"))?;
    let raw_entries = read_sector(&src, hdr.entries_lba * ss, hdr.entries_bytes().div_ceil(ss) * ss)?;
    let entries = gpt::parse_entries(&raw_entries, &hdr).map_err(|e| format!("source GPT: {e}"))?;
    // where each partition goes on the target: where it is, unless --grow-c moves it
    let placed = if grow_c { grow_layout(src_no, &hdr, &entries, ss, dst.size / ss)? } else { entries.clone() };
    let (target_hdr, target_raw) = gpt::relocate(&hdr, &raw_entries, &placed);
    let target_gpt = gpt::build_target(&target_hdr, &target_raw, ss, dst.size / ss)?;
    let used_end = placed.iter().map(|e| (e.last_lba + 1) * ss).max().unwrap_or(0);

    json::info(&format!(
        "clone disk {src_no} ({}) -> disk {dst_no} ({}), disk GUID {}, {} partitions",
        gib(src.size),
        gib(dst.size),
        hdr.disk_guid,
        entries.len()
    ));
    // a raw copy of a mounted BitLocker volume would be torn: refuse before planning anything,
    // unless --decrypt and every encrypted volume is unlocked and fully encrypted
    let (encrypted, guid_paths): (Vec<_>, Vec<_>) = encrypted_partitions(&src, &entries, ss)?.into_iter().unzip();
    if !encrypted.is_empty() {
        if !decrypt {
            return Err(bitlocker::refusal(&encrypted, src_no, dst_no));
        }
        if !vss {
            return Err("--decrypt reads BitLocker volumes through a VSS snapshot; drop --no-vss".into());
        }
        for (e, g) in encrypted.iter().zip(&guid_paths) {
            let g = g.as_deref().ok_or(format!("partition #{} is BitLocker-encrypted and has no volume", e.partition))?;
            bitlocker::check_decryptable(e, &bde_state(g)?)?;
        }
        if json::enabled() {
            json::warn(&bitlocker::decrypt_warning(&encrypted));
        } else {
            println!("{}", bitlocker::decrypt_warning(&encrypted));
        }
    }
    let (src_id, dst_id) = (src.identity(), dst.identity());
    if json::enabled() {
        // the identities go out in the plan event; the human block still helps on stderr
        eprintln!("{}", src_id.summary("source"));
        eprint!("{}", dst_id.render("target"));
    } else {
        println!("{}", src_id.summary("source"));
        print!("{}", dst_id.render("target"));
    }
    if apply {
        // before the snapshots: aborting at the prompt (even with Ctrl+C) leaves nothing behind
        confirm::gate("ssdclone", &[("source", &src_id), ("target", &dst_id)], &[])?;
    }
    // Plan without snapshots first: that finds the NTFS volumes before any writer is frozen.
    // Then they all go into one snapshot set, frozen at the same instant. (`set` is declared
    // before `plans`, so the snapshot devices are closed before it is released.)
    let mut set = None;
    let mut plans = entries.iter().map(|e| plan_partition(&src, e, ss, &o, None)).collect::<Result<Vec<_>, _>>()?;
    let volumes: Vec<String> = plans.iter().filter_map(|p| p.volume.clone()).collect();
    // the plan event describes the pre-snapshot plan: copy_bytes is an estimate from the
    // live bitmap for VSS partitions (docs/json-protocol.md)
    if json::enabled() {
        json::emit(&plan_event(&src_id, &dst_id, &hdr.disk_guid, &o, &encrypted, &plans, &placed, ss, dst.size.saturating_sub(used_end)));
    }
    if apply && !volumes.is_empty() {
        let s = set.insert(snapshot_set(&volumes, o.strict)?);
        plans = entries.iter().map(|e| plan_partition(&src, e, ss, &o, Some(&*s))).collect::<Result<_, _>>()?;
    }
    for p in &mut plans {
        let e = p.entry.clone();
        let bytes: u64 = p.extents.iter().chain(&p.raw_tail).map(|x| x.len).sum();
        let to = placed.iter().find(|x| x.index == e.index).map_or(p.offset, |x| x.first_lba * ss);
        if to != p.offset {
            // the same copy, written at the new place
            for x in p.extents.iter_mut().chain(&mut p.zero).chain(&mut p.raw_tail) {
                x.dst = x.dst - p.offset + to;
            }
            if let Some((off, _)) = &mut p.tail_fix {
                *off = *off - p.offset + to;
            }
        }
        if json::enabled() {
            continue;
        }
        println!(
            "  #{:<2} {:<6} {:>10} @ {:>10}  {}{}",
            e.index + 1,
            e.ptype.type_name(),
            gib(p.len),
            gib(p.offset),
            p.method,
            if apply { format!(", {} to copy", gib(bytes)) } else { String::new() }
        );
        if !p.left_out.is_empty() {
            println!("        not copied (not frozen by VSS): {}", p.left_out.join(", "));
        }
        if to != p.offset {
            println!("        goes to {} on the target (--grow-c)", gib(to));
        }
    }
    if dst.size > used_end + MIB {
        json::info(&format!("  target has {} unallocated after the last partition (extend a volume after booting)", gib(dst.size - used_end)));
    }
    if !apply {
        if json::enabled() {
            json::emit(&json::dry_run());
        } else {
            println!("dry run: nothing written (add --apply)");
        }
        return Ok(());
    }
    runlog::note(&plans.iter().map(plan_line).collect::<Vec<_>>());

    // 1. invalidate whatever GPT the target had, so a half-done clone is never a valid disk
    let total_lba = dst.size / ss;
    let head = hdr.first_usable.max(34) * ss;
    let tail_len = (1 + hdr.entries_bytes().div_ceil(ss)) * ss;
    write_aligned(&dst, 0, &vec![0u8; head as usize])?;
    write_aligned(&dst, (total_lba * ss) - tail_len, &vec![0u8; tail_len as usize])?;
    dst.refresh();

    // 2. partition contents
    let mut buf = AlignedBuf::new(RUN as usize);
    let mut vbuf = AlignedBuf::new(RUN as usize);
    let t0 = std::time::Instant::now();
    let totals: Vec<u64> = plans.iter().map(|p| p.extents.iter().chain(&p.zero).chain(&p.raw_tail).map(|x| x.len).sum()).collect();
    let overall_total: u64 = totals.iter().sum();
    let mut overall_base = 0u64;
    for (i, p) in plans.iter().enumerate() {
        let label = format!("#{}", p.entry.index + 1);
        let pnum = p.entry.index + 1;
        let part_total = totals[i];
        let t = std::time::Instant::now();
        let mut last_emit: Option<std::time::Instant> = None;
        let mut prog = |done: u64| {
            if json::enabled() {
                // ~4 progress events per second per the protocol, plus the final 100 % one
                if done == part_total || last_emit.map_or(true, |x| x.elapsed().as_millis() >= 250) {
                    last_emit = Some(std::time::Instant::now());
                    let rate = (done as f64 / t.elapsed().as_secs_f64().max(0.001)) as u64;
                    json::emit(&json::clone_progress(pnum, done, part_total, overall_base + done, overall_total, rate));
                }
            } else {
                let rate = done as f64 / MIB as f64 / t.elapsed().as_secs_f64().max(0.001);
                eprint!("\r  {label}: {} copied, {rate:.0} MiB/s   ", gib(done));
            }
        };
        let mut parts: Vec<(&dyn clone::ReadAt, &[Extent])> = Vec::new();
        if let Src::Snap(s) = &p.src {
            parts.push((s, &p.extents));
        }
        parts.push((&clone::Zeros, &p.zero));
        parts.push((&src, &p.raw_tail));
        let mut done = 0;
        for (from, extents) in parts {
            let base = done;
            done += clone::copy_extents(from, &dst, extents, buf.as_mut(), vbuf.as_mut(), verify, &mut |n| prog(base + n))?;
        }
        if let Some((off, data)) = &p.tail_fix {
            write_aligned(&dst, *off, data)?;
            if verify && read_sector(&dst, *off, data.len() as u64)? != *data {
                return Err(format!("verify failed: {} bytes at target offset {off}", data.len()));
            }
        }
        if json::enabled() {
            json::emit(&json::partition_done(pnum, verify));
        } else {
            eprintln!("\r  {label}: done{}                              ", if verify { ", verified" } else { "" });
        }
        overall_base += part_total;
    }
    drop(plans); // close the snapshot devices
    if let Some(s) = set {
        // A copy backup, so BackupComplete leaves the writers' backup history and logs alone. The
        // data is already copied: a failure here is only reported. The release deletes the snapshots.
        match s.complete() {
            Ok(writers) => writers.iter().filter(|w| !w.ok()).for_each(|w| json::warn(&format!("VSS writer {w}"))),
            Err(e) => json::warn(&e),
        }
    }
    for (e, to) in entries.iter().zip(&placed) {
        if e.first_lba != to.first_lba {
            fix_hidden_sectors(&dst, to, ss)?;
        }
    }

    // 3. GPT (backup, primary, protective MBR), then check it reads back valid
    for (off, data) in &target_gpt {
        write_aligned(&dst, *off, data)?;
    }
    dst.refresh();
    let primary = gpt::Header::parse(&read_sector(&dst, ss, ss)?)?;
    let backup = gpt::Header::parse(&read_sector(&dst, primary.alt_lba * ss, ss)?)?;
    let back_entries = read_sector(&dst, backup.entries_lba * ss, hdr.entries_bytes().div_ceil(ss) * ss)?;
    if gpt::parse_entries(&back_entries, &backup)? != placed || primary.disk_guid != hdr.disk_guid {
        return Err("target GPT read-back mismatch".into());
    }
    if json::enabled() {
        if !encrypted.is_empty() {
            json::warn(&bitlocker::decrypt_warning(&encrypted));
        }
        let extend_c = (placed != entries).then_some("Resize-Partition -DriveLetter C -Size (Get-PartitionSupportedSize -DriveLetter C).SizeMax");
        json::emit(&json::clone_done(t0.elapsed().as_secs(), placed != entries, extend_c, !encrypted.is_empty()));
    } else {
        println!(
            "done in {:.0}s. Target has the same disk GUID as the source: Windows keeps it offline while both \
             are attached. Shut down, remove/swap the source disk, and boot from the target.",
            t0.elapsed().as_secs_f64()
        );
        if placed != entries {
            println!(
                "After booting from the target, extend C: into the free space after it (elevated PowerShell):\n  \
                 Resize-Partition -DriveLetter C -Size (Get-PartitionSupportedSize -DriveLetter C).SizeMax\n\
                 (or diskpart: select volume C, extend)"
            );
        }
        if !encrypted.is_empty() {
            println!("{}", bitlocker::decrypt_warning(&encrypted));
        }
    }
    Ok(())
}

/// The `plan` event: source/target identities, the flags, encrypted volumes and the
/// per-partition plan. `copy_bytes` is the live-bitmap estimate for VSS partitions and the
/// exact extent sum for raw ones (null when the bitmap could not be read).
fn plan_event(
    src_id: &confirm::DiskIdentity,
    dst_id: &confirm::DiskIdentity,
    disk_guid: &partmove::guid::Guid,
    o: &Opts,
    encrypted: &[bitlocker::Encrypted],
    plans: &[PartPlan],
    placed: &[gpt::Entry],
    ss: u64,
    unallocated_after: u64,
) -> json::Obj {
    let parts: Vec<json::ClonePart> = plans
        .iter()
        .map(|p| {
            let method_kind = match p.method {
                VIA_VSS => "vss",
                VIA_VSS_DECRYPTED => "vss_decrypted",
                _ => "raw",
            };
            json::ClonePart {
                index: p.entry.index + 1,
                ptype: p.entry.ptype,
                length: p.len,
                offset: p.offset,
                target_offset: placed.iter().find(|x| x.index == p.entry.index).map_or(p.offset, |x| x.first_lba * ss),
                method: p.method.to_string(),
                method_kind,
                copy_bytes: if method_kind == "raw" { Some(p.raw_tail.iter().map(|x| x.len).sum()) } else { p.est },
                left_out: p.left_out.clone(),
            }
        })
        .collect();
    let enc: Vec<(u32, String, Vec<String>)> = encrypted
        .iter()
        .map(|e| {
            let letters = (e.volume.len() == 2 && e.volume.ends_with(':')).then(|| vec![e.volume.clone()]).unwrap_or_default();
            (e.partition, e.volume.clone(), letters)
        })
        .collect();
    json::clone_plan(src_id, dst_id, disk_guid, o.grow_c, o.decrypt, o.vss, o.verify, &enc, &parts, unallocated_after, o.apply)
}

/// One partition's plan for the run log.
fn plan_line(p: &PartPlan) -> String {
    let bytes: u64 = p.extents.iter().chain(&p.raw_tail).map(|x| x.len).sum();
    let mut s = format!(
        "plan: #{} {} {} @ {}, {}, {} to copy",
        p.entry.index + 1,
        p.entry.ptype.type_name(),
        gib(p.len),
        gib(p.offset),
        p.method,
        gib(bytes)
    );
    if !p.left_out.is_empty() {
        s += &format!("; not copied: {}", p.left_out.join(", "));
    }
    s
}
