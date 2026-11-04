//! English mode (#64): with the language set to en, the user-visible text the
//! library produces has no Japanese left in it. A separate test binary, because
//! the language is process-wide and the unit tests run in Japanese.

use partmove::alloc::Check;
use partmove::bitlocker::{self, Encrypted, VolumeState};
use partmove::blockers::{self, Facts, Hiberfil, ShadowStorage};
use partmove::lang::{self, Lang};
use partmove::pagefile::State;
use partmove::wipe;

fn japanese(s: &str) -> bool {
    s.chars().any(|c| {
        matches!(c as u32,
            0x3040..=0x30ff     // hiragana, katakana
            | 0x3400..=0x4dbf   // CJK ext A
            | 0x4e00..=0x9fff   // CJK unified
            | 0xff66..=0xff9f   // half-width katakana
            | 0x3000..=0x303f)  // CJK punctuation (、。「」)
    })
}

fn assert_en(what: &str, s: &str) {
    assert!(!japanese(s), "{what} still has Japanese: {s}");
}

fn assert_checks(what: &str, cs: &[Check]) -> usize {
    for c in cs {
        assert_en(&format!("{what}/{} name", c.id), &c.name);
        assert_en(&format!("{what}/{} detail", c.id), &c.detail);
        assert_en(&format!("{what}/{} fix", c.id), &c.fix);
    }
    cs.len()
}

fn facts() -> Facts {
    Facts {
        volume: "\\\\?\\Volume{11111111-2222-3333-4444-555555555555}".into(),
        letters: vec!["D:".into()],
        system_drive: "C:".into(),
        pagefile: Ok(State::Clear),
        pagefile_bytes: None,
        hiberfil: Hiberfil::Absent,
        shadow: Ok(ShadowStorage::default()),
    }
}

#[test]
fn english_mode_has_no_japanese() {
    lang::set(Lang::En);
    assert_eq!(partmove::tr!("{} 件", "{} items", 2), "2 items");
    assert_eq!(lang::t("はい", "yes"), "yes");

    // every blocker row: pagefile (configured, pending, query failed), hiberfil
    // (live, stale, unreadable, another Windows'), shadow storage, and none at all
    let mut variants = vec![facts()];
    let mut f = facts();
    f.pagefile = Ok(State::Configured(vec!["D:".into()]));
    f.pagefile_bytes = Some(1 << 30);
    variants.push(f);
    let mut f = facts();
    f.pagefile = Ok(State::RebootPending(vec!["D:".into()]));
    variants.push(f);
    let mut f = facts();
    f.pagefile = Err("query failed".into());
    f.shadow = Err("vssadmin failed".into());
    variants.push(f);
    for (letter, live) in [("D:", true), ("D:", false), ("C:", true), ("C:", false)] {
        let mut f = facts();
        f.letters = vec![letter.into()];
        f.hiberfil = Hiberfil::Present { letter: letter.into(), bytes: 1 << 30, live };
        variants.push(f);
    }
    let mut f = facts();
    f.hiberfil = Hiberfil::Unreadable { letter: "D:".into(), bytes: Some(1 << 30) };
    variants.push(f);
    let mut f = facts();
    f.shadow = Ok(ShadowStorage { snapshots: 3, used: 1 << 30, allocated: 1 << 30, maximum: 4 << 30 });
    variants.push(f);
    let mut n = 0;
    for (i, f) in variants.iter().enumerate() {
        n += assert_checks(&format!("blockers[{i}]"), &blockers::checks(f));
    }
    assert!(n >= variants.len(), "blockers produced only {n} rows");
    assert_en("remedy hint", &blockers::REMEDY_HINT.to_string());

    // wipe's whole-disk refusals: system disk, mounted volumes, pagefile, BitLocker, forced
    for force in [false, true] {
        assert!(assert_checks("wipe", &wipe::disk_checks(true, 2, &["D:".into()], 1, force)) > 0);
        assert_checks("wipe", &wipe::disk_checks(false, 0, &[], 0, force));
    }

    // BitLocker guidance and every conversion state
    assert_en("move_refusal", &bitlocker::move_refusal("D:"));
    assert_en("protection_refusal", &bitlocker::protection_refusal("D:"));
    let parts = [Encrypted { partition: 3, volume: "C:".into() }];
    assert_en("decrypt_warning", &bitlocker::decrypt_warning(&parts));
    assert_en("kept_note", &bitlocker::kept_note(&parts));
    assert_en("refusal", &bitlocker::refusal(&parts, 0, 1));
    for conversion in 0..=5 {
        for locked in [false, true] {
            let s = VolumeState { conversion, percent: 40, locked };
            for r in [
                bitlocker::check_unlocked_stable("D:", &s),
                bitlocker::check_stable("D:", &s),
                bitlocker::check_decryptable(&parts[0], &s),
            ] {
                if let Err(e) = r {
                    assert_en("bitlocker state", &e);
                }
            }
        }
    }

    // the detector itself: the same calls in Japanese do contain Japanese
    lang::set(Lang::Ja);
    assert!(japanese(&bitlocker::move_refusal("D:")));
    assert!(blockers::checks(&variants[1]).iter().any(|c| japanese(&c.name) || japanese(&c.detail)));
}
