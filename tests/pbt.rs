//! Stateful property test of the move engine against an in-memory disk with crash injection.
//!
//! The disk crashes after a random number of operations. A crashing multi-sector write lands as
//! a random subset of its sectors (any order, torn); GPT and journal updates land atomically
//! but may or may not have happened. Random sequences of crash / resume / bogus-resume /
//! re-plan are checked against the same invariants as spec/PartMove.tla after every step, and
//! every sequence must still finish correctly when finally run without crashing.

use partmove::bitlocker;
use partmove::clone::NtfsGeom;
use partmove::engine::{self, Dev, Journal, JournalStore, Layout, Part, Phase};
use partmove::guid::{self, Guid};
use partmove::ntfs;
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
    /// a whole readable NTFS volume sits on the mock disk: the move reads its
    /// $Bitmap off the raw data and turns it into the copy list in Hide
    sparse: Option<Sparse>,
    /// a copy list the journal already decided (trusted only past Hide): seeded
    /// into a Copy-phase journal on a MOVING-typed partition
    extents: Option<Vec<(u64, u64)>>,
    /// a BitLocker volume instead (never with ntfs/sparse): only its first sector carries a
    /// signature, "-FVE-FS-", which Hide masks and Finish restores; it is copied whole
    fve: bool,
}

/// A fake NTFS volume's allocation bitmap: `used[i]` = cluster i allocated; the
/// sub-cluster `tail_secs` past them hold the backup boot sector.
#[derive(Clone, Debug)]
struct Sparse {
    spc: u64,       // sectors per cluster
    tail_secs: u64, // volume sectors beyond the last cluster
    used: Vec<bool>,
}

impl Sparse {
    /// cluster count the BPB's total-sectors implies
    fn clusters(&self) -> u64 {
        self.total_sectors() / self.spc
    }
    /// what the BPB's total-sectors field says; kept <= the partition length
    fn total_sectors(&self) -> u64 {
        self.used.len() as u64 * self.spc + self.tail_secs
    }
    /// the volume's $Bitmap data: one bit per cluster — tail clusters read used
    fn bitmap(&self) -> Vec<u8> {
        let n = self.clusters() as usize;
        let mut bm = vec![0u8; n.div_ceil(8)];
        for i in 0..n {
            if i >= self.used.len() || self.used[i] {
                bm[i / 8] |= 1u8 << (i % 8);
            }
        }
        bm
    }
    /// the copy list the engine must compute from this bitmap (same code path)
    fn extents(&self, g: &Geo) -> Option<Vec<(u64, u64)>> {
        let geom = NtfsGeom {
            bytes_per_sector: g.ss,
            cluster_size: g.ss * self.spc,
            total_sectors: self.total_sectors(),
        };
        engine::ntfs_extents(&geom, &self.bitmap(), self.clusters(), g.bytes(), g.ss)
    }
    /// room the synthetic image needs: the MFT records live at cluster 1 and the
    /// bitmap in the volume's last clusters
    fn fits(&self, ss: u64) -> bool {
        let cs = ss * self.spc;
        let zone = (7 * ss.max(1024)).div_ceil(cs); // MFT records 0..7
        let run = (self.bitmap().len() as u64).div_ceil(cs);
        self.clusters() >= 1 + zone + run
    }
}

impl Geo {
    const LEAD: u64 = 2; // sectors of the neighbour partition before
    const TAIL: u64 = 2; // and after
    fn old(&self) -> u64 {
        (Self::LEAD + if self.right { 0 } else { self.dist }) * self.ss
    }
    #[allow(clippy::new_ret_no_self, clippy::wrong_self_convention)] // the new offset, paired with old()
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
    /// NTFS signature / hidden-sector fields exist: explicit flag or a readable
    /// volume whose $Bitmap the move turns into a copy list
    fn fs(&self) -> bool {
        self.ntfs || self.sparse.is_some()
    }
    /// the partition-relative ranges the move copies: a seeded / derived list, or
    /// the whole partition for a full copy
    fn copy_ranges(&self) -> Vec<(u64, u64)> {
        if let Some(e) = &self.extents {
            e.clone()
        } else if let Some(sp) = &self.sparse {
            sp.extents(self).unwrap_or_else(|| vec![(0, self.bytes())])
        } else {
            vec![(0, self.bytes())]
        }
    }
}

/// Drop entries that are empty, out of bounds, out of order or overlapping, so the
/// result is a list `extents=` accepts.
fn norm_extents(mut v: Vec<(u64, u64)>, len: u64) -> Option<Vec<(u64, u64)>> {
    v.sort();
    let mut out = Vec::new();
    let mut end = 0u64;
    for (o, l) in v {
        if l == 0 || o < end || o > len || l > len - o {
            continue;
        }
        out.push((o, l));
        end = o + l;
    }
    (!out.is_empty()).then_some(out)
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
    written: Cell<u64>,
    /// [lo, hi) of a volume Windows mounted and nobody has locked: raw writes into it
    /// fail as on Windows (ERROR_ACCESS_DENIED). Windows mounts a moved partition the
    /// moment its entry points at an NTFS / BitLocker header — modelled as at once,
    /// the race an online move lost in the VMware test (#103). Windows' state: it
    /// outlives a crash of the tool.
    mounted: Cell<Option<(u64, u64)>>,
    /// writes refused that way
    denied: Cell<u64>,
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
            let moved = p.start != start;
            p.start = start;
            p.ptype = ptype;
            let d = self.data.borrow();
            let hdr = &d[start as usize + 3..start as usize + 11];
            if moved && (hdr == b"NTFS    " || hdr == bitlocker::FVE_SIGNATURE) {
                self.mounted.set(Some((start, start + p.length)));
            }
        }
        if crash { Err(CRASH.into()) } else { Ok(()) }
    }

    fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<(), String> {
        let ss = self.geo.ss;
        assert!(off.is_multiple_of(ss) && (buf.len() as u64).is_multiple_of(ss) && !buf.is_empty(), "unaligned read {off}+{}", buf.len());
        if self.fault.tick() {
            return Err(CRASH.into());
        }
        let d = self.data.borrow();
        buf.copy_from_slice(&d[off as usize..off as usize + buf.len()]);
        Ok(())
    }

    fn write_at(&self, off: u64, buf: &[u8]) -> Result<(), String> {
        let ss = self.geo.ss;
        assert!(off.is_multiple_of(ss) && (buf.len() as u64).is_multiple_of(ss) && !buf.is_empty(), "unaligned write {off}+{}", buf.len());
        let (lo, hi) = self.geo.region();
        assert!(off >= lo && off + buf.len() as u64 <= hi, "write {off}+{} outside move region {lo}..{hi}", buf.len());
        if let Some((vlo, vhi)) = self.mounted.get()
            && off < vhi
            && off + buf.len() as u64 > vlo
        {
            self.denied.set(self.denied.get() + 1);
            return Err(format!("write at {off} failed (Win32 error 5)"));
        }
        let crash = self.fault.tick();
        self.written.set(self.written.get() + buf.len() as u64);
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

    fn lock_volume(&self, start: u64, len: u64) -> Result<(), String> {
        if let Some((lo, hi)) = self.mounted.get()
            && start < hi
            && start + len > lo
        {
            self.mounted.set(None);
        }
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
        // the whole disk, including the volume's unused space, holds garbage
        let mut disk: Vec<u8> = (0..g.disk_size()).map(|_| xorshift(&rng) as u8).collect();
        let (old, n) = (g.old() as usize, g.bytes() as usize);
        if g.fs() {
            if let Some(sp) = &g.sparse {
                // a whole synthetic NTFS volume: the engine reads the allocation
                // bitmap off the raw disk, so $Bitmap's data must really be there —
                // BPB, a clean $Volume record and a run-pointed $Bitmap record
                let cs = (g.ss * sp.spc) as usize;
                let run = sp.bitmap().len().div_ceil(cs) as u64;
                let img = ntfs::test_image(g.ss, sp.spc, sp.total_sectors(), &sp.bitmap(), &[(sp.clusters() - run, run)], false);
                disk[old..old + img.len()].copy_from_slice(&img);
            }
            for b in boot_sectors(g) {
                let s = &mut disk[old + b..];
                s[3..11].copy_from_slice(b"NTFS    ");
                s[0x1C..0x20].copy_from_slice(&((g.old() / g.ss) as u32).to_le_bytes());
            }
        }
        if g.fve {
            disk[old + 3..old + 11].copy_from_slice(bitlocker::FVE_SIGNATURE);
        }
        // unused space keeps whatever the destination held; copied ranges get the
        // source's bytes
        let mut expect_new = disk[g.new() as usize..g.new() as usize + n].to_vec();
        for &(o, l) in &g.copy_ranges() {
            let (o, l) = (o as usize, l as usize);
            expect_new[o..o + l].copy_from_slice(&disk[old + o..old + o + l]);
        }
        // a seeded Copy-phase journal (see `attempt`) means Hide already ran: the
        // source's boot sectors are masked, and one the copy list leaves in the
        // destination's unused space stays masked there
        if g.fs() && g.extents.is_some() {
            let ranges = g.copy_ranges();
            for b in boot_sectors(g) {
                let at = old + b + 3;
                disk[at..at + 8].copy_from_slice(engine::MASKED_OEM);
                if let Some(rel) = at.checked_sub(g.new() as usize).filter(|&r| r < n)
                    && !ranges.iter().any(|&(o, l)| o as usize <= rel && rel < (o + l) as usize)
                {
                    expect_new[rel..rel + 8].copy_from_slice(engine::MASKED_OEM);
                }
            }
        }
        // the finish phase unmasks the boot sectors and patches the hidden-sectors
        // field wherever the sector actually carries the (masked) NTFS signature (a
        // copied or still-garbage one)
        if g.fs() {
            for b in boot_sectors(g) {
                if &expect_new[b + 3..b + 11] == engine::MASKED_OEM {
                    expect_new[b + 3..b + 11].copy_from_slice(b"NTFS    ");
                }
                if &expect_new[b + 3..b + 11] == b"NTFS    " {
                    expect_new[b + 0x1C..b + 0x20].copy_from_slice(&((g.new() / g.ss) as u32).to_le_bytes());
                }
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
                written: Cell::new(0),
                mounted: Cell::new(None),
                denied: Cell::new(0),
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
            None => {
                let mut j = self.plan().expect("fresh plan must succeed");
                // a copy list the journal already decided is trusted only past
                // Hide (Hide always rebuilds it from the raw disk): model the
                // crash right after Hide — the GPT says MOVING, both boot sectors
                // are masked and the journal sits at Copy with done = 0 and the
                // decided list.
                if let Some(e) = self.geo().extents.clone() {
                    j.phase = Phase::Copy;
                    j.extents = Some(e);
                    for p in self.dev.layout.borrow_mut().parts.iter_mut() {
                        if p.start == j.old_start {
                            p.ptype = guid::MOVING;
                        }
                    }
                    // (World::new masked the boot sectors already)
                    *self.journal.borrow_mut() = Some(j.to_text());
                }
                j
            }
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
    /// change in the finish phase) and the OEM IDs too (masked from Hide until Finish)
    fn part_bytes(&self, start: u64, from: &[u8]) -> Vec<u8> {
        let g = self.geo();
        let mut v = from[start as usize..(start + g.bytes()) as usize].to_vec();
        if g.fs() {
            for b in boot_sectors(g) {
                v[b + 3..b + 11].fill(0);
                v[b + 0x1C..b + 0x20].fill(0);
            }
        }
        if g.fve {
            v[3..11].fill(0);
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
        // 3. MountableIsWhole: if Windows could mount it, it is complete where the GPT points.
        // The MOVING type does not stop a mount: an NTFS boot sector where the entry starts
        // does, whatever the type (a left move by length - 1 fixes the backup boot sector
        // only after the GPT moves: its OEM ID may still be masked, its hidden sectors stale)
        let p = self.part();
        assert!(p.start == g.old() || p.start == g.new(), "start {}", p.start);
        assert!(p.ptype == g.ptype || p.ptype == guid::MOVING);
        let at = &disk[p.start as usize..(p.start + g.bytes()) as usize];
        if p.ptype != guid::MOVING || (g.fs() && &at[3..11] == b"NTFS    ") || (g.fve && &at[3..11] == bitlocker::FVE_SIGNATURE) {
            let want = if p.start == g.old() {
                &self.orig_disk[g.old() as usize..(g.old() + g.bytes()) as usize]
            } else {
                &self.expect_new[..]
            };
            let (mut a, mut w) = (at.to_vec(), want.to_vec());
            if g.fs() {
                let b = boot_sectors(&g)[1];
                for v in [&mut a, &mut w] {
                    v[b + 3..b + 11].fill(0);
                    v[b + 0x1C..b + 0x20].fill(0);
                }
            }
            let at_old = p.start == g.old();
            assert!(a == w, "mountable copy at {} damaged at byte {:?}", if at_old { "old" } else { "new" }, a.iter().zip(&w).position(|(x, y)| x != y));
        }
        // 4. JournalSound / SourceIntact
        let orig = self.part_bytes(g.old(), &self.orig_disk);
        if let Some(t) = self.journal.borrow().as_ref() {
            let j = Journal::from_text(t).expect("journal parses");
            assert_eq!((j.old_start, j.new_start, j.length), (g.old(), g.new(), g.bytes()));
            // `done` counts bytes of the piece sequence; it must sit on a boundary
            let pieces = j.pieces();
            let mut acc = 0u64;
            let mut i = 0;
            while i < pieces.len() && acc < j.done {
                acc += pieces[i].1;
                i += 1;
            }
            assert_eq!(acc, j.done, "journal's done is not on a piece boundary");
            let at_new = self.part_bytes(g.new(), &disk);
            let at_old = self.part_bytes(g.old(), &disk);
            let sl = |&(o, l): &(u64, u64)| o as usize..(o + l) as usize;
            if matches!(j.phase, Phase::Copy | Phase::Finish) {
                for p in &pieces[..i] {
                    assert!(at_new[sl(p)] == orig[sl(p)], "journal says copied but destination differs at {p:?}");
                }
            }
            if matches!(j.phase, Phase::Hide | Phase::Copy) {
                for p in &pieces[i..] {
                    assert!(at_old[sl(p)] == orig[sl(p)], "uncopied source damaged at {p:?}");
                }
            }
        }
        // 5. Done
        if self.done() {
            assert!(disk[g.new() as usize..(g.new() + g.bytes()) as usize] == self.expect_new[..]);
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
            // (ntfs, fve): a plain partition, an NTFS volume or a BitLocker one
            prop_oneof![Just((false, false)), Just((true, false)), Just((false, true))],
            prop_oneof![Just(guid::BASIC_DATA), Just(guid::RECOVERY)],
            any::<u64>(),
            prop_oneof![
                2 => Just(None),
                4 => (prop_oneof![Just(1u64), Just(2), Just(4)], 1u64..3, proptest::collection::vec(any::<bool>(), 0..64))
                        .prop_map(Some),
            ],
            proptest::collection::vec((0u64..24, 1u64..24), 0..6),
        )
            .prop_map(|(ss, len, dist, right, max_chunk, (ntfs, fve), ptype, seed, sp, raw_ext)| {
                // a BitLocker volume has no readable bitmap: always a whole copy
                let sparse = sp.filter(|_| !fve).and_then(|(spc, tail_secs, used)| {
                    let clusters = len.saturating_sub(tail_secs) / spc;
                    let sp = (clusters >= 1 && clusters <= used.len() as u64)
                        .then(|| Sparse { spc, tail_secs, used: used[..clusters as usize].to_vec() })?;
                    // the MFT records and the bitmap run must fit inside it
                    sp.fits(ss).then_some(sp)
                });
                // a pre-decided copy list is only possible when the volume cannot
                // re-report its bitmap
                let extents = if sparse.is_none() && ntfs && raw_ext.len() >= 2 {
                    norm_extents(raw_ext.iter().map(|&(o, l)| (o * ss, l * ss)).collect(), len * ss)
                } else {
                    None
                };
                RefState {
                    geo: Geo { ss, len, dist, right, max_chunk, ntfs, ptype, seed, sparse, extents, fve },
                    finished: false,
                }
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
                              phase in prop_oneof![Just(Phase::Hide), Just(Phase::Copy), Just(Phase::Finish)],
                              ex in proptest::collection::vec((0u64..1<<30, 1u64..1<<20), 0..8)) {
        let extents = norm_extents(ex, len);
        let total = extents.as_ref().map(|e| e.iter().map(|r| r.1).sum()).unwrap_or(len);
        let j = Journal {
            disk, disk_guid: Guid(g), part_id: id(7), orig_type: guid::RECOVERY, old_start: old, new_start: old + dist,
            length: len, chunk: (dist * chunk_frac / 100).max(1), phase,
            // a Hide journal is only ever written before the first piece
            done: if phase == Phase::Hide { 0 } else { total * done_frac / 100 },
            extents,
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
    Geo { ss: 512, len: 8, dist: 3, right, max_chunk: 2, ntfs: true, ptype: guid::BASIC_DATA, seed: 42, sparse: None, extents: None, fve: false }
}

/// A volume with a real allocation bitmap: 16 clusters of 1 sector + 1 tail sector.
fn sparse_geo(right: bool) -> Geo {
    let mut used = vec![false; 16];
    for i in [0usize, 2, 3, 10, 14] {
        used[i] = true;
    }
    Geo { ss: 512, len: 17, dist: 4, right, max_chunk: 2, ntfs: true, ptype: guid::BASIC_DATA, seed: 42, sparse: Some(Sparse { spc: 1, tail_secs: 1, used }), extents: None, fve: false }
}

/// A sparse 4 MiB NTFS volume (4 KiB clusters like a real one): used clusters sit
/// more than a merge gap apart, so the copy list really skips free space.
fn big_sparse_geo(right: bool) -> Geo {
    let mut used = vec![false; 1024];
    used[..40].fill(true);
    for i in [400usize, 700, 1000] {
        used[i] = true;
    }
    // 1024 clusters of 8 sectors + 8 tail sectors (backup boot sector)
    Geo { ss: 512, len: 8200, dist: 4, right, max_chunk: 2, ntfs: true, ptype: guid::BASIC_DATA, seed: 42, sparse: Some(Sparse { spc: 8, tail_secs: 8, used }), extents: None, fve: false }
}

/// A journal that already carries a decided, multi-run copy list: boot sector, a
/// middle run and the tail over an otherwise garbage partition.
fn extents_geo(right: bool) -> Geo {
    Geo { ss: 512, len: 17, dist: 4, right, max_chunk: 2, ntfs: true, ptype: guid::BASIC_DATA, seed: 42, sparse: None, extents: Some(vec![(0, 3 * 512), (8 * 512, 2 * 512), (15 * 512, 2 * 512)]), fve: false }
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
    let g = Geo { ss: 512, len: 8, dist: 10, right: true, max_chunk: 4, ntfs: true, ptype: guid::BASIC_DATA, seed: 42, sparse: None, extents: None, fve: false };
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
fn bitlocker_header_hidden_while_moving_and_restored() {
    // the -FVE-FS- header is masked from Hide until Finish, so a crash never leaves a
    // half-moved BitLocker volume Windows could open; crash at every operation, both ways
    for right in [true, false] {
        let mut g = simple_geo(right);
        (g.ntfs, g.fve) = (false, true);
        for budget in 0.. {
            let w = World::new(&g);
            let r = w.attempt(Some(budget));
            w.check();
            if r.is_ok() {
                break;
            }
            w.attempt(None).unwrap();
            w.check();
            assert!(w.done());
        }
        let w = World::new(&g);
        w.attempt(None).unwrap();
        let d = w.dev.data.borrow();
        let at = g.new() as usize;
        assert_eq!(&d[at + 3..at + 11], bitlocker::FVE_SIGNATURE);
        // the old place never keeps a header Windows would open (the copy may overwrite it)
        let old = g.old() as usize;
        assert_ne!(&d[old + 3..old + 11], bitlocker::FVE_SIGNATURE);
    }
}

#[test]
fn non_ntfs_partition_left_alone() {
    let mut g = simple_geo(true);
    g.ntfs = false;
    let w = World::new(&g);
    w.attempt(None).unwrap();
    w.check(); // exact byte equality with the original contents
}

#[test]
fn no_extents_means_a_full_copy() {
    // a plan / v0.3.x journal has no `extents=` line: the copy covers everything
    let w = World::new(&simple_geo(true));
    let j = w.plan().unwrap();
    assert_eq!(j.extents, None);
    assert_eq!(j.pieces().iter().map(|p| p.1).sum::<u64>(), j.length);
    assert!(!j.to_text().contains("extents="));
    w.attempt(None).unwrap();
    assert!(w.done());
    w.check();
    // a full copy wrote the whole partition (plus the two NTFS fixes)
    assert!(w.dev.written.get() >= w.geo().bytes());
}

#[test]
fn stale_list_without_bitmap_copies_everything() {
    // a Hide journal saved with a copy list, then a crash before the retype: Hide
    // always rebuilds the list from the raw disk, and this disk has no readable
    // $Bitmap — so the stored list is dropped and everything is copied
    let w = World::new(&simple_geo(true));
    let mut j = w.plan().unwrap();
    j.extents = Some(vec![(0, 512)]);
    let mut store = MemStore { text: w.journal.clone(), fault: w.dev.fault.clone() };
    engine::run(&w.dev, &mut store, j, None, &mut |_, _| {}).unwrap();
    assert!(w.done());
    w.check();
    assert!(w.dev.written.get() >= w.geo().bytes());
}

#[test]
fn sparse_journal_carries_the_copy_list() {
    // the bitmap-derived list lands in the journal, survives a crash, and the
    // resume uses the very same list instead of re-reading the volume
    let w = World::new(&sparse_geo(true));
    let mut store = MemStore { text: w.journal.clone(), fault: w.dev.fault.clone() };
    let r = engine::run(&w.dev, &mut store, w.plan().unwrap(), Some(1), &mut |_, _| {});
    assert_eq!(r, Err(engine::SIMULATED_CRASH.into()));
    let t = w.journal.borrow().clone().unwrap();
    assert!(t.contains("extents="), "the copy list must ride in the journal");
    let j = Journal::from_text(&t).unwrap();
    // the engine's own derivation of this world's bitmap
    assert_eq!(j.extents.as_deref(), Some(&w.geo().copy_ranges()[..]));
    w.attempt(None).unwrap();
    assert!(w.done());
    w.check();
}

#[test]
fn sparse_move_copies_used_clusters_and_skips_free_space() {
    // the bitmap is read off the raw disk (not through Windows): the move writes
    // only used clusters + head/tail, and a crash mid-copy resumes the same list
    for right in [true, false] {
        let w = World::new(&big_sparse_geo(right));
        w.attempt(Some(3)).unwrap_err();
        w.attempt(None).unwrap();
        assert!(w.done());
        w.check();
        let moved: u64 = w.geo().copy_ranges().iter().map(|r| r.1).sum();
        assert!(moved < w.geo().bytes() / 4, "the list should skip most of the volume");
        // + the two boot sectors masked in Hide and unmasked/fixed in Finish
        assert!(w.dev.written.get() <= moved + 4 * w.geo().ss, "wrote {}", w.dev.written.get());
    }
}

#[test]
fn extents_listed_bytes_move_and_the_rest_stays() {
    // crash mid-list, then resume: only the listed ranges (plus the NTFS fix) are
    // ever written; the destination's unused bytes keep their garbage
    let w = World::new(&extents_geo(true));
    w.attempt(Some(3)).unwrap_err();
    let t = w.journal.borrow().clone().unwrap();
    let j = Journal::from_text(&t).unwrap();
    assert_eq!(j.extents, w.geo().extents, "resume must keep the decided list");
    w.attempt(None).unwrap();
    assert!(w.done());
    w.check();
    let moved: u64 = w.geo().copy_ranges().iter().map(|r| r.1).sum();
    assert!(moved < w.geo().bytes());
    assert!(w.dev.written.get() <= moved + 2 * w.geo().ss, "wrote {}", w.dev.written.get());
}

#[test]
fn v03_journal_resumes_as_full_copy() {
    // a v0.3.x in-flight journal: Copy phase, part done, no extents line — the
    // move finishes by copying the whole partition even though the volume's
    // bitmap could still be read
    let g = sparse_geo(true);
    let w = World::new(&g);
    let mut store = MemStore { text: w.journal.clone(), fault: w.dev.fault.clone() };
    let r = engine::run(&w.dev, &mut store, w.plan().unwrap(), Some(1), &mut |_, _| {});
    assert_eq!(r, Err(engine::SIMULATED_CRASH.into()));
    // downgrade to what v0.3.x wrote: same journal minus the extents= line
    let t: String = w.journal.borrow().as_ref().unwrap().lines().filter(|l| !l.starts_with("extents=")).map(|l| format!("{l}\n")).collect();
    *w.journal.borrow_mut() = Some(t);
    w.attempt(None).unwrap();
    assert!(w.done());
    // every byte moved, unused space included
    let d = w.dev.data.borrow();
    let mut expect = w.orig_disk[g.old() as usize..(g.old() + g.bytes()) as usize].to_vec();
    for b in boot_sectors(&g) {
        expect[b + 0x1C..b + 0x20].copy_from_slice(&((g.new() / g.ss) as u32).to_le_bytes());
    }
    assert_eq!(&d[g.new() as usize..(g.new() + g.bytes()) as usize], &expect[..]);
}

#[test]
fn done_off_a_piece_boundary_is_refused() {
    let w = World::new(&extents_geo(true));
    // crash on the first piece write: the journal sits at Copy, done = 0
    w.attempt(Some(6)).unwrap_err();
    let mut j = Journal::from_text(w.journal.borrow().as_ref().unwrap()).unwrap();
    assert_eq!(j.phase, Phase::Copy);
    j.done += 1; // lands inside a piece: torn or hand-edited, not a real crash state
    let before = w.snapshot();
    let mut store = MemStore { text: w.journal.clone(), fault: w.dev.fault.clone() };
    let r = engine::run(&w.dev, &mut store, j, None, &mut |_, _| {});
    assert!(r.unwrap_err().contains("boundary"));
    assert!(w.snapshot() == before, "a refused resume must not touch anything");
}

#[test]
fn a_volume_mounted_as_soon_as_the_gpt_moves_does_not_stop_the_move() {
    // #103: the online move in the VMware test (left by more than its length) lost
    // the race to Windows mounting the moved volume: its last write, the backup boot
    // sector after the GPT update, got ERROR_ACCESS_DENIED. Both boot sectors now go
    // before the GPT; a left move by length - 1 (the backup must wait) locks the
    // mounted volume and writes again. Crash at every operation too.
    for (dist, right) in [(12, false), (8, false), (3, false), (7, false), (3, true), (12, true)] {
        let g = Geo { ss: 512, len: 8, dist, right, max_chunk: 2, ntfs: true, ptype: guid::BASIC_DATA, seed: 7, sparse: None, extents: None, fve: false };
        let w = World::new(&g);
        w.attempt(None).unwrap_or_else(|e| panic!("dist {dist} right {right}: {e}"));
        w.check();
        assert!(w.done());
        // only the backup that has to wait ever meets the mounted volume, once
        let waits = !right && dist == g.len - 1;
        assert_eq!(w.dev.denied.get(), u64::from(waits), "dist {dist} right {right}: writes into the mounted volume");
        for budget in 0.. {
            let w = World::new(&g);
            let r = w.attempt(Some(budget));
            w.check();
            if r.is_ok() {
                break;
            }
            w.attempt(None).unwrap_or_else(|e| panic!("dist {dist} right {right} budget {budget}: {e}"));
            w.check();
            assert!(w.done());
        }
    }
}

#[test]
fn left_move_by_len_minus_one_never_exposes_the_source() {
    // the destination's backup boot sector is the very sector the GPT entry
    // points at until Finish moves it: unmasked there before the GPT moves, it
    // makes the half-moved source mountable. Crash at every operation.
    let g = Geo { ss: 512, len: 8, dist: 7, right: false, max_chunk: 2, ntfs: true, ptype: guid::BASIC_DATA, seed: 42, sparse: None, extents: None, fve: false };
    for budget in 0.. {
        let w = World::new(&g);
        let r = w.attempt(Some(budget));
        w.check();
        if r.is_ok() {
            break;
        }
        w.attempt(None).unwrap();
        w.check();
        assert!(w.done());
    }
}
