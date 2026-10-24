//! ssdclone: clone a GPT disk (typically the running Windows system disk) to another disk.
//!
//! - true clone: disk GUID, partition GUIDs, offsets and attributes are kept, so BCD and
//!   MountedDevices keep pointing at the right partitions; swap the disks and boot.
//! - the source is opened read-only; a failed or interrupted clone is simply re-run.
//! - NTFS volumes are read from a VSS snapshot (crash-consistent, like a sudden power-off)
//!   and only allocated clusters are copied; other partitions (ESP, MSR) are copied raw.
//!   Files the snapshot does not freeze (VSS store, paging files) are left out, see
//!   `unstable_files`.
//! - the target GPT is rebuilt for the target's size (backup header at its end) and written
//!   last; everything copied is read back and compared unless --no-verify.
//! - --grow-c writes the partitions after C: at the end of a larger target instead (same
//!   GUIDs, sizes and order; `layout::grow_after`), so C: can be extended after the swap.

#[path = "../win.rs"]
mod win;

use partmove::clone::{self, Extent, NtfsGeom};
use partmove::engine::Dev;
use partmove::gpt;
use partmove::support;
use partmove::layout;
use std::process::{exit, Command};
use win::{AlignedBuf, Disk, RawVol};

const MIB: u64 = 1 << 20;
const RUN: u64 = 4 * MIB;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |f: &str| args.iter().any(|a| a == f);
    let pos: Vec<&String> = args.iter().filter(|a| !a.starts_with("--")).collect();
    let r = match pos.first().map(|s| s.as_str()) {
        Some("clone") if pos.len() == 3 => match (pos[1].parse(), pos[2].parse()) {
            (Ok(s), Ok(d)) => cmd_clone(s, d, flag("--apply"), !flag("--no-vss"), !flag("--no-verify"), flag("--grow-c")),
            _ => Err("bad disk number".into()),
        },
        _ => {
            eprintln!(
                "usage:\n  ssdclone clone <src disk#> <dst disk#> [--apply] [--no-vss] [--no-verify] [--grow-c]\n\
                 Dry run unless --apply. The target must have no volumes (diskpart: clean).\n\
                 --grow-c: on a larger target, move the partitions after C: to its end, so C: can be extended."
            );
            exit(2);
        }
    };
    if let Err(e) = r {
        eprintln!("error: {e}");
        exit(1);
    }
}

fn gib(v: u64) -> String {
    format!("{:.2} GiB", v as f64 / (1u64 << 30) as f64)
}

/// Run a PowerShell snippet, preferring PowerShell 7.
fn powershell(script: &str) -> Result<String, String> {
    let mut last = String::new();
    for exe in ["pwsh", "powershell"] {
        match Command::new(exe).args(["-NoProfile", "-NonInteractive", "-Command", script]).output() {
            Ok(o) if o.status.success() => return Ok(String::from_utf8_lossy(&o.stdout).trim().to_string()),
            Ok(o) => last = format!("{exe}: {}", String::from_utf8_lossy(&o.stderr).trim()),
            Err(e) => last = format!("{exe}: {e}"),
        }
    }
    Err(last)
}

/// A VSS snapshot of one volume; deleted on drop.
struct Snapshot {
    id: String,
    /// \\?\GLOBALROOT\Device\HarddiskVolumeShadowCopyN
    dev: String,
    vol: RawVol,
}

impl Snapshot {
    fn create(volume: &str) -> Result<Snapshot, String> {
        let out = powershell(&format!(
            "$r = Invoke-CimMethod -ClassName Win32_ShadowCopy -MethodName Create \
             -Arguments @{{Volume='{volume}\\'; Context='ClientAccessible'}}; \
             if ($r.ReturnValue -ne 0) {{ throw \"Win32_ShadowCopy.Create returned $($r.ReturnValue)\" }}; \
             $s = Get-CimInstance Win32_ShadowCopy | Where-Object ID -eq $r.ShadowID; \
             \"$($s.ID)|$($s.DeviceObject)\""
        ))
        .map_err(|e| format!("VSS snapshot of {volume}: {e}"))?;
        let (id, dev) = out.lines().last().unwrap_or("").split_once('|').ok_or(format!("unexpected VSS output: {out}"))?;
        let snap = Snapshot { id: id.to_string(), dev: dev.to_string(), vol: RawVol::open(dev)? };
        Ok(snap)
    }
}

impl Drop for Snapshot {
    fn drop(&mut self) {
        let r = powershell(&format!(
            "Get-CimInstance Win32_ShadowCopy | Where-Object ID -eq '{}' | Remove-CimInstance",
            self.id
        ));
        if let Err(e) = r {
            eprintln!("warning: could not delete snapshot {}: {e}", self.id);
        }
    }
}

enum Src {
    Disk,
    Snap(Snapshot),
}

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
    /// what `unstable_files` left out, for the plan output
    left_out: Vec<String>,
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

fn plan_partition(src: &Disk, e: &gpt::Entry, ss: u64, apply: bool, vss: bool) -> Result<PartPlan, String> {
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
        left_out: Vec::new(),
    };
    let boot = read_sector(src, offset, ss.max(512))?;
    if boot.get(3..11) == Some(b"-FVE-FS-") {
        // a raw copy of a mounted BitLocker volume would be torn, and a snapshot is plaintext
        return Err(format!(
            "partition #{} is BitLocker-encrypted: turn BitLocker off for it first (manage-bde -off)",
            e.index + 1
        ));
    }
    let mounted = win::volume_at(src.number, offset);
    let Some(geom) = NtfsGeom::parse(&boot) else {
        return Ok(raw(if mounted.is_some() { "raw (mounted, not NTFS: copied live)" } else { "raw" }));
    };
    let Some(volume) = mounted.filter(|_| vss) else {
        return Ok(raw("raw (NTFS, no snapshot)"));
    };
    if !apply {
        return Ok(PartPlan { method: "NTFS via VSS, allocated clusters", ..raw("") });
    }
    let snap = Snapshot::create(&volume)?;
    let (mut bitmap, clusters) = snap.vol.bitmap()?;
    if clusters > geom.clusters() || clusters * geom.cluster_size > len {
        return Err(format!("{volume}: bitmap covers {clusters} clusters, boot sector says {}", geom.clusters()));
    }
    let mut zero_map = vec![0u8; bitmap.len()];
    let mut left_out = Vec::new();
    for (name, runs, zero) in unstable_files(&snap.dev)? {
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
    Ok(PartPlan {
        entry: e.clone(),
        offset,
        len,
        method: "NTFS via VSS, allocated clusters",
        src: Src::Snap(snap),
        extents: extents_of(&bitmap),
        zero: extents_of(&zero_map),
        raw_tail: whole(offset + tail, len - tail),
        left_out,
    })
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
        (Some(a), Some(b)) if a != b => println!(
            "--grow-c: the partitions after C: (#{}) move {} towards the end; {} free right after C:",
            c.index + 1,
            gib((b - a) * ss),
            gib(free * ss)
        ),
        _ => println!("--grow-c: nothing to move (target not larger, or C: is last); {} free right after C:", gib(free * ss)),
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

fn cmd_clone(src_no: u32, dst_no: u32, apply: bool, vss: bool, verify: bool, grow_c: bool) -> Result<(), String> {
    if src_no == dst_no {
        return Err("source and target are the same disk".into());
    }
    if win::system_disk() == Some(dst_no) {
        return Err(format!("disk {dst_no} holds the running Windows; it cannot be the target"));
    }
    let busy: Vec<String> = win::volumes().into_iter().filter(|(_, d, _)| *d == dst_no).map(|(v, ..)| v).collect();
    if !busy.is_empty() {
        return Err(format!("target disk {dst_no} has volumes ({}); wipe it first (diskpart: select disk {dst_no}, clean)", busy.join(", ")));
    }
    win::enable_backup_privilege(); // to list the snapshots' System Volume Information
    let src = Disk::open(src_no, false)?; // read-only: the source is never written
    let dst = Disk::open(dst_no, apply)?;
    // basic GPT only (no MBR, dynamic or Storage Spaces), and the same logical sector size
    src.check_source()?;
    dst.check_target()?;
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

    println!(
        "clone disk {src_no} ({}) -> disk {dst_no} ({}), disk GUID {}, {} partitions",
        gib(src.size),
        gib(dst.size),
        hdr.disk_guid,
        entries.len()
    );
    let mut plans = Vec::new();
    for e in &entries {
        let mut p = plan_partition(&src, e, ss, apply, vss)?;
        let bytes: u64 = p.extents.iter().chain(&p.raw_tail).map(|x| x.len).sum();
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
        let to = placed.iter().find(|x| x.index == e.index).map_or(p.offset, |x| x.first_lba * ss);
        if to != p.offset {
            // the same copy, written at the new place
            for x in p.extents.iter_mut().chain(&mut p.zero).chain(&mut p.raw_tail) {
                x.dst = x.dst - p.offset + to;
            }
            println!("        goes to {} on the target (--grow-c)", gib(to));
        }
        plans.push(p);
    }
    if dst.size > used_end + MIB {
        println!("  target has {} unallocated after the last partition (extend a volume after booting)", gib(dst.size - used_end));
    }
    if !apply {
        println!("dry run: nothing written (add --apply)");
        return Ok(());
    }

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
    for p in &plans {
        let label = format!("#{}", p.entry.index + 1);
        let t = std::time::Instant::now();
        let prog = |done: u64| {
            let rate = done as f64 / MIB as f64 / t.elapsed().as_secs_f64().max(0.001);
            eprint!("\r  {label}: {} copied, {rate:.0} MiB/s   ", gib(done));
        };
        let mut parts: Vec<(&dyn clone::ReadAt, &[Extent])> = Vec::new();
        if let Src::Snap(s) = &p.src {
            parts.push((&s.vol, &p.extents));
        }
        parts.push((&clone::Zeros, &p.zero));
        parts.push((&src, &p.raw_tail));
        let mut done = 0;
        for (from, extents) in parts {
            let base = done;
            done += clone::copy_extents(from, &dst, extents, buf.as_mut(), vbuf.as_mut(), verify, &mut |n| prog(base + n))?;
        }
        eprintln!("\r  {label}: done{}                              ", if verify { ", verified" } else { "" });
    }
    drop(plans); // delete snapshots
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
    Ok(())
}
