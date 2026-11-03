//! The rules behind `partmove letter` / `label` / `set-type` / `set-attr` /
//! `align-check`: argument validation, GPT attribute bit math, the guard table
//! for sensitive partitions and the alignment report. Win32-free — win.rs does
//! the calls and main.rs runs the host-side checks (system disk, pagefiles).

use crate::engine::Layout;
use crate::guid::{self, Guid};

pub const MIB: u64 = 1 << 20;
const KIB: u64 = 4096;

/// The letters a volume may not lose, out of `letters`: the running Windows'
/// own drive letter (unmounting it strands the system) and every letter that
/// holds a pagefile, configured or in use (the pagefile keeps the volume open;
/// same keep-out as allocate's pagefile check).
pub fn letters_protected(letters: &[String], system: &str, pagefile: &[String]) -> Vec<String> {
    let mut out: Vec<String> = letters
        .iter()
        .filter(|l| l.eq_ignore_ascii_case(system) || pagefile.iter().any(|p| l.eq_ignore_ascii_case(p)))
        .cloned()
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Whether `fs` is a FAT-family filesystem name ("FAT", "FAT16", "FAT32", "exFAT").
fn fat(fs: &str) -> bool {
    let f = fs.to_ascii_uppercase();
    f.starts_with("FAT") || f == "EXFAT"
}

/// A volume label for `fs` (SetVolumeLabelW rules): NTFS and friends take up to
/// 32 UTF-16 code units; a FAT label is at most 11 bytes in the OEM charset, so
/// non-ASCII and the DOS-reserved characters are out. An empty label clears the
/// volume's and always passes.
pub fn check_label(fs: &str, label: &str) -> Result<(), String> {
    if let Some(c) = label.chars().find(|c| c.is_control()) {
        return Err(format!("the label contains a control character ({c:?})"));
    }
    if fat(fs) {
        const BAD: &str = "*?/\\|.,;:+=[]<>\"";
        if let Some(c) = label.chars().find(|c| BAD.contains(*c) || !c.is_ascii()) {
            return Err(format!("a {fs} label cannot contain {c:?}"));
        }
        // ASCII-checked above, so bytes == characters
        if label.len() > 11 {
            return Err(format!("a {fs} label is at most 11 characters"));
        }
    } else if label.encode_utf16().count() > 32 {
        return Err(format!("an {fs} label is at most 32 characters"));
    }
    Ok(())
}

/// The `--type` argument of `set-type`: a name or a GUID.
pub fn parse_type(s: &str) -> Option<Guid> {
    match s.to_ascii_lowercase().as_str() {
        "data" => Some(guid::BASIC_DATA),
        "recovery" | "recov" => Some(guid::RECOVERY),
        "esp" | "efi" => Some(guid::EFI),
        "msr" => Some(guid::MSR),
        _ => Guid::parse(s),
    }
}

/// The `--type` argument of `set-type` on an MBR disk: a hex byte
/// (`0x07` NTFS/exFAT, `0x0B`/`0x0C` FAT32, `0x06`/`0x0E` FAT16, `0x83` Linux…)
/// or an alias — `data` = 0x07, `esp` = 0xEF, `recovery` = 0x27. A bare `0x00`
/// parses (the write-side refuses it: it means an empty slot, not a type).
pub fn parse_mbr_type(s: &str) -> Option<u8> {
    match s.to_ascii_lowercase().as_str() {
        "data" => Some(0x07),
        "recovery" | "recov" => Some(0x27),
        "esp" | "efi" => Some(0xEF),
        t => {
            let t = t.strip_prefix("0x").unwrap_or(t);
            if t.is_empty() || t.len() > 2 {
                return None;
            }
            u8::from_str_radix(t, 16).ok()
        }
    }
}

/// What an MBR type byte is usually called, for plan lines.
pub fn mbr_type_name(t: u8) -> &'static str {
    match t {
        0x00 => "empty",
        0x05 | 0x0F | 0x85 => "extended",
        0x06 | 0x0E => "fat16",
        0x07 => "ntfs",
        0x0B | 0x0C => "fat32",
        0x27 => "recovery",
        0x42 => "ldm",
        0x82 => "linux-swap",
        0x83 => "linux",
        0xEF => "esp",
        _ => "unknown",
    }
}

/// How protected a partition is against a type/attribute change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Guard {
    /// free to change
    Allow,
    /// refused without --force-system: boot machinery (ESP, MSR) or a recovery
    /// partition on the system disk (the live WinRE or a sibling of it)
    Force,
    /// never: the running Windows' own partition, or a mid-move MOVING type
    /// (finish it with `resume`, do not retype it)
    Refuse,
}

/// The guard for a partition of type `cur`. `sys_part`: it holds the running
/// Windows. `sys_recovery`: it is a recovery partition on the system disk.
pub fn guard(cur: Guid, sys_part: bool, sys_recovery: bool) -> Guard {
    if sys_part || cur == guid::MOVING {
        Guard::Refuse
    } else if sys_recovery || cur == guid::EFI || cur == guid::MSR {
        Guard::Force
    } else {
        Guard::Allow
    }
}

/// Set (`on`) or clear `bit` in `attrs`.
pub fn set_bit(attrs: u64, bit: u64, on: bool) -> u64 {
    if on { attrs | bit } else { attrs & !bit }
}

/// A `--hidden on|off` style value.
pub fn parse_on_off(s: &str) -> Option<bool> {
    match s.to_ascii_lowercase().as_str() {
        "on" => Some(true),
        "off" => Some(false),
        _ => None,
    }
}

/// Attribute bits as names for `list` ("required,no_automount"); unknown bits
/// come out as hex. "" when attrs == 0.
pub fn attrs_names(attrs: u64) -> String {
    const KNOWN: &[(u64, &str)] = &[
        (guid::ATTR_PLATFORM_REQUIRED, "required"),
        (guid::ATTR_READ_ONLY, "read_only"),
        (guid::ATTR_SHADOW_COPY, "shadow_copy"),
        (guid::ATTR_HIDDEN, "hidden"),
        (guid::ATTR_NO_AUTOMOUNT, "no_automount"),
    ];
    let mut names = Vec::new();
    let mut rest = attrs;
    for (bit, name) in KNOWN {
        if attrs & bit != 0 {
            names.push((*name).to_string());
            rest &= !bit;
        }
    }
    if rest != 0 {
        names.push(format!("0x{rest:x}"));
    }
    names.join(",")
}

/// One partition's alignment findings (align-check).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Align {
    pub number: u32,
    pub start: u64,
    pub length: u64,
    /// start % 1 MiB: 0 is aligned
    pub off_mib: u64,
    /// start % 4 KiB: 0 is aligned
    pub off_4k: u64,
    /// a 1 MiB-aligned start the partition could slide to without overlapping a
    /// neighbour; None when already aligned or no free space fits the slide
    pub fix_to: Option<u64>,
}

/// Every partition's offset from a 1 MiB and a 4 KiB boundary, and — where the
/// layout leaves room — the start that would put it on a 1 MiB boundary. Down
/// is preferred (the freed tail lands next to the previous partition); up needs
/// the whole slide to fit before the next partition / the usable end.
pub fn align_check(l: &Layout) -> Vec<Align> {
    let mut parts: Vec<&crate::engine::Part> = l.parts.iter().collect();
    parts.sort_by_key(|p| p.start);
    parts
        .iter()
        .map(|p| {
            let prev_end = parts
                .iter()
                .filter(|q| q.start < p.start)
                .map(|q| q.start + q.length)
                .max()
                .unwrap_or(0)
                .max(l.usable_start);
            let next_start = parts
                .iter()
                .filter(|q| q.start >= p.start + p.length)
                .map(|q| q.start)
                .min()
                .unwrap_or(l.usable_end);
            let off_mib = p.start % MIB;
            let fix_to = if off_mib == 0 {
                None
            } else {
                let down = p.start - off_mib;
                let up = p.start + (MIB - off_mib);
                if down >= prev_end {
                    Some(down)
                } else if up + p.length <= next_start {
                    Some(up)
                } else {
                    None
                }
            };
            Align { number: p.number, start: p.start, length: p.length, off_mib, off_4k: p.start % KIB, fix_to }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Part;

    fn g(n: u8) -> Guid {
        let mut b = [0x44u8; 16];
        b[0] = n;
        Guid(b)
    }

    fn part(num: u32, start: u64, length: u64) -> Part {
        Part { number: num, start, length, ptype: guid::BASIC_DATA, id: g(num as u8) }
    }

    #[test]
    fn labels() {
        assert!(check_label("NTFS", "a valid NTFS label 123").is_ok());
        assert!(check_label("NTFS", &"x".repeat(32)).is_ok());
        assert!(check_label("NTFS", &"x".repeat(33)).is_err());
        // the limit is UTF-16 code units, not bytes
        assert!(check_label("NTFS", &"漢".repeat(32)).is_ok());
        assert!(check_label("NTFS", &"漢".repeat(33)).is_err());
        assert!(check_label("FAT32", "12345678901").is_ok());
        assert!(check_label("FAT32", "123456789012").is_err());
        assert!(check_label("FAT32", "has space").is_ok());
        for s in ["a:b", "a?b", "a/b", "a.b", "a+b", "a,b", "漢字"] {
            assert!(check_label("FAT32", s).is_err(), "{s}");
        }
        assert!(check_label("FAT32", "").is_ok());
        assert!(check_label("NTFS", "").is_ok());
        assert!(check_label("NTFS", "a\u{7}b").is_err());
    }

    #[test]
    fn types() {
        assert_eq!(parse_type("data"), Some(guid::BASIC_DATA));
        assert_eq!(parse_type("RECOVERY"), Some(guid::RECOVERY));
        assert_eq!(parse_type("esp"), Some(guid::EFI));
        assert_eq!(parse_type("efi"), Some(guid::EFI));
        assert_eq!(parse_type("msr"), Some(guid::MSR));
        assert_eq!(parse_type("ebd0a0a2-b9e5-4433-87c0-68b6b72699c7"), Some(guid::BASIC_DATA));
        assert_eq!(parse_type("bogus"), None);
        assert_eq!(parse_type(""), None);
    }

    #[test]
    fn guard_rules() {
        assert_eq!(guard(guid::BASIC_DATA, false, false), Guard::Allow);
        assert_eq!(guard(guid::BASIC_DATA, true, false), Guard::Refuse);
        assert_eq!(guard(guid::MOVING, false, false), Guard::Refuse);
        assert_eq!(guard(guid::EFI, false, false), Guard::Force);
        assert_eq!(guard(guid::MSR, false, false), Guard::Force);
        assert_eq!(guard(guid::RECOVERY, false, true), Guard::Force);
        assert_eq!(guard(guid::RECOVERY, false, false), Guard::Allow);
    }

    #[test]
    fn attr_names() {
        assert_eq!(attrs_names(0), "");
        assert_eq!(attrs_names(guid::ATTR_RECOVERY), "required,no_automount");
        assert_eq!(attrs_names(0x8000_0000_0000_0001), "required,no_automount");
        assert_eq!(attrs_names(guid::ATTR_HIDDEN | guid::ATTR_READ_ONLY), "read_only,hidden");
        assert!(attrs_names(1 << 5).contains("0x20"));
    }

    #[test]
    fn protected_letters() {
        let letters = vec!["C:".to_string(), "D:".to_string()];
        assert_eq!(letters_protected(&letters, "C:", &[]), vec!["C:".to_string()]);
        assert_eq!(letters_protected(&letters, "X:", &["D:".to_string()]), vec!["D:".to_string()]);
        assert_eq!(letters_protected(&letters, "X:", &[]), Vec::<String>::new());
    }

    #[test]
    fn alignment() {
        let l = Layout {
            disk_guid: g(0),
            usable_start: MIB,
            usable_end: 400 * MIB,
            parts: vec![
                part(1, MIB, 10 * MIB),
                // off by 0.5 MiB, free gap before it -> slide down
                part(2, 100 * MIB + MIB / 2, 20 * MIB),
                // off by 512 bytes, free gap before it -> slide down
                part(3, 200 * MIB + 512, 30 * MIB),
                // right behind #3, and right before #5: no room either way
                part(4, 230 * MIB + 512, 50 * MIB),
                part(5, 280 * MIB + 512, 10 * MIB),
            ],
        };
        let a = align_check(&l);
        assert_eq!(a[0].off_mib, 0);
        assert_eq!(a[0].fix_to, None);
        assert_eq!(a[1].off_mib, MIB / 2);
        assert_eq!(a[1].off_4k, 0);
        assert_eq!(a[1].fix_to, Some(100 * MIB));
        assert_eq!(a[2].off_mib, 512);
        assert_eq!(a[2].off_4k, 512);
        assert_eq!(a[2].fix_to, Some(200 * MIB));
        assert_eq!(a[3].fix_to, None);
        // #5 has the disk's tail behind it: slides up to the next boundary
        assert_eq!(a[4].fix_to, Some(281 * MIB));
    }
}
