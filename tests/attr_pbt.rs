//! Property tests of src/attr.rs: label validation, --type parsing, attribute
//! bit math, the guard table, and align-check's fix suggestions on random layouts.

use partmove::attr;
use partmove::engine::{Layout, Part};
use partmove::guid::{self, Guid};
use proptest::prelude::*;

const MIB: u64 = attr::MIB;

fn g(n: u8) -> Guid {
    let mut b = [0x33u8; 16];
    b[0] = n;
    Guid(b)
}

/// Non-overlapping partitions inside the usable range, with sector-granular
/// offsets so many starts sit off a 1 MiB (some even a 4 KiB) boundary.
fn layouts() -> impl Strategy<Value = Layout> {
    proptest::collection::vec((1u64..64, 1u64..96, 0u64..2048), 1..7).prop_map(|specs| {
        let mut start = MIB;
        let mut parts = Vec::new();
        for (i, (gap, len, extra)) in specs.iter().enumerate() {
            let s = start + gap * MIB + extra * 512;
            parts.push(Part { number: i as u32 + 1, start: s, length: len * MIB, ptype: guid::BASIC_DATA, id: g(i as u8 + 1) });
            start = s + len * MIB;
        }
        Layout { disk_guid: g(0), usable_start: MIB, usable_end: start + 64 * MIB, parts }
    })
}

proptest! {
    /// set_bit is idempotent, round-trips, and touches nothing but its bit.
    #[test]
    fn set_bit_roundtrip(attrs: u64, bit in 0..64u32, on: bool) {
        let b = 1u64 << bit;
        let once = attr::set_bit(attrs, b, on);
        prop_assert_eq!(once & !b, attrs & !b);
        prop_assert_eq!(once & b != 0, on);
        prop_assert_eq!(attr::set_bit(once, b, on), once);
        // restoring the bit's original state gives attrs back
        prop_assert_eq!(attr::set_bit(once, b, attrs & b != 0), attrs);
    }

    /// NTFS & friends accept exactly the labels without control characters and
    /// at most 32 UTF-16 units.
    #[test]
    fn label_ntfs(s in "\\PC{0,40}") {
        let want = !s.chars().any(|c| c.is_control()) && s.encode_utf16().count() <= 32;
        prop_assert_eq!(attr::check_label("NTFS", &s).is_ok(), want, "NTFS {:?}", s);
        prop_assert_eq!(attr::check_label("ReFS", &s).is_ok(), want, "ReFS {:?}", s);
    }

    /// FAT-family labels: ASCII only, no DOS-reserved characters, at most 11 bytes.
    #[test]
    fn label_fat(s in "\\PC{0,15}") {
        const BAD: &str = "*?/\\|.,;:+=[]<>\"";
        let want = s.chars().all(|c| c.is_ascii() && !BAD.contains(c) && !c.is_control()) && s.len() <= 11;
        prop_assert_eq!(attr::check_label("FAT32", &s).is_ok(), want, "FAT32 {:?}", s);
        prop_assert_eq!(attr::check_label("FAT", &s).is_ok(), want, "FAT {:?}", s);
        prop_assert_eq!(attr::check_label("exFAT", &s).is_ok(), want, "exFAT {:?}", s);
    }

    /// parse_type round-trips any GUID through Display, both cases.
    #[test]
    fn parse_type_roundtrip(b in any::<[u8; 16]>()) {
        let g0 = Guid(b);
        prop_assert_eq!(attr::parse_type(&g0.to_string()), Some(g0));
        prop_assert_eq!(attr::parse_type(&g0.to_string().to_uppercase()), Some(g0));
    }

    /// The guard table: never the running Windows' partition or a MOVING one,
    /// --force for ESP/MSR and a system-disk recovery, free otherwise.
    #[test]
    fn guard_table(b in any::<[u8; 16]>(), sys_part: bool, sys_recovery: bool) {
        let g0 = Guid(b);
        prop_assert_eq!(attr::guard(guid::MOVING, sys_part, sys_recovery), attr::Guard::Refuse);
        prop_assert_eq!(attr::guard(guid::EFI, false, sys_recovery), attr::Guard::Force);
        prop_assert_eq!(attr::guard(guid::MSR, false, sys_recovery), attr::Guard::Force);
        prop_assume!(g0 != guid::MOVING && g0 != guid::EFI && g0 != guid::MSR);
        if sys_part {
            prop_assert_eq!(attr::guard(g0, true, sys_recovery), attr::Guard::Refuse);
        } else {
            let want = if sys_recovery { attr::Guard::Force } else { attr::Guard::Allow };
            prop_assert_eq!(attr::guard(g0, false, sys_recovery), want);
        }
    }

    /// Every suggested fix is a real legal move target: MiB-aligned, inside the
    /// usable range, overlapping no other partition; aligned parts get none.
    #[test]
    fn align_fix_is_legal(layout in layouts()) {
        let out = attr::align_check(&layout);
        prop_assert_eq!(out.len(), layout.parts.len());
        for p in &layout.parts {
            let a = out.iter().find(|a| a.number == p.number).unwrap();
            prop_assert_eq!(a.start, p.start);
            prop_assert_eq!(a.length, p.length);
            prop_assert_eq!(a.off_mib, p.start % MIB);
            prop_assert_eq!(a.off_4k, p.start % 4096);
            if a.off_mib == 0 {
                prop_assert_eq!(a.fix_to, None);
                continue;
            }
            if let Some(f) = a.fix_to {
                prop_assert_eq!(f % MIB, 0);
                prop_assert!(f >= layout.usable_start, "{f}");
                prop_assert!(f + p.length <= layout.usable_end, "{} + {}", f, p.length);
                prop_assert_ne!(f, p.start);
                for q in layout.parts.iter().filter(|q| q.number != p.number) {
                    prop_assert!(
                        f + p.length <= q.start || f >= q.start + q.length,
                        "fix of #{} at {} overlaps #{}",
                        p.number,
                        f,
                        q.number
                    );
                }
            }
        }
    }

    /// letters_protected marks exactly the system drive and pagefile drives
    /// among the volume's letters.
    #[test]
    fn protected_letters(letters in proptest::collection::vec("[A-Z]:", 0..5), pf in proptest::collection::vec("[A-Z]:", 0..3)) {
        let out = attr::letters_protected(&letters, "C:", &pf);
        for l in &letters {
            prop_assert_eq!(out.contains(l), *l == "C:" || pf.contains(l), "letter {}", l);
        }
        for l in &out {
            prop_assert!(letters.contains(l));
        }
    }
}
