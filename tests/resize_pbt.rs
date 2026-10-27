//! Properties of the resize planning in resize.rs: the free space directly after
//! a partition (the extend ceiling, never overlapping the next partition), the
//! direction and bounds of a plan, the MiB alignment rule, the refusal rules of
//! the host-fact checks, and before_apply's idempotence guard.

use partmove::alloc::Status;
use partmove::engine::{Layout, Part};
use partmove::guid::{self, Guid};
use partmove::resize::{self, Dir, Hibernation, Host};
use partmove::{bitlocker, blockers, pagefile};
use proptest::prelude::*;

const M: u64 = resize::ALIGN;

fn cfg() -> ProptestConfig {
    ProptestConfig {
        cases: 1000,
        failure_persistence: None,
        ..ProptestConfig::default()
    }
}

/// A GPT layout like partops_pbt's, but with partition numbers drawn from a
/// permutation: GPT slot order need not match disk order, and "the partition
/// directly after" has to be found by start, not by number.
fn layout_strat() -> impl Strategy<Value = Layout> {
    (
        1u64..16,                                           // usable_start, MiB
        64u64..512,                                         // usable_end, MiB
        prop::collection::vec((0u64..48, 1u64..16), 1..10), // (gap, len), MiB
        prop::collection::vec(1u32..64, 9..10),             // number permutation seed
    )
        .prop_map(|(us, ue, parts, mut nums)| {
            nums.truncate(parts.len());
            for (i, n) in nums.iter_mut().enumerate() {
                *n = *n % 64 + i as u32 * 64; // distinct numbers, shuffled order
            }
            let mut lba = us * M;
            let mut ps = Vec::new();
            for (i, (gap, len)) in parts.into_iter().enumerate() {
                lba += gap * M;
                let ptype = [guid::BASIC_DATA, guid::RECOVERY, guid::EFI, guid::MSR][i % 4];
                ps.push(Part {
                    number: nums[i],
                    start: lba,
                    length: len * M,
                    ptype,
                    id: Guid([(i as u8) + 1; 16]),
                });
                lba += len * M;
            }
            Layout { disk_guid: Guid([9; 16]), usable_start: us * M, usable_end: ue * M, parts: ps }
        })
}

/// The reference "free space directly after": the lowest start strictly past
/// the partition's own, else the usable end — minus the partition's end, ≥ 0.
fn ref_free_after(l: &Layout, p: &Part) -> (u64, Option<u32>) {
    let end = p.start.saturating_add(p.length);
    let next = l
        .parts
        .iter()
        .filter(|q| q.id != p.id && q.start > p.start)
        .min_by_key(|q| q.start);
    (next.map(|q| q.start).unwrap_or(l.usable_end).saturating_sub(end), next.map(|q| q.number))
}

fn fails(cs: &[partmove::alloc::Check], id: &str) -> bool {
    cs.iter().any(|c| c.id == id && c.status == Status::Fail)
}

/// A plan's checks + host_checks, for the refusal-matrix properties.
fn full_plan(l: &Layout, num: u32, new_len: u64, h: &Host, force: bool) -> resize::Plan {
    let mut p = resize::plan(l, num, new_len);
    p.checks.extend(resize::host_checks(&p, h, force));
    p
}

fn clean_host() -> Host {
    Host {
        fs: Some("NTFS".into()),
        bitlocker: Ok(false),
        bde: None,
        supported: None,
        hibernation: Hibernation::Clear,
        blockers: None,
    }
}

/// Arbitrary blocker facts the way main.rs would fill them after a failed
/// shrink: any combination of pagefile state, hiberfil, shadow storage.
fn facts_strat() -> impl Strategy<Value = blockers::Facts> {
    (
        prop::collection::vec("[A-Z]:", 0..3),
        prop_oneof![
            3 => Just(Ok(pagefile::State::Clear)),
            1 => prop::collection::vec("[A-Z]:", 1..3).prop_map(|ls| Ok(pagefile::State::Configured(ls))),
            1 => prop::collection::vec("[A-Z]:", 1..3).prop_map(|ls| Ok(pagefile::State::RebootPending(ls))),
            1 => Just(Err("no read".to_string())),
        ],
        prop_oneof![
            3 => Just(blockers::Hiberfil::Absent),
            1 => (any::<bool>(), 0u64..40).prop_map(|(live, g)| blockers::Hiberfil::Present {
                letter: "D:".into(),
                bytes: g << 30,
                live,
            }),
            1 => Just(blockers::Hiberfil::Unreadable { letter: "D:".into(), bytes: Some(4 << 30) }),
        ],
        prop_oneof![
            3 => Just(Ok(blockers::ShadowStorage::default())),
            1 => (0usize..20, 0u64..100, 0u64..200).prop_map(|(n, u, a)| Ok(blockers::ShadowStorage {
                snapshots: n,
                used: u << 30,
                allocated: a << 30,
                maximum: (a.max(u) + 1) << 30,
            })),
            1 => Just(Err("no vss".to_string())),
        ],
        any::<Option<u64>>(),
    )
        .prop_map(|(letters, pagefile, hiberfil, shadow, pagefile_bytes)| blockers::Facts {
            volume: "\\\\?\\Volume{00000000-0000-0000-0000-000000000000}".into(),
            letters,
            system_drive: "C:".into(),
            pagefile,
            pagefile_bytes,
            hiberfil,
            shadow,
        })
}

proptest! {
    #![proptest_config(cfg())]

    /// plan's free_after/next match the reference on every partition of every
    /// layout — the number permutation included.
    #[test]
    fn free_after_is_the_reference(l in layout_strat()) {
        for p in &l.parts {
            // drive it through plan() by asking for any resize of this partition
            let pl = resize::plan(&l, p.number, p.length + M);
            let (want_free, want_next) = ref_free_after(&l, p);
            prop_assert_eq!(pl.free_after, want_free, "#{}", p.number);
            prop_assert_eq!(pl.next, want_next, "#{}", p.number);
        }
    }

    /// A valid request on a resizable partition: the direction is right, and an
    /// extend never reaches past the next partition's start (nor the usable end).
    #[test]
    fn plan_bounds_and_no_overlap(l in layout_strat(), i in any::<prop::sample::Index>(), new_mib in 1u64..600) {
        let p = l.parts[i.index(l.parts.len())].clone();
        let new_len = new_mib * M;
        let pl = full_plan(&l, p.number, new_len, &clean_host(), false);
        let want_dir = match new_len.cmp(&p.length) {
            std::cmp::Ordering::Less => Some(Dir::Shrink),
            std::cmp::Ordering::Greater => Some(Dir::Extend),
            std::cmp::Ordering::Equal => None,
        };
        prop_assert_eq!(pl.dir, want_dir);
        let resizable = p.ptype == guid::BASIC_DATA || p.ptype == guid::RECOVERY;
        if want_dir == Some(Dir::Extend) {
            let fits = new_len <= p.length.saturating_add(ref_free_after(&l, &p).0);
            prop_assert_eq!(!fails(&pl.checks, "room"), fits);
            if resizable && pl.ok() {
                let new_end = p.start + new_len;
                // the usable end is the ceiling when it bounded the free space;
                // a next partition sitting past it (a generated layout can) keeps
                // the overlap rule instead
                if pl.next.is_none() {
                    prop_assert!(new_end <= l.usable_end, "past the usable end");
                }
                for q in &l.parts {
                    if q.id != p.id && q.start > p.start {
                        prop_assert!(new_end <= q.start, "overlaps #{}", q.number);
                    }
                }
            }
        }
        if want_dir == Some(Dir::Shrink) && resizable {
            prop_assert!(!fails(&pl.checks, "room") && !fails(&pl.checks, "size") && !fails(&pl.checks, "part"));
        }
    }

    /// The size check: exactly the non-MiB-aligned (or zero, or unchanged)
    /// requests fail it.
    #[test]
    fn plan_size_rule(l in layout_strat(), i in any::<prop::sample::Index>(), new_len in 0u64..(600 * M)) {
        let p = l.parts[i.index(l.parts.len())].clone();
        let pl = resize::plan(&l, p.number, new_len);
        let want_fail = new_len == 0 || new_len % M != 0 || new_len == p.length;
        prop_assert_eq!(fails(&pl.checks, "size"), want_fail);
    }

    /// Type refusal: BASIC_DATA and RECOVERY pass the part check; EFI, MSR,
    /// MOVING and anything else fail it.
    #[test]
    fn plan_type_refusals(t in prop_oneof![
        Just(guid::BASIC_DATA), Just(guid::RECOVERY), Just(guid::EFI),
        Just(guid::MSR), Just(guid::MOVING), Just(Guid([77; 16]))
    ]) {
        let l = Layout {
            disk_guid: Guid([9; 16]),
            usable_start: 0,
            usable_end: 100 * M,
            parts: vec![Part { number: 1, start: 0, length: 40 * M, ptype: t, id: Guid([1; 16]) }],
        };
        let pl = resize::plan(&l, 1, 30 * M);
        let resizable = t == guid::BASIC_DATA || t == guid::RECOVERY;
        prop_assert_eq!(!fails(&pl.checks, "part"), resizable);
    }

    /// Host-fact refusals: non-NTFS filesystems, BitLocker (fail closed on an
    /// unreadable sector), the Windows shrink floor, the Windows extend cap, a
    /// live hibernation image — and --force-system downgrades only BitLocker.
    #[test]
    fn host_checks_refusal_matrix(
        dir in prop_oneof![Just(Dir::Shrink), Just(Dir::Extend)],
        fs in prop_oneof![Just(None), Just(Some("NTFS".to_string())), Just(Some("FAT32".to_string())), Just(Some("ReFS".to_string()))],
        bitlocker in prop_oneof![Just(Ok(false)), Just(Ok(true)), Just(Err("no read".to_string()))],
        bde in prop_oneof![
            1 => Just(None),
            1 => Just(Some(("D:".to_string(), Err("no answer".to_string())))),
            4 => (0u32..6, any::<bool>()).prop_map(|(conversion, locked)| Some((
                "D:".to_string(),
                Ok(bitlocker::VolumeState { conversion, percent: 40, locked })
            )))
        ],
        supported in prop_oneof![
            2 => Just(None),
            4 => (5u64..40, 41u64..80).prop_map(|(mn, mx)| Some(Ok((mn * M, mx * M)))),
            1 => Just(Some(Err("no answer".to_string())))
        ],
        hibernation in prop_oneof![
            4 => Just(Hibernation::Clear),
            1 => Just(Hibernation::Live("R:".to_string())),
            1 => Just(Hibernation::Unreadable("R:".to_string()))
        ],
        blockers in prop_oneof![4 => Just(None), 1 => facts_strat().prop_map(Some)],
        force in any::<bool>(),
    ) {
        // partition 1: [0,40) of 100; a later partition caps the extend at 70
        let l = Layout {
            disk_guid: Guid([9; 16]),
            usable_start: 0,
            usable_end: 100 * M,
            parts: vec![
                Part { number: 1, start: 0, length: 40 * M, ptype: guid::BASIC_DATA, id: Guid([1; 16]) },
                Part { number: 2, start: 70 * M, length: 10 * M, ptype: guid::BASIC_DATA, id: Guid([2; 16]) },
            ],
        };
        let new_len = match dir {
            Dir::Shrink => 30 * M,
            Dir::Extend => 60 * M,
        };
        let h = Host { fs, bitlocker: bitlocker.clone(), bde: bde.clone(), supported, hibernation, blockers };
        let pl = full_plan(&l, 1, new_len, &h, force);

        prop_assert_eq!(!fails(&pl.checks, "fs"), h.fs.as_deref() == Some("NTFS"));
        match &h.bitlocker {
            Ok(true) => {
                // resized in place when unlocked and settled; anything else refuses,
                // and --force-system downgrades that refusal to a warning
                let ok = matches!(&h.bde, Some((_, Ok(s))) if !s.locked && s.conversion <= 1);
                prop_assert_eq!(fails(&pl.checks, "bitlocker"), !ok && !force);
                prop_assert_eq!(
                    pl.checks.iter().any(|c| c.id == "bitlocker" && c.status == Status::Warn),
                    !ok && force
                );
            }
            Ok(false) => prop_assert!(!fails(&pl.checks, "bitlocker")),
            Err(_) => prop_assert!(fails(&pl.checks, "bitlocker"), "fail closed on an unreadable sector"),
        }
        match dir {
            Dir::Shrink => match &h.supported {
                Some(Ok((min, _))) => prop_assert_eq!(fails(&pl.checks, "shrink"), new_len < *min),
                Some(Err(_)) => prop_assert!(fails(&pl.checks, "shrink"), "no floor, no shrink"),
                None => prop_assert!(!pl.checks.iter().any(|c| c.id == "shrink")),
            },
            Dir::Extend => match &h.supported {
                Some(Ok((_, max))) => prop_assert_eq!(fails(&pl.checks, "extend"), new_len > *max),
                Some(Err(_)) => prop_assert!(
                    pl.checks.iter().any(|c| c.id == "extend" && c.status == Status::Warn),
                    "a failed query downgrades to a warning: the geometric bound stands"
                ),
                None => prop_assert!(!pl.checks.iter().any(|c| c.id == "extend")),
            },
        }
        let hib_fail = matches!(h.hibernation, Hibernation::Live(_) | Hibernation::Unreadable(_));
        prop_assert_eq!(fails(&pl.checks, "hibernation"), dir == Dir::Shrink && hib_fail);
        // the blocker diagnosis rides on the shrink-floor failure — its rows
        // follow the shrink check verbatim (blockers.rs's own tests cover content)
        let shrink_failed = dir == Dir::Shrink && matches!(&h.supported, Some(Ok((mn, _))) if new_len < *mn);
        match &h.blockers {
            Some(f) if shrink_failed => {
                let want = blockers::checks(f);
                let ids: Vec<_> = pl.checks.iter().map(|c| c.id).collect();
                let pos = ids.iter().position(|id| *id == "shrink").unwrap();
                prop_assert_eq!(
                    ids[pos + 1..pos + 1 + want.len()].to_vec(),
                    want.iter().map(|c| c.id).collect::<Vec<_>>()
                );
            }
            _ => prop_assert!(!pl.checks.iter().any(|c| c.id.starts_with("blocker_") || c.id == "shrink_offline")),
        }
        // a fully clean host on an NTFS data partition never fails
        if h.fs.as_deref() == Some("NTFS")
            && h.bitlocker == Ok(false)
            && matches!(h.hibernation, Hibernation::Clear)
            && matches!(&h.supported, Some(Ok((mn, mx))) if new_len >= *mn && new_len <= *mx)
        {
            prop_assert!(pl.ok(), "{:?}", pl.checks);
        }
    }

    /// before_apply: Some(number) only when the partition still sits at old_len
    /// (and an extend still fits); None when it already reached the goal; Err
    /// on anything else.
    #[test]
    fn before_apply_guard(l in layout_strat(), i in any::<prop::sample::Index>(), shrink in any::<bool>()) {
        let p = l.parts[i.index(l.parts.len())].clone();
        if p.ptype != guid::BASIC_DATA && p.ptype != guid::RECOVERY {
            return Ok(());
        }
        let new_len = if shrink {
            p.length / 2 / M * M
        } else {
            p.length + ref_free_after(&l, &p).0 / M * M
        };
        if new_len == 0 || new_len == p.length {
            return Ok(());
        }
        let pl = resize::plan(&l, p.number, new_len);
        // unchanged disk: the current number comes back
        prop_assert_eq!(resize::before_apply(&l, &pl).unwrap(), Some(p.number));
        // already resized: idempotent no-op
        let mut l2 = l.clone();
        l2.parts.iter_mut().find(|q| q.id == p.id).unwrap().length = new_len;
        prop_assert_eq!(resize::before_apply(&l2, &pl).unwrap(), None);
        // a third length (neither the plan's old nor its goal) refuses
        let other = (1..).map(|k| new_len + k * M).find(|&v| v != p.length).unwrap();
        let mut l3 = l.clone();
        l3.parts.iter_mut().find(|q| q.id == p.id).unwrap().length = other;
        prop_assert!(resize::before_apply(&l3, &pl).is_err());
        // gone refuses
        let mut l4 = l.clone();
        l4.parts.retain(|q| q.id != p.id);
        prop_assert!(resize::before_apply(&l4, &pl).is_err());
        // an extend refuses when the room behind shrank below the goal: a new
        // partition right at the partition's end takes all of it
        if !shrink {
            let mut l5 = l.clone();
            l5.parts.push(Part {
                number: 200,
                start: p.start + p.length,
                length: M,
                ptype: guid::BASIC_DATA,
                id: Guid([200; 16]),
            });
            prop_assert!(resize::before_apply(&l5, &pl).is_err());
        }
    }
}
