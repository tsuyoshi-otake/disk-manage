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

/// `partmove move <disk#> <partition#> --to <offset> --journal <file> [--allow-system-disk] [--apply --yes] --json`
///
/// `allow_system` is needed for partitions on the disk Windows is running from;
/// the GUI sets it whenever the disk has `system: true` (the CLI still refuses
/// volumes it cannot lock, e.g. C:, EFI, MSR).
pub fn move_args(disk: u32, partition: u32, to: u64, journal: &Path, apply: bool, allow_system: bool) -> Vec<String> {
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
    if apply {
        a.extend(["--apply".into(), "--yes".into()]);
    }
    a.push("--json".into());
    a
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
pub fn clone_args(source: u32, target: u32, opts: &CloneOpts, apply: bool) -> Result<Vec<String>, String> {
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
    Ok(a)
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::PathBuf;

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
        let a = move_args(2, 4, 1_000_000_000, &jpath(), false, false);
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
        let a = move_args(2, 4, 42, &jpath(), true, false);
        assert_eq!(&a[a.len() - 3..], ["--apply", "--yes", "--json"]);
    }

    #[test]
    fn move_system_disk_flag() {
        let a = move_args(0, 4, 42, &jpath(), true, true);
        assert!(a.contains(&"--allow-system-disk".to_string()));
        // flag must come before --apply so the gate sees it
        let i = a.iter().position(|s| s == "--allow-system-disk").unwrap();
        let j = a.iter().position(|s| s == "--apply").unwrap();
        assert!(i < j);
        let b = move_args(0, 4, 42, &jpath(), true, false);
        assert!(!b.contains(&"--allow-system-disk".to_string()));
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
        let a = clone_args(0, 5, &CloneOpts::default(), false).unwrap();
        assert_eq!(a, ["clone", "0", "5", "--json"]);
    }

    #[test]
    fn clone_all_flags_apply() {
        let o = CloneOpts {
            grow_c: true,
            no_verify: true,
            strict_writers: true,
            ..Default::default()
        };
        let a = clone_args(0, 5, &o, true).unwrap();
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
        assert!(clone_args(0, 5, &o, true).is_err());
        let o2 = CloneOpts {
            decrypt: true,
            ..Default::default()
        };
        let a = clone_args(0, 5, &o2, false).unwrap();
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
}
