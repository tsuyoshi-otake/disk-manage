//! Stateful property test of the move engine against an in-memory disk with crash injection.
//!
//! The disk crashes after a random number of operations. A crashing multi-sector write lands as
//! a random subset of its sectors (any order, torn); GPT and journal updates land atomically
//! but may or may not have happened. Random sequences of crash / resume / bogus-resume /
//! re-plan are checked against the same invariants as spec/PartMove.tla after every step, and
//! every sequence must still finish correctly when finally run without crashing.

use partmove::engine::{self, Dev, Journal, JournalStore, Layout, Part, Phase};
use partmove::guid::{self, Guid};
use proptest::prelude::*;
use proptest_state_machine::{prop_state_machine, ReferenceStateMachine, StateMachineTest};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const CRASH: &str = "injected crash";

#[derive(Clone, Debug)]
struct Geo {
    ss: u64,
    len: u64,  // partition length, sectors
    dist: u64, // move distance, sectors
    right: bool,
    max_chunk: u64, // sectors
    ntfs: bool,
    ptype: Guid,
    seed: u64,
}

impl Geo {
    const LEAD: u64 = 2; // sectors of the neighbour partition before
    const TAIL: u64 = 2; // and after
    fn old(&self) -> u64 {
        (Self::LEAD + if self.right { 0 } else { self.dist }) * self.ss
    }
    fn new(&self) -> u64 {
        (Self::LEAD + if self.right { self.dist } else { 0 }) * self.ss
    }
    fn bytes(&self) -> u64 {
        self.len * self.ss
    }
    /// [lo, hi): the only bytes the move may ever touch
    fn region(&self) -> (u64, u64) {
        (Self::LEAD * self.ss, (Self::LEAD + self.dist + self.len) * self.ss)
    }
    fn disk_size(&self) -> u64 {
        (Self::LEAD + self.dist + self.len + Self::TAIL) * self.ss
    }
}

fn xorshift(s: &Cell<u64>) -> u64 {
    let mut x = s.get() | 1;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    s.set(x);
    x
}

fn id(n: u8) -> Guid {
    let mut b = [0x11u8; 16];
    b[0] = n;
    Guid(b)
}

/// Shared crash budget: Some(n) = crash on the (n+1)th operation from now.
#[derive(Clone)]
struct Fault {
    budget: Rc<Cell<Option<u64>>>,
    rng: Rc<Cell<u64>>,
}

impl Fault {
    /// true = this operation crashes
    fn tick(&self) -> bool {
        match self.budget.get() {
            Some(0) => true,
            Some(n) => {
                self.budget.set(Some(n - 1));
                false
            }
            None => false,
        }
    }
    fn coin(&self) -> bool {
        xorshift(&self.rng) & 1 == 1
    }
}

struct MemDev {
    geo: Geo,
    data: RefCell<Vec<u8>>,
    layout: RefCell<Layout>,
    fault: Fault,
}

impl Dev for MemDev {
    type Buf = Vec<u8>;

    fn buffer(&self, len: usize) -> Vec<u8> {
        vec![0; len]
    }

    fn sector_size(&self) -> u64 {
        self.geo.ss
    }

    fn layout(&self) -> Result<Layout, String> {
        if self.fault.tick() {
            return Err(CRASH.into());
        }
        Ok(self.layout.borrow().clone())
    }

    fn set_part(&self, id: &Guid, start: u64, ptype: Guid) -> Result<(), String> {
        let crash = self.fault.tick();
        if !crash || self.fault.coin() {
            let mut l = self.layout.borrow_mut();
            let p = l.parts.iter_mut().find(|p| p.id == *id).ok_or("no such partition")?;
            p.start = start;
            p.ptype = ptype;
        }
        if crash { Err(CRASH.into()) } else { Ok(()) }
    }

    fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<(), String> {
        let ss = self.geo.ss;
        assert!(off % ss == 0 && buf.len() as u64 % ss == 0 && !buf.is_empty(), "unaligned read {off}+{}", buf.len());
        if self.fault.tick() {
            return Err(CRASH.into());
        }
        let d = self.data.borrow();
        buf.copy_from_slice(&d[off as usize..off as usize + buf.len()]);
        Ok(())
    }

    fn write_at(&self, off: u64, buf: &[u8]) -> Result<(), String> {
        let ss = self.geo.ss;
        assert!(off % ss == 0 && buf.len() as u64 % ss == 0 && !buf.is_empty(), "unaligned write {off}+{}", buf.len());
        let (lo, hi) = self.geo.region();
        assert!(off >= lo && off + buf.len() as u64 <= hi, "write {off}+{} outside move region {lo}..{hi}", buf.len());
        let crash = self.fault.tick();
        let mut d = self.data.borrow_mut();
        for (i, sector) in buf.chunks(ss as usize).enumerate() {
            // torn write: on a crash each sector independently made it or not
            if !crash || self.fault.coin() {
                let at = off as usize + i * ss as usize;
                d[at..at + ss as usize].copy_from_slice(sector);
            }
        }
        if crash { Err(CRASH.into()) } else { Ok(()) }
    }

    fn lock_volume(&self, _start: u64, _len: u64) -> Result<(), String> {
        Ok(())
    }
}

struct MemStore {
    text: Rc<RefCell<Option<String>>>,
    fault: Fault,
}

impl JournalStore for MemStore {
    // write-temp + rename: atomic, but a crash may hit before or after it
    fn save(&mut self, j: &Journal) -> Result<(), String> {
        let crash = self.fault.tick();
        if !crash || self.fault.coin() {
            *self.text.borrow_mut() = Some(j.to_text());
        }
        if crash { Err(CRASH.into()) } else { Ok(()) }
    }

    fn remove(&mut self) -> Result<(), String> {
        let crash = self.fault.tick();
        if !crash || self.fault.coin() {
            *self.text.borrow_mut() = None;
        }
        if crash { Err(CRASH.into()) } else { Ok(()) }
    }
}

struct World {
    dev: MemDev,
    journal: Rc<RefCell<Option<String>>>,
    orig_disk: Vec<u8>,
    orig_parts: Vec<Part>,
    /// expected partition bytes after the move (NTFS hidden-sector fields updated)
    expect_new: Vec<u8>,
}

fn boot_sectors(g: &Geo) -> [usize; 2] {
    [0, ((g.len - 1) * g.ss) as usize]
}

impl World {
    fn new(g: &Geo) -> World {
        let rng = Cell::new(g.seed);
        let mut disk: Vec<u8> = (0..g.disk_size()).map(|_| xorshift(&rng) as u8).collect();
        let (old, n) = (g.old() as usize, g.bytes() as usize);
        if g.ntfs {
            for b in boot_sectors(g) {
                let s = &mut disk[old + b..];
                s[3..11].copy_from_slice(b"NTFS    ");
                s[0x1C..0x20].copy_from_slice(&((g.old() / g.ss) as u32).to_le_bytes());
            }
        }
        let mut expect_new = disk[old..old + n].to_vec();
        if g.ntfs {
            for b in boot_sectors(g) {
                expect_new[b + 0x1C..b + 0x20].copy_from_slice(&((g.new() / g.ss) as u32).to_le_bytes());
            }
        }
        let ss = g.ss;
        let parts = vec![
            Part { number: 1, start: 0, length: Geo::LEAD * ss, ptype: guid::BASIC_DATA, id: id(1) },
            Part { number: 2, start: g.old(), length: g.bytes(), ptype: g.ptype, id: id(2) },
            Part {
                number: 3,
                start: g.region().1,
                length: Geo::TAIL * ss,
                ptype: guid::BASIC_DATA,
                id: id(3),
            },
        ];
        let fault = Fault { budget: Rc::new(Cell::new(None)), rng: Rc::new(Cell::new(g.seed ^ 0x9e37)) };
        World {
            dev: MemDev {
                geo: g.clone(),
                data: RefCell::new(disk.clone()),
                layout: RefCell::new(Layout { disk_guid: id(0), usable_start: 0, usable_end: g.disk_size(), parts: parts.clone() }),
                fault,
            },
            journal: Rc::new(RefCell::new(None)),
            orig_disk: disk,
            orig_parts: parts,
            expect_new,
        }
    }

    fn geo(&self) -> &Geo {
        &self.dev.geo
    }

    fn part(&self) -> Part {
        self.dev.layout.borrow().parts.iter().find(|p| p.number == 2).unwrap().clone()
    }

    fn done(&self) -> bool {
        let p = self.part();
        self.journal.borrow().is_none() && p.start == self.geo().new() && p.ptype == self.geo().ptype
    }

    fn plan(&self) -> Result<Journal, String> {
        let g = self.geo();
        engine::plan(0, &self.dev.layout.borrow(), g.ss, 2, g.new(), g.max_chunk * g.ss)
    }

    /// What the CLI does: resume if a journal exists, else plan + move.
    fn attempt(&self, budget: Option<u64>) -> Result<(), String> {
        if self.done() {
            return Ok(());
        }
        let saved = self.journal.borrow().clone();
        let j = match saved {
            Some(t) => Journal::from_text(&t).expect("journal must always parse"),
            None => self.plan().expect("fresh plan must succeed"),
        };
        self.dev.fault.budget.set(budget);
        let mut store = MemStore { text: self.journal.clone(), fault: self.dev.fault.clone() };
        let r = engine::run(&self.dev, &mut store, j, None, &mut |_, _| {});
        self.dev.fault.budget.set(None);
        r
    }

    fn snapshot(&self) -> (Vec<u8>, Vec<Part>, Option<String>) {
        (self.dev.data.borrow().clone(), self.dev.layout.borrow().parts.clone(), self.journal.borrow().clone())
    }

    /// partition bytes at `start`, with NTFS hidden-sector fields blanked (they legitimately
    /// change in the finish phase)
    fn part_bytes(&self, start: u64, from: &[u8]) -> Vec<u8> {
        let g = self.geo();
        let mut v = from[start as usize..(start + g.bytes()) as usize].to_vec();
        if g.ntfs {
            for b in boot_sectors(g) {
                v[b + 0x1C..b + 0x20].fill(0);
            }
        }
        v
    }

    fn check(&self) {
        let g = self.geo().clone();
        let disk = self.dev.data.borrow();
        let (lo, hi) = g.region();
        // 1. nothing outside the move region changed
        assert!(disk[..lo as usize] == self.orig_disk[..lo as usize], "bytes before region changed");
        assert!(disk[hi as usize..] == self.orig_disk[hi as usize..], "bytes after region changed");
        // 2. other partition entries untouched
        let parts = self.dev.layout.borrow().parts.clone();
        for (a, b) in parts.iter().zip(&self.orig_parts) {
            if a.number != 2 {
                assert_eq!(a, b);
            }
        }
        // 3. MountableIsWhole: if Windows could mount it, it is complete where the GPT points
        let p = self.part();
        assert!(p.start == g.old() || p.start == g.new(), "start {}", p.start);
        assert!(p.ptype == g.ptype || p.ptype == guid::MOVING);
        if p.ptype != guid::MOVING {
            let at = &disk[p.start as usize..(p.start + g.bytes()) as usize];
            if p.start == g.old() {
                assert!(at == &self.orig_disk[g.old() as usize..(g.old() + g.bytes()) as usize], "mountable old copy damaged");
            } else {
                assert!(at == &self.expect_new[..], "mountable new copy wrong");
            }
        }
        // 4. JournalSound / SourceIntact
        let orig = self.part_bytes(g.old(), &self.orig_disk);
        if let Some(t) = self.journal.borrow().as_ref() {
            let j = Journal::from_text(t).expect("journal parses");
            assert_eq!((j.old_start, j.new_start, j.length), (g.old(), g.new(), g.bytes()));
            let (copied, pending) = if g.right {
                ((g.bytes() - j.done)..g.bytes(), 0..(g.bytes() - j.done))
            } else {
                (0..j.done, j.done..g.bytes())
            };
            let at_new = self.part_bytes(g.new(), &disk);
            let at_old = self.part_bytes(g.old(), &disk);
            let r = |r: &std::ops::Range<u64>| r.start as usize..r.end as usize;
            if matches!(j.phase, Phase::Copy | Phase::Finish) {
                assert!(at_new[r(&copied)] == orig[r(&copied)], "journal says copied but destination differs");
            }
            if matches!(j.phase, Phase::Hide | Phase::Copy) {
                assert!(at_old[r(&pending)] == orig[r(&pending)], "uncopied source damaged");
            }
        }
        // 5. Done
        if self.done() {
            assert!(&disk[g.new() as usize..(g.new() + g.bytes()) as usize] == &self.expect_new[..]);
        }
    }
}

#[derive(Clone, Debug)]
enum Step {
    /// run / resume, crashing after `budget` device + journal operations
    Crash { budget: u64, seed: u64 },
    /// run / resume to completion
    Run,
    /// try to plan a new move of the same partition
    PlanAgain,
    /// resume with a journal that does not match the disk
    BogusResume { wrong_id: bool },
}

#[derive(Clone, Debug)]
struct RefState {
    geo: Geo,
    finished: bool,
}

struct Model;

impl ReferenceStateMachine for Model {
    type State = RefState;
    type Transition = Step;

    fn init_state() -> BoxedStrategy<RefState> {
        (
            prop_oneof![4 => Just(512u64), 1 => Just(4096u64)],
            1u64..24,
            1u64..30,
            any::<bool>(),
            1u64..8,
            any::<bool>(),
            prop_oneof![Just(guid::BASIC_DATA), Just(guid::RECOVERY)],
            any::<u64>(),
        )
            .prop_map(|(ss, len, dist, right, max_chunk, ntfs, ptype, seed)| RefState {
                geo: Geo { ss, len, dist, right, max_chunk, ntfs, ptype, seed },
                finished: false,
            })
            .boxed()
    }

    fn transitions(s: &RefState) -> BoxedStrategy<Step> {
        if s.finished {
            return prop_oneof![Just(Step::PlanAgain), Just(Step::Run)].boxed();
        }
        prop_oneof![
            8 => (0u64..120, any::<u64>()).prop_map(|(budget, seed)| Step::Crash { budget, seed }),
            1 => Just(Step::Run),
            1 => Just(Step::PlanAgain),
            1 => any::<bool>().prop_map(|wrong_id| Step::BogusResume { wrong_id }),
        ]
        .boxed()
    }

    fn apply(mut s: RefState, t: &Step) -> RefState {
        if matches!(t, Step::Run) {
            s.finished = true;
        }
        s
    }
}

impl StateMachineTest for World {
    type SystemUnderTest = World;
    type Reference = Model;

    fn init_test(r: &RefState) -> World {
        let w = World::new(&r.geo);
        w.check();
        w
    }

    fn apply(w: World, _r: &RefState, t: Step) -> World {
        match t {
            Step::Crash { budget, seed } => {
                w.dev.fault.rng.set(seed);
                match w.attempt(Some(budget)) {
                    Ok(()) => assert!(w.done()),
                    Err(e) => assert_eq!(e, CRASH, "unexpected failure"),
                }
            }
            Step::Run => {
                w.attempt(None).expect("run without crashes must succeed");
                assert!(w.done());
            }
            Step::PlanAgain => {
                let p = w.part();
                let r = w.plan();
                if w.done() || p.ptype == guid::MOVING {
                    assert!(r.is_err(), "plan must refuse a moved / half-moved partition");
                } else if w.journal.borrow().is_none() {
                    assert!(r.is_ok(), "fresh partition must be plannable: {r:?}");
                }
            }
            Step::BogusResume { wrong_id } => {
                let saved = w.journal.borrow().clone();
                if let Some(t) = saved {
                    let mut j = Journal::from_text(&t).unwrap();
                    if wrong_id {
                        j.part_id = id(9);
                    } else {
                        j.length += w.geo().ss;
                    }
                    let before = w.snapshot();
                    let mut store = MemStore { text: w.journal.clone(), fault: w.dev.fault.clone() };
                    let r = engine::run(&w.dev, &mut store, j, None, &mut |_, _| {});
                    assert!(r.is_err(), "mismatched journal must be rejected");
                    assert!(w.snapshot() == before, "rejected resume must not touch anything");
                }
            }
        }
        w
    }

    fn check_invariants(w: &World, _r: &RefState) {
        w.check();
    }

    /// Liveness: whatever happened before, one clean run finishes the move correctly.
    fn teardown(w: World, _r: RefState) {
        w.attempt(None).expect("final run must succeed");
        assert!(w.done());
        w.check();
    }
}

prop_state_machine! {
    #![proptest_config(ProptestConfig { cases: 2000, failure_persistence: None, ..ProptestConfig::default() })]
    #[test]
    fn crash_resume_state_machine(sequential 1..25 => World);
}

// ---- focused properties / examples (also give cargo-mutants something precise to kill) ----

proptest! {
    #![proptest_config(ProptestConfig { cases: 500, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn journal_text_roundtrip(disk in any::<u32>(), g in any::<[u8; 16]>(), done_frac in 0u64..=100, len in 1u64..1<<40,
                              old in 0u64..1<<40, dist in 1u64..1<<40, chunk_frac in 1u64..=100,
                              phase in prop_oneof![Just(Phase::Hide), Just(Phase::Copy), Just(Phase::Finish)]) {
        let j = Journal {
            disk, disk_guid: Guid(g), part_id: id(7), orig_type: guid::RECOVERY, old_start: old, new_start: old + dist,
            length: len, chunk: (dist * chunk_frac / 100).max(1), phase, done: len * done_frac / 100,
        };
        prop_assert_eq!(Journal::from_text(&j.to_text()), Ok(j));
    }

    #[test]
    fn plan_chunk_bounded_and_aligned(g in Model::init_state()) {
        let w = World::new(&g.geo);
        let j = w.plan().unwrap();
        let g = g.geo;
        prop_assert!(j.chunk > 0);
        prop_assert!(j.chunk <= g.dist * g.ss);
        if g.dist >= 2 {
            prop_assert!(2 * j.chunk <= g.dist * g.ss, "margin: chunk {} more than half the distance", j.chunk);
        }
        prop_assert!(j.chunk <= g.max_chunk * g.ss);
        prop_assert_eq!(j.chunk % g.ss, 0);
        prop_assert_eq!(j.chunk, g.dist.min(g.max_chunk).min((g.dist / 2).max(1)) * g.ss);
    }
}

fn simple_geo(right: bool) -> Geo {
    Geo { ss: 512, len: 8, dist: 3, right, max_chunk: 2, ntfs: true, ptype: guid::BASIC_DATA, seed: 42 }
}

#[test]
fn plan_rejects_bad_targets() {
    let w = World::new(&simple_geo(true));
    let l = w.dev.layout.borrow().clone();
    let g = w.geo();
    let plan = |to: u64| engine::plan(0, &l, 512, 2, to, 1 << 20);
    assert!(plan(g.old()).unwrap_err().contains("already there"));
    assert!(plan(g.new() + 1).unwrap_err().contains("aligned"));
    assert!(plan(g.new() + 512).unwrap_err().contains("overlaps partition #3"));
    assert!(plan(0).unwrap_err().contains("overlaps partition #1"));
    assert!(plan(g.disk_size()).unwrap_err().contains("outside"));
    assert!(plan(u64::MAX - 511).unwrap_err().contains("out of range"));
    assert!(engine::plan(0, &l, 512, 7, g.new(), 1 << 20).unwrap_err().contains("not found"));
    // touching but not overlapping neighbours is fine
    assert!(plan(g.new()).is_ok());
    // usable-area edges are inclusive at the start, exclusive at the end
    let mut l2 = l.clone();
    l2.parts.retain(|p| p.number == 2);
    let len = g.bytes();
    let p2 = |l: &Layout, to: u64| engine::plan(0, l, 512, 2, to, 1 << 20);
    l2.usable_start = 512;
    assert!(p2(&l2, 512).is_ok());
    assert!(p2(&l2, 0).unwrap_err().contains("outside"));
    assert!(p2(&l2, l2.usable_end - len).is_ok());
    assert!(p2(&l2, l2.usable_end - len + 512).unwrap_err().contains("outside"));
    // max_chunk below one sector
    assert!(engine::plan(0, &l, 512, 2, g.new(), 100).unwrap_err().contains("below one sector"));
}

#[test]
fn journal_rejects_garbage() {
    let j = World::new(&simple_geo(true)).plan().unwrap();
    let good = j.to_text();
    assert!(Journal::from_text(&good).is_ok());
    for (k, v) in [("phase", "copyx"), ("done", "-1"), ("chunk", "0"), ("part_id", "zz"), ("disk", "4294967296")] {
        let bad: String = good
            .lines()
            .map(|l| if l.starts_with(&format!("{k}=")) { format!("{k}={v}\n") } else { format!("{l}\n") })
            .collect();
        assert!(Journal::from_text(&bad).is_err(), "{k}={v} accepted");
    }
    let missing: String = good.lines().filter(|l| !l.starts_with("length=")).map(|l| format!("{l}\n")).collect();
    assert!(Journal::from_text(&missing).unwrap_err().contains("missing length"));
    // chunk larger than the distance would make re-copying a torn chunk unsafe
    let mut big = j.clone();
    big.chunk = j.old_start.abs_diff(j.new_start) + 512;
    assert!(Journal::from_text(&big.to_text()).is_err());
    let mut over = j.clone();
    over.done = j.length + 1;
    assert!(Journal::from_text(&over.to_text()).is_err());
    // keys must match exactly, not by prefix
    assert!(Journal::from_text(&good.replace("done=", "done_x=")).is_err());
}

#[test]
fn moves_both_directions_and_fixes_ntfs() {
    for right in [true, false] {
        let w = World::new(&simple_geo(right));
        w.attempt(None).unwrap();
        assert!(w.done());
        w.check();
        let d = w.dev.data.borrow();
        let n = w.geo().new() as usize;
        assert_eq!(&d[n + 0x1C..n + 0x20], &((w.geo().new() / 512) as u32).to_le_bytes());
    }
}

#[test]
fn simulated_crash_after_chunks() {
    let w = World::new(&simple_geo(true));
    let j = w.plan().unwrap();
    let mut store = MemStore { text: w.journal.clone(), fault: w.dev.fault.clone() };
    let mut calls = vec![];
    let r = engine::run(&w.dev, &mut store, j, Some(2), &mut |d, l| calls.push((d, l)));
    assert_eq!(r, Err(engine::SIMULATED_CRASH.into()));
    assert_eq!(calls, vec![(512, 4096), (1024, 4096)]);
    let j = Journal::from_text(w.journal.borrow().as_ref().unwrap()).unwrap();
    assert_eq!((j.phase, j.done), (Phase::Copy, 1024));
    w.check();
    w.attempt(None).unwrap();
    assert!(w.done());
}

#[test]
fn resume_rejects_journal_of_another_disk() {
    let w = World::new(&simple_geo(true));
    let mut j = w.plan().unwrap();
    j.disk_guid = id(9); // a journal written for a different disk
    let before = w.snapshot();
    let mut store = MemStore { text: w.journal.clone(), fault: w.dev.fault.clone() };
    let r = engine::run(&w.dev, &mut store, j, None, &mut |_, _| {});
    assert!(r.unwrap_err().contains("different disk"));
    assert!(w.snapshot() == before, "rejected resume must not touch anything");
}

#[test]
fn resume_rejects_occupied_destination() {
    let w = World::new(&simple_geo(true));
    let j = w.plan().unwrap();
    // a partition created into the destination after the journal was written
    w.dev.layout.borrow_mut().parts.push(Part {
        number: 7,
        start: w.geo().new(),
        length: 512,
        ptype: guid::BASIC_DATA,
        id: id(7),
    });
    let before = w.snapshot();
    let mut store = MemStore { text: w.journal.clone(), fault: w.dev.fault.clone() };
    let r = engine::run(&w.dev, &mut store, j, None, &mut |_, _| {});
    assert!(r.unwrap_err().contains("overlaps partition #7"));
    assert!(w.snapshot() == before, "rejected resume must not touch anything");
}

#[test]
fn resume_ignores_partition_adjacent_to_destination() {
    // a partition that ends exactly where the destination begins does NOT overlap it;
    // the gap needs room, so dist is larger than in simple_geo
    let g = Geo { ss: 512, len: 8, dist: 10, right: true, max_chunk: 4, ntfs: true, ptype: guid::BASIC_DATA, seed: 42 };
    let w = World::new(&g);
    let j = w.plan().unwrap();
    w.dev.layout.borrow_mut().parts.push(Part {
        number: 7,
        start: w.geo().new() - 512,
        length: 512,
        ptype: guid::BASIC_DATA,
        id: id(7),
    });
    let mut store = MemStore { text: w.journal.clone(), fault: w.dev.fault.clone() };
    engine::run(&w.dev, &mut store, j, None, &mut |_, _| {}).unwrap();
    assert!(w.done());
}

#[test]
fn non_ntfs_partition_left_alone() {
    let mut g = simple_geo(true);
    g.ntfs = false;
    let w = World::new(&g);
    w.attempt(None).unwrap();
    w.check(); // exact byte equality with the original contents
}
