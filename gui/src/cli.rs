//! Pure helpers for talking to the partmove / ssdclone CLIs: argument lists and
//! parsing of their `--json` output. No I/O here so everything is unit-testable.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloneOpts {
    #[serde(default)]
    pub grow_c: bool,
    #[serde(default)]
    pub decrypt: bool,
    #[serde(default)]
    pub no_verify: bool,
    #[serde(default)]
    pub strict_writers: bool,
    #[serde(default)]
    pub no_vss: bool,
}

/// The target identity returned by a dry-run plan.  It is passed back on the
/// apply invocation so the CLI can reject a device-number reuse before it
/// writes.  `diskGuid` is present for GPT targets; a raw target needs a serial.
#[derive(serde::Deserialize)]
pub struct ExpectedDisk {
    pub serial: String,
    pub size: u64,
    #[serde(rename = "disk_guid", alias = "diskGuid")]
    pub disk_guid: Option<String>,
    #[serde(default)]
    pub parts: Vec<ExpectedPart>,
}

#[derive(serde::Deserialize)]
pub struct ExpectedPart {
    pub number: u32,
    pub start: u64,
    pub length: u64,
    pub id: Option<String>,
}

fn expected_device_arg(expected: Option<&ExpectedDisk>) -> Result<Option<String>, String> {
    let Some(expected) = expected else { return Ok(None) };
    let serial = expected.serial.as_bytes().iter().map(|b| format!("{b:02x}")).collect::<String>();
    let guid = expected.disk_guid.as_deref().filter(|s| !s.is_empty()).unwrap_or("-");
    if expected.serial.trim().is_empty() && guid == "-" {
        return Err("cannot prove the target disk identity: it has neither a serial number nor a GPT disk GUID".into());
    }
    let parts = if expected.parts.is_empty() {
        "-".to_string()
    } else {
        expected
            .parts
            .iter()
            .map(|part| format!(
                "{},{},{},{}",
                part.number,
                part.start,
                part.length,
                part.id.as_deref().filter(|id| !id.is_empty()).unwrap_or("-")
            ))
            .collect::<Vec<_>>()
            .join(";")
    };
    Ok(Some(format!("v2:{}:{serial}:{guid}:{parts}", expected.size)))
}

fn with_expected_device(mut args: Vec<String>, expected: Option<&ExpectedDisk>) -> Result<Vec<String>, String> {
    if let Some(arg) = expected_device_arg(expected)? {
        args.extend(["--expect-device".into(), arg]);
    }
    Ok(args)
}

fn path_arg(p: &Path) -> String {
    p.as_os_str().to_string_lossy().into_owned()
}

/// `partmove disks --json`
pub fn disks_args() -> Vec<String> {
    vec!["disks".into(), "--json".into()]
}

/// `partmove list <disk#> --json` (kept for per-disk refresh; part of the spec'd surface)
#[allow(dead_code)]
pub fn list_args(disk: u32) -> Vec<String> {
    vec!["list".into(), disk.to_string(), "--json".into()]
}

/// `partmove journal --journal <file> --json`
pub fn journal_args(journal: &Path) -> Vec<String> {
    vec![
        "journal".into(),
        "--journal".into(),
        path_arg(journal),
        "--json".into(),
    ]
}

/// `partmove move <disk#> <partition#> --to <offset> --journal <file> [--allow-system-disk] [--preos] [--apply --yes] --json`
///
/// `allow_system` is needed for partitions on the disk Windows is running from;
/// the GUI sets it whenever the disk has `system: true` (the CLI still refuses
/// volumes it cannot lock, e.g. C:, EFI, MSR). `preos` schedules the move for
/// the next restart instead of running it now (`move --preos`).
pub fn move_args(disk: u32, partition: u32, to: u64, journal: &Path, apply: bool, allow_system: bool, preos: bool) -> Vec<String> {
    let mut a = vec![
        "move".into(),
        disk.to_string(),
        partition.to_string(),
        "--to".into(),
        to.to_string(),
        "--journal".into(),
        path_arg(journal),
    ];
    if allow_system {
        a.push("--allow-system-disk".into());
    }
    if preos {
        a.push("--preos".into());
    }
    if apply {
        a.extend(["--apply".into(), "--yes".into()]);
    }
    a.push("--json".into());
    a
}

/// `partmove preos --status|--cancel|--rearm --json`: `--status` answers one
/// document; `--cancel`/`--rearm` a single `cancelled`/`armed` event.
pub fn preos_args(action: &str) -> Vec<String> {
    let flag = match action {
        "cancel" => "--cancel",
        "rearm" => "--rearm",
        _ => "--status",
    };
    vec!["preos".into(), flag.into(), "--json".into()]
}

/// `partmove diag --out <zip> --json`: the problem-report bundle (one `diag` event).
pub fn diag_args(out: &Path) -> Vec<String> {
    vec!["diag".into(), "--out".into(), path_arg(out), "--json".into()]
}

/// Where `partmove media` writes its bootable tree.
#[derive(serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MediaDest {
    /// a FAT32 volume the tree lands on (--to E:); partmove never formats it
    Volume { letter: String },
    /// an empty folder the tree is written under (--dir <folder>)
    Dir { dir: String },
    /// an .iso built from the tree via the ADK's oscdimg (--iso <file>)
    Iso { file: String },
}

/// `partmove media (--to L: | --dir <folder> | --iso <file>) [--overwrite]
/// [--apply --yes] --json`. There is no --allow-system-disk: the CLI itself
/// refuses a volume on the disk Windows is running from.
pub fn media_args(dest: &MediaDest, overwrite: bool, apply: bool) -> Result<Vec<String>, String> {
    let mut a = vec!["media".into()];
    match dest {
        MediaDest::Volume { letter } => {
            let b = letter.as_bytes();
            if !(b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':') {
                return Err(format!("bad drive letter {letter:?}"));
            }
            a.extend(["--to".into(), letter.to_ascii_uppercase()]);
        }
        MediaDest::Dir { dir } => {
            if dir.trim().is_empty() {
                return Err("no folder given".into());
            }
            a.extend(["--dir".into(), dir.clone()]);
        }
        MediaDest::Iso { file } => {
            if file.trim().is_empty() {
                return Err("no .iso path given".into());
            }
            a.extend(["--iso".into(), file.clone()]);
        }
    }
    if overwrite {
        a.push("--overwrite".into());
    }
    if apply {
        a.extend(["--apply".into(), "--yes".into()]);
    }
    a.push("--json".into());
    Ok(a)
}

/// `shutdown.exe /r /t <secs> /d p:2:4 /c <comment>` — a planned restart with
/// reason code and comment. Spawned directly, never through a shell.
pub fn restart_args(delay_s: u32, comment: &str) -> Vec<String> {
    vec![
        "/r".into(),
        "/t".into(),
        delay_s.to_string(),
        "/d".into(),
        "p:2:4".into(),
        "/c".into(),
        comment.into(),
    ]
}

/// `partmove allocate <disk#> --from <part#> --to <part#> --size <n> --journal <file> [--allow-system-disk] [--apply --yes] --json`
///
/// `from` is the donor partition (takes `size` bytes off it), `to` the target
/// (extends into the freed space); both are partition NUMBERS on `disk`.
pub fn alloc_args(disk: u32, from: u32, to: u32, size: u64, journal: &Path, apply: bool, allow_system: bool) -> Vec<String> {
    let mut a = vec![
        "allocate".into(),
        disk.to_string(),
        "--from".into(),
        from.to_string(),
        "--to".into(),
        to.to_string(),
        "--size".into(),
        size.to_string(),
        "--journal".into(),
        path_arg(journal),
    ];
    if allow_system {
        a.push("--allow-system-disk".into());
    }
    if apply {
        a.extend(["--apply".into(), "--yes".into()]);
    }
    a.push("--json".into());
    a
}

/// `partmove resume --journal <file> [--allow-system-disk] [--apply --yes] --json`
pub fn resume_args(journal: &Path, apply: bool, allow_system: bool) -> Vec<String> {
    let mut a = vec!["resume".into(), "--journal".into(), path_arg(journal)];
    if allow_system {
        a.push("--allow-system-disk".into());
    }
    if apply {
        a.extend(["--apply".into(), "--yes".into()]);
    }
    a.push("--json".into());
    a
}

/// `partmove pagefile --off <X:>... --apply --yes --json`: move the pagefile off these
/// drives (effective after a restart). Letters must be plain `X:` drive letters.
pub fn pagefile_off_args(letters: &[String]) -> Result<Vec<String>, String> {
    if letters.is_empty() {
        return Err("no drive given".into());
    }
    let mut a = vec!["pagefile".to_string()];
    for l in letters {
        let b = l.as_bytes();
        if !(b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':') {
            return Err(format!("bad drive letter {l:?}"));
        }
        a.extend(["--off".into(), l.to_ascii_uppercase()]);
    }
    a.extend(["--apply".into(), "--yes".into(), "--json".into()]);
    Ok(a)
}

/// `partmove hibernate --off --apply --yes --json`: delete the running Windows'
/// hiberfil.sys through CallNtPowerInformation — hibernation and fast startup
/// off, effective at once. The shrink-blocker remedy for a hiberfil on the
/// volume being shrunk.
pub fn hibernate_off_args() -> Vec<String> {
    vec!["hibernate".into(), "--off".into(), "--apply".into(), "--yes".into(), "--json".into()]
}

/// `partmove shadows --delete <volume> --apply --yes --json`: delete every shadow
/// copy whose diff storage sits on `volume` — destroys restore points. `volume`
/// is a drive letter or the `\\?\Volume{guid}` path the action's JSON carries.
pub fn shadows_delete_args(volume: &str) -> Result<Vec<String>, String> {
    let b = volume.as_bytes();
    let letter = b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':';
    let guid_path = (volume.starts_with(r"\\?\Volume{") || volume.starts_with(r"\\.\Volume{"))
        && volume.trim_end_matches('\\').ends_with('}');
    if !letter && !guid_path {
        return Err(format!("bad volume {volume:?}"));
    }
    Ok(vec![
        "shadows".into(),
        "--delete".into(),
        volume.into(),
        "--apply".into(),
        "--yes".into(),
        "--json".into(),
    ])
}

/// `ssdclone clone <src#> <dst#> [flags] [--apply --yes] --json`
pub fn clone_args(source: u32, target: u32, opts: &CloneOpts, apply: bool, expected: Option<&ExpectedDisk>) -> Result<Vec<String>, String> {
    if opts.decrypt && opts.no_vss {
        // the CLI refuses this too, but failing here keeps the message next to the toggles
        return Err("--decrypt reads BitLocker volumes through a VSS snapshot; drop --no-vss".into());
    }
    let mut a = vec!["clone".into(), source.to_string(), target.to_string()];
    if opts.grow_c {
        a.push("--grow-c".into());
    }
    if opts.decrypt {
        a.push("--decrypt".into());
    }
    if opts.no_verify {
        a.push("--no-verify".into());
    }
    if opts.strict_writers {
        a.push("--strict-writers".into());
    }
    if opts.no_vss {
        a.push("--no-vss".into());
    }
    if apply {
        a.extend(["--apply".into(), "--yes".into()]);
    }
    a.push("--json".into());
    with_expected_device(a, expected)
}

/// One line of child stdout.
#[derive(Debug, Clone, PartialEq)]
pub enum Line {
    /// `{"event": "..."}` — a streamed event from a running command
    Event(Value),
    /// `{"version": 1, ...}` — a one-shot document
    Doc(Value),
    /// anything else that somehow landed on stdout
    Noise(String),
}

pub fn parse_line(line: &str) -> Line {
    let s = line.trim();
    match serde_json::from_str::<Value>(s) {
        Ok(v) if v.get("event").is_some() => Line::Event(v),
        Ok(v) if v.get("version").is_some() => Line::Doc(v),
        _ => Line::Noise(s.to_string()),
    }
}

/// What a one-shot command (listing, plan/dry run) produced on stdout.
///
/// A plan whose pre-checks failed comes back as Ok with the CLI's error message in
/// `blocked`: the checks carry the reason and the remedy the GUI shows.
pub fn plan_or_doc<I: IntoIterator<Item = Line>>(lines: I) -> Result<Value, String> {
    let mut doc = None;
    let mut plan: Option<Value> = None;
    for l in lines {
        match l {
            Line::Doc(v) => doc = Some(v),
            Line::Event(v) => match v.get("event").and_then(Value::as_str) {
                Some("plan") => plan = Some(v),
                Some("error") => {
                    let msg = v.get("message").and_then(Value::as_str).unwrap_or("unknown error").to_string();
                    return match plan {
                        Some(mut p) if has_failed_check(&p) => {
                            p["blocked"] = Value::String(msg);
                            Ok(p)
                        }
                        _ => Err(msg),
                    };
                }
                _ => {}
            },
            Line::Noise(_) => {}
        }
    }
    if let Some(v) = plan {
        return Ok(v);
    }
    if let Some(v) = doc {
        if let Some(e) = v.get("error").and_then(Value::as_str) {
            return Err(e.to_string());
        }
        return Ok(v);
    }
    Err("the CLI produced no JSON output".into())
}

fn has_failed_check(plan: &Value) -> bool {
    plan.get("checks")
        .and_then(Value::as_array)
        .is_some_and(|cs| cs.iter().any(|c| c.get("status").and_then(Value::as_str) == Some("fail")))
}

/// Like [`plan_or_doc`], but a trailing `error` event never discards the plan:
/// the refusal lands in `blocked` so the GUI can still show the plan's detail
/// (`media` reports `oscdimg`/`free`/`bytes` even for a refused destination).
pub fn plan_or_blocked<I: IntoIterator<Item = Line>>(lines: I) -> Result<Value, String> {
    let mut doc = None;
    let mut plan: Option<Value> = None;
    for l in lines {
        match l {
            Line::Doc(v) => doc = Some(v),
            Line::Event(v) => match v.get("event").and_then(Value::as_str) {
                Some("plan") => plan = Some(v),
                Some("error") => {
                    let msg = v.get("message").and_then(Value::as_str).unwrap_or("unknown error").to_string();
                    return match plan {
                        Some(mut p) => {
                            p["blocked"] = Value::String(msg);
                            Ok(p)
                        }
                        _ => Err(msg),
                    };
                }
                _ => {}
            },
            Line::Noise(_) => {}
        }
    }
    if let Some(v) = plan {
        return Ok(v);
    }
    if let Some(v) = doc {
        if let Some(e) = v.get("error").and_then(Value::as_str) {
            return Err(e.to_string());
        }
        return Ok(v);
    }
    Err("the CLI produced no JSON output".into())
}

/// Commands that answer with one non-plan event (`preos --cancel`/`--rearm`
/// emit `cancelled`/`armed`) or one document; `error` events and error
/// documents fail like everywhere.
pub fn event_or_doc<I: IntoIterator<Item = Line>>(lines: I) -> Result<Value, String> {
    let mut doc = None;
    let mut event = None;
    for l in lines {
        match l {
            Line::Doc(v) => doc = Some(v),
            Line::Event(v) => {
                if v.get("event").and_then(Value::as_str) == Some("error") {
                    return Err(v.get("message").and_then(Value::as_str).unwrap_or("unknown error").to_string());
                }
                event = Some(v);
            }
            Line::Noise(_) => {}
        }
    }
    if let Some(v) = event {
        return Ok(v);
    }
    if let Some(v) = doc {
        if let Some(e) = v.get("error").and_then(Value::as_str) {
            return Err(e.to_string());
        }
        return Ok(v);
    }
    Err("the CLI produced no JSON output".into())
}

/// `schedule add|run|remove` answer with a `schedule_plan` (add) or
/// `schedule_decision` (run/remove) event where other commands emit `plan`.
/// Like [`plan_or_doc`], but any trailing `error` lands in `blocked`: the
/// decision detail still matters to the GUI (e.g. a refused add reports its
/// checks; a refused run reports the backup it would have done).
pub fn sched_plan_or_doc<I: IntoIterator<Item = Line>>(lines: I) -> Result<Value, String> {
    let mut doc = None;
    let mut plan: Option<Value> = None;
    for l in lines {
        match l {
            Line::Doc(v) => doc = Some(v),
            Line::Event(v) => match v.get("event").and_then(Value::as_str) {
                Some("plan") | Some("schedule_plan") | Some("schedule_decision") => plan = Some(v),
                Some("error") => {
                    let msg = v.get("message").and_then(Value::as_str).unwrap_or("unknown error").to_string();
                    return match plan {
                        Some(mut p) => {
                            p["blocked"] = Value::String(msg);
                            Ok(p)
                        }
                        _ => Err(msg),
                    };
                }
                _ => {}
            },
            Line::Noise(_) => {}
        }
    }
    if let Some(v) = plan {
        return Ok(v);
    }
    if let Some(v) = doc {
        if let Some(e) = v.get("error").and_then(Value::as_str) {
            return Err(e.to_string());
        }
        return Ok(v);
    }
    Err("the CLI produced no JSON output".into())
}

/// `partmove create` options (from the create wizard).
#[derive(serde::Deserialize)]
#[serde(default)]
pub struct CreateOpts {
    /// partition length in bytes (required)
    pub size: u64,
    /// start byte offset; None = first-fit
    pub offset: Option<u64>,
    /// --type data|recovery|esp|msr
    pub ptype: String,
    /// --fs ntfs|fat32|exfat|none
    pub fs: String,
    pub label: Option<String>,
    /// explicit --letter X; None + no_letter false = auto
    pub letter: Option<String>,
    #[serde(rename = "noLetter")]
    pub no_letter: bool,
}

impl Default for CreateOpts {
    fn default() -> Self {
        Self { size: 0, offset: None, ptype: "data".into(), fs: "ntfs".into(), label: None, letter: None, no_letter: false }
    }
}

/// Shared tail for the small commands: `--allow-system-disk` (needed for
/// partitions on the running disk) goes before `--apply --yes` so the gate
/// sees it, and `--json` is always last.
fn tail(mut a: Vec<String>, apply: bool, allow_system: bool) -> Vec<String> {
    if allow_system {
        a.push("--allow-system-disk".into());
    }
    if apply {
        a.extend(["--apply".into(), "--yes".into()]);
    }
    a.push("--json".into());
    a
}

/// `partmove create <disk> --size N [--offset O] [--type T] [--fs F] [--label L] [--letter X|--no-letter]`
pub fn create_args(disk: u32, o: &CreateOpts, apply: bool, allow_system: bool) -> Vec<String> {
    let mut a = vec!["create".into(), disk.to_string(), "--size".into(), o.size.to_string()];
    if let Some(off) = o.offset {
        a.extend(["--offset".into(), off.to_string()]);
    }
    if o.ptype != "data" {
        a.extend(["--type".into(), o.ptype.clone()]);
    }
    if o.fs != "ntfs" {
        a.extend(["--fs".into(), o.fs.clone()]);
    }
    if let Some(l) = &o.label {
        a.extend(["--label".into(), l.clone()]);
    }
    if let Some(l) = &o.letter {
        a.extend(["--letter".into(), l.clone()]);
    } else if o.no_letter {
        a.push("--no-letter".into());
    }
    tail(a, apply, allow_system)
}

/// `partmove delete <disk> <part>`
pub fn delete_args(disk: u32, partition: u32, apply: bool, allow_system: bool) -> Vec<String> {
    tail(vec!["delete".into(), disk.to_string(), partition.to_string()], apply, allow_system)
}

/// `partmove format` options.
#[derive(serde::Deserialize)]
#[serde(default)]
pub struct FormatOpts {
    /// --fs ntfs|fat32|exfat|none
    pub fs: String,
    pub label: Option<String>,
    /// full overwrite instead of quick
    pub full: bool,
}

impl Default for FormatOpts {
    fn default() -> Self {
        Self { fs: "ntfs".into(), label: None, full: false }
    }
}

/// `partmove format <disk> <part> --fs F [--label L] [--full]`
pub fn format_args(disk: u32, partition: u32, o: &FormatOpts, journal: &Path, apply: bool, allow_system: bool) -> Vec<String> {
    let mut a = vec!["format".into(), disk.to_string(), partition.to_string(), "--fs".into(), o.fs.clone()];
    if let Some(l) = &o.label {
        a.extend(["--label".into(), l.clone()]);
    }
    if o.full {
        a.push("--full".into());
    }
    a.extend(["--journal".into(), path_arg(journal)]);
    tail(a, apply, allow_system)
}

/// `partmove resize <disk> <part> --size N`; size None is the bounds probe `--by 0` (the plan
/// carries min_length/max_length without a direction).
pub fn resize_args(disk: u32, partition: u32, size: Option<u64>, journal: &Path, apply: bool, allow_system: bool) -> Vec<String> {
    let mut a = vec!["resize".into(), disk.to_string(), partition.to_string()];
    match size {
        Some(s) => a.extend(["--size".into(), s.to_string()]),
        // a no-change request: its plan fails the size check but still reports
        // min_length / max_length (json-protocol, resize)
        None => a.extend(["--by".into(), "0".into()]),
    }
    a.extend(["--journal".into(), path_arg(journal)]);
    tail(a, apply, allow_system)
}

/// `partmove copy` options (from the copy wizard).
#[derive(serde::Deserialize, Default)]
#[serde(default)]
pub struct CopyOpts {
    /// grow the copy to this length; None = same as source
    pub size: Option<u64>,
    /// --letter X; None = Windows assigns one
    pub letter: Option<String>,
    #[serde(rename = "noVss")]
    pub no_vss: bool,
    #[serde(rename = "noVerify")]
    pub no_verify: bool,
    #[serde(rename = "strictWriters")]
    pub strict_writers: bool,
}

/// `partmove copy <src-disk> <src-part> <dst-disk> [--size N] [--letter X] [--no-vss] [--no-verify] [--strict-writers]`
pub fn copy_args(src_disk: u32, src_part: u32, dst_disk: u32, o: &CopyOpts, journal: &Path, apply: bool, allow_system: bool) -> Vec<String> {
    let mut a = vec!["copy".into(), src_disk.to_string(), src_part.to_string(), dst_disk.to_string()];
    if let Some(s) = o.size {
        a.extend(["--size".into(), s.to_string()]);
    }
    if let Some(l) = &o.letter {
        a.extend(["--letter".into(), l.clone()]);
    }
    if o.no_vss {
        a.push("--no-vss".into());
    }
    if o.no_verify {
        a.push("--no-verify".into());
    }
    if o.strict_writers {
        a.push("--strict-writers".into());
    }
    a.extend(["--journal".into(), path_arg(journal)]);
    tail(a, apply, allow_system)
}

/// `partmove convert <disk> --to gpt|mbr`. `allow_system` unlocks the system
/// disk's MBR -> GPT path (mbr2gpt); the plan refuses every other combination.
pub fn convert_args(disk: u32, to: &str, apply: bool, allow_system: bool) -> Vec<String> {
    tail(vec!["convert".into(), disk.to_string(), "--to".into(), to.into()], apply, allow_system)
}

/// `partmove check` options.
#[derive(serde::Deserialize, Default)]
#[serde(default)]
pub struct CheckOpts {
    /// read the whole partition for unreadable sectors (exclusive with repair)
    pub surface: bool,
    /// `chkdsk /f /x`; the only mode that writes, so the only one with --apply
    pub repair: bool,
}

/// `partmove check <disk> <part> [--surface] [--repair]`.
///
/// A plain check or a surface scan is read-only and runs under the streamed
/// run command without --apply; only `--repair` ever passes apply=true (the
/// CLI itself refuses --apply without --repair).
pub fn check_args(disk: u32, partition: u32, o: &CheckOpts, journal: &Path, apply: bool, allow_system: bool) -> Vec<String> {
    let mut a = vec!["check".into(), disk.to_string(), partition.to_string()];
    if o.surface {
        a.push("--surface".into());
    }
    if o.repair {
        a.push("--repair".into());
    }
    a.extend(["--journal".into(), path_arg(journal)]);
    tail(a, apply && o.repair, allow_system)
}

/// A `--stage <dir>` argument for fsconvert/recluster: an absolute Windows
/// path (`X:\dir` or `\\?\…`/`\\server\…`). The CLI re-validates it fully;
/// rejecting junk here keeps the message next to the input box.
fn stage_dir(s: &str) -> Result<String, String> {
    let s = s.trim();
    let b = s.as_bytes();
    let rooted = b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\';
    if !rooted && !s.starts_with(r"\\") {
        return Err("stage folder must be an absolute path like X:\\dir".into());
    }
    if s.contains('"') {
        return Err("stage folder must not contain a quote".into());
    }
    Ok(s.to_string())
}

/// `partmove fsconvert` options (from the fsconvert wizard).
#[derive(serde::Deserialize, Default)]
#[serde(default)]
pub struct FsconvertOpts {
    /// --to ntfs|fat32
    pub to: String,
    /// --stage <dir>: required for --to fat32, unused for --to ntfs
    pub stage: Option<String>,
    #[serde(rename = "acceptLoss")]
    pub accept_loss: bool,
}

/// `partmove fsconvert <disk> <part> --to T [--stage D] [--accept-loss] --journal <file>`
///
/// The journal path is always passed: an NTFS->FAT32 run stages the files
/// through a stepped journal so a crash can resume.
pub fn fsconvert_args(
    disk: u32,
    partition: u32,
    o: &FsconvertOpts,
    journal: &Path,
    apply: bool,
    allow_system: bool,
) -> Result<Vec<String>, String> {
    let mut a = vec!["fsconvert".into(), disk.to_string(), partition.to_string(), "--to".into(), o.to.clone()];
    if let Some(s) = &o.stage {
        let s = s.trim();
        if !s.is_empty() {
            a.extend(["--stage".into(), stage_dir(s)?]);
        }
    }
    if o.accept_loss {
        a.push("--accept-loss".into());
    }
    a.extend(["--journal".into(), path_arg(journal)]);
    Ok(tail(a, apply, allow_system))
}

/// `partmove recluster <disk> <part> --cluster <bytes> --stage <dir> --journal <file>`:
/// stage every file on another NTFS volume, reformat at the new cluster size,
/// move them back.
pub fn recluster_args(
    disk: u32,
    partition: u32,
    cluster: u64,
    stage: &str,
    journal: &Path,
    apply: bool,
    allow_system: bool,
) -> Result<Vec<String>, String> {
    if !matches!(cluster, 4096 | 8192 | 16384 | 32768 | 65536) {
        return Err("cluster size must be one of 4/8/16/32/64 KiB".into());
    }
    Ok(tail(
        vec![
            "recluster".into(),
            disk.to_string(),
            partition.to_string(),
            "--cluster".into(),
            cluster.to_string(),
            "--stage".into(),
            stage_dir(stage)?,
            "--journal".into(),
            path_arg(journal),
        ],
        apply,
        allow_system,
    ))
}

/// `partmove wipe` options.
#[derive(serde::Deserialize, Default)]
#[serde(default)]
pub struct WipeOpts {
    pub verify: bool,
    pub trim: bool,
}

/// `partmove wipe <disk> [part] [--verify] [--trim]`; partition None = whole disk.
pub fn wipe_args(disk: u32, partition: Option<u32>, o: &WipeOpts, apply: bool, allow_system: bool, expected: Option<&ExpectedDisk>) -> Result<Vec<String>, String> {
    let mut a = vec!["wipe".into(), disk.to_string()];
    if let Some(p) = partition {
        a.push(p.to_string());
    }
    if o.verify {
        a.push("--verify".into());
    }
    if o.trim {
        a.push("--trim".into());
    }
    with_expected_device(tail(a, apply, allow_system), expected)
}

/// `partmove recover <disk> [--deep] [--pick n --apply]`; apply needs a pick.
pub fn recover_args(disk: u32, deep: bool, pick: Option<u64>, journal: &Path, apply: bool, allow_system: bool) -> Result<Vec<String>, String> {
    if apply && pick.is_none() {
        return Err("recover --apply needs --pick".into());
    }
    let mut a = vec!["recover".into(), disk.to_string()];
    if deep {
        a.push("--deep".into());
    }
    if let Some(p) = pick {
        a.extend(["--pick".into(), p.to_string()]);
    }
    a.extend(["--journal".into(), path_arg(journal)]);
    Ok(tail(a, apply, allow_system))
}

/// `partmove align-check <disk>` (read-only).
pub fn align_check_args(disk: u32) -> Vec<String> {
    vec!["align-check".into(), disk.to_string(), "--json".into()]
}

/// One property change from the partition properties dialog.
#[derive(serde::Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum PropOp {
    /// letter <disk> <part> (--set X | --remove)
    Letter { set: Option<String> },
    /// label <disk> <part> <label> ("" clears)
    Label { label: String },
    /// set-type <disk> <part> --type T
    SetType { ty: String },
    /// set-attr <disk> <part> [--hidden|--read-only|--no-automount|--active on|off]
    /// (`active` exists only on MBR; the GPT bits are null there and vice versa)
    SetAttr {
        hidden: Option<bool>,
        read_only: Option<bool>,
        no_automount: Option<bool>,
        active: Option<bool>,
    },
}

/// argv for one property op. Errors here are caller bugs, surfaced like other arg errors.
pub fn prop_args(disk: u32, partition: u32, op: &PropOp, journal: &Path, apply: bool, allow_system: bool) -> Result<Vec<String>, String> {
    let d = disk.to_string();
    let p = partition.to_string();
    let mut a = match op {
        PropOp::Letter { set } => match set {
            Some(l) => vec!["letter".into(), d, p, "--set".into(), one_letter(l)?],
            None => vec!["letter".into(), d, p, "--remove".into()],
        },
        PropOp::Label { label } => vec!["label".into(), d, p, label.clone()],
        PropOp::SetType { ty } => vec!["set-type".into(), d, p, "--type".into(), ty.clone()],
        PropOp::SetAttr { hidden, read_only, no_automount, active } => {
            let mut a = vec!["set-attr".into(), d, p];
            for (flag, v) in
                [("--hidden", hidden), ("--read-only", read_only), ("--no-automount", no_automount), ("--active", active)]
            {
                if let Some(on) = v {
                    a.extend([flag.into(), if *on { "on".into() } else { "off".into() }]);
                }
            }
            if a.len() == 3 {
                return Err("no attribute change".into());
            }
            a
        }
    };
    a.extend(["--journal".into(), path_arg(journal)]);
    Ok(tail(a, apply, allow_system))
}

/// `partmove split` options (from the split wizard).
#[derive(serde::Deserialize, Default)]
#[serde(default)]
pub struct SplitOpts {
    /// root folder names of the source partition, moved to the new one
    pub dirs: Vec<String>,
    pub label: Option<String>,
    /// --letter X for the new partition; None + no_letter false = auto
    pub letter: Option<String>,
    #[serde(rename = "noLetter")]
    pub no_letter: bool,
}

/// One drive letter, as "X", "x" or "X:", to its uppercase letter.
fn one_letter(l: &str) -> Result<String, String> {
    let l = l.trim_end_matches(':');
    if l.len() != 1 || !l.as_bytes()[0].is_ascii_alphabetic() {
        return Err("bad drive letter".into());
    }
    Ok(l.to_ascii_uppercase())
}

/// `partmove split <disk> <part> --dir <name>... [--label L] [--letter X | --no-letter] --journal <file>`
///
/// The wizard only offers root folders, so each dir must be one plain path component; the CLI
/// resolves it against the partition's root.
pub fn split_args(disk: u32, partition: u32, o: &SplitOpts, journal: &Path, apply: bool, allow_system: bool) -> Result<Vec<String>, String> {
    if o.dirs.is_empty() {
        return Err("split needs at least one folder".into());
    }
    let mut a = vec!["split".into(), disk.to_string(), partition.to_string()];
    for d in &o.dirs {
        if d.is_empty() || d == "." || d == ".." || d.contains(['\\', '/', ':']) {
            return Err(format!("bad folder name: {d:?}"));
        }
        a.extend(["--dir".into(), d.clone()]);
    }
    if let Some(l) = o.label.as_deref().filter(|l| !l.is_empty()) {
        a.extend(["--label".into(), l.into()]);
    }
    if let Some(l) = &o.letter {
        a.extend(["--letter".into(), one_letter(l)?]);
    } else if o.no_letter {
        a.push("--no-letter".into());
    }
    a.extend(["--journal".into(), path_arg(journal)]);
    Ok(tail(a, apply, allow_system))
}

/// `partmove merge <disk> <a> <b> --journal <file>`: B's files move into A, B is deleted, A grows.
pub fn merge_args(disk: u32, a: u32, b: u32, journal: &Path, apply: bool, allow_system: bool) -> Vec<String> {
    tail(
        vec!["merge".into(), disk.to_string(), a.to_string(), b.to_string(), "--journal".into(), path_arg(journal)],
        apply,
        allow_system,
    )
}

/// `partmove backup` options (from the backup wizard).
#[derive(serde::Deserialize, Default)]
#[serde(default)]
pub struct BackupOpts {
    /// the image file to write
    pub to: String,
    /// earlier image this is an incremental of; None = a full image
    pub base: Option<String>,
    pub compress: bool,
}

fn no_flag_opt(p: &str, what: &str) -> Result<(), String> {
    if p.trim().is_empty() || p.starts_with("--") {
        return Err(format!("bad {what}"));
    }
    Ok(())
}

/// `partmove backup <disk> <part> --to <image> [--compress] [--base <img>]`
pub fn backup_args(disk: u32, partition: u32, o: &BackupOpts, apply: bool, allow_system: bool) -> Result<Vec<String>, String> {
    no_flag_opt(&o.to, "image path")?;
    let mut a = vec!["backup".into(), disk.to_string(), partition.to_string(), "--to".into(), o.to.clone()];
    if let Some(b) = &o.base {
        no_flag_opt(b, "base image")?;
        a.extend(["--base".into(), b.clone()]);
    }
    if o.compress {
        a.push("--compress".into());
    }
    Ok(tail(a, apply, allow_system))
}

/// `partmove restore` options (from the restore wizard).
#[derive(serde::Deserialize, Default)]
#[serde(default)]
pub struct RestoreOpts {
    /// the image file to restore (the chain tip for an incremental)
    pub image: String,
    /// target partition number for --part; None means --new
    pub partition: Option<u32>,
    /// free-extent grow for --new: None = the image's own length
    pub size: Option<u64>,
    /// partition-relative start for --new; None = first fit
    pub offset: Option<u64>,
    /// override the chain tip's recorded base
    pub base: Option<String>,
    pub keep_guids: bool,
}

/// `partmove restore <image> <disk> (--part <n> | --new) [--size N] [--offset O] [--base <img>] [--keep-guids]`
pub fn restore_args(image: &str, disk: u32, o: &RestoreOpts, apply: bool, allow_system: bool, expected: Option<&ExpectedDisk>) -> Result<Vec<String>, String> {
    no_flag_opt(image, "image path")?;
    let mut a = vec!["restore".into(), image.into(), disk.to_string()];
    match o.partition {
        Some(n) => a.extend(["--part".into(), n.to_string()]),
        None => a.push("--new".into()),
    }
    if let Some(s) = o.size {
        a.extend(["--size".into(), s.to_string()]);
    }
    if let Some(off) = o.offset {
        a.extend(["--offset".into(), off.to_string()]);
    }
    if let Some(b) = &o.base {
        no_flag_opt(b, "base image")?;
        a.extend(["--base".into(), b.clone()]);
    }
    if o.keep_guids {
        a.push("--keep-guids".into());
    }
    with_expected_device(tail(a, apply, allow_system), expected)
}

/// `partmove schedule add` options (from the schedule wizard).
#[derive(Clone, serde::Deserialize, Default)]
#[serde(default)]
pub struct ScheduleOpts {
    /// the image folder (--dir); a folder that does not exist yet is created
    /// by add, born SYSTEM/Administrators-only
    pub dir: String,
    /// "daily" or "weekly:<mon,tue,...>"
    pub every: String,
    /// "HH:MM" local time
    pub at: String,
    /// --full-every N; None = the CLI's default (7)
    pub full_every: Option<u64>,
    /// --keep-chains K; None = the CLI's default (2)
    pub keep_chains: Option<u64>,
    pub compress: bool,
    /// --name; None = d<disk>p<part>
    pub name: Option<String>,
}

/// `[A-Za-z0-9_-]{1,32}` — the name doubles as the task name and image-file
/// prefix, so it stays inside every syntax that embeds it (schedule::valid_name).
/// A leading `-` is refused too: it would parse as a flag, not a name.
fn sched_name_ok(s: &str) -> bool {
    !s.is_empty() && !s.starts_with('-') && s.len() <= 32
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

const SCHED_DAYS: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];

/// `daily` or `weekly:<mon,tue,...>` with at least one weekday (schedule::parse_every).
fn sched_every_ok(s: &str) -> bool {
    if s.eq_ignore_ascii_case("daily") {
        return true;
    }
    let Some(rest) = s.strip_prefix("weekly:") else { return false };
    let mut n = 0usize;
    for d in rest.split(',') {
        if !SCHED_DAYS.iter().any(|w| d.eq_ignore_ascii_case(w)) {
            return false;
        }
        n += 1;
    }
    n > 0
}

/// strict `HH:MM` (schedule::parse_at).
fn sched_at_ok(s: &str) -> bool {
    if s.len() != 5 {
        return false;
    }
    let Some((h, m)) = s.split_once(':') else { return false };
    matches!(h.parse::<u8>(), Ok(h) if h <= 23) && matches!(m.parse::<u8>(), Ok(m) if m <= 59)
}

/// `partmove schedule add <disk> <part> --dir <folder> --every E --at T
/// [--full-every N] [--keep-chains K] [--compress] [--name <id>]`
///
/// There is no --allow-system-disk: parse_opts accepts the global flag but
/// cmd_sched_add never consults it — the source partition is only read, and
/// backing up the running Windows' disk is the schedule's main use.
pub fn schedule_add_args(disk: u32, partition: u32, o: &ScheduleOpts, apply: bool) -> Result<Vec<String>, String> {
    no_flag_opt(&o.dir, "folder")?;
    if !sched_every_ok(&o.every) {
        return Err("every must be daily or weekly:<mon,tue,...>".into());
    }
    if !sched_at_ok(&o.at) {
        return Err("at must be HH:MM".into());
    }
    if o.full_every.is_some_and(|n| n < 1) {
        return Err("--full-every must be 1 or more".into());
    }
    if o.keep_chains.is_some_and(|n| n < 1) {
        return Err("--keep-chains must be 1 or more".into());
    }
    let mut a = vec![
        "schedule".into(),
        "add".into(),
        disk.to_string(),
        partition.to_string(),
        "--dir".into(),
        o.dir.clone(),
        "--every".into(),
        o.every.clone(),
        "--at".into(),
        o.at.clone(),
    ];
    if let Some(n) = o.full_every {
        a.extend(["--full-every".into(), n.to_string()]);
    }
    if let Some(k) = o.keep_chains {
        a.extend(["--keep-chains".into(), k.to_string()]);
    }
    if o.compress {
        a.push("--compress".into());
    }
    if let Some(n) = o.name.as_deref().filter(|n| !n.is_empty()) {
        // a leading '-' survives the name rule but reads as a flag
        if n.starts_with('-') || !sched_name_ok(n) {
            return Err(format!("bad schedule name {n:?}"));
        }
        a.extend(["--name".into(), n.into()]);
    }
    Ok(tail(a, apply, false))
}

/// `partmove schedule list --json` — one document; the GUI reads it read-only.
pub fn schedule_list_args() -> Vec<String> {
    vec!["schedule".into(), "list".into(), "--json".into()]
}

/// `partmove schedule run <name> [--apply --yes] --json`
pub fn schedule_run_args(name: &str, apply: bool) -> Result<Vec<String>, String> {
    if !sched_name_ok(name) {
        return Err(format!("bad schedule name {name:?}"));
    }
    Ok(tail(vec!["schedule".into(), "run".into(), name.into()], apply, false))
}

/// `partmove schedule remove <name> [--apply --yes] --json`
pub fn schedule_remove_args(name: &str, apply: bool) -> Result<Vec<String>, String> {
    if !sched_name_ok(name) {
        return Err(format!("bad schedule name {name:?}"));
    }
    Ok(tail(vec!["schedule".into(), "remove".into(), name.into()], apply, false))
}

/// `partmove image-info <image> [--verify] [--base <img>]` (read-only document).
pub fn image_info_args(image: &str, verify: bool, base: Option<&str>) -> Result<Vec<String>, String> {
    no_flag_opt(image, "image path")?;
    let mut a = vec!["image-info".into(), image.into()];
    if verify {
        a.push("--verify".into());
    }
    if let Some(b) = base {
        no_flag_opt(b, "base image")?;
        a.extend(["--base".into(), b.into()]);
    }
    a.push("--json".into());
    Ok(a)
}

/// "X:\" for a volume letter given as "X" or "X:".
pub fn drive_root(letter: &str) -> Result<String, String> {
    Ok(format!("{}:\\", one_letter(letter)?))
}

/// Whether a root directory is offered in the split folder list: never the volume's own
/// metadata folders, nor hidden+system ones (Windows' protected folders).
pub fn offer_root_dir(name: &str, attrs: u32) -> bool {
    const HIDDEN: u32 = 0x2;
    const SYSTEM: u32 = 0x4;
    let meta = ["System Volume Information", "$RECYCLE.BIN"].iter().any(|m| name.eq_ignore_ascii_case(m));
    !meta && attrs & (HIDDEN | SYSTEM) != (HIDDEN | SYSTEM)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::PathBuf;

    const MIB: u64 = 1 << 20;
    const GIB: u64 = 1 << 30;

    fn jpath() -> PathBuf {
        PathBuf::from(r"C:\ProgramData\disk-manage\partmove.journal")
    }

    #[test]
    fn disks_is_json_listing() {
        assert_eq!(disks_args(), ["disks", "--json"]);
    }

    #[test]
    fn list_takes_disk_number() {
        assert_eq!(list_args(3), ["list", "3", "--json"]);
    }

    #[test]
    fn journal_query() {
        assert_eq!(
            journal_args(&jpath()),
            [
                "journal",
                "--journal",
                r"C:\ProgramData\disk-manage\partmove.journal",
                "--json"
            ]
        );
    }

    #[test]
    fn move_plan_is_dry_run() {
        let a = move_args(2, 4, 1_000_000_000, &jpath(), false, false, false);
        assert_eq!(
            a,
            [
                "move", "2", "4", "--to", "1000000000", "--journal",
                r"C:\ProgramData\disk-manage\partmove.journal", "--json"
            ]
        );
        assert!(!a.contains(&"--apply".to_string()));
    }

    #[test]
    fn move_apply_adds_yes_before_json() {
        let a = move_args(2, 4, 42, &jpath(), true, false, false);
        assert_eq!(&a[a.len() - 3..], ["--apply", "--yes", "--json"]);
    }

    #[test]
    fn move_system_disk_flag() {
        let a = move_args(0, 4, 42, &jpath(), true, true, false);
        assert!(a.contains(&"--allow-system-disk".to_string()));
        // flag must come before --apply so the gate sees it
        let i = a.iter().position(|s| s == "--allow-system-disk").unwrap();
        let j = a.iter().position(|s| s == "--apply").unwrap();
        assert!(i < j);
        let b = move_args(0, 4, 42, &jpath(), true, false, false);
        assert!(!b.contains(&"--allow-system-disk".to_string()));
    }

    #[test]
    fn move_preos_only_when_asked() {
        let plain = move_args(0, 3, 42, &jpath(), false, true, false);
        assert!(!plain.contains(&"--preos".to_string()));
        let preos = move_args(0, 3, 42, &jpath(), true, true, true);
        let i = preos.iter().position(|s| s == "--preos").unwrap();
        // after --allow-system-disk, before --apply
        assert!(i > preos.iter().position(|s| s == "--allow-system-disk").unwrap());
        assert!(i < preos.iter().position(|s| s == "--apply").unwrap());
    }

    #[test]
    fn preos_argv() {
        assert_eq!(preos_args("status"), ["preos", "--status", "--json"]);
        assert_eq!(preos_args("cancel"), ["preos", "--cancel", "--json"]);
        assert_eq!(preos_args("rearm"), ["preos", "--rearm", "--json"]);
        // unknown actions fall back to the read-only --status, never to a flag
        // that would change the reservation
        assert_eq!(preos_args("bogus"), ["preos", "--status", "--json"]);
    }

    #[test]
    fn media_argv() {
        let v = |d: MediaDest| media_args(&d, false, false);
        assert_eq!(
            v(MediaDest::Volume { letter: "e:".into() }).unwrap(),
            ["media", "--to", "E:", "--json"]
        );
        assert_eq!(
            v(MediaDest::Dir { dir: r"D:\pe".into() }).unwrap(),
            ["media", "--dir", r"D:\pe", "--json"]
        );
        assert_eq!(
            v(MediaDest::Iso { file: r"D:\pe.iso".into() }).unwrap(),
            ["media", "--iso", r"D:\pe.iso", "--json"]
        );
        assert_eq!(
            media_args(&MediaDest::Volume { letter: "E:".into() }, true, true).unwrap(),
            ["media", "--to", "E:", "--overwrite", "--apply", "--yes", "--json"]
        );
        for bad in ["", "E", "E\\", "1:", "EE:", "--apply"] {
            assert!(media_args(&MediaDest::Volume { letter: bad.into() }, false, false).is_err(), "{bad}");
        }
        assert!(media_args(&MediaDest::Dir { dir: " ".into() }, false, false).is_err());
        assert!(media_args(&MediaDest::Iso { file: "".into() }, false, false).is_err());
    }

    #[test]
    fn restart_argv() {
        assert_eq!(
            restart_args(10, "disk-manage: preos"),
            ["/r", "/t", "10", "/d", "p:2:4", "/c", "disk-manage: preos"]
        );
        assert_eq!(restart_args(60, "x")[2], "60");
    }

    #[test]
    fn diag_argv() {
        assert_eq!(
            diag_args(Path::new(r"C:\ProgramData\disk-manage\diag\x.zip")),
            ["diag", "--out", r"C:\ProgramData\disk-manage\diag\x.zip", "--json"]
        );
        let lines = vec![Line::Event(json!({"event":"diag","zip":"x.zip","files":[]}))];
        assert_eq!(event_or_doc(lines).unwrap()["zip"], "x.zip");
    }

    #[test]
    fn event_or_doc_takes_the_single_event() {
        let lines = vec![Line::Event(json!({"event":"cancelled"}))];
        assert_eq!(event_or_doc(lines).unwrap()["event"], "cancelled");
        let lines = vec![
            Line::Event(json!({"event":"armed","message":"armed again"})),
            Line::Noise("x".into()),
        ];
        assert_eq!(event_or_doc(lines).unwrap()["message"], "armed again");
        let lines = vec![Line::Event(json!({"event":"error","message":"no PreOS queue to cancel"}))];
        assert_eq!(event_or_doc(lines).unwrap_err(), "no PreOS queue to cancel");
        let lines = vec![Line::Doc(json!({"version":1,"error":"no PreOS queue"}))];
        assert!(event_or_doc(lines).is_err());
        assert!(event_or_doc(vec![]).is_err());
    }

    #[test]
    fn plan_or_blocked_keeps_the_plan_with_the_refusal() {
        // `media` emits the plan (with oscdimg/free) and then refuses; the GUI
        // needs both halves
        let lines = vec![
            Line::Event(json!({"event":"plan","op":"media","oscdimg":null,"free":100})),
            Line::Event(json!({"event":"error","message":"--iso needs the ADK's oscdimg.exe"})),
        ];
        let p = plan_or_blocked(lines).unwrap();
        assert_eq!(p["blocked"], "--iso needs the ADK's oscdimg.exe");
        assert_eq!(p["free"], 100);
        // an error with no plan at all still fails
        let lines = vec![Line::Event(json!({"event":"error","message":"boom"}))];
        assert_eq!(plan_or_blocked(lines).unwrap_err(), "boom");
    }

    #[test]
    fn alloc_plan_is_dry_run() {
        let a = alloc_args(0, 5, 3, 30u64 << 30, &jpath(), false, true);
        assert_eq!(
            a,
            [
                "allocate", "0", "--from", "5", "--to", "3", "--size", "32212254720", "--journal",
                r"C:\ProgramData\disk-manage\partmove.journal", "--allow-system-disk", "--json"
            ]
        );
        let b = alloc_args(0, 5, 3, 30u64 << 30, &jpath(), true, true);
        assert_eq!(&b[b.len() - 3..], ["--apply", "--yes", "--json"]);
        assert!(!alloc_args(4, 4, 2, 1 << 20, &jpath(), false, false).contains(&"--allow-system-disk".to_string()));
    }

    #[test]
    fn resume_apply() {
        let a = resume_args(&jpath(), true, false);
        assert_eq!(
            a,
            [
                "resume",
                "--journal",
                r"C:\ProgramData\disk-manage\partmove.journal",
                "--apply",
                "--yes",
                "--json"
            ]
        );
        let b = resume_args(&jpath(), true, true);
        assert!(b.contains(&"--allow-system-disk".to_string()));
    }

    #[test]
    fn clone_minimal_plan() {
        let a = clone_args(0, 5, &CloneOpts::default(), false, None).unwrap();
        assert_eq!(a, ["clone", "0", "5", "--json"]);
    }

    #[test]
    fn apply_forwards_the_planned_target_identity_and_layout() {
        let expected = ExpectedDisk {
            serial: "SN-01".into(),
            size: 4 << 30,
            disk_guid: Some("01010101-0101-0101-0101-010101010101".into()),
            parts: vec![ExpectedPart { number: 2, start: 1 << 20, length: 3 << 30, id: Some("02020202-0202-0202-0202-020202020202".into()) }],
        };
        let args = wipe_args(5, Some(2), &WipeOpts::default(), true, false, Some(&expected)).unwrap();
        assert_eq!(
            args[args.iter().position(|a| a == "--expect-device").unwrap() + 1],
            "v2:4294967296:534e2d3031:01010101-0101-0101-0101-010101010101:2,1048576,3221225472,02020202-0202-0202-0202-020202020202"
        );
    }

    #[test]
    fn clone_all_flags_apply() {
        let o = CloneOpts {
            grow_c: true,
            no_verify: true,
            strict_writers: true,
            ..Default::default()
        };
        let a = clone_args(0, 5, &o, true, None).unwrap();
        assert_eq!(
            a,
            [
                "clone", "0", "5", "--grow-c", "--no-verify", "--strict-writers", "--apply",
                "--yes", "--json"
            ]
        );
    }

    #[test]
    fn clone_decrypt_conflicts_no_vss() {
        let o = CloneOpts {
            decrypt: true,
            no_vss: true,
            ..Default::default()
        };
        assert!(clone_args(0, 5, &o, true, None).is_err());
        let o2 = CloneOpts {
            decrypt: true,
            ..Default::default()
        };
        let a = clone_args(0, 5, &o2, false, None).unwrap();
        assert_eq!(a, ["clone", "0", "5", "--decrypt", "--json"]);
    }

    #[test]
    fn parse_event_line() {
        let l = parse_line(r#"{"event":"progress","done":5,"total":10}"#);
        match l {
            Line::Event(v) => assert_eq!(v["event"], "progress"),
            other => panic!("expected event, got {other:?}"),
        }
    }

    #[test]
    fn parse_doc_line() {
        let l = parse_line(r#"{"version":1,"exists":false}"#);
        match l {
            Line::Doc(v) => assert_eq!(v["version"], 1),
            other => panic!("expected doc, got {other:?}"),
        }
    }

    #[test]
    fn parse_noise() {
        assert_eq!(
            parse_line("plan: disk 0 partition #3"),
            Line::Noise("plan: disk 0 partition #3".into())
        );
        assert_eq!(parse_line(""), Line::Noise("".into()));
    }

    #[test]
    fn plan_or_doc_returns_plan_event() {
        let lines = vec![
            Line::Event(json!({"event":"plan","disk":1})),
            Line::Event(json!({"event":"dry_run"})),
        ];
        assert_eq!(plan_or_doc(lines).unwrap()["disk"], 1);
    }

    #[test]
    fn plan_or_doc_returns_doc() {
        let lines = vec![Line::Doc(json!({"version":1,"exists":false}))];
        assert_eq!(plan_or_doc(lines).unwrap()["exists"], false);
    }

    #[test]
    fn plan_or_doc_surfaces_error_event() {
        let lines = vec![
            Line::Event(json!({"event":"plan"})),
            Line::Event(json!({"event":"error","message":"disk 0 is an MBR disk"})),
        ];
        assert_eq!(plan_or_doc(lines).unwrap_err(), "disk 0 is an MBR disk");
    }

    #[test]
    fn plan_or_doc_keeps_a_plan_blocked_by_checks() {
        let lines = vec![
            Line::Event(json!({"event":"plan","checks":[
                {"id":"size","status":"ok"},
                {"id":"pagefile","status":"fail","action":{"kind":"pagefile_off","letters":["D:"]}}]})),
            Line::Event(json!({"event":"error","message":"pre-check failed: ページファイル — D:"})),
        ];
        let p = plan_or_doc(lines).unwrap();
        assert_eq!(p["blocked"], "pre-check failed: ページファイル — D:");
        assert_eq!(p["checks"][1]["action"]["kind"], "pagefile_off");
        // all checks passed but the run failed anyway: still an error
        let lines = vec![
            Line::Event(json!({"event":"plan","checks":[{"id":"size","status":"ok"}]})),
            Line::Event(json!({"event":"error","message":"boom"})),
        ];
        assert_eq!(plan_or_doc(lines).unwrap_err(), "boom");
    }

    #[test]
    fn pagefile_off_args_validates_letters() {
        assert_eq!(
            pagefile_off_args(&["d:".into()]).unwrap(),
            ["pagefile", "--off", "D:", "--apply", "--yes", "--json"]
        );
        assert_eq!(pagefile_off_args(&["D:".into(), "E:".into()]).unwrap().len(), 8);
        for bad in ["", "D", "D:\\", "--apply", "1:", "DD:"] {
            assert!(pagefile_off_args(&[bad.into()]).is_err(), "{bad}");
        }
        assert!(pagefile_off_args(&[]).is_err());
    }

    #[test]
    fn hibernate_off_is_apply_yes() {
        assert_eq!(hibernate_off_args(), ["hibernate", "--off", "--apply", "--yes", "--json"]);
    }

    #[test]
    fn shadows_delete_args_validates_the_volume() {
        assert_eq!(
            shadows_delete_args("d:").unwrap(),
            ["shadows", "--delete", "d:", "--apply", "--yes", "--json"]
        );
        assert_eq!(
            shadows_delete_args(r"\\?\Volume{11111111-2222-3333-4444-555555555555}").unwrap()[1],
            "--delete"
        );
        assert!(shadows_delete_args(r"\\?\Volume{11111111-2222-3333-4444-555555555555}\").is_ok());
        for bad in ["", "D", "--apply", "C:\\", r"\\?\C:\", "Volume{guid}", "D: && format"] {
            assert!(shadows_delete_args(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn plan_or_doc_surfaces_doc_error() {
        let lines = vec![Line::Doc(json!({"version":1,"error":"no such disk"}))];
        assert_eq!(plan_or_doc(lines).unwrap_err(), "no such disk");
    }

    #[test]
    fn plan_or_doc_empty() {
        assert!(plan_or_doc(vec![]).is_err());
        assert!(plan_or_doc(vec![Line::Noise("x".into())]).is_err());
    }

    #[test]
    fn create_argv() {
        let o = CreateOpts { size: 20 * GIB, offset: None, ptype: "data".into(), fs: "ntfs".into(), label: Some("Data".into()), letter: Some("R".into()), no_letter: false };
        assert_eq!(
            create_args(3, &o, true, false),
            ["create", "3", "--size", "21474836480", "--label", "Data", "--letter", "R", "--apply", "--yes", "--json"]
                .iter().map(|s| s.to_string()).collect::<Vec<_>>()
        );
        let o2 = CreateOpts { size: MIB, offset: Some(2 * MIB), ptype: "recovery".into(), fs: "none".into(), label: None, letter: None, no_letter: true };
        assert_eq!(
            create_args(2, &o2, false, true),
            ["create", "2", "--size", "1048576", "--offset", "2097152", "--type", "recovery", "--fs", "none", "--no-letter", "--allow-system-disk", "--json"]
                .iter().map(|s| s.to_string()).collect::<Vec<_>>()
        );
    }

    #[test]
    fn delete_argv() {
        assert_eq!(delete_args(4, 2, false, false), ["delete", "4", "2", "--json"].iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(
            delete_args(0, 5, true, true),
            ["delete", "0", "5", "--allow-system-disk", "--apply", "--yes", "--json"].iter().map(|s| s.to_string()).collect::<Vec<_>>()
        );
    }

    #[test]
    fn format_argv() {
        let o = FormatOpts { fs: "exfat".into(), label: Some("USB".into()), full: true };
        assert_eq!(
            format_args(2, 1, &o, &jpath(), true, false),
            ["format", "2", "1", "--fs", "exfat", "--label", "USB", "--full", "--journal", r"C:\ProgramData\disk-manage\partmove.journal", "--apply", "--yes", "--json"]
                .iter().map(|s| s.to_string()).collect::<Vec<_>>()
        );
    }

    #[test]
    fn resize_argv() {
        // no --size is the dry-run bounds probe
        assert_eq!(resize_args(0, 5, None, &jpath(), false, true), ["resize", "0", "5", "--by", "0", "--journal", r"C:\ProgramData\disk-manage\partmove.journal", "--allow-system-disk", "--json"].iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(
            resize_args(0, 5, Some(150 * GIB), &jpath(), true, true),
            ["resize", "0", "5", "--size", "161061273600", "--journal", r"C:\ProgramData\disk-manage\partmove.journal", "--allow-system-disk", "--apply", "--yes", "--json"]
                .iter().map(|s| s.to_string()).collect::<Vec<_>>()
        );
    }

    #[test]
    fn copy_argv() {
        let o = CopyOpts::default();
        assert_eq!(copy_args(0, 5, 3, &o, &jpath(), false, true), ["copy", "0", "5", "3", "--journal", r"C:\ProgramData\disk-manage\partmove.journal", "--allow-system-disk", "--json"].iter().map(|s| s.to_string()).collect::<Vec<_>>());
        let o2 = CopyOpts { size: Some(100 * GIB), letter: Some("E".into()), no_vss: true, no_verify: true, strict_writers: true };
        assert_eq!(
            copy_args(0, 5, 3, &o2, &jpath(), true, true),
            ["copy", "0", "5", "3", "--size", "107374182400", "--letter", "E", "--no-vss", "--no-verify", "--strict-writers", "--journal", r"C:\ProgramData\disk-manage\partmove.journal", "--allow-system-disk", "--apply", "--yes", "--json"]
                .iter().map(|s| s.to_string()).collect::<Vec<_>>()
        );
    }

    #[test]
    fn convert_argv() {
        assert_eq!(convert_args(4, "gpt", false, false), ["convert", "4", "--to", "gpt", "--json"].iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(
            convert_args(4, "mbr", true, false),
            ["convert", "4", "--to", "mbr", "--apply", "--yes", "--json"].iter().map(|s| s.to_string()).collect::<Vec<_>>()
        );
        // a system disk goes through --allow-system-disk (mbr2gpt path, MBR->GPT only)
        assert_eq!(
            convert_args(0, "gpt", true, true),
            ["convert", "0", "--to", "gpt", "--allow-system-disk", "--apply", "--yes", "--json"].iter().map(|s| s.to_string()).collect::<Vec<_>>()
        );
    }

    #[test]
    fn wipe_argv() {
        let o = WipeOpts { verify: true, trim: false };
        assert_eq!(
            wipe_args(3, Some(1), &o, true, false, None).unwrap(),
            ["wipe", "3", "1", "--verify", "--apply", "--yes", "--json"].iter().map(|s| s.to_string()).collect::<Vec<_>>()
        );
        let o2 = WipeOpts { verify: true, trim: true };
        assert_eq!(
            wipe_args(2, None, &o2, false, false, None).unwrap(),
            ["wipe", "2", "--verify", "--trim", "--json"].iter().map(|s| s.to_string()).collect::<Vec<_>>()
        );
    }

    #[test]
    fn recover_argv() {
        assert!(recover_args(3, false, None, &jpath(), true, false).is_err());
        assert_eq!(
            recover_args(3, true, None, &jpath(), false, false).unwrap(),
            ["recover", "3", "--deep", "--journal", r"C:\ProgramData\disk-manage\partmove.journal", "--json"].iter().map(|s| s.to_string()).collect::<Vec<_>>()
        );
        assert_eq!(
            recover_args(3, true, Some(2), &jpath(), true, true).unwrap(),
            ["recover", "3", "--deep", "--pick", "2", "--journal", r"C:\ProgramData\disk-manage\partmove.journal", "--allow-system-disk", "--apply", "--yes", "--json"]
                .iter().map(|s| s.to_string()).collect::<Vec<_>>()
        );
    }

    #[test]
    fn align_check_argv() {
        assert_eq!(align_check_args(0), ["align-check", "0", "--json"].iter().map(|s| s.to_string()).collect::<Vec<_>>());
    }

    #[test]
    fn prop_argv() {
        assert_eq!(
            prop_args(0, 3, &PropOp::Letter { set: Some("r:".into()) }, &jpath(), true, true).unwrap(),
            ["letter", "0", "3", "--set", "R", "--journal", r"C:\ProgramData\disk-manage\partmove.journal", "--allow-system-disk", "--apply", "--yes", "--json"].iter().map(|s| s.to_string()).collect::<Vec<_>>()
        );
        assert_eq!(
            prop_args(0, 3, &PropOp::Letter { set: None }, &jpath(), false, false).unwrap(),
            ["letter", "0", "3", "--remove", "--journal", r"C:\ProgramData\disk-manage\partmove.journal", "--json"].iter().map(|s| s.to_string()).collect::<Vec<_>>()
        );
        assert_eq!(
            prop_args(0, 3, &PropOp::Label { label: "動画".into() }, &jpath(), true, true).unwrap(),
            ["label", "0", "3", "動画", "--journal", r"C:\ProgramData\disk-manage\partmove.journal", "--allow-system-disk", "--apply", "--yes", "--json"].iter().map(|s| s.to_string()).collect::<Vec<_>>()
        );
        assert_eq!(
            prop_args(0, 3, &PropOp::SetType { ty: "recovery".into() }, &jpath(), true, true).unwrap(),
            ["set-type", "0", "3", "--type", "recovery", "--journal", r"C:\ProgramData\disk-manage\partmove.journal", "--allow-system-disk", "--apply", "--yes", "--json"].iter().map(|s| s.to_string()).collect::<Vec<_>>()
        );
        assert_eq!(
            prop_args(0, 3, &PropOp::SetAttr { hidden: Some(true), read_only: None, no_automount: Some(false), active: None }, &jpath(), true, true).unwrap(),
            ["set-attr", "0", "3", "--hidden", "on", "--no-automount", "off", "--journal", r"C:\ProgramData\disk-manage\partmove.journal", "--allow-system-disk", "--apply", "--yes", "--json"]
                .iter().map(|s| s.to_string()).collect::<Vec<_>>()
        );
        assert_eq!(
            prop_args(4, 1, &PropOp::SetAttr { hidden: None, read_only: None, no_automount: None, active: Some(true) }, &jpath(), false, false).unwrap(),
            ["set-attr", "4", "1", "--active", "on", "--journal", r"C:\ProgramData\disk-manage\partmove.journal", "--json"].iter().map(|s| s.to_string()).collect::<Vec<_>>()
        );
        assert!(prop_args(0, 3, &PropOp::SetAttr { hidden: None, read_only: None, no_automount: None, active: None }, &jpath(), false, false).is_err());
        assert!(prop_args(0, 3, &PropOp::Letter { set: Some("AB".into()) }, &jpath(), false, false).is_err());
    }

    const J: &str = r"C:\ProgramData\disk-manage\partmove.journal";

    fn argv(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn split_argv() {
        let o = SplitOpts { dirs: vec!["Photos".into(), "My Videos".into()], label: Some("Media".into()), letter: Some("m:".into()), no_letter: false };
        assert_eq!(
            split_args(4, 2, &o, &jpath(), true, true).unwrap(),
            argv(&["split", "4", "2", "--dir", "Photos", "--dir", "My Videos", "--label", "Media", "--letter", "M",
                "--journal", J, "--allow-system-disk", "--apply", "--yes", "--json"])
        );
        let o = SplitOpts { dirs: vec!["-x".into()], label: Some(String::new()), letter: None, no_letter: true };
        // a dash-led name is still a value: parse_opts takes the word after --dir unconditionally
        assert_eq!(
            split_args(4, 2, &o, &jpath(), false, false).unwrap(),
            argv(&["split", "4", "2", "--dir", "-x", "--no-letter", "--journal", J, "--json"])
        );
        assert!(split_args(4, 2, &SplitOpts::default(), &jpath(), false, false).is_err());
        for bad in ["", ".", "..", r"a\b", "a/b", "C:x"] {
            let o = SplitOpts { dirs: vec![bad.into()], ..Default::default() };
            assert!(split_args(4, 2, &o, &jpath(), false, false).is_err(), "{bad:?}");
        }
        let o = SplitOpts { dirs: vec!["a".into()], letter: Some("MN".into()), ..Default::default() };
        assert!(split_args(4, 2, &o, &jpath(), false, false).is_err());
    }

    #[test]
    fn merge_argv() {
        assert_eq!(
            merge_args(5, 1, 2, &jpath(), false, false),
            argv(&["merge", "5", "1", "2", "--journal", J, "--json"])
        );
        assert_eq!(
            merge_args(5, 1, 2, &jpath(), true, true),
            argv(&["merge", "5", "1", "2", "--journal", J, "--allow-system-disk", "--apply", "--yes", "--json"])
        );
    }

    #[test]
    fn root_dirs() {
        assert_eq!(drive_root("i:").unwrap(), r"I:\");
        assert_eq!(drive_root("D").unwrap(), r"D:\");
        assert!(drive_root("").is_err());
        assert!(drive_root("12").is_err());
        assert!(offer_root_dir("Photos", 0x10));
        assert!(offer_root_dir("Hidden only", 0x12));
        assert!(offer_root_dir("System only", 0x14));
        assert!(!offer_root_dir("Protected", 0x16));
        assert!(!offer_root_dir("system volume information", 0x10));
        assert!(!offer_root_dir("$Recycle.Bin", 0x10));
    }

    #[test]
    fn backup_argv() {
        let full = BackupOpts { to: r"E:\img\full.pmimg".into(), ..Default::default() };
        assert_eq!(
            backup_args(2, 3, &full, false, false).unwrap(),
            ["backup", "2", "3", "--to", r"E:\img\full.pmimg", "--json"]
        );
        let inc = BackupOpts {
            to: r"E:\img\incr.pmimg".into(),
            base: Some(r"E:\img\full.pmimg".into()),
            compress: true,
        };
        assert_eq!(
            backup_args(2, 3, &inc, true, true).unwrap(),
            [
                "backup", "2", "3", "--to", r"E:\img\incr.pmimg", "--base", r"E:\img\full.pmimg",
                "--compress", "--allow-system-disk", "--apply", "--yes", "--json"
            ]
        );
        assert!(backup_args(2, 3, &BackupOpts { to: " ".into(), ..Default::default() }, false, false).is_err());
        assert!(backup_args(2, 3, &BackupOpts { to: "--apply".into(), ..Default::default() }, false, false).is_err());
    }

    #[test]
    fn restore_argv() {
        let o = RestoreOpts { image: r"E:\img\full.pmimg".into(), partition: Some(4), ..Default::default() };
        assert_eq!(
            restore_args(&o.image, 1, &o, false, false, None).unwrap(),
            ["restore", r"E:\img\full.pmimg", "1", "--part", "4", "--json"]
        );
        let n = RestoreOpts {
            image: r"E:\img\incr.pmimg".into(),
            partition: None,
            size: Some(1 << 30),
            base: Some(r"E:\img\full.pmimg".into()),
            keep_guids: true,
            ..Default::default()
        };
        assert_eq!(
            restore_args(&n.image, 1, &n, true, false, None).unwrap(),
            [
                "restore", r"E:\img\incr.pmimg", "1", "--new", "--size", "1073741824",
                "--base", r"E:\img\full.pmimg", "--keep-guids", "--apply", "--yes", "--json"
            ]
        );
        assert!(restore_args("--new", 1, &n, false, false, None).is_err());
        let bad = RestoreOpts { image: n.image.clone(), base: Some("--part".into()), ..Default::default() };
        assert!(restore_args(&bad.image, 1, &bad, false, false, None).is_err());
    }

    #[test]
    fn image_info_argv() {
        assert_eq!(
            image_info_args(r"E:\img\full.pmimg", false, None).unwrap(),
            ["image-info", r"E:\img\full.pmimg", "--json"]
        );
        assert_eq!(
            image_info_args(r"E:\img\incr.pmimg", true, Some(r"E:\img\full.pmimg")).unwrap(),
            ["image-info", r"E:\img\incr.pmimg", "--verify", "--base", r"E:\img\full.pmimg", "--json"]
        );
        assert!(image_info_args("--verify", false, None).is_err());
    }

    #[test]
    fn schedule_add_argv() {
        let o = ScheduleOpts {
            dir: r"E:\backups".into(),
            every: "daily".into(),
            at: "03:30".into(),
            ..Default::default()
        };
        // the plain dry run: defaults are the CLI's, not repeated
        assert_eq!(
            schedule_add_args(1, 4, &o, false).unwrap(),
            argv(&["schedule", "add", "1", "4", "--dir", r"E:\backups", "--every", "daily", "--at", "03:30", "--json"])
        );
        // every option set, --apply carries --yes (the GUI confirms, the CLI does not)
        let o = ScheduleOpts {
            dir: r"E:\backups".into(),
            every: "weekly:mon,fri".into(),
            at: "23:59".into(),
            full_every: Some(4),
            keep_chains: Some(3),
            compress: true,
            name: Some("media".into()),
        };
        assert_eq!(
            schedule_add_args(0, 2, &o, true).unwrap(),
            argv(&["schedule", "add", "0", "2", "--dir", r"E:\backups", "--every", "weekly:mon,fri", "--at", "23:59",
                "--full-every", "4", "--keep-chains", "3", "--compress", "--name", "media", "--apply", "--yes", "--json"])
        );
        // a scheduled backup never gets --allow-system-disk (the flag exists but
        // the add command ignores it)
        assert!(!schedule_add_args(0, 2, &o, true).unwrap().contains(&"--allow-system-disk".to_string()));
    }

    #[test]
    fn schedule_add_validates() {
        let base = ScheduleOpts {
            dir: r"E:\backups".into(),
            every: "daily".into(),
            at: "03:00".into(),
            ..Default::default()
        };
        // flag-looking or empty values
        for bad in ["", "  ", "--apply", "--dir"] {
            let o = ScheduleOpts { dir: bad.into(), ..base.clone() };
            assert!(schedule_add_args(1, 4, &o, false).is_err(), "dir {bad:?}");
        }
        // every: only daily / weekly:<day,...> (>=1 day, CLI day names)
        for bad in ["", "hourly", "weekly", "weekly:", "weekly:foo", "weekly:mon,foo", "--apply", "daily:extra"] {
            let o = ScheduleOpts { every: bad.into(), ..base.clone() };
            assert!(schedule_add_args(1, 4, &o, false).is_err(), "every {bad:?}");
        }
        for ok in ["daily", "DAILY", "weekly:mon", "weekly:sun,mon,tue,wed,thu,fri,sat"] {
            let o = ScheduleOpts { every: ok.into(), ..base.clone() };
            assert!(schedule_add_args(1, 4, &o, false).is_ok(), "every {ok:?}");
        }
        // at: strict HH:MM
        for bad in ["", "3:00", "03:0", "24:00", "03:60", "--apply", "0300", "ab:cd"] {
            let o = ScheduleOpts { at: bad.into(), ..base.clone() };
            assert!(schedule_add_args(1, 4, &o, false).is_err(), "at {bad:?}");
        }
        let o = ScheduleOpts { at: "00:00".into(), ..base.clone() };
        assert!(schedule_add_args(1, 4, &o, false).is_ok());
        // full_every / keep_chains must be >= 1 when given
        let o = ScheduleOpts { full_every: Some(0), ..base.clone() };
        assert!(schedule_add_args(1, 4, &o, false).is_err());
        let o = ScheduleOpts { keep_chains: Some(0), ..base.clone() };
        assert!(schedule_add_args(1, 4, &o, false).is_err());
        // name: [A-Za-z0-9_-]{1,32}, and not flag-looking
        for bad in ["a b", "a/b", "--yes", "-x", "x".repeat(33).as_str()] {
            let o = ScheduleOpts { name: Some(bad.into()), ..base.clone() };
            assert!(schedule_add_args(1, 4, &o, false).is_err(), "name {bad:?}");
        }
        for ok in ["x", "d0p1", "a-b_c", "x".repeat(32).as_str()] {
            let o = ScheduleOpts { name: Some(ok.into()), ..base.clone() };
            assert!(schedule_add_args(1, 4, &o, false).is_ok(), "name {ok:?}");
        }
        // an empty name is the same as None (CLI default)
        let o = ScheduleOpts { name: Some(String::new()), ..base.clone() };
        assert!(!schedule_add_args(1, 4, &o, false).unwrap().contains(&"--name".to_string()));
    }

    #[test]
    fn schedule_list_run_remove_argv() {
        assert_eq!(schedule_list_args(), ["schedule", "list", "--json"]);
        assert_eq!(
            schedule_run_args("d1p4", false).unwrap(),
            ["schedule", "run", "d1p4", "--json"].iter().map(|s| s.to_string()).collect::<Vec<_>>()
        );
        assert_eq!(
            schedule_run_args("d1p4", true).unwrap(),
            ["schedule", "run", "d1p4", "--apply", "--yes", "--json"].iter().map(|s| s.to_string()).collect::<Vec<_>>()
        );
        assert_eq!(
            schedule_remove_args("media", true).unwrap(),
            ["schedule", "remove", "media", "--apply", "--yes", "--json"].iter().map(|s| s.to_string()).collect::<Vec<_>>()
        );
        for bad in ["", "a b", "x".repeat(33).as_str(), "--apply"] {
            assert!(schedule_run_args(bad, false).is_err(), "run {bad:?}");
            assert!(schedule_remove_args(bad, false).is_err(), "remove {bad:?}");
        }
    }

    #[test]
    fn sched_plan_or_doc_takes_schedule_events() {
        // add answers with schedule_plan
        let lines = vec![
            Line::Event(json!({"event":"schedule_plan","action":"add","name":"d1p4","checks":[{"id":"exe","status":"ok"}]})),
            Line::Event(json!({"event":"dry_run"})),
        ];
        assert_eq!(sched_plan_or_doc(lines).unwrap()["name"], "d1p4");
        // run/remove answer with schedule_decision
        let lines = vec![
            Line::Event(json!({"event":"schedule_decision","action":"incr","name":"d1p4","base":"x.pmimg"})),
            Line::Event(json!({"event":"dry_run"})),
        ];
        assert_eq!(sched_plan_or_doc(lines).unwrap()["action"], "incr");
        // a refusal after the decision lands in blocked, not a bare error
        let lines = vec![
            Line::Event(json!({"event":"schedule_plan","action":"add","checks":[{"id":"exe","status":"fail","fix":"install"}]})),
            Line::Event(json!({"event":"error","message":"pre-check failed: exe"})),
        ];
        let p = sched_plan_or_doc(lines).unwrap();
        assert_eq!(p["blocked"], "pre-check failed: exe");
        assert_eq!(p["checks"][0]["status"], "fail");
        // an error with no decision still fails
        let lines = vec![Line::Event(json!({"event":"error","message":"no schedule"}))];
        assert_eq!(sched_plan_or_doc(lines).unwrap_err(), "no schedule");
        // the list document passes through
        let lines = vec![Line::Doc(json!({"version":1,"schedules":[]}))];
        assert_eq!(sched_plan_or_doc(lines).unwrap()["version"], 1);
    }
}
