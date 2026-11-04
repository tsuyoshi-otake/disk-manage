//! Properties of the platform-independent clone pieces: GPT build/parse, bitmap runs,
//! NTFS boot-sector geometry, extent copy + verify.

use partmove::clone::{self, Extent, NtfsGeom, ReadAt, WriteAt};
use partmove::gpt::{self, Header};
use partmove::guid::{self, Guid};
use proptest::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;

fn cfg() -> ProptestConfig {
    ProptestConfig { cases: 400, failure_persistence: None, ..ProptestConfig::default() }
}

struct Mem(RefCell<Vec<u8>>);

impl ReadAt for Mem {
    fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<(), String> {
        let d = self.0.borrow();
        let end = off as usize + buf.len();
        if end > d.len() {
            return Err("read past end".into());
        }
        buf.copy_from_slice(&d[off as usize..end]);
        Ok(())
    }
}

impl WriteAt for Mem {
    fn write_at(&self, off: u64, buf: &[u8]) -> Result<(), String> {
        let mut d = self.0.borrow_mut();
        let end = off as usize + buf.len();
        if end > d.len() {
            return Err("write past end".into());
        }
        d[off as usize..end].copy_from_slice(buf);
        Ok(())
    }
}

/// A disk that silently corrupts one byte of every write at or after `bad_from`.
struct Flaky {
    mem: Mem,
    bad_from: u64,
}

impl ReadAt for Flaky {
    fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<(), String> {
        self.mem.read_at(off, buf)
    }
}

impl WriteAt for Flaky {
    fn write_at(&self, off: u64, buf: &[u8]) -> Result<(), String> {
        let mut b = buf.to_vec();
        if off >= self.bad_from {
            b[0] ^= 0x40;
        }
        self.mem.write_at(off, &b)
    }
}

/// A snapshot whose clusters in `runs` (LCN, count) read differently every time, like a VSS
/// store file read through the snapshot it backs (VSS does not copy-on-write its own store).
struct Unstable {
    mem: Mem,
    runs: Vec<(u64, u64)>,
    cs: u64,
    reads: Cell<u8>,
}

impl ReadAt for Unstable {
    fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<(), String> {
        self.mem.read_at(off, buf)?;
        self.reads.set(self.reads.get().wrapping_add(1));
        for (i, b) in buf.iter_mut().enumerate() {
            let c = (off + i as u64) / self.cs;
            if self.runs.iter().any(|&(l, n)| c >= l && c < l + n) {
                *b = self.reads.get();
            }
        }
        Ok(())
    }
}

fn bitmap_of(bits: &[bool]) -> Vec<u8> {
    let mut bm = vec![0u8; bits.len().div_ceil(8)];
    for (i, b) in bits.iter().enumerate() {
        if *b {
            bm[i / 8] |= 1 << (i % 8);
        }
    }
    bm
}

fn extents_of(bm: &[u8], clusters: u64, cs: u64) -> Vec<Extent> {
    clone::runs_from_bitmap(bm, clusters, cs, 4 * cs).into_iter().map(|(o, l)| Extent { src: o, dst: o, len: l }).collect()
}

// ---------------- GPT ----------------

#[derive(Clone, Debug)]
struct SrcGpt {
    ss: u64,
    num_entries: u32,
    entry_size: u32,
    disk_guid: Guid,
    /// (first_lba, last_lba, attrs, slot)
    parts: Vec<(u64, u64, u64, u32)>,
    src_lba: u64,
}

fn entry_sectors(g: &SrcGpt) -> u64 {
    (g.num_entries as u64 * g.entry_size as u64).div_ceil(g.ss)
}

fn src_gpt() -> impl Strategy<Value = SrcGpt> {
    (
        prop_oneof![Just(512u64), Just(4096u64)],
        prop_oneof![Just(128u32), Just(16u32), Just(4u32)],
        prop_oneof![3 => Just(128u32), 1 => Just(256u32)],
        any::<[u8; 16]>(),
        prop::collection::vec((1u64..50, 0u64..20, any::<u64>()), 0..4),
    )
        .prop_map(|(ss, num_entries, entry_size, g, sizes)| {
            let mut s = SrcGpt { ss, num_entries, entry_size, disk_guid: Guid(g), parts: vec![], src_lba: 0 };
            let first_usable = 2 + entry_sectors(&s);
            let mut lba = first_usable;
            for (i, (len, gap, attrs)) in sizes.into_iter().enumerate().take(num_entries as usize) {
                lba += gap;
                s.parts.push((lba, lba + len - 1, attrs, (i as u32 * 3) % num_entries));
                lba += len;
            }
            s.parts.dedup_by_key(|p| p.3);
            s.src_lba = lba + 1 + entry_sectors(&s) + 7;
            s
        })
}

fn raw_entries(g: &SrcGpt) -> Vec<u8> {
    let mut raw = vec![0u8; (g.num_entries * g.entry_size) as usize];
    for (k, &(first, last, attrs, slot)) in g.parts.iter().enumerate() {
        let e = &mut raw[(slot * g.entry_size) as usize..][..g.entry_size as usize];
        e[0..16].copy_from_slice(&guid::BASIC_DATA.0);
        e[16..32].fill(k as u8 + 1);
        e[32..40].copy_from_slice(&first.to_le_bytes());
        e[40..48].copy_from_slice(&last.to_le_bytes());
        e[48..56].copy_from_slice(&attrs.to_le_bytes());
        e[56..60].copy_from_slice(&[b'P', 0, b'0' + k as u8, 0]);
    }
    raw
}

fn src_header(g: &SrcGpt, raw: &[u8]) -> Header {
    Header {
        my_lba: 1,
        alt_lba: g.src_lba - 1,
        first_usable: 2 + entry_sectors(g),
        last_usable: g.src_lba - 2 - entry_sectors(g),
        disk_guid: g.disk_guid,
        entries_lba: 2,
        num_entries: g.num_entries,
        entry_size: g.entry_size,
        entries_crc: gpt::crc32(raw),
    }
}

proptest! {
    #![proptest_config(cfg())]

    #[test]
    fn crc32_residue(data in prop::collection::vec(any::<u8>(), 0..300)) {
        let mut d = data.clone();
        d.extend_from_slice(&gpt::crc32(&data).to_le_bytes());
        prop_assert_eq!(gpt::crc32(&d), 0x2144_DF1C);
    }

    #[test]
    fn header_roundtrip_and_any_corruption_detected(g in src_gpt(), at in 0usize..92, flip in 1u8..=255) {
        let raw = raw_entries(&g);
        let h = src_header(&g, &raw);
        let s = h.to_sector(g.ss as usize);
        prop_assert_eq!(Header::parse(&s), Ok(h));
        let mut bad = s.clone();
        bad[at] ^= flip;
        prop_assert!(Header::parse(&bad).is_err());
    }

    #[test]
    fn entries_parse_and_crc(g in src_gpt(), at in any::<prop::sample::Index>(), flip in 1u8..=255) {
        let raw = raw_entries(&g);
        let h = src_header(&g, &raw);
        let e = gpt::parse_entries(&raw, &h).unwrap();
        prop_assert_eq!(e.len(), g.parts.len());
        let mut sorted = g.parts.clone();
        sorted.sort_by_key(|p| p.3);
        for (x, p) in e.iter().zip(&sorted) {
            prop_assert_eq!((x.first_lba, x.last_lba, x.attrs, x.index, x.ptype), (p.0, p.1, p.2, p.3, guid::BASIC_DATA));
        }
        let mut bad = raw.clone();
        let i = at.index(bad.len());
        bad[i] ^= flip;
        prop_assert!(gpt::parse_entries(&bad, &h).is_err());
        prop_assert!(gpt::parse_entries(&raw[..raw.len() - 1], &h).is_err());
    }

    /// Writing build_target's output onto a blank disk yields a valid GPT (both copies) with the
    /// source's entries, sized for the target.
    #[test]
    fn target_gpt_valid(g in src_gpt(), extra in 0u64..100) {
        let raw = raw_entries(&g);
        let h = src_header(&g, &raw);
        let es = entry_sectors(&g);
        let need = g.parts.iter().map(|p| p.1 + 1).max().unwrap_or(2 + es + 1) + 1 + es;
        let total = need + extra;
        let ss = g.ss;
        let writes = gpt::build_target(&h, &raw, ss, total).unwrap();
        prop_assert_eq!(writes.last().unwrap().0, 0, "protective MBR must be written last");
        let disk = Mem(RefCell::new(vec![0u8; (total * ss) as usize]));
        for (off, data) in &writes {
            prop_assert_eq!(off % ss, 0);
            prop_assert_eq!(data.len() as u64 % ss, 0);
            disk.write_at(*off, data).unwrap();
        }
        let d = disk.0.borrow();
        let p = Header::parse(&d[ss as usize..2 * ss as usize]).unwrap();
        prop_assert_eq!(p.my_lba, 1);
        prop_assert_eq!(p.alt_lba, total - 1);
        prop_assert_eq!(p.entries_lba, 2);
        prop_assert_eq!(p.last_usable, total - 2 - es);
        prop_assert_eq!(p.first_usable, 2 + es);
        prop_assert_eq!(p.disk_guid, g.disk_guid);
        let b = Header::parse(&d[((total - 1) * ss) as usize..(total * ss) as usize]).unwrap();
        prop_assert_eq!(b.my_lba, total - 1);
        prop_assert_eq!(b.alt_lba, 1);
        prop_assert_eq!(b.entries_lba, total - 1 - es);
        prop_assert_eq!((b.first_usable, b.last_usable, b.disk_guid), (p.first_usable, p.last_usable, p.disk_guid));
        let pe = gpt::parse_entries(&d[(2 * ss) as usize..], &p).unwrap();
        let be = gpt::parse_entries(&d[(b.entries_lba * ss) as usize..], &b).unwrap();
        prop_assert_eq!(&pe, &gpt::parse_entries(&raw, &h).unwrap());
        prop_assert_eq!(&pe, &be);
        // primary and backup entry arrays don't overlap any partition
        for e in &pe {
            prop_assert!(e.first_lba >= 2 + es && e.last_lba < total - 1 - es);
        }
        // protective MBR
        prop_assert_eq!(&d[510..512], &[0x55, 0xAA]);
        prop_assert_eq!(d[446 + 4], 0xEE);
        prop_assert_eq!(u32::from_le_bytes(d[446 + 8..446 + 12].try_into().unwrap()), 1);
        prop_assert_eq!(u32::from_le_bytes(d[446 + 12..446 + 16].try_into().unwrap()) as u64, (total - 1).min(u32::MAX as u64));
        prop_assert_eq!(&d[446 + 1..446 + 4], &[0, 2, 0]);
        prop_assert_eq!(&d[446 + 5..446 + 8], &[0xFF, 0xFF, 0xFF]);
        prop_assert_eq!(d[446], 0);
        prop_assert!(d[0..446].iter().all(|b| *b == 0));
        prop_assert!(d[462..510].iter().all(|b| *b == 0));
    }

    #[test]
    fn target_too_small_rejected(g in src_gpt().prop_filter("has parts", |g| !g.parts.is_empty()), short in 1u64..10) {
        let raw = raw_entries(&g);
        let h = src_header(&g, &raw);
        let es = entry_sectors(&g);
        let need = g.parts.iter().map(|p| p.1 + 1).max().unwrap() + 1 + es;
        prop_assert!(gpt::build_target(&h, &raw, g.ss, need.saturating_sub(short)).is_err());
        prop_assert!(gpt::build_target(&h, &raw, g.ss, need).is_ok());
    }

    // ---------------- bitmap runs ----------------

    #[test]
    fn runs_cover_exactly_the_set_bits(bits in prop::collection::vec(any::<bool>(), 0..300),
                                       cs_pow in 9u32..17, max_mul in 1u64..6) {
        let cs = 1u64 << cs_pow;
        let max_run = max_mul * cs;
        let mut bitmap = vec![0u8; bits.len().div_ceil(8) + 1];
        for (i, b) in bits.iter().enumerate() {
            if *b { bitmap[i / 8] |= 1 << (i % 8); }
        }
        // garbage beyond `clusters` must be ignored
        let last = bitmap.len() - 1;
        bitmap[last] |= 0xFF << (bits.len() % 8).min(7);
        let runs = clone::runs_from_bitmap(&bitmap, bits.len() as u64, cs, max_run);
        let mut covered = BTreeSet::new();
        let mut prev_end = None;
        for &(off, len) in &runs {
            prop_assert!(len > 0 && len <= max_run);
            prop_assert_eq!(off % cs, 0);
            prop_assert_eq!(len % cs, 0);
            if let Some(pe) = prev_end {
                prop_assert!(off >= pe, "runs sorted, non-overlapping");
                if off == pe { prop_assert_eq!(runs.iter().find(|r| r.0 + r.1 == pe).unwrap().1, max_run, "touching runs only when split at max_run"); }
            }
            prev_end = Some(off + len);
            for c in off / cs..(off + len) / cs { covered.insert(c); }
        }
        let set: BTreeSet<u64> = bits.iter().enumerate().filter(|(_, b)| **b).map(|(i, _)| i as u64).collect();
        prop_assert_eq!(covered, set);
    }

    #[test]
    fn mark_runs_changes_exactly_the_runs(bits in prop::collection::vec(any::<bool>(), 0..200),
                                         runs in prop::collection::vec((0u64..230, 0u64..40), 0..6),
                                         set in any::<bool>(), junk in any::<u8>()) {
        let clusters = bits.len() as u64;
        let mut bm = bitmap_of(&bits);
        bm.extend([0; 4]);
        // bits at or past `clusters` (junk) must never change
        for i in bits.len()..bm.len() * 8 {
            if junk >> (i % 8) & 1 == 1 { bm[i / 8] |= 1 << (i % 8); }
        }
        let before = bm.clone();
        clone::mark_runs(&mut bm, clusters, &runs, set);
        for i in 0..bm.len() * 8 {
            let bit = |b: &[u8]| b[i / 8] >> (i % 8) & 1 == 1;
            let c = i as u64;
            let hit = c < clusters && runs.iter().any(|&(l, n)| c >= l && c < l + n);
            prop_assert_eq!(bit(&bm), if hit { set } else { bit(&before) }, "bit {}", i);
        }
    }

    /// ssdclone's treatment of files a snapshot does not freeze: their clusters are not copied
    /// (so verify never sees them change), and those marked for it are blanked on the target.
    #[test]
    fn unstable_files_left_out_or_zeroed(bits in prop::collection::vec(any::<bool>(), 1..120),
                                         files in prop::collection::vec((0u64..130, 0u64..20, any::<bool>()), 0..5)) {
        let (cs, clusters) = (16u64, bits.len() as u64);
        let n = (clusters * cs) as usize;
        let src = Unstable {
            mem: Mem(RefCell::new((0..n).map(|i| (i * 7 % 251) as u8).collect())),
            runs: files.iter().map(|&(l, c, _)| (l, c)).collect(),
            cs,
            reads: Cell::new(0),
        };
        let mut copy = bitmap_of(&bits);
        let mut zero = vec![0u8; copy.len()];
        for &(l, c, z) in &files {
            clone::mark_runs(&mut copy, clusters, &[(l, c)], false);
            if z { clone::mark_runs(&mut zero, clusters, &[(l, c)], true); }
        }
        let dst = Mem(RefCell::new(vec![0xA5; n]));
        let (mut b, mut v) = (vec![0u8; 4 * cs as usize], vec![0u8; 4 * cs as usize]);
        clone::copy_extents(&src, &dst, &extents_of(&copy, clusters, cs), &mut b, &mut v, true, &mut |_| {}).unwrap();
        clone::copy_extents(&clone::Zeros, &dst, &extents_of(&zero, clusters, cs), &mut b, &mut v, true, &mut |_| {}).unwrap();
        let (d, s) = (dst.0.borrow(), src.mem.0.borrow());
        for c in 0..clusters {
            let inside = |f: &&(u64, u64, bool)| c >= f.0 && c < f.0 + f.1;
            let r = (c * cs) as usize..((c + 1) * cs) as usize;
            let expect = if files.iter().filter(inside).any(|f| f.2) {
                vec![0; cs as usize]
            } else if files.iter().any(|f| inside(&f)) || !bits[c as usize] {
                vec![0xA5; cs as usize]
            } else {
                s[r.clone()].to_vec()
            };
            prop_assert_eq!(&d[r], &expect[..], "cluster {}", c);
        }
    }

    #[test]
    fn whole_splits_exactly(len in 0u64..100_000, max in 1u64..5000) {
        let p = clone::whole(len, max);
        let mut at = 0;
        for (off, l) in p {
            prop_assert_eq!(off, at);
            prop_assert!(l > 0 && l <= max);
            at += l;
        }
        prop_assert_eq!(at, len);
    }

    // the smallest whole-sector range holding [off, off + len)
    #[test]
    fn sector_span_is_the_covering_sectors(ss_pow in 9u32..13, off in 0u64..1 << 40, len in 0u64..1 << 22) {
        let ss = 1u64 << ss_pow;
        let (lo, hi) = clone::sector_span(off, len, ss);
        prop_assert!(lo % ss == 0 && hi % ss == 0);
        prop_assert!(lo <= off && off + len <= hi);
        prop_assert!(off - lo < ss && hi - (off + len) < ss);
        if off % ss == 0 && len % ss == 0 {
            prop_assert_eq!((lo, hi), (off, off + len));
        }
    }

    // ---------------- NTFS geometry ----------------

    #[test]
    fn ntfs_geometry(bps_pow in 9u32..13, spc_pow in 0u32..13, total in any::<u64>()) {
        let bps = 1u64 << bps_pow;
        let mut boot = vec![0u8; 512];
        boot[3..11].copy_from_slice(b"NTFS    ");
        boot[0x0B..0x0D].copy_from_slice(&(bps as u16).to_le_bytes());
        boot[0x0D] = if spc_pow <= 7 { 1u8 << spc_pow } else { (256 - spc_pow) as u8 };
        boot[0x28..0x30].copy_from_slice(&total.to_le_bytes());
        boot[510] = 0x55; boot[511] = 0xAA;
        if bps << spc_pow > clone::MAX_NTFS_CLUSTER {
            prop_assert!(NtfsGeom::parse(&boot).is_none());
            return Ok(());
        }
        let g = NtfsGeom::parse(&boot).unwrap();
        prop_assert_eq!(g, NtfsGeom { bytes_per_sector: bps, cluster_size: bps << spc_pow, total_sectors: total });
        prop_assert_eq!(g.clusters() as u128, total as u128 * bps as u128 / g.cluster_size as u128);
        let mut no_sig = boot.clone(); no_sig[511] = 0;
        prop_assert!(NtfsGeom::parse(&no_sig).is_none());
        let mut fat = boot.clone(); fat[3..11].copy_from_slice(b"MSDOS5.0");
        prop_assert!(NtfsGeom::parse(&fat).is_none());
    }

    // ---------------- copy + verify ----------------

    #[test]
    fn copy_extents_copies_only_extents(src_bytes in prop::collection::vec(any::<u8>(), 64..2048),
                                        picks in prop::collection::vec((0usize..64, 1usize..64), 0..8),
                                        shift in 0u64..512) {
        let n = src_bytes.len();
        let src = Mem(RefCell::new(src_bytes.clone()));
        let dst = Mem(RefCell::new(vec![0xA5; n + 512]));
        let mut extents: Vec<Extent> = vec![];
        let mut used = BTreeSet::new();
        for (o, l) in picks {
            let o = (o * 31) % n;
            let l = l.min(n - o);
            if (o..o + l).any(|i| used.contains(&i)) { continue; }
            used.extend(o..o + l);
            extents.push(Extent { src: o as u64, dst: o as u64 + shift, len: l as u64 });
        }
        let (mut b, mut v) = (vec![0u8; 64], vec![0u8; 64]);
        let mut seen = vec![];
        let total = clone::copy_extents(&src, &dst, &extents, &mut b, &mut v, true, &mut |t| seen.push(t)).unwrap();
        prop_assert_eq!(total, extents.iter().map(|e| e.len).sum::<u64>());
        prop_assert_eq!(seen.last().copied().unwrap_or(0), total);
        prop_assert_eq!(seen.len(), extents.len());
        let d = dst.0.borrow();
        for i in 0..n + 512 {
            let expect = if i as u64 >= shift && used.contains(&(i - shift as usize)) { src_bytes[i - shift as usize] } else { 0xA5 };
            prop_assert_eq!(d[i], expect, "byte {}", i);
        }
    }
}

/// The VMware run that found this: the Data volume's VSS store sat in allocated clusters of its
/// own snapshot, was written while the copy ran, and verify failed on it.
#[test]
fn unstable_source_fails_verify_unless_left_out() {
    let cs = 512;
    let src = Unstable { mem: Mem(RefCell::new(vec![7; 4 * 512])), runs: vec![(1, 1)], cs, reads: Cell::new(0) };
    let dst = Mem(RefCell::new(vec![0; 4 * 512]));
    let (mut b, mut v) = (vec![0u8; 2048], vec![0u8; 2048]);
    let mut bm = vec![0b1111u8];
    let r = clone::copy_extents(&src, &dst, &extents_of(&bm, 4, cs), &mut b, &mut v, true, &mut |_| {});
    assert_eq!(r, Err("verify failed: 2048 bytes at target offset 0".into()));
    clone::mark_runs(&mut bm, 4, &[(1, 1)], false);
    assert_eq!(bm, [0b1101]);
    assert!(clone::copy_extents(&src, &dst, &extents_of(&bm, 4, cs), &mut b, &mut v, true, &mut |_| {}).is_ok());
    // a run reaching past u64::MAX is clamped, not an overflow
    clone::mark_runs(&mut bm, 4, &[(u64::MAX - 1, 5)], true);
    assert_eq!(bm, [0b1101]);
}

#[test]
fn verify_catches_silent_corruption() {
    let src = Mem(RefCell::new((0..=255u8).cycle().take(4096).collect()));
    let extents: Vec<Extent> = (0..8).map(|i| Extent { src: i * 512, dst: i * 512, len: 512 }).collect();
    let (mut b, mut v) = (vec![0u8; 512], vec![0u8; 512]);
    let flaky = Flaky { mem: Mem(RefCell::new(vec![0; 4096])), bad_from: 3 * 512 };
    let r = clone::copy_extents(&src, &flaky, &extents, &mut b, &mut v, true, &mut |_| {});
    assert_eq!(r, Err("verify failed: 512 bytes at target offset 1536".into()));
    // without verify the corruption goes unnoticed (documents what --no-verify gives up)
    let flaky = Flaky { mem: Mem(RefCell::new(vec![0; 4096])), bad_from: 3 * 512 };
    assert!(clone::copy_extents(&src, &flaky, &extents, &mut b, &mut v, false, &mut |_| {}).is_ok());
}

#[test]
fn read_errors_propagate() {
    let src = Mem(RefCell::new(vec![1; 100]));
    let dst = Mem(RefCell::new(vec![0; 100]));
    let (mut b, mut v) = (vec![0u8; 200], vec![0u8; 200]);
    let e = [Extent { src: 50, dst: 0, len: 100 }];
    assert!(clone::copy_extents(&src, &dst, &e, &mut b, &mut v, false, &mut |_| {}).is_err());
    let e = [Extent { src: 0, dst: 50, len: 100 }];
    assert!(clone::copy_extents(&src, &dst, &e, &mut b, &mut v, false, &mut |_| {}).is_err());
}

#[test]
fn ntfs_rejects_bad_geometry() {
    let mk = |bps: u16, spc: u8| {
        let mut b = vec![0u8; 512];
        b[3..11].copy_from_slice(b"NTFS    ");
        b[0x0B..0x0D].copy_from_slice(&bps.to_le_bytes());
        b[0x0D] = spc;
        b[510] = 0x55;
        b[511] = 0xAA;
        NtfsGeom::parse(&b)
    };
    assert!(mk(512, 8).is_some());
    assert!(mk(256, 8).is_none());
    assert!(mk(8192, 8).is_none());
    assert!(mk(768, 8).is_none());
    assert!(mk(512, 0).is_none());
    assert!(mk(512, 3).is_none());
    assert!(mk(512, 0xF4).is_some()); // 2^12 sectors = 2 MiB clusters
    assert!(mk(512, 0xF3).is_none()); // 4 MiB: larger than NTFS allows
    assert!(mk(4096, 0xF7).is_some()); // 2^9 x 4 KiB = 2 MiB
    assert!(mk(4096, 0xF6).is_none());
    assert!(mk(512, 0xF0).is_none());
    // every byte value: powers of two up to 128 direct, 0xF4..=0xFF as 2^(256 - v)
    for v in 0..=255u8 {
        let want = match v {
            1 | 2 | 4 | 8 | 16 | 32 | 64 | 128 => Some(512 * v as u64),
            0xF4..=0xFF => Some(512u64 << (256 - v as u32)),
            _ => None,
        };
        assert_eq!(mk(512, v).map(|g| g.cluster_size), want, "spc byte {v:#x}");
    }
    assert!(NtfsGeom::parse(&[0u8; 100]).is_none());
    // a whole 4 KiB sector is fine; a truncated one is rejected, not indexed out of bounds
    let mut b = vec![0u8; 4096];
    b[3..11].copy_from_slice(b"NTFS    ");
    b[0x0B..0x0D].copy_from_slice(&4096u16.to_le_bytes());
    b[0x0D] = 1;
    b[510] = 0x55;
    b[511] = 0xAA;
    assert_eq!(NtfsGeom::parse(&b).map(|g| g.cluster_size), Some(4096));
    assert!(NtfsGeom::parse(&b[..511]).is_none());
}

#[test]
fn gpt_rejects_malformed_headers() {
    let g = SrcGpt { ss: 512, num_entries: 128, entry_size: 128, disk_guid: Guid([7; 16]), parts: vec![(34, 40, 0, 0)], src_lba: 100 };
    let raw = raw_entries(&g);
    let h = src_header(&g, &raw);
    let s = h.to_sector(512);
    assert_eq!(Header::parse(&s[..92]), Ok(h.clone()));
    assert!(Header::parse(&s[..91]).is_err());
    assert!(Header::parse(&s[..10]).is_err());
    // header size field, with the CRC recomputed over that size: 92..=sector length is valid
    let resized = |size: u32| {
        let mut x = s.clone();
        x[12..16].copy_from_slice(&size.to_le_bytes());
        x[16..20].fill(0);
        let crc = gpt::crc32(&x[..(size as usize).min(512)]);
        x[16..20].copy_from_slice(&crc.to_le_bytes());
        Header::parse(&x)
    };
    for size in [91u32, 60, 513, 4096] {
        assert!(resized(size).is_err(), "size {size}");
    }
    for size in [92u32, 100, 512] {
        assert_eq!(resized(size), Ok(h.clone()), "size {size}");
    }
    // right CRC, wrong signature
    let mut x = s.clone();
    x[0] = b'F';
    x[16..20].fill(0);
    let crc = gpt::crc32(&x[..92]);
    x[16..20].copy_from_slice(&crc.to_le_bytes());
    assert!(Header::parse(&x).is_err());
    for (n, sz) in [(0u32, 128u32), (128, 64), (128, 132), (2048, 128)] {
        let bad = Header { num_entries: n, entry_size: sz, ..h.clone() };
        assert!(Header::parse(&bad.to_sector(512)).is_err(), "{n} x {sz}");
    }
    assert!(Header::parse(&Header { num_entries: 1024, ..h.clone() }.to_sector(512)).is_ok());
    // inverted entry
    let mut raw2 = raw.clone();
    raw2[32..40].copy_from_slice(&50u64.to_le_bytes());
    let h2 = Header { entries_crc: gpt::crc32(&raw2), ..h.clone() };
    assert!(gpt::parse_entries(&raw2, &h2).is_err());
    // a GPT whose header pointers would collide with the backup array
    assert!(gpt::build_target(&h, &raw, 512, 3 + 2 * 32 - 1).is_err());
}

/// Smallest target that still has one usable sector between the two entry arrays.
#[test]
fn gpt_minimum_target_size() {
    for (ss, n) in [(512u64, 128u32), (4096, 128), (512, 4)] {
        let g = SrcGpt { ss, num_entries: n, entry_size: 128, disk_guid: Guid([1; 16]), parts: vec![], src_lba: 1000 };
        let raw = raw_entries(&g);
        let h = src_header(&g, &raw);
        let es = entry_sectors(&g);
        let min = (2 + es) + es + 2;
        assert!(gpt::build_target(&h, &raw, ss, min - 1).is_err(), "{ss} {n}");
        let w = gpt::build_target(&h, &raw, ss, min).unwrap();
        let p = Header::parse(&w[3].1).unwrap();
        assert_eq!((p.first_usable, p.last_usable), (2 + es, 2 + es), "{ss} {n}");
        // a source whose first usable LBA is further in moves the minimum with it
        let h2 = Header { first_usable: 2 + es + 5, ..h.clone() };
        assert!(gpt::build_target(&h2, &raw, ss, min + 4).is_err());
        assert!(gpt::build_target(&h2, &raw, ss, min + 5).is_ok());
    }
}
