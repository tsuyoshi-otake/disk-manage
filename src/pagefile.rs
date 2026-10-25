//! Pagefile configuration for `partmove pagefile` and the allocate pre-check. Pure: win.rs
//! reads the active pagefiles (Win32_PageFileUsage) and reads/writes the PagingFiles
//! registry value (`<path> <initial MB> <max MB>` per entry, `0 0` = system managed,
//! `?:\pagefile.sys` = automatic management on the system drive).

/// The `X:` letter of a PagingFiles entry or an active pagefile path, upper-cased; None
/// for `?:` (automatic) and anything without a drive letter.
pub fn letter(entry: &str) -> Option<String> {
    let path = entry.split_whitespace().next()?;
    let b = path.as_bytes();
    (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':').then(|| path[..2].to_ascii_uppercase())
}

/// A drive letter as given on the command line (`d`, `D:`, `D:\`) normalized to `D:`.
pub fn parse_letter(s: &str) -> Option<String> {
    let t = s.trim_end_matches(['\\', '/']);
    let t = t.strip_suffix(':').unwrap_or(t);
    (t.len() == 1 && t.as_bytes()[0].is_ascii_alphabetic()).then(|| format!("{}:", t.to_ascii_uppercase()))
}

/// The system-managed entry on `system` (e.g. `C:`).
pub fn system_entry(system: &str) -> String {
    format!("{system}\\pagefile.sys 0 0")
}

/// PagingFiles with every entry on an `off` drive removed. When nothing is left, a
/// system-managed pagefile on `system` is added: Windows must keep one somewhere, and
/// the system drive is the one that never moves.
pub fn without(entries: &[String], off: &[String], system: &str) -> Vec<String> {
    let mut out: Vec<String> = entries
        .iter()
        .filter(|e| !e.trim().is_empty())
        .filter(|e| letter(e).is_none_or(|l| !off.contains(&l)))
        .cloned()
        .collect();
    if out.is_empty() {
        out.push(system_entry(system));
    }
    out
}

/// Free space the system drive must keep beyond the new pagefile: Windows needs room
/// to run, and a full system drive is worse than a blocked allocate.
pub const ROOM_MARGIN: u64 = 2 << 30;

/// Bytes the system drive takes on when `after` replaces `configured`: the size of the
/// pagefiles in use on the `off` drives (`usage` = Win32_PageFileUsage path + MB), but
/// only when `after` gives the system drive a pagefile it did not have. A system-managed
/// pagefile starts at about the size the old one had grown to.
pub fn system_need(usage: &[(String, u64)], configured: &[String], after: &[String], off: &[String], system: &str) -> u64 {
    let sys = system.to_ascii_uppercase();
    let had = configured.iter().any(|e| letter(e).as_deref() == Some(&sys) || e.trim_start().starts_with("?:"));
    let gets = after.iter().any(|e| letter(e).as_deref() == Some(&sys));
    if had || !gets {
        return 0;
    }
    usage.iter().filter(|(p, _)| letter(p).is_some_and(|l| off.contains(&l))).map(|(_, mb)| mb << 20).sum()
}

/// Whether `free` bytes hold `need` plus [`ROOM_MARGIN`].
pub fn room_ok(need: u64, free: u64) -> bool {
    need == 0 || need.checked_add(ROOM_MARGIN).is_some_and(|n| free >= n)
}

/// Whether a pagefile is in use on a drive the configuration no longer names: the
/// setting was changed and Windows has not rebooted since. `?:` (automatic) means the
/// system drive.
pub fn reboot_pending(active: &[String], configured: &[String], system: &str) -> bool {
    let mut expected: Vec<String> = configured.iter().filter_map(|e| letter(e)).collect();
    if configured.iter().any(|e| e.trim_start().starts_with("?:")) {
        expected.push(system.to_ascii_uppercase());
    }
    active.iter().filter_map(|a| letter(a)).any(|l| !expected.contains(&l))
}

/// What the pre-check sees for the drives that move.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    /// no pagefile on a moved drive, now or after a reboot
    Clear,
    /// configured on these drives: it is (or will be after a reboot) in use there
    Configured(Vec<String>),
    /// still in use on these drives but no longer configured there: a reboot releases them
    RebootPending(Vec<String>),
}

/// `active`: paths of the pagefiles in use; `configured`: the PagingFiles entries;
/// `moved`: the letters of every volume that moves.
pub fn classify(active: &[String], configured: &[String], moved: &[String]) -> State {
    let on = |list: &[String]| -> Vec<String> {
        let mut v: Vec<String> = list.iter().filter_map(|e| letter(e)).filter(|l| moved.contains(l)).collect();
        v.sort();
        v.dedup();
        v
    };
    let conf = on(configured);
    if !conf.is_empty() {
        return State::Configured(conf);
    }
    let act = on(active);
    if !act.is_empty() {
        return State::RebootPending(act);
    }
    State::Clear
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn letter_of_entries() {
        assert_eq!(letter("D:\\pagefile.sys 0 0").as_deref(), Some("D:"));
        assert_eq!(letter("d:\\pagefile.sys").as_deref(), Some("D:"));
        assert_eq!(letter("?:\\pagefile.sys"), None);
        assert_eq!(letter(""), None);
        assert_eq!(letter("\\\\?\\x"), None);
    }

    #[test]
    fn parse_letters() {
        for s in ["d", "D:", "d:\\", "D:/"] {
            assert_eq!(parse_letter(s).as_deref(), Some("D:"), "{s}");
        }
        for s in ["", ":", "DD:", "1:", "D:\\x"] {
            assert_eq!(parse_letter(s), None, "{s}");
        }
    }

    #[test]
    fn without_moves_the_only_pagefile_to_the_system_drive() {
        let r = without(&v(&["D:\\pagefile.sys 0 0"]), &v(&["D:"]), "C:");
        assert_eq!(r, v(&["C:\\pagefile.sys 0 0"]));
    }

    #[test]
    fn without_keeps_other_drives_and_adds_nothing() {
        let r = without(&v(&["C:\\pagefile.sys 1024 4096", "D:\\pagefile.sys 0 0", "E:\\pagefile.sys 0 0"]), &v(&["D:"]), "C:");
        assert_eq!(r, v(&["C:\\pagefile.sys 1024 4096", "E:\\pagefile.sys 0 0"]));
    }

    #[test]
    fn without_keeps_automatic_entry() {
        let r = without(&v(&["?:\\pagefile.sys"]), &v(&["D:"]), "C:");
        assert_eq!(r, v(&["?:\\pagefile.sys"]));
    }

    #[test]
    fn without_ignores_blank_entries() {
        let r = without(&v(&["", "D:\\pagefile.sys 0 0"]), &v(&["D:"]), "C:");
        assert_eq!(r, v(&["C:\\pagefile.sys 0 0"]));
    }

    #[test]
    fn reboot_pending_after_a_change() {
        let act = v(&["D:\\pagefile.sys"]);
        assert!(!reboot_pending(&act, &v(&["D:\\pagefile.sys 0 0"]), "C:"));
        assert!(reboot_pending(&act, &v(&["C:\\pagefile.sys 0 0"]), "C:"));
        assert!(reboot_pending(&act, &v(&["?:\\pagefile.sys"]), "C:"));
        assert!(!reboot_pending(&v(&["C:\\pagefile.sys"]), &v(&["?:\\pagefile.sys"]), "c:"));
        // configured but not active yet is not "pending" in this sense: nothing to release
        assert!(!reboot_pending(&[], &v(&["C:\\pagefile.sys 0 0"]), "C:"));
    }

    #[test]
    fn classify_states() {
        let moved = v(&["D:"]);
        // as found on the dev host: system-managed on D: only
        assert_eq!(classify(&v(&["D:\\pagefile.sys"]), &v(&["D:\\pagefile.sys 0 0"]), &moved), State::Configured(v(&["D:"])));
        // configured but not yet active (moved there, reboot pending) still blocks
        assert_eq!(classify(&[], &v(&["d:\\pagefile.sys 0 0"]), &moved), State::Configured(v(&["D:"])));
        // moved off, reboot pending
        assert_eq!(classify(&v(&["D:\\pagefile.sys"]), &v(&["C:\\pagefile.sys 0 0"]), &moved), State::RebootPending(v(&["D:"])));
        // after the reboot
        assert_eq!(classify(&v(&["C:\\pagefile.sys"]), &v(&["C:\\pagefile.sys 0 0"]), &moved), State::Clear);
        assert_eq!(classify(&v(&["C:\\pagefile.sys"]), &v(&["?:\\pagefile.sys"]), &moved), State::Clear);
        assert_eq!(classify(&v(&["D:\\pagefile.sys"]), &v(&["D:\\pagefile.sys 0 0"]), &[]), State::Clear);
    }

    #[test]
    fn system_need_counts_only_a_new_system_pagefile() {
        let off = v(&["D:"]);
        let usage = vec![("D:\\pagefile.sys".to_string(), 11264), ("X:\\pagefile.sys".to_string(), 512)];
        let conf = v(&["D:\\pagefile.sys 0 0"]);
        let after = without(&conf, &off, "C:");
        // the dev host: 11 GiB moves from D: to a new system-managed C: pagefile
        assert_eq!(system_need(&usage, &conf, &after, &off, "c:"), 11264 << 20);
        // C: already had one: it does not gain a new file
        let conf2 = v(&["C:\\pagefile.sys 0 0", "D:\\pagefile.sys 0 0"]);
        assert_eq!(system_need(&usage, &conf2, &without(&conf2, &off, "C:"), &off, "C:"), 0);
        let conf3 = v(&["?:\\pagefile.sys", "D:\\pagefile.sys 0 0"]);
        assert_eq!(system_need(&usage, &conf3, &without(&conf3, &off, "C:"), &off, "C:"), 0);
        // another drive keeps a pagefile: nothing is added to C:
        let conf4 = v(&["D:\\pagefile.sys 0 0", "X:\\pagefile.sys 512 512"]);
        assert_eq!(system_need(&usage, &conf4, &without(&conf4, &off, "C:"), &off, "C:"), 0);
        // configured but not in use yet: nothing allocated to carry over
        assert_eq!(system_need(&[], &conf, &after, &off, "C:"), 0);
    }

    #[test]
    fn room_needs_the_margin() {
        assert!(room_ok(0, 0));
        assert!(room_ok(1 << 30, (1 << 30) + ROOM_MARGIN));
        assert!(!room_ok(1 << 30, (1 << 30) + ROOM_MARGIN - 1));
        assert!(!room_ok(u64::MAX, u64::MAX));
    }
}
