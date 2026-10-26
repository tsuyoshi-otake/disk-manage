//! Properties of the online-shrink blocker diagnosis (blockers.rs, issue #13
//! stage A): which rows a Facts produces, their statuses, and that every row
//! that offers a remedy carries exactly the action that removes it.

use partmove::alloc::{Action, Status};
use partmove::blockers::{self, Facts, Hiberfil, ShadowStorage};
use partmove::pagefile;
use proptest::prelude::*;

fn facts_strat() -> impl Strategy<Value = Facts> {
    (
        prop::collection::vec("[A-Z]:", 0..3),
        prop_oneof![
            3 => Just(Ok(pagefile::State::Clear)),
            2 => prop::collection::vec("[A-Z]:", 1..3).prop_map(|ls| Ok(pagefile::State::Configured(ls))),
            1 => prop::collection::vec("[A-Z]:", 1..3).prop_map(|ls| Ok(pagefile::State::RebootPending(ls))),
            1 => Just(Err("no read".to_string())),
        ],
        any::<Option<u64>>(),
        prop_oneof![
            3 => Just(Hiberfil::Absent),
            2 => ("[A-Z]:", any::<bool>(), 0u64..40).prop_map(|(l, live, g)| Hiberfil::Present {
                letter: l,
                bytes: g << 30,
                live,
            }),
            1 => ("[A-Z]:", any::<Option<u64>>()).prop_map(|(l, b)| Hiberfil::Unreadable { letter: l, bytes: b }),
        ],
        prop_oneof![
            3 => Just(Ok(ShadowStorage::default())),
            2 => (0usize..20, 0u64..100, 0u64..200, any::<bool>()).prop_map(|(n, u, a, unc)| Ok(ShadowStorage {
                snapshots: n,
                used: u << 30,
                allocated: a << 30,
                maximum: if unc { u64::MAX } else { (a.max(u) + 1) << 30 },
            })),
            1 => Just(Err("no vss".to_string())),
        ],
        "[A-Z]:".prop_map(|s| s),
    )
        .prop_map(|(letters, pagefile, pagefile_bytes, hiberfil, shadow, system_drive)| Facts {
            volume: "\\\\?\\Volume{00000000-0000-0000-0000-000000000000}".into(),
            letters,
            system_drive,
            pagefile,
            pagefile_bytes,
            hiberfil,
            shadow,
        })
}

proptest! {
    /// The row set: at most one row per check id, shrink_offline always last,
    /// and every action only ever on a Fail row that names its remedy.
    #[test]
    fn row_shape(f in facts_strat()) {
        let v = blockers::checks(&f);
        let ids: Vec<_> = v.iter().map(|c| c.id).collect();
        prop_assert_eq!(ids.last(), Some(&"shrink_offline"));
        // ids never repeat (each blocker is its own row)
        let mut sorted = ids.clone();
        sorted.sort();
        sorted.dedup();
        prop_assert_eq!(sorted.len(), ids.len(), "duplicate check ids: {:?}", ids);
        for c in &v {
            // a remedy always sits on a failed check: warn rows only advise
            if c.action.is_some() {
                prop_assert_eq!(c.status, Status::Fail, "{} has an action but is {:?}", c.id, c.status);
            }
            prop_assert!(!c.name.is_empty() && !c.detail.is_empty(), "{}: empty text", c.id);
        }
    }

    /// Each fact maps to exactly its action: PagefileOff for a configured
    /// pagefile, Reboot for a pending one, HibernateOff only on the system
    /// drive, DeleteShadows only when storage is there, nothing otherwise.
    #[test]
    fn each_blocker_carries_its_own_remedy(f in facts_strat()) {
        let v = blockers::checks(&f);
        let find = |id| v.iter().find(|c| c.id == id);
        match &f.pagefile {
            Ok(pagefile::State::Configured(ls)) => {
                prop_assert_eq!(find("blocker_pagefile").and_then(|c| c.action.clone()), Some(Action::PagefileOff(ls.clone())));
            }
            Ok(pagefile::State::RebootPending(_)) => {
                prop_assert_eq!(find("blocker_pagefile").and_then(|c| c.action.clone()), Some(Action::Reboot));
            }
            Ok(pagefile::State::Clear) => prop_assert!(find("blocker_pagefile").is_none()),
            Err(_) => prop_assert_eq!(
                find("blocker_pagefile").map(|c| (c.status, c.action.clone())),
                Some((Status::Warn, None))
            ),
        }
        let sys_hiberfil = match &f.hiberfil {
            Hiberfil::Present { letter, .. } | Hiberfil::Unreadable { letter, .. } => {
                letter.eq_ignore_ascii_case(&f.system_drive)
            }
            Hiberfil::Absent => false,
        };
        match &f.hiberfil {
            Hiberfil::Absent => prop_assert!(find("blocker_hibernation").is_none()),
            _ => prop_assert_eq!(
                find("blocker_hibernation").and_then(|c| c.action.clone()),
                sys_hiberfil.then_some(Action::HibernateOff)
            ),
        }
        match &f.shadow {
            Ok(s) if s.snapshots > 0 || s.allocated > 0 => prop_assert_eq!(
                find("blocker_shadow").and_then(|c| c.action.clone()),
                Some(Action::DeleteShadows(f.volume.clone()))
            ),
            Ok(_) => prop_assert!(find("blocker_shadow").is_none()),
            Err(_) => prop_assert_eq!(
                find("blocker_shadow").map(|c| (c.status, c.action.clone())),
                Some((Status::Warn, None))
            ),
        }
    }

    /// "Nothing found" is the one honest answer left: it appears exactly when
    /// every query came back clean, and never alongside a named blocker.
    #[test]
    fn nothing_found_only_when_clean(f in facts_strat()) {
        let v = blockers::checks(&f);
        let clean = matches!(f.pagefile, Ok(pagefile::State::Clear))
            && matches!(f.hiberfil, Hiberfil::Absent)
            && matches!(&f.shadow, Ok(s) if s.snapshots == 0 && s.allocated == 0);
        prop_assert_eq!(v.iter().any(|c| c.id == "blocker_other"), clean);
        if clean {
            prop_assert!(!v.iter().any(|c| c.id != "blocker_other" && c.id.starts_with("blocker_")));
        }
    }
}
