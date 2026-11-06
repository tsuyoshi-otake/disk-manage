//! The offline NTFS shrink engine (src/shrinkrun.rs, #13 stage B-2c) under
//! power cuts: on random small volumes with a random target size, the run is
//! cut after a random number of disk writes (the cut write lands as a random
//! prefix of its sectors) or journal saves, a few times over, and resumed
//! from what the store holds. Whatever happens:
//! - MountableIsWhole: whenever the primary boot sector is unmasked, the
//!   volume the GPT entry describes walks and checks clean;
//! - the run finishes: the GPT entry has the new length and its old type,
//!   the journal is gone, the boot sectors are unmasked, the volume checks
//!   clean at the new size, and every file's bytes are what they were.

use partmove::engine::{Layout, Part};
use partmove::guid::{self, Guid};
use partmove::ntfsmap::{self, testvol::*, BAD_CLUS, BITMAP, MFT, MFT_MIRR};
use partmove::shrink;
use partmove::shrinkrun::{self, Dev, Job, State, Store};
use proptest::prelude::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const START: u64 = 1 << 16;

fn disk_guid() -> Guid {
    Guid::parse("0b0c0d0e-1111-2222-3333-444455556666").unwrap()
}

fn part_guid() -> Guid {
    Guid::parse("a1a2a3a4-b1b2-c1c2-d1d2-e1e2e3e4e5e6").unwrap()
}

/// The disk both the device and the test inspect: its bytes and its one GPT
/// entry.
struct Disk {
    img: Vec<u8>,
    part: Part,
}

/// The machine's power: it goes after `budget` more mutations, counted over
/// the disk and the journal alike.
#[derive(Default)]
struct Power {
    budget: Cell<Option<u64>>,
    dead: Cell<bool>,
}

impl Power {
    /// Spend one mutation; true when this one is the cut.
    fn spend(&self) -> Result<bool, String> {
        if self.dead.get() {
            return Err("power is off".into());
        }
        match self.budget.get() {
            Some(0) => {
                self.dead.set(true);
                Ok(true)
            }
            Some(n) => {
                self.budget.set(Some(n - 1));
                Ok(false)
            }
            None => Ok(false),
        }
    }
}

/// The disk as the engine sees it.
struct MemDev {
    disk: Rc<RefCell<Disk>>,
    sector: u64,
    power: Rc<Power>,
    seed: Cell<u64>,
}

impl MemDev {
    fn spend(&self) -> Result<bool, String> {
        self.power.spend()
    }
    fn dead(&self) -> bool {
        self.power.dead.get()
    }
}

impl Dev for MemDev {
    fn sector_size(&self) -> u64 {
        self.sector
    }
    fn layout(&self) -> Result<Layout, String> {
        if self.dead() {
            return Err("power is off".into());
        }
        let d = self.disk.borrow();
        Ok(Layout { disk_guid: disk_guid(), usable_start: 34 * 512, usable_end: d.img.len() as u64, parts: vec![d.part.clone()] })
    }
    fn set_part(&self, id: &Guid, length: u64, ptype: Guid) -> Result<(), String> {
        // one table update: all or nothing
        if self.spend()? {
            return Err("power cut".into());
        }
        let mut d = self.disk.borrow_mut();
        assert_eq!(*id, d.part.id);
        (d.part.length, d.part.ptype) = (length, ptype);
        Ok(())
    }
    fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<(), String> {
        if self.dead() {
            return Err("power is off".into());
        }
        assert!(off.is_multiple_of(self.sector) && (buf.len() as u64).is_multiple_of(self.sector), "a partial-sector read at {off}");
        let d = self.disk.borrow();
        buf.copy_from_slice(d.img.get(off as usize..off as usize + buf.len()).ok_or("read past the disk")?);
        Ok(())
    }
    fn write_at(&self, off: u64, buf: &[u8]) -> Result<(), String> {
        assert!(off.is_multiple_of(self.sector) && (buf.len() as u64).is_multiple_of(self.sector), "a partial-sector write at {off}");
        let cut = self.spend()?;
        let mut d = self.disk.borrow_mut();
        // a cut write lands as some prefix of its sectors
        let n = if cut {
            let mut s = self.seed.get();
            let k = rnd(&mut s, buf.len() as u64 / self.sector + 1) * self.sector;
            self.seed.set(s);
            k as usize
        } else {
            buf.len()
        };
        d.img[off as usize..off as usize + n].copy_from_slice(&buf[..n]);
        if cut { Err("power cut".into()) } else { Ok(()) }
    }
    fn flush(&self) -> Result<(), String> {
        if self.dead() { Err("power is off".into()) } else { Ok(()) }
    }
}

/// The journal's disk: a save either lands whole or not at all.
#[derive(Default)]
struct MemStore {
    plan: Option<String>,
    state: Option<String>,
    power: Option<Rc<Power>>,
}

impl MemStore {
    /// A save is one durable rename: it lands whole or not at all.
    fn spend(&self) -> Result<(), String> {
        match &self.power {
            Some(p) if p.spend()? => Err("power cut".into()),
            _ => Ok(()),
        }
    }
}

impl Store for MemStore {
    fn save_plan(&mut self, text: &str) -> Result<(), String> {
        self.plan = Some(text.to_string());
        Ok(())
    }
    fn save(&mut self, st: &State) -> Result<(), String> {
        self.spend()?;

        self.state = Some(st.to_text());
        Ok(())
    }
    fn remove(&mut self) -> Result<(), String> {
        self.spend()?;

        self.state = None;
        Ok(())
    }
}

/// The volume the GPT entry describes now, walked and checked: Err names
/// the first problem.
fn walk(d: &Disk, sector: u64) -> Result<(ntfsmap::Map, Vec<u8>), String> {
    let vol = &d.img[d.part.start as usize..(d.part.start + d.part.length) as usize];
    let mut rd = |off: u64, buf: &mut [u8]| -> Result<(), String> {
        buf.copy_from_slice(vol.get(off as usize..off as usize + buf.len()).ok_or("read past the partition")?);
        Ok(())
    };
    let m = ntfsmap::read_map(&mut rd, sector)?;
    if (m.geom.sectors + 1) * sector > d.part.length {
        return Err("the boot sector's volume does not fit the partition".into());
    }
    let bm = ntfsmap::volume_bitmap(&mut rd, &m)?;
    if let Some(p) = ntfsmap::check(&m, &bm).first() {
        return Err(p.clone());
    }
    Ok((m, bm))
}

/// Give every file cluster distinct bytes, so a lost or misplaced cluster shows.
fn fill(img: &mut [u8], m: &ntfsmap::Map) {
    let cs = m.geom.cluster;
    for s in m.segments.iter().filter(|s| s.base >= 24) {
        for r in &s.runs {
            if let Some(l) = r.lcn {
                for c in 0..r.len {
                    let at = ((l + c) * cs) as usize;
                    for (i, b) in img[at..at + cs as usize].iter_mut().enumerate() {
                        *b = (s.base as usize * 131 + (r.vcn + c) as usize * 7 + i) as u8 ^ s.ty as u8;
                    }
                }
            }
        }
    }
}

/// What a shrink keeps: every file's (and $LogFile's) bytes. The metadata it
/// rewrites — $MFT and its mirror, $Bitmap, $BadClus — is checked by `walk`.
fn kept(m: &ntfsmap::Map, vol: &[u8]) -> std::collections::BTreeMap<(u64, u32, Vec<u16>), Vec<u8>> {
    let mut c = contents(m, vol, m.geom.cluster);
    c.retain(|k, _| ![MFT, MFT_MIRR, BITMAP, BAD_CLUS].contains(&k.0));
    // $Boot keeps everything but what the run rewrites: the volume's size
    // and, when the move lifts them, the $MFT/$MFTMirr pointers
    for (k, v) in c.iter_mut() {
        if k.0 == 7 && v.len() >= 0x40 {
            v[0x28..0x40].fill(0);
        }
    }
    c
}

/// A planned shrink, begun: the disk, the store holding its first journal,
/// the job and plan, the files' bytes and the sector size.
struct Setup {
    disk: Rc<RefCell<Disk>>,
    store: MemStore,
    job: Job,
    plan: shrink::Plan,
    before: std::collections::BTreeMap<(u64, u32, Vec<u16>), Vec<u8>>,
    ss: u64,
}

/// None when no plan (or no v1 job) exists for this volume and size.
fn setup(seed: u64, new_seed: u64) -> Option<Setup> {
    let v = random_vol(seed);
    let (vol, _) = v.build();
    let ss = v.sector;
    let mut rd = |off: u64, buf: &mut [u8]| -> Result<(), String> {
        buf.copy_from_slice(&vol[off as usize..off as usize + buf.len()]);
        Ok(())
    };
    let m = ntfsmap::read_map(&mut rd, ss).unwrap();
    let mut vol = vol.clone();
    fill(&mut vol, &m);
    let mut rd = |off: u64, buf: &mut [u8]| -> Result<(), String> {
        buf.copy_from_slice(&vol[off as usize..off as usize + buf.len()]);
        Ok(())
    };
    let bm = ntfsmap::volume_bitmap(&mut rd, &m).unwrap();
    let new = 1 + new_seed % v.clusters;
    let plan = shrink::plan(&m, &bm, new).ok()?;
    let job = Job::new(&m, &plan).ok()?;
    let before = kept(&m, &vol);

    let mut img = vec![0u8; START as usize];
    img.extend_from_slice(&vol);
    img.extend(std::iter::repeat_n(0u8, 1 << 12));
    let part = Part { number: 1, start: START, length: vol.len() as u64, ptype: guid::BASIC_DATA, id: part_guid() };
    let disk = Rc::new(RefCell::new(Disk { img, part }));
    let mut store = MemStore::default();
    let l = Layout { disk_guid: disk_guid(), usable_start: 0, usable_end: 0, parts: vec![disk.borrow().part.clone()] };
    shrinkrun::begin(&mut store, &l, &part_guid(), &job).unwrap();
    Some(Setup { disk, store, job, plan, before, ss })
}

/// Plan, then run with up to `cuts` power cuts. None when no plan (or no v1
/// job) exists for this volume and size.
fn shrink_with_cuts(seed: u64, new_seed: u64, mut fault: u64, cuts: u32) -> Option<Result<u32, String>> {
    let Setup { disk, mut store, job, plan, before, ss } = setup(seed, new_seed)?;
    let mut n = 0u32;
    loop {
        // mostly early cuts, now and then one deep into the run
        let budget = (n < cuts).then(|| {
            let scale = 4u64 << rnd(&mut fault, 5);
            rnd(&mut fault, scale)
        });
        let power = Rc::new(Power { budget: Cell::new(budget), dead: Cell::new(false) });
        let dev = MemDev { disk: disk.clone(), sector: ss, power: power.clone(), seed: Cell::new(fault | 1) };
        store.power = Some(power.clone());
        let text = store.plan.clone().unwrap();
        let Some(state) = store.state.clone() else { break };
        let job = match Job::from_text(&text) {
            Ok(j) => j,
            Err(e) => return Some(Err(format!("plan file: {e}"))),
        };
        let st = match State::from_text(&state) {
            Ok(s) => s,
            Err(e) => return Some(Err(format!("journal: {e}"))),
        };
        // a journal still in Hide is walked again first; nothing touches the
        // volume between runs here, so the plan must come back unchanged
        let resumed = if st.phase == shrinkrun::Phase::Hide {
            shrinkrun::rehide(&dev, &mut store, st, &text).and_then(|r| if r.1 == text { Ok(r) } else { Err("rehide changed an untouched volume's plan".into()) })
        } else {
            Ok((job, text, st))
        };
        match resumed.and_then(|(job, text, st)| shrinkrun::run(&dev, &mut store, &job, &text, st, None, &mut |_, _| {})) {
            Ok(()) => break,
            Err(_) if power.dead.get() => {
                n += 1;
                // MountableIsWhole, right after the cut
                let d = disk.borrow();
                let p0 = START as usize;
                if &d.img[p0 + 3..p0 + 11] == b"NTFS    "
                    && let Err(e) = walk(&d, ss)
                {
                    return Some(Err(format!("after cut {n}: an unmasked volume does not check clean: {e}")));
                }
            }
            Err(e) => return Some(Err(format!("after {n} cuts: {e}"))),
        }
    }
    if store.state.is_some() {
        return Some(Err("the journal is still there".into()));
    }
    let d = disk.borrow();
    if d.part.length != job.new_length() || d.part.ptype != guid::BASIC_DATA {
        return Some(Err(format!("the GPT entry is {} bytes of {}", d.part.length, d.part.ptype)));
    }
    let (m2, _) = match walk(&d, ss) {
        Ok(x) => x,
        Err(e) => return Some(Err(format!("the shrunk volume: {e}"))),
    };
    if m2.geom.clusters != plan.tail {
        return Some(Err(format!("{} clusters, the plan made {}", m2.geom.clusters, plan.tail)));
    }
    let vol2 = &d.img[START as usize..(START + d.part.length) as usize];
    let backup = &vol2[vol2.len() - ss as usize..];
    if backup[..ss as usize] != vol2[..ss as usize] {
        return Some(Err("the backup boot sector is not the primary's copy".into()));
    }
    // the stream ends on 8 bytes and every bit past the last cluster is set,
    // as Windows' format leaves it
    let all = contents(&m2, vol2, m2.geom.cluster);
    // $MFTMirr still holds the first records as $MFT has them
    let mirr_len = ntfsmap::attr_segments(&m2, MFT_MIRR, ntfsmap::AT_DATA, &[])[0].sizes.1 as usize;
    let (mft, mirr) = (&all[&(MFT, ntfsmap::AT_DATA, Vec::new())], &all[&(MFT_MIRR, ntfsmap::AT_DATA, Vec::new())]);
    if mft[..mirr_len] != mirr[..mirr_len] {
        return Some(Err("$MFTMirr differs from $MFT".into()));
    }
    let size = ntfsmap::attr_segments(&m2, BITMAP, ntfsmap::AT_DATA, &[])[0].sizes.1;
    let bm = &all[&(BITMAP, ntfsmap::AT_DATA, Vec::new())][..size as usize];
    if bm.len() as u64 != plan.tail.div_ceil(64) * 8 || (plan.tail..bm.len() as u64 * 8).any(|c| !ntfsmap::bit(bm, c)) {
        return Some(Err(format!("$Bitmap is {} bytes and its tail past cluster {} is not all set", bm.len(), plan.tail)));
    }
    let after = kept(&m2, vol2);
    if after != before {
        let bad: Vec<_> = before
            .iter()
            .filter(|(k, v)| after.get(*k) != Some(v))
            .map(|(k, v)| {
                let w = after.get(k);
                let at = w.and_then(|w| w.iter().zip(v).position(|(a, b)| a != b));
                format!("rec {} ty {:#x}: {} vs {:?} bytes, first diff at {:?}", k.0, k.1, v.len(), w.map(|w| w.len()), at)
            })
            .chain(after.keys().filter(|k| !before.contains_key(*k)).map(|k| format!("new rec {} ty {:#x}", k.0, k.1)))
            .collect();
        return Some(Err(format!("a file's bytes changed: {}", bad.join("; "))));
    }
    Some(Ok(n))
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 200, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn a_shrink_survives_power_cuts(seed in any::<u64>(), new_seed in any::<u64>(), fault in any::<u64>()) {
        if let Some(r) = shrink_with_cuts(seed, new_seed, fault, 8) {
            prop_assert!(r.is_ok(), "{}", r.unwrap_err());
        }
    }
}

// a property that never reaches a run, or never cuts one, proves nothing
#[test]
fn the_runs_are_reached_and_cut() {
    let (mut ran, mut cut) = (0, 0);
    for i in 0..300u64 {
        let s = i.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        if let Some(r) = shrink_with_cuts(s, s.rotate_left(17), s.rotate_left(31), 8) {
            let n = r.unwrap_or_else(|e| panic!("seed {s}: {e}"));
            ran += 1;
            cut += n;
        }
    }
    println!("runs: {ran} of 300, {cut} cuts");
    assert!(ran >= 60 && cut >= 300, "runs: {ran} of 300, {cut} cuts");
}

/// A cut while hiding, then Windows mounts the still-visible volume and
/// changes it: the resumed run must not replay the stale plan. Here the
/// change marks a free cluster below the new end in $Bitmap (where a step
/// may be headed): the walk no longer checks clean, so the hide is undone —
/// original type, NTFS boot sectors, journal gone, every other byte as it was.
#[test]
fn a_volume_changed_while_hidden_is_restored_not_shrunk() {
    let mut tried = 0;
    for i in 0..300u64 {
        let s = i.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let Some(Setup { disk, mut store, job, plan, ss, .. }) = setup(s, s.rotate_left(17)) else { continue };
        if plan.steps.is_empty() {
            continue;
        }
        // cut at the type, the primary's mask or the backup's mask
        let power = Rc::new(Power { budget: Cell::new(Some(i % 3)), dead: Cell::new(false) });
        let dev = MemDev { disk: disk.clone(), sector: ss, power: power.clone(), seed: Cell::new(s | 1) };
        store.power = Some(power.clone());
        let text = store.plan.clone().unwrap();
        let st = State::from_text(store.state.as_ref().unwrap()).unwrap();
        assert!(shrinkrun::run(&dev, &mut store, &job, &text, st, None, &mut |_, _| {}).is_err() && power.dead.get());
        // Windows' change, through an unmasked view of the volume
        {
            let mut d = disk.borrow_mut();
            let vol: Vec<u8> = d.img[START as usize..(START + d.part.length) as usize].to_vec();
            let mut rd = |off: u64, buf: &mut [u8]| -> Result<(), String> {
                buf.copy_from_slice(&vol[off as usize..off as usize + buf.len()]);
                if off == 0 {
                    buf[3..11].copy_from_slice(b"NTFS    ");
                }
                Ok(())
            };
            let m = ntfsmap::read_map(&mut rd, ss).unwrap();
            let bm = ntfsmap::volume_bitmap(&mut rd, &m).unwrap();
            let free = (0..plan.tail).find(|&c| !ntfsmap::bit(&bm, c)).unwrap();
            let run = &ntfsmap::attr_segments(&m, BITMAP, ntfsmap::AT_DATA, &[])[0].runs[0];
            let at = (START + run.lcn.unwrap() * m.geom.cluster + free / 8) as usize;
            d.img[at] |= 1 << (free % 8);
        }
        let changed = disk.borrow().img.clone();
        let power = Rc::new(Power::default());
        let dev = MemDev { disk: disk.clone(), sector: ss, power: power.clone(), seed: Cell::new(1) };
        store.power = Some(power);
        let st = State::from_text(store.state.as_ref().unwrap()).unwrap();
        assert_eq!(st.phase, shrinkrun::Phase::Hide, "seed {s}");
        let e = shrinkrun::rehide(&dev, &mut store, st, &text).map(|_| ()).unwrap_err();
        assert!(e.contains("restored"), "seed {s}: {e}");
        let d = disk.borrow();
        assert!(store.state.is_none(), "seed {s}: the journal is still there");
        assert_eq!((d.part.length, d.part.ptype), (changed.len() as u64 - START - (1 << 12), guid::BASIC_DATA), "seed {s}");
        let diff: Vec<usize> = (0..changed.len()).filter(|&k| changed[k] != d.img[k]).collect();
        let boots = [START as usize, (START + d.part.length - ss) as usize];
        assert!(diff.iter().all(|&k| boots.iter().any(|&b| (b + 3..b + 11).contains(&k))), "seed {s}: bytes other than the masks changed: {diff:?}");
        assert_eq!(&d.img[START as usize + 3..START as usize + 11], b"NTFS    ", "seed {s}");
        tried += 1;
    }
    assert!(tried >= 30, "only {tried} volumes reached the case");
}

/// rehide saves a new plan, then the state naming it: a cut between the two
/// leaves the file new and the sha old. The rerun must save the state again
/// rather than trust the file, or run refuses the plan forever.
#[test]
fn a_cut_between_plan_and_state_saves_is_redone() {
    let mut tried = 0;
    for i in 0..60u64 {
        let s = i.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let Some(Setup { disk, mut store, job, plan, ss, .. }) = setup(s, s.rotate_left(17)) else { continue };
        if plan.steps.is_empty() {
            continue;
        }
        let power = Rc::new(Power { budget: Cell::new(Some(1)), dead: Cell::new(false) });
        let dev = MemDev { disk: disk.clone(), sector: ss, power: power.clone(), seed: Cell::new(s | 1) };
        store.power = Some(power.clone());
        let text = store.plan.clone().unwrap();
        let st = State::from_text(store.state.as_ref().unwrap()).unwrap();
        assert!(shrinkrun::run(&dev, &mut store, &job, &text, st, None, &mut |_, _| {}).is_err() && power.dead.get());
        let power = Rc::new(Power::default());
        let dev = MemDev { disk: disk.clone(), sector: ss, power: power.clone(), seed: Cell::new(1) };
        store.power = Some(power);
        let mut st = State::from_text(store.state.as_ref().unwrap()).unwrap();
        assert_eq!(st.phase, shrinkrun::Phase::Hide, "seed {s}");
        st.plan_sha = "0".repeat(64);
        store.save(&st).unwrap();
        let (job2, text2, st2) = shrinkrun::rehide(&dev, &mut store, st, &text).unwrap();
        assert_eq!(st2.plan_sha, shrinkrun::plan_sha(&text2), "seed {s}");
        assert_eq!(State::from_text(store.state.as_ref().unwrap()).unwrap().plan_sha, st2.plan_sha, "seed {s}: the state was not saved");
        shrinkrun::run(&dev, &mut store, &job2, &text2, st2, None, &mut |_, _| {}).unwrap_or_else(|e| panic!("seed {s}: {e}"));
        assert!(store.state.is_none(), "seed {s}");
        tried += 1;
    }
    assert!(tried >= 10, "only {tried} volumes reached the case");
}

