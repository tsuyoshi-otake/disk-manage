//! BitLocker detection and the refusal guidance.

use partmove::bitlocker::{self, Encrypted};
use partmove::clone::NtfsGeom;
use proptest::prelude::*;

fn cfg() -> ProptestConfig {
    ProptestConfig { cases: 400, failure_persistence: None, ..ProptestConfig::default() }
}

fn boot_with(oem: &[u8; 8]) -> Vec<u8> {
    let mut b = vec![0u8; 512];
    b[0..3].copy_from_slice(&[0xEB, 0x58, 0x90]);
    b[3..11].copy_from_slice(oem);
    b[0x0B..0x0D].copy_from_slice(&512u16.to_le_bytes());
    b[0x0D] = 8;
    b[0x28..0x30].copy_from_slice(&1_000_000u64.to_le_bytes());
    b[510] = 0x55;
    b[511] = 0xAA;
    b
}

fn volume() -> impl Strategy<Value = String> {
    prop_oneof![
        (b'C'..=b'Z').prop_map(|l| format!("{}:", l as char)),
        any::<u128>().prop_map(|g| format!("\\\\?\\Volume{{{g:032x}}}\\")),
    ]
}

proptest! {
    #![proptest_config(cfg())]

    #[test]
    fn detects_only_the_fve_signature(mut boot in prop::collection::vec(any::<u8>(), 0..1024), flip in 0usize..8) {
        let plain = bitlocker::is_encrypted(&boot);
        prop_assert_eq!(plain, boot.get(3..11) == Some(b"-FVE-FS-".as_slice()));
        if boot.len() >= 11 {
            boot[3..11].copy_from_slice(bitlocker::FVE_SIGNATURE);
            prop_assert!(bitlocker::is_encrypted(&boot));
            boot[3 + flip] ^= 0x20;
            prop_assert!(!bitlocker::is_encrypted(&boot));
        }
    }

    #[test]
    fn refusal_names_every_volume_in_order(
        vols in prop::collection::btree_set(volume(), 1..4),
        src in 0u32..8,
        dst in 0u32..8,
    ) {
        let parts: Vec<Encrypted> =
            vols.into_iter().enumerate().map(|(i, volume)| Encrypted { partition: 2 * i as u32 + 3, volume }).collect();
        let m = bitlocker::refusal(&parts, src, dst);
        let at = |s: &str| m.find(s).unwrap_or_else(|| panic!("{s:?} missing from:\n{m}"));
        let status = at("manage-bde -status\n");
        let clone = at(&format!("ssdclone clone {src} {dst} --apply"));
        let back_on = at("turn BitLocker back on");
        prop_assert!(status < clone && clone < back_on);
        for p in &parts {
            at(&format!("#{} ({})", p.partition, p.volume));
            let key = at(&format!("manage-bde -protectors -get {}\n", p.volume));
            let off = at(&format!("manage-bde -off {}\n", p.volume));
            let on = at(&format!("manage-bde -on {} -RecoveryPassword\n", p.volume));
            // the recovery key is backed up before anything is decrypted, then cloned, then re-encrypted
            prop_assert!(status < key && key < off && off < clone && back_on < on);
        }
        prop_assert!(m.contains("Fully Decrypted"));
        prop_assert_eq!(m.contains(" are BitLocker-encrypted"), parts.len() > 1);
        prop_assert!(m.starts_with("partition"), "error strings start lowercase");
    }
}

#[test]
fn bitlocker_header_is_not_ntfs() {
    assert!(NtfsGeom::parse(&boot_with(b"NTFS    ")).is_some());
    let fve = boot_with(bitlocker::FVE_SIGNATURE);
    assert!(bitlocker::is_encrypted(&fve));
    assert!(NtfsGeom::parse(&fve).is_none());
    assert!(!bitlocker::is_encrypted(&boot_with(b"NTFS    ")));
    assert!(!bitlocker::is_encrypted(b"\xEB\x58\x90-FVE-F"));
}
