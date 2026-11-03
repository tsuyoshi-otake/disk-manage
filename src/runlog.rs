//! Append-only record of every `--apply` run: when, which version, the command line, the disks,
//! the plan, how it was confirmed and how it ended. A run that cannot write its start record
//! does not write the disk either; later records are best effort.
//!
//! One record:
//! ```text
//! ==== 2026-10-24T06:30:12Z partmove 0.1.0, pid 4242
//! command: partmove.exe move 2 3 --by 600M --apply --yes
//! target disk 2: Msft Virtual Disk (rev 1.0)
//!   ...
//! plan: disk 2 partition #3 ...
//! confirmed: --yes
//! 2026-10-24T06:31:02Z result: ok (50 s)
//! ```
//! A record without a result line is a run that was killed or crashed.

use crate::confirm::DiskIdentity;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// The log of the run in progress, set by `begin`.
static ACTIVE: Mutex<Option<(PathBuf, Instant)>> = Mutex::new(None);

/// How a *fresh* log file is created, when the binary sets one. On Windows it
/// is `win::create_append`: the file is born with the SYSTEM/Administrators
/// descriptor and owner BA — a plain create would leave an admin's log owned
/// by their user SID where the host's default-owner policy says "object
/// creator" (EnableLUA=0), and schedule run's trust check would then refuse.
type FileMaker = fn(&Path) -> std::io::Result<std::fs::File>;
static CREATOR: Mutex<Option<FileMaker>> = Mutex::new(None);

/// Install the fresh-file creator (the partmove binary installs the secure
/// Windows one; tests and other callers keep plain OpenOptions).
pub fn set_creator(f: FileMaker) {
    *CREATOR.lock().unwrap_or_else(|e| e.into_inner()) = Some(f);
}

/// `%ProgramData%\disk-manage\logs\<tool>.log`
pub fn default_path(tool: &str) -> PathBuf {
    let base = std::env::var_os("ProgramData").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
    base.join("disk-manage").join("logs").join(format!("{tool}.log"))
}

fn append(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    let creator = *CREATOR.lock().unwrap_or_else(|e| e.into_inner());
    let mut f = match creator {
        Some(make) => make(path)?,
        None => std::fs::OpenOptions::new().create(true).append(true).open(path)?,
    };
    f.write_all(text.as_bytes())?;
    // the start record must survive a crash of the run it describes
    f.sync_all()
}

/// Write the start record; `note` and `finish` then append to the same file.
pub fn begin(path: &Path, record: &str) -> Result<(), String> {
    append(path, record).map_err(|e| format!("run log {}: {e} (choose another file with --log); nothing was written", path.display()))?;
    *ACTIVE.lock().unwrap_or_else(|e| e.into_inner()) = Some((path.to_path_buf(), Instant::now()));
    Ok(())
}

/// Append lines to the run in progress, if any.
pub fn note(lines: &[String]) {
    let guard = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((path, _)) = guard.as_ref() {
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        if let Err(e) = append(path, &text) {
            eprintln!("warning: run log {}: {e}", path.display());
        }
    }
}

/// Close the record of the run in progress, if any, with its outcome.
pub fn finish(r: &Result<(), String>) {
    let Some((path, t0)) = ACTIVE.lock().unwrap_or_else(|e| e.into_inner()).take() else {
        return;
    };
    let secs = t0.elapsed().as_secs();
    let line = match r {
        Ok(()) => format!("{} result: ok ({secs} s)\n\n", utc_now()),
        Err(e) => format!("{} result: error after {secs} s: {e}\n\n", utc_now()),
    };
    if let Err(e) = append(&path, &line) {
        eprintln!("warning: run log {}: {e}", path.display());
    }
}

pub fn start_record(tool: &str, version: &str, argv: &[String], disks: &[(&str, &DiskIdentity)], plan: &[String]) -> String {
    let mut s = format!("==== {} {tool} {version}, pid {}\n", utc_now(), std::process::id());
    s += &format!("command: {}\n", command_line(argv));
    for (role, d) in disks {
        s += &d.render(role);
    }
    for l in plan {
        s += &format!("{l}\n");
    }
    s
}

/// The arguments as one line, quoting those that need it.
pub fn command_line(argv: &[String]) -> String {
    argv.iter()
        .map(|a| {
            if a.is_empty() || a.contains(|c: char| c.is_whitespace() || c == '"') {
                format!("\"{}\"", a.replace('"', "\\\""))
            } else {
                a.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn utc_now() -> String {
    utc(SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0))
}

/// Seconds since the Unix epoch as ISO 8601 UTC (`2026-10-24T06:30:12Z`).
pub fn utc(secs: u64) -> String {
    // days to civil date, from Howard Hinnant's chrono-compatible algorithms
    let z = (secs / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let t = secs % 86_400;
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z", t / 3600, t / 60 % 60, t % 60)
}
