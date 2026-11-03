// Chain-restore properties for the version-2 incremental image format (#85):
// an arbitrary series of block-level states, turned into a full image plus
// incremental images the way cmd_backup diffs them, must resolve to writes
// that reconstruct exactly the last state — nothing written for blocks the
// tip marks free, and every used block supplied by the newest member storing
// it.
use partmove::guid::Guid;
use partmove::image::{self, BlockHasher, BlockMap, ExtentEnt, Head, Image};
use proptest::prelude::*;

const BS: u64 = 4096;

fn head(incr: bool, plen: u64) -> Head {
    Head {
        version: image::VERSION,
        compressed: false,
        incremental: incr,
        sector_size: 512,
        bps: 512,
        cluster: 4096,
        total_sectors: plen / 512,
        disk_guid: Guid([1; 16]),
        part_guid: Guid([2; 16]),
        ptype: Guid([3; 16]),
        attrs: 0,
        part_length: plen,
        data_bytes: 0,
    }
}

/// The domain a state's blocks hash to: used blocks hold their byte, free
/// blocks hold nothing — exactly what BlockHasher makes of a backup's pieces.
fn map_of(state: &[Option<u8>], plen: u64) -> BlockMap {
    let mut h = BlockHasher::new(BS, plen);
    for (i, f) in state.iter().enumerate() {
        if let Some(fill) = f {
            let off = i as u64 * BS;
            let len = BS.min(plen - off);
            h.feed(off, &vec![*fill; len as usize]);
        }
    }
    h.finish()
}

/// The image a backup of `state` writes: a full stores every used block, an
/// incremental only the blocks `changed_from` its base.
fn member(state: &[Option<u8>], plen: u64, base: Option<&BlockMap>) -> (Image, BlockMap) {
    let map = map_of(state, plen);
    let store: Vec<u64> = match base {
        None => (0..state.len() as u64).filter(|i| map.used[*i as usize]).collect(),
        Some(b) => map.changed_from(b),
    };
    let exts = store
        .iter()
        .map(|&i| {
            let off = i * BS;
            let len = BS.min(plen - off);
            ExtentEnt { off, len, stored: len }
        })
        .collect();
    (
        Image { head: head(base.is_some(), plen), h2: None, map: Some(map.clone()), exts, trailer: [0; 32] },
        map,
    )
}

/// A state's bytes at `off..off+len`: the fill of each covered block.
fn state_bytes(state: &[Option<u8>], off: u64, len: u64) -> Vec<u8> {
    (0..len)
        .map(|d| state[((off + d) / BS) as usize].unwrap_or(0))
        .collect()
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 512, ..ProptestConfig::default() })]

    #[test]
    fn chain_restores_the_tip_state(
        // successive states of the same partition: each block is free or a byte
        states in prop::collection::vec(
            prop::collection::vec(prop::option::of(any::<u8>()), 1..=8usize),
            1..=5usize,
        ),
    ) {
        let nb = states[0].len().max(1);
        let plen = BS * nb as u64;
        let states: Vec<Vec<Option<u8>>> = states
            .iter()
            .map(|s| {
                let mut s = s.clone();
                s.resize(nb, None);
                s.truncate(nb);
                s
            })
            .collect();

        // build the chain exactly as backups would: state 0 a full, each later
        // state an incremental against the previous image's map
        let mut imgs = Vec::new();
        let mut maps = Vec::new();
        for (k, st) in states.iter().enumerate() {
            let (img, map) = member(st, plen, maps.last());
            prop_assert_eq!(img.is_incremental(), k > 0);
            imgs.push(img);
            maps.push(map);
        }
        let chain: Vec<&Image> = imgs.iter().collect();
        let mrefs: Vec<&BlockMap> = maps.iter().collect();
        let ws = image::resolve(&chain, &mrefs, BS, plen).unwrap();

        // apply the writes to a zeroed target, reading each extent's stored
        // bytes from its own state's contents
        let mut target = vec![0u8; plen as usize];
        let mut wrote = vec![false; nb];
        let mut end = 0u64;
        for w in &ws {
            prop_assert!(w.off >= end, "writes must be sorted and non-overlapping");
            end = w.off + w.len;
            let e = &imgs[w.img].exts[w.ext];
            prop_assert!(w.slice + w.len <= e.len);
            let b = state_bytes(&states[w.img], e.off + w.slice, w.len);
            target[w.off as usize..(w.off + w.len) as usize].copy_from_slice(&b);
            let i = (w.off / BS) as usize;
            wrote[i] = true;
        }

        // the result is the tip's own contents; blocks the tip frees were never
        // written, so they stay zero
        let tip = &states[states.len() - 1];
        let want = state_bytes(tip, 0, plen);
        prop_assert_eq!(target, want);
        for (i, w) in wrote.iter().enumerate() {
            prop_assert_eq!(*w, maps[states.len() - 1].used[i], "block {} coverage", i);
        }
    }

    #[test]
    fn incremental_stores_only_changed_used_blocks(
        base_state in prop::collection::vec(prop::option::of(any::<u8>()), 1..=8usize),
        cur_state in prop::collection::vec(prop::option::of(any::<u8>()), 1..=8usize),
    ) {
        let nb = base_state.len().max(cur_state.len()).max(1);
        let plen = BS * nb as u64;
        let norm = |s: &Vec<Option<u8>>| {
            let mut s = s.clone();
            s.resize(nb, None);
            s.truncate(nb);
            s
        };
        let (base_img, base_map) = member(&norm(&base_state), plen, None);
        let (inc_img, inc_map) = member(&norm(&cur_state), plen, Some(&base_map));
        prop_assert!(!base_img.is_incremental() && inc_img.is_incremental());
        // every stored extent is a whole block whose contents or usage changed
        let cur = norm(&cur_state);
        let base = norm(&base_state);
        for e in &inc_img.exts {
            prop_assert_eq!(e.off % BS, 0);
            prop_assert_eq!(e.len, BS.min(plen - e.off));
            let i = (e.off / BS) as usize;
            prop_assert!(inc_map.used[i]);
            prop_assert!(cur[i] != base[i] || !base_map.used[i] && cur[i].is_some());
        }
        // freed blocks are carried by the map, not by stored bytes
        for i in 0..nb {
            if base_map.used[i] && !inc_map.used[i] {
                prop_assert!(inc_img.exts.iter().all(|e| e.off != i as u64 * BS));
            }
        }
    }
}
