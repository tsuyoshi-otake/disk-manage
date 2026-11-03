//! `partmove schedule`: the pure half of scheduled backups — the definition file's
//! `kind=schedule` format and strict validation, the task XML, the next-run time, the
//! image-chain build, the full/incremental decision and the retention selection.
//! Nothing here touches Win32; main.rs/win.rs supply the disks, files and clock.
//!
//! A definition lives in `%ProgramData%\disk-manage\schedules\<name>.txt`:
//! ```text
//! kind=schedule
//! version=1
//! name=data-nightly
//! disk_guid={...}
//! part_guid={...}
//! dir=D:\backups
//! dest_volume=\\?\Volume{...}
//! dest_key=<SHA-256 hex of the key file add left in dir>
//! every=weekly:mon,fri
//! at=03:30
//! full_every=7
//! keep_chains=2
//! compress=1
//! created=1746034800
//! ```
//! The task runs `partmove schedule run <name> --apply --yes` as SYSTEM, so the
//! definition's directory and the file itself are ACL-checked before anything is
//! trusted (win.rs) — a schedule an unprivileged user could have edited is a way to
//! make SYSTEM image any partition.

use crate::guid::Guid;
use crate::image::{self, Image};
use std::collections::HashSet;

pub const VERSION: u32 = 1;
pub const DEF_FULL_EVERY: u64 = 7;
pub const DEF_KEEP: u64 = 2;

// ---- name / file naming ----

/// `[A-Za-z0-9_-]{1,32}` — a definition name doubles as the task-name and
/// image-file prefix, so it stays inside every syntax that embeds it.
pub fn valid_name(s: &str) -> bool {
    !s.is_empty() && s.len() <= 32 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// The Task Scheduler name `schtasks` is given.
pub fn task_name(name: &str) -> String {
    format!("\\disk-manage\\backup-{name}")
}

/// The destination key's file name in `dir`. It never matches the image
/// pattern (no `.pmimg`), and a prefix twin's (`data-x.dest-key`) is its own.
pub fn key_file(name: &str) -> String {
    format!("{name}.dest-key")
}

/// The destination key's length: 32 bytes from the system CSPRNG.
pub const KEY_LEN: usize = 32;

/// What a definition records of the key: its SHA-256, lowercase hex.
pub fn key_hash(key: &[u8]) -> String {
    use std::fmt::Write;
    crate::preos::sha256(key).iter().fold(String::with_capacity(64), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

fn valid_key_hash(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `file` starts with `<name>-` (case-insensitive, like the file system); the
/// rest is returned for the pattern match.
fn strip_name<'a>(name: &str, file: &'a str) -> Option<&'a str> {
    if file.len() > name.len() + 1
        && file.as_bytes()[..name.len()].eq_ignore_ascii_case(name.as_bytes())
        && file.as_bytes()[name.len()] == b'-'
    {
        Some(&file[name.len() + 1..])
    } else {
        None
    }
}

/// `-YYYYMMDD-HHMMSS-(full|incr)` at the head of `rest` — the strict stamp a
/// schedule image name carries. Anything looser (a bare prefix match) would let
/// one schedule's files pass for another's: `data` must not own
/// `data-nightly-…`. Returns the tail after the kind word.
fn stamp_kind(rest: &str) -> Option<&str> {
    let b = rest.as_bytes();
    if b.len() < 16
        || !b[..8].iter().all(|c| c.is_ascii_digit())
        || b[8] != b'-'
        || !b[9..15].iter().all(|c| c.is_ascii_digit())
        || b[15] != b'-'
    {
        return None;
    }
    let tail = &rest[16..];
    // byte compare: a multibyte char where "full"/"incr" would start is just a
    // non-match — indexing tail[..4] as a &str would panic on its boundary
    let tb = tail.as_bytes();
    if tb.len() >= 4 && (tb[..4].eq_ignore_ascii_case(b"full") || tb[..4].eq_ignore_ascii_case(b"incr")) {
        Some(&tail[4..])
    } else {
        None
    }
}

/// Does `file` match this schedule's strict image pattern
/// `<name>-YYYYMMDD-HHMMSS-(full|incr).pmimg`?
pub fn owns_file(name: &str, file: &str) -> bool {
    match strip_name(name, file).and_then(stamp_kind) {
        Some(ext) => ext.eq_ignore_ascii_case(".pmimg"),
        None => false,
    }
}

/// A leftover partial image of this schedule's:
/// `<name>-YYYYMMDD-HHMMSS-(full|incr).pmimg.tmp`.
pub fn owns_tmp(name: &str, file: &str) -> bool {
    match strip_name(name, file).and_then(stamp_kind) {
        Some(ext) => ext.eq_ignore_ascii_case(".pmimg.tmp"),
        None => false,
    }
}

/// `<name>-YYYYMMDD-HHMMSS-full|incr.pmimg`
pub fn out_name(name: &str, stamp: &str, full: bool) -> String {
    format!("{name}-{stamp}-{}.pmimg", if full { "full" } else { "incr" })
}

/// `YYYYMMDD-HHMMSS` from local time.
pub fn stamp(t: &DTime) -> String {
    format!("{:04}{:02}{:02}-{:02}{:02}{:02}", t.y, t.mo, t.d, t.h, t.mi, t.s)
}

// ---- local civil time ----

/// A broken-down local time; `wd` follows SYSTEMTIME's 0 = Sunday.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DTime {
    pub y: i32,
    pub mo: u8,
    pub d: u8,
    pub h: u8,
    pub mi: u8,
    pub s: u8,
    pub wd: u8,
}

/// Days since 1970-01-01 (Howard Hinnant's algorithm, as runlog::utc inverts).
pub fn days_from_civil(y: i32, m: u8, d: u8) -> i64 {
    let y = (if m <= 2 { y - 1 } else { y }) as i64;
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 } as i64) + 2) / 5 + d as i64 - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

/// The inverse of `days_from_civil`.
pub fn civil_from_days(z: i64) -> (i32, u8, u8) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u8;
    ((yoe + era * 400 + i64::from(m <= 2)) as i32, m, d)
}

/// Weekday of a day-number, 0 = Sunday (1970-01-01 was a Thursday).
pub fn weekday(z: i64) -> u8 {
    (z + 4).rem_euclid(7) as u8
}

// ---- every / at ----

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Every {
    Daily,
    /// bit N set = run on weekday N (0 = Sunday)
    Weekly(u8),
}

const DAY_NAMES: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];

/// `daily` or `weekly:<mon,tue,...>` (at least one weekday).
pub fn parse_every(s: &str) -> Result<Every, String> {
    if s.eq_ignore_ascii_case("daily") {
        return Ok(Every::Daily);
    }
    let rest = s.strip_prefix("weekly:").ok_or("every must be daily or weekly:<mon,tue,...>")?;
    let mut mask = 0u8;
    for d in rest.split(',') {
        let i = DAY_NAMES.iter().position(|n| d.eq_ignore_ascii_case(n)).ok_or_else(|| format!("bad weekday {d:?}"))?;
        mask |= 1 << i;
    }
    if mask == 0 {
        return Err("weekly: needs at least one weekday".into());
    }
    Ok(Every::Weekly(mask))
}

impl Every {
    pub fn text(&self) -> String {
        match self {
            Every::Daily => "daily".into(),
            Every::Weekly(m) => {
                let ds: Vec<&str> = (0..7).filter(|i| m & (1 << i) != 0).map(|i| DAY_NAMES[i]).collect();
                format!("weekly:{}", ds.join(","))
            }
        }
    }
}

/// Strict `HH:MM`.
pub fn parse_at(s: &str) -> Result<(u8, u8), String> {
    let err = || "at must be HH:MM".to_string();
    if s.len() != 5 {
        return Err(err());
    }
    let (h, m) = s.split_once(':').ok_or_else(err)?;
    let (h, m): (u8, u8) = (h.parse().map_err(|_| err())?, m.parse().map_err(|_| err())?);
    if h > 23 || m > 59 {
        return Err(err());
    }
    Ok((h, m))
}

/// `exe` must live under `dir` (the real Program Files): the task runs
/// that path as SYSTEM, so a binary outside it — which a user could rewrite —
/// would be a privilege escalation. Case-insensitive, `\\?\`-stripped by the
/// caller, separator-boundary checked.
pub fn under_dir(exe: &str, dir: &str) -> bool {
    let e = exe.to_ascii_lowercase();
    let d = dir.trim_end_matches(['\\', '/']).to_ascii_lowercase();
    e.len() > d.len() && e.starts_with(&d) && (e.as_bytes()[d.len()] == b'\\' || e.as_bytes()[d.len()] == b'/')
}

/// `dir` must be absolute: `X:\...` or a UNC `\\...`.
pub fn abs_dir(s: &str) -> bool {
    let b = s.as_bytes();
    (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/'))
        || (b.len() >= 2 && b[0] == b'\\' && b[1] == b'\\')
}

/// The folders a scheduled run proves before it writes into `dir`, leaf first:
/// `dir` and each folder above it, excluding the drive root (which cannot be
/// renamed or replaced). Every one of them must be a plain folder that only
/// SYSTEM/Administrators can change. If a user can rename any one of them,
/// they can swap a junction in.
pub fn dest_chain(dir: &std::path::Path) -> Vec<&std::path::Path> {
    dir.ancestors().take_while(|p| p.parent().is_some()).collect()
}

/// The drive root `dir` hangs from — where its volume is probed. Once
/// `dest_chain` is proven free of junctions and mounted folders, the root's
/// volume is the folder's volume.
pub fn dest_root(dir: &std::path::Path) -> &std::path::Path {
    dir.ancestors().last().unwrap_or(dir)
}

/// The next local run of `every` at `at`, strictly after `now`.
pub fn next_run(every: &Every, at: (u8, u8), now: &DTime) -> DTime {
    let today = days_from_civil(now.y, now.mo, now.d);
    let at_sec = at.0 as i64 * 3600 + at.1 as i64 * 60;
    let now_sec = now.h as i64 * 3600 + now.mi as i64 * 60 + now.s as i64;
    for off in 0..8i64 {
        let z = today + off;
        let wd = weekday(z);
        let ok = match every {
            Every::Daily => true,
            Every::Weekly(m) => m & (1 << wd) != 0,
        };
        if !ok || (off == 0 && at_sec <= now_sec) {
            continue;
        }
        let (y, mo, d) = civil_from_days(z);
        return DTime { y, mo, d, h: at.0, mi: at.1, s: 0, wd };
    }
    unreachable!("any weekly mask repeats within 7 days")
}

// ---- the definition ----

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Def {
    pub name: String,
    pub disk_guid: Guid,
    pub part_guid: Guid,
    pub dir: String,
    /// The `\\?\Volume{guid}` that `dir`'s drive root was on when the schedule
    /// was added. A drive letter can come to name another volume: a USB stick
    /// a user plugs in takes a free letter, and a FAT one has no ACLs to
    /// check. A volume GUID cannot. The run writes only to this volume.
    pub dest_volume: String,
    /// SHA-256 of the key `add` wrote to `dir` (`key_file`): 32 random bytes
    /// only SYSTEM/Administrators can read. A volume GUID is no secret
    /// (mountvol lists it), and a byte copy of the volume carries it; the key
    /// cannot be read off this host without admin rights. The run writes only
    /// where the key matches.
    pub dest_key: String,
    pub every: Every,
    pub at: (u8, u8),
    pub full_every: u64,
    pub keep_chains: u64,
    pub compress: bool,
    pub created: u64,
}

/// `\\?\Volume{xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx}`, exactly (the form
/// GetVolumeNameForVolumeMountPointW returns, trailing slash stripped).
pub fn valid_volume(s: &str) -> bool {
    let Some(g) = s.strip_prefix(r"\\?\Volume{").and_then(|r| r.strip_suffix('}')) else {
        return false;
    };
    g.len() == 36 && g.char_indices().all(|(i, c)| if [8, 13, 18, 23].contains(&i) { c == '-' } else { c.is_ascii_hexdigit() })
}

impl Def {
    pub fn validate(&self) -> Result<(), String> {
        if !valid_name(&self.name) {
            return Err(format!("bad schedule name {:?}: [A-Za-z0-9_-]{{1,32}}", self.name));
        }
        if self.disk_guid == Guid([0; 16]) || self.part_guid == Guid([0; 16]) {
            return Err("a schedule needs a GPT disk and partition GUID".into());
        }
        if self.dir.chars().any(|c| c.is_control()) {
            return Err("--dir must not contain control characters".into());
        }
        if !abs_dir(&self.dir) {
            return Err(format!("--dir {:?} must be an absolute path", self.dir));
        }
        // the run proves every folder from the volume root down to --dir; a
        // `.`/`..` component would make that walk name folders the path never
        // ends up in
        if self.dir.split(['\\', '/']).any(|c| c == "." || c == "..") {
            return Err(format!("--dir {:?} must not contain . or .. components", self.dir));
        }
        // empty only while `add` is still checking a destination whose volume
        // it could not identify (that check fails the add); a stored
        // definition always carries one (`parse`)
        if !self.dest_volume.is_empty() && !valid_volume(&self.dest_volume) {
            return Err(format!("bad destination volume {:?}", self.dest_volume));
        }
        // likewise empty until `add --apply` has written the key
        if !self.dest_key.is_empty() && !valid_key_hash(&self.dest_key) {
            return Err("bad destination key hash".into());
        }
        if self.full_every < 1 {
            return Err("--full-every must be 1 or more".into());
        }
        if self.keep_chains < 1 {
            return Err("--keep-chains must be 1 or more".into());
        }
        Ok(())
    }

    /// The `kind=schedule` machine text (never through lang::t).
    pub fn text(&self) -> String {
        format!(
            "kind=schedule\nversion={VERSION}\nname={}\ndisk_guid={}\npart_guid={}\ndir={}\ndest_volume={}\ndest_key={}\nevery={}\nat={:02}:{:02}\nfull_every={}\nkeep_chains={}\ncompress={}\ncreated={}\n",
            self.name,
            self.disk_guid,
            self.part_guid,
            self.dir,
            self.dest_volume,
            self.dest_key,
            self.every.text(),
            self.at.0,
            self.at.1,
            self.full_every,
            self.keep_chains,
            self.compress as u8,
            self.created
        )
    }

    /// Strict parse: every known field exactly once, nothing unknown.
    pub fn parse(t: &str) -> Result<Def, String> {
        let bad = |m: &str| format!("bad schedule definition: {m}");
        let mut lines = t.lines();
        if lines.next() != Some("kind=schedule") {
            return Err(bad("not a kind=schedule file"));
        }
        let mut ver = None;
        let mut kv = std::collections::HashMap::new();
        for (i, l) in lines.enumerate() {
            if l.is_empty() {
                continue;
            }
            let (k, v) = l.split_once('=').ok_or_else(|| bad(&format!("line {}: not k=v", i + 2)))?;
            if k == "version" {
                ver = Some(v.parse::<u32>().map_err(|_| bad("bad version"))?);
            } else if kv.insert(k, v).is_some() {
                return Err(bad(&format!("duplicate {k}")));
            }
        }
        if ver != Some(VERSION) {
            return Err(bad(&format!("unsupported version {ver:?}")));
        }
        let get = |k: &str| -> Result<&str, String> { kv.get(k).copied().ok_or_else(|| bad(&format!("missing {k}"))) };
        let num = |k: &str| -> Result<u64, String> { get(k)?.parse().map_err(|_| bad(&format!("bad {k}"))) };
        let known = ["name", "disk_guid", "part_guid", "dir", "dest_volume", "dest_key", "every", "at", "full_every", "keep_chains", "compress", "created"];
        if let Some(k) = kv.keys().find(|k| !known.contains(k)) {
            return Err(bad(&format!("unknown field {k}")));
        }
        let (h, m) = parse_at(get("at")?)?;
        let def = Def {
            name: get("name")?.to_string(),
            disk_guid: Guid::parse(get("disk_guid")?).ok_or_else(|| bad("bad disk_guid"))?,
            part_guid: Guid::parse(get("part_guid")?).ok_or_else(|| bad("bad part_guid"))?,
            dir: get("dir")?.to_string(),
            dest_volume: match get("dest_volume")? {
                v if valid_volume(v) => v.to_string(),
                _ => return Err(bad("bad dest_volume")),
            },
            dest_key: match get("dest_key")? {
                k if valid_key_hash(k) => k.to_string(),
                _ => return Err(bad("bad dest_key")),
            },
            every: parse_every(get("every")?)?,
            at: (h, m),
            full_every: num("full_every")?,
            keep_chains: num("keep_chains")?,
            compress: match get("compress")? {
                "0" => false,
                "1" => true,
                _ => return Err(bad("bad compress")),
            },
            created: num("created")?,
        };
        def.validate()?;
        Ok(def)
    }
}

// ---- the task XML ----

fn xesc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            _ => o.push(c),
        }
    }
    o
}

/// The schtasks `/XML` document (serialized as UTF-16LE with a BOM by the caller —
/// `encoding="UTF-16"` declares that): the task runs the installed partmove as
/// SYSTEM (`S-1-5-18`), calendar-triggered at the next local run.
pub fn task_xml(exe: &str, def: &Def, start: &DTime) -> String {
    let sched = match &def.every {
        Every::Daily => "      <ScheduleByDay>\n        <DaysInterval>1</DaysInterval>\n      </ScheduleByDay>\n".to_string(),
        Every::Weekly(m) => {
            let days: String = (0..7)
                .filter(|i| m & (1 << i) != 0)
                .map(|i| format!("          <{} />\n", ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"][i]))
                .collect();
            format!(
                "      <ScheduleByWeek>\n        <DaysOfWeek>\n{days}        </DaysOfWeek>\n        <WeeksInterval>1</WeeksInterval>\n      </ScheduleByWeek>\n"
            )
        }
    };
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-16\"?>\n\
         <Task version=\"1.4\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">\n\
         \x20 <Triggers>\n\
         \x20   <CalendarTrigger>\n\
         \x20     <StartBoundary>{:04}-{:02}-{:02}T{:02}:{:02}:{:02}</StartBoundary>\n\
         \x20     <Enabled>true</Enabled>\n\
         {sched}\x20   </CalendarTrigger>\n\
         \x20 </Triggers>\n\
         \x20 <Principals>\n\
         \x20   <Principal id=\"Author\">\n\
         \x20     <UserId>S-1-5-18</UserId>\n\
         \x20     <RunLevel>HighestAvailable</RunLevel>\n\
         \x20   </Principal>\n\
         \x20 </Principals>\n\
         \x20 <Settings>\n\
         \x20   <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>\n\
         \x20   <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>\n\
         \x20   <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>\n\
         \x20   <StartWhenAvailable>true</StartWhenAvailable>\n\
         \x20   <ExecutionTimeLimit>PT72H</ExecutionTimeLimit>\n\
         \x20   <Enabled>true</Enabled>\n\
         \x20   <Hidden>false</Hidden>\n\
         \x20   <RunOnlyIfIdle>false</RunOnlyIfIdle>\n\
         \x20   <WakeToRun>false</WakeToRun>\n\
         \x20   <AllowStartOnDemand>true</AllowStartOnDemand>\n\
         \x20 </Settings>\n\
         \x20 <Actions Context=\"Author\">\n\
         \x20   <Exec>\n\
         \x20     <Command>{}</Command>\n\
         \x20     <Arguments>schedule run {} --apply --yes</Arguments>\n\
         \x20   </Exec>\n\
         \x20 </Actions>\n\
         </Task>\n",
        start.y, start.mo, start.d, start.h, start.mi, start.s,
        xesc(exe),
        xesc(&def.name)
    )
}

// ---- candidates and chains ----

/// One candidate image in the schedule's directory: its file name plus the
/// structurally parsed head (no body verification).
pub struct Cand<'a> {
    /// file name only (not the path) — base names are recorded as bare names
    pub name: &'a str,
    /// index into the caller's parallel vector (the file's path / parsed image)
    pub idx: usize,
    pub img: &'a Image,
}

/// How an incremental reaches its parent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Link {
    /// a full image — the chain's root
    Root,
    /// the recorded base name resolves to a candidate and link_ok proves it
    Parent(usize),
    /// the recorded base name resolves to no candidate — a missing member
    Missing,
    /// no recorded base name / not a plain file name
    BadName,
    /// the recorded base resolves but the link does not verify (id or trailer)
    Bad(usize),
}

/// The recorded-name + link_ok parent of every candidate.
pub fn links(cands: &[Cand]) -> Vec<Link> {
    cands
        .iter()
        .map(|c| {
            if !c.img.is_incremental() {
                return Link::Root;
            }
            let h2 = match &c.img.h2 {
                Some(h) => h,
                None => return Link::BadName,
            };
            let base = match std::str::from_utf8(&h2.name) {
                Ok(s) if !s.is_empty() && std::path::Path::new(s).file_name().and_then(|f| f.to_str()) == Some(s) => s,
                _ => return Link::BadName,
            };
            match cands.iter().position(|p| p.name.eq_ignore_ascii_case(base)) {
                Some(j) if image::link_ok(c.img, cands[j].img) => Link::Parent(j),
                Some(j) => Link::Bad(j),
                None => Link::Missing,
            }
        })
        .collect()
}

/// One chain: member indices oldest-first (full root first, tip last); `whole`
/// is false when a link is missing/broken — the prefix may still parse but the
/// chain cannot anchor an incremental or be trusted as complete.
pub struct Chain {
    pub members: Vec<usize>,
    pub whole: bool,
}

/// Every chain in the candidate set: each tip (a candidate no other candidate
/// names as its base) yields one chain walked back to its root.
pub fn chains(cands: &[Cand]) -> Vec<Chain> {
    let ls = links(cands);
    let mut referenced = vec![false; cands.len()];
    for l in &ls {
        if let Link::Parent(j) | Link::Bad(j) = l {
            referenced[*j] = true;
        }
    }
    (0..cands.len())
        .filter(|&i| !referenced[i])
        .map(|tip| {
            let mut members = vec![tip];
            let mut seen = HashSet::from([tip]);
            let mut cur = tip;
            let mut whole = true;
            loop {
                match ls[cur] {
                    Link::Root => break,
                    Link::Parent(j) if seen.insert(j) => {
                        members.push(j);
                        cur = j;
                    }
                    _ => {
                        whole = false;
                        break;
                    }
                }
            }
            members.reverse();
            Chain { members, whole }
        })
        .collect()
}

fn created(c: &Cand) -> u64 {
    c.img.h2.as_ref().map(|h| h.created).unwrap_or(0)
}

/// The index (into `chs`) of the chain holding the newest-created candidate —
/// the chain a `run` would extend.
pub fn current(cands: &[Cand], chs: &[Chain]) -> Option<usize> {
    let mut best: Option<(u64, usize)> = None;
    for (ci, ch) in chs.iter().enumerate() {
        let newest = ch.members.iter().map(|&m| created(&cands[m])).max().unwrap_or(0);
        if best.is_none_or(|(b, _)| newest > b) {
            best = Some((newest, ci));
        }
    }
    best.map(|(_, ci)| ci)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Next {
    Full,
    Incr,
}

/// Full when there is no whole current chain, the chain is already `full_every`
/// long, or the source geometry moved (`geom_ok` is the caller's `same_source`
/// between the live partition and the chain tip). Otherwise an incremental off
/// the tip.
pub fn next_kind(chs: &[Chain], cur: Option<usize>, full_every: u64, geom_ok: bool) -> Next {
    match cur {
        None => Next::Full,
        Some(ci) => {
            let ch = &chs[ci];
            if !ch.whole || !geom_ok || ch.members.len() as u64 >= full_every {
                Next::Full
            } else {
                Next::Incr
            }
        }
    }
}

/// The tip candidate index of the current chain — the incremental's base.
pub fn base_of(chs: &[Chain], cur: usize) -> usize {
    *chs[cur].members.last().expect("a chain is never empty")
}

/// Retention, newest-first: keep the `keep` newest chains (ranked by their
/// newest member) and delete every older chain's members tip-to-root — a member
/// shared with a kept chain is never selected. Only candidates ever appear here;
/// foreign files cannot be returned.
pub fn retain(cands: &[Cand], chs: &[Chain], keep: usize) -> Vec<usize> {
    if chs.len() <= keep {
        return Vec::new();
    }
    let mut order: Vec<usize> = (0..chs.len()).collect();
    order.sort_by_key(|&ci| chs[ci].members.iter().map(|&m| created(&cands[m])).max().unwrap_or(0));
    order.reverse();
    let protected: HashSet<usize> = order[..keep].iter().flat_map(|&ci| chs[ci].members.iter().copied()).collect();
    let mut del = Vec::new();
    let mut done = HashSet::new();
    for &ci in &order[keep..] {
        for &m in chs[ci].members.iter().rev() {
            if !protected.contains(&m) && done.insert(m) {
                del.push(m);
            }
        }
    }
    del
}

// ---- the last-run record ----

/// `schedules\<name>.last.txt`: what the previous `schedule run` did, for the
/// task and the next human looking. Machine text like the definition.
pub struct Last {
    pub state: &'static str, // "ok" | "error"
    pub started: u64,
    pub ended: u64,
    pub kind: &'static str, // "full" | "incr" | "none"
    pub file: String,
    pub bytes: u64,
    pub deleted: Vec<String>,
    pub error: String,
}

impl Last {
    pub fn text(&self) -> String {
        format!(
            "kind=sched-last\nversion={VERSION}\nstate={}\nstarted={}\nended={}\nbackup={}\nfile={}\nbytes={}\ndeleted={}\nerror={}\n",
            self.state,
            self.started,
            self.ended,
            self.kind,
            self.file,
            self.bytes,
            self.deleted.join(","),
            self.error.replace('\n', " ")
        )
    }

    /// Strict parse of `text()`'s output — `schedule list` reports it, the GUI
    /// reads it. Same shape rules as `Def::parse`.
    pub fn parse(t: &str) -> Result<Last, String> {
        let bad = |m: &str| format!("bad sched-last file: {m}");
        let mut lines = t.lines();
        if lines.next() != Some("kind=sched-last") {
            return Err(bad("not a kind=sched-last file"));
        }
        let mut ver = None;
        let mut kv = std::collections::HashMap::new();
        for (i, l) in lines.enumerate() {
            if l.is_empty() {
                continue;
            }
            let (k, v) = l.split_once('=').ok_or_else(|| bad(&format!("line {}: not k=v", i + 2)))?;
            if k == "version" {
                ver = Some(v.parse::<u32>().map_err(|_| bad("bad version"))?);
            } else if kv.insert(k, v).is_some() {
                return Err(bad(&format!("duplicate {k}")));
            }
        }
        if ver != Some(VERSION) {
            return Err(bad(&format!("unsupported version {ver:?}")));
        }
        let get = |k: &str| -> Result<&str, String> { kv.get(k).copied().ok_or_else(|| bad(&format!("missing {k}"))) };
        let num = |k: &str| -> Result<u64, String> { get(k)?.parse().map_err(|_| bad(&format!("bad {k}"))) };
        let known = ["state", "started", "ended", "backup", "file", "bytes", "deleted", "error"];
        if let Some(k) = kv.keys().find(|k| !known.contains(k)) {
            return Err(bad(&format!("unknown field {k}")));
        }
        let deleted = get("deleted")?;
        Ok(Last {
            state: match get("state")? {
                "ok" => "ok",
                "error" => "error",
                s => return Err(bad(&format!("bad state {s:?}"))),
            },
            started: num("started")?,
            ended: num("ended")?,
            kind: match get("backup")? {
                "full" => "full",
                "incr" => "incr",
                "none" => "none",
                s => return Err(bad(&format!("bad backup {s:?}"))),
            },
            file: get("file")?.to_string(),
            bytes: num("bytes")?,
            deleted: if deleted.is_empty() { Vec::new() } else { deleted.split(',').map(str::to_string).collect() },
            error: get("error")?.to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::{Head, Head2};

    fn guid(b: u8) -> Guid {
        Guid([b; 16])
    }

    fn dt(y: i32, mo: u8, d: u8, h: u8, mi: u8, s: u8) -> DTime {
        DTime { y, mo, d, h, mi, s, wd: weekday(days_from_civil(y, mo, d)) }
    }

    fn head(g: u8, incr: bool) -> Head {
        Head {
            version: image::VERSION,
            compressed: false,
            incremental: incr,
            sector_size: 512,
            bps: 512,
            cluster: 4096,
            total_sectors: 100,
            disk_guid: guid(g),
            part_guid: guid(9),
            ptype: guid(3),
            attrs: 0,
            part_length: 51200,
            data_bytes: 0,
        }
    }

    fn mkimg(g: u8, id: u8, created: u64, base: Option<(&str, u8, [u8; 32])>, trailer: u8) -> Image {
        let incr = base.is_some();
        Image {
            head: head(g, incr),
            h2: Some(Head2 {
                id: guid(id),
                base_id: base.map(|b| guid(b.1)).unwrap_or(Guid([0; 16])),
                base_sha: base.map(|b| b.2).unwrap_or([0; 32]),
                block_size: 4096,
                num_blocks: 4,
                name: base.map(|b| b.0.as_bytes().to_vec()).unwrap_or_default(),
                created,
            }),
            map: None,
            exts: Vec::new(),
            trailer: [trailer; 32],
        }
    }

    fn def() -> Def {
        Def {
            name: "n1".into(),
            disk_guid: guid(7),
            part_guid: guid(9),
            dir: r"D:\b".into(),
            dest_volume: VOL.into(),
            dest_key: key_hash(&[7; KEY_LEN]),
            every: Every::Daily,
            at: (3, 30),
            full_every: 2,
            keep_chains: 1,
            compress: false,
            created: 100,
        }
    }

    const VOL: &str = r"\\?\Volume{0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0}";

    #[test]
    fn names_and_files() {
        assert!(valid_name("a-B_9") && !valid_name("") && !valid_name("a b") && !valid_name(&"x".repeat(33)) && !valid_name("a.b"));
        // the strict stamp: <name>-YYYYMMDD-HHMMSS-(full|incr).pmimg[.tmp]
        assert!(owns_file("n1", "n1-20260501-030000-full.pmimg") && owns_file("N1", "n1-20260501-030000-incr.pmimg"));
        assert!(owns_tmp("n1", "n1-20260501-030000-full.pmimg.tmp"));
        assert!(!owns_file("n1", "n1-20260501-030000-full.pmimg.tmp") && !owns_tmp("n1", "n1-20260501-030000-full.pmimg"));
        // a prefix twin's files are never ours: `data` vs `data-nightly`/`data-x`
        for f in ["data-nightly-20260501-030000-full.pmimg", "data-x-20260501-030000-incr.pmimg", "data-nightly-20260501-030000-full.pmimg.tmp"] {
            assert!(!owns_file("data", f) && !owns_tmp("data", f), "{f}");
        }
        // wrong stamp shapes, kinds, extensions are never ours
        for f in ["n1-x.pmimg", "n1-2026-full.pmimg", "n1-20260501-030000-delta.pmimg", "n1-20260501-030000-full.pmim",
                  "n1-20260501-030000-full.pmimg.bak", "n1.pmimg", "x-20260501-030000-full.pmimg", "n1-20260501-030000-full2.pmimg"] {
            assert!(!owns_file("n1", f) && !owns_tmp("n1", f), "{f}");
        }
        // a name-shaped but unparseable file still pattern-matches (the parser
        // drops it later — the point is nothing outside the pattern is owned)
        assert!(owns_file("n1", "n1-20260501-030000-incr.pmimg"));
        assert_eq!(out_name("n1", "20260501-030000", false), "n1-20260501-030000-incr.pmimg");
        assert!(owns_file("n1", &out_name("n1", "20260501-030000", true)) && owns_tmp("n1", &format!("{}.tmp", out_name("n1", "20260501-030000", true))));
        assert_eq!(task_name("n1"), "\\disk-manage\\backup-n1");
        // the key file is never an image candidate, and a twin's is its own
        assert_eq!(key_file("n1"), "n1.dest-key");
        assert!(!owns_file("n1", &key_file("n1")) && !owns_tmp("n1", &key_file("n1")) && key_file("data") != key_file("data-x"));
        // multibyte names must be a non-match, never a &str-boundary panic —
        // a real file in --dir can carry one
        for f in ["n1-20260501-030000-fu\u{3042}.pmimg", "n1-20260501-030000-\u{3042}ull.pmimg",
                  "n1-2026\u{3042}501-030000-full.pmimg", "n1-20260501-030000-full\u{3042}.pmimg",
                  "n1-20260501-030000-ful\u{6f22}.pmimg.tmp"] {
            assert!(!owns_file("n1", f) && !owns_tmp("n1", f), "{f}");
        }
    }

    #[test]
    fn last_round_trip() {
        let l = Last { state: "ok", started: 100, ended: 200, kind: "full", file: "n1-20260501-030000-full.pmimg".into(), bytes: 42, deleted: vec!["n1-20260401-030000-full.pmimg".into()], error: String::new() };
        assert!(matches!(Last::parse(&l.text()), Ok(p) if p.state == "ok" && p.started == 100 && p.ended == 200 && p.kind == "full" && p.file == l.file && p.bytes == 42 && p.deleted == l.deleted && p.error.is_empty()));
        let e = Last { state: "error", started: 1, ended: 2, kind: "none", file: String::new(), bytes: 0, deleted: vec![], error: "x=y refused".into() };
        assert!(matches!(Last::parse(&e.text()), Ok(p) if p.state == "error" && p.kind == "none" && p.file.is_empty() && p.deleted.is_empty() && p.error == "x=y refused"));
        assert!(Last::parse(&e.text().replace("state=error", "state=maybe")).is_err());
        assert!(Last::parse(&e.text().replace("backup=none", "backup=?")).is_err());
        assert!(Last::parse("kind=sched-last\nversion=2\n").is_err());
        assert!(Last::parse(&e.text().replace("ended=2", "ended=x")).is_err());
    }

    #[test]
    fn def_rejects_dirty_dir() {
        for d in ["D:\\b\ncrack", "D:\\b\tx", "b", "D:\\a\\..\\b", "D:\\a\\.", "D:/a/../b", "D:\\..\\b"] {
            assert!(Def { dir: d.into(), ..def() }.validate().is_err(), "{d:?}");
        }
        // a dotted *name* is an ordinary folder
        for d in ["D:\\b", "D:\\a.b\\..c", "D:/x/y"] {
            assert!(Def { dir: d.into(), ..def() }.validate().is_ok(), "{d:?}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn dest_chain_stops_above_the_root() {
        use std::path::Path;
        let s = |d: &str| dest_chain(Path::new(d)).iter().map(|p| p.to_string_lossy().into_owned()).collect::<Vec<_>>();
        assert_eq!(s(r"D:\a\b"), [r"D:\a\b", r"D:\a"]);
        assert_eq!(s(r"D:\a\b\"), [r"D:\a\b\", r"D:\a"]);
        assert_eq!(s(r"D:\a"), [r"D:\a"]);
        assert!(s(r"D:\").is_empty(), "a drive root is never in its own chain");
        assert_eq!(s("D:/x/y"), ["D:/x/y", "D:/x"]);
        assert_eq!(s(r"\\srv\share\x"), [r"\\srv\share\x"]);
        assert_eq!(dest_root(Path::new(r"D:\a\b")), Path::new(r"D:\"));
        assert_eq!(dest_root(Path::new(r"D:\")), Path::new(r"D:\"));
        assert_eq!(dest_root(Path::new(r"\\srv\share\x")), Path::new(r"\\srv\share\"));
    }

    #[test]
    fn every_at_next() {
        assert_eq!(parse_every("daily"), Ok(Every::Daily));
        assert_eq!(parse_every("weekly:mon,fri"), Ok(Every::Weekly(0b0100010)));
        assert!(parse_every("weekly:").is_err() && parse_every("hourly").is_err() && parse_every("weekly:xyz").is_err());
        assert_eq!(Every::Weekly(0b0100010).text(), "weekly:mon,fri");
        assert_eq!(parse_at("03:30"), Ok((3, 30)));
        assert!(parse_at("24:00").is_err() && parse_at("3:30").is_err() && parse_at("0330").is_err());
        // Friday 10:00 at daily 03:30 → tomorrow
        let fri = dt(2026, 5, 1, 10, 0, 0);
        let n = next_run(&Every::Daily, (3, 30), &fri);
        assert_eq!((n.y, n.mo, n.d, n.h, n.mi), (2026, 5, 2, 3, 30));
        // 03:29 today still runs today; 03:30:01 already missed it
        let n = next_run(&Every::Daily, (3, 30), &dt(2026, 5, 1, 3, 29, 59));
        assert_eq!(n.d, 1);
        let n = next_run(&Every::Daily, (3, 30), &dt(2026, 5, 1, 3, 30, 1));
        assert_eq!(n.d, 2);
        // weekly mon,fri from Friday after the run → Monday
        let w = parse_every("weekly:mon,fri").unwrap();
        let n = next_run(&w, (3, 30), &fri);
        assert_eq!((n.d, n.wd), (4, 1));
        // weekly only Friday, missed → next Friday
        let n = next_run(&Every::Weekly(1 << 5), (3, 30), &fri);
        assert_eq!((n.d, n.wd), (8, 5));
        // civil round-trip
        let z = days_from_civil(2026, 2, 28);
        assert_eq!(civil_from_days(z), (2026, 2, 28));
        assert_eq!(weekday(days_from_civil(1970, 1, 1)), 4);
        assert_eq!(days_from_civil(1970, 1, 1), 0);
    }

    #[test]
    fn def_round_trip() {
        let d = def();
        let t = d.text();
        assert_eq!(Def::parse(&t), Ok(d));
        assert!(Def::parse(&t.replace("kind=schedule", "kind=x")).is_err());
        assert!(Def::parse(&t.replace("full_every=2", "full_every=0")).is_err());
        assert!(Def::parse(&t.replace("at=03:30", "at=3:30")).is_err());
        assert!(Def::parse(&t.replace("dir=D:\\b", "dir=b")).is_err());
        assert!(Def::parse(&format!("{t}extra=1\n")).is_err());
        assert!(Def::parse(&t.replace("version=1", "version=2")).is_err());
        assert!(Def::parse("kind=schedule\nversion=1\n").is_err());
        // a stored definition always names its destination volume
        let line = format!("dest_volume={VOL}\n");
        assert!(Def::parse(&t.replace(&line, "")).is_err());
        assert!(Def::parse(&t.replace(&line, "dest_volume=\n")).is_err());
        assert!(Def::parse(&t.replace(&line, "dest_volume=D:\\\n")).is_err());
        assert!(Def::parse(&format!("{t}{line}")).is_err(), "duplicate");
        // add validates before it knows the volume; any other value must be well formed
        assert!(Def { dest_volume: String::new(), ..def() }.validate().is_ok());
        assert!(Def { dest_volume: "D:".into(), ..def() }.validate().is_err());
        // ... and the key hash: required once stored, 64 lowercase hex
        let kl = format!("dest_key={}\n", def().dest_key);
        assert!(Def::parse(&t.replace(&kl, "")).is_err());
        assert!(Def::parse(&t.replace(&kl, "dest_key=\n")).is_err());
        assert!(Def::parse(&t.replace(&kl, &kl.to_uppercase().replace("DEST_KEY", "dest_key"))).is_err(), "uppercase hex");
        assert!(Def::parse(&t.replace(&kl, &format!("dest_key={}\n", &def().dest_key[1..]))).is_err(), "63 digits");
        assert!(Def { dest_key: String::new(), ..def() }.validate().is_ok());
        assert!(Def { dest_key: "x".repeat(64), ..def() }.validate().is_err());
    }

    #[test]
    fn key_hashes() {
        // SHA-256 of the empty string and of "abc" (FIPS 180-2)
        assert_eq!(key_hash(b""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(key_hash(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert!(valid_key_hash(&key_hash(&[0; KEY_LEN])) && key_hash(&[0; KEY_LEN]) != key_hash(&[1; KEY_LEN]));
    }

    #[test]
    fn volume_names() {
        assert!(valid_volume(VOL) && valid_volume(r"\\?\Volume{ABCDEF01-2345-6789-abcd-ef0123456789}"));
        for v in ["", r"\\?\Volume{0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0}\", r"\\?\Volume{0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f}",
                  r"\\?\Volume{0f1e2d3c4b5a-6978-8796-a5b4c3d2e1f0-}", r"\\?\Volume{0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1g0}",
                  r"\\.\Volume{0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0}", "\\\\?\\Volume{0f1e2d3c-4b5a-6978-8796-a5b4c3d2e\u{3042}}", "D:\\"] {
            assert!(!valid_volume(v), "{v:?}");
        }
    }

    #[test]
    fn xml() {
        let d = Def { every: parse_every("weekly:mon,wed").unwrap(), name: "a&b".into(), ..def() };
        let s = next_run(&d.every, d.at, &dt(2026, 5, 1, 0, 0, 0));
        let x = task_xml("C:\\Program Files\\disk-manage\\partmove.exe", &d, &s);
        assert!(x.contains("encoding=\"UTF-16\"") && x.contains("S-1-5-18") && x.contains("HighestAvailable"));
        assert!(x.contains("<Monday />") && x.contains("<Wednesday />") && x.contains("WeeksInterval>1<"));
        assert!(x.contains("IgnoreNew") && x.contains("PT72H") && x.contains("StartWhenAvailable"));
        assert!(x.contains("schedule run a&amp;b --apply --yes"));
        assert!(x.contains(&format!("{:04}-{:02}-{:02}T03:30:00", s.y, s.mo, s.d)));
        let daily = task_xml("e", &def(), &s);
        assert!(daily.contains("<DaysInterval>1</DaysInterval>"));
    }

    #[test]
    fn chains_decide_retain() {
        // full f + incr i (base f) + incr i2 (base i): a whole 3-chain
        let f = mkimg(7, 1, 10, None, 1);
        let i = mkimg(7, 2, 20, Some(("n1-f.pmimg", 1, [1; 32])), 2);
        let i2 = mkimg(7, 3, 30, Some(("n1-i.pmimg", 2, [2; 32])), 3);
        let cf = Cand { name: "n1-f.pmimg", idx: 0, img: &f };
        let ci = Cand { name: "n1-i.pmimg", idx: 1, img: &i };
        let ci2 = Cand { name: "n1-i2.pmimg", idx: 2, img: &i2 };
        let cands = [cf, ci, ci2];
        let chs = chains(&cands);
        assert_eq!(chs.len(), 1);
        assert!(chs[0].whole && chs[0].members == vec![0, 1, 2]);
        assert_eq!(current(&cands, &chs), Some(0));
        assert_eq!(next_kind(&chs, Some(0), 2, true), Next::Full); // len 3 >= full_every 2
        assert_eq!(next_kind(&chs, Some(0), 4, true), Next::Incr);
        assert_eq!(next_kind(&chs, Some(0), 4, false), Next::Full); // geometry moved
        assert_eq!(next_kind(&chs, None, 7, true), Next::Full);
        assert_eq!(base_of(&chs, 0), 2);

        // a second, older chain + a broken orphan: retention keeps the newest whole
        let f0 = mkimg(7, 4, 5, None, 4);
        let orphan = mkimg(7, 5, 6, Some(("n1-gone.pmimg", 9, [9; 32])), 5);
        let c2 = [
            Cand { name: "n1-f0.pmimg", idx: 0, img: &f0 },
            Cand { name: "n1-o.pmimg", idx: 1, img: &orphan },
            Cand { name: "n1-f.pmimg", idx: 2, img: &f },
            Cand { name: "n1-i.pmimg", idx: 3, img: &i },
            Cand { name: "n1-i2.pmimg", idx: 4, img: &i2 },
        ];
        let chs = chains(&c2);
        assert_eq!(chs.len(), 3);
        let mut del = retain(&c2, &chs, 1);
        // newest chain (f,i,i2 = idx 2,3,4) kept; older f0 (0) and orphan (1) deleted
        del.sort();
        assert_eq!(del, vec![0, 1]);
        assert!(next_kind(&chs, current(&c2, &chs), 9, true) == Next::Incr);
    }

    #[test]
    fn broken_links_make_full() {
        // an incremental naming an existing file that is NOT its real base
        let f = mkimg(7, 1, 10, None, 1);
        let bad = mkimg(7, 2, 20, Some(("n1-f.pmimg", 9, [9; 32])), 2); // wrong parent id/sha
        let c = [Cand { name: "n1-f.pmimg", idx: 0, img: &f }, Cand { name: "n1-b.pmimg", idx: 1, img: &bad }];
        let chs = chains(&c);
        // the bad link still references f, so f is not a tip: one broken chain
        assert_eq!(chs.len(), 1);
        assert!(!chs[0].whole);
        assert_eq!(next_kind(&chs, current(&c, &chs), 9, true), Next::Full);
    }
}
