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
use partmove::{confirm, runlog};
use std::path::{Path, PathBuf};
use std::process::exit;
use win::Disk;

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
    let r = match args.first().map(String::as_str) {
        Some("list") if args.len() == 2 => args[1].parse().map_err(|_| "bad disk number".into()).and_then(cmd_list),
        Some("move") => cmd_move(&args[1..]),
        Some("resume") => cmd_resume(&args[1..]),
        _ => {
            eprintln!(
                "usage:\n  partmove list <disk#>\n  partmove move <disk#> <partition#> (--to <offset> | --by <+/-size>) \
                 [--journal <file>] [--apply] [--allow-system-disk] [--yes] [--log <file>]\n  \
                 partmove resume [--journal <file>] [--apply] [--allow-system-disk] [--yes] [--log <file>]\n\
                 sizes: bytes or with K/M/G/T suffix (binary). Dry run unless --apply.\n\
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

fn cmd_list(disk: u32) -> Result<(), String> {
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

fn cmd_move(args: &[String]) -> Result<(), String> {
    let (o, kv) = parse_opts(args)?;
    let pos: Vec<&String> = kv.iter().filter(|(k, _)| k.is_empty()).map(|(_, v)| v).collect();
    if pos.len() != 2 {
        return Err("need <disk#> <partition#>".into());
    }
    let disk: u32 = pos[0].parse().map_err(|_| "bad disk number")?;
    let pnum: u32 = pos[1].parse().map_err(|_| "bad partition number")?;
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
        eprintln!("warning: target {new_start} is not 1 MiB aligned");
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
    println!("{plan}");
    let id = d.identity();
    print!("{}", id.render("target"));
    if !o.apply {
        println!("dry run: nothing written (add --apply)");
        return Ok(());
    }
    confirm::gate("partmove", &[("target", &id)], &[plan])?;
    drop(d);
    run(j, &o)
}

fn cmd_resume(args: &[String]) -> Result<(), String> {
    let (o, _) = parse_opts(args)?;
    let text = std::fs::read_to_string(&o.journal).map_err(|e| format!("{}: {e}", o.journal.display()))?;
    let j = Journal::from_text(&text)?;
    check_system_disk(j.disk, &o)?;
    let plan = format!("resume: disk {} partition {} phase={:?} done={}/{}", j.disk, j.part_id, j.phase, mib(j.done), mib(j.length));
    println!("{plan}");
    let id = Disk::open(j.disk, false)?.identity();
    print!("{}", id.render("target"));
    if !o.apply {
        println!("dry run: nothing written (add --apply)");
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
    let mut progress = |done: u64, len: u64| {
        let pct = done * 100 / len;
        if pct != last_pct {
            last_pct = pct;
            let rate = done as f64 / MIB as f64 / t0.elapsed().as_secs_f64().max(0.001);
            eprint!("\rcopy {pct:>3}%  {}  {rate:.0} MiB/s   ", mib(done));
        }
    };
    engine::run(&d, &mut FileJournal(&o.journal), j, o.crash_after, &mut progress)?;
    eprintln!();
    println!("done: partition now at {}", mib(new_start));
    Ok(())
}
