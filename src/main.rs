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

mod win;

use partmove::engine::{self, Dev, Journal, JournalStore};
use partmove::support::{self, PartType, Style};
use partmove::{bitlocker, confirm, json, runlog};
use std::path::{Path, PathBuf};
use std::process::exit;
use win::Disk;
use windows_sys::Win32::System::Ioctl::{PARTITION_STYLE_GPT, PARTITION_STYLE_MBR, PARTITION_STYLE_RAW};

const MIB: u64 = 1 << 20;

struct FileJournal<'a>(&'a Path);

impl JournalStore for FileJournal<'_> {
    fn save(&mut self, j: &Journal) -> Result<(), String> {
        use std::io::Write;
        // append ".tmp" (never with_extension: a journal named *.tmp would be the same
        // path, and create() would truncate the live journal)
        let mut tmp = self.0.to_path_buf().into_os_string();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        {
            let mut f = std::fs::File::create(&tmp).map_err(|e| format!("journal write: {e}"))?;
            f.write_all(j.to_text().as_bytes()).map_err(|e| format!("journal write: {e}"))?;
            f.sync_all().map_err(|e| format!("journal sync: {e}"))?;
        }
        // the rename must be durable too: a plain rename can be lost by a power failure,
        // rolling the on-disk journal back to an older state than the copy reached
        win::rename_durable(&tmp, self.0)
    }

    fn remove(&mut self) -> Result<(), String> {
        std::fs::remove_file(self.0).map_err(|e| format!("remove journal: {e}"))
    }
}

struct Opts {
    apply: bool,
    allow_system_disk: bool,
    journal: PathBuf,
    crash_after: Option<u64>,
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args = confirm::init(args).unwrap_or_else(|e| {
        eprintln!("error: {e}");
        exit(2)
    });
    let doc = matches!(args.first().map(String::as_str), Some("disks" | "list" | "journal"));
    let r = match args.first().map(String::as_str) {
        Some("disks") if args.len() == 1 => cmd_disks(),
        Some("list") if args.len() == 2 => args[1].parse().map_err(|_| "bad disk number".into()).and_then(cmd_list),
        Some("journal") => cmd_journal(&args[1..]),
        Some("move") => cmd_move(&args[1..]),
        Some("resume") => cmd_resume(&args[1..]),
        _ => {
            eprintln!(
                "usage:\n  partmove disks [--json]\n  partmove list <disk#> [--json]\n  \
                 partmove journal [--journal <file>] [--json]\n  \
                 partmove move <disk#> <partition#> (--to <offset> | --by <+/-size>) \
                 [--journal <file>] [--apply] [--allow-system-disk] [--json] [--yes] [--log <file>]\n  \
                 partmove resume [--journal <file>] [--apply] [--allow-system-disk] [--json] [--yes] [--log <file>]\n\
                 sizes: bytes or with K/M/G/T suffix (binary). Dry run unless --apply.\n\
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
        Ok(()) => {}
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
    let mut o = Opts { apply: false, allow_system_disk: false, journal: PathBuf::from("partmove.journal"), crash_after: None };
    let mut kv = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--apply" => o.apply = true,
            "--allow-system-disk" => o.allow_system_disk = true,
            k @ ("--journal" | "--to" | "--by" | "--crash-after") => {
                let v = args.get(i + 1).ok_or(format!("{k} needs a value"))?.clone();
                match k {
                    "--journal" => o.journal = PathBuf::from(v),
                    "--crash-after" => o.crash_after = Some(v.parse().map_err(|_| "bad --crash-after")?),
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

fn mib(v: u64) -> String {
    format!("{:.1} MiB", v as f64 / MIB as f64)
}

fn gib(v: u64) -> String {
    format!("{:.2} GiB", v as f64 / (1u64 << 30) as f64)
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
        match Disk::open_if_exists(n)? {
            Some(d) => {
                let id = d.identity();
                println!("{}", id.summary("disk"));
                for p in &id.parts {
                    println!("    #{:<3} {:<8} {:>11} @ {:>11}  {}", p.number, p.kind, mib(p.length), mib(p.start), p.mount);
                }
            }
            None => {}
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
        info.parts = l.parts.iter().map(|p| describe_part(d, p, vols)).collect();
    }
    info
}

/// One partition for the disk object: its BitLocker header (first sector read, no
/// PowerShell) and the Windows volume covering it, when there is one.
fn describe_part(d: &Disk, p: &win::RawPart, vols: &[win::Volume]) -> json::PartInfo {
    let boot = {
        let mut b = vec![0u8; 512];
        Dev::read_at(d, p.start, &mut b).ok().map(|_| b)
    };
    let volume = win::find_volume(vols, d.number, p.start).map(|v| {
        let (label, fs) = win::volume_info(&v.dev).unwrap_or_default();
        let (capacity, free) = win::volume_space(&v.dev).map_or((None, None), |(t, f)| (Some(t), Some(f)));
        json::VolInfo { path: format!("{}\\", v.dev), letters: win::volume_letters(&v.dev), label, fs, capacity, free }
    });
    json::PartInfo {
        number: p.number,
        ptype: p.ptype,
        id: p.id,
        name: p.name.clone(),
        start: p.start,
        length: p.length,
        bitlocker: boot.map(|b| bitlocker::is_encrypted(&b)),
        volume,
    }
}

/// `journal`: is there an interrupted move in the journal file?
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
                mib(j.length)
            ),
            (None, Some(e)) => println!("journal {} does not parse: {e}", o.journal.display()),
            (None, None) => println!("no journal at {}", o.journal.display()),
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
    let mut parts = l.parts.clone();
    parts.sort_by_key(|p| p.start);
    let mut cursor = l.usable_start;
    for p in &parts {
        if p.start > cursor + MIB {
            println!("        free   {:>12} .. {:>12}  ({})", mib(cursor), mib(p.start), mib(p.start - cursor));
        }
        println!(
            "  #{:<3} {:<6} {:>12} .. {:>12}  ({})  {}{}",
            p.number,
            p.ptype.type_name(),
            mib(p.start),
            mib(p.start + p.length),
            mib(p.length),
            p.id,
            win::volume_label_for(disk, p.start).map(|v| format!("  {v}")).unwrap_or_default()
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
    if json::enabled() {
        json::emit(&json::move_plan(disk, Some(pnum), &p.id, &p.ptype, p.start, new_start, p.length, j.chunk, new_start % MIB == 0, &id, None));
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
    drop(d);
    run(j, &o)
}

fn cmd_resume(args: &[String]) -> Result<(), String> {
    let (o, _) = parse_opts(args)?;
    if json::enabled() && o.apply && !confirm::yes() {
        return Err("--json with --apply requires --yes (the GUI does the confirmation); nothing was written".into());
    }
    let text = std::fs::read_to_string(&o.journal).map_err(|e| format!("{}: {e}", o.journal.display()))?;
    let j = Journal::from_text(&text)?;
    check_system_disk(j.disk, &o)?;
    let plan = format!("resume: disk {} partition {} phase={:?} done={}/{}", j.disk, j.part_id, j.phase, mib(j.done), mib(j.length));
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

fn check_system_disk(disk: u32, o: &Opts) -> Result<(), String> {
    // fail closed: when we cannot tell which disk the OS is on, do not guess
    if win::system_disk()? == disk && !o.allow_system_disk {
        return Err(format!("disk {disk} holds the running Windows; refusing without --allow-system-disk"));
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
