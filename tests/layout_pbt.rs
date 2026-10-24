//! Properties of `ssdclone --grow-c`'s target layout (layout::grow_after), of the GPT it is
//! written into (gpt::relocate + build_target), and of the NTFS hidden-sectors fix-up.

use partmove::gpt::{self, Entry, Header};
use partmove::guid::{self, Guid};
use partmove::layout;
use proptest::prelude::*;

fn cfg() -> ProptestConfig {
    ProptestConfig { cases: 1000, failure_persistence: None, ..ProptestConfig::default() }
}

/// A source disk's partitions (in GPT slot order, which is not disk order) and usable area.
#[derive(Clone, Debug)]
struct Src {
    align: u64,
    first_usable: u64,
    last_usable: u64,
    entries: Vec<Entry>,
    /// GPT index of the Windows partition
    c: u32,
}

impl Src {
    fn by_disk_order(es: &[Entry]) -> Vec<u32> {
        let mut v: Vec<&Entry> = es.iter().collect();
        v.sort_by_key(|e| e.first_lba);
        v.into_iter().map(|e| e.index).collect()
    }

    fn c_entry(&self) -> &Entry {
        self.entries.iter().find(|e| e.index == self.c).unwrap()
    }

    fn max_last(&self) -> u64 {
        self.entries.iter().map(|e| e.last_lba).max().unwrap()
    }
}

fn src_layout() -> impl Strategy<Value = Src> {
    (
        prop_oneof![Just(1u64), Just(8u64), Just(256u64), Just(2048u64), 2u64..64],
        1u64..40,
        // (gap in align units, misalignment, misaligned?, length in align units, odd length, attributes)
        prop::collection::vec((0u64..4, any::<u64>(), prop::bool::weighted(0.2), 1u64..5, any::<u64>(), any::<u64>()), 1..7),
        any::<prop::sample::Index>(),
        (0u64..3, any::<u64>()),
    )
        .prop_flat_map(|(align, first_usable, parts, c, tail)| {
            let n = parts.len();
            let slots = Just((0u32..128).collect::<Vec<_>>()).prop_shuffle().prop_map(move |v| v[..n].to_vec());
            (Just((align, first_usable, parts, c, tail)), slots)
        })
        .prop_map(|((align, first_usable, parts, c, (tail_units, tail_odd)), slots)| {
            let mut lba = first_usable;
            let mut entries = Vec::new();
            for (k, ((gap, odd, mis, len, odd_len, attrs), slot)) in parts.into_iter().zip(slots).enumerate() {
                let first = if mis { lba + gap * align + odd % align } else { lba.div_ceil(align) * align + gap * align };
                let len = len * align + if mis { odd_len % align } else { 0 };
                let ptype = [guid::BASIC_DATA, guid::RECOVERY, guid::EFI, guid::MSR][k % 4];
                entries.push(Entry { index: slot, ptype, id: Guid([k as u8 + 1; 16]), first_lba: first, last_lba: first + len - 1, attrs });
                lba = first + len;
            }
            let c = Src::by_disk_order(&entries)[c.index(entries.len())];
            entries.sort_by_key(|e| e.index); // parse_entries' order
            Src { align, first_usable, last_usable: lba - 1 + tail_units * align + tail_odd % align, entries, c }
        })
}

fn grow(s: &Src, dst_last_usable: u64) -> Result<Vec<Entry>, String> {
    layout::grow_after(&s.entries, s.c, s.align, s.last_usable, s.first_usable, dst_last_usable)
}

proptest! {
    #![proptest_config(cfg())]

    /// On a target at least as large as the source: nothing overlaps, everything is inside the
    /// usable area, disk order / sizes / GUIDs / attributes are kept, C and what precedes it
    /// stay put, the partitions after C all move by the same multiple of the alignment (so each
    /// keeps its alignment), and that shift is the largest such multiple of the added space.
    #[test]
    fn grows_after_c(s in src_layout(), extra in 0u64..50_000) {
        let dst_lu = s.last_usable + extra;
        let out = grow(&s, dst_lu).unwrap();
        prop_assert_eq!(out.len(), s.entries.len());
        let c = s.c_entry().clone();
        let shift = extra / s.align * s.align;
        for (a, b) in s.entries.iter().zip(&out) {
            prop_assert_eq!((a.index, a.ptype, a.id, a.attrs), (b.index, b.ptype, b.id, b.attrs));
            prop_assert_eq!(a.last_lba - a.first_lba, b.last_lba - b.first_lba, "size kept");
            prop_assert!(b.first_lba >= s.first_usable && b.last_lba <= dst_lu, "inside the usable area");
            prop_assert_eq!(b.first_lba % s.align, a.first_lba % s.align, "alignment kept");
            if a.first_lba <= c.first_lba {
                prop_assert_eq!(a, b, "C and what precedes it stay put");
            } else {
                prop_assert_eq!(b.first_lba - a.first_lba, shift, "partitions after C move together");
            }
        }
        prop_assert_eq!(Src::by_disk_order(&out), Src::by_disk_order(&s.entries), "disk order kept");
        let mut sorted = out.clone();
        sorted.sort_by_key(|e| e.first_lba);
        for w in sorted.windows(2) {
            prop_assert!(w[0].last_lba < w[1].first_lba, "no overlap");
        }
        // the free space right after C grew by the shift; the partitions after C end as far from
        // the end as on the source, plus what is left of the added space below one alignment unit
        let next = |es: &[Entry]| es.iter().filter(|e| e.first_lba > c.first_lba).map(|e| e.first_lba).min();
        if let (Some(a), Some(b)) = (next(&s.entries), next(&out)) {
            prop_assert_eq!(b - a, shift);
            let tail = dst_lu - out.iter().map(|e| e.last_lba).max().unwrap();
            prop_assert_eq!(tail, s.last_usable - s.max_last() + extra % s.align);
        }
        if s.entries.iter().all(|e| e.first_lba % s.align == 0) {
            prop_assert!(out.iter().all(|e| e.first_lba % s.align == 0), "aligned stays aligned");
        }
    }

    /// Same size: nothing moves. Smaller, as long as the layout still fits: nothing moves either.
    #[test]
    fn identity_unless_larger(s in src_layout(), less in 0u64..10_000) {
        prop_assert_eq!(grow(&s, s.last_usable).unwrap(), s.entries.clone());
        let dst_lu = s.last_usable.saturating_sub(less);
        match grow(&s, dst_lu) {
            Ok(out) => {
                prop_assert!(dst_lu >= s.max_last());
                prop_assert_eq!(out, s.entries.clone());
            }
            Err(e) => {
                prop_assert!(dst_lu < s.max_last(), "refused although it fits: {}", e);
                prop_assert!(e.contains("does not fit"), "{}", e);
            }
        }
    }

    /// Refused cleanly (an error, no panic, no partial result) when the target cannot hold the
    /// layout, when C is unknown, and when the source partitions overlap.
    #[test]
    fn refuses_what_cannot_fit(s in src_layout(), short in 1u64..1000, unknown in 128u32..1000,
                               first in 0usize..6, extra in 0u64..50_000) {
        prop_assert!(grow(&s, s.max_last().saturating_sub(short)).is_err());
        let min_first = s.entries.iter().map(|e| e.first_lba).min().unwrap();
        let r = layout::grow_after(&s.entries, s.c, s.align, s.last_usable, min_first + 1, s.last_usable + extra);
        prop_assert!(r.is_err());
        prop_assert!(layout::grow_after(&s.entries, unknown, s.align, s.last_usable, s.first_usable, s.last_usable + extra).is_err());
        prop_assert!(layout::grow_after(&s.entries, s.c, 0, s.last_usable, s.first_usable, s.last_usable + extra).is_err());
        if s.entries.len() > 1 {
            // make one partition run into the next one on the disk
            let order = Src::by_disk_order(&s.entries);
            let i = first % (order.len() - 1);
            let next_first = s.entries.iter().find(|e| e.index == order[i + 1]).unwrap().first_lba;
            let mut bad = s.entries.clone();
            bad.iter_mut().find(|e| e.index == order[i]).unwrap().last_lba = next_first;
            let r = layout::grow_after(&bad, s.c, s.align, s.last_usable, s.first_usable, s.last_usable + extra);
            prop_assert!(r.unwrap_err().contains("overlap"));
        }
    }

    /// The planned layout survives the GPT round trip: relocate + build_target on the target's
    /// size, parsed back, gives exactly the planned entries, and every other entry byte (type,
    /// GUID, attributes, name) is the source's. On a target of the source's size the GPT's usable
    /// area is the source's, so the layout is the identity there.
    #[test]
    fn gpt_round_trip(s in src_layout(), ss in prop_oneof![Just(512u64), Just(4096u64)], extra in 0u64..50_000) {
        let (num, esize) = (128u32, 128u32);
        let es = (num as u64 * esize as u64).div_ceil(ss);
        let s = shifted(&s, 2 + es);
        let mut raw = vec![0u8; (num * esize) as usize];
        for e in &s.entries {
            let slot = &mut raw[(e.index * esize) as usize..][..esize as usize];
            slot[0..16].copy_from_slice(&e.ptype.0);
            slot[16..32].copy_from_slice(&e.id.0);
            slot[32..40].copy_from_slice(&e.first_lba.to_le_bytes());
            slot[40..48].copy_from_slice(&e.last_lba.to_le_bytes());
            slot[48..56].copy_from_slice(&e.attrs.to_le_bytes());
            slot[56..60].copy_from_slice(&[b'P', 0, b'0' + (e.index % 10) as u8, 0]);
        }
        let src_total = s.last_usable + 2 + es;
        let h = Header {
            my_lba: 1, alt_lba: src_total - 1, first_usable: s.first_usable, last_usable: s.last_usable,
            disk_guid: Guid([7; 16]), entries_lba: 2, num_entries: num, entry_size: esize, entries_crc: gpt::crc32(&raw),
        };
        prop_assert_eq!(gpt::target_usable(&h, ss, src_total).unwrap(), (h.first_usable, h.last_usable));
        let total = src_total + extra;
        let (first, last) = gpt::target_usable(&h, ss, total).unwrap();
        let placed = layout::grow_after(&s.entries, s.c, s.align, h.last_usable, first, last).unwrap();
        if extra == 0 { prop_assert_eq!(&placed, &s.entries); }
        let (h2, raw2) = gpt::relocate(&h, &raw, &placed);
        prop_assert_eq!(gpt::parse_entries(&raw2, &h2).unwrap(), placed.clone());
        for (i, (a, b)) in raw.chunks(esize as usize).zip(raw2.chunks(esize as usize)).enumerate() {
            prop_assert_eq!(&a[..32], &b[..32], "slot {}", i);
            prop_assert_eq!(&a[48..], &b[48..], "slot {}", i);
        }
        let writes = gpt::build_target(&h2, &raw2, ss, total).unwrap();
        let sector = |off: u64| writes.iter().find(|w| w.0 == off).unwrap().1.clone();
        let p = Header::parse(&sector(ss)).unwrap();
        prop_assert_eq!(gpt::parse_entries(&sector(2 * ss), &p).unwrap(), placed);
    }

    /// set_hidden_sectors changes exactly the u32 at 0x1C of an NTFS boot sector, and only when
    /// the start fits in it.
    #[test]
    fn hidden_sectors(mut boot in prop::collection::vec(any::<u8>(), 512..=512), ntfs in any::<bool>(),
                      lba in prop_oneof![0u64..=(u32::MAX as u64), any::<u64>()]) {
        if ntfs { boot[3..11].copy_from_slice(b"NTFS    "); }
        let before = boot.clone();
        let changed = layout::set_hidden_sectors(&mut boot, lba);
        let fits = lba <= u32::MAX as u64;
        prop_assert_eq!(changed, ntfs && fits && before[0x1C..0x20] != (lba as u32).to_le_bytes());
        for i in 0..512 {
            if !(0x1C..0x20).contains(&i) { prop_assert_eq!(boot[i], before[i]); }
        }
        if ntfs && fits {
            prop_assert_eq!(u32::from_le_bytes(boot[0x1C..0x20].try_into().unwrap()) as u64, lba);
            prop_assert!(!layout::set_hidden_sectors(&mut boot, lba), "idempotent");
        } else {
            prop_assert_eq!(&boot, &before);
        }
        prop_assert!(!layout::set_hidden_sectors(&mut boot[..511], 1), "short buffers are not boot sectors");
    }
}


/// The same layout `by` sectors further in (room for a real GPT in front of it).
fn shifted(s: &Src, by: u64) -> Src {
    let mut s = s.clone();
    s.first_usable += by;
    s.last_usable += by;
    for e in &mut s.entries {
        e.first_lba += by;
        e.last_lba += by;
    }
    s
}
