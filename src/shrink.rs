//! The offline NTFS shrink planner (#13 stage B, design
//! docs/design/13-offline-ntfs-shrink.md section B step 2): given the
//! ntfsmap walk of a quiescent volume and its $Bitmap, decide which
//! allocated clusters at or past the new end move into the free space below
//! it, and what every touched attribute segment's runlist becomes at each
//! step.
//!
//! The plan is pure — nothing here touches a disk. `apply` replays it on an
//! in-memory map + bitmap, moving the cluster contents through a callback,
//! so tests can show the accounting (data kept, every run below the new end,
//! $Bitmap agreeing) before the engine replays it on disk.
//!
//! The order inside a plan keeps one record's steps adjacent: the engine
//! writes that record's new image from the record as it is then, once per
//! extent (spec/NtfsShrink.tla — the runlist a step carries is the segment's
//! whole one, so a stale snapshot can never be re-written).

use crate::ntfsmap::{self, Map, Run, Segment, AT_DATA, BAD_CLUS, MFT, MFT_MIRR};

/// One move of a contiguous allocated extent: `len` clusters at `lcn` (every
/// one of them at or past the new end, or the reserved cluster the new
/// backup boot sector takes) are copied to `dst` — free ranges below the
/// end, in VCN order, the extent splitting when no single free range holds
/// it. `new_runs` is the whole runlist the segment must hold after this
/// step: the record write splices it in place of the current one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    /// the MFT record holding the segment (where its write lands)
    pub rec: u64,
    /// the file's base record
    pub base: u64,
    /// attribute type (0x80 $DATA, 0xA0 $INDEX_ALLOCATION, ...)
    pub ty: u32,
    /// attribute name ($Bad, $I30, an ADS name); empty for the unnamed stream
    pub name: Vec<u16>,
    /// the segment's lowest VCN: (rec, ty, name, lowest_vcn) names the segment
    pub lowest_vcn: u64,
    /// the extent's first VCN inside the segment
    pub vcn: u64,
    /// the extent's cluster range [lcn, lcn + len), freed by the move
    pub lcn: u64,
    pub len: u64,
    /// destination ranges in VCN order, summing to len, every one < Plan::tail
    pub dst: Vec<(u64, u64)>,
    /// the segment's runlist after this step (the whole of it: a segment's
    /// runlist fits one record, so this is bounded by the record size)
    pub new_runs: Vec<Run>,
}

impl Step {
    /// The record is one $MFTMirr copies ($MFT, $MFTMirr, $LogFile, $Volume
    /// on a usual volume): the engine must write the mirror's copy with it
    /// (spec BugShrinkNoMirror).
    pub fn in_mirror(&self, map: &Map) -> bool {
        mirrored(map, self.rec)
    }
}

/// Whether $MFTMirr holds a copy of record `rec`: the records its data size
/// covers.
pub fn mirrored(map: &Map, rec: u64) -> bool {
    let mirr = ntfsmap::attr_segments(map, MFT_MIRR, AT_DATA, &[]);
    mirr.first().is_some_and(|s| rec < s.sizes.1 / map.geom.rec_size)
}

/// A whole-run move a boot-sector pointer must follow: $MFT's first run
/// (the boot sector's MFT LCN is its start) or $MFTMirr (its mirror LCN).
/// `dst` covers the run's whole length below the new end; `new_runs` is the
/// attribute's runlist afterwards — the record's write splices it in, and
/// its first run's LCN is what the boot sector's pointer takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootMove {
    /// destination ranges in VCN order, summing to the run's length
    pub dst: Vec<(u64, u64)>,
    /// the $DATA runlist after the move
    pub new_runs: Vec<Run>,
}

/// What `plan` decided: a move list the engine replays, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// the partition's new length in clusters
    pub new_clusters: u64,
    /// new_clusters - 1, which is also the NTFS cluster count afterwards:
    /// total sectors is the partition's sectors - 1 and the backup boot
    /// sector takes the last one, so cluster `tail` is the partial one past
    /// the volume. The plan frees it and no destination lands there
    pub tail: u64,
    /// the moves, in journal order; every step of one record is adjacent to
    /// the next
    pub steps: Vec<Step>,
    /// $MFTMirr's move, when its run reaches `tail`: journaled after
    /// `steps`, so its copy of records 0-3 already holds their final images
    /// when the pointer flips
    pub mirr_move: Option<BootMove>,
    /// $MFT's first run's move, when its start sits at or past `tail`:
    /// journaled last — record 0 is written at every place it can be read
    /// from (old slot, new slot, the mirror) before the boot sector's MFT
    /// LCN flips
    pub mft_move: Option<BootMove>,
    /// $BadClus:$Bad cut to `tail`, written in the finishing phase with the
    /// $Bitmap truncation: its hole spans the old volume and owns no
    /// cluster, so no step touches it, yet its size must name the new one
    pub bad_trim: Option<Trim>,
}

/// A segment's runlist and sizes cut at the new cluster count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trim {
    pub rec: u64,
    /// the attribute the write targets: $DATA named $Bad
    pub ty: u32,
    pub name: Vec<u16>,
    pub lowest_vcn: u64,
    pub new_runs: Vec<Run>,
    /// one past the last VCN: the new cluster count
    pub end_vcn: u64,
    /// (allocated, data, initialized) bytes
    pub sizes: (u64, u64, u64),
}

impl Plan {
    /// total clusters the plan moves
    pub fn moved(&self) -> u64 {
        self.steps.iter().map(|s| s.len).sum::<u64>()
            + self.mirr_move.iter().chain(&self.mft_move).flat_map(|m| m.dst.iter().map(|d| d.1)).sum::<u64>()
    }
}

use ntfsmap::bit;

/// Set bits of `b` in [from, to), a byte at a time where it can.
fn count_set(b: &[u8], from: u64, to: u64) -> u64 {
    let mut n = 0u64;
    let mut c = from;
    while c < to && !c.is_multiple_of(8) {
        n += bit(b, c) as u64;
        c += 1;
    }
    while c + 8 <= to {
        n += b.get((c / 8) as usize).map_or(0, |x| x.count_ones() as u64);
        c += 8;
    }
    while c < to {
        n += bit(b, c) as u64;
        c += 1;
    }
    n
}

fn set(b: &mut [u8], i: u64, v: bool) {
    let m = 1 << (i % 8);
    let x = &mut b[(i / 8) as usize];
    *x = if v { *x | m } else { *x & !m };
}

/// One piece of a segment's runlist once the runs are cut at the plan's two
/// boundaries: `tail` (the cluster the new backup boot sector needs) and the
/// new end.
#[derive(Debug, Clone, Copy)]
enum Piece {
    /// stays where it is: below every boundary, or a sparse run (it owns no
    /// cluster, so it cannot lie past the end)
    Keep(Run),
    /// moved by the segment's `ext`-th extent (in VCN order)
    Src { vcn: u64, lcn: u64, len: u64, ext: usize },
}

/// A contiguous allocated cluster range to move — one step's unit.
#[derive(Debug)]
struct Extent {
    /// the extent's first VCN inside the segment
    vcn: u64,
    /// [lcn, lcn + len): every cluster at `tail` or past the new end
    lcn: u64,
    len: u64,
    /// destination ranges in VCN order, filled by the first-fit pass
    dst: Vec<(u64, u64)>,
}

/// Add a move-source piece, merging it into the open extent when it
/// continues it — an LCN-adjacent source is VCN-adjacent too, because a
/// segment's runs tile its VCNs in order.
fn src(pieces: &mut Vec<Piece>, exts: &mut Vec<Extent>, vcn: u64, lcn: u64, len: u64) {
    if let Some(Piece::Src { lcn: l, len: n, ext, .. }) = pieces.last_mut()
        && *l + *n == lcn
    {
        *n += len;
        exts[*ext].len += len;
        return;
    }
    exts.push(Extent { vcn, lcn, len, dst: Vec::new() });
    pieces.push(Piece::Src { vcn, lcn, len, ext: exts.len() - 1 });
}

/// The runlist the segment's record must hold once `done` of its extents
/// have moved: done extents name their destinations, the rest still name
/// their sources. LCN-adjacent runs are coalesced the way NTFS writes them.
fn runs_with(pieces: &[Piece], exts: &[Extent], done: usize) -> Vec<Run> {
    let mut out: Vec<Run> = Vec::with_capacity(pieces.len());
    for p in pieces {
        match *p {
            Piece::Keep(r) => out.push(r),
            Piece::Src { vcn, lcn, len, ext } if ext >= done => out.push(Run { vcn, lcn: Some(lcn), len }),
            Piece::Src { vcn, ext, .. } => {
                let mut v = vcn;
                for &(d, n) in &exts[ext].dst {
                    out.push(Run { vcn: v, lcn: Some(d), len: n });
                    v += n;
                }
            }
        }
    }
    // the pieces tile the segment's VCNs, so joining on LCN adjacency is safe
    let mut i = 0;
    while i + 1 < out.len() {
        let join = match (out[i].lcn, out[i + 1].lcn) {
            (Some(a), Some(b)) => a + out[i].len == b,
            (None, None) => true,
            _ => false,
        };
        if join {
            out[i].len += out[i + 1].len;
            out.remove(i + 1);
        } else {
            i += 1;
        }
    }
    out
}

/// First-fit, low to high: the lowest free range that holds `len` whole,
/// else the extent splits across the lowest ranges.
fn alloc(free: &mut Vec<(u64, u64)>, len: u64) -> Option<Vec<(u64, u64)>> {
    if let Some(i) = free.iter().position(|&(_, n)| n >= len) {
        let (l, n) = free[i];
        if n == len {
            free.remove(i);
        } else {
            free[i] = (l + len, n - len);
        }
        return Some(vec![(l, len)]);
    }
    let mut out = Vec::new();
    let mut need = len;
    while need > 0 {
        let &(l, n) = free.first()?;
        let take = n.min(need);
        out.push((l, take));
        need -= take;
        if take == n {
            free.remove(0);
        } else {
            free[0] = (l + take, n - take);
        }
    }
    Some(out)
}

/// First-fit where the first range must hold `head` clusters: a boot-sector
/// pointer reads that much of what it names contiguously, before any
/// runlist can be consulted — record 0 of $MFT, and for $MFTMirr the whole
/// stream, so it is called with `head` = the run's length. A single range
/// still wins (the shortest runlist); else the head is the lowest range
/// that can hold it and the rest splits lowest-first.
fn alloc_head(free: &mut Vec<(u64, u64)>, len: u64, head: u64) -> Option<Vec<(u64, u64)>> {
    if let Some(i) = free.iter().position(|&(_, n)| n >= len) {
        let (l, n) = free[i];
        if n == len {
            free.remove(i);
        } else {
            free[i] = (l + len, n - len);
        }
        return Some(vec![(l, len)]);
    }
    let (l, n) = free.remove(free.iter().position(|&(_, n)| n >= head.min(len))?);
    let mut out = vec![(l, n)];
    let mut need = len - n;
    while need > 0 {
        let &(l, n) = free.first()?;
        let take = n.min(need);
        out.push((l, take));
        need -= take;
        if take == n {
            free.remove(0);
        } else {
            free[0] = (l + take, n - take);
        }
    }
    Some(out)
}

/// Plan the moves an offline shrink to `new` clusters takes. Err — nothing
/// planned, nothing written — when the target cannot work: the boot stub or
/// the new backup boot sector's cluster would be cut, a run that cannot move
/// (a multi-run or sparse $MFTMirr, an $MFT first run whose $DATA is split
/// over several records, a $BadClus bad cluster) reaches it, there is
/// no room below, or a runlist would outgrow its record.
pub fn plan(map: &Map, bitmap: &[u8], new: u64) -> Result<Plan, String> {
    let g = &map.geom;
    // `new` is the partition's length; the NTFS on it gets new - 1 clusters
    // (its last sector is the backup boot sector's). A cluster-aligned
    // partition already holds g.clusters + 1, so new == g.clusters is a
    // one-cluster shrink
    if new.saturating_sub(1) >= g.clusters {
        return Err(format!("a partition of {new} clusters holds no fewer than the volume's {} clusters", g.clusters));
    }
    // the primary boot sector and the 16-sector stub $Boot describes must
    // stay inside the volume; the new backup boot sector goes in the last
    // sector of the new end, so the end must also clear sector 0's cluster
    let boot_area = 8192u64.div_ceil(g.cluster);
    if new <= boot_area {
        return Err(format!("a volume of {new} clusters cuts into the boot sector area ({boot_area} clusters)"));
    }
    let tail = new - 1;
    if let Some(p) = ntfsmap::check(map, bitmap).first() {
        return Err(format!("the volume map is inconsistent: {p}"));
    }
    // the two moves a boot-sector pointer follows: $MFT's first run (the
    // pointer is its start, so only a whole-run move can lift it) and
    // $MFTMirr (moved whole — a mirror's place is not worth splitting).
    // Either move is planned when the run reaches `tail`; anything else of
    // $MFT's data moves as ordinary extents
    let covers_end = |r: &Run| r.lcn.is_some_and(|l| l + r.len > tail);
    let Some(first) = map.mft_runs.first() else {
        return Err("$MFT has no first run".into());
    };
    let Some(first_lcn) = first.lcn else {
        return Err("$MFT's first run is sparse".into());
    };
    let mft_moves = first_lcn >= tail;
    let mirr_segs: Vec<&Segment> = map.segments.iter().filter(|s| s.base == MFT_MIRR && s.ty == AT_DATA && s.name.is_empty()).collect();
    let mirr_moves = mirr_segs.iter().any(|s| s.runs.iter().any(covers_end));
    if mirr_moves {
        // one segment, one run, no hole: what the mirror's single write and
        // the pointer flip can cover atomically
        let runs: Vec<&Run> = mirr_segs.iter().flat_map(|s| s.runs.iter()).collect();
        if mirr_segs.len() != 1 || mirr_segs[0].lowest_vcn != 0 || runs.len() != 1 || runs[0].lcn.is_none() {
            return Err("$MFTMirr is not a single run; it cannot be moved".into());
        }
    }
    if mft_moves {
        // record 0's $DATA must carry the whole runlist: $MFT split over
        // extension records keeps its own first run fixed
        if map.segments.iter().filter(|s| s.base == MFT && s.ty == AT_DATA && s.name.is_empty()).count() != 1 {
            return Err("$MFT's $DATA spans several records; its first run cannot be moved".into());
        }
    }
    // $BadClus's $Bad stream: its real runs are the bad clusters themselves —
    // a bad cluster can neither move nor host the backup boot sector
    let bad_segs: Vec<&Segment> = map.segments.iter().filter(|s| ntfsmap::is_bad(s)).collect();
    for s in &bad_segs {
        if s.runs.iter().any(covers_end) {
            return Err(format!("$BadClus has a bad cluster at or past the reserved cluster {tail}; bad clusters cannot move"));
        }
    }
    // cut $Bad at `tail`; past it the stream holds only its hole
    let bad_trim = match bad_segs.as_slice() {
        [] => None,
        [s] if s.lowest_vcn == 0 => {
            let mut runs: Vec<Run> = s.runs.iter().filter(|r| r.vcn < tail).copied().collect();
            if let Some(r) = runs.last_mut() {
                r.len = r.len.min(tail - r.vcn);
            }
            let size = tail * g.cluster;
            Some(Trim { rec: s.rec, ty: s.ty, name: s.name.clone(), lowest_vcn: 0, new_runs: runs, end_vcn: tail, sizes: (size, size, s.sizes.2.min(size)) })
        }
        [s] => return Err(format!("$BadClus:$Bad's only segment starts at VCN {}, not 0", s.lowest_vcn)),
        _ => return Err("$BadClus:$Bad is split over several segments; v1 trims only a single one".into()),
    };

    // cut every segment's runs at the two boundaries. What stays: every
    // cluster below `tail` and every sparse run (sparse or compressed data
    // moves only in its real runs; a sparse run owns nothing). What moves:
    // the clusters at `tail` (the backup boot sector's home) and at or past
    // `new`.
    let mut segs: Vec<(Vec<Piece>, Vec<Extent>)> = Vec::with_capacity(map.segments.len());
    for s in &map.segments {
        let (mut pieces, mut exts) = (Vec::new(), Vec::new());
        // $MFTMirr moves whole or not at all; $MFT's first run joins the
        // ordinary cuts only while its start stays put
        let skip = (s.base == MFT_MIRR && s.ty == AT_DATA && s.name.is_empty() && mirr_moves)
            || (mft_moves && s.base == MFT && s.ty == AT_DATA && s.name.is_empty() && s.lowest_vcn == 0);
        for (ri, r) in s.runs.iter().enumerate() {
            let Some(l) = r.lcn else {
                pieces.push(Piece::Keep(*r));
                continue;
            };
            if skip && (s.base == MFT_MIRR || ri == 0) {
                pieces.push(Piece::Keep(*r));
                continue;
            }
            let end = l + r.len;
            let below = tail.min(end).saturating_sub(l);
            if below > 0 {
                pieces.push(Piece::Keep(Run { vcn: r.vcn, lcn: Some(l), len: below }));
            }
            if l <= tail && tail < end {
                src(&mut pieces, &mut exts, r.vcn + (tail - l), tail, 1);
            }
            if end > new {
                let a = l.max(new);
                src(&mut pieces, &mut exts, r.vcn + (a - l), a, end - a);
            }
        }
        segs.push((pieces, exts));
    }

    // the room check: every allocated cluster at or past `new`, plus the one
    // the new backup boot sector takes, must fit below the end (when `tail`
    // is free it is the one; when it is allocated it moves and takes a free
    // slot — either way the bill is `above + 1`)
    let above = count_set(bitmap, new, g.clusters);
    let free_below = new - count_set(bitmap, 0, new);
    if free_below < above + 1 {
        return Err(format!(
            "the volume cannot shrink to {new} clusters: {above} allocated clusters at or past it must move and the new backup boot sector takes one more, but only {free_below} clusters below it are free"
        ));
    }
    let mut free: Vec<(u64, u64)> = Vec::new();
    let mut c = 0u64;
    // whole bytes of one kind are stepped over at once
    let byte = |c: u64| bitmap.get((c / 8) as usize).copied();
    while c < tail {
        if bit(bitmap, c) {
            c += if c.is_multiple_of(8) && c + 8 <= tail && byte(c) == Some(0xFF) { 8 } else { 1 };
            continue;
        }
        let s = c;
        while c < tail && !bit(bitmap, c) {
            c += if c.is_multiple_of(8) && c + 8 <= tail && byte(c) == Some(0) { 8 } else { 1 };
        }
        free.push((s, c - s));
    }

    // step order: by record, so every record's steps are adjacent — its new
    // image is rebuilt from the record as it is then, once per extent
    let mut order: Vec<(usize, usize)> = segs.iter().enumerate().flat_map(|(si, (_, e))| (0..e.len()).map(move |ei| (si, ei))).collect();
    order.sort_by(|&(ai, ae), &(bi, be)| {
        let (a, b) = (&map.segments[ai], &map.segments[bi]);
        (a.rec, a.ty, &a.name, a.lowest_vcn, segs[ai].1[ae].vcn).cmp(&(b.rec, b.ty, &b.name, b.lowest_vcn, segs[bi].1[be].vcn))
    });
    for &(si, ei) in &order {
        let len = segs[si].1[ei].len;
        segs[si].1[ei].dst = alloc(&mut free, len).ok_or("fewer free clusters than the count check found")?;
    }

    let mut steps = Vec::with_capacity(order.len());
    let mut used: std::collections::HashMap<u64, u64> = map.records.iter().map(|r| (r.num, r.used)).collect();
    let mut prev: Option<(usize, u64)> = None;
    for &(si, ei) in &order {
        let s = &map.segments[si];
        let new_runs = runs_with(&segs[si].0, &segs[si].1, ei + 1);
        // the runlist must still fit the record: growing it pushes the end
        // marker into free space; moving the segment into an extension
        // record instead (attribute-list growth) is out of scope for v1.
        // The on-disk runlist may be longer than the canonical encoding, so
        // this errs on the refusing side
        let before = match prev {
            Some((p, n)) if p == si => n,
            _ => ntfsmap::encode_runs(&s.runs).len() as u64,
        };
        let now = ntfsmap::encode_runs(&new_runs).len() as u64;
        if now > before {
            let need = now.next_multiple_of(8) - before.next_multiple_of(8);
            let Some(u) = used.get_mut(&s.rec) else {
                return Err(format!("record {} holds an attribute segment but is not in the map", s.rec));
            };
            let room = g.rec_size.saturating_sub(*u);
            if need > room {
                return Err(format!("record {} cannot hold the grown runlist (+{need} bytes, {room} free): growing an attribute list is out of scope for v1", s.rec));
            }
            *u += need;
        }
        prev = Some((si, now));
        let e = &segs[si].1[ei];
        steps.push(Step {
            rec: s.rec,
            base: s.base,
            ty: s.ty,
            name: s.name.clone(),
            lowest_vcn: s.lowest_vcn,
            vcn: e.vcn,
            lcn: e.lcn,
            len: e.len,
            dst: e.dst.clone(),
            new_runs,
        });
    }

    // the pointer moves run last, mirror first: record 0's write then lands
    // in the mirror's new home, and the first run's copy carries record 1's
    // final image
    let fits = |used: &mut std::collections::HashMap<u64, u64>, rec: u64, before: &[Run], now: &[Run]| -> Result<(), String> {
        let (b, n) = (ntfsmap::encode_runs(before).len() as u64, ntfsmap::encode_runs(now).len() as u64);
        if n > b {
            let need = n.next_multiple_of(8) - b.next_multiple_of(8);
            let room = g.rec_size.saturating_sub(*used.get(&rec).unwrap_or(&0));
            if need > room {
                return Err(format!("record {rec} cannot hold the grown runlist (+{need} bytes, {room} free): growing an attribute list is out of scope"));
            }
            *used.get_mut(&rec).unwrap() += need;
        }
        Ok(())
    };
    let runs_of = |dst: &[(u64, u64)]| -> Vec<Run> {
        let mut v = 0;
        dst.iter()
            .map(|&(l, n)| {
                let r = Run { vcn: v, lcn: Some(l), len: n };
                v += n;
                r
            })
            .collect()
    };
    let mirr_move = if mirr_moves {
        let s = mirr_segs[0];
        // the recovery pointer reads the mirror as one stream: a split
        // destination would leave its tail unreachable without the MFT
        let dst = alloc_head(&mut free, s.runs[0].len, s.runs[0].len).ok_or_else(|| format!("$MFTMirr's new home must be one contiguous run; no free range of {} clusters sits below the end", s.runs[0].len))?;
        let new_runs = runs_of(&dst);
        fits(&mut used, s.rec, &s.runs, &new_runs)?;
        Some(BootMove { dst, new_runs })
    } else {
        None
    };
    let mft_move = if mft_moves {
        let seg0 = map.segments.iter().find(|s| s.base == MFT && s.ty == AT_DATA && s.name.is_empty()).unwrap();
        // the boot sector's MFT LCN finds record 0 by reading it whole at
        // that cluster: the first destination range must hold it
        let head = g.rec_size.div_ceil(g.cluster);
        let dst = alloc_head(&mut free, first.len, head).ok_or_else(|| format!("record 0 needs {head} contiguous free clusters below the end; the MFT's first run cannot move"))?;
        // record 0's write happens after every ordinary step: the runs
        // after the first are whatever the last $MFT step left them
        let rest = steps.iter().rev().find(|s| s.base == MFT && s.ty == AT_DATA && s.name.is_empty()).map_or(seg0.runs.clone(), |s| s.new_runs.clone());
        let mut new_runs = runs_of(&dst);
        new_runs.extend(rest.iter().filter(|r| r.vcn >= first.len).copied());
        coalesce(&mut new_runs);
        fits(&mut used, seg0.rec, &seg0.runs, &new_runs)?;
        Some(BootMove { dst, new_runs })
    } else {
        None
    };
    Ok(Plan { new_clusters: new, tail, steps, mirr_move, mft_move, bad_trim })
}

/// Join runs adjacent in both VCN and LCN, the way NTFS writes them.
fn coalesce(runs: &mut Vec<Run>) {
    let mut i = 0;
    while i + 1 < runs.len() {
        if runs[i].vcn + runs[i].len == runs[i + 1].vcn && runs[i].lcn.is_some_and(|l| l + runs[i].len == runs[i + 1].lcn.unwrap_or(u64::MAX)) {
            runs[i].len += runs[i + 1].len;
            runs.remove(i + 1);
        } else {
            i += 1;
        }
    }
}

/// Replay a plan on an in-memory map + bitmap — the simulation the tests use
/// to show the accounting before the engine replays it on disk. Per step, in
/// the spec's order: the extent's clusters are copied through
/// `mv(src, dst, len)`, the segment's runlist swaps to the step's, and the
/// bitmap bits move. At the end the map's geometry takes the new size and
/// $MFT's assembled runs follow their segments, so ntfsmap::check judges the
/// shrunk volume.
pub fn apply(map: &mut Map, bitmap: &mut [u8], plan: &Plan, mut mv: impl FnMut(u64, u64, u64)) -> Result<(), String> {
    for s in &plan.steps {
        // every check before any change: a refused step leaves the map and
        // bitmap as they were
        let Some(si) = map.segments.iter().position(|x| x.rec == s.rec && x.ty == s.ty && x.name == s.name && x.lowest_vcn == s.lowest_vcn) else {
            return Err(format!("record {} has no 0x{:x} segment at VCN {}", s.rec, s.ty, s.lowest_vcn));
        };
        // the segment maps the step's VCNs to its source right now — a stale
        // or replayed step (BugShrinkStaleImage) would copy someone else's
        // clusters
        let mut v = s.vcn;
        for r in map.segments[si].runs.iter().filter(|r| r.vcn < s.vcn + s.len && s.vcn < r.vcn + r.len) {
            let at = s.vcn.max(r.vcn);
            if at != v || r.lcn.map(|l| l + (at - r.vcn)) != Some(s.lcn + (at - s.vcn)) {
                return Err(format!("record {} does not map VCN {at} to cluster {}: the step is stale", s.rec, s.lcn + (at - s.vcn)));
            }
            v = (r.vcn + r.len).min(s.vcn + s.len);
        }
        if v != s.vcn + s.len {
            return Err(format!("record {} does not map VCNs {v}..{} of the step", s.rec, s.vcn + s.len));
        }
        let mut dsts = s.dst.clone();
        dsts.sort_unstable();
        if dsts.windows(2).any(|w| w[0].0 + w[0].1 > w[1].0) {
            return Err("the step's destinations overlap".into());
        }
        let mut off = 0u64;
        for &(d, n) in &s.dst {
            if d + n > plan.tail {
                return Err(format!("a destination reaches cluster {}, past the reserved {}", d + n, plan.tail));
            }
            if let Some(c) = (d..d + n).find(|&c| bit(bitmap, c)) {
                return Err(format!("destination cluster {c} is not free"));
            }
            if let Some(c) = (s.lcn + off..s.lcn + off + n).find(|&c| !bit(bitmap, c)) {
                return Err(format!("source cluster {c} is not allocated"));
            }
            off += n;
        }
        if off != s.len {
            return Err(format!("the step's destinations cover {off} of its {} clusters", s.len));
        }
        let mut off = 0u64;
        for &(d, n) in &s.dst {
            mv(s.lcn + off, d, n);
            for c in s.lcn + off..s.lcn + off + n {
                set(bitmap, c, false);
            }
            for c in d..d + n {
                set(bitmap, c, true);
            }
            off += n;
        }
        let seg = &mut map.segments[si];
        let before = ntfsmap::encode_runs(&seg.runs).len() as u64;
        seg.runs = s.new_runs.clone();
        // keep the record's byte count honest: the pairs area grew into the
        // free space plan() accounted for
        let after = ntfsmap::encode_runs(&seg.runs).len() as u64;
        if let Some(r) = map.records.iter_mut().find(|r| r.num == s.rec) {
            r.used += after.next_multiple_of(8).saturating_sub(before.next_multiple_of(8));
        }
    }
    // the pointer moves, mirror first: the run's clusters travel, its
    // record's runlist is spliced, then the boot sector's pointer follows
    for (base, bm) in [(MFT_MIRR, &plan.mirr_move), (MFT, &plan.mft_move)] {
        let Some(m) = bm else { continue };
        let si = map.segments.iter().position(|x| x.base == base && x.ty == AT_DATA && x.name.is_empty() && x.lowest_vcn == 0).unwrap();
        let src = map.segments[si].runs.iter().find(|r| r.vcn == 0).copied().unwrap().lcn.unwrap();
        let mut off = 0u64;
        for &(d, n) in &m.dst {
            mv(src + off, d, n);
            for c in src + off..src + off + n {
                set(bitmap, c, false);
            }
            for c in d..d + n {
                set(bitmap, c, true);
            }
            off += n;
        }
        let seg = &mut map.segments[si];
        let before = ntfsmap::encode_runs(&seg.runs).len() as u64;
        seg.runs = m.new_runs.clone();
        let after = ntfsmap::encode_runs(&seg.runs).len() as u64;
        if let Some(r) = map.records.iter_mut().find(|r| r.num == seg.rec) {
            r.used += after.next_multiple_of(8).saturating_sub(before.next_multiple_of(8));
        }
        let lcn = m.new_runs[0].lcn.unwrap();
        if base == MFT {
            map.geom.mft_lcn = lcn;
        } else {
            map.geom.mft_mirr_lcn = lcn;
        }
    }
    if let Some(t) = &plan.bad_trim {
        let Some(seg) = map.segments.iter_mut().find(|x| x.rec == t.rec && x.base == BAD_CLUS && x.ty == t.ty && x.name == t.name && x.lowest_vcn == t.lowest_vcn) else {
            return Err(format!("record {} has no $Bad segment to trim", t.rec));
        };
        (seg.runs, seg.end_vcn, seg.sizes) = (t.new_runs.clone(), t.end_vcn, t.sizes);
    }
    // the boot sector's total sectors: the partition's, less the backup's
    let spc = map.geom.cluster / map.geom.sector;
    map.geom.sectors = plan.new_clusters * spc - 1;
    map.geom.clusters = plan.tail;
    let mut mft: Vec<&Segment> = map.segments.iter().filter(|s| s.base == MFT && s.ty == AT_DATA && s.name.is_empty()).collect();
    mft.sort_by_key(|s| s.lowest_vcn);
    map.mft_runs = mft.iter().flat_map(|s| s.runs.iter().copied()).collect();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ntfsmap::testvol::*;
    use crate::ntfsmap::*;
    use std::collections::BTreeMap;

    fn seg(rec: u64, ty: u32, name: &str, runs: &[(u64, u64)]) -> Segment {
        let rs: Vec<Run> = {
            let mut v = 0;
            runs.iter()
                .map(|&(l, n)| {
                    let r = Run { vcn: v, lcn: Some(l), len: n };
                    v += n;
                    r
                })
                .collect()
        };
        let total = rs.iter().map(|r| r.len).sum::<u64>();
        Segment { rec, base: rec, ty, name: name.encode_utf16().collect(), flags: 0, lowest_vcn: 0, end_vcn: total, sizes: (total * 512, total * 512, total * 512), total: None, runs: rs }
    }

    /// a small consistent map over 512-byte clusters: the bitmap is the
    /// runs' union, every named record exists with `used` bytes in use
    fn hmap(clusters: u64, segs: Vec<Segment>, used: u64) -> (Map, Vec<u8>) {
        let mut bm = vec![0u8; clusters.div_ceil(8) as usize];
        let mut mft_runs = Vec::new();
        for s in &segs {
            for r in &s.runs {
                if let Some(l) = r.lcn {
                    crate::ntfsmap::testvol::set(&mut bm, l, r.len);
                }
            }
            if s.base == MFT && s.ty == AT_DATA && s.name.is_empty() {
                mft_runs.extend(s.runs.iter().copied());
            }
        }
        let mut records: Vec<Record> = segs
            .iter()
            .flat_map(|s| [s.rec, s.base])
            // check() wants the root folder
            .chain([ntfsmap::ROOT])
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .map(|num| {
                let flags = if num == ntfsmap::ROOT { REC_IN_USE | ntfsmap::REC_DIRECTORY } else { REC_IN_USE };
                Record { num, seq: 1, flags, base: num, base_seq: 0, used, names: vec![], list: vec![], attrs: vec![] }
            })
            .collect();
        records.sort_by_key(|r| r.num);
        let first = |base: u64| segs.iter().find(|s| s.base == base && s.ty == AT_DATA && s.name.is_empty()).and_then(|s| s.runs.first()).and_then(|r| r.lcn).unwrap_or(0);
        (
            Map {
                geom: Geom { sector: 512, cluster: 512, clusters, rec_size: 1024, mft_lcn: first(MFT), mft_mirr_lcn: first(MFT_MIRR), sectors: clusters },
                mft_records: 64,
                records,
                segments: segs,
                mft_runs,
                volume_info: Some((3, 1, 0)),
                problems: Vec::new(),
            },
            bm,
        )
    }

    /// the metadata records a plain volume carries, packed low
    fn base_segs() -> Vec<Segment> {
        vec![
            seg(BOOT, AT_DATA, "", &[(0, 16)]),
            seg(MFT_MIRR, AT_DATA, "", &[(16, 8)]),
            seg(MFT, AT_DATA, "", &[(24, 40)]),
            seg(LOG_FILE, AT_DATA, "", &[(64, 8)]),
            seg(BITMAP, AT_DATA, "", &[(72, 1)]),
        ]
    }

    fn reader(img: &[u8]) -> impl FnMut(u64, &mut [u8]) -> Result<(), String> + '_ {
        move |off: u64, buf: &mut [u8]| {
            let s = img.get(off as usize..off as usize + buf.len()).ok_or("read past the image")?;
            buf.copy_from_slice(s);
            Ok(())
        }
    }

    /// every attribute's bytes through its runs (sparse as zeros), for
    /// before/after comparison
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

    #[test]
    fn refuses_when_the_target_is_not_smaller() {
        let (m, bm) = hmap(512, base_segs(), 200);
        // a 512-cluster volume sits on a partition of 513: 512 is a
        // one-cluster shrink, 513 none
        let p = plan(&m, &bm, 512).unwrap();
        assert_eq!(p.tail, 511);
        assert!(plan(&m, &bm, 513).unwrap_err().contains("no fewer"));
        assert!(plan(&m, &bm, 600).unwrap_err().contains("no fewer"));
    }

    #[test]
    fn trims_badclus_and_the_geometry() {
        let bad = bad_name();
        let mut segs = base_segs();
        // a hole over the volume, one bad cluster at 300
        let mut b = seg(BAD_CLUS, AT_DATA, "$Bad", &[]);
        b.runs = vec![Run { vcn: 0, lcn: None, len: 300 }, Run { vcn: 300, lcn: Some(300), len: 1 }, Run { vcn: 301, lcn: None, len: 211 }];
        (b.end_vcn, b.sizes) = (512, (512 * 512, 512 * 512, 512 * 512));
        segs.push(b);
        let (mut m, mut bm) = hmap(512, segs, 200);
        let p = plan(&m, &bm, 400).unwrap();
        let t = p.bad_trim.clone().unwrap();
        assert_eq!(t.new_runs, vec![Run { vcn: 0, lcn: None, len: 300 }, Run { vcn: 300, lcn: Some(300), len: 1 }, Run { vcn: 301, lcn: None, len: 98 }]);
        assert_eq!((t.end_vcn, t.sizes), (399, (399 * 512, 399 * 512, 399 * 512)));
        apply(&mut m, &mut bm, &p, |_, _, _| {}).unwrap();
        assert_eq!((m.geom.sectors, m.geom.clusters), (399, 399));
        assert_eq!(attr_segments(&m, BAD_CLUS, AT_DATA, &bad)[0].end_vcn, 399);
        assert_eq!(check(&m, &bm), Vec::<String>::new());
    }

    #[test]
    fn refuses_into_the_boot_area() {
        let (m, bm) = hmap(512, base_segs(), 200);
        assert!(plan(&m, &bm, 16).unwrap_err().contains("boot sector area"));
    }

    #[test]
    fn a_pointer_move_keeps_its_bootstrap_contiguous() {
        // a range that holds the whole run wins, as `alloc` prefers
        let mut free = vec![(10, 1), (20, 6), (40, 8), (60, 30)];
        assert_eq!(alloc_head(&mut free, 10, 4), Some(vec![(60, 10)]));
        assert_eq!(free, vec![(10, 1), (20, 6), (40, 8), (70, 20)]);
        // none does: the head is the lowest range that can hold the
        // contiguous prefix, the rest splits lowest-first
        let mut free = vec![(10, 1), (20, 6), (40, 8), (60, 5)];
        assert_eq!(alloc_head(&mut free, 15, 4), Some(vec![(20, 6), (10, 1), (40, 8)]));
        // and when no range can hold the prefix there is no move
        let mut free = vec![(10, 1), (20, 1), (30, 1)];
        assert_eq!(alloc_head(&mut free, 5, 2), None);
        let mut free = vec![(10, 3), (20, 4)];
        assert_eq!(alloc_head(&mut free, 8, 8), None);
    }

    #[test]
    fn moves_the_mft_keeping_record_0_in_one_piece() {
        // the space below the end comes in fragments: the first range the
        // MFT's first run lands on must still hold record 0 (1 KiB on
        // 512 B = 2 clusters) — the boot sector's MFT LCN reads it whole
        let mut segs = base_segs();
        segs[2] = seg(MFT, AT_DATA, "", &[(400, 40)]);
        segs.push(seg(24, AT_DATA, "", &[(24, 40)])); // the old MFT home
        segs.push(seg(25, AT_DATA, "", &[(73, 4)])); // gap (77,1)
        segs.push(seg(26, AT_DATA, "", &[(78, 72)])); // gap (150,30)
        segs.push(seg(27, AT_DATA, "", &[(180, 20)])); // gap (200,20)
        segs.push(seg(28, AT_DATA, "", &[(220, 78)])); // filled to the end
        let (mut m, mut bm) = hmap(512, segs, 200);
        let p = plan(&m, &bm, 300).unwrap();
        let mv = p.mft_move.clone().unwrap();
        // no range holds 40 whole; the head is the lowest that holds the
        // record, the tail splits lowest-first
        assert_eq!(mv.dst, vec![(150, 30), (77, 1), (200, 9)]);
        apply(&mut m, &mut bm, &p, |_, _, _| {}).unwrap();
        assert_eq!(check(&m, &bm), Vec::<String>::new());
    }

    #[test]
    fn refuses_the_mft_move_when_no_range_holds_record_0() {
        let mut segs = base_segs();
        segs[2] = seg(MFT, AT_DATA, "", &[(400, 4)]);
        segs.push(seg(23, AT_DATA, "", &[(24, 40)])); // the old MFT home
        // one-cluster free gaps only: nothing holds a 2-cluster record
        for (i, at) in [73, 75, 77, 79, 81].into_iter().enumerate() {
            segs.push(seg(24 + i as u64, AT_DATA, "", &[(at, 1)]));
        }
        segs.push(seg(29, AT_DATA, "", &[(83, 217)]));
        let (m, bm) = hmap(512, segs, 200);
        let e = plan(&m, &bm, 300).unwrap_err();
        assert!(e.contains("contiguous"), "{e}");
    }

    #[test]
    fn moves_the_mirror_as_one_run() {
        // the recovery pointer reads the mirror without the MFT: its new
        // home must be a single run
        let mut segs = base_segs();
        segs[1] = seg(MFT_MIRR, AT_DATA, "", &[(400, 8)]);
        segs.push(seg(24, AT_DATA, "", &[(16, 8)])); // the old mirror home
        segs.push(seg(25, AT_DATA, "", &[(73, 4)])); // gap (77,3)
        segs.push(seg(26, AT_DATA, "", &[(80, 70)])); // gap (150,4)
        segs.push(seg(27, AT_DATA, "", &[(154, 46)])); // gap (200,30)
        segs.push(seg(28, AT_DATA, "", &[(230, 69)])); // filled to the end
        let (mut m, mut bm) = hmap(512, segs, 200);
        let p = plan(&m, &bm, 300).unwrap();
        let mv = p.mirr_move.clone().unwrap();
        assert_eq!(mv.dst, vec![(200, 8)]);
        apply(&mut m, &mut bm, &p, |_, _, _| {}).unwrap();
        assert_eq!(check(&m, &bm), Vec::<String>::new());
    }

    #[test]
    fn refuses_the_mirror_move_when_only_fragments_fit() {
        let mut segs = base_segs();
        segs[1] = seg(MFT_MIRR, AT_DATA, "", &[(400, 8)]);
        segs.push(seg(24, AT_DATA, "", &[(16, 8)]));
        segs.push(seg(25, AT_DATA, "", &[(73, 4)])); // gap (77,3)
        segs.push(seg(26, AT_DATA, "", &[(80, 70)])); // gap (150,4)
        segs.push(seg(27, AT_DATA, "", &[(154, 48)])); // gap (202,2)
        segs.push(seg(28, AT_DATA, "", &[(204, 95)])); // the last cluster's home
        let (m, bm) = hmap(512, segs, 200);
        let e = plan(&m, &bm, 300).unwrap_err();
        assert!(e.contains("contiguous"), "{e}");
    }

    #[test]
    fn moves_mfts_first_run_at_the_end() {
        // $MFT sits past the new end: the boot sector's pointer follows its
        // first run to free space below
        let mut segs = base_segs();
        segs[2] = seg(MFT, AT_DATA, "", &[(400, 40)]);
        let (mut m, mut bm) = hmap(512, segs, 200);
        let p = plan(&m, &bm, 300).unwrap();
        let mv = p.mft_move.clone().unwrap();
        assert_eq!(mv.new_runs[0], Run { vcn: 0, lcn: Some(mv.dst[0].0), len: mv.dst[0].1 });
        assert_eq!(mv.dst.iter().map(|d| d.1).sum::<u64>(), 40);
        apply(&mut m, &mut bm, &p, |_, _, _| {}).unwrap();
        assert_eq!(m.geom.mft_lcn, mv.new_runs[0].lcn.unwrap());
        assert_eq!(attr_segments(&m, MFT, AT_DATA, &[])[0].runs, mv.new_runs);
        assert_eq!(check(&m, &bm), Vec::<String>::new());
    }

    #[test]
    fn moves_mftmirr_at_the_end() {
        let mut segs = base_segs();
        segs[1] = seg(MFT_MIRR, AT_DATA, "", &[(400, 8)]);
        let (mut m, mut bm) = hmap(512, segs, 200);
        let p = plan(&m, &bm, 300).unwrap();
        let mv = p.mirr_move.clone().unwrap();
        assert_eq!(mv.dst.iter().map(|d| d.1).sum::<u64>(), 8);
        apply(&mut m, &mut bm, &p, |_, _, _| {}).unwrap();
        assert_eq!(m.geom.mft_mirr_lcn, mv.new_runs[0].lcn.unwrap());
        assert_eq!(check(&m, &bm), Vec::<String>::new());
    }

    #[test]
    fn splits_mfts_first_run_at_the_new_end() {
        // the pointer's target stays below, the run's tail moves like any
        // extent's
        let mut segs = base_segs();
        segs[2] = seg(MFT, AT_DATA, "", &[(280, 40)]);
        let (mut m, mut bm) = hmap(512, segs, 200);
        let p = plan(&m, &bm, 300).unwrap();
        assert!(p.mft_move.is_none());
        let s = p.steps.iter().find(|s| s.base == MFT).expect("the $MFT extent's step");
        assert_eq!((s.vcn, s.lcn, s.len), (19, 299, 21));
        apply(&mut m, &mut bm, &p, |_, _, _| {}).unwrap();
        assert_eq!(check(&m, &bm), Vec::<String>::new());
    }

    #[test]
    fn refuses_a_multi_run_mirror_that_blocks() {
        // the mirror's move is one write + one pointer flip: it must be a
        // single run to cover
        let mut segs = base_segs();
        segs[1] = seg(MFT_MIRR, AT_DATA, "", &[(400, 4), (420, 4)]);
        let (m, bm) = hmap(512, segs, 200);
        let e = plan(&m, &bm, 300).unwrap_err();
        assert!(e.contains("single run"), "{e}");
    }

    #[test]
    fn refuses_a_bad_cluster_past_the_end() {
        let mut segs = base_segs();
        segs.push(seg(BAD_CLUS, AT_DATA, "$Bad", &[(300, 4)]));
        let (m, bm) = hmap(512, segs, 200);
        let e = plan(&m, &bm, 200).unwrap_err();
        assert!(e.contains("$BadClus"), "{e}");
    }

    #[test]
    fn refuses_when_free_space_below_runs_out() {
        let mut segs = base_segs();
        segs.push(seg(24, AT_DATA, "", &[(200, 10)]));
        segs.push(seg(25, AT_DATA, "", &[(73, 27)])); // fills the space below
        let (m, bm) = hmap(512, segs, 200);
        let e = plan(&m, &bm, 100).unwrap_err();
        assert!(e.contains("cannot shrink"), "{e}");
    }

    #[test]
    fn splits_a_run_at_the_new_end() {
        let mut segs = base_segs();
        segs.push(seg(24, AT_DATA, "", &[(90, 20)]));
        let (m, bm) = hmap(512, segs, 200);
        let p = plan(&m, &bm, 100).unwrap();
        assert_eq!(p.steps.len(), 1);
        let s = &p.steps[0];
        // the reserved cluster 99 and the part past the end are one extent
        assert_eq!((s.lcn, s.len), (99, 11));
        assert_eq!(s.dst, vec![(73, 11)]);
        assert_eq!(s.new_runs, vec![Run { vcn: 0, lcn: Some(90), len: 9 }, Run { vcn: 9, lcn: Some(73), len: 11 }]);
    }

    #[test]
    fn splits_an_extent_across_free_ranges() {
        let mut segs = base_segs();
        segs.push(seg(24, AT_DATA, "", &[(200, 8)]));
        // leave only small free ranges below: 80..86 and 92..97
        segs.push(seg(25, AT_DATA, "", &[(73, 7)]));
        segs.push(seg(26, AT_DATA, "", &[(86, 6)]));
        segs.push(seg(27, AT_DATA, "", &[(97, 2)]));
        let (m, bm) = hmap(512, segs, 200);
        let p = plan(&m, &bm, 100).unwrap();
        assert_eq!(p.steps.len(), 1);
        let s = &p.steps[0];
        assert_eq!(s.dst, vec![(80, 6), (92, 2)]);
        assert_eq!(s.new_runs, vec![Run { vcn: 0, lcn: Some(80), len: 6 }, Run { vcn: 6, lcn: Some(92), len: 2 }]);
    }

    #[test]
    fn moves_the_reserved_cluster_for_the_backup_sector() {
        let mut segs = base_segs();
        segs.push(seg(24, AT_DATA, "", &[(98, 6)]));
        let (m, bm) = hmap(512, segs, 200);
        let p = plan(&m, &bm, 104).unwrap();
        // the only move is cluster 103 — the new last sector's home
        assert_eq!(p.steps.len(), 1);
        let s = &p.steps[0];
        assert_eq!((s.lcn, s.len), (103, 1));
        assert_eq!(s.dst, vec![(73, 1)]);
        assert_eq!(s.new_runs, vec![Run { vcn: 0, lcn: Some(98), len: 5 }, Run { vcn: 5, lcn: Some(73), len: 1 }]);
    }

    #[test]
    fn refuses_a_runlist_that_outgrows_its_record() {
        let mut segs = base_segs();
        segs.push(seg(24, AT_DATA, "", &[(200, 6)]));
        // scatter the space below into singles: the destination fragments
        // into six runs, and the record has 8 free bytes
        segs.push(seg(25, AT_DATA, "", &[(73, 1)]));
        segs.push(seg(26, AT_DATA, "", &[(75, 1)]));
        segs.push(seg(27, AT_DATA, "", &[(77, 1)]));
        segs.push(seg(28, AT_DATA, "", &[(79, 1)]));
        segs.push(seg(29, AT_DATA, "", &[(81, 1)]));
        segs.push(seg(30, AT_DATA, "", &[(83, 15)]));
        let (m, bm) = hmap(512, segs, 1020);
        let e = plan(&m, &bm, 100).unwrap_err();
        assert!(e.contains("attribute list"), "{e}");
    }

    #[test]
    fn one_segment_two_extents_is_two_steps() {
        let mut segs = base_segs();
        segs.push(seg(24, AT_DATA, "", &[(200, 4), (300, 4)]));
        let (m, bm) = hmap(512, segs, 200);
        let p = plan(&m, &bm, 100).unwrap();
        assert_eq!(p.steps.len(), 2);
        // the first step's runlist still names the second extent's source;
        // the second's names both destinations — coalesced, since they are
        // adjacent in both VCN and LCN
        assert_eq!(p.steps[0].new_runs, vec![Run { vcn: 0, lcn: Some(73), len: 4 }, Run { vcn: 4, lcn: Some(300), len: 4 }]);
        assert_eq!(p.steps[1].new_runs, vec![Run { vcn: 0, lcn: Some(73), len: 8 }]);
    }

    #[test]
    fn keeps_each_records_steps_adjacent() {
        let mut segs = base_segs();
        segs.push(seg(24, AT_DATA, "", &[(300, 4)]));
        segs.push(seg(25, AT_DATA, "", &[(200, 4), (304, 4)]));
        segs.push(seg(26, AT_DATA, "", &[(308, 4)]));
        let (m, bm) = hmap(512, segs, 200);
        let p = plan(&m, &bm, 100).unwrap();
        let mut seen: Vec<u64> = Vec::new();
        for s in &p.steps {
            if seen.last() != Some(&s.rec) {
                assert!(!seen.contains(&s.rec), "record {}'s steps are split", s.rec);
                seen.push(s.rec);
            }
        }
        assert_eq!(seen, vec![24, 25, 26]);
    }

    #[test]
    fn an_applied_plan_leaves_a_clean_smaller_volume() {
        let mut v = TVol {
            sector: 512,
            spc: 1,
            clusters: 2048,
            rec_size: 1024,
            mft: vec![(64, 128)],
            mft_split: false,
            mirr_at: None,
            bitmap_at: 40,
            log_at: 48,
            files: Vec::new(),
        };
        v.files = vec![
            TFile { name: "a.bin".into(), parent: ROOT, attrs: vec![TAttr { ty: AT_DATA, name: vec![], runs: vec![(Some(1900), 8), (Some(1800), 4)], split: vec![] }] },
            TFile { name: "t".into(), parent: ROOT, attrs: vec![TAttr { ty: AT_DATA, name: vec![], runs: vec![(Some(1790), 6)], split: vec![] }] },
        ];
        let (img, _) = v.build();
        let mut rd = reader(&img);
        let m = read_map(&mut rd, 512).unwrap();
        let bm = volume_bitmap(&mut rd, &m).unwrap();
        // 1795 is the reserved cluster: file t's run 1790..1796 covers it
        let p = plan(&m, &bm, 1796).unwrap();
        assert!(p.moved() > 0);
        let (mut m2, mut bm2, mut img2) = (m.clone(), bm.clone(), img.clone());
        apply(&mut m2, &mut bm2, &p, |s, d, n| img2.copy_within((s * 512) as usize..((s + n) * 512) as usize, (d * 512) as usize)).unwrap();
        assert_eq!(check(&m2, &bm2), Vec::<String>::new());
        for s in &m2.segments {
            for r in &s.runs {
                if let Some(l) = r.lcn {
                    assert!(l + r.len <= p.tail, "a run survives past the reserved cluster");
                }
            }
        }
        for c in p.tail..2048 {
            assert!(!bit(&bm2, c), "cluster {c} past the new end is still marked");
        }
        assert_eq!(contents(&m, &img, 512), contents(&m2, &img2, 512));
    }
}
