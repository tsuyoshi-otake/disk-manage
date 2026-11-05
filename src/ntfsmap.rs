//! The whole-volume NTFS map behind the offline shrink (#13 stage B): every
//! in-use MFT record, the runs of every non-resident attribute segment, and the
//! consistency check the shrink engine builds on — every run inside the
//! volume, no two runs sharing a cluster, the runs' union exactly $Bitmap,
//! $MFT:$BITMAP matching the records' in-use flags, each attribute's segments
//! tiling its VCN range, attribute lists and extension records pointing at
//! each other.
//!
//! Read off a quiescent volume (locked + dismounted, or not mounted at all).
//! Read-only and Win32-free: `read(off, buf)` fills partition-relative bytes in
//! whole sectors, so the same code walks a VHDX, a raw disk and the in-memory
//! test volumes. Written from the public description of the on-disk format
//! only (docs/design/13-offline-ntfs-shrink.md, decision 1). Anything the walk
//! does not fully understand is an error, never a guess: the shrink must not
//! move a cluster it cannot account for.

use crate::alloc::{Check, Status};
use crate::bitlocker;
use crate::clone::NtfsGeom;
use crate::ntfs::{Read, le, read_bytes, sle};

/// Record numbers of the metadata files the map names.
pub const MFT: u64 = 0;
pub const MFT_MIRR: u64 = 1;
pub const LOG_FILE: u64 = 2;
pub const VOLUME: u64 = 3;
pub const ROOT: u64 = 5;
pub const BITMAP: u64 = 6;
pub const BOOT: u64 = 7;
pub const BAD_CLUS: u64 = 8;
/// 12..16 are reserved, 16..24 are kept for $MFT's own extension records: the
/// MFT bitmap may mark them in use whatever the records say.
const RESERVED: std::ops::Range<u64> = 12..24;

pub const AT_ATTRIBUTE_LIST: u32 = 0x20;
pub const AT_FILE_NAME: u32 = 0x30;
pub const AT_VOLUME_INFORMATION: u32 = 0x70;
pub const AT_DATA: u32 = 0x80;
pub const AT_INDEX_ALLOCATION: u32 = 0xA0;
pub const AT_BITMAP: u32 = 0xB0;
pub const AT_END: u32 = 0xFFFF_FFFF;

pub const REC_IN_USE: u16 = 1;
pub const REC_DIRECTORY: u16 = 2;

/// $VOLUME_INFORMATION flags that mean work is pending on the volume: dirty,
/// resize the log file, upgrade on mount, deleting the USN journal, repairing
/// object ids, chkdsk under way, modified by chkdsk (Windows wants to mount
/// it before anyone else writes). Any of them refuses an offline shrink.
pub const VOLUME_PENDING: u16 = 0x0001 | 0x0002 | 0x0004 | 0x0010 | 0x0020 | 0x4000 | 0x8000;
/// The $LogFile restart area flag a clean shut down leaves.
pub const LOG_CLEAN: u16 = 0x0002;
/// The restart area's empty client list.
pub const LOG_NO_CLIENT: u16 = 0xFFFF;
/// Attribute header flags: the compression unit mask and sparse.
pub const ATTR_COMPRESSED: u16 = 0x00FF;
pub const ATTR_SPARSE: u16 = 0x8000;
/// How many problems the walk and `check` list before they stop adding more.
pub const PROBLEM_LIMIT: usize = 50;

/// The record number in an MFT reference (the low 48 bits; the high 16 are the
/// sequence number).
pub fn ref_num(r: u64) -> u64 {
    r & 0x0000_FFFF_FFFF_FFFF
}

/// The sequence number in an MFT reference: which generation of the slot.
pub fn ref_seq(r: u64) -> u16 {
    (r >> 48) as u16
}

/// The boot sector facts the walk needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Geom {
    pub sector: u64,
    pub cluster: u64,
    pub clusters: u64,
    pub rec_size: u64,
    pub mft_lcn: u64,
    pub mft_mirr_lcn: u64,
    /// the boot sector's sector count; the backup boot sector is the one after
    pub sectors: u64,
}

impl Geom {
    pub fn parse(boot: &[u8]) -> Result<Geom, String> {
        let g = NtfsGeom::parse(boot).ok_or("not an NTFS boot sector")?;
        let cluster = g.cluster_size;
        // clusters per MFT record: positive is that many clusters, negative -v is 2^v bytes
        let rec_size = match boot[0x40] as i8 {
            v if v < 0 => 1u64.checked_shl(-(v as i32) as u32),
            v => (v as u64).checked_mul(cluster),
        }
        .filter(|r| r.is_power_of_two() && (1024..=4096).contains(r))
        .ok_or("unsupported MFT record size")?;
        let clusters = g.clusters();
        if clusters == 0 || clusters >= 1 << 48 {
            return Err("unsupported cluster count".into());
        }
        let (mft_lcn, mft_mirr_lcn) = (le(boot, 0x30, 8).unwrap_or(u64::MAX), le(boot, 0x38, 8).unwrap_or(u64::MAX));
        if mft_lcn >= clusters || mft_mirr_lcn >= clusters {
            return Err("the boot sector places the MFT or its mirror outside the volume".into());
        }
        Ok(Geom { sector: g.bytes_per_sector, cluster, clusters, rec_size, mft_lcn, mft_mirr_lcn, sectors: g.total_sectors })
    }
}

/// `len` clusters from `vcn`, stored at `lcn` — None for a sparse run, which
/// has no clusters behind it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Run {
    pub vcn: u64,
    pub lcn: Option<u64>,
    pub len: u64,
}

/// One non-resident attribute segment, as it sits in one MFT record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    /// the record holding it
    pub rec: u64,
    /// the file it belongs to (`rec` itself in a base record)
    pub base: u64,
    pub ty: u32,
    pub name: Vec<u16>,
    pub flags: u16,
    pub lowest_vcn: u64,
    /// one past the last VCN it maps
    pub end_vcn: u64,
    /// (allocated, data, initialized) bytes; only the VCN-0 segment carries them
    pub sizes: (u64, u64, u64),
    /// TotalAllocated (bytes really allocated), on a sparse or compressed VCN-0 segment
    pub total: Option<u64>,
    pub runs: Vec<Run>,
}

/// A $FILE_NAME of an in-use record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileName {
    pub parent: u64,
    /// 0 POSIX, 1 Win32, 2 DOS, 3 Win32 + DOS
    pub namespace: u8,
    pub name: Vec<u16>,
}

/// One $ATTRIBUTE_LIST entry: where (`rec`) the segment of `ty`/`name` that
/// starts at `lowest_vcn` lives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListEntry {
    pub ty: u32,
    pub name: Vec<u16>,
    pub lowest_vcn: u64,
    pub rec: u64,
    /// the sequence number the reference names
    pub seq: u16,
    pub instance: u16,
}

/// An in-use MFT record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub num: u64,
    pub seq: u16,
    pub flags: u16,
    /// the base record; its own number for a base record
    pub base: u64,
    /// the sequence number the base reference names (0 for a base record)
    pub base_seq: u16,
    /// bytes in use (header field 0x18): the attributes plus the end marker;
    /// the rest of the record is free space an attribute may grow into
    pub used: u64,
    pub names: Vec<FileName>,
    /// the $ATTRIBUTE_LIST entries, for a base record that has one
    pub list: Vec<ListEntry>,
    /// every attribute the record holds, as an attribute list would name it
    pub attrs: Vec<AttrKey>,
}

/// What identifies an attribute (segment) in its record — what an
/// $ATTRIBUTE_LIST entry must match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttrKey {
    pub ty: u32,
    pub name: Vec<u16>,
    pub lowest_vcn: u64,
    pub instance: u16,
}

/// What the walk found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Map {
    pub geom: Geom,
    /// records the MFT holds ($DATA size over the record size)
    pub mft_records: u64,
    pub records: Vec<Record>,
    pub segments: Vec<Segment>,
    /// $MFT's own $DATA, assembled across its segments
    pub mft_runs: Vec<Run>,
    /// $VOLUME_INFORMATION of $Volume: (major, minor, flags)
    pub volume_info: Option<(u8, u8, u16)>,
    /// inconsistencies the walk tolerated so it could go on; check() adds more
    pub problems: Vec<String>,
}

/// The records' attributes as the walk sees them. `value` borrows the record.
struct Attr<'a> {
    ty: u32,
    name: Vec<u16>,
    flags: u16,
    /// the attribute's instance number within its record (header 0x0E)
    instance: u16,
    body: Body<'a>,
}

enum Body<'a> {
    Resident(&'a [u8]),
    NonResident { lowest_vcn: u64, end_vcn: u64, sizes: (u64, u64, u64), total: Option<u64>, runs: Vec<Run> },
}

/// Undo the multi-sector protection of one `magic` record (FILE, RSTR) in
/// place. Ok(false) when the buffer does not start with `magic`; Err when it
/// does but its update sequence array is malformed or a 512-byte stride does
/// not end in the sequence number — a torn write.
pub fn fixup(rec: &mut [u8], magic: &[u8; 4]) -> Result<bool, String> {
    if rec.len() < 512 || &rec[..4] != magic {
        return Ok(false);
    }
    let (off, cnt) = (le(rec, 4, 2).unwrap_or(0) as usize, le(rec, 6, 2).unwrap_or(0) as usize);
    if !rec.len().is_multiple_of(512) || cnt < 2 || cnt - 1 != rec.len() / 512 || off < 8 || !off.is_multiple_of(2) || off + 2 * cnt > 510 {
        return Err("malformed update sequence array".into());
    }
    let usn = [rec[off], rec[off + 1]];
    for i in 1..cnt {
        if rec[i * 512 - 2..i * 512] != usn {
            return Err("torn record (a 512-byte stride does not end in the update sequence number)".into());
        }
    }
    for i in 1..cnt {
        let saved = [rec[off + 2 * i], rec[off + 2 * i + 1]];
        rec[i * 512 - 2..i * 512].copy_from_slice(&saved);
    }
    Ok(true)
}

fn utf16(b: &[u8]) -> Vec<u16> {
    b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect()
}

/// A name for messages and the JSON view.
pub fn name_str(n: &[u16]) -> String {
    String::from_utf16_lossy(n)
}

/// Decode mapping pairs that start at `vcn`: (runs, the VCN one past the
/// last). Lengths are signed as Windows reads them, so
/// one with its top bit set is refused, and nonzero; LCN deltas are signed and relative
/// to the previous run that has an LCN (a sparse run carries none). A run with
/// clusters must lie inside [0, clusters).
pub fn decode_runs(b: &[u8], mut vcn: u64, clusters: u64) -> Result<(Vec<Run>, u64), String> {
    let mut runs = Vec::new();
    let (mut pos, mut lcn) = (0usize, 0i64);
    loop {
        let h = *b.get(pos).ok_or("mapping pairs run past the attribute")? as usize;
        if h == 0 {
            return Ok((runs, vcn));
        }
        let (ls, os) = (h & 0xF, h >> 4);
        if ls == 0 || ls > 8 || os > 8 {
            return Err(format!("mapping pair header 0x{h:02x}"));
        }
        let len = le(b, pos + 1, ls).ok_or("mapping pairs run past the attribute")?;
        // Windows reads the length signed: a top bit set is a negative length
        // (chkdsk: the attribute record is corrupt), never 128+ clusters
        if b[pos + ls] & 0x80 != 0 {
            return Err(format!("mapping pair length 0x{len:x} has its sign bit set"));
        }
        if len == 0 || len >= 1 << 48 {
            return Err(format!("mapping pair length {len}"));
        }
        let start = vcn;
        vcn = start.checked_add(len).ok_or("VCN overflow")?;
        let at = if os == 0 {
            None
        } else {
            let d = sle(b, pos + 1 + ls, os).ok_or("mapping pairs run past the attribute")?;
            lcn = lcn.checked_add(d).ok_or("LCN overflow")?;
            if lcn < 0 || (lcn as u64).checked_add(len).is_none_or(|e| e > clusters) {
                return Err(format!("a run at LCN {lcn} (+{len}) lies outside the volume's {clusters} clusters"));
            }
            Some(lcn as u64)
        };
        runs.push(Run { vcn: start, lcn: at, len });
        pos += 1 + ls + os;
    }
}

/// Mapping pairs for `runs` (contiguous VCNs; the first run's VCN is the
/// segment's lowest VCN and is not encoded), terminator included. Each field
/// takes the fewest bytes that hold it as a signed number, as NTFS writes
/// them: 128 clusters is `80 00`, since Windows reads `80` as -128.
pub fn encode_runs(runs: &[Run]) -> Vec<u8> {
    let ubytes = |v: u64| (64 - v.leading_zeros() + 1).div_ceil(8).max(1) as usize;
    let sbytes = |v: i64| (1..8usize).find(|&n| (-(1i64 << (8 * n - 1))..1i64 << (8 * n - 1)).contains(&v)).unwrap_or(8);
    let mut out = Vec::new();
    let mut prev = 0i64;
    for r in runs {
        let ls = ubytes(r.len);
        match r.lcn {
            None => {
                out.push(ls as u8);
                out.extend_from_slice(&r.len.to_le_bytes()[..ls]);
            }
            Some(l) => {
                let d = l as i64 - prev;
                prev = l as i64;
                let os = sbytes(d);
                out.push(((os << 4) | ls) as u8);
                out.extend_from_slice(&r.len.to_le_bytes()[..ls]);
                out.extend_from_slice(&d.to_le_bytes()[..os]);
            }
        }
    }
    out.push(0);
    out
}

/// The attributes of one fixed-up FILE record, up to the end marker. Every
/// length is bounds checked against the bytes the record says are in use.
fn parse_attrs(rec: &[u8], num: u64, clusters: u64) -> Result<Vec<Attr<'_>>, String> {
    let bad = |what: &str| format!("record {num}: {what}");
    let used = le(rec, 0x18, 4).map(|u| u as usize).filter(|&u| u <= rec.len()).ok_or_else(|| bad("bytes in use exceed the record"))?;
    let mut pos = le(rec, 0x14, 2).ok_or_else(|| bad("short header"))? as usize;
    let mut out = Vec::new();
    loop {
        if pos + 4 > used {
            return Err(bad("attributes run past the bytes in use"));
        }
        let ty = le(rec, pos, 4).unwrap() as u32;
        if ty == AT_END {
            return Ok(out);
        }
        let len = le(rec, pos + 4, 4).ok_or_else(|| bad("short attribute header"))? as usize;
        if len < 0x18 || !len.is_multiple_of(8) || pos + len > used {
            return Err(bad(&format!("attribute 0x{ty:x} has a malformed length {len}")));
        }
        let a = &rec[pos..pos + len];
        let (nlen, noff) = (a[9] as usize, le(a, 0x0A, 2).unwrap() as usize);
        let name = if nlen == 0 {
            Vec::new()
        } else {
            utf16(a.get(noff..noff + 2 * nlen).ok_or_else(|| bad(&format!("attribute 0x{ty:x}'s name runs past it")))?)
        };
        let flags = le(a, 0x0C, 2).unwrap() as u16;
        let body = match a[8] {
            0 => {
                let (vlen, voff) = (le(a, 0x10, 4).unwrap() as usize, le(a, 0x14, 2).unwrap() as usize);
                // the 24-byte header, then the name, then the value: a name or
                // value overlapping the header would read its fields as data
                // (and a name decides which stream an attribute is)
                if nlen > 0 && (noff < 0x18 || (vlen > 0 && noff + 2 * nlen > voff)) {
                    return Err(bad(&format!("attribute 0x{ty:x}'s name offset {noff}")));
                }
                if vlen > 0 && (!voff.is_multiple_of(8) || voff < 0x18) {
                    return Err(bad(&format!("attribute 0x{ty:x}'s value offset {voff}")));
                }
                Body::Resident(
                    voff.checked_add(vlen)
                        .and_then(|e| a.get(voff..e))
                        .ok_or_else(|| bad(&format!("attribute 0x{ty:x}'s value runs past it")))?,
                )
            }
            1 => {
                if len < 0x40 {
                    return Err(bad(&format!("non-resident attribute 0x{ty:x} is too short")));
                }
                let lowest = le(a, 0x10, 8).unwrap();
                let highest = le(a, 0x18, 8).unwrap() as i64;
                let moff = le(a, 0x20, 2).unwrap() as usize;
                // NTFS aligns the pairs to 8 bytes; shrink's record-room arithmetic relies on it
                if moff < 0x40 || moff >= len || !moff.is_multiple_of(8) {
                    return Err(bad(&format!("attribute 0x{ty:x}'s mapping pairs offset {moff}")));
                }
                let (runs, end) = decode_runs(&a[moff..], lowest, clusters).map_err(|e| bad(&format!("attribute 0x{ty:x}: {e}")))?;
                // highest VCN is inclusive: -1 for an empty attribute, which
                // only a VCN-0 header can be — a continuation maps something
                if highest < -1 || (highest + 1) as u64 != end || end < lowest || (lowest > 0 && end == lowest) {
                    return Err(bad(&format!("attribute 0x{ty:x} maps VCNs {lowest}..{end} but says it ends at {highest}")));
                }
                let sizes = (le(a, 0x28, 8).unwrap(), le(a, 0x30, 8).unwrap(), le(a, 0x38, 8).unwrap());
                // a sparse or compressed VCN-0 header carries TotalAllocated
                // (the clusters really allocated) in an extended header
                let total = if lowest == 0 && flags & (ATTR_SPARSE | ATTR_COMPRESSED) != 0 {
                    if len < 0x48 || moff < 0x48 {
                        return Err(bad(&format!("sparse or compressed attribute 0x{ty:x} lacks its total allocated size")));
                    }
                    Some(le(a, 0x40, 8).unwrap())
                } else {
                    None
                };
                // the name sits between the header and the mapping pairs
                let head = if total.is_some() { 0x48 } else { 0x40 };
                if nlen > 0 && (noff < head || noff + 2 * nlen > moff) {
                    return Err(bad(&format!("attribute 0x{ty:x}'s name offset {noff}")));
                }
                Body::NonResident { lowest_vcn: lowest, end_vcn: end, sizes, total, runs }
            }
            v => return Err(bad(&format!("attribute 0x{ty:x} has resident flag {v}"))),
        };
        out.push(Attr { ty, name, flags, instance: le(a, 0x0E, 2).unwrap() as u16, body });
        pos += len;
    }
}

/// $ATTRIBUTE_LIST entries.
fn list_entries(v: &[u8], num: u64) -> Result<Vec<ListEntry>, String> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < v.len() {
        let len = le(v, pos + 4, 2).ok_or_else(|| format!("record {num}: attribute list entry past its end"))? as usize;
        // entries are quadword aligned
        if len < 0x1A || !len.is_multiple_of(8) || pos + len > v.len() {
            return Err(format!("record {num}: attribute list entry of length {len}"));
        }
        let e = &v[pos..pos + len];
        let (nlen, noff) = (e[6] as usize, e[7] as usize);
        let name = if nlen == 0 {
            Vec::new()
        } else {
            utf16(e.get(noff..noff + 2 * nlen).ok_or_else(|| format!("record {num}: attribute list name past its entry"))?)
        };
        out.push(ListEntry {
            ty: le(e, 0, 4).unwrap() as u32,
            name,
            lowest_vcn: le(e, 8, 8).unwrap(),
            rec: ref_num(le(e, 0x10, 8).unwrap()),
            seq: ref_seq(le(e, 0x10, 8).unwrap()),
            instance: le(e, 0x18, 2).unwrap() as u16,
        });
        pos += len;
    }
    // sorted by type, a name's VCNs never descending, and no entry twice.
    // (type, name, VCN) alone repeats legitimately: each hard link is its own
    // $FILE_NAME at VCN 0, told apart by record and instance
    for w in out.windows(2) {
        let (a, b) = (&w[0], &w[1]);
        let same = a.ty == b.ty && a.name == b.name;
        if b.ty < a.ty || (same && b.lowest_vcn < a.lowest_vcn) {
            return Err(format!("record {num}: attribute list entries out of order (0x{:x} at VCN {} after 0x{:x} at VCN {})", b.ty, b.lowest_vcn, a.ty, a.lowest_vcn));
        }
    }
    let mut keys: Vec<_> = out.iter().map(|e| (e.ty, &e.name, e.lowest_vcn, e.rec, e.instance)).collect();
    keys.sort_unstable();
    if let Some(w) = keys.windows(2).find(|w| w[0] == w[1]) {
        return Err(format!("record {num}: attribute list names 0x{:x} at VCN {} in record {} twice", w[0].0, w[0].2, w[0].3));
    }
    Ok(out)
}

/// `buf.len()` bytes of a stream from byte `off`, through its runs (sparse
/// runs read as zeros). Err when the range runs past the runs.
fn read_runs(read: &mut Read<'_>, g: &Geom, runs: &[Run], off: u64, buf: &mut [u8]) -> Result<(), String> {
    let cs = g.cluster;
    let mut done = 0usize;
    while done < buf.len() {
        let at = off + done as u64;
        let vcn = at / cs;
        let r = runs
            .iter()
            .find(|r| r.vcn <= vcn && vcn < r.vcn + r.len)
            .ok_or_else(|| format!("byte {at} of the stream lies past its runs"))?;
        let end = r.vcn.checked_add(r.len).and_then(|v| v.checked_mul(cs)).ok_or_else(|| format!("a run of the stream ends past any byte offset (VCN {} + {})", r.vcn, r.len))?;
        let n = ((end - at) as usize).min(buf.len() - done);
        match r.lcn {
            Some(lcn) => read_bytes(read, lcn * cs + (at - r.vcn * cs), &mut buf[done..done + n], g.sector)?,
            None => buf[done..done + n].fill(0),
        }
        done += n;
    }
    Ok(())
}

/// The attribute's whole value: a resident value, or `max` bytes at most of a
/// non-resident one's data (its runs, up to the data size).
fn attr_value(read: &mut Read<'_>, g: &Geom, a: &Attr<'_>, max: u64) -> Result<Vec<u8>, String> {
    match &a.body {
        Body::Resident(v) => Ok(v[..v.len().min(max as usize)].to_vec()),
        Body::NonResident { lowest_vcn, sizes, runs, .. } => {
            if *lowest_vcn != 0 {
                return Err("the attribute's first segment is elsewhere".into());
            }
            let mut buf = vec![0u8; sizes.1.min(max) as usize];
            // past the initialized size NTFS reads zeros, whatever the clusters hold
            let ib = (sizes.2.min(buf.len() as u64)) as usize;
            read_runs(read, g, runs, 0, &mut buf[..ib])?;
            Ok(buf)
        }
    }
}

/// The attribute's entire value, refused past `max` bytes: for a value read
/// whole (an attribute list), a prefix would leave the rest unchecked.
fn whole_value(read: &mut Read<'_>, g: &Geom, a: &Attr<'_>, max: u64) -> Result<Vec<u8>, String> {
    let size = match &a.body {
        Body::Resident(v) => v.len() as u64,
        Body::NonResident { sizes, .. } => sizes.1,
    };
    if size > max {
        return Err(format!("attribute 0x{:x} holds {size} bytes, more than the {max} it may", a.ty));
    }
    attr_value(read, g, a, max)
}

pub fn bit(b: &[u8], i: u64) -> bool {
    b.get((i / 8) as usize).is_some_and(|x| x >> (i % 8) & 1 == 1)
}

/// Walk the whole MFT of the NTFS volume `read` serves. `sector` is the disk's
/// logical sector size; the boot sector must agree with it.
pub fn read_map(read: &mut Read<'_>, sector: u64) -> Result<Map, String> {
    let mut boot = vec![0u8; sector.max(512) as usize];
    read(0, &mut boot)?;
    let geom = Geom::parse(&boot)?;
    if geom.sector != sector {
        return Err(format!("the boot sector says {}-byte sectors, the disk has {sector}", geom.sector));
    }
    let (rs, cs, clusters) = (geom.rec_size, geom.cluster, geom.clusters);
    let mut problems = Vec::new();

    // $MFT itself, from record 0 at the boot sector's MFT cluster: its VCN-0
    // $DATA segment is always in record 0, later ones in extension records its
    // attribute list names — each one already mapped by the runs before it
    let mut r0 = vec![0u8; rs as usize];
    read_bytes(read, geom.mft_lcn * cs, &mut r0, sector)?;
    if !fixup(&mut r0, b"FILE").map_err(|e| format!("$MFT record: {e}"))? || le(&r0, 0x16, 2).unwrap() as u16 & REC_IN_USE == 0 {
        return Err("the MFT's first record is not an in-use FILE record".into());
    }
    let a0 = parse_attrs(&r0, MFT, clusters)?;
    let unnamed = |a: &&Attr<'_>, ty: u32| a.ty == ty && a.name.is_empty();
    // one $DATA locates the MFT; with two, which runs to walk is a guess
    if a0.iter().filter(|a| unnamed(a, AT_DATA)).count() > 1 {
        return Err("$MFT's first record holds two $DATA attributes".into());
    }
    let Some(Body::NonResident { lowest_vcn: 0, end_vcn, sizes, runs, .. }) = a0.iter().find(|a| unnamed(a, AT_DATA)).map(|a| &a.body) else {
        return Err("$MFT has no non-resident $DATA starting at VCN 0".into());
    };
    // the boot sector names the live MFT: a stale record 0 there whose $DATA
    // starts elsewhere would have the walk read some other MFT
    if runs.first().and_then(|r| r.lcn) != Some(geom.mft_lcn) {
        return Err(format!("the boot sector puts the MFT at cluster {}, record 0's $DATA does not start there", geom.mft_lcn));
    }
    let (mut mft_runs, mut mft_end, mft_sizes) = (runs.clone(), *end_vcn, *sizes);
    let list0 = match a0.iter().find(|a| unnamed(a, AT_ATTRIBUTE_LIST)) {
        Some(a) => list_entries(&whole_value(read, &geom, a, 1 << 24)?, MFT)?,
        None => Vec::new(),
    };
    let mut ext: Vec<&ListEntry> = list0.iter().filter(|e| e.ty == AT_DATA && e.name.is_empty() && e.rec != MFT).collect();
    ext.sort_by_key(|e| e.lowest_vcn);
    for e in ext {
        let mut r = vec![0u8; rs as usize];
        read_runs(read, &geom, &mft_runs, e.rec * rs, &mut r).map_err(|err| format!("$MFT extension record {}: {err}", e.rec))?;
        if !fixup(&mut r, b"FILE").map_err(|err| format!("$MFT extension record {}: {err}", e.rec))? {
            return Err(format!("$MFT extension record {} is not a FILE record", e.rec));
        }
        let seg = parse_attrs(&r, e.rec, clusters)?.into_iter().find_map(|a| match a.body {
            Body::NonResident { lowest_vcn, end_vcn, runs, .. } if a.ty == AT_DATA && a.name.is_empty() && lowest_vcn == e.lowest_vcn => {
                Some((lowest_vcn, end_vcn, runs))
            }
            _ => None,
        });
        let Some((lo, end, runs)) = seg else {
            return Err(format!("$MFT extension record {} lacks the $DATA segment at VCN {}", e.rec, e.lowest_vcn));
        };
        if lo != mft_end {
            return Err(format!("$MFT's $DATA segments leave a gap at VCN {mft_end}"));
        }
        mft_runs.extend(runs);
        mft_end = end;
    }
    // the MFT is never sparse: a hole would let a damaged size make the walk
    // scan billions of zero records. Without one, every record is on disk
    if mft_runs.iter().any(|r| r.lcn.is_none()) {
        return Err("$MFT's $DATA has a hole".into());
    }
    // nor longer than the volume: a mapping that repeats a run could
    // otherwise make it (and the scan) arbitrarily long
    if mft_runs.iter().try_fold(0u64, |s, r| s.checked_add(r.len)).is_none_or(|n| n > clusters) {
        return Err("$MFT's $DATA maps more clusters than the volume has".into());
    }
    let (_, data_size, init) = mft_sizes;
    if !data_size.is_multiple_of(rs) || mft_end.checked_mul(cs).is_none_or(|b| b < data_size) || init > data_size {
        return Err(format!("$MFT's sizes do not fit its runs (data {data_size}, initialized {init}, {mft_end} clusters mapped)"));
    }
    let mft_records = data_size / rs;
    // records past the initialized size were never written: they read as free
    let readable = init / rs;
    // $MFT:$BITMAP may be split too: its later segments sit in the extension
    // records the list names, readable now that $DATA is whole
    // exactly one: which of two would say what is in use is a guess
    if a0.iter().filter(|a| unnamed(a, AT_BITMAP)).count() > 1 {
        return Err("$MFT's first record holds two $BITMAP attributes".into());
    }
    let mft_bitmap = match a0.iter().find(|a| unnamed(a, AT_BITMAP)) {
        Some(Attr { body: Body::NonResident { lowest_vcn: 0, end_vcn, sizes, runs, .. }, .. }) => {
            let (mut bruns, mut bend) = (runs.clone(), *end_vcn);
            let mut bext: Vec<&ListEntry> = list0.iter().filter(|e| e.ty == AT_BITMAP && e.name.is_empty() && e.rec != MFT).collect();
            bext.sort_by_key(|e| e.lowest_vcn);
            for e in bext {
                let mut r = vec![0u8; rs as usize];
                read_runs(read, &geom, &mft_runs, e.rec * rs, &mut r).map_err(|err| format!("$MFT extension record {}: {err}", e.rec))?;
                if !fixup(&mut r, b"FILE").map_err(|err| format!("$MFT extension record {}: {err}", e.rec))? {
                    return Err(format!("$MFT extension record {} is not a FILE record", e.rec));
                }
                let seg = parse_attrs(&r, e.rec, clusters)?.into_iter().find_map(|a| match a.body {
                    Body::NonResident { lowest_vcn, end_vcn, runs, .. } if a.ty == AT_BITMAP && a.name.is_empty() && lowest_vcn == e.lowest_vcn => Some((lowest_vcn, end_vcn, runs)),
                    _ => None,
                });
                let Some((lo, end, runs)) = seg else {
                    return Err(format!("$MFT extension record {} lacks the $BITMAP segment at VCN {}", e.rec, e.lowest_vcn));
                };
                if lo != bend {
                    return Err(format!("$MFT's $BITMAP segments leave a gap at VCN {bend}"));
                }
                bruns.extend(runs);
                bend = end;
            }
            let mut b = vec![0u8; sizes.1.min(mft_records.div_ceil(8)) as usize];
            // past the initialized size NTFS reads zeros, whatever the clusters hold
            let ib = (sizes.2.min(b.len() as u64)) as usize;
            read_runs(read, &geom, &bruns, 0, &mut b[..ib]).map_err(|e| format!("$MFT:$BITMAP: {e}"))?;
            b
        }
        Some(a @ Attr { body: Body::Resident(_), .. }) => attr_value(read, &geom, a, mft_records.div_ceil(8))?,
        Some(_) => return Err("$MFT's $BITMAP does not start in its first record".into()),
        None => return Err("$MFT has no $BITMAP in its first record".into()),
    };
    if (mft_bitmap.len() as u64) < mft_records.div_ceil(8) {
        return Err("$MFT:$BITMAP is shorter than the MFT".into());
    }

    let mut records = Vec::new();
    let mut segments = Vec::new();
    let mut volume_info = None;
    let per = ((1u64 << 20) / rs).max(1);
    let mut n = 0u64;
    while n < mft_records {
        let cnt = per.min(mft_records - n);
        let mut buf = vec![0u8; (cnt.min(readable.saturating_sub(n)) * rs) as usize];
        read_runs(read, &geom, &mft_runs, n * rs, &mut buf)?;
        for i in 0..cnt {
            let num = n + i;
            let marked = bit(&mft_bitmap, num);
            let in_use = if num < readable {
                let rec = &mut buf[(i * rs) as usize..((i + 1) * rs) as usize];
                match fixup(rec, b"FILE") {
                    Ok(true) => le(rec, 0x16, 2).unwrap() as u16 & REC_IN_USE != 0,
                    Ok(false) => false,
                    // a torn record nobody uses is no one's business — unless
                    // its header still says in use: the header and the bitmap
                    // disagree, and its contents are unknown
                    Err(e) if marked || le(rec, 0x16, 2).unwrap() as u16 & REC_IN_USE != 0 => return Err(format!("record {num}: {e}")),
                    Err(_) => false,
                }
            } else {
                false
            };
            // capped like check()'s list: a corrupt bitmap must not grow it per record
            if in_use != marked && !(marked && RESERVED.contains(&num)) && problems.len() < PROBLEM_LIMIT {
                problems.push(if marked {
                    format!("record {num} is marked in use in $MFT:$BITMAP but is not an in-use record")
                } else {
                    format!("record {num} is in use but free in $MFT:$BITMAP")
                });
            }
            if !in_use {
                continue;
            }
            let rec = &buf[(i * rs) as usize..((i + 1) * rs) as usize];
            // NTFS 3.1 headers carry the record's own number: a check that the
            // runs were mapped right
            if le(rec, 4, 2).unwrap() >= 0x30 && le(rec, 0x2C, 4).unwrap() != num & 0xFFFF_FFFF {
                return Err(format!("record {num} carries number {}", le(rec, 0x2C, 4).unwrap()));
            }
            let base_ref = le(rec, 0x20, 8).unwrap();
            // a base record's field is zero; an extension names another record
            if base_ref != 0 && ref_num(base_ref) == num {
                return Err(format!("record {num} names itself as its base record"));
            }
            let base = if base_ref == 0 { num } else { ref_num(base_ref) };
            let mut r = Record {
                num,
                seq: le(rec, 0x10, 2).unwrap() as u16,
                flags: le(rec, 0x16, 2).unwrap() as u16,
                base,
                base_seq: ref_seq(base_ref),
                used: le(rec, 0x18, 4).unwrap(),
                names: Vec::new(),
                list: Vec::new(),
                attrs: Vec::new(),
            };
            for a in parse_attrs(rec, num, clusters)? {
                match (&a.body, a.ty) {
                    (Body::Resident(v), AT_FILE_NAME) => {
                        let nlen = *v.get(0x40).ok_or_else(|| format!("record {num}: short $FILE_NAME"))? as usize;
                        let name = v.get(0x42..0x42 + 2 * nlen).ok_or_else(|| format!("record {num}: $FILE_NAME runs past its value"))?;
                        r.names.push(FileName { parent: ref_num(le(v, 0, 8).unwrap()), namespace: v[0x41], name: utf16(name) });
                    }
                    (Body::Resident(v), AT_VOLUME_INFORMATION) if num == VOLUME => {
                        if v.len() < 0x0C {
                            return Err("$Volume: short $VOLUME_INFORMATION".into());
                        }
                        if volume_info.is_some() {
                            return Err("$Volume holds two $VOLUME_INFORMATION attributes".into());
                        }
                        volume_info = Some((v[8], v[9], le(v, 0x0A, 2).unwrap() as u16));
                    }
                    _ => {}
                }
                if a.ty == AT_ATTRIBUTE_LIST && a.name.is_empty() {
                    // the list locates the extension records: it lives in the base
                    if base != num {
                        return Err(format!("extension record {num} holds an attribute list"));
                    }
                    if r.attrs.iter().any(|k| k.ty == AT_ATTRIBUTE_LIST && k.name.is_empty()) {
                        return Err(format!("record {num} holds two attribute lists"));
                    }
                    r.list = list_entries(&whole_value(read, &geom, &a, 1 << 24)?, num)?;
                }
                let lowest = match &a.body {
                    Body::NonResident { lowest_vcn, .. } => *lowest_vcn,
                    Body::Resident(_) => 0,
                };
                r.attrs.push(AttrKey { ty: a.ty, name: a.name.clone(), lowest_vcn: lowest, instance: a.instance });
                if let Body::NonResident { lowest_vcn, end_vcn, sizes, total, runs } = a.body {
                    segments.push(Segment { rec: num, base, ty: a.ty, name: a.name, flags: a.flags, lowest_vcn, end_vcn, sizes, total, runs });
                }
            }
            records.push(r);
        }
        n += cnt;
    }
    Ok(Map { geom, mft_records, records, segments, mft_runs, volume_info, problems })
}

/// `$Bad`, $BadClus's stream of bad clusters (one hole over the volume).
pub fn bad_name() -> Vec<u16> {
    "$Bad".encode_utf16().collect()
}

/// A segment of $BadClus:$Bad.
pub fn is_bad(s: &Segment) -> bool {
    s.base == BAD_CLUS && s.ty == AT_DATA && s.name == bad_name()
}

/// One attribute's segments in VCN order (`base`, `ty`, `name`).
pub fn attr_segments<'m>(map: &'m Map, base: u64, ty: u32, name: &[u16]) -> Vec<&'m Segment> {
    let mut s: Vec<&Segment> = map.segments.iter().filter(|s| s.base == base && s.ty == ty && s.name == name).collect();
    s.sort_by_key(|s| s.lowest_vcn);
    s
}

/// Up to `max` bytes of the start of a non-resident attribute's data.
pub fn read_attr(read: &mut Read<'_>, map: &Map, base: u64, ty: u32, name: &[u16], max: u64) -> Result<Vec<u8>, String> {
    let segs = attr_segments(map, base, ty, name);
    let Some(first) = segs.first().filter(|s| s.lowest_vcn == 0) else {
        return Err(format!("record {base} has no non-resident 0x{ty:x} attribute"));
    };
    let runs: Vec<Run> = segs.iter().flat_map(|s| s.runs.iter().copied()).collect();
    let mut buf = vec![0u8; first.sizes.1.min(max) as usize];
    // past the initialized size NTFS reads zeros, whatever the clusters hold
    let ib = (first.sizes.2.min(buf.len() as u64)) as usize;
    read_runs(read, &map.geom, &runs, 0, &mut buf[..ib])?;
    Ok(buf)
}

/// $Bitmap: one bit per cluster, LSB first.
pub fn volume_bitmap(read: &mut Read<'_>, map: &Map) -> Result<Vec<u8>, String> {
    let need = map.geom.clusters.div_ceil(8);
    let b = read_attr(read, map, BITMAP, AT_DATA, &[], need)?;
    if (b.len() as u64) < need {
        return Err(format!("$Bitmap holds {} bytes, the volume needs {need}", b.len()));
    }
    Ok(b)
}

/// The newer of $LogFile's two restart pages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogRestart {
    pub magic: [u8; 4],
    pub major: i16,
    pub minor: i16,
    /// RESTART_AREA flags; LOG_CLEAN after a clean shut down
    pub flags: u16,
    /// the in-use client list; LOG_NO_CLIENT when nobody holds the log open
    pub clients: u16,
    /// the restart area's current LSN: which of the two pages is newer
    pub lsn: u64,
}

/// What decides whether an offline shrink may touch the volume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Health {
    /// $VOLUME_INFORMATION (major, minor, flags)
    pub volume: Option<(u8, u8, u16)>,
    pub log: Result<LogRestart, String>,
    /// the first 4 bytes of \hiberfil.sys, when the volume has one; Err when
    /// its clusters could not be read
    pub hiberfil: Option<Result<[u8; 4], String>>,
}

/// The restart area $LogFile's two restart pages agree on: NTFS alternates
/// between them, so the one with the higher current LSN is authoritative.
/// Both must read: a torn or foreign page may be the newer one, and guessing
/// the older page clean would let a shrink run under a pending log.
fn log_restart(read: &mut Read<'_>, map: &Map) -> Result<LogRestart, String> {
    let pages = read_attr(read, map, LOG_FILE, AT_DATA, &[], 8192)?;
    if pages.len() < 8192 {
        return Err("$LogFile is shorter than its two restart pages".into());
    }
    let a = restart_page(pages[..4096].to_vec()).map_err(|e| format!("first restart page: {e}"))?;
    let b = restart_page(pages[4096..].to_vec()).map_err(|e| format!("second restart page: {e}"))?;
    // CHKD (chkdsk rewrote it) or anything else on either page: not clean
    Ok(match (&a.magic == b"RSTR", &b.magic == b"RSTR") {
        (false, _) => a,
        (_, false) => b,
        _ if b.lsn > a.lsn => b,
        _ => a,
    })
}

fn restart_page(mut page: Vec<u8>) -> Result<LogRestart, String> {
    let magic: [u8; 4] = page[..4].try_into().unwrap();
    if &magic != b"RSTR" {
        return Ok(LogRestart { magic, major: 0, minor: 0, flags: 0, clients: 0, lsn: 0 });
    }
    let size = le(&page, 0x10, 4).unwrap();
    if size != 4096 {
        return Err(format!("$LogFile restart page of {size} bytes"));
    }
    fixup(&mut page, b"RSTR").map_err(|e| format!("$LogFile restart page: {e}"))?;
    let ra = le(&page, 0x18, 2).unwrap() as usize;
    if ra < 0x1E || ra + 0x10 > page.len() {
        return Err(format!("$LogFile restart area at {ra}"));
    }
    Ok(LogRestart {
        magic,
        minor: le(&page, 0x1A, 2).unwrap() as u16 as i16,
        major: le(&page, 0x1C, 2).unwrap() as u16 as i16,
        clients: le(&page, ra + 0x0C, 2).unwrap() as u16,
        flags: le(&page, ra + 0x0E, 2).unwrap() as u16,
        lsn: le(&page, ra, 8).unwrap(),
    })
}

/// The in-use base record of the root folder's file `name` (any namespace,
/// ASCII case-insensitive). The $FILE_NAME may sit in an extension record
/// (a crowded base record, many hard links): its base is the file.
pub fn root_file(map: &Map, name: &str) -> Option<u64> {
    root_files(map, name).first().copied()
}

/// Every distinct file the root names `name` — more than one is a damaged
/// directory the caller must not pick from.
pub fn root_files(map: &Map, name: &str) -> Vec<u64> {
    let want: Vec<u16> = name.encode_utf16().collect();
    let eq = |a: &[u16]| a.len() == want.len() && a.iter().zip(&want).all(|(&x, &y)| x == y || (x < 128 && y < 128 && (x as u8).eq_ignore_ascii_case(&(y as u8))));
    let mut v: Vec<u64> = map.records.iter().filter(|r| r.names.iter().any(|n| n.parent == ROOT && eq(&n.name))).map(|r| r.base).collect();
    v.sort_unstable();
    v.dedup();
    v
}

const NO_ROOT: &str = "record 5 (the root folder) is not an in-use directory";

/// Record 5 is the root folder: in use, a directory, a base record.
fn root_ok(map: &Map) -> bool {
    map.records.binary_search_by_key(&ROOT, |r| r.num).is_ok_and(|i| {
        let r = &map.records[i];
        r.base == ROOT && r.flags & REC_DIRECTORY != 0
    })
}

pub fn health(read: &mut Read<'_>, map: &Map) -> Health {
    let files = root_files(map, "hiberfil.sys");
    let hiberfil = match files.as_slice() {
        // no root, no answer: "no hiberfil.sys" needs a root that lacks one
        _ if !root_ok(map) => Some(Err(NO_ROOT.into())),
        [] => None,
        // which one Windows would resume from is not ours to guess
        [_, _, ..] => Some(Err(format!("{} files in the root are named hiberfil.sys (records {files:?})", files.len()))),
        &[rec] => Some((|| {
            // a resident (or no) $DATA is too small to hold an image: zeros. A
            // non-resident one that cannot be read is unknown, never "no image"
            let b = if attr_segments(map, rec, AT_DATA, &[]).is_empty() { Vec::new() } else { read_attr(read, map, rec, AT_DATA, &[], 4)? };
            let mut sig = [0u8; 4];
            sig[..b.len()].copy_from_slice(&b);
            Ok(sig)
        })()),
    };
    Health { volume: map.volume_info, log: log_restart(read, map), hiberfil }
}

/// Why the volume is not quiescent enough for an offline shrink: pending
/// $Volume work, a log NTFS did not leave clean, a hibernation image. Empty
/// when nothing stands in the way. `hiber_image` decides what a hiberfil
/// signature means (preos::hiber_image).
pub fn health_problems(h: &Health, hiber_image: impl Fn(&[u8; 4]) -> bool) -> Vec<String> {
    let mut p = Vec::new();
    match h.volume {
        None => p.push("$Volume has no $VOLUME_INFORMATION".into()),
        Some((major, minor, _)) if (major, minor) != (3, 1) => p.push(format!("NTFS version {major}.{minor} (only 3.1 is supported)")),
        Some((_, _, f)) if f & VOLUME_PENDING != 0 => p.push(format!("the volume has pending work (flags 0x{f:04x}: dirty, log resize, upgrade or repair) — run chkdsk")),
        _ => {}
    }
    match &h.log {
        Err(e) => p.push(format!("$LogFile cannot be read: {e}")),
        Ok(l) if &l.magic != b"RSTR" => p.push(format!("$LogFile's restart page is {:?}, not RSTR", String::from_utf8_lossy(&l.magic))),
        // LFS 1.1 (up to Windows 7) and 2.0 (Windows 8 on): another layout
        // would put the flags and clients elsewhere
        Ok(l) if !matches!((l.major, l.minor), (1, 1) | (2, 0)) => p.push(format!("$LogFile version {}.{} (only 1.1 and 2.0 are understood)", l.major, l.minor)),
        // a clean dismount sets LOG_CLEAN but leaves NTFS's client (0) on the
        // in-use list (seen on a VHDX); only a client in use without the flag
        // has records to replay — ntfs-3g's ntfs_is_logfile_clean rule
        Ok(l) if l.flags & LOG_CLEAN == 0 && l.clients != LOG_NO_CLIENT => {
            p.push(format!("$LogFile was not closed cleanly (flags 0x{:04x}, clients 0x{:04x}): mount and dismount the volume once", l.flags, l.clients))
        }
        _ => {}
    }
    match &h.hiberfil {
        Some(Ok(sig)) if hiber_image(sig) => p.push("hiberfil.sys holds a hibernation image (a Windows on this volume is hibernated)".into()),
        Some(Err(e)) => p.push(format!("hiberfil.sys cannot be read ({e}): whether a Windows on this volume is hibernated is unknown")),
        _ => {}
    }
    p
}

/// Every inconsistency between the walk's records and `bitmap` ($Bitmap).
/// Empty means the map accounts for every allocated cluster exactly once.
/// Stops listing after `PROBLEM_LIMIT` problems.
pub fn check(map: &Map, bitmap: &[u8]) -> Vec<String> {
    let mut p = map.problems.clone();
    let clusters = map.geom.clusters;
    if (bitmap.len() as u64) * 8 < clusters {
        p.push("$Bitmap is shorter than the volume".into());
        return p;
    }
    // every cluster an attribute stores data in, once
    let mut owned: Vec<(u64, u64, usize)> = map
        .segments
        .iter()
        .enumerate()
        .flat_map(|(i, s)| s.runs.iter().filter_map(move |r| r.lcn.map(|l| (l, r.len, i))))
        .collect();
    owned.sort_unstable();
    let mut end = 0u64; // one past the furthest cluster owned so far
    let mut last = usize::MAX;
    for &(lcn, len, i) in &owned {
        if lcn < end && p.len() < PROBLEM_LIMIT {
            let (a, b) = (&map.segments[last], &map.segments[i]);
            p.push(format!("clusters {lcn}..{} belong to record {} (0x{:x}) and record {} (0x{:x})", end.min(lcn + len), a.rec, a.ty, b.rec, b.ty));
        }
        if lcn + len > end {
            end = lcn + len;
            last = i;
        }
    }
    // $Bitmap marks exactly the owned clusters
    // (sorted by start, each cluster is filled once: many attributes mapping
    // the same long run cost no more than one)
    let mut want = vec![0u8; bitmap.len()];
    let mut filled = 0u64;
    for &(lcn, len, _) in &owned {
        for c in lcn.max(filled)..lcn + len {
            want[(c / 8) as usize] |= 1 << (c % 8);
        }
        filled = filled.max(lcn + len);
    }
    let mut c = 0u64;
    while c < clusters && p.len() < PROBLEM_LIMIT {
        if bit(bitmap, c) == bit(&want, c) {
            c += 1;
            continue;
        }
        let set = bit(bitmap, c);
        let from = c;
        while c < clusters && bit(bitmap, c) == set && bit(&want, c) != set {
            c += 1;
        }
        p.push(if set {
            format!("clusters {from}..{c} are allocated in $Bitmap but no attribute stores data there")
        } else {
            format!("clusters {from}..{c} hold attribute data but are free in $Bitmap")
        });
    }
    // each attribute's segments tile its VCNs from 0, and its sizes fit them
    let mut keys: Vec<(u64, u32, &[u16])> = map.segments.iter().map(|s| (s.base, s.ty, s.name.as_slice())).collect();
    keys.sort_unstable();
    keys.dedup();
    let cs = map.geom.cluster;
    for (base, ty, name) in keys {
        if p.len() >= PROBLEM_LIMIT {
            break;
        }
        let segs = attr_segments(map, base, ty, name);
        let what = format!("record {base} attribute 0x{ty:x}{}", if name.is_empty() { String::new() } else { format!(":{}", name_str(name)) });
        let mut at = 0u64;
        for s in &segs {
            if s.lowest_vcn != at && p.len() < PROBLEM_LIMIT {
                p.push(format!("{what}: its segments leave VCNs {at}..{} unmapped or mapped twice", s.lowest_vcn));
            }
            at = s.end_vcn;
        }
        // a sparse or compressed attribute's TotalAllocated is the clusters
        // its runs really hold
        if let Some(total) = segs[0].total.filter(|_| segs[0].lowest_vcn == 0) {
            let real = segs.iter().flat_map(|s| &s.runs).filter(|r| r.lcn.is_some()).try_fold(0u64, |n, r| n.checked_add(r.len)).and_then(|n| n.checked_mul(cs));
            if real != Some(total) && p.len() < PROBLEM_LIMIT {
                p.push(format!("{what}: total allocated {total} bytes, its runs hold {real:?}"));
            }
        }
        // one attribute has one form: a sparse first segment must not lend
        // its holes to an ordinary continuation (the low byte is the
        // compression format). Seen on real split sparse and compressed files
        let form = |s: &Segment| s.flags & (ATTR_SPARSE | ATTR_COMPRESSED);
        if let Some(s) = segs.iter().find(|s| form(s) != form(segs[0])).filter(|_| p.len() < PROBLEM_LIMIT) {
            p.push(format!("{what}: the segment at VCN {} has flags 0x{:04x}, the first 0x{:04x}", s.lowest_vcn, s.flags, segs[0].flags));
        }
        // only a sparse or compressed attribute has holes; $BadClus:$Bad is
        // one hole over the volume by design. Elsewhere a hole is lost data
        let holey = segs[0].flags & (ATTR_SPARSE | ATTR_COMPRESSED) != 0 || (base == BAD_CLUS && ty == AT_DATA && name_str(name) == "$Bad");
        if !holey && segs.iter().any(|s| s.runs.iter().any(|r| r.lcn.is_none())) && p.len() < PROBLEM_LIMIT {
            p.push(format!("{what}: a hole in an attribute that is neither sparse nor compressed"));
        }
        let (alloc, data, init) = segs[0].sizes;
        if segs[0].lowest_vcn == 0 && (at.checked_mul(cs) != Some(alloc) || data > alloc || init > data) {
            p.push(format!("{what}: sizes (allocated {alloc}, data {data}, initialized {init}) do not fit its {at} clusters"));
        }
    }
    // $Boot owns the boot sector: its data starts at cluster 0
    let boot = attr_segments(map, BOOT, AT_DATA, &[]).first().and_then(|s| (s.lowest_vcn == 0).then(|| s.runs.first().and_then(|r| r.lcn)).flatten());
    if boot != Some(0) {
        p.push(format!("$Boot's $DATA starts at {boot:?}, not cluster 0"));
    }
    // the boot sector's recovery pointer names $MFTMirr's data
    let mirr = attr_segments(map, MFT_MIRR, AT_DATA, &[]).first().and_then(|s| (s.lowest_vcn == 0).then(|| s.runs.first().and_then(|r| r.lcn)).flatten());
    if mirr != Some(map.geom.mft_mirr_lcn) {
        p.push(format!("the boot sector puts $MFTMirr at cluster {}, record 1's $DATA starts at {mirr:?}", map.geom.mft_mirr_lcn));
    }
    // attribute lists and extension records point at each other
    let by_num = |n: u64| map.records.binary_search_by_key(&n, |r| r.num).ok().map(|i| &map.records[i]);
    if !root_ok(map) && p.len() < PROBLEM_LIMIT {
        p.push(NO_ROOT.into());
    }
    for r in &map.records {
        if p.len() >= PROBLEM_LIMIT {
            break;
        }
        // a base record with a list must list each attribute of the file,
        // wherever it lives (the list itself excepted), and each entry must
        // name one that is there — type, name, lowest VCN and instance: one
        // entry naming an extension record does not vouch for its others
        let names = |e: &ListEntry, k: &AttrKey| e.ty == k.ty && e.name == k.name && e.lowest_vcn == k.lowest_vcn && e.instance == k.instance;
        if r.base == r.num && !r.list.is_empty() {
            for x in map.records.iter().filter(|x| x.base == r.num) {
                for k in x.attrs.iter().filter(|k| !(k.ty == AT_ATTRIBUTE_LIST && k.name.is_empty())) {
                    if p.len() < PROBLEM_LIMIT && !r.list.iter().any(|e| e.rec == x.num && names(e, k)) {
                        p.push(format!("record {} holds 0x{:x} at VCN {} for record {}, whose attribute list does not name it", x.num, k.ty, k.lowest_vcn, r.num));
                    }
                }
            }
        }
        // the sequence numbers must match too: a reused slot or a stale
        // reference names another generation of the record
        if r.base != r.num {
            let listed = by_num(r.base).is_some_and(|b| b.base == b.num && b.seq == r.base_seq && b.list.iter().any(|e| e.rec == r.num && e.seq == r.seq));
            if !listed {
                p.push(format!("extension record {} (sequence {}) is not listed by its base record {} (sequence {})", r.num, r.seq, r.base, r.base_seq));
            }
        }
        for e in r.list.iter().filter(|e| e.rec == r.num && e.seq != r.seq) {
            if p.len() >= PROBLEM_LIMIT {
                break;
            }
            p.push(format!("record {} lists itself with sequence {}, it has {}", r.num, e.seq, r.seq));
        }
        for e in r.list.iter().filter(|e| e.rec == r.num) {
            if p.len() < PROBLEM_LIMIT && !r.attrs.iter().any(|k| names(e, k)) {
                p.push(format!("record {} lists 0x{:x} at VCN {} (instance {}) in itself, which does not hold it", r.num, e.ty, e.lowest_vcn, e.instance));
            }
        }
        for e in r.list.iter().filter(|e| e.rec != r.num) {
            if p.len() >= PROBLEM_LIMIT {
                break;
            }
            match by_num(e.rec) {
                Some(x) if x.base == r.num && x.seq == e.seq && x.base_seq == r.seq => {
                    if !x.attrs.iter().any(|k| names(e, k)) {
                        p.push(format!("record {} lists 0x{:x} at VCN {} (instance {}) in record {}, which does not hold it", r.num, e.ty, e.lowest_vcn, e.instance, e.rec));
                    }
                }
                _ => p.push(format!("record {} lists an attribute in record {} (sequence {}), which is not its in-use extension", r.num, e.rec, e.seq)),
            }
        }
    }
    p.truncate(PROBLEM_LIMIT.max(map.problems.len()));
    p
}

/// Counts for the report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Summary {
    pub records: u64,
    pub extension_records: u64,
    pub segments: u64,
    pub runs: u64,
    pub sparse_runs: u64,
    /// clusters that hold attribute data
    pub owned: u64,
    /// one past the highest owned cluster
    pub high: u64,
}

pub fn summary(map: &Map) -> Summary {
    let real = || map.segments.iter().flat_map(|s| s.runs.iter()).filter(|r| r.lcn.is_some());
    Summary {
        records: map.records.len() as u64,
        extension_records: map.records.iter().filter(|r| r.base != r.num).count() as u64,
        segments: map.segments.len() as u64,
        runs: real().count() as u64,
        sparse_runs: map.segments.iter().flat_map(|s| s.runs.iter()).filter(|r| r.lcn.is_none()).count() as u64,
        owned: real().map(|r| r.len).sum(),
        high: real().map(|r| r.lcn.unwrap() + r.len).max().unwrap_or(0),
    }
}

/// What `partmove ntfs-map` learns about the partition before it locks the
/// volume. Unknowns fail closed, as in check.rs.
#[derive(Clone, Debug)]
pub struct Host {
    /// the partition's first sector; Err: it could not be read
    pub boot: Result<Vec<u8>, String>,
    /// the partition's length in bytes
    pub length: u64,
    /// the disk's logical sector size
    pub sector: u64,
    /// whether the partition holds the running Windows; None: Windows' own
    /// partition could not be identified on this, the system, disk
    pub running_windows: Option<bool>,
}

/// The checks `ntfs-map` adds to check::plan's (the partition exists and is
/// not MOVING): a plaintext NTFS boot sector this walk reads, fitting the
/// partition, and a volume that can be locked — never the running Windows'.
pub fn host_checks(num: u32, h: &Host) -> Vec<Check> {
    use crate::lang::t;
    let fs = t("ファイルシステム", "Filesystem");
    let fail = |detail: String| Check::new("fs", Status::Fail, fs, detail);
    let fs_check = match &h.boot {
        Err(e) => fail(crate::tr!("先頭セクタを読めませんでした ({e})", "could not read the first sector ({e})")),
        // the sectors on disk are ciphertext: the walk would read noise
        Ok(b) if bitlocker::is_encrypted(b) => fail(crate::tr!(
            "#{} は BitLocker で暗号化されています。ディスク上のセクタは暗号文なので NTFS を読めません",
            "#{} is BitLocker-encrypted: its sectors on disk are ciphertext, so its NTFS cannot be read",
            num
        ))
        .fix(t("暗号化を解除してから実行してください (manage-bde -off)", "decrypt it first (manage-bde -off)")),
        Ok(b) => match Geom::parse(b) {
            Err(e) => fail(crate::tr!("#{} はこのツールが読める NTFS ではありません ({e})", "#{} is not an NTFS this map can read ({e})", num)),
            Ok(g) if g.sector != h.sector => fail(crate::tr!(
                "#{}: ブートセクタは {} バイトセクタ、ディスクは {} バイトセクタです",
                "#{}: the boot sector says {}-byte sectors, the disk has {}",
                num,
                g.sector,
                h.sector
            )),
            // the backup boot sector follows the counted sectors
            Ok(g) if g.sectors.checked_add(1).and_then(|s| s.checked_mul(g.sector)).is_none_or(|n| n > h.length) => fail(crate::tr!(
                "#{}: ブートセクタの NTFS ({} B × {} クラスタ) がパーティション ({} B) に収まりません",
                "#{}: the boot sector's NTFS ({} B × {} clusters) does not fit the partition ({} B)",
                num,
                g.cluster,
                g.clusters,
                h.length
            )),
            Ok(g) => Check::new("fs", Status::Ok, fs, crate::tr!("#{}: NTFS ({} B × {} クラスタ)", "#{}: NTFS ({} B × {} clusters)", num, g.cluster, g.clusters)),
        },
    };
    let win = t("実行中の Windows", "Running Windows");
    let windows = match h.running_windows {
        Some(false) => Check::new("windows", Status::Ok, win, t("実行中の Windows のパーティションではありません", "not the running Windows' partition")),
        Some(true) => Check::new(
            "windows",
            Status::Fail,
            win,
            t(
                "実行中の Windows のボリュームはロックできないので、Windows の実行中には読めません",
                "the running Windows' volume can never be locked, so it cannot be mapped while Windows runs",
            ),
        )
        .fix(t("partmove media で作った WinPE から実行してください", "map it from WinPE media (partmove media)")),
        None => Check::new(
            "windows",
            Status::Fail,
            win,
            t("実行中の Windows 自身のパーティションを特定できませんでした", "cannot identify the running Windows' own partition"),
        ),
    };
    vec![fs_check, windows]
}

/// What a finished map found, as `ntfs-map`'s exit code. A walk that cannot
/// finish is an error and exits 1, as everywhere in partmove.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// every allocated cluster is accounted for once and nothing is pending
    Clean,
    /// the map is consistent but the volume is not quiescent: pending $Volume
    /// work, an unclean $LogFile, or a hibernation image
    NotQuiescent,
    /// the records and $Bitmap disagree, or the records contradict each other
    Inconsistent,
}

impl Verdict {
    pub fn of(problems: &[String], health: &[String]) -> Verdict {
        if !problems.is_empty() {
            Verdict::Inconsistent
        } else if !health.is_empty() {
            Verdict::NotQuiescent
        } else {
            Verdict::Clean
        }
    }
    pub fn code(self) -> u64 {
        match self {
            Verdict::Clean => 0,
            Verdict::NotQuiescent => 2,
            Verdict::Inconsistent => 3,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Verdict::Clean => "clean",
            Verdict::NotQuiescent => "not_quiescent",
            Verdict::Inconsistent => "inconsistent",
        }
    }
}

/// [test support] Builds small NTFS volume images the walk can read, with
/// files, fragmented and sparse attributes, attribute lists spreading an
/// attribute over extension records, and a fragmented MFT that keeps part of
/// its own $DATA in an extension record.
#[doc(hidden)]
pub mod testvol {
    use super::*;

    /// One attribute of a test file: `runs` of (Some(lcn) | None for sparse,
    /// clusters). `split` cuts the runs at these indices into segments; every
    /// segment after the first goes to an extension record.
    #[derive(Debug, Clone)]
    pub struct TAttr {
        pub ty: u32,
        pub name: Vec<u16>,
        pub runs: Vec<(Option<u64>, u64)>,
        pub split: Vec<usize>,
    }

    #[derive(Debug, Clone)]
    pub struct TFile {
        pub name: String,
        pub parent: u64,
        pub attrs: Vec<TAttr>,
    }

    /// A volume of `clusters` clusters of `spc` sectors. `mft` is where the MFT
    /// lives, as (lcn, clusters) runs; `mft_split` keeps the runs after the
    /// first in an extension record (record 16) through an attribute list.
    #[derive(Debug, Clone)]
    pub struct TVol {
        pub sector: u64,
        pub spc: u64,
        pub clusters: u64,
        pub rec_size: u64,
        pub mft: Vec<(u64, u64)>,
        pub mft_split: bool,
        /// $MFTMirr's home; `None` puts it right behind the boot area
        pub mirr_at: Option<u64>,
        pub bitmap_at: u64,
        pub log_at: u64,
        pub files: Vec<TFile>,
    }

    pub const USN: u16 = 0x0102;

    pub fn record(size: usize, num: u64, base: u64, flags: u16, attrs: &[Vec<u8>]) -> Vec<u8> {
        let cnt = size / 512 + 1;
        let usa = 0x30usize;
        let first = (usa + 2 * cnt + 7) & !7;
        let mut r = vec![0u8; size];
        r[..4].copy_from_slice(b"FILE");
        r[0x04..0x06].copy_from_slice(&(usa as u16).to_le_bytes());
        r[0x06..0x08].copy_from_slice(&(cnt as u16).to_le_bytes());
        r[0x10..0x12].copy_from_slice(&1u16.to_le_bytes());
        r[0x14..0x16].copy_from_slice(&(first as u16).to_le_bytes());
        r[0x16..0x18].copy_from_slice(&flags.to_le_bytes());
        r[0x20..0x28].copy_from_slice(&(if base == num { 0 } else { base | 1 << 48 }).to_le_bytes());
        r[0x2C..0x30].copy_from_slice(&(num as u32).to_le_bytes());
        let mut pos = first;
        for a in attrs {
            r[pos..pos + a.len()].copy_from_slice(a);
            pos += a.len();
        }
        r[pos..pos + 4].copy_from_slice(&AT_END.to_le_bytes());
        pos += 8;
        assert!(pos <= size, "test record {num} overflows");
        r[0x18..0x1C].copy_from_slice(&(pos as u32).to_le_bytes());
        r[0x1C..0x20].copy_from_slice(&(size as u32).to_le_bytes());
        protect(&mut r, usa);
        r
    }

    /// Apply the multi-sector protection: save each stride's last word into
    /// the update sequence array and stamp USN there.
    pub fn protect(r: &mut [u8], usa: usize) {
        let cnt = r.len() / 512 + 1;
        r[usa..usa + 2].copy_from_slice(&USN.to_le_bytes());
        for i in 1..cnt {
            let end = i * 512;
            let saved = [r[end - 2], r[end - 1]];
            r[usa + 2 * i..usa + 2 * i + 2].copy_from_slice(&saved);
            r[end - 2..end].copy_from_slice(&USN.to_le_bytes());
        }
    }

    fn header(ty: u32, nonres: bool, name: &[u16], body: usize) -> (Vec<u8>, usize) {
        // non-resident headers are the extended (0x48) form, room for TotalAllocated
        let noff = if nonres { 0x48 } else { 0x18 };
        let voff = (noff + 2 * name.len() + 7) & !7;
        let len = (voff + body + 7) & !7;
        let mut a = vec![0u8; len];
        a[0..4].copy_from_slice(&ty.to_le_bytes());
        a[4..8].copy_from_slice(&(len as u32).to_le_bytes());
        a[8] = nonres as u8;
        a[9] = name.len() as u8;
        a[0x0A..0x0C].copy_from_slice(&(noff as u16).to_le_bytes());
        for (i, c) in name.iter().enumerate() {
            a[noff + 2 * i..noff + 2 * i + 2].copy_from_slice(&c.to_le_bytes());
        }
        (a, voff)
    }

    pub fn resident(ty: u32, name: &[u16], value: &[u8]) -> Vec<u8> {
        let (mut a, voff) = header(ty, false, name, value.len());
        a[0x10..0x14].copy_from_slice(&(value.len() as u32).to_le_bytes());
        a[0x14..0x16].copy_from_slice(&(voff as u16).to_le_bytes());
        a[voff..voff + value.len()].copy_from_slice(value);
        a
    }

    /// A non-resident segment mapping `runs` from `lowest`; `sizes` only on
    /// the VCN-0 segment.
    pub fn nonresident(ty: u32, name: &[u16], lowest: u64, runs: &[Run], sizes: (u64, u64, u64)) -> Vec<u8> {
        let pairs = encode_runs(runs);
        let (mut a, moff) = header(ty, true, name, pairs.len());
        let end = lowest + runs.iter().map(|r| r.len).sum::<u64>();
        a[0x10..0x18].copy_from_slice(&lowest.to_le_bytes());
        a[0x18..0x20].copy_from_slice(&(end as i64 - 1).to_le_bytes());
        a[0x20..0x22].copy_from_slice(&(moff as u16).to_le_bytes());
        if lowest == 0 {
            a[0x28..0x30].copy_from_slice(&sizes.0.to_le_bytes());
            a[0x30..0x38].copy_from_slice(&sizes.1.to_le_bytes());
            a[0x38..0x40].copy_from_slice(&sizes.2.to_le_bytes());
        }
        a[moff..moff + pairs.len()].copy_from_slice(&pairs);
        a
    }

    pub fn file_name(parent: u64, name: &str) -> Vec<u8> {
        let u: Vec<u16> = name.encode_utf16().collect();
        let mut v = vec![0u8; 0x42 + 2 * u.len()];
        v[0..8].copy_from_slice(&(parent | 1 << 48).to_le_bytes());
        v[0x40] = u.len() as u8;
        v[0x41] = 3;
        for (i, c) in u.iter().enumerate() {
            v[0x42 + 2 * i..0x44 + 2 * i].copy_from_slice(&c.to_le_bytes());
        }
        resident(AT_FILE_NAME, &[], &v)
    }

    pub fn list_entry(ty: u32, name: &[u16], lowest: u64, rec: u64) -> Vec<u8> {
        let len = (0x1A + 2 * name.len() + 7) & !7;
        let mut e = vec![0u8; len];
        e[0..4].copy_from_slice(&ty.to_le_bytes());
        e[4..6].copy_from_slice(&(len as u16).to_le_bytes());
        e[6] = name.len() as u8;
        e[7] = 0x1A;
        e[8..16].copy_from_slice(&lowest.to_le_bytes());
        e[0x10..0x18].copy_from_slice(&(rec | 1 << 48).to_le_bytes());
        for (i, c) in name.iter().enumerate() {
            e[0x1A + 2 * i..0x1C + 2 * i].copy_from_slice(&c.to_le_bytes());
        }
        e
    }

    /// Runs with VCNs from `vcn`.
    pub fn runs_from(vcn: u64, spec: &[(Option<u64>, u64)]) -> Vec<Run> {
        let mut v = vcn;
        spec.iter()
            .map(|&(lcn, len)| {
                let r = Run { vcn: v, lcn, len };
                v += len;
                r
            })
            .collect()
    }

    pub fn set(bm: &mut [u8], lcn: u64, len: u64) {
        for c in lcn..lcn + len {
            bm[(c / 8) as usize] |= 1 << (c % 8);
        }
    }

    impl TVol {
        pub fn cluster(&self) -> u64 {
            self.sector * self.spc
        }

        pub fn mft_records(&self) -> u64 {
            self.mft.iter().map(|r| r.1).sum::<u64>() * self.cluster() / self.rec_size
        }

        /// Clusters the metadata of `build` takes: the boot clusters, the MFT,
        /// its mirror, the log and the bitmap.
        pub fn meta_runs(&self) -> Vec<(u64, u64)> {
            let cs = self.cluster();
            let boot = 8192u64.div_ceil(cs);
            let mirr = (4 * self.rec_size).div_ceil(cs);
            let bm = self.clusters.div_ceil(8).div_ceil(cs);
            let mut v = vec![(0, boot)];
            v.extend(self.mft.iter().copied());
            v.push((self.mirr_at.unwrap_or(boot), mirr));
            v.push((self.log_at, 8192u64.div_ceil(cs)));
            v.push((self.bitmap_at, bm));
            v
        }

        /// The image, and the record number each file got (24 onwards, then
        /// its extension records).
        pub fn build(&self) -> (Vec<u8>, Vec<u64>) {
            let cs = self.cluster();
            let rs = self.rec_size as usize;
            let records = self.mft_records();
            let mut recs: Vec<Option<Vec<u8>>> = vec![None; records as usize];
            let mut bm = vec![0u8; self.clusters.div_ceil(8).div_ceil(cs) as usize * cs as usize];
            let mut img = vec![0u8; ((self.clusters * self.spc + 1) * self.sector) as usize];
            img[3..11].copy_from_slice(b"NTFS    ");
            img[0x0B..0x0D].copy_from_slice(&(self.sector as u16).to_le_bytes());
            img[0x0D] = self.spc as u8;
            img[0x28..0x30].copy_from_slice(&(self.clusters * self.spc).to_le_bytes());
            img[0x30..0x38].copy_from_slice(&self.mft[0].0.to_le_bytes());
            let meta = self.meta_runs();
            img[0x38..0x40].copy_from_slice(&meta[meta.len() - 3].0.to_le_bytes());
            img[0x40] = 0u8.wrapping_sub(rs.trailing_zeros() as u8);
            img[510..512].copy_from_slice(&[0x55, 0xAA]);
            for &(l, n) in &meta {
                set(&mut bm, l, n);
            }
            let nr = |runs: &[(u64, u64)]| runs.iter().map(|&(l, n)| (Some(l), n)).collect::<Vec<_>>();
            // $MFT: $DATA (one or two segments), $BITMAP over the records
            let mft_spec = nr(&self.mft);
            let mft_size = records * self.rec_size;
            let first_len = if self.mft_split { 1 } else { mft_spec.len() };
            let seg0 = runs_from(0, &mft_spec[..first_len]);
            let mut a0 = vec![file_name(ROOT, "$MFT")];
            let mut in_use: Vec<u64> = (0..12).collect();
            if self.mft_split {
                let mut list = list_entry(AT_FILE_NAME, &[], 0, 0);
                list.extend(list_entry(AT_DATA, &[], 0, 0));
                list.extend(list_entry(AT_DATA, &[], seg0.iter().map(|r| r.len).sum(), 16));
                list.extend(list_entry(AT_BITMAP, &[], 0, 0));
                a0.insert(0, resident(AT_ATTRIBUTE_LIST, &[], &list));
                let lo = seg0.iter().map(|r| r.len).sum();
                let seg1 = runs_from(lo, &mft_spec[first_len..]);
                recs[16] = Some(record(rs, 16, 0, REC_IN_USE, &[nonresident(AT_DATA, &[], lo, &seg1, (0, 0, 0))]));
                in_use.push(16);
            }
            a0.push(nonresident(AT_DATA, &[], 0, &seg0, (mft_spec.iter().map(|r| r.1).sum::<u64>() * cs, mft_size, mft_size)));
            // the record numbers files take: 24, 25, ... then their extensions
            let mut next = 24u64;
            let mut file_recs = Vec::new();
            let mut ext_of = Vec::new();
            for f in &self.files {
                file_recs.push(next);
                next += 1;
                let exts: usize = f.attrs.iter().map(|a| a.split.len()).sum();
                ext_of.push((next..next + exts as u64).collect::<Vec<u64>>());
                next += exts as u64;
            }
            assert!(next <= records, "the test MFT has {records} records, the files need {next}");
            in_use.extend(24..next);
            let mut mft_bitmap = vec![0u8; records.div_ceil(8) as usize];
            for &n in &in_use {
                mft_bitmap[(n / 8) as usize] |= 1 << (n % 8);
            }
            a0.push(resident(AT_BITMAP, &[], &mft_bitmap));
            recs[0] = Some(record(rs, 0, 0, REC_IN_USE, &a0));
            // $MFTMirr, $LogFile, $Volume, $AttrDef, root, $Bitmap, $Boot, $BadClus, $Secure, $UpCase, $Extend
            let one = |l: u64, n: u64| vec![Run { vcn: 0, lcn: Some(l), len: n }];
            let (boot, mirr) = (meta[0], meta[meta.len() - 3]);
            let (log, bmr) = (meta[meta.len() - 2], meta[meta.len() - 1]);
            recs[1] = Some(record(rs, 1, 1, REC_IN_USE, &[file_name(ROOT, "$MFTMirr"), nonresident(AT_DATA, &[], 0, &one(mirr.0, mirr.1), (mirr.1 * cs, 4 * self.rec_size, 4 * self.rec_size))]));
            recs[2] = Some(record(rs, 2, 2, REC_IN_USE, &[file_name(ROOT, "$LogFile"), nonresident(AT_DATA, &[], 0, &one(log.0, log.1), (log.1 * cs, 8192, 8192))]));
            let mut vi = vec![0u8; 0x0C];
            vi[8] = 3;
            vi[9] = 1;
            recs[3] = Some(record(rs, 3, 3, REC_IN_USE, &[file_name(ROOT, "$Volume"), resident(AT_VOLUME_INFORMATION, &[], &vi)]));
            recs[4] = Some(record(rs, 4, 4, REC_IN_USE, &[file_name(ROOT, "$AttrDef")]));
            recs[5] = Some(record(rs, 5, 5, REC_IN_USE | REC_DIRECTORY, &[file_name(ROOT, ".")]));
            let bsize = self.clusters.div_ceil(8);
            recs[6] = Some(record(rs, 6, 6, REC_IN_USE, &[file_name(ROOT, "$Bitmap"), nonresident(AT_DATA, &[], 0, &one(bmr.0, bmr.1), (bmr.1 * cs, bsize, bsize))]));
            recs[7] = Some(record(rs, 7, 7, REC_IN_USE, &[file_name(ROOT, "$Boot"), nonresident(AT_DATA, &[], 0, &one(boot.0, boot.1), (boot.1 * cs, 8192, 8192))]));
            // $BadClus:$Bad: one hole over the whole volume, as NTFS formats it
            let bad: Vec<u16> = "$Bad".encode_utf16().collect();
            let vsize = self.clusters * cs;
            recs[8] = Some(record(rs, 8, 8, REC_IN_USE, &[file_name(ROOT, "$BadClus"), nonresident(AT_DATA, &bad, 0, &[Run { vcn: 0, lcn: None, len: self.clusters }], (vsize, vsize, vsize))]));
            for n in 9..12u64 {
                recs[n as usize] = Some(record(rs, n, n, REC_IN_USE, &[]));
            }
            // files
            for (fi, f) in self.files.iter().enumerate() {
                let num = file_recs[fi];
                let mut base_attrs = vec![file_name(f.parent, &f.name)];
                let mut list = list_entry(AT_FILE_NAME, &[], 0, num);
                let mut exts = ext_of[fi].iter().copied();
                let mut ext_recs: Vec<(u64, Vec<u8>)> = Vec::new();
                for a in &f.attrs {
                    for &(l, n) in &a.runs {
                        if let Some(l) = l {
                            set(&mut bm, l, n);
                        }
                    }
                    let total: u64 = a.runs.iter().map(|r| r.1).sum();
                    let mut cuts = vec![0usize];
                    cuts.extend(a.split.iter().copied());
                    cuts.push(a.runs.len());
                    let mut vcn = 0u64;
                    for w in cuts.windows(2) {
                        let seg = runs_from(vcn, &a.runs[w[0]..w[1]]);
                        let mut block = nonresident(a.ty, &a.name, vcn, &seg, (total * cs, total * cs, total * cs));
                        // a stream with holes is sparse: every segment carries
                        // the flag, the VCN-0 one the clusters really allocated
                        if a.runs.iter().any(|r| r.0.is_none()) {
                            block[0x0C..0x0E].copy_from_slice(&ATTR_SPARSE.to_le_bytes());
                            if w[0] == 0 {
                                let real: u64 = a.runs.iter().filter(|r| r.0.is_some()).map(|r| r.1).sum();
                                block[0x40..0x48].copy_from_slice(&(real * cs).to_le_bytes());
                            }
                        }
                        if w[0] == 0 {
                            list.extend(list_entry(a.ty, &a.name, 0, num));
                            base_attrs.push(block);
                        } else {
                            let e = exts.next().unwrap();
                            list.extend(list_entry(a.ty, &a.name, vcn, e));
                            ext_recs.push((e, block));
                        }
                        vcn += seg.iter().map(|r| r.len).sum::<u64>();
                    }
                }
                if !ext_recs.is_empty() {
                    base_attrs.insert(1, resident(AT_ATTRIBUTE_LIST, &[], &list));
                }
                recs[num as usize] = Some(record(rs, num, num, REC_IN_USE, &base_attrs));
                for (e, block) in ext_recs {
                    recs[e as usize] = Some(record(rs, e, num, REC_IN_USE, &[block]));
                }
            }
            // lay the records out over the MFT runs, and the bitmap over its clusters
            let mut mft_bytes = vec![0u8; mft_size as usize];
            for (i, r) in recs.iter().enumerate() {
                if let Some(r) = r {
                    mft_bytes[i * rs..(i + 1) * rs].copy_from_slice(r);
                }
            }
            let mut pos = 0usize;
            for &(l, n) in &self.mft {
                let len = (n * cs) as usize;
                img[(l * cs) as usize..(l * cs) as usize + len].copy_from_slice(&mft_bytes[pos..pos + len]);
                pos += len;
            }
            let mirror = mft_bytes[..4 * rs].to_vec();
            img[(mirr.0 * cs) as usize..(mirr.0 * cs) as usize + mirror.len()].copy_from_slice(&mirror);
            img[(bmr.0 * cs) as usize..(bmr.0 * cs) as usize + bm.len()].copy_from_slice(&bm);
            // two clean restart pages, the first one newer
            let at = (log.0 * cs) as usize;
            img[at..at + 4096].copy_from_slice(&rs_page(2, LOG_NO_CLIENT, LOG_CLEAN));
            img[at + 4096..at + 8192].copy_from_slice(&rs_page(1, LOG_NO_CLIENT, LOG_CLEAN));
            (img, file_recs)
        }

        /// The byte offset of $LogFile's first restart page in `build`'s image.
        pub fn log_offset(&self) -> usize {
            (self.log_at * self.cluster()) as usize
        }
    }

    /// A $LogFile restart page whose restart area carries `lsn`, `clients`, `flags`.
    pub fn rs_page(lsn: u64, clients: u16, flags: u16) -> Vec<u8> {
        let mut page = vec![0u8; 4096];
        page[..4].copy_from_slice(b"RSTR");
        page[4..6].copy_from_slice(&0x1Eu16.to_le_bytes());
        page[6..8].copy_from_slice(&9u16.to_le_bytes());
        page[0x10..0x14].copy_from_slice(&4096u32.to_le_bytes());
        page[0x14..0x18].copy_from_slice(&4096u32.to_le_bytes());
        page[0x18..0x1A].copy_from_slice(&0x30u16.to_le_bytes());
        page[0x1A..0x1C].copy_from_slice(&1u16.to_le_bytes());
        page[0x1C..0x1E].copy_from_slice(&1u16.to_le_bytes());
        page[0x30..0x38].copy_from_slice(&lsn.to_le_bytes());
        page[0x30 + 0x0C..0x30 + 0x0E].copy_from_slice(&clients.to_le_bytes());
        page[0x30 + 0x0E..0x30 + 0x10].copy_from_slice(&flags.to_le_bytes());
        protect(&mut page, 0x1E);
        page
    }

    fn xorshift(s: &mut u64) -> u64 {
        let mut x = *s | 1;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *s = x;
        x
    }

    pub fn rnd(s: &mut u64, n: u64) -> u64 {
        xorshift(s) % n.max(1)
    }

    /// pull a run of up to 5 clusters out of a random free range, splitting it
    fn take(free: &mut Vec<(u64, u64)>, s: &mut u64) -> Option<(u64, u64)> {
        if free.is_empty() {
            return None;
        }
        let i = rnd(s, free.len() as u64) as usize;
        let (l, n) = free[i];
        let take = 1 + rnd(s, n.min(5));
        let off = rnd(s, n - take + 1);
        let at = l + off;
        let mut rem = Vec::new();
        if off > 0 {
            rem.push((l, off));
        }
        if off + take < n {
            rem.push((at + take, n - off - take));
        }
        free.splice(i..i + 1, rem);
        Some((at, take))
    }

    /// A small random volume (the shrink PBTs'): metadata packed low, then
    /// files of fragmented runs over the rest — sparse runs, named streams,
    /// attribute-list splits and, sometimes, a two-run $MFT whose later
    /// segment lives in an extension record.
    pub fn random_vol(seed: u64) -> TVol {
        let mut s = seed;
        // a 4Kn disk now and then: 1 KiB records then share a sector
        let (sector, spc) = if rnd(&mut s, 4) == 0 { (4096u64, 1u64) } else { (512, [1u64, 2, 4, 8][rnd(&mut s, 4) as usize]) };
        let cs = sector * spc;
        let (boot, mirr, mft_len, log) = (8192u64.div_ceil(cs), (4 * 1024u64).div_ceil(cs), (64 * 1024u64).div_ceil(cs), 8192u64.div_ceil(cs));
        // the bitmap's real size (a byte per 8 clusters) never exceeds 2
        // clusters at these sizes; reserve 2 so the layout arithmetic stays simple
        let bm = 2u64;
        let mft_at = boot + mirr;
        let frag = rnd(&mut s, 100) < 25 && mft_len >= 4;
        let mft0 = if frag { mft_len / 2 } else { mft_len };
        let log_slot = mft_at + mft0;
        let bitmap_at = log_slot + log;
        let gap = if frag { rnd(&mut s, 6) } else { 0 };
        let mft1_at = bitmap_at + bm + gap;
        let mft = if frag { vec![(mft_at, mft0), (mft1_at, mft_len - mft0)] } else { vec![(mft_at, mft_len)] };
        let meta_end = if frag { mft1_at + (mft_len - mft0) } else { bitmap_at + bm };
        let files_area = 24 + rnd(&mut s, 280);
        let clusters = meta_end + files_area;
        let mut free = vec![(meta_end, files_area)];
        if gap > 0 {
            free.push((bitmap_at + bm, gap));
        }
        // Windows puts $LogFile mid-volume: now and then it sits at the end,
        // so a shrink moves a record $MFTMirr mirrors
        let log_at = if rnd(&mut s, 100) < 30 {
            free[0].1 -= log;
            free.push((log_slot, log));
            clusters - log
        } else {
            log_slot
        };
        // now and then the mirror or $MFT itself sits at the top of the
        // volume, so a shrink must move them; the low slots they leave join
        // the free space
        let mirr_at = if free[0].1 >= mirr + 8 && rnd(&mut s, 100) < 12 {
            let at = free[0].0 + free[0].1 - mirr;
            free[0].1 -= mirr;
            free.push((boot, mirr));
            Some(at)
        } else {
            None
        };
        let mft = if free[0].1 >= mft_len + 8 && rnd(&mut s, 100) < 12 {
            let at = free[0].0 + free[0].1 - mft_len;
            free[0].1 -= mft_len;
            free.push((mft_at, mft0));
            if frag {
                free.push((mft1_at, mft_len - mft0));
                vec![(at, mft0), (at + mft0, mft_len - mft0)]
            } else {
                vec![(at, mft_len)]
            }
        } else {
            mft
        };
        let mut files = Vec::new();
        for fi in 0..1 + rnd(&mut s, 5) {
            let mut attrs = Vec::new();
            for ai in 0..1 + rnd(&mut s, 2) {
                let (ty, name) = if ai == 0 {
                    (AT_DATA, String::new())
                } else if rnd(&mut s, 100) < 40 {
                    (AT_INDEX_ALLOCATION, "$I30".to_string())
                } else {
                    (AT_DATA, "ads".to_string())
                };
                let mut runs = Vec::new();
                for _ in 0..1 + rnd(&mut s, 6) {
                    if rnd(&mut s, 100) < 15 {
                        runs.push((None, 1 + rnd(&mut s, 4)));
                    } else if let Some((l, n)) = take(&mut free, &mut s) {
                        runs.push((Some(l), n));
                    }
                }
                if runs.is_empty() {
                    break;
                }
                // bounded so the generated files always fit the 64-record MFT
                let split: Vec<usize> = (1..runs.len()).filter(|_| rnd(&mut s, 100) < 20).take(2).collect();
                attrs.push(TAttr { ty, name: name.encode_utf16().collect(), runs, split });
            }
            if attrs.is_empty() {
                attrs.push(TAttr { ty: AT_DATA, name: vec![], runs: vec![(None, 1)], split: vec![] });
            }
            files.push(TFile { name: format!("f{fi}"), parent: ROOT, attrs });
        }
        TVol { sector, spc, clusters, rec_size: 1024, mft, mft_split: frag, mirr_at, bitmap_at, log_at, files }
    }

    /// Every attribute's bytes through its runs (sparse as zeros), by (base,
    /// type, name) — what a shrink must keep. $BadClus:$Bad is a hole a
    /// shrink cuts, not data.
    pub fn contents(m: &Map, img: &[u8], cs: u64) -> std::collections::BTreeMap<(u64, u32, Vec<u16>), Vec<u8>> {
        let mut out: std::collections::BTreeMap<(u64, u32, Vec<u16>), Vec<u8>> = Default::default();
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
}

/// The first non-resident attribute's runs and the first resident value in
/// a fixed-up record: what a record edit's test inspects.
#[cfg(test)]
pub(crate) fn parse_attrs_for_test(rec: &[u8], num: u64) -> (Vec<Run>, Vec<u8>) {
    let attrs = parse_attrs(rec, num, u64::MAX >> 16).unwrap();
    let runs = attrs.iter().find_map(|a| if let Body::NonResident { runs, .. } = &a.body { Some(runs.clone()) } else { None }).unwrap();
    let value = attrs.iter().find_map(|a| if let Body::Resident(v) = a.body { Some(v.to_vec()) } else { None }).unwrap();
    (runs, value)
}

#[cfg(test)]
mod tests {
    use super::testvol::*;
    use super::*;

    fn reader(img: &[u8], sector: u64) -> impl FnMut(u64, &mut [u8]) -> Result<(), String> + '_ {
        move |off: u64, buf: &mut [u8]| {
            assert!(off.is_multiple_of(sector) && (buf.len() as u64).is_multiple_of(sector), "unaligned read {off}+{}", buf.len());
            let s = img.get(off as usize..off as usize + buf.len()).ok_or("read past the image")?;
            buf.copy_from_slice(s);
            Ok(())
        }
    }

    fn vol(sector: u64, spc: u64) -> TVol {
        TVol {
            sector,
            spc,
            clusters: 2048,
            rec_size: 1024,
            mft: vec![(64, (64 * 1024u64).div_ceil(sector * spc))],
            mft_split: false,
            mirr_at: None,
            bitmap_at: 40,
            log_at: 48,
            files: Vec::new(),
        }
    }

    fn attr(ty: u32, name: &str, runs: &[(Option<u64>, u64)], split: &[usize]) -> TAttr {
        TAttr { ty, name: name.encode_utf16().collect(), runs: runs.to_vec(), split: split.to_vec() }
    }

    fn walk(v: &TVol) -> (Map, Vec<u8>, Vec<u8>) {
        let (img, _) = v.build();
        let mut rd = reader(&img, v.sector);
        let m = read_map(&mut rd, v.sector).unwrap();
        let bm = volume_bitmap(&mut rd, &m).unwrap();
        drop(rd);
        (m, bm, img)
    }

    #[test]
    fn runs_round_trip_with_sparse_and_backward_deltas() {
        let runs = runs_from(7, &[(Some(1000), 3), (None, 5), (Some(10), 300), (Some(70_000), 1), (None, 1 << 20), (Some(2), 2)]);
        let enc = encode_runs(&runs);
        let (dec, end) = decode_runs(&enc, 7, 1 << 20).unwrap();
        assert_eq!(dec, runs);
        assert_eq!(end, 7 + 3 + 5 + 300 + 1 + (1 << 20) + 2);
        // the sparse run carries no delta: the run after it is relative to 1000
        assert_eq!(enc[4], 0x01, "a sparse run's header has no offset nibble");
    }

    #[test]
    fn decode_refuses_what_it_cannot_trust() {
        let enc = encode_runs(&runs_from(0, &[(Some(100), 10)]));
        assert!(decode_runs(&enc, 0, 109).is_err(), "a run past the volume's end");
        assert!(decode_runs(&enc[..enc.len() - 1], 0, 1000).is_err(), "no terminator");
        assert!(decode_runs(&[0x11, 0, 5, 0], 0, 1000).is_err(), "a zero-length run");
        assert!(decode_runs(&[0x91, 1, 1, 0], 0, 1000).is_err(), "a 9-byte offset field");
        // a negative LCN: delta -1 from 0
        assert!(decode_runs(&[0x11, 1, 0xFF, 0], 0, 1000).is_err());
        // a length with its sign bit set: Windows reads 0x80 as -128 (chkdsk
        // calls the attribute corrupt), so it is never 128 clusters
        assert!(decode_runs(&[0x11, 0x80, 0x10, 0], 0, 1000).is_err());
    }

    #[test]
    fn lengths_are_encoded_as_signed_numbers() {
        // 127 fits a byte; 128 and 0x8000 need a zero byte above them, as
        // Windows writes them (seen on a real volume: `32 80 00 ...`)
        for (len, bytes) in [(127u64, 1usize), (128, 2), (255, 2), (0x7FFF, 2), (0x8000, 3)] {
            let enc = encode_runs(&runs_from(0, &[(Some(1), len)]));
            assert_eq!((enc[0] & 0xF) as usize, bytes, "length {len}");
            assert_eq!(decode_runs(&enc, 0, 1 << 20).unwrap().0, runs_from(0, &[(Some(1), len)]));
        }
    }

    #[test]
    fn fixup_detects_a_torn_stride() {
        let mut r = record(1024, 30, 30, REC_IN_USE, &[]);
        let mut ok = r.clone();
        assert_eq!(fixup(&mut ok, b"FILE"), Ok(true));
        assert_eq!(&ok[510..512], &[0, 0], "the saved words are back");
        r[1022] ^= 1;
        assert!(fixup(&mut r, b"FILE").is_err());
        let mut other = vec![0u8; 1024];
        assert_eq!(fixup(&mut other, b"FILE"), Ok(false));
    }

    #[test]
    fn a_plain_volume_maps_exactly_and_checks_clean() {
        for (sector, spc) in [(512, 1), (512, 8), (4096, 1)] {
            let mut v = vol(sector, spc);
            v.files = vec![
                // the second run lies before the first (a negative delta), past the MFT's 64..192
                TFile { name: "a.bin".into(), parent: ROOT, attrs: vec![attr(AT_DATA, "", &[(Some(200), 10), (Some(195), 5)], &[])] },
                TFile { name: "b".into(), parent: ROOT, attrs: vec![attr(AT_DATA, "", &[(Some(300), 1), (None, 40), (Some(301), 2)], &[]), attr(AT_DATA, "ads", &[(Some(400), 7)], &[])] },
                TFile { name: "dir".into(), parent: ROOT, attrs: vec![attr(AT_INDEX_ALLOCATION, "$I30", &[(Some(500), 4)], &[]), attr(AT_BITMAP, "$I30", &[(Some(504), 1)], &[])] },
            ];
            let (m, bm, _) = walk(&v);
            assert_eq!(check(&m, &bm), Vec::<String>::new(), "sector {sector} spc {spc}");
            let s = summary(&m);
            assert_eq!(s.sparse_runs, 2, "b's hole and $BadClus:$Bad");
            let b = m.records.iter().find(|r| r.names.iter().any(|n| name_str(&n.name) == "b")).unwrap();
            let ads = attr_segments(&m, b.num, AT_DATA, &"ads".encode_utf16().collect::<Vec<_>>());
            assert_eq!(ads.len(), 1);
            assert_eq!(ads[0].runs, vec![Run { vcn: 0, lcn: Some(400), len: 7 }]);
            assert_eq!(root_file(&m, "A.BIN"), Some(24));
            assert_eq!(m.volume_info, Some((3, 1, 0)));
        }
    }

    #[test]
    fn attribute_lists_and_a_fragmented_mft_are_followed() {
        let mut v = vol(512, 1);
        v.mft = vec![(64, 40), (900, 40), (1500, 48)];
        v.mft_split = true;
        v.files = vec![TFile {
            name: "frag".into(),
            parent: ROOT,
            attrs: vec![attr(AT_DATA, "", &[(Some(1000), 2), (Some(1010), 2), (None, 9), (Some(1020), 2), (Some(1030), 2)], &[2, 4])],
        }];
        let (m, bm, _) = walk(&v);
        assert_eq!(check(&m, &bm), Vec::<String>::new());
        assert_eq!(m.mft_runs.len(), 3, "$MFT's runs come from record 0 and its extension record 16");
        let segs = attr_segments(&m, 24, AT_DATA, &[]);
        assert_eq!(segs.iter().map(|s| (s.rec, s.lowest_vcn)).collect::<Vec<_>>(), vec![(24, 0), (25, 4), (26, 15)]);
        assert_eq!(summary(&m).extension_records, 3);
        // a reused slot: same number, another generation — the list entry and
        // the extension's base reference no longer prove the link
        let ext = m.records.iter().position(|r| r.num == 25).unwrap();
        let mut reused = m.clone();
        reused.records[ext].seq = 2;
        assert!(check(&reused, &bm).iter().any(|s| s.contains("record 25")), "{:?}", check(&reused, &bm));
        // the boot sector pointing at the mirror's stale record 0 (its $DATA
        // starts at the real MFT) is refused, not followed
        let (img, _) = v.build();
        let mut stale = img.clone();
        let mirr_lcn = le(&img, 0x38, 8).unwrap();
        stale[0x30..0x38].copy_from_slice(&mirr_lcn.to_le_bytes());
        assert!(read_map(&mut reader(&stale, 512), 512).is_err_and(|e| e.contains("puts the MFT at cluster")));
        // a nonzero base reference to the record itself (record 24, the file;
        // the field sits clear of the fixup words)
        let mut selfref = img.clone();
        let at = (900 * 512 + (24 - 20) * 1024) as usize + 0x20; // the MFT's second run holds records 20..
        selfref[at..at + 8].copy_from_slice(&(24u64 | 1 << 48).to_le_bytes());
        assert!(read_map(&mut reader(&selfref, 512), 512).is_err_and(|e| e.contains("names itself")));
        // an attribute list out of order, repeated or unaligned is refused
        let e = |ty, vcn| list_entry(ty, &[], vcn, 30);
        assert!(list_entries(&[e(AT_DATA, 0), e(AT_DATA, 4)].concat(), 24).is_ok());
        assert!(list_entries(&[e(AT_DATA, 0), e(AT_DATA, 0)].concat(), 24).is_err(), "a repeated entry");
        assert!(list_entries(&[e(AT_DATA, 4), e(AT_DATA, 0)].concat(), 24).is_err(), "VCNs descending");
        assert!(list_entries(&[e(AT_DATA, 0), e(AT_FILE_NAME, 0)].concat(), 24).is_err(), "types descending");
        let mut odd = e(AT_DATA, 0);
        odd[4] = 0x1C;
        assert!(list_entries(&odd[..0x1C], 24).is_err(), "an unaligned entry");
        // a sparse stream's TotalAllocated must be what its runs hold
        let mut tot = m.clone();
        let i = tot.segments.iter().position(|s| s.base == 24 && s.lowest_vcn == 0).unwrap();
        assert_eq!(tot.segments[i].total, Some(8 * 512), "the generator writes it");
        tot.segments[i].total = Some(9 * 512);
        assert!(check(&tot, &bm).iter().any(|s| s.contains("total allocated")), "{:?}", check(&tot, &bm));
        // the same hole without the sparse flag is lost data
        let mut plain = m.clone();
        plain.segments.iter_mut().filter(|s| s.base == 24).for_each(|s| s.flags = 0);
        assert!(check(&plain, &bm).iter().any(|s| s.contains("neither sparse nor compressed")), "{:?}", check(&plain, &bm));
        // a boot sector whose $MFTMirr pointer names other clusters
        let mut mirr = m.clone();
        mirr.geom.mft_mirr_lcn += 1;
        assert!(check(&mirr, &bm).iter().any(|s| s.contains("$MFTMirr")), "{:?}", check(&mirr, &bm));
        // a second attribute in a listed extension record still needs its own entry
        let mut extra = m.clone();
        extra.records[ext].attrs.push(AttrKey { ty: AT_BITMAP, name: Vec::new(), lowest_vcn: 0, instance: 7 });
        assert!(check(&extra, &bm).iter().any(|s| s.contains("record 25 holds 0xb0 at VCN 0 for record 24")), "{:?}", check(&extra, &bm));
        // and every entry must name an attribute that is there, instance and all
        let mut ghost = m.clone();
        let base = ghost.records.iter().position(|r| r.num == 24).unwrap();
        ghost.records[base].list[0].instance = 9;
        assert!(check(&ghost, &bm).iter().any(|s| s.contains("in itself, which does not hold it")), "{:?}", check(&ghost, &bm));
        let mut stale = m.clone();
        stale.records[ext].base_seq = 2;
        assert!(check(&stale, &bm).iter().any(|s| s.contains("not listed by its base record 24")), "{:?}", check(&stale, &bm));
        // a sparse first segment does not make an ordinary continuation holey
        let mut mixed = m.clone();
        mixed.segments.iter_mut().filter(|s| s.base == 24 && s.lowest_vcn == 15).for_each(|s| s.flags = 0);
        assert!(check(&mixed, &bm).iter().any(|s| s.contains("the segment at VCN 15 has flags")), "{:?}", check(&mixed, &bm));
        // many attributes mapping one long run: still reported, and the
        // bitmap pass fills each cluster once
        let mut many = m.clone();
        let one = many.segments.iter().find(|s| s.base == 24 && s.lowest_vcn == 0).unwrap().clone();
        many.segments.extend(std::iter::repeat_n(one, 10_000));
        assert!(check(&many, &bm).iter().any(|s| s.contains("belong to record 24")));
        // an attribute list past the read limit is refused, not cut short
        let big = Attr { ty: AT_ATTRIBUTE_LIST, name: Vec::new(), flags: 0, instance: 0, body: Body::NonResident { lowest_vcn: 0, end_vcn: 1, sizes: (512, (1 << 24) + 8, 0), total: None, runs: Vec::new() } };
        let mut never = |_: u64, _: &mut [u8]| -> Result<(), String> { unreachable!() };
        assert!(whole_value(&mut never, &m.geom, &big, 1 << 24).is_err_and(|e| e.contains("more than")));
    }

    #[test]
    fn a_resident_value_must_follow_its_header_and_name() {
        let n: Vec<u16> = "n".encode_utf16().collect();
        let rec = |mut a: Vec<u8>, patch: &[(usize, u16)]| {
            for &(at, v) in patch {
                a[at..at + 2].copy_from_slice(&v.to_le_bytes());
            }
            let mut r = vec![0u8; 1024];
            r[0x14..0x16].copy_from_slice(&0x38u16.to_le_bytes());
            let end = 0x38 + a.len();
            r[0x38..end].copy_from_slice(&a);
            r[end..end + 4].copy_from_slice(&AT_END.to_le_bytes());
            r[0x18..0x1C].copy_from_slice(&((end + 8) as u32).to_le_bytes());
            r
        };
        let res = resident(AT_VOLUME_INFORMATION, &n, &[0; 12]);
        assert!(parse_attrs(&rec(res.clone(), &[]), 3, 100).is_ok());
        // value inside the header, over the name, unaligned; name in the header
        for (patch, what) in [((0x14, 0x10), "offset"), ((0x14, 0x18), "name offset"), ((0x14, 0x19), "offset"), ((0x0A, 0x0C), "name offset")] {
            assert!(parse_attrs(&rec(res.clone(), &[patch]), 3, 100).is_err_and(|e| e.contains(what)), "{patch:?}");
        }
        // an empty value's offset reads nothing
        assert!(parse_attrs(&rec(res.clone(), &[(0x10, 0), (0x14, 0)]), 3, 100).is_ok());
        // a non-resident name over its header or its mapping pairs
        let nr = nonresident(AT_DATA, &n, 0, &[Run { vcn: 0, lcn: Some(10), len: 2 }], (1024, 1024, 1024));
        assert!(parse_attrs(&rec(nr.clone(), &[]), 30, 100).is_ok());
        let moff = le(&nr, 0x20, 2).unwrap() as u16;
        for patch in [(0x0A, 0x20), (0x0A, moff - 1)] {
            assert!(parse_attrs(&rec(nr.clone(), &[patch]), 30, 100).is_err_and(|e| e.contains("name offset")), "{patch:?}");
        }
    }

    #[test]
    fn check_finds_cross_links_and_bitmap_mismatches() {
        let mut v = vol(512, 1);
        v.files = vec![
            TFile { name: "x".into(), parent: ROOT, attrs: vec![attr(AT_DATA, "", &[(Some(200), 10)], &[])] },
            TFile { name: "y".into(), parent: ROOT, attrs: vec![attr(AT_DATA, "", &[(Some(205), 10)], &[])] },
        ];
        let (m, mut bm, _) = walk(&v);
        let p = check(&m, &bm);
        assert!(p.iter().any(|s| s.contains("clusters 205..210 belong to record 24")), "{p:?}");
        v.files.truncate(1);
        let (m, bm2, _) = walk(&v);
        assert!(check(&m, &bm2).is_empty());
        bm = bm2.clone();
        bm[300 / 8] |= 1 << (300 % 8);
        assert!(check(&m, &bm).iter().any(|s| s.contains("300..301 are allocated in $Bitmap")));
        bm = bm2;
        bm[205 / 8] &= !(1 << (205 % 8));
        assert!(check(&m, &bm).iter().any(|s| s.contains("205..206 hold attribute data but are free")));
    }

    #[test]
    fn a_torn_in_use_record_fails_the_walk() {
        let mut v = vol(512, 1);
        v.files = vec![TFile { name: "x".into(), parent: ROOT, attrs: vec![attr(AT_DATA, "", &[(Some(200), 10)], &[])] }];
        let (mut img, recs) = v.build();
        let off = (64 * 512 + recs[0] * 1024 + 510) as usize;
        img[off] ^= 0x55;
        let mut rd = reader(&img, 512);
        let e = read_map(&mut rd, 512).unwrap_err();
        assert!(e.contains("record 24") && e.contains("torn"), "{e}");
    }

    #[test]
    fn health_reads_the_volume_the_log_and_hiberfil() {
        let mut v = vol(512, 1);
        v.files = vec![TFile { name: "hiberfil.sys".into(), parent: ROOT, attrs: vec![attr(AT_DATA, "", &[(Some(700), 4)], &[])] }];
        let (mut img, _) = v.build();
        img[700 * 512..700 * 512 + 4].copy_from_slice(b"HIBR");
        let mut rd = reader(&img, 512);
        let m = read_map(&mut rd, 512).unwrap();
        let h = health(&mut rd, &m);
        assert_eq!(h.hiberfil, Some(Ok(*b"HIBR")));
        // the name found in an extension record still leads to the file
        let mut moved = m.clone();
        let hib = root_file(&m, "hiberfil.sys").unwrap();
        let i = moved.records.iter().position(|r| r.num == hib).unwrap();
        let names = std::mem::take(&mut moved.records[i].names);
        let mut ext = moved.records[i].clone();
        (ext.num, ext.base, ext.names) = (999, hib, names);
        moved.records.push(ext);
        assert_eq!(root_file(&moved, "HIBERFIL.SYS"), Some(hib));
        // two files claiming the name: unknown, never the first one's answer
        let mut twin = moved.records[i].clone();
        (twin.num, twin.base, twin.names) = (998, 998, moved.records.last().unwrap().names.clone());
        moved.records.push(twin);
        let ht = health(&mut rd, &moved);
        assert!(matches!(ht.hiberfil, Some(Err(_))), "{:?}", ht.hiberfil);
        // no root folder: "no hiberfil.sys" proves nothing
        let mut rootless = m.clone();
        rootless.records.retain(|r| r.num != ROOT && r.num != hib);
        assert!(matches!(health(&mut rd, &rootless).hiberfil, Some(Err(_))));
        assert!(check(&rootless, &volume_bitmap(&mut rd, &m).unwrap()).iter().any(|s| s.contains("record 5")));
        assert_eq!(h.log.as_ref().map(|l| (l.flags, l.clients, l.lsn)), Ok((LOG_CLEAN, LOG_NO_CLIENT, 2)));
        // a restart page of an LFS version this does not know fails closed
        let mut hl = h.clone();
        if let Ok(l) = hl.log.as_mut() {
            (l.major, l.minor) = (3, 0);
        }
        assert_eq!(health_problems(&hl, |_| false).len(), 1);
        // the modified-by-chkdsk flag is pending work too
        let mut hv = h.clone();
        hv.volume = Some((3, 1, 0x8000));
        assert_eq!(health_problems(&hv, |_| false).len(), 1);
        // an unreadable hiberfil.sys is unknown, never "no image"
        let mut bad = img.clone();
        bad.truncate(700 * 512);
        let mut brd = reader(&bad, 512);
        let hb = health(&mut brd, &m);
        assert!(matches!(hb.hiberfil, Some(Err(_))), "{:?}", hb.hiberfil);
        assert!(health_problems(&hb, |_| false).iter().any(|s| s.contains("hiberfil.sys cannot be read")));
        // the newer restart page decides: a dirty second page with the higher
        // LSN is not clean; a torn or foreign page fails closed
        let at = v.log_offset();
        let with = |second: Vec<u8>| {
            let mut i = img.clone();
            i[at + 4096..at + 8192].copy_from_slice(&second);
            let mut r = reader(&i, 512);
            health_problems(&health(&mut r, &m), |_| false)
        };
        assert!(with(rs_page(1, 0, 0)).is_empty(), "an older dirty page is history");
        assert_eq!(with(rs_page(3, 0, 0)).len(), 1, "a newer dirty page");
        let mut torn = rs_page(3, LOG_NO_CLIENT, LOG_CLEAN);
        torn[511] ^= 1;
        assert_eq!(with(torn).len(), 1, "a torn page");
        let mut chkd = rs_page(3, LOG_NO_CLIENT, LOG_CLEAN);
        chkd[..4].copy_from_slice(b"CHKD");
        assert_eq!(with(chkd).len(), 1, "a CHKD page");
        let p = health_problems(&h, |s| s == b"HIBR");
        assert_eq!(p.len(), 1, "{p:?}");
        assert!(health_problems(&h, |_| false).is_empty());
        // the clean flag settles it even with NTFS's client still listed (what
        // Windows leaves after a dismount); a client in use without it does not
        let mut h = h;
        for (flags, clients, clean) in [(LOG_CLEAN, LOG_NO_CLIENT, true), (LOG_CLEAN, 0, true), (0, LOG_NO_CLIENT, true), (0, 0, false)] {
            if let Ok(l) = h.log.as_mut() {
                (l.flags, l.clients) = (flags, clients);
            }
            assert_eq!(health_problems(&h, |_| false).is_empty(), clean, "flags {flags:#x} clients {clients:#x}");
        }
    }

    #[test]
    fn host_checks_refuse_what_the_walk_cannot_read() {
        let v = vol(512, 1);
        let (img, _) = v.build();
        let boot = img[..512].to_vec();
        // the boot sector counts the image's sectors; the backup boot sector
        // takes one more
        let len = v.clusters * 512 + 512;
        let fs_of = |h: &Host| host_checks(3, h).into_iter().find(|c| c.id == "fs").unwrap().status;
        let mut h = Host { boot: Ok(boot.clone()), length: len, sector: 512, running_windows: Some(false) };
        assert_eq!(host_checks(3, &h).iter().map(|c| c.status).collect::<Vec<_>>(), vec![Status::Ok, Status::Ok]);
        h.length = v.clusters * 512 - 1;
        assert_eq!(fs_of(&h), Status::Fail, "an NTFS larger than its partition");
        h.length = len - 512;
        assert_eq!(fs_of(&h), Status::Fail, "a partition cut off before its backup boot sector");
        h.length = len;
        h.sector = 4096;
        assert_eq!(fs_of(&h), Status::Fail, "a sector size the boot sector does not state");
        h.sector = 512;
        let mut fve = boot.clone();
        fve[3..11].copy_from_slice(bitlocker::FVE_SIGNATURE);
        h.boot = Ok(fve);
        assert_eq!(fs_of(&h), Status::Fail, "BitLocker");
        h.boot = Ok(vec![0; 512]);
        assert_eq!(fs_of(&h), Status::Fail, "not NTFS");
        h.boot = Err("io".into());
        assert_eq!(fs_of(&h), Status::Fail, "unreadable");
        h.boot = Ok(boot);
        for (running, want) in [(Some(true), Status::Fail), (None, Status::Fail), (Some(false), Status::Ok)] {
            h.running_windows = running;
            assert_eq!(host_checks(3, &h)[1].status, want, "{running:?}");
        }
    }

    #[test]
    fn the_verdict_puts_inconsistency_first() {
        let some = vec!["x".to_string()];
        assert_eq!(Verdict::of(&[], &[]), Verdict::Clean);
        assert_eq!(Verdict::of(&[], &some), Verdict::NotQuiescent);
        assert_eq!(Verdict::of(&some, &some), Verdict::Inconsistent);
        assert_eq!(Verdict::of(&some, &[]).code(), 3);
        assert_eq!((Verdict::Clean.code(), Verdict::NotQuiescent.code()), (0, 2));
    }
}
