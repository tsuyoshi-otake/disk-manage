//! Disk-to-disk clone planning and copying, independent of Win32.

/// Byte-addressed random access source.
pub trait ReadAt {
    fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<(), String>;
}

pub trait WriteAt: ReadAt {
    fn write_at(&self, off: u64, buf: &[u8]) -> Result<(), String>;
}

/// The whole sectors (start, end) covering `len` bytes at `off`: a raw disk read must
/// be a sector multiple, and a 4Kn disk refuses a 512-byte boot-sector read (#104).
pub fn sector_span(off: u64, len: u64, ss: u64) -> (u64, u64) {
    let ss = ss.max(1);
    (off / ss * ss, (off + len).div_ceil(ss) * ss)
}

/// Copy `len` bytes from `src` offset to `dst` offset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Extent {
    pub src: u64,
    pub dst: u64,
    pub len: u64,
}

/// Largest NTFS cluster Windows can format (2 MiB since Windows 10 1709).
pub const MAX_NTFS_CLUSTER: u64 = 2 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NtfsGeom {
    pub bytes_per_sector: u64,
    pub cluster_size: u64,
    /// sectors in the volume, as the boot sector says (excludes the backup boot sector)
    pub total_sectors: u64,
}

impl NtfsGeom {
    pub fn parse(boot: &[u8]) -> Option<NtfsGeom> {
        if boot.len() < 512 || &boot[3..11] != b"NTFS    " || boot[510..512] != [0x55, 0xAA] {
            return None;
        }
        let bps = u16::from_le_bytes([boot[0x0B], boot[0x0C]]) as u64;
        if !bps.is_power_of_two() || !(512..=4096).contains(&bps) {
            return None;
        }
        // values above 0x80 encode 2^(256 - v) sectors (cluster sizes above 64 KiB)
        let spc = match boot[0x0D] {
            v @ 1..=0x80 if (v as u64).is_power_of_two() => v as u64,
            v @ 0xF4..=0xFF => 1u64 << (256 - v as u32), // up to 2^12
            _ => return None,
        };
        if bps * spc > MAX_NTFS_CLUSTER {
            return None;
        }
        let total_sectors = u64::from_le_bytes(boot[0x28..0x30].try_into().unwrap());
        Some(NtfsGeom { bytes_per_sector: bps, cluster_size: bps * spc, total_sectors })
    }

    pub fn clusters(&self) -> u64 {
        self.total_sectors / (self.cluster_size / self.bytes_per_sector)
    }
}

/// Byte ranges (offset, len) of set bits in an allocation bitmap (bit i of byte i/8, LSB first),
/// adjacent clusters merged, each range at most `max_run` bytes (a multiple of the cluster size).
pub fn runs_from_bitmap(bitmap: &[u8], clusters: u64, cluster_size: u64, max_run: u64) -> Vec<(u64, u64)> {
    let max_clusters = (max_run / cluster_size).max(1);
    let bit = |i: u64| bitmap[(i >> 3) as usize] >> (i & 7) & 1 == 1;
    let mut out = Vec::new();
    let mut i = 0;
    while i < clusters {
        if !bit(i) {
            i += 1;
            continue;
        }
        let start = i;
        while i < clusters && bit(i) && i - start < max_clusters {
            i += 1;
        }
        out.push((start * cluster_size, (i - start) * cluster_size));
    }
    out
}

/// Set (or clear) the bits of clusters [lcn, lcn + count) of each run; clusters past `clusters`
/// are ignored.
pub fn mark_runs(bitmap: &mut [u8], clusters: u64, runs: &[(u64, u64)], set: bool) {
    for &(lcn, count) in runs {
        for i in lcn..lcn.saturating_add(count).min(clusters) {
            let (byte, bit) = ((i >> 3) as usize, 1u8 << (i & 7));
            if set {
                bitmap[byte] |= bit;
            } else {
                bitmap[byte] &= !bit;
            }
        }
    }
}

/// Reads as all zeros: `copy_extents` from it blanks target ranges (and verifies they are blank).
pub struct Zeros;

impl ReadAt for Zeros {
    fn read_at(&self, _off: u64, buf: &mut [u8]) -> Result<(), String> {
        buf.fill(0);
        Ok(())
    }
}

/// Split [0, len) into pieces of at most `max_run`.
pub fn whole(len: u64, max_run: u64) -> Vec<(u64, u64)> {
    (0..len.div_ceil(max_run)).map(|i| (i * max_run, max_run.min(len - i * max_run))).collect()
}

/// Copy every extent, then (if `verify`) read both sides back and compare.
/// `buf` and `vbuf` must each hold the largest extent. Returns bytes copied.
pub fn copy_extents(
    src: &dyn ReadAt,
    dst: &dyn WriteAt,
    extents: &[Extent],
    buf: &mut [u8],
    vbuf: &mut [u8],
    verify: bool,
    progress: &mut dyn FnMut(u64),
) -> Result<u64, String> {
    let mut total = 0;
    for e in extents {
        let b = &mut buf[..e.len as usize];
        src.read_at(e.src, b)?;
        dst.write_at(e.dst, b)?;
        total += e.len;
        progress(total);
    }
    if verify {
        for e in extents {
            let (a, b) = (&mut buf[..e.len as usize], &mut vbuf[..e.len as usize]);
            src.read_at(e.src, a)?;
            dst.read_at(e.dst, b)?;
            if a != b {
                return Err(format!("verify failed: {} bytes at target offset {}", e.len, e.dst));
            }
        }
    }
    Ok(total)
}
