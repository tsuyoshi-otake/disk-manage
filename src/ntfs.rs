//! Read the NTFS allocation bitmap back from the raw disk, for `partmove move`.
//!
//! FSCTL_GET_VOLUME_BITMAP cannot do it: on a handle that already holds
//! FSCTL_LOCK_VOLUME it fails with ERROR_NOT_READY, and taking it before the
//! lock races filesystem writes. The volume is read from the disk instead —
//! after lock + dismount it is quiescent, so $Bitmap's non-resident data is a
//! faithful cluster map. The reader only ever touches two MFT records ($Volume
//! for the dirty flag, $Bitmap for the runlist), never follows attribute lists
//! and never trusts anything it cannot fully validate: Ok(None) means "copy the
//! whole partition", Err is reserved for an actual read failure.

use crate::clone::NtfsGeom;

const ATTR_LIST: u32 = 0x20;
const ATTR_VOLUME_INFO: u32 = 0x70;
const ATTR_DATA: u32 = 0x80;
const ATTR_END: u32 = 0xFFFF_FFFF;

/// A partition-relative read: `read(off, buf)` fills `buf` from the volume;
/// offsets and lengths are whole sectors.
pub(crate) type Read<'a> = dyn FnMut(u64, &mut [u8]) -> Result<(), String> + 'a;

/// Read the boot sector and, when it is NTFS, walk the $Bitmap MFT record's
/// runlist and return (bitmap bytes, cluster count) in the FSCTL format — bit i
/// is cluster i, LSB first. `read(off, buf)` reads partition-relative bytes;
/// offsets and buffer lengths are whole `sector`s. Ok(None) on anything the
/// parser does not understand — the caller then copies the whole partition.
pub fn raw_bitmap(read: &mut Read<'_>, sector: u64) -> Result<Option<(Vec<u8>, u64)>, String> {
    let mut boot = vec![0u8; sector as usize];
    read(0, &mut boot)?;
    let Some(geom) = NtfsGeom::parse(&boot) else {
        return Ok(None);
    };
    let cs = geom.cluster_size;
    let Some(mft_lcn) = le(&boot, 0x30, 8) else {
        return Ok(None);
    };
    // clusters per MFT record: positive is that many clusters, negative -v is
    // 2^v bytes
    let rec_size = match boot[0x40] as i8 {
        v if v < 0 => 1u64.checked_shl((-v) as u32),
        v => (v as u64).checked_mul(cs),
    };
    let Some(rec_size) = rec_size.filter(|r| r.is_power_of_two() && (1024..=4096).contains(r)) else {
        return Ok(None);
    };
    let clusters = geom.clusters();
    // runlist LCNs are signed deltas: a volume this size cannot be walked anyway
    if clusters == 0 || clusters >= i64::MAX as u64 {
        return Ok(None);
    }
    // the first 16 MFT records sit contiguously at mft_lcn, inside the volume
    let at = |n: u64| mft_lcn.saturating_mul(cs).saturating_add(n * rec_size);
    if at(7) > clusters.saturating_mul(cs) {
        return Ok(None);
    }
    // $Volume (record 3): a dirty volume replays its log on mount and may touch
    // clusters the on-disk bitmap calls free — do not sparse-copy it
    let Some(vol) = record(read, at(3), rec_size, sector)? else {
        return Ok(None);
    };
    match volume_flags(&vol) {
        Some(f) if f & 1 == 0 => {}
        _ => return Ok(None),
    }
    let Some(bm) = record(read, at(6), rec_size, sector)? else {
        return Ok(None);
    };
    let Some(bitmap) = bitmap_data(read, &bm, clusters, cs, sector)? else {
        return Ok(None);
    };
    Ok(Some((bitmap, clusters)))
}

/// `buf.len()` partition-relative bytes at `off`, always through whole-sector
/// reads — the disk side is unbuffered and rejects anything not sector-aligned
/// in both offset and length (a 1 KiB MFT record on a 4Kn disk sits mid-sector).
pub(crate) fn read_bytes(read: &mut Read<'_>, off: u64, buf: &mut [u8], sector: u64) -> Result<(), String> {
    let ss = sector as usize;
    let mut cur = off - off % sector;
    let mut skip = (off - cur) as usize;
    if skip == 0 && buf.len().is_multiple_of(ss) {
        let mut at = 0usize;
        while at < buf.len() {
            let n = (buf.len() - at).min(4 << 20);
            read(cur + at as u64, &mut buf[at..at + n])?;
            at += n;
        }
        return Ok(());
    }
    let mut sec = vec![0u8; ss];
    let mut at = 0usize;
    while at < buf.len() {
        read(cur, &mut sec)?;
        let take = (ss - skip).min(buf.len() - at);
        buf[at..at + take].copy_from_slice(&sec[skip..skip + take]);
        at += take;
        cur += sector;
        skip = 0;
    }
    Ok(())
}

/// One MFT record with the update-sequence fixup applied; None on anything that
/// is not a sane in-use FILE record (bad signature, torn sector, malformed USA).
fn record(read: &mut Read<'_>, off: u64, size: u64, sector: u64) -> Result<Option<Vec<u8>>, String> {
    let mut rec = vec![0u8; size as usize];
    read_bytes(read, off, &mut rec, sector)?;
    if &rec[..4] != b"FILE" || rec[0x16] & 1 == 0 {
        return Ok(None);
    }
    let (Some(usa_off), Some(cnt)) = (le(&rec, 0x04, 2), le(&rec, 0x06, 2)) else {
        return Ok(None);
    };
    let (usa_off, cnt) = (usa_off as usize, cnt as usize);
    // the array is the sequence number plus one saved word per 512-byte stride
    if cnt < 2 || !(size as usize).is_multiple_of(cnt - 1) || size as usize / (cnt - 1) != 512 || usa_off + 2 * cnt > size as usize {
        return Ok(None);
    }
    for i in 1..cnt {
        if rec[i * 512 - 2..i * 512] != rec[usa_off..usa_off + 2] {
            return Ok(None);
        }
    }
    for i in 1..cnt {
        let saved = [rec[usa_off + 2 * i], rec[usa_off + 2 * i + 1]];
        rec[i * 512 - 2..i * 512].copy_from_slice(&saved);
    }
    Ok(Some(rec))
}

/// One parsed attribute header; `value`/`runs` borrow the record.
struct Attr<'a> {
    ty: u32,
    non_res: u8,
    name_len: u8,
    flags: u16,
    value: &'a [u8],
    lowest_vcn: u64,
    runs: &'a [u8],
    real: u64,
}

/// The record's attributes, up to the end marker. Every length is bounds
/// checked; a truncated or malformed header ends the walk with None.
fn attrs(rec: &[u8]) -> Option<Vec<Attr<'_>>> {
    let mut out = Vec::new();
    let mut pos = le(rec, 0x14, 2)? as usize;
    loop {
        let head = rec.get(pos..pos + 0x10)?;
        let ty = le(head, 0, 4)? as u32;
        if ty == ATTR_END {
            return Some(out);
        }
        let len = le(head, 4, 4)? as usize;
        let a = rec.get(pos..pos.checked_add(len)?)?;
        if len < 0x10 {
            return None;
        }
        let (non_res, name_len, flags) = (a[8], a[9], le(a, 0x0C, 2)? as u16);
        let (mut value, mut lowest_vcn, mut runs, mut real) = (&a[..0], 0, &a[..0], 0);
        if non_res == 0 {
            if len < 0x18 {
                return None;
            }
            let (vlen, voff) = (le(a, 0x10, 4)? as usize, le(a, 0x14, 2)? as usize);
            value = a.get(voff..voff.checked_add(vlen)?)?;
        } else {
            if len < 0x40 {
                return None;
            }
            lowest_vcn = le(a, 0x10, 8)?;
            real = le(a, 0x30, 8)?;
            runs = a.get(le(a, 0x20, 2)? as usize..)?;
        }
        out.push(Attr { ty, non_res, name_len, flags, value, lowest_vcn, runs, real });
        pos += len;
    }
}

/// flags of the resident $VOLUME_INFORMATION attribute; bit 0 is the dirty flag.
/// None when the attribute is missing or malformed — treated like dirty.
fn volume_flags(rec: &[u8]) -> Option<u16> {
    for a in attrs(rec)? {
        if a.ty == ATTR_LIST {
            return None;
        }
        if a.ty == ATTR_VOLUME_INFO && a.non_res == 0 {
            return Some(le(a.value, 0x0A, 2)? as u16);
        }
    }
    None
}

/// Concatenate the unnamed non-resident $DATA stream's runs into the bitmap
/// bytes. None when there is no usable stream or it is malformed: an attribute
/// list, a sparse run, a run outside the volume, or a data size that cannot
/// hold one bit per cluster.
fn bitmap_data(read: &mut Read<'_>, rec: &[u8], clusters: u64, cs: u64, sector: u64) -> Result<Option<Vec<u8>>, String> {
    let need = clusters.div_ceil(8);
    let Some(list) = attrs(rec) else {
        return Ok(None);
    };
    for a in list {
        if a.ty == ATTR_LIST {
            return Ok(None); // attribute bodies in other records cannot be followed
        }
        if a.ty != ATTR_DATA {
            continue;
        }
        // $Bitmap is the unnamed, plain (not compressed/encrypted/sparse) stream
        // starting at VCN 0 — anything else is skipped and usually leaves None
        if a.non_res != 1 || a.name_len != 0 || a.lowest_vcn != 0 || a.flags != 0 {
            continue;
        }
        let Some(runs) = runlist(a.runs, clusters) else {
            return Ok(None);
        };
        if a.real < need {
            return Ok(None);
        }
        let mut out = Vec::new();
        for &(lcn, n) in &runs {
            if out.len() as u64 >= need {
                break;
            }
            let want = (n.saturating_mul(cs)).min(need + cs - 1 - out.len() as u64) as usize;
            let at = out.len();
            out.resize(at + want, 0);
            read_bytes(read, lcn * cs, &mut out[at..], sector)?;
        }
        if (out.len() as u64) < need {
            return Ok(None);
        }
        out.truncate(need as usize);
        return Ok(Some(out));
    }
    Ok(None)
}

/// Decode NTFS mapping pairs into (lcn, clusters) runs. Deltas are signed and
/// relative to the previous run. None on truncation, a zero-length run, a
/// sparse run (no LCN) or a run outside [0, clusters).
fn runlist(b: &[u8], clusters: u64) -> Option<Vec<(u64, u64)>> {
    let mut runs = Vec::new();
    let (mut pos, mut lcn) = (0usize, 0i64);
    loop {
        let h = *b.get(pos)? as usize;
        pos += 1;
        if h == 0 {
            return Some(runs);
        }
        let (ns, nl) = (h & 0xF, h >> 4);
        let n = le(b, pos, ns)?;
        pos += ns;
        if nl == 0 {
            return None;
        }
        let d = sle(b, pos, nl)?;
        pos += nl;
        lcn = lcn.checked_add(d)?;
        if n == 0 || lcn < 0 || (lcn as u64).checked_add(n)? > clusters {
            return None;
        }
        runs.push((lcn as u64, n));
    }
}

/// Little-endian unsigned, at most 8 bytes; None past the buffer end.
pub(crate) fn le(b: &[u8], at: usize, n: usize) -> Option<u64> {
    if n > 8 {
        return None;
    }
    let mut v = 0u64;
    for (i, &x) in b.get(at..at.checked_add(n)?)?.iter().enumerate() {
        v |= (x as u64) << (8 * i);
    }
    Some(v)
}

/// Little-endian signed (two's complement over n bytes); n = 0 reads as 0.
pub(crate) fn sle(b: &[u8], at: usize, n: usize) -> Option<i64> {
    if n > 8 {
        return None;
    }
    if n == 0 {
        return Some(0);
    }
    let s = b.get(at..at.checked_add(n)?)?;
    let mut v = 0i64;
    for (i, &x) in s.iter().enumerate() {
        v |= (x as i64) << (8 * i);
    }
    if n < 8 && s[n - 1] & 0x80 != 0 {
        v |= !0i64 << (8 * n);
    }
    Some(v)
}

/// [test support] A minimal NTFS volume image `raw_bitmap` can parse: a boot
/// sector, a clean (or `dirty`) $Volume record and a $Bitmap record whose
/// non-resident data is `bitmap`, stored across `runs` of (lcn, clusters).
/// `total_sectors` is the BPB volume size and the image's own length; the
/// cluster count it implies is total_sectors / spc. The MFT is placed at
/// cluster 1, so records 0..7 occupy the clusters below it.
#[doc(hidden)]
pub fn test_image(sector: u64, spc: u64, total_sectors: u64, bitmap: &[u8], runs: &[(u64, u64)], dirty: bool) -> Vec<u8> {
    let cs = sector * spc;
    let rec = sector.max(1024) as usize;
    let mut img = vec![0u8; (total_sectors * sector) as usize];
    img[3..11].copy_from_slice(b"NTFS    ");
    img[0x0B..0x0D].copy_from_slice(&(sector as u16).to_le_bytes());
    img[0x0D] = spc as u8;
    img[0x28..0x30].copy_from_slice(&total_sectors.to_le_bytes());
    img[0x30..0x38].copy_from_slice(&1u64.to_le_bytes()); // MFT starts at cluster 1
    img[0x40] = 0u8.wrapping_sub(rec.trailing_zeros() as u8); // records of 2^-v bytes
    img[510..512].copy_from_slice(&[0x55, 0xAA]);
    let at = |n: u64| (cs + n * rec as u64) as usize;
    // $Volume, record 3: resident VOLUME_INFORMATION carrying the dirty flag
    let mut info = vec![0u8; 0x0C];
    info[0x0A..0x0C].copy_from_slice(&(dirty as u16).to_le_bytes());
    img[at(3)..at(3) + rec].copy_from_slice(&test_record(rec, &[resident_attr(ATTR_VOLUME_INFO, &info)]));
    // $Bitmap, record 6: unnamed non-resident DATA over `runs`
    let rl = test_runlist(runs);
    img[at(6)..at(6) + rec].copy_from_slice(&test_record(rec, &[nonresident_attr(ATTR_DATA, bitmap.len() as u64, &rl)]));
    let mut pos = 0usize;
    for &(lcn, n) in runs {
        let seg = &mut img[(lcn * cs) as usize..((lcn + n) * cs) as usize];
        let take = seg.len().min(bitmap.len() - pos);
        seg[..take].copy_from_slice(&bitmap[pos..pos + take]);
        pos += take;
    }
    img
}

/// [test support] An MFT record with a valid update-sequence array covering
/// `attrs` (each already a whole attribute block).
#[doc(hidden)]
pub fn test_record(size: usize, attrs: &[Vec<u8>]) -> Vec<u8> {
    let cnt = size / 512 + 1;
    let usa = 0x30usize;
    let attr_off = (usa + 2 * cnt + 7) & !7;
    let mut r = vec![0u8; size];
    r[..4].copy_from_slice(b"FILE");
    r[0x04..0x06].copy_from_slice(&(usa as u16).to_le_bytes());
    r[0x06..0x08].copy_from_slice(&(cnt as u16).to_le_bytes());
    r[0x14..0x16].copy_from_slice(&(attr_off as u16).to_le_bytes());
    r[0x16..0x18].copy_from_slice(&1u16.to_le_bytes()); // in use
    let mut pos = attr_off;
    for a in attrs {
        r[pos..pos + a.len()].copy_from_slice(a);
        pos += a.len();
    }
    r[pos..pos + 4].copy_from_slice(&ATTR_END.to_le_bytes());
    let usn = 0x7777u16;
    r[usa..usa + 2].copy_from_slice(&usn.to_le_bytes());
    for i in 1..cnt {
        let end = i * 512;
        let saved = [r[end - 2], r[end - 1]];
        r[usa + 2 * i..usa + 2 * i + 2].copy_from_slice(&saved);
        r[end - 2..end].copy_from_slice(&usn.to_le_bytes());
    }
    r
}

/// [test support] NTFS mapping pairs for absolute (lcn, clusters) runs.
#[doc(hidden)]
pub fn test_runlist(runs: &[(u64, u64)]) -> Vec<u8> {
    // Windows reads a length as signed: 128 is `80 00`, never `80`
    let bytes = |v: u64| (64 - v.leading_zeros() + 1).div_ceil(8).max(1) as usize;
    let sbytes = |v: i64| {
        for n in 1..8usize {
            let lo = -(1i64 << (8 * n - 1));
            let hi = 1i64 << (8 * n - 1);
            if v >= lo && v < hi {
                return n;
            }
        }
        8
    };
    let mut out = Vec::new();
    let mut prev = 0i64;
    for &(lcn, n) in runs {
        let d = lcn as i64 - prev;
        prev = lcn as i64;
        out.push(((sbytes(d) << 4) | bytes(n)) as u8);
        out.extend_from_slice(&n.to_le_bytes()[..bytes(n)]);
        out.extend_from_slice(&d.to_le_bytes()[..sbytes(d)]);
    }
    out.push(0);
    out
}

/// [test support] A resident attribute block holding `value`.
#[doc(hidden)]
pub fn resident_attr(ty: u32, value: &[u8]) -> Vec<u8> {
    let voff = 0x18usize;
    let len = (voff + value.len() + 7) & !7;
    let mut a = vec![0u8; len];
    a[0..4].copy_from_slice(&ty.to_le_bytes());
    a[4..8].copy_from_slice(&(len as u32).to_le_bytes());
    a[8] = 0;
    a[0x10..0x14].copy_from_slice(&(value.len() as u32).to_le_bytes());
    a[0x14..0x16].copy_from_slice(&(voff as u16).to_le_bytes());
    a[voff..voff + value.len()].copy_from_slice(value);
    a
}

/// [test support] An unnamed non-resident attribute block whose data covers
/// `runlist`; `real` is the stream's data size.
#[doc(hidden)]
pub fn nonresident_attr(ty: u32, real: u64, runlist: &[u8]) -> Vec<u8> {
    let roff = 0x40usize;
    let len = (roff + runlist.len() + 7) & !7;
    let mut a = vec![0u8; len];
    a[0..4].copy_from_slice(&ty.to_le_bytes());
    a[4..8].copy_from_slice(&(len as u32).to_le_bytes());
    a[8] = 1;
    a[0x10..0x18].copy_from_slice(&0u64.to_le_bytes()); // lowest VCN
    a[0x18..0x20].copy_from_slice(&u64::MAX.to_le_bytes());
    a[0x20..0x22].copy_from_slice(&(roff as u16).to_le_bytes());
    a[0x30..0x38].copy_from_slice(&real.to_le_bytes());
    a[0x38..0x40].copy_from_slice(&real.to_le_bytes());
    a[roff..roff + runlist.len()].copy_from_slice(runlist);
    a
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prop_assert;

    const SS: u64 = 512;

    /// sector 512 / 1-sector clusters / 33 sectors = 33 clusters: MFT at
    /// cluster 1 occupies clusters 1..15, the bitmap's 5 bytes live at cluster
    /// 30 and the second run doubles back to cluster 20 — a runlist with a
    /// negative delta.
    fn image() -> (Vec<u8>, Vec<u8>) {
        let bitmap = vec![0b1011_0111, 0, 0, 0b1100_0000, 0b0000_0001];
        let img = test_image(SS, 1, 33, &bitmap, &[(30, 1), (20, 2)], false);
        (img, bitmap)
    }

    fn from_disk(img: &[u8]) -> Result<Option<(Vec<u8>, u64)>, String> {
        let mut read = |off: u64, buf: &mut [u8]| -> Result<(), String> {
            buf.copy_from_slice(&img[off as usize..off as usize + buf.len()]);
            Ok(())
        };
        raw_bitmap(&mut read, SS)
    }

    fn patch(img: &mut [u8], rec: usize, f: impl FnOnce(&mut [u8])) {
        let at = 512 + rec * 1024;
        f(&mut img[at..at + 1024]);
        // redo the fixup: every 512-byte stride's tail must carry the USN again
        let usn = le(&img[at..], 0x04, 2).unwrap() as usize;
        let cnt = le(&img[at..], 0x06, 2).unwrap() as usize;
        for i in 1..cnt {
            let end = at + i * 512;
            let saved = [img[at + usn], img[at + usn + 1]];
            img[end - 2..end].copy_from_slice(&saved);
        }
    }

    /// Rebuild record 6 holding `attrs`.
    fn image_with6(img: &mut [u8], attrs: &[Vec<u8>]) {
        let r = test_record(1024, attrs);
        patch(img, 6, |s| s.copy_from_slice(&r));
    }

    /// The record-6 $DATA attribute with a caller-chosen runlist / data size.
    fn data_attr(real: u64, runlist: &[u8]) -> Vec<u8> {
        nonresident_attr(ATTR_DATA, real, runlist)
    }

    #[test]
    fn reads_a_fragmented_bitmap() {
        let (img, bitmap) = image();
        assert_eq!(from_disk(&img), Ok(Some((bitmap, 33))));
    }

    #[test]
    fn io_error_propagates() {
        let mut read = |_: u64, _: &mut [u8]| -> Result<(), String> { Err("io".into()) };
        assert_eq!(raw_bitmap(&mut read, SS), Err("io".into()));
    }

    #[test]
    fn not_ntfs_is_none() {
        assert_eq!(from_disk(&vec![0u8; 64 * SS as usize]), Ok(None));
    }

    #[test]
    fn corrupt_metadata_is_none() {
        let (img, _) = image();
        // $Volume dirty
        let mut dirty = img.clone();
        patch(&mut dirty, 3, |s| {
            let mut info = vec![0u8; 0x0C];
            info[0x0A..0x0C].copy_from_slice(&1u16.to_le_bytes());
            let r = resident_attr(ATTR_VOLUME_INFO, &info);
            let pos = le(s, 0x14, 2).unwrap() as usize;
            s[pos..pos + r.len()].copy_from_slice(&r);
        });
        assert_eq!(from_disk(&dirty), Ok(None), "dirty volume");
        // bad FILE signature on record 6
        let mut sig = img.clone();
        patch(&mut sig, 6, |s| s[..4].copy_from_slice(b"BAAD"));
        assert_eq!(from_disk(&sig), Ok(None), "bad signature");
        // record not in use
        let mut free = img.clone();
        patch(&mut free, 6, |s| s[0x16] = 0);
        assert_eq!(from_disk(&free), Ok(None), "not in use");
        // one stride's tail is not the USN (a torn write, in NTFS terms)
        let mut torn = img.clone();
        let at = 512 + 6 * 1024;
        torn[at + 510] ^= 0xFF;
        assert_eq!(from_disk(&torn), Ok(None), "USN mismatch");
        // an attribute list: the $DATA may live in another record — bail out
        let mut list = img.clone();
        image_with6(&mut list, &[resident_attr(ATTR_LIST, &[0; 0x20]), data_attr(4, &test_runlist(&[(30, 1)]))]);
        assert_eq!(from_disk(&list), Ok(None), "attribute list");
        // a sparse run (no LCN) inside the runlist
        let mut sparse_rl = test_runlist(&[(30, 1)]);
        sparse_rl.pop();
        sparse_rl.extend_from_slice(&[0x01, 4, 0]); // 4 clusters, no LCN
        let mut sparse = img.clone();
        image_with6(&mut sparse, &[data_attr(4, &sparse_rl)]);
        assert_eq!(from_disk(&sparse), Ok(None), "sparse run");
        // a run reaching past the volume's last cluster (33)
        let mut past = img.clone();
        image_with6(&mut past, &[data_attr(5, &test_runlist(&[(32, 2)]))]);
        assert_eq!(from_disk(&past), Ok(None), "run past volume end");
        // data size below ceil(clusters/8) = 5 bytes
        let mut small = img.clone();
        image_with6(&mut small, &[data_attr(4, &test_runlist(&[(30, 1)]))]);
        assert_eq!(from_disk(&small), Ok(None), "data size too small");
        // runlist not covering the declared data size (5 bytes over 0 clusters)
        let mut empty = img.clone();
        image_with6(&mut empty, &[data_attr(5, &test_runlist(&[]))]);
        assert_eq!(from_disk(&empty), Ok(None), "runs cover no data");
        // a named $DATA stream only: the bitmap stream is unnamed
        let mut named_attr = data_attr(4, &test_runlist(&[(30, 1)]));
        named_attr[9] = 4; // name length
        named_attr[0x0A..0x0C].copy_from_slice(&0x40u16.to_le_bytes());
        let mut named = img.clone();
        image_with6(&mut named, &[named_attr]);
        assert_eq!(from_disk(&named), Ok(None), "named stream");
        // a resident $DATA only
        let mut res = img.clone();
        image_with6(&mut res, &[resident_attr(ATTR_DATA, &[0xFF; 4])]);
        assert_eq!(from_disk(&res), Ok(None), "resident stream");
        // a compressed/encrypted/sparse $DATA (flags != 0)
        let mut fl = img.clone();
        let mut a = data_attr(4, &test_runlist(&[(30, 1)]));
        a[0x0C..0x0E].copy_from_slice(&1u16.to_le_bytes());
        image_with6(&mut fl, &[a]);
        assert_eq!(from_disk(&fl), Ok(None), "flagged stream");
        // a $DATA starting at VCN > 0
        let mut vcn = img.clone();
        let mut a = data_attr(4, &test_runlist(&[(30, 1)]));
        a[0x10..0x18].copy_from_slice(&1u64.to_le_bytes());
        image_with6(&mut vcn, &[a]);
        assert_eq!(from_disk(&vcn), Ok(None), "vcn > 0");
        // truncated attribute: its length runs past the record
        let mut trunc = img.clone();
        patch(&mut trunc, 6, |s| {
            let pos = le(s, 0x14, 2).unwrap() as usize;
            s[pos + 4..pos + 8].copy_from_slice(&0xFFFF_FFF0u32.to_le_bytes());
        });
        assert_eq!(from_disk(&trunc), Ok(None), "truncated attr");
        // attribute list offset pointing past the record
        let mut off = img.clone();
        patch(&mut off, 6, |s| s[0x14..0x16].copy_from_slice(&0xFFFFu16.to_le_bytes()));
        assert_eq!(from_disk(&off), Ok(None), "attr offset out of bounds");
        // MFT record size that is not one sector's power-of-two multiple
        for bad in [0x00u8, 0xF8 /* 256 B */, 0xF3 /* 8192 B */, 3 /* 3 clusters */] {
            let mut m = img.clone();
            m[0x40] = bad;
            assert_eq!(from_disk(&m), Ok(None), "record size byte {bad:#x}");
        }
        // zeroed $Volume record (no VOLUME_INFORMATION to rule out dirty)
        let mut novol = img.clone();
        patch(&mut novol, 3, |s| s[..4].copy_from_slice(b"BAAD"));
        assert_eq!(from_disk(&novol), Ok(None), "$Volume unreadable");
        // runlist header truncated mid-pair
        let mut cut = img.clone();
        image_with6(&mut cut, &[data_attr(4, &[0x21])]);
        assert_eq!(from_disk(&cut), Ok(None), "truncated runlist");
    }

    proptest::proptest! {
        #[test]
        fn random_record6_never_panics(junk in proptest::collection::vec(proptest::num::u8::ANY, 0..1024)) {
            // overwrite record 6 (or a random prefix) with arbitrary bytes
            let (mut img, _) = image();
            let at = 512 + 6 * 1024;
            let n = junk.len().min(1024);
            img[at..at + n].copy_from_slice(&junk[..n]);
            let r = from_disk(&img);
            prop_assert!(r.is_ok());
            if let Ok(Some((bm, clusters))) = r {
                prop_assert!(clusters == 33 && bm.len() == 5);
            }
        }
    }
}
