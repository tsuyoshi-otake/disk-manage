//! Host check of the VSS requester in src/vss.rs. Elevated:
//!   cargo run --release --example vss_probe -- <volume>... [--autorecovery] [--file <path>] [--hold <seconds>]
//! Snapshots the volumes (drive letters like X: or volume GUID paths) as one set and prints the
//! writer states. Then, for each snapshot device: reads its NTFS bitmap and boot sector (compared
//! with the live volume's) and, with --file, says whether that file (relative to the volume root)
//! is in the snapshot. --hold keeps the set that long first (for vssadmin list shadows, or to kill
//! the process and watch VSS delete the snapshots). Ends with BackupComplete.
//! --autorecovery: plain VSS_CTX_BACKUP instead of ssdclone's context, for comparison.

#[path = "../src/win.rs"]
mod win;
#[path = "../src/vss.rs"]
mod vss;

use partmove::clone::ReadAt;
use win::{AlignedBuf, RawVol};

fn main() {
    if let Err(e) = run() {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let mut volumes = Vec::new();
    let (mut context, mut file, mut hold) = (vss::CONTEXT, None, 0);
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--autorecovery" => context = 0, // VSS_CTX_BACKUP
            "--file" => file = args.next(),
            "--hold" => hold = args.next().and_then(|s| s.parse().ok()).ok_or("--hold <seconds>")?,
            v => volumes.push(v.trim_end_matches('\\').to_string()),
        }
    }
    if volumes.is_empty() {
        return Err("usage: vss_probe <volume>... [--autorecovery] [--file <path>] [--hold <seconds>]".into());
    }
    win::enable_backup_privilege();
    let t = std::time::Instant::now();
    let set = vss::SnapshotSet::create(&volumes, context)?;
    println!("snapshot set {{{}}}, context {context:#x}, {:.1}s; writers after DoSnapshotSet:", set.id, t.elapsed().as_secs_f64());
    for w in &set.writers {
        println!("  {}{w}", if w.ok() { "" } else { "FAILED " });
    }
    for (v, dev) in &set.snapshots {
        println!("{v} -> {dev}");
        let snap = RawVol::open(dev)?;
        let (bitmap, clusters) = snap.bitmap()?;
        let used: u64 = bitmap.iter().map(|b| b.count_ones() as u64).sum();
        let (mut a, mut b) = (AlignedBuf::new(4096), AlignedBuf::new(4096));
        snap.read_at(0, a.as_mut())?;
        let live = if v.starts_with(r"\\?\") { v.clone() } else { format!(r"\\.\{v}") };
        RawVol::open(&live)?.read_at(0, b.as_mut())?;
        let (a, b) = (&a.as_mut()[..512], &b.as_mut()[..512]);
        println!(
            "  bitmap {clusters} clusters, {used} in use; boot sector {:?}, {} the live volume's",
            String::from_utf8_lossy(&a[3..11]),
            if a == b { "same as" } else { "DIFFERS from" }
        );
        if let Some(f) = &file {
            match win::file_runs(&format!("{dev}\\{f}"))? {
                Some(runs) => println!("  {f}: present ({} runs)", runs.len()),
                None => println!("  {f}: missing"),
            }
        }
    }
    if hold > 0 {
        println!("holding the set for {hold}s (pid {})", std::process::id());
        std::thread::sleep(std::time::Duration::from_secs(hold));
    }
    let writers = set.complete()?;
    println!("after BackupComplete:");
    for w in &writers {
        println!("  {}{w}", if w.ok() { "" } else { "FAILED " });
    }
    Ok(())
}
