//! Properties of the offline NTFS shrink planner (src/shrink.rs, #13 stage
//! B): on random small volumes — fragmented files, sparse runs, attributes
//! split over extension records, a split MFT — with a random target size,
//! either the plan refuses for a reason that is true, or applying it keeps
//! every file's bytes, leaves every run below the reserved cluster, and
//! passes ntfsmap::check.

use partmove::ntfsmap::{self, testvol::*, Map, Run, AT_DATA, AT_INDEX_ALLOCATION, BAD_CLUS, MFT_MIRR, ROOT};
use partmove::shrink;
use proptest::prelude::*;
use std::collections::BTreeMap;

fn cfg() -> ProptestConfig {
    ProptestConfig { cases: 300, failure_persistence: None, ..ProptestConfig::default() }
}

fn xorshift(s: &mut u64) -> u64 {
    let mut x = *s | 1;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *s = x;
    x
}

fn rnd(s: &mut u64, n: u64) -> u64 {
    xorshift(s) % n.max(1)
}

/// pull a run of up to 5 clusters out of a random free range, splitting it
fn take(free: &mut Vec<(u64, u64)>, s: &mut u64) -> Option<(u64, u64)> {
    if free.is_empty() {
        return None;
    }
    let i = rnd(s, free.len() as u64) as usize;
    let (l, n) = free[i];
    let take = 1 + rnd(s, n.min(5));
    let off = rnd(s, n - take + 1);
    let at = l + off;
    let mut rem = Vec::new();
    if off > 0 {
        rem.push((l, off));
    }
    if off + take < n {
        rem.push((at + take, n - off - take));
    }
    free.splice(i..i + 1, rem);
    Some((at, take))
}

/// A small volume: metadata packed low, then files of fragmented runs over
/// the rest — sparse runs, named streams, attribute-list splits and,
/// sometimes, a two-run $MFT whose later segment lives in an extension
/// record.
fn build(seed: u64) -> TVol {
    let mut s = seed;
    let spc = [1u64, 2, 4, 8][rnd(&mut s, 4) as usize];
    let cs = 512 * spc;
    let (boot, mirr, mft_len, log) = (8192u64.div_ceil(cs), (4 * 1024u64).div_ceil(cs), (64 * 1024u64).div_ceil(cs), 8192u64.div_ceil(cs));
    // the bitmap's real size (a byte per 8 clusters) never exceeds 2 clusters
    // at these sizes; reserve 2 so the layout arithmetic stays simple
    let bm = 2u64;
    let mft_at = boot + mirr;
    let frag = rnd(&mut s, 100) < 25 && mft_len >= 4;
    let mft0 = if frag { mft_len / 2 } else { mft_len };
    let log_at = mft_at + mft0;
    let bitmap_at = log_at + log;
    let gap = if frag { rnd(&mut s, 6) } else { 0 };
    let mft1_at = bitmap_at + bm + gap;
    let mft = if frag { vec![(mft_at, mft0), (mft1_at, mft_len - mft0)] } else { vec![(mft_at, mft_len)] };
    let meta_end = if frag { mft1_at + (mft_len - mft0) } else { bitmap_at + bm };
    let files_area = 24 + rnd(&mut s, 280);
    let clusters = meta_end + files_area;
    let mut free = vec![(meta_end, files_area)];
    if gap > 0 {
        free.push((bitmap_at + bm, gap));
    }
    let mut files = Vec::new();
    for fi in 0..1 + rnd(&mut s, 5) {
        let mut attrs = Vec::new();
        for ai in 0..1 + rnd(&mut s, 2) {
            let (ty, name) = if ai == 0 {
                (AT_DATA, String::new())
            } else if rnd(&mut s, 100) < 40 {
                (AT_INDEX_ALLOCATION, "$I30".to_string())
            } else {
                (AT_DATA, "ads".to_string())
            };
            let mut runs = Vec::new();
            for _ in 0..1 + rnd(&mut s, 6) {
                if rnd(&mut s, 100) < 15 {
                    runs.push((None, 1 + rnd(&mut s, 4)));
                } else if let Some((l, n)) = take(&mut free, &mut s) {
                    runs.push((Some(l), n));
                }
            }
            if runs.is_empty() {
                break;
            }
            // bounded so the generated files always fit the 64-record MFT
            let split: Vec<usize> = (1..runs.len()).filter(|_| rnd(&mut s, 100) < 20).take(2).collect();
            attrs.push(TAttr { ty, name: name.encode_utf16().collect(), runs, split });
        }
        if attrs.is_empty() {
            attrs.push(TAttr { ty: AT_DATA, name: vec![], runs: vec![(None, 1)], split: vec![] });
        }
        files.push(TFile { name: format!("f{fi}"), parent: ROOT, attrs });
    }
    TVol { sector: 512, spc, clusters, rec_size: 1024, mft, mft_split: frag, bitmap_at, log_at, files }
}

use ntfsmap::bit;

/// every attribute's bytes through its runs (sparse as zeros), so a plan can
/// be checked to preserve file contents
fn contents(m: &Map, img: &[u8], cs: u64) -> BTreeMap<(u64, u32, Vec<u16>), Vec<u8>> {
    let mut out: BTreeMap<(u64, u32, Vec<u16>), Vec<u8>> = BTreeMap::new();
    // $BadClus:$Bad is a hole the shrink cuts, not data
    for s in m.segments.iter().filter(|s| s.base != BAD_CLUS) {
        let buf = out.entry((s.base, s.ty, s.name.clone())).or_default();
        for r in &s.runs {
            match r.lcn {
                Some(l) => buf.extend_from_slice(&img[(l * cs) as usize..((l + r.len) * cs) as usize]),
                None => buf.extend(std::iter::repeat_n(0, (r.len * cs) as usize)),
            }
        }
    }
    out
}

/// every refusal the planner may legitimately make on this volume: the
/// generation keeps runlists small enough that the record-space refusal can
/// never fire
fn refusal(m: &Map, bm: &[u8], new: u64) -> bool {
    let g = &m.geom;
    if new > g.clusters || new <= 8192u64.div_ceil(g.cluster) {
        return true;
    }
    if !ntfsmap::check(m, bm).is_empty() {
        return true;
    }
    let tail = new - 1;
    let hits = |runs: &[Run]| runs.iter().any(|r| r.lcn.is_some_and(|l| l + r.len > tail));
    match m.mft_runs.first() {
        Some(r) if r.lcn.is_some() && !hits(std::slice::from_ref(r)) => {}
        _ => return true,
    }
    for s in &m.segments {
        let protected = (s.base == MFT_MIRR && s.ty == AT_DATA && s.name.is_empty()) || ntfsmap::is_bad(s);
        if protected && hits(&s.runs) {
            return true;
        }
    }
    let above: u64 = (new..g.clusters).filter(|&c| bit(bm, c)).count() as u64;
    let free_below: u64 = (0..new).filter(|&c| !bit(bm, c)).count() as u64;
    free_below < above + 1
}

proptest! {
    #![proptest_config(cfg())]

    #[test]
    fn a_plan_either_refuses_rightly_or_shrinks_cleanly(seed in any::<u64>(), new_seed in any::<u64>()) {
        let v = build(seed);
        let (img, _) = v.build();
        let cs = v.cluster();
        let mut rd = |off: u64, buf: &mut [u8]| -> Result<(), String> {
            buf.copy_from_slice(img.get(off as usize..off as usize + buf.len()).ok_or("read past the image")?);
            Ok(())
        };
        let m = ntfsmap::read_map(&mut rd, v.sector).unwrap();
        let bm = ntfsmap::volume_bitmap(&mut rd, &m).unwrap();
        prop_assert_eq!(ntfsmap::check(&m, &bm), Vec::<String>::new(), "the generator must map clean");
        // up to the volume's own cluster count: a one-cluster shrink of a
        // cluster-aligned partition
        let new = 1 + new_seed % v.clusters;
        match shrink::plan(&m, &bm, new) {
            Err(e) => prop_assert!(refusal(&m, &bm, new), "{e}"),
            Ok(p) => {
                // the plan's own shape: steps grouped by record, sources
                // allocated at or past the reserved cluster, destinations
                // free, below it and disjoint
                let mut seen: Vec<u64> = Vec::new();
                let mut dsts: Vec<(u64, u64)> = Vec::new();
                for s in &p.steps {
                    if seen.last() != Some(&s.rec) {
                        prop_assert!(!seen.contains(&s.rec), "record {}'s steps are split", s.rec);
                        seen.push(s.rec);
                    }
                    prop_assert!(s.lcn + s.len > p.tail);
                    // testvol's $MFTMirr holds 4 records
                    prop_assert_eq!(s.in_mirror(&m), s.rec < 4);
                    for c in s.lcn..s.lcn + s.len {
                        prop_assert!(bit(&bm, c), "source cluster {c} is not allocated");
                    }
                    for &(d, n) in &s.dst {
                        prop_assert!(d + n <= p.tail);
                        dsts.push((d, n));
                    }
                }
                for &(d, n) in &dsts {
                    for c in d..d + n {
                        prop_assert!(!bit(&bm, c), "destination cluster {c} is not free");
                    }
                }
                dsts.sort_unstable();
                for w in dsts.windows(2) {
                    prop_assert!(w[0].0 + w[0].1 <= w[1].0, "destinations overlap");
                }
                // apply it: a consistent smaller volume with the same bytes
                let (mut m2, mut bm2, mut img2) = (m.clone(), bm.clone(), img.clone());
                shrink::apply(&mut m2, &mut bm2, &p, |s, d, n| img2.copy_within((s * cs) as usize..((s + n) * cs) as usize, (d * cs) as usize)).unwrap();
                prop_assert_eq!(ntfsmap::check(&m2, &bm2), Vec::<String>::new());
                for s in &m2.segments {
                    for r in &s.runs {
                        if let Some(l) = r.lcn {
                            prop_assert!(l + r.len <= p.tail, "a run survives past the reserved cluster");
                        }
                    }
                }
                for c in p.tail..v.clusters {
                    prop_assert!(!bit(&bm2, c), "cluster {c} past the end is still marked");
                }
                // the geometry and $BadClus:$Bad name the new volume
                prop_assert_eq!(m2.geom.sectors / (cs / v.sector), p.tail);
                let b = ntfsmap::attr_segments(&m2, BAD_CLUS, AT_DATA, &ntfsmap::bad_name());
                prop_assert_eq!(b.len(), 1);
                prop_assert_eq!((b[0].end_vcn, b[0].sizes.1), (p.tail, p.tail * cs));
                // a replayed plan is stale and refused before it changes anything
                if !p.steps.is_empty() {
                    let (m3, bm3) = (m2.clone(), bm2.clone());
                    let again = shrink::apply(&mut m2, &mut bm2, &p, |_, _, _| ());
                    prop_assert!(again.is_err(), "a replayed plan was accepted");
                    prop_assert_eq!(&m2.segments, &m3.segments);
                    prop_assert_eq!(&bm2, &bm3);
                }
                prop_assert_eq!(contents(&m, &img, cs), contents(&m2, &img2, cs));
            }
        }
    }
}

// a property that only ever refuses proves nothing: the generator must reach plans
#[test]
fn the_generator_reaches_plans() {
    let (mut ok, mut steps) = (0, 0);
    for seed in 0..300u64 {
        let v = build(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let (img, _) = v.build();
        let mut rd = |off: u64, buf: &mut [u8]| -> Result<(), String> {
            buf.copy_from_slice(img.get(off as usize..off as usize + buf.len()).ok_or("read past the image")?);
            Ok(())
        };
        let m = ntfsmap::read_map(&mut rd, v.sector).unwrap();
        let bm = ntfsmap::volume_bitmap(&mut rd, &m).unwrap();
        let new = 1 + seed.wrapping_mul(0x2545_f491_4f6c_dd1d) % (v.clusters - 1);
        if let Ok(p) = shrink::plan(&m, &bm, new) {
            ok += 1;
            steps += p.steps.len();
        }
    }
    println!("plans: {ok} of 300, {steps} steps");
    assert!(ok >= 60 && steps >= 100, "plans: {ok} of 300, {steps} steps");
}
