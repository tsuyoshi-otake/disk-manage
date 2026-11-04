//! BitLocker detection and the refusal guidance.

use partmove::bitlocker::{self, Encrypted, VolumeState};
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
        prop_assert!(at("--decrypt") > back_on && m.contains("UNENCRYPTED"), "the alternative comes last, with its warning");
    }

    #[test]
    fn state_parse_roundtrip(conversion in any::<u32>(), percent in any::<u32>(), locked in any::<bool>(), crlf in any::<bool>()) {
        let s = format!("{conversion}|{percent}|{}{}", locked as u8, if crlf { "\r\n" } else { "" });
        prop_assert_eq!(VolumeState::parse(&s), Some(VolumeState { conversion, percent, locked }));
    }

    #[test]
    fn state_parse_rejects_garbage(s in "[0-9|a ]{0,12}") {
        if let Some(v) = VolumeState::parse(&s) {
            let f: Vec<&str> = s.trim().split('|').map(str::trim).collect();
            prop_assert_eq!(f.len(), 3);
            prop_assert_eq!(f[0].parse::<u32>().ok(), Some(v.conversion));
            prop_assert_eq!(f[1].parse::<u32>().ok(), Some(v.percent));
            prop_assert!(f[2] == "0" && !v.locked || f[2] == "1" && v.locked || f[2].parse::<u32>().ok() == Some(v.locked as u32));
        }
    }

    #[test]
    fn decrypt_only_unlocked_and_fully_encrypted(
        conversion in prop_oneof![0u32..8, any::<u32>()],
        percent in 0u32..=100,
        locked in any::<bool>(),
        vol in volume(),
    ) {
        let e = Encrypted { partition: 5, volume: vol.clone() };
        let r = bitlocker::check_decryptable(&e, &VolumeState { conversion, percent, locked });
        prop_assert_eq!(r.is_ok(), !locked && conversion == 1);
        if let Err(m) = r {
            prop_assert!(m.starts_with("partition #5 (") && m.contains(&vol), "{}", m);
            if locked {
                prop_assert!(m.contains(&format!("manage-bde -unlock {vol}")), "{}", m);
            } else if conversion == 3 || conversion == 5 {
                prop_assert!(m.contains("without --decrypt"), "{}", m);
            } else if conversion == 2 || conversion == 4 {
                prop_assert!(m.contains("Fully Encrypted"), "{}", m);
            }
        }
    }

    #[test]
    fn copy_any_lock_resize_unlocked_never_mid_conversion(
        conversion in prop_oneof![0u32..8, any::<u32>()],
        percent in 0u32..=100,
        locked in any::<bool>(),
        vol in volume(),
    ) {
        let s = VolumeState { conversion, percent, locked };
        let settled = conversion <= 1;
        // ssdclone copies ciphertext as it is: the lock state never matters
        prop_assert_eq!(bitlocker::check_stable(&vol, &s).is_ok(), settled);
        // Windows resizes the file system inside, and PreOS moves only what windows.txt
        // vouches for: it must be unlocked (a locked one reports conversion 0xFFFFFFFF)
        let r = bitlocker::check_unlocked_stable(&vol, &s);
        prop_assert_eq!(r.is_ok(), settled && !locked);
        if let Err(m) = r {
            prop_assert!(m.contains(&vol), "{}", m);
            if locked {
                prop_assert!(m.contains(&format!("manage-bde -unlock {vol}")), "{}", m);
            } else if conversion == 2 || conversion == 4 {
                prop_assert!(m.contains("暗号化している途中") && m.contains(&format!("{percent}%")), "{}", m);
            } else if conversion == 3 || conversion == 5 {
                prop_assert!(m.contains("解除している途中"), "{}", m);
            }
        }
    }

    #[test]
    fn move_refusal_says_how_to_decrypt(vol in volume()) {
        let m = bitlocker::move_refusal(&vol);
        // online refused: points at the PreOS move, or at decrypting first
        prop_assert!(m.contains("--preos") && m.contains(&format!("manage-bde -off {vol}")), "{}", m);
    }

    #[test]
    fn protection_refusal_says_how_to_suspend(vol in volume()) {
        let m = bitlocker::protection_refusal(&vol);
        prop_assert!(m.contains(&format!("manage-bde -protectors -disable {vol} -RebootCount 2")), "{}", m);
        prop_assert!(m.contains(&format!("manage-bde -protectors -get {vol}")), "{}", m);
    }

    #[test]
    fn decrypt_warning_names_every_volume(vols in prop::collection::btree_set(volume(), 1..4)) {
        let parts: Vec<Encrypted> =
            vols.into_iter().enumerate().map(|(i, volume)| Encrypted { partition: i as u32 + 1, volume }).collect();
        let w = bitlocker::decrypt_warning(&parts);
        prop_assert!(w.starts_with("WARNING") && w.contains("UNENCRYPTED"));
        for p in &parts {
            let (name, on) = (format!("#{} ({})", p.partition, p.volume), format!("manage-bde -on {} -RecoveryPassword\n", p.volume));
            prop_assert!(w.contains(&name) && w.contains(&on), "{} / {} missing from\n{}", name, on, w);
        }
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
