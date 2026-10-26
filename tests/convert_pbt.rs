//! Stateful property test of `partmove convert` against an in-memory disk with crash
//! injection, mirroring tests/pbt.rs.
//!
//! A run of `partmove convert --to gpt|mbr` writes its sector list in the order
//! src/convert.rs prescribes. A crashing write lands as a random subset of its
//! sectors (any order, torn); a single-sector write lands whole or not at all.
//! Random sequences of crash / re-run are checked after every step: the disk
//! must read as a valid MBR or a valid GPT with every expected partition
//! reachable and its bytes intact, and one clean run always finishes the
//! conversion.

use partmove::convert::{self, Sectors, Table};
use partmove::gpt;
use partmove::guid::{self, Guid};
use proptest::prelude::*;
use proptest_state_machine::{prop_state_machine, ReferenceStateMachine, StateMachineTest};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const CRASH: &str = "injected crash";

fn xorshift(s: &Cell<u64>) -> u64 {
    let mut x = s.get() | 1;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    s.set(x);
    x
}

/// Shared crash budget: Some(n) = crash on the (n+1)th write from now.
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

struct MemSectors {
    ss: u64,
    total: u64,
    data: RefCell<Vec<u8>>,
    fault: Fault,
}

impl Sectors for MemSectors {
    fn sector_size(&self) -> u64 {
        self.ss
    }

    fn total_lba(&self) -> u64 {
        self.total
    }

    fn read_at(&self, lba: u64, buf: &mut [u8]) -> Result<(), String> {
        assert!(buf.len() as u64 % self.ss == 0 && !buf.is_empty(), "unaligned read at lba {lba}");
        assert!(lba * self.ss + buf.len() as u64 <= self.total * self.ss, "read past the disk");
        let d = self.data.borrow();
        let at = (lba * self.ss) as usize;
        buf.copy_from_slice(&d[at..at + buf.len()]);
        Ok(())
    }

    fn write_at(&self, lba: u64, buf: &[u8]) -> Result<(), String> {
        assert!(buf.len() as u64 % self.ss == 0 && !buf.is_empty(), "unaligned write at lba {lba}");
        assert!(lba * self.ss + buf.len() as u64 <= self.total * self.ss, "write past the disk");
        let crash = self.fault.tick();
        let mut d = self.data.borrow_mut();
        for (i, sector) in buf.chunks(self.ss as usize).enumerate() {
            // torn write: on a crash each sector independently made it or not
            if !crash || self.fault.coin() {
                let at = (lba * self.ss) as usize + i * self.ss as usize;
                d[at..at + self.ss as usize].copy_from_slice(sector);
            }
        }
        if crash { Err(CRASH.into()) } else { Ok(()) }
    }
}

/// The GPT usable range, recomputed like convert.rs:usable — (first, last).
fn usable(ss: u64, total: u64) -> (u64, u64) {
    let es = (128 * 128) / ss;
    (2 + es, total - 2 - es)
}

/// A partition the generator placed. `listed` = the target table must name it
/// (a dropped MSR is only checked byte-wise).
#[derive(Clone, Debug)]
struct Expect {
    start: u64,
    len: u64,
    listed: bool,
}

#[derive(Clone, Debug)]
struct DiskSpec {
    ss: u64,
    total: u64,
    n_prim: usize, // MBR primary partitions
    n_log: usize,  // logical partitions in one extended container
    /// GPT source partitions: basic data / recovery / MSR type GUIDs
    gpt_types: Vec<Guid>,
    seed: u64,
    to: convert::Target,
}

fn gid(n: u64) -> Guid {
    let mut b = [0x42u8; 16];
    b[..8].copy_from_slice(&n.to_le_bytes());
    Guid(b)
}

struct World {
    dev: MemSectors,
    /// disk bytes as generated — partition ranges must never change
    orig: Vec<u8>,
    expect: Vec<Expect>,
    to: convert::Target,
    mint_n: Cell<u64>,
}

fn u32_at(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(b[off..off + 4].try_into().unwrap())
}

fn mbr_entry(s: &mut [u8], slot: usize, ptype: u8, lba: u32, count: u32) {
    let e = &mut s[446 + 16 * slot..446 + 16 * (slot + 1)];
    e[1..4].copy_from_slice(&[0xFE, 0xFF, 0xFF]);
    e[4] = ptype;
    e[5..8].copy_from_slice(&[0xFE, 0xFF, 0xFF]);
    e[8..12].copy_from_slice(&lba.to_le_bytes());
    e[12..16].copy_from_slice(&count.to_le_bytes());
}

/// The protective MBR convert.rs's gpt::protective_mbr writes — rebuilt here
/// because the crate only exposes it internally.
fn pmbr(ss: u64, total_lba: u64) -> Vec<u8> {
    let mut s = vec![0u8; ss as usize];
    let p = &mut s[446..462];
    p[1..4].copy_from_slice(&[0x00, 0x02, 0x00]);
    p[4] = 0xEE;
    p[5..8].copy_from_slice(&[0xFF, 0xFF, 0xFF]);
    p[8..12].copy_from_slice(&1u32.to_le_bytes());
    p[12..16].copy_from_slice(&(u32::try_from(total_lba - 1).unwrap_or(u32::MAX)).to_le_bytes());
    s[510] = 0x55;
    s[511] = 0xAA;
    s
}

/// Fill a partition's range with recognisable junk and give its first sector a
/// filesystem signature `fs_at` sees (MSR stays zeroed = "no filesystem").
fn fill_part(disk: &mut [u8], ss: u64, start: u64, len: u64, t: Guid, rng: &Cell<u64>) {
    for off in 0..len * ss {
        disk[(start * ss + off) as usize] = (xorshift(rng) | 1) as u8;
    }
    let at = (start * ss) as usize;
    if t == guid::BASIC_DATA || t == guid::RECOVERY {
        disk[at + 3..at + 11].copy_from_slice(b"NTFS    ");
    }
}

fn mem(sp: &DiskSpec, disk: Vec<u8>, expect: Vec<Expect>) -> World {
    World {
        dev: MemSectors {
            ss: sp.ss,
            total: sp.total,
            data: RefCell::new(disk.clone()),
            fault: Fault { budget: Rc::new(Cell::new(None)), rng: Rc::new(Cell::new(sp.seed ^ 0x9e37)) },
        },
        orig: disk,
        expect,
        to: sp.to,
        mint_n: Cell::new(0),
    }
}

impl World {
    /// An MBR disk: up to 3 primaries, then one extended container with a chain
    /// of `n_log` EBRs, all inside what will become the GPT usable range.
    fn new_mbr(sp: &DiskSpec) -> World {
        let ss = sp.ss;
        let (first, last) = usable(ss, sp.total);
        let rng = Cell::new(sp.seed);
        let mut parts: Vec<(u64, u64, u8)> = Vec::new(); // (start, len, type)
        // (ebr_lba, logical_start, logical_len, next_ebr_lba|0)
        let mut ebrs: Vec<(u64, u64, u64, u64)> = Vec::new();
        let mut cur = first;
        for _ in 0..sp.n_prim {
            let len = 4 + xorshift(&rng) % 8;
            parts.push((cur, len, 0x07));
            cur += len + 1;
        }
        let mut ext: Option<(u64, u64)> = None;
        if sp.n_log > 0 {
            let ext_start = cur;
            let mut e = ext_start;
            for i in 0..sp.n_log {
                let len = 4 + xorshift(&rng) % 8;
                let next = if i + 1 == sp.n_log { 0 } else { e + 1 + len + 1 };
                ebrs.push((e, e + 1, len, next));
                e = e + 1 + len + 1;
            }
            ext = Some((ext_start, e - 1 - ext_start));
            cur = e;
        }
        assert!(cur - 1 <= last + 1, "generated layout does not fit (end {}, last {last})", cur - 1);
        let mut disk = vec![0u8; (sp.total * ss) as usize];
        let mut expect = Vec::new();
        for &(s, l, _) in &parts {
            fill_part(&mut disk, ss, s, l, guid::BASIC_DATA, &rng);
            expect.push(Expect { start: s, len: l, listed: true });
        }
        for &(_, log_start, log_len, _) in &ebrs {
            fill_part(&mut disk, ss, log_start, log_len, guid::BASIC_DATA, &rng);
            expect.push(Expect { start: log_start, len: log_len, listed: true });
        }
        if let Some((es, el)) = ext {
            parts.push((es, el, 0x0F)); // the container, listed in the MBR only
        }
        {
            let s0 = &mut disk[..ss as usize];
            s0[440..444].copy_from_slice(&0xABCD_1234u32.to_le_bytes());
            let mut slot = 0;
            for &(s, l, t) in &parts {
                mbr_entry(s0, slot, t, s as u32, l as u32);
                slot += 1;
            }
            s0[510] = 0x55;
            s0[511] = 0xAA;
        }
        // the EBR chain: entry 0 = the logical partition (offset from the EBR),
        // entry 1 = the next EBR (offset from the container start)
        let (ext_start, ext_end) = ext.map(|e| (e.0, e.0 + e.1)).unwrap_or((0, 0));
        for &(ebr_lba, log_start, log_len, next) in &ebrs {
            let at = (ebr_lba * ss) as usize;
            let ebr = &mut disk[at..at + ss as usize];
            ebr.iter_mut().for_each(|b| *b = 0);
            mbr_entry(ebr, 0, 0x0B, (log_start - ebr_lba) as u32, log_len as u32);
            if next != 0 {
                mbr_entry(ebr, 1, 0x0F, (next - ext_start) as u32, (ext_end - next) as u32);
            }
            ebr[510] = 0x55;
            ebr[511] = 0xAA;
        }
        mem(sp, disk, expect)
    }

    /// A GPT disk: one partition per spec type GUID, inside the usable range.
    fn new_gpt(sp: &DiskSpec) -> World {
        let ss = sp.ss;
        let (first, last) = usable(ss, sp.total);
        let rng = Cell::new(sp.seed);
        let mut parts = Vec::new();
        let mut cur = first;
        for &t in &sp.gpt_types {
            let len = 4 + xorshift(&rng) % 8;
            parts.push((cur, len, t));
            cur += len + 1;
        }
        assert!(cur - 1 <= last + 1, "generated layout does not fit");
        let mut disk = vec![0u8; (sp.total * ss) as usize];
        let mut expect = Vec::new();
        for &(s, l, t) in &parts {
            fill_part(&mut disk, ss, s, l, t, &rng);
            // an MSR is dropped by -> mbr, so it is only byte-checked
            expect.push(Expect { start: s, len: l, listed: t != guid::MSR });
        }
        let mut raw = vec![0u8; 128 * 128];
        for (i, &(s, l, t)) in parts.iter().enumerate() {
            gpt::Entry { index: i as u32, ptype: t, id: gid(i as u64 + 1), first_lba: s, last_lba: s + l - 1, attrs: 0 }
                .write_into(&mut raw[i * 128..]);
        }
        let crc = gpt::crc32(&raw);
        let primary = gpt::Header {
            my_lba: 1,
            alt_lba: sp.total - 1,
            first_usable: first,
            last_usable: last,
            disk_guid: gid(0),
            entries_lba: 2,
            num_entries: 128,
            entry_size: 128,
            entries_crc: crc,
        };
        let es = (128 * 128) / ss as usize;
        let backup = gpt::Header { my_lba: sp.total - 1, alt_lba: 1, entries_lba: sp.total - 1 - es as u64, ..primary.clone() };
        let at = |lba: u64| (lba * ss) as usize;
        disk[..ss as usize].copy_from_slice(&pmbr(ss, sp.total));
        disk[at(2)..at(2 + es as u64)].copy_from_slice(&raw[..es * ss as usize]);
        disk[at(1)..at(1) + ss as usize].copy_from_slice(&primary.to_sector(ss as usize));
        disk[at(sp.total - 1 - es as u64)..at(sp.total - 1)].copy_from_slice(&raw[..es * ss as usize]);
        disk[at(sp.total - 1)..].copy_from_slice(&backup.to_sector(ss as usize));
        mem(sp, disk, expect)
    }

    fn new(sp: &DiskSpec) -> World {
        match sp.to {
            convert::Target::Gpt => World::new_mbr(sp),
            convert::Target::Mbr => World::new_gpt(sp),
        }
    }

    /// Plan from the current bytes and apply with a crash budget.
    fn attempt(&self, budget: Option<u64>) -> Result<(), String> {
        let mut mint = || {
            self.mint_n.set(self.mint_n.get() + 1);
            Ok(gid(0xF00 + self.mint_n.get()))
        };
        let plan = convert::plan(&self.dev, 0, self.to, &mut mint).expect("plan must succeed on a generated disk");
        if plan.writes.is_empty() {
            assert!(plan.already, "a plan with no writes must be the already-done case");
            return Ok(());
        }
        self.dev.fault.budget.set(budget);
        self.dev.fault.rng.set(budget.unwrap_or(1) ^ self.orig[7] as u64);
        let r = convert::apply(&self.dev, &plan.writes, None, &mut |_, _| {});
        self.dev.fault.budget.set(None);
        r
    }

    /// The invariant: the disk parses as MBR or as GPT; every expected partition
    /// is listed with its exact range (when `listed`), and its bytes are intact.
    fn check(&self) {
        let disk = self.dev.data.borrow();
        let table = convert::inspect(&self.dev).expect("disk must parse as MBR or GPT");
        let listed: Vec<(u64, u64)> = match &table {
            Table::Mbr(m) => m.parts.iter().map(|p| (p.start_lba, p.len_lba)).collect(),
            Table::Gpt(g) => g.parts.iter().map(|e| (e.first_lba, e.last_lba - e.first_lba + 1)).collect(),
            Table::Foreign(w) => panic!("disk reads as foreign: {w}"),
        };
        for e in &self.expect {
            if e.listed {
                assert!(
                    listed.contains(&(e.start, e.len)),
                    "partition at lba {} len {} is not reachable ({table:?})",
                    e.start,
                    e.len
                );
            }
            let (lo, hi) = ((e.start * self.dev.ss) as usize, ((e.start + e.len) * self.dev.ss) as usize);
            assert!(disk[lo..hi] == self.orig[lo..hi], "partition bytes at lba {} changed", e.start);
        }
    }

    /// Conversion finished: the disk reads as the target style and — for `-> mbr`
    /// — the GPT areas are fully wiped.
    fn done(&self) -> bool {
        match convert::inspect(&self.dev).expect("must parse") {
            Table::Gpt(_) => self.to == convert::Target::Gpt,
            Table::Mbr(m) => {
                if self.to != convert::Target::Mbr || m.parts.len() != self.expect.iter().filter(|e| e.listed).count() {
                    return false;
                }
                let disk = self.dev.data.borrow();
                let es = (128 * 128) / self.dev.ss as usize;
                let zeros = |lba: u64| {
                    let at = (lba * self.dev.ss) as usize;
                    disk[at..at + (1 + es) * self.dev.ss as usize].iter().all(|&b| b == 0)
                };
                zeros(1) && zeros(self.dev.total - 1 - es as u64)
            }
            Table::Foreign(_) => false,
        }
    }
}

#[derive(Clone, Debug)]
enum Step {
    /// run / re-run the conversion, crashing after `budget` write calls
    Crash { budget: u64 },
    /// run / re-run to completion
    Run,
    /// plan the other direction — may refuse, must never write or panic
    PlanOther,
}

#[derive(Clone, Debug)]
struct RefState {
    spec: DiskSpec,
    finished: bool,
}

struct Model;

impl ReferenceStateMachine for Model {
    type State = RefState;
    type Transition = Step;

    fn init_state() -> BoxedStrategy<RefState> {
        let gpt_type = prop_oneof![3 => Just(guid::BASIC_DATA), 1 => Just(guid::RECOVERY), 1 => Just(guid::MSR)];
        (
            prop_oneof![4 => Just(512u64), 1 => Just(4096u64)],
            200u64..600,
            0usize..=3,
            0usize..=4,
            prop::collection::vec(gpt_type, 1..=4),
            any::<u64>(),
            prop_oneof![Just(convert::Target::Gpt), Just(convert::Target::Mbr)],
        )
            .prop_map(|(ss, total, n_prim, n_log, gpt_types, seed, to)| RefState {
                spec: DiskSpec { ss, total, n_prim, n_log, gpt_types, seed, to },
                finished: false,
            })
            .boxed()
    }

    fn transitions(s: &RefState) -> BoxedStrategy<Step> {
        if s.finished {
            return Just(Step::PlanOther).boxed();
        }
        prop_oneof![
            8 => (0u64..6).prop_map(|budget| Step::Crash { budget }),
            2 => Just(Step::Run),
            1 => Just(Step::PlanOther),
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
        let w = World::new(&r.spec);
        w.check();
        w
    }

    fn apply(w: World, _r: &RefState, t: Step) -> World {
        match t {
            Step::Crash { budget } => match w.attempt(Some(budget)) {
                Ok(()) => assert!(w.done()),
                Err(e) => assert_eq!(e, CRASH, "unexpected failure"),
            },
            Step::Run => {
                w.attempt(None).expect("run without crashes must succeed");
                assert!(w.done(), "clean run must finish the conversion");
            }
            Step::PlanOther => {
                let before = w.dev.data.borrow().clone();
                let mut mint = || Ok(gid(9));
                let other = match w.to {
                    convert::Target::Gpt => convert::Target::Mbr,
                    convert::Target::Mbr => convert::Target::Gpt,
                };
                let _ = convert::plan(&w.dev, 0, other, &mut mint);
                assert!(w.dev.data.borrow().as_slice() == before.as_slice(), "planning wrote to the disk");
            }
        }
        w
    }

    fn check_invariants(w: &World, _r: &RefState) {
        w.check();
    }

    /// Liveness: whatever happened before, one clean run finishes the conversion.
    fn teardown(w: World, _r: RefState) {
        w.attempt(None).expect("final run must succeed");
        assert!(w.done());
        w.check();
    }
}

prop_state_machine! {
    #![proptest_config(ProptestConfig { cases: 1000, failure_persistence: None, ..ProptestConfig::default() })]
    #[test]
    fn convert_crash_state_machine(sequential 1..20 => World);
}

// ---- focused properties and refusals ----

fn mbr_world(n_prim: usize, n_log: usize) -> World {
    World::new(&DiskSpec {
        ss: 512,
        total: 400,
        n_prim,
        n_log,
        gpt_types: vec![],
        seed: 7,
        to: convert::Target::Gpt,
    })
}

#[test]
fn mbr_to_gpt_clean_run() {
    let w = mbr_world(2, 2);
    w.attempt(None).expect("must succeed");
    assert!(w.done());
    w.check();
    // the GPT keeps the exact ranges; the extended container is gone
    match convert::inspect(&w.dev) {
        Ok(Table::Gpt(g)) => {
            assert_eq!(g.parts.len(), 4);
            for (e, x) in g.parts.iter().zip(&w.expect) {
                assert_eq!((e.first_lba, e.last_lba - e.first_lba + 1), (x.start, x.len));
                assert_eq!(e.ptype, guid::BASIC_DATA);
            }
        }
        t => panic!("expected GPT, got {t:?}"),
    }
}

#[test]
fn crash_at_every_write() {
    // exhaustively: crash after each of the 5 write calls, verify, then finish
    for budget in 0..6 {
        let w = mbr_world(1, 2);
        let r = w.attempt(Some(budget));
        if budget < 5 {
            assert_eq!(r.unwrap_err(), CRASH);
        }
        w.check();
        w.attempt(None).expect("re-run must finish");
        assert!(w.done());
        w.check();
    }
}

#[test]
fn gpt_to_mbr_crash_at_every_write() {
    for budget in 0..4 {
        let w = World::new(&DiskSpec {
            ss: 512,
            total: 400,
            n_prim: 0,
            n_log: 0,
            gpt_types: vec![guid::BASIC_DATA, guid::RECOVERY],
            seed: 11,
            to: convert::Target::Mbr,
        });
        let r = w.attempt(Some(budget));
        if budget < 3 {
            assert_eq!(r.unwrap_err(), CRASH);
        }
        w.check();
        w.attempt(None).expect("re-run must finish");
        assert!(w.done());
        w.check();
    }
}

#[test]
fn refuses_unmapped_mbr_type() {
    let w = mbr_world(1, 0);
    {
        let mut d = w.dev.data.borrow_mut();
        d[446 + 4] = 0x82; // Linux swap
    }
    let mut mint = || Ok(gid(1));
    let p = convert::plan(&w.dev, 0, convert::Target::Gpt, &mut mint).unwrap();
    assert!(p.checks.iter().any(|c| {
        c.status == partmove::alloc::Status::Fail && c.detail.contains("0x82")
    }));
    assert!(p.writes.is_empty());
}

#[test]
fn refuses_overlap_with_gpt_area() {
    let w = mbr_world(1, 0);
    {
        // stretch the primary's start into LBA 1..33
        let mut d = w.dev.data.borrow_mut();
        let s = 10u32;
        let old = u32_at(&d, 446 + 8);
        let cnt = u32_at(&d, 446 + 12) + old - s;
        d[446 + 8..446 + 12].copy_from_slice(&s.to_le_bytes());
        d[446 + 12..446 + 16].copy_from_slice(&cnt.to_le_bytes());
    }
    let mut mint = || Ok(gid(1));
    let p = convert::plan(&w.dev, 0, convert::Target::Gpt, &mut mint).unwrap();
    let c = p.checks.iter().find(|c| c.id == "gpt-area").expect("a gpt-area check");
    assert!(c.fix.contains("partmove move 0 1 --by +"), "fix suggests the move: {}", c.fix);
    assert!(p.writes.is_empty());
}

#[test]
fn refuses_five_partitions_for_mbr() {
    let w = World::new(&DiskSpec {
        ss: 512,
        total: 400,
        n_prim: 0,
        n_log: 0,
        gpt_types: vec![guid::BASIC_DATA; 5],
        seed: 3,
        to: convert::Target::Mbr,
    });
    let mut mint = || Ok(gid(1));
    let p = convert::plan(&w.dev, 0, convert::Target::Mbr, &mut mint).unwrap();
    assert!(p
        .checks
        .iter()
        .any(|c| c.id == "count" && c.status == partmove::alloc::Status::Fail));
    assert!(p.writes.is_empty());
}

#[test]
fn refuses_msr_with_filesystem() {
    let w = World::new(&DiskSpec {
        ss: 512,
        total: 400,
        n_prim: 0,
        n_log: 0,
        gpt_types: vec![guid::MSR, guid::BASIC_DATA],
        seed: 5,
        to: convert::Target::Mbr,
    });
    {
        // put an NTFS signature on the MSR
        let Table::Gpt(g) = convert::inspect(&w.dev).unwrap() else { panic!() };
        let at = (g.parts.iter().find(|e| e.ptype == guid::MSR).unwrap().first_lba * w.dev.ss) as usize;
        w.dev.data.borrow_mut()[at + 3..at + 11].copy_from_slice(b"NTFS    ");
    }
    let mut mint = || Ok(gid(1));
    let p = convert::plan(&w.dev, 0, convert::Target::Mbr, &mut mint).unwrap();
    assert!(p
        .checks
        .iter()
        .any(|c| c.id == "msr" && c.status == partmove::alloc::Status::Fail));
}

#[test]
fn drops_empty_msr() {
    let w = World::new(&DiskSpec {
        ss: 512,
        total: 400,
        n_prim: 0,
        n_log: 0,
        gpt_types: vec![guid::MSR, guid::BASIC_DATA],
        seed: 5,
        to: convert::Target::Mbr,
    });
    let mut mint = || Ok(gid(1));
    let p = convert::plan(&w.dev, 0, convert::Target::Mbr, &mut mint).unwrap();
    assert_eq!(p.dropped.len(), 1);
    assert!(p
        .checks
        .iter()
        .any(|c| c.id == "msr" && c.status == partmove::alloc::Status::Warn));
    assert_eq!(p.parts.len(), 1);
}

#[test]
fn refuses_boot_flag_for_gpt() {
    let w = mbr_world(1, 0);
    {
        let mut d = w.dev.data.borrow_mut();
        d[446] = 0x80;
    }
    let mut mint = || Ok(gid(1));
    let p = convert::plan(&w.dev, 0, convert::Target::Gpt, &mut mint).unwrap();
    assert!(p
        .checks
        .iter()
        .any(|c| c.id == "boot" && c.status == partmove::alloc::Status::Fail));
}
