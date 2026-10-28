//! Stateful property test of the allocate composite (src/alloc.rs) against an
//! in-memory disk with crash injection — the analogue of tests/pbt.rs for the
//! multi-step operation.
//!
//! Layout: lead | target | (gap | in-between)* | gap | donor (+ slack). `allocate`
//! slides each candidate right by `size` minus the floored-MiB gaps before it
//! (candidates with shift 0 stay put), shrinks the donor by its own shift only,
//! extends the target. Random crash / resume / bogus-resume sequences are
//! checked after every step:
//!
//! - bytes outside the affected span never change, and no two partitions ever
//!   overlap;
//! - every partition that is not MOVING holds its full data where the GPT points;
//! - a MOVING partition always comes with an embedded engine journal (`inner`),
//!   and its copied/pending regions match that journal;
//! - the durable steps never change once written; `done` never exceeds them;
//! - every move distance is a whole MiB; donor/target lengths only ever hold
//!   pre- or post-resize values;
//! - when the journal is gone the final layout is exactly the plan's.
//!
//! The bogus-resume transition crafts a wrong journal in memory (the real file
//! is restored after): it must be refused without touching the disk.

use partmove::alloc::{self, AllocJournal, AllocStore, Ops, Step};
use partmove::clone::NtfsGeom;
use partmove::engine::{self, Dev, Layout, Part, Phase};
use partmove::guid::{self, Guid};
use partmove::ntfs;
use proptest::option;
use proptest::prelude::*;
use proptest_state_machine::{prop_state_machine, ReferenceStateMachine, StateMachineTest};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

const CRASH: &str = "injected crash";
const DISK: u32 = 7;
const MIB: u64 = 1 << 20;
const LEAD: u64 = 2 * MIB; // lead sentinel partition; never moves

fn xorshift(s: &Cell<u64>) -> u64 {
    let mut x = s.get() | 1;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    s.set(x);
    x
}

fn id(n: u8) -> Guid {
    let mut b = [0x77u8; 16];
    b[0] = n;
    Guid(b)
}

#[derive(Clone, Debug)]
struct Geo {
    len_t: u64, // target, bytes
    size: u64,  // bytes reallocated (MiB multiple)
    /// in-between partitions, in start order: (length, raw gap before it, type)
    mids: Vec<(u64, u64, Guid)>,
    donor_gap: u64, // raw gap before the donor
    len_d: u64,     // donor, bytes (> size)
    winre: Option<u32>, // number of the running Windows' WinRE partition, when one
    ntfs: bool,
    seed: u64,
}

impl Geo {
    const SS: u64 = 512;
    const SPC: u64 = 8; // 4 KiB clusters
    /// clusters inside `len` bytes of volume, leaving at least a tail sector over
    fn clusters_of(len: u64) -> u64 {
        (len / Self::SS).saturating_sub(1) / Self::SPC
    }
    /// the bitmap MemDev answers for a `len`-byte volume: first quarter, last
    /// quarter and the middle cluster used — sparse on bigger volumes, dense
    /// enough that small ones merge back to near-full copies
    fn bitmap_of(len: u64) -> Vec<u8> {
        let c = Self::clusters_of(len);
        let mut bm = vec![0u8; c.div_ceil(8) as usize];
        for i in 0..c {
            if i < c / 4 || i >= 3 * c / 4 || i == c / 2 {
                bm[(i / 8) as usize] |= 1u8 << (i % 8);
            }
        }
        bm
    }
    fn t_start(&self) -> u64 {
        LEAD
    }
    /// candidate partition numbers in start order: the mids then the donor
    fn cand_nums(&self) -> Vec<u32> {
        (3..3 + self.mids.len() as u32 + 1).collect()
    }
    fn donor_num(&self) -> u32 {
        3 + self.mids.len() as u32
    }
    /// the floored-to-MiB gap before each candidate, in start order
    fn gaps(&self) -> Vec<u64> {
        self.mids.iter().map(|m| m.1 / MIB * MIB).chain([self.donor_gap / MIB * MIB]).collect()
    }
    fn free(&self) -> u64 {
        self.gaps().iter().sum()
    }
    /// candidate i's shift: `size` minus the floored gaps up to and including
    /// the one before it, clamped at 0 (the planner's formula)
    fn shift(&self, i: usize) -> u64 {
        self.size.saturating_sub(self.gaps()[..=i].iter().sum())
    }
    fn donor_shift(&self) -> u64 {
        self.shift(self.mids.len())
    }
    /// the volume length partition `num`'s BPB declares: the donor shrinks its
    /// filesystem inside Resize-Partition before the move
    fn vol_len(&self, num: u32, part_len: u64) -> u64 {
        if num == self.donor_num() {
            part_len - self.donor_shift()
        } else {
            part_len
        }
    }
    /// the synthetic image needs room for the MFT records (cluster 1, 7 KiB) and
    /// one bitmap run — a donor shrunk below that yields no readable bitmap
    fn has_image(vol: u64) -> bool {
        vol / Self::SS / Self::SPC >= 4
    }
    /// original starts of the candidates, in start order
    fn cand_starts(&self) -> Vec<u64> {
        let mut v = Vec::with_capacity(self.mids.len() + 1);
        let mut at = LEAD + self.len_t;
        for &(len, gap, _) in &self.mids {
            at += gap;
            v.push(at);
            at += len;
        }
        v.push(at + self.donor_gap);
        v
    }
    fn span_start(&self) -> u64 {
        LEAD + self.len_t // the target's end: nothing before it ever changes
    }
    fn d_start(&self) -> u64 {
        *self.cand_starts().last().unwrap()
    }
    fn d_end(&self) -> u64 {
        self.d_start() + self.len_d
    }
    fn disk_size(&self) -> u64 {
        self.d_end() + MIB
    }
}

/// Shared crash budget: Some(n) = crash on the (n+1)th operation from now.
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
    ss: u64,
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
        self.ss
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
        let ss = self.ss;
        assert!(off.is_multiple_of(ss) && (buf.len() as u64).is_multiple_of(ss) && !buf.is_empty(), "unaligned read {off}+{}", buf.len());
        if self.fault.tick() {
            return Err(CRASH.into());
        }
        let d = self.data.borrow();
        buf.copy_from_slice(&d[off as usize..off as usize + buf.len()]);
        Ok(())
    }

    fn write_at(&self, off: u64, buf: &[u8]) -> Result<(), String> {
        let ss = self.ss;
        assert!(off.is_multiple_of(ss) && (buf.len() as u64).is_multiple_of(ss) && !buf.is_empty(), "unaligned write {off}+{}", buf.len());
        let crash = self.fault.tick();
        let mut d = self.data.borrow_mut();
        for (i, sector) in buf.chunks(ss as usize).enumerate() {
            // torn write: on a crash each sector independently made it or not
            if !crash || self.fault.coin() {
                let at = off as usize + i * ss as usize;
                d[at..at + ss as usize].copy_from_slice(sector);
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

/// Host operations (Resize-Partition, reagentc): atomic-or-absent under a crash,
/// exactly the assumption resize_step's idempotence is built on.
struct MemOps {
    layout: Rc<RefCell<Layout>>,
    winre_on: Rc<Cell<bool>>,
    fault: Fault,
}

impl Ops for MemOps {
    fn resize(&mut self, part: &Guid, new_len: u64) -> Result<(), String> {
        let crash = self.fault.tick();
        if !crash || self.fault.coin() {
            let mut l = self.layout.borrow_mut();
            let p = l.parts.iter_mut().find(|p| p.id == *part).ok_or("resize: no such partition")?;
            p.length = new_len;
        }
        if crash {
            Err(CRASH.into())
        } else {
            Ok(())
        }
    }
    fn winre(&mut self, enable: bool, _num: u32) -> Result<(), String> {
        let crash = self.fault.tick();
        if !crash || self.fault.coin() {
            self.winre_on.set(enable);
        }
        if crash {
            Err(CRASH.into())
        } else {
            Ok(())
        }
    }
}

struct MemAllocStore {
    text: Rc<RefCell<Option<String>>>,
    fault: Fault,
}

impl AllocStore for MemAllocStore {
    // write-temp + rename: atomic, but a crash may hit before or after it
    fn save(&mut self, j: &AllocJournal) -> Result<(), String> {
        let crash = self.fault.tick();
        if !crash || self.fault.coin() {
            *self.text.borrow_mut() = Some(j.to_text());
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
    journal: Rc<RefCell<Option<String>>>,
    winre_on: Rc<Cell<bool>>,
    geo: Geo,
    orig_disk: Vec<u8>,
    orig_parts: Vec<Part>,
    /// id -> original partition bytes
    orig_data: HashMap<Guid, Vec<u8>>,
    /// the steps the plan produced on the pristine layout (must never change)
    expected_steps: Vec<Step>,
}

impl World {
    fn new(g: &Geo) -> World {
        let rng = Cell::new(g.seed);
        let disk: Vec<u8> = (0..g.disk_size()).map(|_| xorshift(&rng) as u8).collect();
        let mut parts = vec![
            Part { number: 1, start: 0, length: LEAD, ptype: guid::EFI, id: id(1) },
            Part { number: 2, start: g.t_start(), length: g.len_t, ptype: guid::BASIC_DATA, id: id(2) },
        ];
        for (i, (&(len, _, ty), &start)) in g.mids.iter().zip(g.cand_starts().iter()).enumerate() {
            parts.push(Part { number: 3 + i as u32, start, length: len, ptype: ty, id: id(3 + i as u8) });
        }
        parts.push(Part {
            number: g.donor_num(),
            start: g.d_start(),
            length: g.len_d,
            ptype: guid::BASIC_DATA,
            id: id(g.donor_num() as u8),
        });
        let mut disk = disk;
        if g.ntfs {
            for p in &parts {
                // every data partition carries a readable NTFS volume (the EFI has
                // none): BPB, a clean $Volume record and a $Bitmap record whose data
                // sits in the volume's last cluster — the engine reads it straight
                // off the disk once the volume is locked + dismounted
                if p.number != 1 && Geo::has_image(g.vol_len(p.number, p.length)) {
                    let vol = g.vol_len(p.number, p.length);
                    let bm = Geo::bitmap_of(vol);
                    let run = bm.len().div_ceil((Geo::SS * Geo::SPC) as usize) as u64;
                    let img = ntfs::test_image(Geo::SS, Geo::SPC, vol / Geo::SS, &bm, &[(vol / Geo::SS / Geo::SPC - run, run)], false);
                    disk[p.start as usize..p.start as usize + img.len()].copy_from_slice(&img);
                }
                // NTFS signature + the hidden-sectors field (u32 LBA at 0x1C) on both
                // boot-sector copies, like a real volume's
                for b in [0u64, p.length - Geo::SS] {
                    let s = &mut disk[(p.start + b) as usize..];
                    s[3..11].copy_from_slice(b"NTFS    ");
                    s[0x1C..0x20].copy_from_slice(&((p.start / Geo::SS) as u32).to_le_bytes());
                }
            }
        }
        let mut orig_data = HashMap::new();
        for p in &parts {
            orig_data.insert(p.id, disk[p.start as usize..(p.start + p.length) as usize].to_vec());
        }
        let layout = Layout {
            disk_guid: id(0),
            usable_start: 0,
            usable_end: g.disk_size(),
            parts: parts.clone(),
        };
        let p = alloc::plan(&layout, g.donor_num(), 2, g.size, g.winre);
        assert!(p.ok(), "fixture geometry must always plan: {:?}", p.checks);
        let expected_steps = p.steps;
        assert!(!expected_steps.is_empty());
        assert_eq!(p.free, g.free(), "plan.free");
        // every candidate's shift is a whole MiB and matches the model; a
        // zero-shift candidate gets no move step at all
        for (i, num) in g.cand_nums().iter().enumerate() {
            let s = g.shift(i);
            assert_eq!(s % MIB, 0);
            let step_shift = expected_steps.iter().find_map(|st| match st {
                Step::Move { num: n, from, to, .. } if n == num => Some(to - from),
                _ => None,
            });
            assert_eq!(step_shift.unwrap_or(0), s, "candidate #{num} shift");
        }
        let fault = Fault { budget: Rc::new(Cell::new(None)), rng: Rc::new(Cell::new(g.seed ^ 0x9e37)) };
        World {
            dev: MemDev { ss: Geo::SS, data: RefCell::new(disk.clone()), layout: Rc::new(RefCell::new(layout)), fault },
            journal: Rc::new(RefCell::new(None)),
            winre_on: Rc::new(Cell::new(true)),
            geo: g.clone(),
            orig_disk: disk,
            orig_parts: parts,
            orig_data,
            expected_steps,
        }
    }

    fn layout(&self) -> Layout {
        self.dev.layout.borrow().clone()
    }

    fn part(&self, num: u32) -> Part {
        self.layout().parts.iter().find(|p| p.number == num).unwrap().clone()
    }

    /// The plan's final position/length for each partition.
    fn final_part(&self, num: u32) -> (u64, u64) {
        let g = &self.geo;
        match num {
            1 => (0, LEAD),
            2 => (g.t_start(), g.len_t + g.size),
            n if n == g.donor_num() => (g.d_start() + g.donor_shift(), g.len_d - g.donor_shift()),
            n => {
                let i = (n - 3) as usize;
                (g.cand_starts()[i] + g.shift(i), g.mids[i].0)
            }
        }
    }

    fn done(&self) -> bool {
        if self.journal.borrow().is_some() {
            return false;
        }
        let l = self.layout();
        for p in &l.parts {
            let ty = match p.number {
                1 => guid::EFI,
                2 => guid::BASIC_DATA,
                n if n == self.geo.donor_num() => guid::BASIC_DATA,
                n => self.geo.mids[(n - 3) as usize].2,
            };
            let (start, len) = self.final_part(p.number);
            if p.start != start || p.length != len || p.ptype != ty {
                return false;
            }
        }
        true
    }

    /// What the CLI does: resume if a journal exists, else plan + run.
    fn attempt(&self, budget: Option<u64>, chunks: Option<u64>) -> Result<(), String> {
        if self.done() {
            return Ok(());
        }
        let saved = self.journal.borrow().clone();
        let j = match saved {
            Some(t) => AllocJournal::from_text(&t).expect("journal must always parse"),
            None => alloc::plan(&self.layout(), self.geo.donor_num(), 2, self.geo.size, self.geo.winre).journal(DISK),
        };
        self.dev.fault.budget.set(budget);
        let mut store = MemAllocStore { text: self.journal.clone(), fault: self.dev.fault.clone() };
        let mut ops =
            MemOps { layout: self.dev.layout.clone(), winre_on: self.winre_on.clone(), fault: self.dev.fault.clone() };
        let r = alloc::run(&self.dev, &mut store, &mut ops, j, alloc::Crash { step: None, chunks }, &mut |_, _, _| {}, &mut |_, _, _| {});
        self.dev.fault.budget.set(None);
        r
    }

    fn snapshot(&self) -> (Vec<u8>, Vec<Part>, bool) {
        (self.dev.data.borrow().clone(), self.layout().parts, self.winre_on.get())
    }

    /// Blank what legitimately changes in a moved volume's two boot sectors: the
    /// hidden-sector fields (rewritten in finish) and the OEM IDs (masked from
    /// hide until finish).
    fn blank_boot(&self, v: &mut [u8], len: u64) {
        if self.geo.ntfs {
            v[3..11].fill(0);
            v[0x1C..0x20].fill(0);
            if len >= Geo::SS {
                let b = (len - Geo::SS) as usize;
                v[b + 3..b + 11].fill(0);
                v[b + 0x1C..b + 0x20].fill(0);
            }
        }
    }

    /// Partition bytes at `start`, boot-sector fields blanked (`blank_boot`).
    fn part_bytes(&self, start: u64, len: u64, from: &[u8]) -> Vec<u8> {
        let mut v = from[start as usize..(start + len) as usize].to_vec();
        self.blank_boot(&mut v, len);
        v
    }

    /// `len` bytes of partition `num`'s original data (boot-sector fields blanked).
    fn orig_bytes(&self, num: u32, len: u64) -> Vec<u8> {
        let p = self.orig_parts.iter().find(|p| p.number == num).unwrap();
        let orig = &self.orig_data[&p.id];
        let mut v = orig[..len as usize].to_vec();
        self.blank_boot(&mut v, len);
        v
    }

    /// The copy list the engine derives for partition `num`'s move of `len` bytes;
    /// None when the disk yields no bitmap (a full copy, which is also what a
    /// non-NTFS world does).
    fn move_ranges(&self, num: u32, len: u64) -> Option<Vec<(u64, u64)>> {
        if !self.geo.ntfs {
            return None;
        }
        let orig_len = self.orig_parts.iter().find(|p| p.number == num).unwrap().length;
        let vol = self.geo.vol_len(num, orig_len);
        if !Geo::has_image(vol) {
            return None;
        }
        let geom = NtfsGeom { bytes_per_sector: Geo::SS, cluster_size: Geo::SS * Geo::SPC, total_sectors: vol / Geo::SS };
        engine::ntfs_extents(&geom, &Geo::bitmap_of(vol), vol / Geo::SS / Geo::SPC, len, Geo::SS)
    }

    /// Partition `num`'s bytes at its destination once its move has run: the
    /// destination range is only ever written by this move's own pieces (donor
    /// slides into its own tail, in-betweens into already-vacated space), so
    /// uncopied ranges keep the pristine disk's bytes (hidden fields blanked).
    fn moved_bytes(&self, num: u32) -> Vec<u8> {
        let id = self.orig_parts.iter().find(|p| p.number == num).unwrap().id;
        let step = self.expected_steps.iter().find(|s| matches!(s, Step::Move { part, .. } if *part == id));
        let Some(Step::Move { from, to, length, .. }) = step else { unreachable!("#{num} has no move step") };
        let (from, to, length) = (*from, *to, *length);
        let mut v = self.orig_disk[to as usize..(to + length) as usize].to_vec();
        let ranges = self.move_ranges(num, length).unwrap_or_else(|| vec![(0, length)]);
        // every move masks its source's boot sectors before copying (this one's own,
        // or an earlier step's whose vacated range this destination reuses): one in
        // this destination range where no piece lands stays masked there
        let olds = self.expected_steps.iter().filter_map(|s| match s {
            Step::Move { from, length, .. } => Some([*from, *from + *length - Geo::SS]),
            _ => None,
        });
        for at in olds.flatten() {
            let rel = at.wrapping_sub(to);
            if at >= to && rel < length && !ranges.iter().any(|&(o, l)| o <= rel && rel < o + l) {
                let s = &mut v[rel as usize..rel as usize + Geo::SS as usize];
                if &s[3..11] == b"NTFS    " {
                    s[3..11].copy_from_slice(engine::MASKED_OEM);
                }
            }
        }
        for &(o, l) in &ranges {
            let (o, l) = (o as usize, l as usize);
            v[o..o + l].copy_from_slice(&self.orig_disk[from as usize + o..from as usize + o + l]);
        }
        self.blank_boot(&mut v, length);
        v
    }

    fn check(&self) {
        let g = &self.geo;
        let disk = self.dev.data.borrow();
        // 1. bytes outside [target end, donor old end) never change
        let lo = g.span_start() as usize;
        let hi = g.d_end() as usize;
        assert!(disk[..lo] == self.orig_disk[..lo], "bytes before the moved span changed");
        assert!(disk[hi..] == self.orig_disk[hi..], "bytes after the donor changed");

        let l = self.layout();
        // no two partitions overlap at any reachable state (right-to-left order
        // and shift_i - shift_{i+1} <= gap_i make this hold by construction)
        let mut sorted = l.parts.clone();
        sorted.sort_by_key(|p| p.start);
        for w in sorted.windows(2) {
            assert!(w[0].start + w[0].length <= w[1].start, "partitions #{} and #{} overlap", w[0].number, w[1].number);
        }
        let journal = self.journal.borrow().clone();
        let j = journal.as_deref().map(|t| AllocJournal::from_text(t).expect("journal parses"));

        // 2. the durable record: same steps, sane counters, bound to this disk
        if let Some(j) = &j {
            assert_eq!(j.disk_guid, id(0));
            assert_eq!(j.size, g.size);
            assert_eq!(j.steps, self.expected_steps, "durable steps changed");
            assert!(j.done <= j.steps.len());
            if let Some(inner) = &j.inner {
                let step = &j.steps[j.done];
                assert!(matches!(step, Step::Move { part, .. } if *part == inner.part_id), "inner on a non-move step");
            }
        }

        // 3. every partition that is not MOVING is whole at its current position;
        //    a MOVING one is tracked by an embedded inner journal
        let mut moving: Vec<&Part> = Vec::new();
        for p in &l.parts {
            if p.ptype == guid::MOVING {
                moving.push(p);
                continue;
            }
            let num = p.number;
            let orig = self.orig_parts.iter().find(|o| o.number == num).unwrap();
            let keep = p.length.min(orig.length);
            // a partition at a new start got there by a move: unused ranges keep
            // the destination's pre-move bytes, not the source's
            let expect = if p.start != orig.start {
                self.moved_bytes(num)[..keep as usize].to_vec()
            } else {
                self.orig_bytes(num, keep)
            };
            assert!(
                self.part_bytes(p.start, keep, &disk) == expect,
                "partition #{num} damaged at {} (+{} bytes)",
                p.start,
                keep
            );
        }
        assert!(moving.len() <= 1, "two partitions MOVING at once");
        if let Some(p) = moving.first() {
            let j = j.expect("MOVING without a journal");
            let inner = j.inner.as_ref().expect("MOVING without an embedded journal — resume would refuse");
            assert_eq!(inner.part_id, p.id);
            assert_eq!(inner.disk_guid, id(0));
            let orig_len = self.orig_parts.iter().find(|o| o.number == p.number).unwrap().length;
            let len = inner.length;
            // the copy list the journal carries is exactly the one the raw disk's
            // bitmap yields — past Hide it is never re-derived
            assert_eq!(inner.extents, self.move_ranges(p.number, len), "inner extents differ");
            // `done` counts into the piece sequence (a sparse copy's list may skip
            // the volume's free space); it must sit on a piece boundary
            let pieces = inner.pieces();
            let mut acc = 0u64;
            let mut i = 0;
            while i < pieces.len() && acc < inner.done {
                acc += pieces[i].1;
                i += 1;
            }
            assert_eq!(acc, inner.done, "inner done not on a piece boundary");
            let at_new = self.part_bytes(inner.new_start, len, &disk);
            let at_old = self.part_bytes(inner.old_start, len, &disk);
            // the source prefix is the moved partition's own original data
            let orig = self.orig_bytes(p.number, len.min(orig_len));
            let sl = |&(o, l): &(u64, u64)| o as usize..(o + l) as usize;
            if matches!(inner.phase, Phase::Copy | Phase::Finish) {
                for p in &pieces[..i] {
                    assert!(at_new[sl(p)] == orig[sl(p)], "journal says copied but destination differs at {p:?}");
                }
            }
            if matches!(inner.phase, Phase::Hide | Phase::Copy) {
                for p in &pieces[i..] {
                    assert!(at_old[sl(p)] == orig[sl(p)], "uncopied source damaged at {p:?}");
                }
            }
            // hide and finish are a single GPT write each: while MOVING the entry
            // still points at the old start
            assert_eq!(p.start, inner.old_start);
            assert_eq!(p.length, len);
        }

        // 4. resize sanity: donor and target lengths only ever hold the
        //    pre- or post-resize values (resize_step's idempotence relies on it);
        //    in-betweens never change length
        let dlen = self.part(g.donor_num()).length;
        assert!(dlen == g.len_d || dlen == g.len_d - g.donor_shift(), "donor length {dlen}");
        let tlen = self.part(2).length;
        assert!(tlen == g.len_t || tlen == g.len_t + g.size, "target length {tlen}");
        for (i, &(len, _, _)) in g.mids.iter().enumerate() {
            assert_eq!(self.part(3 + i as u32).length, len);
        }

        // 5. when finished, everything is exactly where the plan wanted it
        if self.done() {
            for p in &l.parts {
                let num = p.number;
                let (_, len) = self.final_part(num);
                let orig = self.orig_parts.iter().find(|o| o.number == num).unwrap();
                let keep = len.min(orig.length);
                let expect = if p.start != orig.start { self.moved_bytes(num)[..keep as usize].to_vec() } else { self.orig_bytes(num, keep) };
                assert!(self.part_bytes(p.start, keep, &disk) == expect, "#{num} content wrong");
                if g.ntfs {
                    // the fix must have landed where the sector is the partition's own:
                    // offset 0 always; the last sector only while it is inside the
                    // partition's own data (an extended target's new tail is absorbed
                    // foreign bytes and may carry a stale signature)
                    let orig_len = self.orig_parts.iter().find(|o| o.number == num).unwrap().length;
                    let mut at = vec![0u64];
                    if p.length <= orig_len {
                        at.push(p.length - Geo::SS);
                    }
                    for b in at {
                        let s = &disk[(p.start + b) as usize..];
                        if &s[3..11] == b"NTFS    " {
                            let lba = u32::from_le_bytes(s[0x1C..0x20].try_into().unwrap());
                            assert_eq!(lba, (p.start / Geo::SS) as u32, "#{num} hidden sectors not fixed");
                        }
                    }
                }
            }
            // a bracketed WinRE is re-enabled; one that never moved was never touched
            assert!(self.winre_on.get(), "WinRE left disabled");
        }
    }
}

#[derive(Clone, Debug)]
enum T {
    /// run / resume, crashing after `budget` device+journal+ops operations;
    /// `chunks` additionally crashes every move's copy loop after N chunks
    Crash { budget: u64, chunks: Option<u64>, seed: u64 },
    /// run / resume to completion
    Run,
    /// resume with a tampered journal (0 = wrong disk GUID, 1 = done overflow,
    /// 2 = a pending resize/move step's partition GUID); must refuse without
    /// touching the disk; the real file is restored afterwards
    BogusResume { which: u8 },
    /// replan on the current (possibly mid-operation) layout; must not panic
    RePlan,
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
        // gaps: whole MiB, or sector-aligned but non-MiB (a sub-MiB tail of a
        // gap cannot be used: shifts must stay MiB-aligned)
        let gap = prop_oneof![(0u64..4).prop_map(|m| m * MIB), (0u64..12288).prop_map(|s| s * 512)];
        let mid = (1u64..8, gap.clone(), prop_oneof![Just(guid::RECOVERY), Just(guid::BASIC_DATA)]);
        (
            2u64..8,   // len_t, MiB
            1u64..6,   // size, MiB
            prop::collection::vec(mid, 0..=2),
            gap,       // the donor's gap
            1u64..9,   // donor headroom above size, MiB
            any::<u64>(), // WinRE selector
            any::<bool>(), // WinRE present?
            any::<bool>(), // NTFS signatures
            any::<u64>(),  // data seed
        )
            .prop_map(|(lt, size, mids, donor_gap, headroom, wsel, has_winre, ntfs, seed)| {
                let n = mids.len() as u32;
                RefState {
                    geo: Geo {
                        len_t: lt * MIB,
                        size: size * MIB,
                        mids: mids.into_iter().map(|(l, g, t)| (l * MIB, g, t)).collect(),
                        donor_gap,
                        len_d: (size + headroom) * MIB,
                        // any candidate — mid or donor — can be the live WinRE
                        winre: if has_winre { Some(3 + wsel as u32 % (n + 1)) } else { None },
                        ntfs,
                        seed,
                    },
                    finished: false,
                }
            })
            .boxed()
    }

    fn transitions(s: &RefState) -> BoxedStrategy<T> {
        if s.finished {
            return prop_oneof![Just(T::Run), Just(T::RePlan)].boxed();
        }
        prop_oneof![
            10 => (0u64..300, option::of(0u64..6), any::<u64>())
                .prop_map(|(budget, chunks, seed)| T::Crash { budget, chunks, seed }),
            2 => Just(T::Run),
            2 => (0u8..3).prop_map(|which| T::BogusResume { which }),
            1 => Just(T::RePlan),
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
                    // "simulated crash" is the engine's chunk-level crash switch
                    Err(e) => assert!(e == CRASH || e == engine::SIMULATED_CRASH, "unexpected failure: {e}"),
                }
            }
            T::Run => {
                w.attempt(None, None).expect("run without crashes must succeed");
                assert!(w.done());
            }
            T::BogusResume { which } => {
                let saved = w.journal.borrow().clone();
                if let Some(t) = saved {
                    let mut j = AllocJournal::from_text(&t).unwrap();
                    match which {
                        0 => j.disk_guid = id(99),
                        1 => j.done = j.steps.len() + 1,
                        _ => {
                            // break the partition GUID of the next mutating step
                            match j.steps[j.done..]
                                .iter_mut()
                                .find(|s| matches!(s, Step::Shrink { .. } | Step::Move { .. } | Step::Extend { .. }))
                            {
                                Some(s) => match s {
                                    Step::Shrink { part, .. } | Step::Move { part, .. } | Step::Extend { part, .. } => {
                                        *part = id(99)
                                    }
                                    _ => unreachable!(),
                                },
                                None => return w, // only WinRE steps left: nothing to tamper
                            }
                        }
                    }
                    let before = w.snapshot();
                    let mut store = MemAllocStore { text: w.journal.clone(), fault: w.dev.fault.clone() };
                    let mut ops = MemOps {
                        layout: w.dev.layout.clone(),
                        winre_on: w.winre_on.clone(),
                        fault: w.dev.fault.clone(),
                    };
                    let r = alloc::run(
                        &w.dev,
                        &mut store,
                        &mut ops,
                        j,
                        alloc::Crash { step: None, chunks: None },
                        &mut |_, _, _| {},
                        &mut |_, _, _| {},
                    );
                    assert!(r.is_err(), "tampered journal must be rejected");
                    assert_eq!(w.snapshot(), before, "rejected resume touched the disk");
                    // the real file was never touched by the tampering attempt;
                    // (a real resume would have rewritten the same text anyway)
                    *w.journal.borrow_mut() = Some(t);
                }
            }
            T::RePlan => {
                // mid-operation the on-disk state is strange (shrunk donor, MOVING
                // types); planning over it must at least not panic. The CLI refuses
                // earlier on journal-file-exists, which this level does not model.
                let _ = alloc::plan(&w.layout(), w.geo.donor_num(), 2, w.geo.size, w.geo.winre);
            }
        }
        w
    }

    fn check_invariants(w: &World, _r: &RefState) {
        w.check();
    }

    /// Liveness: whatever happened before, one clean run finishes the composite.
    fn teardown(w: World, _r: RefState) {
        w.attempt(None, None).expect("final run must succeed");
        assert!(w.done());
        w.check();
    }
}

prop_state_machine! {
    #![proptest_config(ProptestConfig { cases: 400, failure_persistence: None, ..ProptestConfig::default() })]
    #[test]
    fn alloc_crash_resume_state_machine(sequential 1..20 => World);
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 300, failure_persistence: None, ..ProptestConfig::default() })]

    /// The composite journal text round-trips through any legal state.
    #[test]
    fn alloc_journal_text_roundtrip(
        lt in 2u64..8, size in 1u64..5, headroom in 1u64..6,
        g0 in 0u64..4, len_x in 1u64..8, donor_gap in 0u64..4,
        xtype in prop_oneof![Just(guid::RECOVERY), Just(guid::BASIC_DATA)],
        winre in any::<bool>(), done_frac in 0usize..=100, inner in any::<bool>(),
    ) {
        let g = Geo {
            len_t: lt * MIB, size: size * MIB,
            mids: vec![(len_x * MIB, g0 * MIB, xtype)],
            donor_gap: donor_gap * MIB,
            len_d: (size + headroom) * MIB,
            winre: winre.then_some(3), ntfs: false, seed: 1,
        };
        let w = World::new(&g);
        let mut j = alloc::plan(&w.layout(), g.donor_num(), 2, g.size, g.winre).journal(DISK);
        j.done = j.steps.len() * done_frac / 100;
        if inner
            && let Some(Step::Move { part, orig_type, from, to, length, .. }) = j.steps.get(j.done).cloned() {
                let extents = (inner && done_frac % 2 == 0).then(|| vec![(0, MIB.min(length))]);
                let total = extents.as_ref().map_or(length, |e| e.iter().map(|r| r.1).sum());
                j.inner = Some(partmove::engine::Journal {
                    disk: DISK, disk_guid: id(0), part_id: part, orig_type,
                    old_start: from, new_start: to, length, chunk: (to - from).min(MIB),
                    phase: Phase::Copy, done: total / 3,
                    extents,
                });
            }
        prop_assert_eq!(AllocJournal::from_text(&j.to_text()).unwrap().steps, j.steps);
    }
}
