//! Stateful property test of the PreOS queue + runner (src/preos.rs) against an
//! in-memory disk with crash injection — the queue.txt / journal.txt lifecycle
//! of `partmove move --preos` -> `preos-run` -> resume.
//!
//! Layout: ESP | gap | mover | gap | queue partition — the real single-disk
//! case the feature exists for (the queue lives on the modified disk, disjoint
//! from every range the move writes). A random sequence of crash / resume /
//! tamper transitions is checked after every step:
//!
//! - the signed queue text never changes once written, and always parses;
//! - the journal only ever carries the queue's own steps and id, is signed, and
//!   sits on a piece boundary while a move is in flight;
//! - the queue/journal partition's bytes are never touched (it is outside the
//!   move's write ranges by construction — re-verified every attempt, as the
//!   design demands both at queue time and at PreOS start);
//! - bytes outside the write ranges never change, and a partition that is not
//!   MOVING is whole where the GPT points;
//! - a tampered queue or journal (byte flip, foreign id, foreign disk) is
//!   refused without touching the disk;
//! - when the journal is gone the mover is exactly at its destination.

use partmove::alloc::{self, Step};
use partmove::engine::{self, Dev, Layout, Part, Phase};
use partmove::guid::{self, Guid};
use partmove::preos::{self, Class, Site};
use proptest::option;
use proptest::prelude::*;
use proptest_state_machine::{prop_state_machine, ReferenceStateMachine, StateMachineTest};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

const CRASH: &str = "injected crash";
const DISK: u32 = 7;
const MIB: u64 = 1 << 20;
const SS: u64 = 512;

fn xorshift(s: &Cell<u64>) -> u64 {
    let mut x = s.get() | 1;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    s.set(x);
    x
}

fn id(n: u8) -> Guid {
    let mut b = [0x44u8; 16];
    b[0] = n;
    Guid(b)
}

#[derive(Clone, Debug)]
struct Geo {
    len: u64,   // mover, bytes (MiB multiple)
    gap1: u64,  // free space before the mover, bytes
    gap2: u64,  // free space after it, bytes
    shift: u64, // move distance, bytes (<= the gap on that side)
    left: bool,
    qlen: u64,   // queue partition, bytes
    qclass: Class,
    seed: u64,
}

impl Geo {
    const ESP: u64 = MIB;
    fn m_start(&self) -> u64 {
        Self::ESP + self.gap1
    }
    fn dest(&self) -> u64 {
        if self.left { self.m_start() - self.shift } else { self.m_start() + self.shift }
    }
    fn q_start(&self) -> u64 {
        self.m_start() + self.len + self.gap2
    }
    fn disk_size(&self) -> u64 {
        self.q_start() + self.qlen
    }
}

#[derive(Clone)]
struct Fault {
    budget: Rc<Cell<Option<u64>>>,
    rng: Rc<Cell<u64>>,
}

impl Fault {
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
    data: RefCell<Vec<u8>>,
    layout: Rc<RefCell<Layout>>,
    fault: Fault,
}

impl Dev for MemDev {
    type Buf = Vec<u8>;

    fn buffer(&self, len: usize) -> Vec<u8> {
        vec![0; len]
    }

    fn sector_size(&self) -> u64 {
        SS
    }

    fn layout(&self) -> Result<Layout, String> {
        if self.fault.tick() {
            return Err(CRASH.into());
        }
        Ok(self.layout.borrow().clone())
    }

    fn set_part(&self, pid: &Guid, start: u64, ptype: Guid) -> Result<(), String> {
        let crash = self.fault.tick();
        if !crash || self.fault.coin() {
            let mut l = self.layout.borrow_mut();
            let p = l.parts.iter_mut().find(|p| p.id == *pid).ok_or("no such partition")?;
            p.start = start;
            p.ptype = ptype;
        }
        if crash {
            Err(CRASH.into())
        } else {
            Ok(())
        }
    }

    fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<(), String> {
        assert!(off.is_multiple_of(SS) && (buf.len() as u64).is_multiple_of(SS) && !buf.is_empty(), "unaligned read");
        if self.fault.tick() {
            return Err(CRASH.into());
        }
        let d = self.data.borrow();
        buf.copy_from_slice(&d[off as usize..off as usize + buf.len()]);
        Ok(())
    }

    fn write_at(&self, off: u64, buf: &[u8]) -> Result<(), String> {
        assert!(off.is_multiple_of(SS) && (buf.len() as u64).is_multiple_of(SS) && !buf.is_empty(), "unaligned write");
        let crash = self.fault.tick();
        let mut d = self.data.borrow_mut();
        for (i, sector) in buf.chunks(SS as usize).enumerate() {
            if !crash || self.fault.coin() {
                let at = off as usize + i * SS as usize;
                d[at..at + SS as usize].copy_from_slice(sector);
            }
        }
        if crash {
            Err(CRASH.into())
        } else {
            Ok(())
        }
    }

    fn lock_volume(&self, _start: u64, _len: u64) -> Result<(), String> {
        Ok(())
    }
}

struct MemStore {
    text: Rc<RefCell<Option<String>>>,
    fault: Fault,
}

impl preos::Store for MemStore {
    // write-temp + rename: atomic, but a crash may hit before or after it
    fn save(&mut self, j: &preos::Journal) -> Result<(), String> {
        let crash = self.fault.tick();
        if !crash || self.fault.coin() {
            *self.text.borrow_mut() = Some(j.to_signed());
        }
        if crash {
            Err(CRASH.into())
        } else {
            Ok(())
        }
    }
    fn remove(&mut self) -> Result<(), String> {
        let crash = self.fault.tick();
        if !crash || self.fault.coin() {
            *self.text.borrow_mut() = None;
        }
        if crash {
            Err(CRASH.into())
        } else {
            Ok(())
        }
    }
}

struct World {
    dev: MemDev,
    queue_text: String,                       // the immutable signed queue
    journal: Rc<RefCell<Option<String>>>,     // journal.txt's signed text
    site: Site,                               // where queue+journal notionally live
    geo: Geo,
    orig_disk: Vec<u8>,
    mover_id: Guid,
    /// id -> original partition bytes
    orig_data: HashMap<Guid, Vec<u8>>,
}

impl World {
    fn new(g: &Geo) -> World {
        let rng = Cell::new(g.seed);
        let disk: Vec<u8> = (0..g.disk_size()).map(|_| xorshift(&rng) as u8).collect();
        let parts = vec![
            Part { number: 1, start: 0, length: Geo::ESP, ptype: guid::EFI, id: id(1) },
            Part { number: 2, start: g.m_start(), length: g.len, ptype: guid::BASIC_DATA, id: id(2) },
            Part {
                number: 3,
                start: g.q_start(),
                length: g.qlen,
                ptype: match g.qclass {
                    Class::Esp => guid::EFI,
                    Class::Recovery => guid::RECOVERY,
                    Class::Data => guid::BASIC_DATA,
                },
                id: id(3),
            },
        ];
        let mut orig_data = HashMap::new();
        for p in &parts {
            orig_data.insert(p.id, disk[p.start as usize..(p.start + p.length) as usize].to_vec());
        }
        let layout = Layout { disk_guid: id(0), usable_start: 0, usable_end: g.disk_size(), parts: parts.clone() };
        // the host side: plan the move, build the queue, pick the site
        let j = engine::plan(DISK, &layout, SS, 2, g.dest(), engine::MAX_CHUNK).expect("fixture geometry must plan");
        let q = preos::Journal::initial(
            DISK,
            id(0),
            id(9),
            vec![Step::Move { num: 2, part: j.part_id, orig_type: j.orig_type, from: j.old_start, to: j.new_start, length: j.length }],
        );
        q.validate(&layout).expect("fresh queue validates");
        let writes = q.written_ranges();
        assert!(preos::system_part(&layout, &writes).is_none(), "fixture writes must miss ESP/MSR");
        let sites = vec![
            Site { disk: DISK, disk_guid: id(0), class: Class::Esp, part_id: id(1), number: 1, start: 0, length: Geo::ESP },
            Site {
                disk: DISK,
                disk_guid: id(0),
                class: g.qclass,
                part_id: id(3),
                number: 3,
                start: g.q_start(),
                length: g.qlen,
            },
        ];
        let site = preos::pick(DISK, &writes, &sites).expect("fixture must leave a site").clone();
        World {
            dev: MemDev {
                data: RefCell::new(disk.clone()),
                layout: Rc::new(RefCell::new(layout)),
                fault: Fault { budget: Rc::new(Cell::new(None)), rng: Rc::new(Cell::new(g.seed ^ 0x9e37)) },
            },
            queue_text: q.to_signed(),
            journal: Rc::new(RefCell::new(None)),
            site,
            geo: g.clone(),
            orig_disk: disk,
            mover_id: id(2),
            orig_data,
        }
    }

    fn layout(&self) -> Layout {
        self.dev.layout.borrow().clone()
    }

    fn queue(&self) -> preos::Journal {
        preos::Journal::from_signed(&self.queue_text).expect("the queue must always parse")
    }

    fn done(&self) -> bool {
        self.journal.borrow().is_none() && {
            let l = self.layout();
            let p = l.parts.iter().find(|p| p.id == self.mover_id).unwrap();
            p.start == self.geo.dest() && p.ptype == guid::BASIC_DATA
        }
    }

    /// What preos_run_validated does: queue -> resume journal -> validate ->
    /// disjointness -> run (no confirmation anywhere).
    fn attempt(&self, budget: Option<u64>, chunks: Option<u64>) -> Result<(), String> {
        if self.done() {
            return Ok(());
        }
        let q = self.queue();
        let l = self.layout();
        q.validate(&l)?;
        assert!(
            !preos::overlaps(&q.written_ranges(), self.site.start, self.site.length),
            "the site overlaps pending writes"
        );
        let j = q.resume_from(self.journal.borrow().as_deref())?;
        j.validate(&l)?;
        self.dev.fault.budget.set(budget);
        let mut store = MemStore { text: self.journal.clone(), fault: self.dev.fault.clone() };
        let r = preos::run(
            &self.dev,
            &mut store,
            &j,
            alloc::Crash { step: None, chunks },
            &mut |_, _, _| {},
            &mut |_, _, _| {},
        );
        self.dev.fault.budget.set(None);
        r
    }

    fn snapshot(&self) -> (Vec<u8>, Vec<Part>) {
        (self.dev.data.borrow().clone(), self.layout().parts)
    }

    fn check(&self) {
        let g = &self.geo;
        let disk = self.dev.data.borrow();
        let l = self.layout();

        // 1. nothing outside the write span ever changes: the ESP before it,
        //    everything after the move's far end — including the queue partition
        let (lo, hi) = (g.m_start().min(g.dest()) as usize, (g.m_start().max(g.dest()) + g.len) as usize);
        assert!(disk[..lo] == self.orig_disk[..lo], "bytes before the write span changed");
        assert!(disk[hi..] == self.orig_disk[hi..], "bytes after the write span (queue partition!) changed");

        // 2. the durable records: the queue is immutable; the journal always
        //    parses signed, belongs to this queue, and carries its steps
        let q = self.queue();
        assert_eq!(self.queue_text, q.to_signed());
        if let Some(t) = self.journal.borrow().as_deref() {
            let j = preos::Journal::from_signed(t).expect("journal must always parse signed");
            assert_eq!(j.id, q.id, "journal bound to a different queue");
            assert_eq!(j.disk_guid, id(0));
            assert_eq!(j.steps, q.steps, "journal steps diverged from the queue");
            assert!(j.done <= j.steps.len());
            if let Some(inner) = &j.inner {
                assert_eq!(inner.part_id, self.mover_id);
                assert!(inner.chunk <= inner.new_start.abs_diff(inner.old_start));
                let pieces = inner.pieces();
                let mut acc = 0u64;
                let mut i = 0;
                while i < pieces.len() && acc < inner.done {
                    acc += pieces[i].1;
                    i += 1;
                }
                assert_eq!(acc, inner.done, "inner done not on a piece boundary");
            }
        }

        // 3. partitions never overlap, and a non-MOVING one is whole at its
        //    current position
        let mut sorted = l.parts.clone();
        sorted.sort_by_key(|p| p.start);
        for w in sorted.windows(2) {
            assert!(w[0].start + w[0].length <= w[1].start, "partitions overlap");
        }
        for p in &l.parts {
            if p.ptype == guid::MOVING {
                assert_eq!(p.id, self.mover_id);
                continue;
            }
            let orig = &self.orig_data[&p.id];
            let at = &disk[p.start as usize..(p.start + p.length) as usize];
            assert!(at == orig.as_slice(), "partition damaged at {}", p.start);
        }

        // 4. when done, the mover sits exactly at its destination with its data
        if self.done() {
            let at = &disk[g.dest() as usize..(g.dest() + g.len) as usize];
            assert!(at == self.orig_data[&self.mover_id].as_slice(), "moved partition has wrong contents");
        }
    }
}

#[derive(Clone, Debug)]
enum T {
    /// run / resume, crashing after `budget` device+journal operations;
    /// `chunks` additionally crashes the copy loop after N chunks
    Crash { budget: u64, chunks: Option<u64>, seed: u64 },
    /// run / resume to completion
    Run,
    /// a tampered queue or journal must be refused without touching the disk
    /// (the real texts are restored after)
    Bogus { which: u8, byte: usize, xor: u8 },
}

#[derive(Clone, Debug)]
struct RefState {
    geo: Geo,
    finished: bool,
}

struct Model;

impl ReferenceStateMachine for Model {
    type State = RefState;
    type Transition = T;

    fn init_state() -> BoxedStrategy<RefState> {
        (
            1u64..8,                  // mover, MiB
            1u64..6,                  // gap1, MiB
            0u64..6,                  // gap2, MiB
            prop_oneof![Just(Class::Recovery), Just(Class::Data)],
            any::<u64>(),
        )
            .prop_flat_map(|(len, gap1, gap2, qclass, seed)| {
                let g1 = gap1 * MIB;
                let g2 = gap2 * MIB;
                let span = g1 + g2;
                (
                    Just(len * MIB),
                    Just(g1),
                    Just(g2),
                    1u64..=span.max(1) / SS.max(1), // shift in sectors within the combined gaps
                    any::<bool>(),
                    Just(qclass),
                    Just(seed),
                )
            })
            .prop_map(|(len, g1, g2, shift_s, left, qclass, seed)| {
                // no room after -> the move goes left (gap1 is never 0)
                let left = left || g2 == 0;
                let room = if left { g1 } else { g2 };
                let shift = ((shift_s % (room / SS).max(1)) + 1) * SS;
                let shift = shift.min(room);
                RefState {
                    geo: Geo { len, gap1: g1, gap2: g2, shift, left, qlen: MIB, qclass, seed },
                    finished: false,
                }
            })
            .boxed()
    }

    fn transitions(s: &RefState) -> BoxedStrategy<T> {
        if s.finished {
            return prop_oneof![Just(T::Run), (0u8..6, any::<usize>(), any::<u8>()).prop_map(|(w, b, x)| T::Bogus {
                which: w,
                byte: b,
                xor: x | 1,
            })]
            .boxed();
        }
        prop_oneof![
            10 => (0u64..200, option::of(0u64..6), any::<u64>())
                .prop_map(|(budget, chunks, seed)| T::Crash { budget, chunks, seed }),
            2 => Just(T::Run),
            3 => (0u8..6, any::<usize>(), any::<u8>()).prop_map(|(w, b, x)| T::Bogus { which: w, byte: b, xor: x | 1 }),
        ]
        .boxed()
    }

    fn apply(mut s: RefState, t: &T) -> RefState {
        if matches!(t, T::Run) {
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

    fn apply(w: World, _r: &RefState, t: T) -> World {
        match t {
            T::Crash { budget, chunks, seed } => {
                w.dev.fault.rng.set(seed);
                match w.attempt(Some(budget), chunks) {
                    Ok(()) => assert!(w.done()),
                    Err(e) => assert!(e == CRASH || e == engine::SIMULATED_CRASH, "unexpected failure: {e}"),
                }
            }
            T::Run => {
                w.attempt(None, None).expect("run without crashes must succeed");
                assert!(w.done());
            }
            T::Bogus { which, byte, xor } => {
                let before = w.snapshot();
                match which {
                    // a bit flip anywhere in queue.txt: the hash refuses it
                    0 => {
                        let mut b = w.queue_text.clone().into_bytes();
                        let i = byte % b.len();
                        b[i] ^= xor.max(1);
                        let t = String::from_utf8_lossy(&b);
                        assert!(preos::Journal::from_signed(&t).is_err(), "flipped queue parsed");
                    }
                    // a queue re-signed over foreign content is caught by
                    // validation against the disk
                    1 => {
                        let mut q = w.queue();
                        q.disk_guid = id(99);
                        let q = preos::Journal::from_signed(&q.to_signed()).unwrap();
                        assert!(q.validate(&w.layout()).is_err());
                    }
                    2 => {
                        let mut q = w.queue();
                        match &mut q.steps[0] {
                            Step::Move { part, .. } => *part = id(99),
                            _ => unreachable!(),
                        }
                        let q = preos::Journal::from_signed(&q.to_signed()).unwrap();
                        assert!(q.validate(&w.layout()).is_err());
                    }
                    // a bit flip in journal.txt: refused, no run
                    3 => {
                        if let Some(t) = w.journal.borrow().as_deref() {
                            let mut b = t.to_string().into_bytes();
                            let i = byte % b.len();
                            b[i] ^= xor.max(1);
                            assert!(preos::Journal::from_signed(&String::from_utf8_lossy(&b)).is_err());
                        }
                    }
                    // a journal re-signed under a different queue id: refused
                    4 => {
                        if let Some(t) = w.journal.borrow().as_deref() {
                            let mut j = preos::Journal::from_signed(t).unwrap();
                            j.id = id(88);
                            assert!(w.queue().resume_from(Some(&j.to_signed())).is_err());
                        }
                    }
                    // a journal for a different disk: the runner refuses
                    _ => {
                        if let Some(t) = w.journal.borrow().as_deref() {
                            let mut j = preos::Journal::from_signed(t).unwrap();
                            j.disk_guid = id(77);
                            let mut store = MemStore { text: w.journal.clone(), fault: w.dev.fault.clone() };
                            let r = preos::run(
                                &w.dev,
                                &mut store,
                                &j,
                                alloc::Crash { step: None, chunks: None },
                                &mut |_, _, _| {},
                                &mut |_, _, _| {},
                            );
                            assert!(r.is_err(), "foreign-disk journal ran");
                            assert_eq!(w.snapshot(), before, "rejected journal touched the disk");
                        }
                    }
                }
            }
        }
        w
    }

    fn check_invariants(w: &World, _r: &RefState) {
        w.check();
    }

    /// Liveness: whatever happened, one clean run finishes the move.
    fn teardown(w: World, _r: RefState) {
        w.attempt(None, None).expect("final run must succeed");
        assert!(w.done());
        w.check();
    }
}

prop_state_machine! {
    #![proptest_config(ProptestConfig { cases: 200, failure_persistence: None, ..ProptestConfig::default() })]
    #[test]
    fn preos_crash_resume_state_machine(sequential 1..20 => World);
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 300, failure_persistence: None, ..ProptestConfig::default() })]


    /// pick() never returns a partition the operation writes, and always the
    /// first eligible one in design order.
    #[test]
    fn pick_never_overlaps(
        writes in prop::collection::vec((0u64..1000, 1u64..500), 1..5),
        classes in prop::collection::vec(
            prop_oneof![Just(Class::Esp), Just(Class::Recovery), Just(Class::Data)],
            1..8,
        ),
        same_disk in any::<bool>(),
    ) {
        let sites: Vec<Site> = classes
            .iter()
            .enumerate()
            .map(|(i, c)| Site {
                disk: if same_disk || i % 2 == 0 { 0 } else { 1 },
                disk_guid: id(0),
                class: *c,
                part_id: id(i as u8 + 10),
                number: i as u32 + 1,
                start: (i as u64) * 2000,
                length: 100,
            })
            .collect();
        if let Some(s) = preos::pick(0, &writes, &sites) {
            prop_assert!(!preos::overlaps(&writes, s.start, s.length), "picked an overlapping site");
            // nothing better-ranked was eligible
            let rank = |s: &Site| -> (usize, usize) {
                let cls = match s.class { Class::Esp => 0, Class::Recovery => 1, Class::Data => 2 };
                if s.disk == 0 { (0, cls) } else { (3, cls) }
            };
            for other in &sites {
                if rank(other) < rank(s) {
                    prop_assert!(preos::overlaps(&writes, other.start, other.length), "a better site was skipped");
                }
            }
        } else {
            for s in &sites {
                prop_assert!(preos::overlaps(&writes, s.start, s.length), "a safe site was refused");
            }
        }
    }

    /// A queue serializes identically after a round trip, for any legal state
    /// (done in the middle, a move in flight with an inner journal).
    #[test]
    fn queue_text_roundtrip(
        len in 1u64..8, gap in 1u64..4, done_frac in 0usize..=100, inner in any::<bool>(),
        cdone_frac in 0u64..=100,
    ) {
        let len = len * MIB;
        let from = Geo::ESP + gap * MIB;
        let to = Geo::ESP + gap * MIB - MIB / 2;
        let mut q = preos::Journal::initial(
            DISK,
            id(0),
            id(9),
            vec![
                Step::Move { num: 2, part: id(2), orig_type: guid::BASIC_DATA, from, to, length: len },
                Step::Move { num: 4, part: id(4), orig_type: guid::BASIC_DATA, from: from + len, to: to + len, length: MIB },
            ],
        );
        q.done = q.steps.len() * done_frac / 100;
        if inner && done_frac < 100
            && let Some(Step::Move { part, orig_type, from, to, length, .. }) = q.steps.get(q.done).cloned() {
                // the queues here move left: `to - from` wrapped to a chunk past the distance
                let chunk = to.abs_diff(from).min(MIB);
                q.inner = Some(engine::Journal {
                    disk: DISK,
                    disk_guid: id(0),
                    part_id: part,
                    orig_type,
                    old_start: from,
                    new_start: to,
                    length,
                    chunk,
                    phase: Phase::Copy,
                    done: (length.min(chunk * 3) * cdone_frac / 100 / SS) * SS,
                    extents: None,
                });
            }
        prop_assert_eq!(preos::Journal::from_signed(&q.to_signed()).unwrap().to_text(), q.to_text());
    }
}
