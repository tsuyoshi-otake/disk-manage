//! Property tests for `partmove schedule`'s pure half (#85): over random
//! candidate sets — other schedules' files, foreign sources, broken links,
//! missing members, unrelated files — retention must never touch a member of a
//! retained chain or a file it was not given, the newest chain must survive
//! whole, and an incremental's base is always the tip of a structurally
//! complete chain.

use partmove::guid::Guid;
use partmove::image::{self, Head, Head2, Image};
use partmove::schedule::{self, Cand, Every, Link};
use proptest::prelude::*;

fn guid(b: u8) -> Guid {
    Guid([b; 16])
}

fn head(disk: u8, incr: bool) -> Head {
    Head {
        version: image::VERSION,
        compressed: false,
        incremental: incr,
        sector_size: 512,
        bps: 512,
        cluster: 4096,
        total_sectors: 100,
        disk_guid: guid(disk),
        part_guid: guid(9),
        ptype: guid(3),
        attrs: 0,
        part_length: 51200,
        data_bytes: 0,
    }
}

/// A fabricated image. `base` = `Some((base_file_name, base_id_byte,
/// base_trailer_byte))` makes it an incremental recording that name/id/sha.
fn img(disk: u8, id: u8, created: u64, base: Option<(String, u8, u8)>, trailer: u8) -> Image {
    Image {
        head: head(disk, base.is_some()),
        h2: Some(Head2 {
            id: guid(id),
            base_id: base.as_ref().map(|b| guid(b.1)).unwrap_or(Guid([0; 16])),
            base_sha: base.as_ref().map(|b| [b.2; 32]).unwrap_or([0; 32]),
            block_size: 4096,
            num_blocks: 4,
            name: base.map(|b| b.0.into_bytes()).unwrap_or_default(),
            created,
        }),
        map: None,
        exts: Vec::new(),
        trailer: [trailer; 32],
    }
}

#[derive(Debug)]
struct F {
    name: String,
    img: Image,
}

/// A strict stamp `YYYYMMDD-HHMMSS` from an id (the fields are shape-checked,
/// never parsed).
fn stamp(id: u8) -> String {
    format!("2026{:04}-{:06}", id, id)
}

/// Random mix: well-formed `n1-` chains (strict `<name>-YYYYMMDD-HHMMSS-kind`
/// names), prefix twins (`n1-x`/`n1-nightly`) that must never be owned,
/// foreign-prefix and foreign-source files, a broken link, a missing base,
/// own-pattern .tmp debris, and names no schedule owns.
fn files() -> impl Strategy<Value = Vec<F>> {
    (
        // (number of incrementals 0-3, full's trailer byte, full's created)
        prop::collection::vec((0usize..4, any::<u8>(), 1u64..10_000), 0..4),
        // noise: (own prefix?, own source?, incremental?, trailer byte, created)
        prop::collection::vec(
            (prop::bool::ANY, prop::bool::ANY, prop::bool::ANY, any::<u8>(), 0u64..10_000),
            0..8,
        ),
    )
        .prop_map(|(chains, noise)| {
            let mut out = Vec::new();
            let mut id = 1u8;
            let mut first_full = String::new();
            for (n_incr, tr0, c0) in chains {
                id += 1;
                let fname = format!("n1-{}-full.pmimg", stamp(id));
                if first_full.is_empty() {
                    first_full = fname.clone();
                }
                out.push(F { name: fname.clone(), img: img(7, id, c0, None, tr0) });
                let mut prev = (fname, id, tr0);
                for k in 0..n_incr {
                    id += 1;
                    let nm = format!("n1-{}-incr.pmimg", stamp(id));
                    let tr = id; // this member's trailer byte = its id byte
                    out.push(F {
                        name: nm.clone(),
                        img: img(7, id, c0 + 1 + k as u64, Some((prev.0.clone(), prev.1, prev.2)), tr),
                    });
                    prev = (nm, id, tr);
                }
            }
            for (own, src_ok, incr, x, cr) in noise {
                id += 1;
                let kind = if incr { "incr" } else { "full" };
                let name = format!("{}-{}-{kind}.pmimg", if own { "n1" } else { "zz" }, stamp(id));
                let base = if incr { Some(("n1-nosuch.pmimg".to_string(), x, x)) } else { None };
                out.push(F { name, img: img(if src_ok { 7 } else { 8 }, id, cr, base, x) });
            }
            // an incremental naming a real file that is NOT its real base
            id += 1;
            out.push(F {
                name: format!("n1-{}-incr.pmimg", stamp(id)),
                img: img(7, id, 20_000, Some((first_full, 250, 251)), 1),
            });
            // prefix twins: another schedule's files in the same directory —
            // the source is even the same; only the name differs
            id += 1;
            out.push(F { name: format!("n1-x-{}-full.pmimg", stamp(id)), img: img(7, id, 30_000, None, 7) });
            id += 1;
            out.push(F {
                name: format!("n1-nightly-{}-incr.pmimg", stamp(id)),
                img: img(7, id, 30_001, Some((format!("n1-nightly-{}-full.pmimg", stamp(id - 1)), 7, 7)), 7),
            });
            // own-pattern .tmp debris and names nothing owns
            id += 1;
            out.push(F { name: format!("n1-{}-full.pmimg.tmp", stamp(id)), img: img(7, id, 3, None, 97) });
            out.push(F { name: "readme.txt".into(), img: img(9, 99, 1, None, 99) });
            out.push(F { name: "n1.pmimg".into(), img: img(7, 98, 2, None, 98) });
            out
        })
}

/// The caller's (main.rs) pre-filter: this schedule's prefix AND this source.
fn owned_cands<'a>(fs: &'a [F]) -> Vec<Cand<'a>> {
    fs.iter()
        .enumerate()
        .filter(|(_, f)| {
            schedule::owns_file("n1", &f.name)
                && f.img.head.disk_guid == guid(7)
                && f.img.head.part_guid == guid(9)
        })
        .map(|(i, f)| Cand { name: &f.name, idx: i, img: &f.img })
        .collect()
}

proptest! {
    /// Retention may only delete members of non-retained owned chains: nothing
    /// in a kept chain, nothing twice, and — by construction of the candidate
    /// set — never a foreign file (they are not even candidates).
    #[test]
    fn retention_never_touches_kept_chains(fs in files(), keep in 1usize..5) {
        let cands = owned_cands(&fs);
        let chs = schedule::chains(&cands);
        let del = schedule::retain(&cands, &chs, keep);

        let delset: std::collections::HashSet<usize> = del.iter().copied().collect();
        prop_assert_eq!(delset.len(), del.len(), "a candidate deleted twice");

        // rank chains by newest member, exactly like retain() does
        let mut order: Vec<usize> = (0..chs.len()).collect();
        order.sort_by_key(|&ci| {
            chs[ci].members.iter().map(|&m| cands[m].img.h2.as_ref().map(|h| h.created).unwrap_or(0)).max().unwrap_or(0)
        });
        order.reverse();
        for &ci in order.iter().take(keep.min(order.len())) {
            for &m in &chs[ci].members {
                prop_assert!(!delset.contains(&m), "member of a retained chain deleted");
            }
        }
        // every deletion is an owned candidate index
        for &d in &del {
            prop_assert!(d < cands.len());
        }
    }

    /// The chain chosen as current always keeps every member through retention
    /// (it is the newest, so it ranks inside keep >= 1).
    #[test]
    fn newest_chain_always_survives(fs in files(), keep in 1usize..5) {
        let cands = owned_cands(&fs);
        let chs = schedule::chains(&cands);
        let Some(cur) = schedule::current(&cands, &chs) else { return Ok(()) };
        let del = schedule::retain(&cands, &chs, keep);
        for &m in &chs[cur].members {
            prop_assert!(!del.contains(&m), "current chain lost a member");
        }
    }

    /// When the decision is an incremental, its base is the last member of a
    /// whole chain: Root at members[0] and every interior link a verified
    /// Parent.
    #[test]
    fn incremental_base_is_whole_chain_tip(fs in files()) {
        let cands = owned_cands(&fs);
        let chs = schedule::chains(&cands);
        let cur = schedule::current(&cands, &chs);
        if schedule::next_kind(&chs, cur, 7, true) != schedule::Next::Incr {
            return Ok(());
        }
        let ci = cur.expect("incr needs a current chain");
        prop_assert!(chs[ci].whole);
        let tip = schedule::base_of(&chs, ci);
        prop_assert_eq!(tip, *chs[ci].members.last().unwrap());
        let ls = schedule::links(&cands);
        prop_assert!(matches!(ls[chs[ci].members[0]], Link::Root));
        for w in chs[ci].members.windows(2) {
            prop_assert!(matches!(ls[w[1]], Link::Parent(j) if j == w[0]),
                "interior member does not link its predecessor");
        }
    }

    /// links() agrees with the recorded names: Parent means the file the child
    /// named, and link_ok verified it.
    #[test]
    fn links_match_recorded_names(fs in files()) {
        let cands = owned_cands(&fs);
        let ls = schedule::links(&cands);
        prop_assert_eq!(ls.len(), cands.len());
        for (i, c) in cands.iter().enumerate() {
            match ls[i] {
                Link::Root => prop_assert!(!c.img.is_incremental()),
                Link::Parent(j) => {
                    let base = std::str::from_utf8(&c.img.h2.as_ref().unwrap().name).unwrap();
                    prop_assert!(cands[j].name.eq_ignore_ascii_case(base));
                    prop_assert!(image::link_ok(c.img, cands[j].img));
                }
                Link::Missing | Link::BadName | Link::Bad(_) => {
                    prop_assert!(c.img.is_incremental());
                }
            }
        }
    }

    /// A schedule's strict pattern never owns a prefix twin's files: `n1` must
    /// not see `n1-x`/`n1-nightly`/`n11` images or their .tmp debris — while
    /// the twin owns them itself.
    #[test]
    fn prefix_twins_never_owned(
        d in 0u32..100_000_000,
        t in 0u32..1_000_000,
        full in prop::bool::ANY,
        tmp in prop::bool::ANY,
        twin in prop::sample::select(vec!["n1-x", "n1-nightly", "n11"]),
    ) {
        let f = format!("{twin}-{d:08}-{t:06}-{}.pmimg{}", if full { "full" } else { "incr" }, if tmp { ".tmp" } else { "" });
        prop_assert!(!schedule::owns_file("n1", &f) && !schedule::owns_tmp("n1", &f), "{f}");
        prop_assert!(if tmp { schedule::owns_tmp(twin, &f) } else { schedule::owns_file(twin, &f) }, "{f}");
    }

    /// `Every::text` round-trips through `parse_every` and next_run only lands
    /// on a masked weekday, strictly after `now`.
    #[test]
    fn every_round_trip_and_bounds(days in prop::collection::vec(0u8..7, 1..7)) {
        let mask: u8 = days.iter().fold(0, |m, d| m | (1 << d));
        let e = Every::Weekly(mask);
        let parsed = schedule::parse_every(&e.text()).unwrap();
        prop_assert_eq!(parsed, e.clone());
        let now = schedule::DTime { y: 2026, mo: 5, d: 1, h: 12, mi: 0, s: 0, wd: 5 };
        let n = schedule::next_run(&e, (3, 30), &now);
        prop_assert!(n.wd < 7 && mask & (1 << n.wd) != 0);
        prop_assert!(
            schedule::days_from_civil(n.y, n.mo, n.d) > schedule::days_from_civil(now.y, now.mo, now.d)
                || (n.h as i64 * 60 + n.mi as i64) > 12 * 60
        );
    }
}
