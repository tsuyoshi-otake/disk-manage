//! Properties of the `partmove copy` planning in copy.rs: first-fit placement and
//! explicit --offset, the --size rules (same, grown, refused), the refusal matrix,
//! the GPT entry a plan writes (fresh GUID, source type/attributes), and the crash
//! model: the entry is published only after the copy, so a crash beforehand never
//! leaves a visible half-partition.

use partmove::alloc::Status;
use partmove::copy::{self, CopyPlan, SrcPart, Step};
use partmove::engine::{Layout, Part};
use partmove::guid::{self, Guid};
use partmove::partops::{self, Letter};
use proptest::prelude::*;

const M: u64 = partops::ALIGN;

fn cfg() -> ProptestConfig {
    ProptestConfig {
        cases: 1000,
        failure_persistence: None,
        ..ProptestConfig::default()
    }
}

/// A GPT target layout: usable area and partitions in MiB units.
fn layout_strat() -> impl Strategy<Value = Layout> {
    (
        1u64..16,
        64u64..512,
        prop::collection::vec((0u64..48, 1u64..16), 0..10),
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

fn src_strat() -> impl Strategy<Value = SrcPart> {
    (
        1u64..40,                                                  // length, MiB
        prop_oneof![4 => Just(guid::BASIC_DATA), 1 => Just(guid::RECOVERY), 1 => Just(guid::MSR)],
        any::<u64>(),                                              // attributes
        any::<[u8; 16]>(),                                         // unique id
    )
        .prop_map(|(len_mib, ptype, attrs, id)| SrcPart {
            number: 3,
            start: 4 * M,
            length: len_mib * M,
            ptype,
            id: Guid(id),
            attrs,
        })
}

fn host(ntfs: bool, src_ss: u64, dst_ss: u64) -> copy::Host {
    copy::Host { bitlocker: false, ntfs, src_sector: src_ss, dst_sector: dst_ss }
}

fn part_tuples(l: &Layout) -> Vec<(u64, u64)> {
    l.parts.iter().map(|p| (p.start, p.length)).collect()
}

fn overlaps(parts: &[(u64, u64)], o: u64, e: u64) -> bool {
    parts.iter().any(|&(s, l)| o < s + l && s < e)
}

fn fails(p: &CopyPlan, id: &str) -> bool {
    p.checks.iter().any(|c| c.id == id && c.status == Status::Fail)
}

/// The reference first-fit: a linear scan of every aligned candidate, lowest first.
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

proptest! {
    #![proptest_config(cfg())]

    /// Without --offset or --size the copy lands at the reference first fit with the
    /// source's length, and ok() is exactly "extent and slot exist and nothing failed".
    #[test]
    fn copy_plan_first_fit(l in layout_strat(), sp in src_strat()) {
        let parts = part_tuples(&l);
        let p = copy::plan(0, &sp, 1, &l, None, None, Letter::No, &host(true, 512, 512));
        prop_assert_eq!(p.length, sp.length);
        prop_assert_eq!(p.extent.map(|(o, _)| o), ref_fit(l.usable_start, l.usable_end, &parts, p.length, M));
        prop_assert_eq!(p.slot, partops::first_free_slot(&l.parts));
        prop_assert_eq!(p.ok(), p.extent.is_some() && p.slot.is_some());
        if let Some((o, e)) = p.extent {
            prop_assert_eq!(o % M, 0);
            prop_assert_eq!(e - o, p.length);
            prop_assert!(!overlaps(&parts, o, e));
        }
    }

    /// An explicit --offset is accepted exactly when aligned, inside the usable area
    /// and non-overlapping.
    #[test]
    fn copy_plan_fixed_offset(l in layout_strat(), sp in src_strat(), off in 0u64..600, misalign in 0u64..2) {
        let parts = part_tuples(&l);
        let o = off * M + misalign * (M / 2);
        let p = copy::plan(0, &sp, 1, &l, None, Some(o), Letter::No, &host(true, 512, 512));
        let fits = o.is_multiple_of(M) && o >= l.usable_start && o + p.length <= l.usable_end && !overlaps(&parts, o, o + p.length);
        prop_assert_eq!(p.extent.is_some(), fits);
        if fits {
            prop_assert_eq!(p.extent, Some((o, o + p.length)));
            prop_assert!(p.fixed);
        }
    }

    /// The --size rules: absent keeps the source's length, smaller refuses, equal or
    /// bigger accepts (bigger rounds to a whole MiB and grows the NTFS when NTFS).
    #[test]
    fn copy_plan_size_rules(l in layout_strat(), sp in src_strat(), req in 0u64..80, ntfs in any::<bool>()) {
        let size = req * M;
        let p = copy::plan(0, &sp, 1, &l, Some(size), None, Letter::No, &host(ntfs, 512, 512));
        if size == 0 || size < sp.length {
            prop_assert!(fails(&p, "size"));
            prop_assert!(!p.ok());
        } else {
            prop_assert_eq!(p.length, size.div_ceil(M) * M);
            prop_assert_eq!(p.grow_fs(), ntfs && p.extent.is_some() && p.length > sp.length);
            prop_assert!(!fails(&p, "size"));
        }
    }

    /// The refusal matrix: same disk, sector mismatch, BitLocker and a torn move all
    /// refuse; a plain source is clean.
    #[test]
    fn copy_plan_refusals(
        l in layout_strat(),
        sp in src_strat(),
        same in any::<bool>(),
        sector_mismatch in any::<bool>(),
        bitlocker in any::<bool>(),
        moving in any::<bool>(),
    ) {
        let mut sp = sp;
        if moving {
            sp.ptype = guid::MOVING;
        }
        let h = copy::Host {
            bitlocker,
            ntfs: true,
            src_sector: 512,
            dst_sector: if sector_mismatch { 4096 } else { 512 },
        };
        let p = copy::plan(0, &sp, if same { 0 } else { 1 }, &l, None, None, Letter::No, &h);
        prop_assert_eq!(fails(&p, "same_disk"), same);
        prop_assert_eq!(fails(&p, "sector_size"), sector_mismatch);
        prop_assert_eq!(fails(&p, "bitlocker"), bitlocker);
        prop_assert_eq!(fails(&p, "moving"), moving);
        prop_assert_eq!(p.ok(), !(same || sector_mismatch || bitlocker || moving) && p.extent.is_some() && p.slot.is_some());
    }

    /// An MSR source copies raw; --letter on it refuses (it has no volume).
    #[test]
    fn copy_plan_msr_letter(l in layout_strat(), sp in src_strat(), at in any::<bool>()) {
        let sp = SrcPart { ptype: guid::MSR, ..sp };
        let letter = if at { Letter::At('R') } else { Letter::No };
        let p = copy::plan(0, &sp, 1, &l, None, None, letter, &host(false, 512, 512));
        prop_assert_eq!(fails(&p, "letter"), at);
        prop_assert_eq!(p.ok(), !at && p.extent.is_some() && p.slot.is_some());
    }

    /// The GPT entry a plan writes: fresh GUID (never the source's), the source's
    /// type and attributes, the no-automount bit iff no letter was asked, and LBAs
    /// matching the extent.
    #[test]
    fn copy_plan_entry(
        l in layout_strat(),
        sp in src_strat(),
        letter in prop_oneof![Just(Letter::No), Just(Letter::At('R'))],
        new_id in any::<[u8; 16]>(),
    ) {
        let letter = if sp.ptype == guid::MSR { Letter::No } else { letter };
        let p = copy::plan(0, &sp, 1, &l, None, None, letter, &host(true, 512, 512));
        prop_assume!(p.ok());
        let id = Guid(new_id);
        let e = p.entry(512, id).unwrap();
        let (o, end) = p.extent.unwrap();
        prop_assert_eq!(e.index, p.slot.unwrap() - 1);
        prop_assert_eq!(e.ptype, sp.ptype);
        prop_assert_eq!(e.id, id);
        prop_assert_ne!(e.id, sp.id);
        prop_assert_eq!(e.first_lba, o / 512);
        prop_assert_eq!(e.last_lba, end / 512 - 1);
        prop_assert_eq!(e.attrs & !guid::ATTR_NO_AUTOMOUNT, sp.attrs & !guid::ATTR_NO_AUTOMOUNT);
        prop_assert_eq!(e.attrs & guid::ATTR_NO_AUTOMOUNT != 0, letter == Letter::No || sp.attrs & guid::ATTR_NO_AUTOMOUNT != 0);
    }

    /// The step order: data (and the hidden-sectors fix for NTFS) before Publish;
    /// ExtendFs only for a grown NTFS, and always last.
    #[test]
    fn copy_steps_order(l in layout_strat(), sp in src_strat(), ntfs in any::<bool>(), grow in 0u64..40) {
        let size = (sp.length / M + grow) * M;
        let p = copy::plan(0, &sp, 1, &l, Some(size), None, Letter::No, &host(ntfs, 512, 512));
        let s = copy::steps(&p);
        let publish = s.iter().position(|x| *x == Step::Publish).unwrap();
        prop_assert!(s[..publish].contains(&Step::CopyData));
        prop_assert_eq!(s[..publish].contains(&Step::FixHidden), ntfs);
        prop_assert_eq!(s.last() == Some(&Step::ExtendFs), p.grow_fs());
        prop_assert!(!s[..publish].contains(&Step::ExtendFs));
    }
}

/// The model disk the crash test drives: `parts` is what a user sees, `writes` the
/// byte ranges an apply has touched, `fs_len` the new partition's filesystem size.
struct Model {
    parts: Vec<(u64, u64, Guid)>,
    writes: Vec<(u64, u64)>,
    fs_len: u64,
}

impl Model {
    /// Run the plan's steps, crashing `after` steps in (None = run to the end).
    fn run(p: &CopyPlan, ss: u64, id: Guid, after: Option<usize>) -> Model {
        let (dst_start, _) = p.extent.unwrap();
        let mut m = Model { parts: Vec::new(), writes: Vec::new(), fs_len: p.src.length };
        for (i, s) in copy::steps(p).iter().enumerate() {
            if after == Some(i) {
                return m; // crash: everything from this step on never ran
            }
            match s {
                Step::CopyData => m.writes.push((dst_start, p.src.length)),
                Step::FixHidden => m.writes.push((dst_start, 2 * ss)),
                Step::Publish => m.parts.push((dst_start, p.length, id)),
                Step::ExtendFs => m.fs_len = p.length,
            }
        }
        m
    }
}

proptest! {
    #![proptest_config(cfg())]

    /// The crash model: a stop before Publish never shows a partition; every write
    /// before it lands inside the free extent (unallocated garbage). At or after
    /// Publish the entry exists with the fresh GUID — complete or extendable.
    #[test]
    fn copy_crash_leaves_no_half_partition(
        l in layout_strat(),
        sp in src_strat(),
        ntfs in any::<bool>(),
        grow in 0u64..40,
        after in prop::option::of(0usize..6),
    ) {
        let size = (sp.length / M + grow) * M;
        let p = copy::plan(0, &sp, 1, &l, Some(size), None, Letter::No, &host(ntfs, 512, 512));
        prop_assume!(p.ok());
        let id = Guid([0xAB; 16]);
        let m = Model::run(&p, 512, id, after);
        let published = m.parts.iter().find(|(_, _, i)| *i == id);
        let steps = copy::steps(&p);
        let crash = after.unwrap_or(steps.len());
        if crash < steps.iter().position(|x| *x == Step::Publish).unwrap() + 1 {
            prop_assert!(published.is_none(), "no partition visible before the entry lands");
        } else {
            let (o, len, _) = *published.unwrap();
            let (want_o, want_e) = p.extent.unwrap();
            prop_assert_eq!((o, len), (want_o, want_e - want_o));
            // after Publish, the fs is either the source's size or already extended
            prop_assert!(m.fs_len == p.src.length || m.fs_len == p.length);
        }
        // nothing ever wrote outside the planned extent
        let (o, e) = p.extent.unwrap();
        for (s, l) in &m.writes {
            prop_assert!(*s >= o && *s + *l <= e, "write {s}..{} outside {o}..{e}", *s + *l);
        }
    }
}
