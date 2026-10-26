//! Properties of the create/delete/format planning in partops.rs: the first-fit extent
//! search, the create plan (invariants + the GPT entry it would write), the protection
//! refusals, and that the planned entry survives a GPT build/parse round trip.

use partmove::alloc::Status;
use partmove::engine::{Layout, Part};
use partmove::gpt::{self, Header};
use partmove::guid::{self, Guid};
use partmove::partops::{self, Fs, Letter, NewType, Op, Pf};
use proptest::prelude::*;

const M: u64 = partops::ALIGN;

fn cfg() -> ProptestConfig {
    ProptestConfig {
        cases: 1000,
        failure_persistence: None,
        ..ProptestConfig::default()
    }
}

/// A GPT layout: usable area and partitions in MiB units (everything Windows writes is
/// at least that aligned), partition numbers 1.. in generation order.
fn layout_strat() -> impl Strategy<Value = Layout> {
    (
        1u64..16,                                           // usable_start, MiB
        64u64..512,                                         // usable_end, MiB
        prop::collection::vec((0u64..48, 1u64..16), 0..10), // (gap, len), MiB
    )
        .prop_map(|(us, ue, parts)| {
            let mut lba = us * M;
            let mut ps = Vec::new();
            for (i, (gap, len)) in parts.into_iter().enumerate() {
                lba += gap * M;
                let ptype = [guid::BASIC_DATA, guid::RECOVERY, guid::EFI, guid::MSR][i % 4];
                ps.push(Part {
                    number: i as u32 + 1,
                    start: lba,
                    length: len * M,
                    ptype,
                    id: Guid([i as u8 + 1; 16]),
                });
                lba += len * M;
            }
            Layout {
                disk_guid: Guid([9; 16]),
                usable_start: us * M,
                usable_end: ue * M,
                parts: ps,
            }
        })
}

/// The reference: a linear scan of every aligned candidate, lowest first.
fn ref_fit(us: u64, ue: u64, parts: &[(u64, u64)], len: u64, align: u64) -> Option<u64> {
    let mut c = us.div_ceil(align) * align;
    while c.checked_add(len)? <= ue {
        if !parts.iter().any(|&(s, l)| c < s + l && s < c + len) {
            return Some(c);
        }
        c += align;
    }
    None
}

fn overlaps(parts: &[(u64, u64)], o: u64, e: u64) -> bool {
    parts.iter().any(|&(s, l)| o < s + l && s < e)
}

fn part_tuples(l: &Layout) -> Vec<(u64, u64)> {
    l.parts.iter().map(|p| (p.start, p.length)).collect()
}

fn new_type() -> impl Strategy<Value = NewType> {
    prop_oneof![
        Just(NewType::Data),
        Just(NewType::Esp),
        Just(NewType::Msr),
        Just(NewType::Recovery)
    ]
}

fn pf() -> impl Strategy<Value = Pf> {
    prop_oneof![4 => Just(Pf::None), 1 => Just(Pf::Configured), 1 => Just(Pf::Active)]
}

fn fails(cs: &[partmove::alloc::Check], id: &str) -> bool {
    cs.iter().any(|c| c.id == id && c.status == Status::Fail)
}

proptest! {
    #![proptest_config(cfg())]

    /// first_fit == the linear-scan reference: free, aligned, inside the usable area,
    /// non-overlapping, and the lowest such extent.
    #[test]
    fn first_fit_is_the_lowest_free_extent(l in layout_strat(), len_mib in 1u64..40) {
        let parts = part_tuples(&l);
        let len = len_mib * M;
        let want = ref_fit(l.usable_start, l.usable_end, &parts, len, M);
        let got = partops::first_fit(l.usable_start, l.usable_end, &parts, len, M);
        prop_assert_eq!(got, want);
        if let Some(o) = got {
            prop_assert_eq!(o % M, 0, "aligned");
            prop_assert!(o >= l.usable_start && o + len <= l.usable_end, "inside the usable area");
            prop_assert!(!overlaps(&parts, o, o + len), "no overlap");
        }
    }

    /// first_fit holds on arbitrary (misaligned, even overlapping) partition extents too.
    #[test]
    fn first_fit_on_misaligned_parts(
        us in 0u64..32, ue in 33u64..512,
        parts in prop::collection::vec((any::<u64>(), 0u64..100_000_000u64), 0..10),
        len in 1u64..40_000_000,
    ) {
        let parts: Vec<(u64, u64)> = parts.into_iter().map(|(s, l)| (s % 500_000_000, l)).collect();
        let got = partops::first_fit(us * M, ue * M, &parts, len, M);
        prop_assert_eq!(got, ref_fit(us * M, ue * M, &parts, len, M));
        if let Some(o) = got {
            prop_assert_eq!(o % M, 0);
            prop_assert!(o >= us * M && o + len <= ue * M);
            prop_assert!(!overlaps(&parts, o, o + len));
        }
    }

    /// A create plan without --offset: the chosen extent is the reference first fit, the
    /// slot is the lowest free partition number, and ok() is exactly "both exist".
    #[test]
    fn create_plan_first_fit(l in layout_strat(), size_mib in 1u64..40, t in new_type()) {
        let parts = part_tuples(&l);
        let fs = if t.holds_fs() { Fs::Ntfs } else { Fs::None };
        let p = partops::create_plan(&l, size_mib * M, None, t, fs, None, Letter::Auto);
        prop_assert_eq!(p.length, size_mib * M);
        prop_assert_eq!(p.slot, partops::first_free_slot(&l.parts));
        prop_assert_eq!(p.extent.is_some(), partops::first_fit(l.usable_start, l.usable_end, &parts, p.length, M).is_some());
        if t.holds_fs() {
            prop_assert_eq!(p.ok(), p.extent.is_some() && p.slot.is_some());
        }
        if let Some((o, e)) = p.extent {
            prop_assert_eq!(o % M, 0);
            prop_assert_eq!(e - o, p.length);
            prop_assert!(!overlaps(&parts, o, e));
        }
        if let Some(s) = p.slot {
            prop_assert!((1..=partops::MAX_SLOTS).contains(&s));
            prop_assert!(l.parts.iter().all(|q| q.number != s));
            prop_assert!((1..s).all(|n| l.parts.iter().any(|q| q.number == n)), "lowest free number");
        }
    }

    /// An explicit --offset: accepted exactly when aligned, inside the usable area and
    /// non-overlapping — and then the extent is precisely that offset..offset+length.
    #[test]
    fn create_plan_fixed_offset(l in layout_strat(), size_mib in 1u64..40, off in 0u64..600, misalign in 0u64..2) {
        let parts = part_tuples(&l);
        let o = off * M + misalign * (M / 2);
        let p = partops::create_plan(&l, size_mib * M, Some(o), NewType::Data, Fs::None, None, Letter::Auto);
        let fits = o.is_multiple_of(M) && o >= l.usable_start && o + p.length <= l.usable_end && !overlaps(&parts, o, o + p.length);
        prop_assert_eq!(p.extent.is_some(), fits);
        if fits {
            prop_assert_eq!(p.extent, Some((o, o + p.length)));
            prop_assert!(p.fixed);
        }
    }

    /// The GPT entry a plan writes: slot-1 index, inclusive LBAs matching the extent,
    /// the type GUID, and the no-letter attribute iff --no-letter (or the type asks for it).
    #[test]
    fn create_plan_entry(l in layout_strat(), size_mib in 1u64..40, t in new_type(),
                         letter in prop_oneof![Just(Letter::Auto), Just(Letter::No), Just(Letter::At('R'))]) {
        let fs = if t.holds_fs() { Fs::Ntfs } else { Fs::None };
        let lt = if t.holds_fs() { letter } else { Letter::Auto };
        let p = partops::create_plan(&l, size_mib * M, None, t, fs, None, lt);
        prop_assume!(p.ok());
        let id = Guid([0xAB; 16]);
        let e = p.entry(512, id).unwrap();
        let (o, end) = p.extent.unwrap();
        prop_assert_eq!(e.index, p.slot.unwrap() - 1);
        prop_assert_eq!(e.ptype, t.guid());
        prop_assert_eq!(e.id, id);
        prop_assert_eq!(e.first_lba, o / 512);
        prop_assert_eq!(e.last_lba, end / 512 - 1);
        let no_letter = 0x8000_0000_0000_0000u64;
        prop_assert_eq!(e.attrs & no_letter != 0, lt == Letter::No || t == NewType::Msr || t == NewType::Recovery);
    }

    /// The planned entry written into a real entry array parses back byte-for-byte, and
    /// the header it ships in validates (crc, counts).
    #[test]
    fn planned_entry_gpt_round_trip(l in layout_strat(), size_mib in 1u64..40, ss in prop_oneof![Just(512u64), Just(4096u64)]) {
        let p = partops::create_plan(&l, size_mib * M, None, NewType::Data, Fs::Ntfs, None, Letter::Auto);
        prop_assume!(p.ok());
        let id = Guid([0xCD; 16]);
        let new = p.entry(ss, id).unwrap();
        let (num, esize) = (128u32, 128u32);
        let mut raw = vec![0u8; (num * esize) as usize];
        let mut put = |e: &gpt::Entry| {
            let slot = &mut raw[(e.index * esize) as usize..][..esize as usize];
            slot[0..16].copy_from_slice(&e.ptype.0);
            slot[16..32].copy_from_slice(&e.id.0);
            slot[32..40].copy_from_slice(&e.first_lba.to_le_bytes());
            slot[40..48].copy_from_slice(&e.last_lba.to_le_bytes());
            slot[48..56].copy_from_slice(&e.attrs.to_le_bytes());
        };
        for (i, q) in l.parts.iter().enumerate() {
            put(&gpt::Entry { index: i as u32, ptype: q.ptype, id: q.id, first_lba: q.start / ss, last_lba: (q.start + q.length) / ss - 1, attrs: 0 });
        }
        put(&new);
        let h = Header {
            my_lba: 1, alt_lba: l.usable_end / ss + 40, first_usable: l.usable_start / ss, last_usable: l.usable_end / ss - 1,
            disk_guid: l.disk_guid, entries_lba: 2, num_entries: num, entry_size: esize, entries_crc: gpt::crc32(&raw),
        };
        let got = gpt::parse_entries(&raw, &h).unwrap();
        prop_assert!(got.contains(&new), "the planned entry is in the table");
        prop_assert_eq!(got.len(), l.parts.len() + 1);
        Header::parse(&h.to_sector(ss as usize)).unwrap();
    }

    /// The refusal matrix: running Windows, its boot ESP and a torn move always refuse;
    /// ESP/MSR/recovery, BitLocker and a pagefile refuse unless --force-system.
    #[test]
    fn protect_refusal_matrix(
        op in prop_oneof![Just(Op::Delete), Just(Op::Format)],
        t in prop_oneof![Just(guid::BASIC_DATA), Just(guid::EFI), Just(guid::MSR), Just(guid::RECOVERY), Just(guid::MOVING)],
        force in any::<bool>(),
        rw in any::<bool>(), sys_esp in any::<bool>(), boot in any::<bool>(),
        bitlocker in any::<bool>(), mounted in any::<bool>(), pagefile in pf(),
    ) {
        let st = partops::PartStatus { running_windows: rw, system_esp: sys_esp, boot, pagefile, bitlocker, mounted };
        let cs = partops::protect_checks(op, &t, &st, force);
        let some_fail = |id: &str| fails(&cs, id);
        // never overridable
        prop_assert_eq!(some_fail("windows"), rw || boot);
        prop_assert_eq!(some_fail("boot_esp"), sys_esp);
        prop_assert_eq!(some_fail("moving"), t == guid::MOVING);
        prop_assert_eq!(some_fail("volume"), op == Op::Format && !mounted);
        // overridable by --force-system
        let flagged = [("esp", t == guid::EFI && !sys_esp), ("msr", t == guid::MSR), ("recovery", t == guid::RECOVERY), ("bitlocker", bitlocker)];
        for (id, cond) in flagged {
            if cond {
                prop_assert_eq!(fails(&cs, id), !force, "{} force={}", id, force);
                prop_assert_eq!(cs.iter().any(|c| c.id == id && c.status == Status::Warn), force, "{}", id);
            }
        }
        if pagefile != Pf::None {
            prop_assert_eq!(fails(&cs, "pagefile"), !force);
        }
        // nothing else can add a Fail: a clear status on a plain data partition is clean
        if !(rw || boot || sys_esp) && t == guid::BASIC_DATA && !bitlocker && pagefile == Pf::None && (op == Op::Delete || mounted) {
            prop_assert!(cs.iter().all(|c| c.status != Status::Fail));
        }
    }

    /// first_free_slot is always the lowest unused partition number, or None exactly when
    /// every one of the 128 slots is taken.
    #[test]
    fn first_free_slot_is_lowest(nums in prop::collection::hash_set(1u32..=128, 0..128)) {
        let parts: Vec<Part> = nums
            .iter()
            .map(|&n| Part { number: n, start: 0, length: 0, ptype: guid::BASIC_DATA, id: Guid([n as u8; 16]) })
            .collect();
        let got = partops::first_free_slot(&parts);
        let want = (1..=partops::MAX_SLOTS).find(|n| !nums.contains(n));
        prop_assert_eq!(got, want);
    }
}
