//! Properties of the offline NTFS shrink planner (src/shrink.rs, #13 stage
//! B): on random small volumes — fragmented files, sparse runs, attributes
//! split over extension records, a split MFT — with a random target size,
//! either the plan refuses for a reason that is true, or applying it keeps
//! every file's bytes, leaves every run below the reserved cluster, and
//! passes ntfsmap::check.

use partmove::ntfsmap::{self, testvol::*, Map, Run, AT_DATA, BAD_CLUS, MFT_MIRR};
use partmove::shrink;
use proptest::prelude::*;

fn cfg() -> ProptestConfig {
    ProptestConfig { cases: 300, failure_persistence: None, ..ProptestConfig::default() }
}

fn build(seed: u64) -> TVol {
    random_vol(seed)
}

use ntfsmap::bit;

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
                // a boot-sector pointer's target keeps its contiguous
                // head: the mirror's whole stream, record 0 of $MFT
                if let Some(mv) = &p.mirr_move {
                    prop_assert_eq!(mv.dst.len(), 1, "$MFTMirr's new home is not one run");
                }
                if let Some(mv) = &p.mft_move {
                    let head = m.geom.rec_size.div_ceil(m.geom.cluster);
                    prop_assert!(mv.dst[0].1 >= head, "record 0 is split across ranges");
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
