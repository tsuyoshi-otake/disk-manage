//! Which disks are accepted: basic GPT only (no MBR, dynamic/LDM, Storage Spaces), and the same
//! logical sector size on both sides of a clone.

use partmove::guid::{self, Guid};
use partmove::support::{self, PartType, Style};
use proptest::prelude::*;

fn cfg() -> ProptestConfig {
    ProptestConfig { cases: 400, failure_persistence: None, ..ProptestConfig::default() }
}

/// DEFINE_GUID fields as written in the Windows SDK (shared/diskguid.h), to on-disk bytes.
fn sdk(d1: u32, d2: u16, d3: u16, d4: [u8; 8]) -> Guid {
    let mut b = [0u8; 16];
    b[0..4].copy_from_slice(&d1.to_le_bytes());
    b[4..6].copy_from_slice(&d2.to_le_bytes());
    b[6..8].copy_from_slice(&d3.to_le_bytes());
    b[8..16].copy_from_slice(&d4);
    Guid(b)
}

#[test]
fn guids_match_the_sdk() {
    let want = [
        (support::LDM_METADATA, sdk(0x5808C8AA, 0x7E8F, 0x42E0, [0x85, 0xD2, 0xE1, 0xE9, 0x04, 0x34, 0xCF, 0xB3])),
        (support::LDM_DATA, sdk(0xAF9B60A0, 0x1431, 0x4F62, [0xBC, 0x68, 0x33, 0x11, 0x71, 0x4A, 0x69, 0xAD])),
        (support::SPACES, sdk(0xE75CAF8F, 0xF680, 0x4CEE, [0xAF, 0xA3, 0xB0, 0x01, 0xE5, 0x6E, 0xFC, 0x2D])),
        (support::SPACES_DATA, sdk(0xE7ADDCB4, 0xDC34, 0x4539, [0x9A, 0x76, 0xEB, 0xBD, 0x07, 0xBE, 0x6F, 0x7E])),
        (guid::BASIC_DATA, sdk(0xEBD0A0A2, 0xB9E5, 0x4433, [0x87, 0xC0, 0x68, 0xB6, 0xB7, 0x26, 0x99, 0xC7])),
    ];
    for (got, want) in want {
        assert_eq!(got, want);
    }
    assert_eq!((support::MBR_LDM, support::MBR_SPACES, support::MBR_SPACES_DATA), (0x42, 0xE7, 0xD7));
}

const WINDOWS: [Guid; 4] = [guid::EFI, guid::MSR, guid::BASIC_DATA, guid::RECOVERY];

fn gpt(types: &[Guid]) -> Vec<PartType> {
    types.iter().map(|g| PartType::Gpt(*g)).collect()
}

#[test]
fn source_table() {
    let ok = |style, types: &[PartType]| support::check_source(3, style, types);
    assert_eq!(ok(Style::Gpt, &gpt(&WINDOWS)), Ok(()));
    assert_eq!(ok(Style::Gpt, &[]), Ok(()));
    assert_eq!(ok(Style::Gpt, &gpt(&[guid::MOVING])), Ok(()), "a move in progress stays resumable");
    assert_eq!(ok(Style::Mbr, &[PartType::Mbr(0x07)]), Err("disk 3 is an MBR disk: MBR disks are not supported (GPT only)".into()));
    assert_eq!(ok(Style::Mbr, &[]), Err("disk 3 is an MBR disk: MBR disks are not supported (GPT only)".into()));
    assert_eq!(ok(Style::Raw, &[]), Err("disk 3 has no partition table: only GPT disks are supported".into()));
    let dynamic = Err("disk 3 is a dynamic disk (LDM): dynamic disks are not supported".to_string());
    let spaces = Err("disk 3 is a Storage Spaces pool member: Storage Spaces are not supported".to_string());
    // a dynamic GPT disk: MSR, LDM metadata, LDM data (and possibly the ESP)
    assert_eq!(ok(Style::Gpt, &gpt(&[guid::EFI, guid::MSR, support::LDM_METADATA, support::LDM_DATA])), dynamic);
    assert_eq!(ok(Style::Gpt, &gpt(&[support::LDM_METADATA])), dynamic);
    assert_eq!(ok(Style::Gpt, &gpt(&[guid::BASIC_DATA, support::LDM_DATA])), dynamic);
    assert_eq!(ok(Style::Mbr, &[PartType::Mbr(0x42)]), dynamic, "an MBR dynamic disk says it is dynamic");
    assert_eq!(ok(Style::Gpt, &gpt(&[guid::MSR, support::SPACES])), spaces);
    assert_eq!(ok(Style::Gpt, &gpt(&[support::SPACES_DATA])), spaces);
    assert_eq!(ok(Style::Mbr, &[PartType::Mbr(0xE7)]), spaces);
    assert_eq!(ok(Style::Mbr, &[PartType::Mbr(0xD7)]), spaces);
}

#[test]
fn target_table() {
    assert_eq!(support::check_target(5, &gpt(&WINDOWS)), Ok(()));
    assert_eq!(support::check_target(5, &[]), Ok(()), "blank (RAW) target");
    assert_eq!(support::check_target(5, &[PartType::Mbr(0x07), PartType::Mbr(0x0C)]), Ok(()), "an MBR target is wiped");
    assert_eq!(
        support::check_target(5, &gpt(&[guid::MSR, support::LDM_METADATA, support::LDM_DATA])),
        Err("target disk 5 is a dynamic disk (LDM): dynamic disks are not supported".into())
    );
    assert_eq!(
        support::check_target(5, &[PartType::Mbr(0x42)]),
        Err("target disk 5 is a dynamic disk (LDM): dynamic disks are not supported".into())
    );
    assert_eq!(
        support::check_target(5, &gpt(&[support::SPACES])),
        Err("target disk 5 is a Storage Spaces pool member: Storage Spaces are not supported".into())
    );
}

#[test]
fn sector_sizes() {
    for (s, d) in [(512u64, 512u64), (4096, 4096)] {
        assert_eq!(support::check_sector_sizes(s, d), Ok(()));
    }
    assert_eq!(
        support::check_sector_sizes(512, 4096),
        Err("logical sector sizes differ (source 512, target 4096): cloning between 512-byte-sector and 4Kn disks is not supported".into())
    );
    assert!(support::check_sector_sizes(4096, 512).unwrap_err().contains("source 4096, target 512"));
}

fn refused(t: PartType) -> bool {
    match t {
        PartType::Gpt(g) => [support::LDM_METADATA, support::LDM_DATA, support::SPACES, support::SPACES_DATA].contains(&g),
        PartType::Mbr(b) => [0x42, 0xE7, 0xD7].contains(&b),
    }
}

fn part_type() -> impl Strategy<Value = PartType> {
    let known = [support::LDM_METADATA, support::LDM_DATA, support::SPACES, support::SPACES_DATA, WINDOWS[0], WINDOWS[1], WINDOWS[2], WINDOWS[3], guid::MOVING];
    prop_oneof![
        prop::sample::select(known.to_vec()).prop_map(PartType::Gpt),
        any::<[u8; 16]>().prop_map(|b| PartType::Gpt(Guid(b))),
        any::<u8>().prop_map(PartType::Mbr),
    ]
}

proptest! {
    #![proptest_config(cfg())]

    /// Any disk with one partition of a dynamic / Storage Spaces type is refused, whatever else it
    /// holds and in whichever order; a source must also be GPT; nothing else is refused.
    #[test]
    fn refused_iff_foreign_or_not_gpt(style in prop::sample::select(vec![Style::Gpt, Style::Mbr, Style::Raw]),
                                      types in prop::collection::vec(part_type(), 0..8), disk in any::<u32>()) {
        let foreign = types.iter().any(|t| refused(*t));
        prop_assert_eq!(types.iter().any(|t| support::foreign(*t).is_some()), foreign);
        let src = support::check_source(disk, style, &types);
        prop_assert_eq!(src.is_ok(), !foreign && style == Style::Gpt);
        if let Err(e) = &src {
            prop_assert!(e.starts_with(&format!("disk {disk} ")), "{}", e);
            prop_assert!(e.contains("supported"), "{}", e);
        }
        let dst = support::check_target(disk, &types);
        prop_assert_eq!(dst.is_ok(), !foreign);
        if let Err(e) = &dst {
            prop_assert!(e.starts_with(&format!("target disk {disk} ")), "{}", e);
        }
    }

    #[test]
    fn sector_sizes_must_match(s in prop::sample::select(vec![512u64, 4096]), d in prop::sample::select(vec![512u64, 4096])) {
        prop_assert_eq!(support::check_sector_sizes(s, d).is_ok(), s == d);
    }
}
