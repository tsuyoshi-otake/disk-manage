//! `diag` (#62): no secret survives the redaction, in any case and any surrounding text; the
//! redaction is idempotent and leaves text without secrets alone.

use partmove::diag::{self, Entry, Secrets};
use proptest::prelude::*;

fn cfg() -> ProptestConfig {
    ProptestConfig { cases: 400, failure_persistence: None, ..ProptestConfig::default() }
}

/// Text around the secrets: words, punctuation, line breaks (no `<`, so no placeholder is faked).
fn filler() -> impl Strategy<Value = String> {
    "[a-zA-Z0-9 ,.:;_\\-\\\\\"\r\n]{0,40}"
}

fn secret() -> impl Strategy<Value = String> {
    "[A-Za-z0-9][A-Za-z0-9 _.\\-]{2,15}[A-Za-z0-9]"
}

fn flip_case(s: &str, mask: u64) -> String {
    s.chars().enumerate().map(|(i, c)| if mask >> (i % 64) & 1 == 1 { c.to_ascii_uppercase() } else { c.to_ascii_lowercase() }).collect()
}

/// The text with every placeholder taken out, lowercased: what a secret could hide in.
fn bare(t: &str) -> String {
    let mut t = t.to_string();
    while let (Some(a), Some(b)) = (t.find('<'), t.find('>')) {
        if b < a {
            break;
        }
        t.replace_range(a..=b, " ");
    }
    t.to_ascii_lowercase()
}

proptest! {
    #![proptest_config(cfg())]

    #[test]
    fn no_secret_survives(
        serials in prop::collection::vec(secret(), 0..3),
        user in prop::option::of(secret()),
        computer in prop::option::of(secret()),
        parts in prop::collection::vec((filler(), 0usize..5, any::<u64>()), 1..8),
    ) {
        let s = Secrets { serials: serials.clone(), user: user.clone(), computer: computer.clone() };
        let all: Vec<String> = serials.iter().cloned().chain(user.clone()).chain(computer.clone()).collect();
        // weave the secrets (in random case) into the filler
        let mut text = String::new();
        for (f, which, case) in &parts {
            text += f;
            if let Some(v) = all.get(*which) {
                text += &flip_case(v, *case);
            }
        }
        let r = diag::redact(&text, &s);
        let b = bare(&r);
        for v in &all {
            // a secret that is a piece of a placeholder word (say "user") may show through it
            prop_assert!(!b.contains(&v.to_ascii_lowercase()), "{:?} left in {:?}", v, r);
        }
        prop_assert_eq!(diag::redact(&r, &s), r.clone(), "idempotent");
        prop_assert_eq!(r.matches('\n').count(), text.matches('\n').count(), "lines kept");
    }

    #[test]
    fn text_without_secrets_is_untouched(t in "[a-zA-Z0-9 ,.:;_\\-\r\n]{0,200}") {
        prop_assume!(!t.to_ascii_lowercase().contains("serial") && !t.to_ascii_lowercase().contains("users"));
        prop_assert_eq!(diag::redact(&t, &Secrets::default()), t);
    }

    #[test]
    fn serial_fields_of_unknown_disks_are_masked(v in "[A-Za-z0-9_\\-]{1,20}", pre in filler(), crlf in any::<bool>()) {
        let nl = if crlf { "\r\n" } else { "\n" };
        let block = format!("{pre}{nl}  serial  : {v}{nl}");
        let r = diag::redact(&block, &Secrets::default());
        prop_assert!(r.contains(&format!("  serial  : {}{nl}", diag::SERIAL)), "{:?}", r);
        let one = format!("target disk 2: Msft Virtual Disk, serial {v}, 4 GB, NVMe{nl}");
        prop_assert_eq!(diag::redact(&one, &Secrets::default()), format!("target disk 2: Msft Virtual Disk, serial {}, 4 GB, NVMe{nl}", diag::SERIAL));
        let json = format!(r#"{{"number":3,"serial":"{v}","bus":"NVMe"}}"#);
        prop_assert_eq!(diag::redact(&json, &Secrets::default()), format!(r#"{{"number":3,"serial":"{}","bus":"NVMe"}}"#, diag::SERIAL));
    }

    #[test]
    fn profile_folders_are_masked(name in "[A-Za-z][A-Za-z0-9 ._\\-]{0,15}", json in any::<bool>()) {
        prop_assume!(!["public", "default", "all users"].contains(&name.to_ascii_lowercase().trim_end()));
        let sep = if json { "\\\\" } else { "\\" };
        let p = format!("--log C:{sep}Users{sep}{name}{sep}AppData{sep}x.log");
        let r = diag::redact(&p, &Secrets::default());
        prop_assert_eq!(r, format!("--log C:{sep}Users{sep}{}{sep}AppData{sep}x.log", diag::USER));
    }

    #[test]
    fn manifest_lists_every_entry(names in prop::collection::btree_set("[a-z]{1,10}\\.txt", 1..6), fail in any::<u8>()) {
        let entries: Vec<Entry> = names.iter().enumerate().map(|(i, n)| Entry {
            name: n.clone(),
            what: format!("item {i}"),
            result: if fail >> (i % 8) & 1 == 1 { Err(format!("no\naccess {i}")) } else { Ok(i as u64 * 10) },
        }).collect();
        let m = diag::manifest("0.3.9", "2026-10-28T10:00:00Z", &entries);
        prop_assert!(m.contains("partmove 0.3.9, created 2026-10-28T10:00:00Z"));
        for e in &entries {
            let line = m.lines().find(|l| l.trim_start().starts_with(&format!("{} ", e.name))).unwrap();
            match &e.result {
                Ok(n) => { let want = format!("{} B", n); prop_assert!(line.contains(&want) && line.contains(&e.what)) }
                Err(w) => prop_assert!(line.contains("not collected") && line.contains(&w.replace('\n', " "))),
            }
        }
    }
}

#[test]
fn known_serial_is_numbered_everywhere() {
    let s = Secrets { serials: vec!["E823_8FA6_BF53_0001_001B_448B_4A1C_1234.".into()], user: Some("developer".into()), computer: Some("DESKTOP-ABC123".into()) };
    let t = "disk 0: WD SN770, serial E823_8FA6_BF53_0001_001B_448B_4A1C_1234., 1 TB\r\n\
             host DESKTOP-ABC123 user developer at C:\\Users\\developer\\x\r\n\
             {\"serial\":\"e823_8fa6_bf53_0001_001b_448b_4a1c_1234.\"}";
    let r = diag::redact(t, &s);
    assert_eq!(
        r,
        "disk 0: WD SN770, serial <serial-1>, 1 TB\r\n\
         host <computer> user <user> at C:\\Users\\<user>\\x\r\n\
         {\"serial\":\"<serial-1>\"}"
    );
}

#[test]
fn zip_name_from_iso_time() {
    assert_eq!(diag::zip_name("2026-10-28T17:02:29Z"), "disk-manage-diag-20261028-170229.zip");
}
