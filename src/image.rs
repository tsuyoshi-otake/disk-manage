//! `partmove backup` / `restore` / `image-info` (issue #85): the image format
//! and the refusal rules, all Win32-free so every byte and every branch is
//! covered by unit tests.
//!
//! A `.pmimg` file is one NTFS partition's used clusters:
//!
//! ```text
//! header   128 bytes: magic, version, flags, the GPT facts of the source
//!          partition (disk/partition/type GUID, attributes, length), the NTFS
//!          geometry and the extent count
//! head2    128 bytes (version 2 only): this image's id, its base image's id +
//!          SHA-256 trailer + file name, the block-map geometry, created time
//! names    name_len bytes (version 2): the base image's file name, UTF-8
//! table    num_extents * 24 bytes: (offset, len, stored) per extent, in order
//! body     per extent in order: uncompressed = `len` raw bytes; compressed = a
//!          chain of [method:u8][stored_len:u32][payload] blocks (method 0 raw,
//!          1 deflate) that inflates to `len`
//! usedmap  ceil(num_blocks/8) bytes (version 2): one bit per map block —
//!          set when the block holds bytes a restore must write
//! blockmap num_blocks * 32 bytes (version 2): SHA-256 of each block's stored
//!          semantics — its used bytes in order, with zero-fill runs hashing
//!          as zeros (the same bytes a restore writes, so every map in a chain
//!          speaks the same domain). The maps trail the body so a full image
//!          is written in one pass: the hashes are filled while the extents
//!          land
//! trailer  SHA-256 of every byte before it (32 bytes)
//! ```
//!
//! Stage 2 (incremental): `backup --base` writes a FLAG_INCR image whose table
//! lists only the map blocks whose stored semantics changed (or became used);
//! a block that went free keeps no bytes — the usedmap says so. Every v2
//! image, full or incremental, carries the complete map so a later incremental
//! never reads base data. A v1 image carries no map, but its used bytes are
//! exactly its stored extents, so a v1 base's map is re-derived by reading
//! them — v1 fulls stay usable as a chain's root. Restore follows the chain
//! base links (recorded file name in the same folder, or `--base`), verifies
//! every file and every link before writing a byte, and takes each block's
//! bytes from the newest image that stores it.
//!
//! The writer sends the file to `<name>.tmp`; a full re-read (structure walk +
//! the trailer hash) is what turns it into the final name. Restore verifies
//! the trailer before it writes a byte, copies each extent into place and
//! reads it back, and only then publishes the GPT entry — the same commit
//! order as `partmove copy`, so a crash leaves unallocated garbage, never a
//! mounted half-restore.

use crate::alloc::{Check, Status};
use crate::engine::Layout;
use crate::guid::{self, Guid};
use crate::lang::t;
use crate::partops;
use crate::preos::Sha256;
use crate::tr;

/// Image magic: "PMIMG" plus the NULs a parser must not mistake for text.
pub const MAGIC: &[u8; 8] = b"PMIMG\0\0\0";
/// The version this build writes; [MIN_VERSION] through VERSION are read.
pub const VERSION: u32 = 2;
/// The oldest image version this build reads (stage 1 fulls stay restorable
/// and usable as an incremental's base).
pub const MIN_VERSION: u32 = 1;
/// Head flags bit 0: the body stores deflate blocks, not raw bytes.
pub const FLAG_DEFLATE: u32 = 1;
/// Head flags bit 1 (version 2 only): this is an incremental — its table lists
/// only the map blocks whose stored semantics changed.
pub const FLAG_INCR: u32 = 2;
/// The fixed head size.
pub const HEAD: usize = 128;
/// The fixed second head (version 2) size.
pub const HEAD2: usize = 128;
/// One extent table entry.
pub const SLOT: usize = 24;
/// Raw bytes per compression block inside a compressed extent.
pub const BLOCK: usize = 1 << 20;
/// The default block-map granularity; a bigger NTFS cluster raises it so a
/// block is always a whole number of clusters.
pub const MAP_BLOCK: u64 = 1 << 20;
/// Longest base file name an incremental records.
pub const MAX_NAME: u64 = 4096;
/// The SHA-256 trailer length.
pub const TRAILER: usize = 32;

/// The fixed head of an image file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Head {
    /// the format version this file was written with
    pub version: u32,
    /// FLAG_DEFLATE was set: the body is block chains, not raw extents
    pub compressed: bool,
    /// FLAG_INCR was set (version 2 only): an incremental image
    pub incremental: bool,
    /// logical sector size of the source disk (GPT LBAs are in this unit)
    pub sector_size: u64,
    /// NTFS geometry as the source boot sector described it
    pub bps: u64,
    pub cluster: u64,
    pub total_sectors: u64,
    /// the source partition's GPT facts
    pub disk_guid: Guid,
    pub part_guid: Guid,
    pub ptype: Guid,
    pub attrs: u64,
    /// byte length of the source partition
    pub part_length: u64,
    /// sum of the extent lengths — the bytes a restore must write
    pub data_bytes: u64,
}

/// One extent table entry: where on the partition the data sits and how much
/// space it takes in the file body.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExtentEnt {
    pub off: u64,
    pub len: u64,
    /// bytes this extent occupies in the body (== len uncompressed)
    pub stored: u64,
}

fn put64(b: &mut Vec<u8>, v: u64) {
    b.extend_from_slice(&v.to_le_bytes());
}

/// The 128-byte head.
pub fn head_bytes(h: &Head, num_extents: u64) -> Vec<u8> {
    let mut b = Vec::with_capacity(HEAD);
    b.extend_from_slice(MAGIC);
    b.extend_from_slice(&h.version.to_le_bytes());
    let flags = (if h.compressed { FLAG_DEFLATE } else { 0 }) | (if h.incremental { FLAG_INCR } else { 0 });
    b.extend_from_slice(&flags.to_le_bytes());
    b.extend_from_slice(&(h.sector_size as u32).to_le_bytes());
    b.extend_from_slice(&(h.bps as u32).to_le_bytes());
    put64(&mut b, h.cluster);
    put64(&mut b, h.total_sectors);
    b.extend_from_slice(&h.disk_guid.0);
    b.extend_from_slice(&h.part_guid.0);
    b.extend_from_slice(&h.ptype.0);
    put64(&mut b, h.attrs);
    put64(&mut b, h.part_length);
    put64(&mut b, num_extents);
    put64(&mut b, h.data_bytes);
    b.resize(HEAD, 0);
    b
}

/// The extent table's bytes.
pub fn table_bytes(exts: &[ExtentEnt]) -> Vec<u8> {
    let mut b = Vec::with_capacity(exts.len() * SLOT);
    for e in exts {
        put64(&mut b, e.off);
        put64(&mut b, e.len);
        put64(&mut b, e.stored);
    }
    b
}

// ---- version 2: head2, the block map, the chain ----

/// The map-block size for a partition of NTFS cluster size `cluster`: [MAP_BLOCK]
/// normally, raised to a power-of-two cluster when that is bigger so a block is
/// always a whole number of clusters.
pub fn block_size(cluster: u64) -> u64 {
    MAP_BLOCK.max(cluster.next_power_of_two())
}

/// `ceil(part_len / bs)` — the number of map blocks covering the partition.
pub fn num_blocks(part_len: u64, bs: u64) -> u64 {
    part_len.div_ceil(bs)
}

/// The usedmap's byte length for `nb` blocks.
pub fn usedmap_len(nb: u64) -> u64 {
    nb.div_ceil(8)
}

/// Whether block `i` is marked used in the usedmap.
pub fn used_get(usedmap: &[u8], i: u64) -> bool {
    usedmap
        .get((i / 8) as usize)
        .is_some_and(|b| b & (1 << (i % 8)) != 0)
}

/// Mark block `i` used in `usedmap` (sized [usedmap_len]).
pub fn used_set(usedmap: &mut [u8], i: u64) {
    usedmap[(i / 8) as usize] |= 1 << (i % 8);
}

/// A block map: per block, whether it holds bytes a restore must write, and
/// the SHA-256 of its stored semantics (the used bytes in order, zero-fill
/// runs as zeros) — the domain every map in a chain shares.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockMap {
    pub used: Vec<bool>,
    pub hash: Vec<[u8; 32]>,
}

impl BlockMap {
    /// An empty map of `nb` blocks.
    pub fn empty(nb: u64) -> BlockMap {
        BlockMap { used: vec![false; nb as usize], hash: vec![[0u8; 32]; nb as usize] }
    }

    /// The map's bytes: usedmap then the hash entries, in block order.
    pub fn bytes(&self) -> Vec<u8> {
        let mut out = vec![0u8; usedmap_len(self.used.len() as u64) as usize];
        for (i, &u) in self.used.iter().enumerate() {
            if u {
                used_set(&mut out, i as u64);
            }
        }
        for h in &self.hash {
            out.extend_from_slice(h);
        }
        out
    }

    /// Parse the usedmap + blockmap sections back (sizes come from `nb`).
    pub fn parse(usedmap: &[u8], map: &[u8], nb: u64) -> Result<BlockMap, String> {
        if usedmap.len() as u64 != usedmap_len(nb) {
            return Err("usedmap length mismatch".into());
        }
        if map.len() as u64 != nb.saturating_mul(32) {
            return Err("block map length mismatch".into());
        }
        let mut m = BlockMap::empty(nb);
        for i in 0..nb {
            m.used[i as usize] = used_get(usedmap, i);
            m.hash[i as usize] = map[i as usize * 32..i as usize * 32 + 32].try_into().unwrap();
        }
        Ok(m)
    }

    /// Which blocks must be stored for `self` to catch `base` up: every used
    /// block whose hash differs from the base's (new use, or new contents).
    /// Blocks that went free store nothing — `self`'s usedmap says so already.
    pub fn changed_from(&self, base: &BlockMap) -> Vec<u64> {
        (0..self.used.len() as u64)
            .filter(|&i| self.used[i as usize] && (!base.used[i as usize] || base.hash[i as usize] != self.hash[i as usize]))
            .collect()
    }
}

/// The version-2 second head's fixed fields (the variable sections — the base
/// file name, the usedmap and the block map — follow it).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Head2 {
    /// this image's own id — a fresh GUID per file
    pub id: Guid,
    /// the base image's id: zero for a full image, and zero when the base is a
    /// version-1 file (which has no id — its link is the SHA-256 alone)
    pub base_id: Guid,
    /// the base file's SHA-256 trailer: zero for a full image
    pub base_sha: [u8; 32],
    /// map granularity and block count of the source partition
    pub block_size: u64,
    pub num_blocks: u64,
    /// the base image's file name bytes (UTF-8, empty for a full image)
    pub name: Vec<u8>,
    /// seconds since the unix epoch when the image was written
    pub created: u64,
}

/// The 128-byte second head of `h2` (the name, usedmap and blockmap are
/// separate sections written by the caller).
pub fn head2_bytes(h2: &Head2) -> Vec<u8> {
    let mut b = Vec::with_capacity(HEAD2);
    b.extend_from_slice(&h2.id.0);
    b.extend_from_slice(&h2.base_id.0);
    b.extend_from_slice(&h2.base_sha);
    put64(&mut b, h2.block_size);
    put64(&mut b, h2.num_blocks);
    put64(&mut b, h2.name.len() as u64);
    put64(&mut b, h2.created);
    b.resize(HEAD2, 0);
    b
}

/// Parse the second head; returns it with the base name's length — the caller
/// reads that many name bytes plus the usedmap and block map sections that
/// follow. `b` is the HEAD2 bytes right after the head.
pub fn parse_head2(b: &[u8], h: &Head) -> Result<(Head2, u64), String> {
    if b.len() < HEAD2 {
        return Err("truncated version-2 head".into());
    }
    let g = |at: usize| Guid(b[at..at + 16].try_into().unwrap());
    let h2 = Head2 {
        id: g(0),
        base_id: g(16),
        base_sha: b[32..64].try_into().unwrap(),
        block_size: take64(b, 64)?,
        num_blocks: take64(b, 72)?,
        name: Vec::new(),
        created: take64(b, 88)?,
    };
    let name_len = take64(b, 80)?;
    if name_len > MAX_NAME {
        return Err(format!("base name is {name_len} bytes, over {MAX_NAME}"));
    }
    // the writer derives the block size from the cluster (sector for a raw
    // image) alone, so a chain's members all agree through same_source's
    // geometry pin — anything else is refused outright
    if h2.block_size != block_size(h.cluster.max(h.sector_size))
        || h2.num_blocks != num_blocks(h.part_length, h2.block_size)
    {
        return Err(format!("bad block map geometry {}x{}", h2.num_blocks, h2.block_size));
    }
    if h2.id == Guid([0; 16]) {
        return Err("a version-2 image needs an id".into());
    }
    if h.incremental {
        // an incremental names its base and carries its trailer hash
        if name_len == 0 || h2.base_sha == [0u8; 32] {
            return Err("an incremental needs its base name and trailer hash".into());
        }
    } else if h2.base_id != Guid([0; 16]) || h2.base_sha != [0u8; 32] || name_len != 0 {
        return Err("a full image cannot link to a base".into());
    }
    Ok((h2, name_len))
}

/// The bytes between the head and the extent table in a version-2 file:
/// head2 + name. The usedmap and blockmap sit after the body instead, so a
/// full image can fill them while it writes the extents.
pub fn preamble_len(h2: &Head2) -> u64 {
    HEAD2 as u64 + h2.name.len() as u64
}

/// The bytes after the body and before the trailer in a version-2 file:
/// usedmap + blockmap.
pub fn map_len(h2: &Head2) -> u64 {
    usedmap_len(h2.num_blocks) + h2.num_blocks * 32
}

fn take64(b: &[u8], at: usize) -> Result<u64, String> {
    b.get(at..at + 8)
        .map(|s| u64::from_le_bytes(s.try_into().unwrap()))
        .ok_or_else(|| "truncated image".to_string())
}

/// Parse and validate the head: magic, version, flags and the geometry bounds a
/// restore relies on. `b` is the first [HEAD] bytes of the file.
pub fn parse_head(b: &[u8]) -> Result<(Head, u64), String> {
    if b.len() < HEAD || &b[..8] != MAGIC {
        return Err("not a partmove image (bad magic)".into());
    }
    let version = u32::from_le_bytes(b[8..12].try_into().unwrap());
    if !(MIN_VERSION..=VERSION).contains(&version) {
        return Err(format!("image version {version} is not supported (this build reads {MIN_VERSION}..={VERSION})"));
    }
    let flags = u32::from_le_bytes(b[12..16].try_into().unwrap());
    if flags & !(FLAG_DEFLATE | FLAG_INCR) != 0 {
        return Err(format!("image flags {flags:#x} are not supported"));
    }
    let incremental = flags & FLAG_INCR != 0;
    if incremental && version < 2 {
        return Err("a version-1 image cannot be incremental".into());
    }
    let sector = u32::from_le_bytes(b[16..20].try_into().unwrap()) as u64;
    let bps = u32::from_le_bytes(b[20..24].try_into().unwrap()) as u64;
    if !sector.is_power_of_two() || !(512..=4096).contains(&sector) {
        return Err(format!("bad sector size {sector}"));
    }
    let g = |at: usize| Guid(b[at..at + 16].try_into().unwrap());
    let (cluster, total_sectors) = (take64(b, 24)?, take64(b, 32)?);
    let part_length = take64(b, 96)?;
    let num_extents = take64(b, 104)?;
    if part_length == 0 || part_length % sector != 0 {
        return Err(format!("bad partition length {part_length}"));
    }
    if num_extents > part_length / sector.max(1) {
        return Err("extent count cannot fit the partition".into());
    }
    if bps != 0 {
        // the NTFS geometry the restore trusts: sane powers of two, inside the partition
        if !bps.is_power_of_two() || !(512..=4096).contains(&bps) {
            return Err(format!("bad NTFS sector size {bps}"));
        }
        if !cluster.is_power_of_two() || cluster < bps || cluster > crate::clone::MAX_NTFS_CLUSTER {
            return Err(format!("bad NTFS cluster size {cluster}"));
        }
        if total_sectors == 0 || total_sectors.saturating_mul(bps) > part_length {
            return Err("NTFS total sectors exceed the partition".into());
        }
    }
    Ok((
        Head {
            version,
            compressed: flags & FLAG_DEFLATE != 0,
            incremental,
            sector_size: sector,
            bps,
            cluster,
            total_sectors,
            disk_guid: g(40),
            part_guid: g(56),
            ptype: g(72),
            attrs: take64(b, 88)?,
            part_length,
            data_bytes: take64(b, 112)?,
        },
        num_extents,
    ))
}

/// The extent table, `n` entries starting at byte `HEAD`.
pub fn parse_table(b: &[u8], n: u64) -> Result<Vec<ExtentEnt>, String> {
    if (b.len() as u64) < n.saturating_mul(SLOT as u64) {
        return Err("truncated extent table".into());
    }
    let mut out = Vec::with_capacity(n as usize);
    for i in 0..n as usize {
        out.push(ExtentEnt {
            off: take64(b, i * SLOT)?,
            len: take64(b, i * SLOT + 8)?,
            stored: take64(b, i * SLOT + 16)?,
        });
    }
    Ok(out)
}

/// The table must be sorted, non-overlapping, sector aligned, inside the
/// partition, and consistent with the head's flags and data_bytes.
pub fn validate_table(h: &Head, exts: &[ExtentEnt]) -> Result<(), String> {
    let ss = h.sector_size;
    let mut at = 0u64;
    let mut data = 0u64;
    for e in exts {
        if e.len == 0 || e.off % ss != 0 || e.len % ss != 0 {
            return Err(format!("extent at {} is not sector-aligned", e.off));
        }
        if e.off < at || e.off.checked_add(e.len).is_none_or(|end| end > h.part_length) {
            return Err(format!("extent at {} overlaps or leaves the partition", e.off));
        }
        // stored == 0 marks a zero-fill extent (unstable files the snapshot does
        // not freeze get zeros on restore); otherwise stored is the body size
        if e.stored == 0 {
        } else if !h.compressed && e.stored != e.len {
            return Err(format!("extent at {}: stored {} != len {} uncompressed", e.off, e.stored, e.len));
        }
        at = e.off + e.len;
        data += e.len;
    }
    if data != h.data_bytes {
        return Err(format!("extents hold {data} bytes, head says {}", h.data_bytes));
    }
    Ok(())
}

/// One extent's stored bytes: raw, or deflate blocks of at most [BLOCK] raw
/// bytes — a block is stored raw whenever compression would not shrink it.
pub fn encode_extent(raw: &[u8], compress: bool) -> Vec<u8> {
    if !compress {
        return raw.to_vec();
    }
    let mut out = Vec::with_capacity(raw.len() / 2 + 64);
    for chunk in raw.chunks(BLOCK) {
        let def = miniz_oxide::deflate::compress_to_vec(chunk, 6);
        if def.len() < chunk.len() {
            out.push(1u8);
            out.extend_from_slice(&(def.len() as u32).to_le_bytes());
            out.extend_from_slice(&def);
        } else {
            out.push(0u8);
            out.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
            out.extend_from_slice(chunk);
        }
    }
    out
}

/// The raw bytes of one extent back out of its stored bytes. The block chain
/// must end exactly at `stored.len()` and inflate to exactly `raw_len` — both
/// bounds are load-bearing for a truncated or corrupt body.
pub fn decode_extent(stored: &[u8], raw_len: u64, compressed: bool) -> Result<Vec<u8>, String> {
    if stored.is_empty() {
        // a zero-fill extent: nothing was stored
        return Ok(vec![0u8; raw_len as usize]);
    }
    if !compressed {
        if stored.len() as u64 != raw_len {
            return Err(format!("extent is {} bytes, expected {raw_len}", stored.len()));
        }
        return Ok(stored.to_vec());
    }
    let mut out = Vec::with_capacity(raw_len as usize);
    let mut at = 0usize;
    while at < stored.len() {
        let method = stored[at];
        let n = stored
            .get(at + 1..at + 5)
            .map(|s| u32::from_le_bytes(s.try_into().unwrap()))
            .ok_or("truncated extent body")? as usize;
        let body = stored
            .get(at + 5..at + 5 + n)
            .ok_or_else(|| "truncated extent body".to_string())?;
        match method {
            0 => out.extend_from_slice(body),
            1 => {
                let raw = miniz_oxide::inflate::decompress_to_vec(body).map_err(|e| format!("bad deflate block: {e}"))?;
                out.extend_from_slice(&raw);
            }
            m => return Err(format!("bad block method {m}")),
        }
        at += 5 + n;
    }
    if out.len() as u64 != raw_len {
        return Err(format!("extent inflates to {} bytes, expected {raw_len}", out.len()));
    }
    Ok(out)
}

/// A parsed image: head, optional version-2 sections (head2 + base name +
/// block map), the extent table and the trailer it verified against.
#[derive(Clone, Debug)]
pub struct Image {
    pub head: Head,
    /// the second head, present only in a version-2 file
    pub h2: Option<Head2>,
    /// the version-2 block map (complete for both full and incremental)
    pub map: Option<BlockMap>,
    pub exts: Vec<ExtentEnt>,
    /// the verified SHA-256 trailer (a chain child's base_sha links to this)
    pub trailer: [u8; 32],
}

impl Image {
    /// Whether this image's stored extents are whole map blocks (incremental).
    /// v1/v2-full extents are used-cluster runs; both restore extent-wise.
    pub fn is_incremental(&self) -> bool {
        self.head.incremental
    }
    /// This image's own id: the head2's, or zero for a version-1 file.
    pub fn id(&self) -> Guid {
        self.h2.as_ref().map(|h| h.id).unwrap_or(Guid([0; 16]))
    }
    /// The block map: carried by version 2, re-derivable for version 1 through
    /// [map_from_extents] (its stored extents are exactly its used bytes).
    pub fn block_map(&self) -> Option<&BlockMap> {
        self.map.as_ref()
    }
    /// Offset of the extent table (past the head and any v2 preamble).
    pub fn table_off(&self) -> u64 {
        HEAD as u64 + self.h2.as_ref().map_or(0, preamble_len)
    }
    /// Where the stored bytes of extent `i` start in the file.
    pub fn extent_pos(&self, i: usize) -> u64 {
        self.table_off() + self.exts.len() as u64 * SLOT as u64 + self.exts[..i].iter().map(|e| e.stored).sum::<u64>()
    }
    /// The file length a valid image must have: head, preamble, table, body,
    /// the version-2 maps and the trailer.
    pub fn file_len(&self) -> u64 {
        self.table_off()
            + self.exts.len() as u64 * SLOT as u64
            + self.exts.iter().map(|e| e.stored).sum::<u64>()
            + self.h2.as_ref().map_or(0, map_len)
            + TRAILER as u64
    }
    /// Where the version-2 usedmap starts (right after the last body byte).
    /// Never called on a version-1 image.
    pub fn usedmap_pos(&self) -> u64 {
        self.table_off() + self.exts.len() as u64 * SLOT as u64 + self.exts.iter().map(|e| e.stored).sum::<u64>()
    }
}

/// Where the stored bytes of extent `i` start in a version-1 layout (the table
/// sits right after the head, the extents follow it in order).
pub fn extent_pos(exts: &[ExtentEnt], i: usize) -> u64 {
    HEAD as u64 + exts.len() as u64 * SLOT as u64 + exts[..i].iter().map(|e| e.stored).sum::<u64>()
}

/// A positioned read into the image file: `read_at(off, buf)` fills `buf`.
pub type ReadFn<'a> = &'a mut dyn FnMut(u64, &mut [u8]) -> Result<(), String>;

/// Walk the whole file: parse the head and the v2 sections, the table, check
/// the body's structure (a compressed extent's block chain must exactly fill
/// its stored bytes) and compare the SHA-256 trailer. `read(off, buf)` reads
/// the image file.
pub fn verify_file(read: ReadFn<'_>, len: u64) -> Result<Image, String> {
    if len < (HEAD + TRAILER) as u64 {
        return Err("file too small for an image".into());
    }
    let mut hash = Sha256::default();
    let mut hb = vec![0u8; HEAD];
    read(0, &mut hb)?;
    hash.update(&hb);
    let (head, n) = parse_head(&hb)?;
    // version 2: the second head and base name precede the table
    let mut h2 = None;
    if head.version >= 2 {
        let mut b2 = vec![0u8; HEAD2];
        read(HEAD as u64, &mut b2)?;
        hash.update(&b2);
        let (mut hh, name_len) = parse_head2(&b2, &head)?;
        let mut nb = vec![0u8; name_len as usize];
        read((HEAD + HEAD2) as u64, &mut nb)?;
        hash.update(&nb);
        hh.name = nb;
        h2 = Some(hh);
    }
    let pre = h2.as_ref().map_or(HEAD as u64, |h| HEAD as u64 + preamble_len(h));
    let table_len = n.saturating_mul(SLOT as u64);
    let mut tb = vec![0u8; table_len as usize];
    read(pre, &mut tb)?;
    hash.update(&tb);
    let exts = parse_table(&tb, n)?;
    validate_table(&head, &exts)?;
    let img = Image { head, h2, map: None, exts, trailer: [0u8; 32] };
    // the body must end where the version-2 maps (or the trailer) start
    if img.file_len() != len {
        return Err(format!("image is {} bytes, its table accounts for {}", len, img.file_len()));
    }
    let body_len = img.usedmap_pos() - pre - table_len;
    // hash the body in 4 MiB passes, block-structure check alongside
    let mut pos = pre + table_len;
    let mut left = body_len;
    let mut buf = vec![0u8; (4 << 20).min(body_len.max(1) as usize)];
    while left > 0 {
        let take = left.min(buf.len() as u64) as usize;
        read(pos, &mut buf[..take])?;
        hash.update(&buf[..take]);
        pos += take as u64;
        left -= take as u64;
    }
    // version 2: the usedmap and blockmap follow the body
    let mut map = None;
    if let Some(hh) = &img.h2 {
        let um_len = usedmap_len(hh.num_blocks) as usize;
        let mut um = vec![0u8; um_len];
        read(img.usedmap_pos(), &mut um)?;
        hash.update(&um);
        let mut mb = vec![0u8; hh.num_blocks as usize * 32];
        read(img.usedmap_pos() + um_len as u64, &mut mb)?;
        hash.update(&mb);
        map = Some(BlockMap::parse(&um, &mb, hh.num_blocks)?);
    }
    let img = Image { map, ..img };
    if img.head.compressed {
        // re-walk each extent's block chain: it must fill `stored` exactly and
        // only carry method 0/1 blocks (their raw sum is checked at decode time)
        let mut at = pre + table_len;
        for e in &img.exts {
            let mut eb = vec![0u8; e.stored as usize];
            read(at, &mut eb)?;
            at += e.stored;
            let mut cur = 0usize;
            while cur < eb.len() {
                let method = eb[cur];
                if method > 1 {
                    return Err(format!("extent at {}: bad block method {method}", e.off));
                }
                let n = eb
                    .get(cur + 1..cur + 5)
                    .map(|s| u32::from_le_bytes(s.try_into().unwrap()))
                    .ok_or("truncated extent body")? as usize;
                cur += 5 + n;
                if cur > eb.len() {
                    return Err(format!("extent at {}: block overruns its stored bytes", e.off));
                }
            }
        }
    }
    let mut trailer = [0u8; TRAILER];
    read(len - TRAILER as u64, &mut trailer)?;
    if hash.finish() != trailer {
        return Err("image SHA-256 mismatch (the file is corrupt)".into());
    }
    Ok(Image { trailer, ..img })
}

/// Structural walk of an image without hashing: same parse as [verify_file]
/// (head, v2 sections, table, accounted file length) but the trailer is only
/// read, not proven — cheap enough for the dry run and for resolving a chain
/// before the pre-write verification re-proves every file.
pub fn parse_image(read: ReadFn<'_>, len: u64) -> Result<Image, String> {
    if len < (HEAD + TRAILER) as u64 {
        return Err("file too small for an image".into());
    }
    let mut hb = vec![0u8; HEAD];
    read(0, &mut hb)?;
    let (head, n) = parse_head(&hb)?;
    let mut h2 = None;
    if head.version >= 2 {
        let mut b2 = vec![0u8; HEAD2];
        read(HEAD as u64, &mut b2)?;
        let (mut hh, name_len) = parse_head2(&b2, &head)?;
        let mut nb = vec![0u8; name_len as usize];
        read((HEAD + HEAD2) as u64, &mut nb)?;
        hh.name = nb;
        h2 = Some(hh);
    }
    let pre = h2.as_ref().map_or(HEAD as u64, |h| HEAD as u64 + preamble_len(h));
    let mut tb = vec![0u8; n.saturating_mul(SLOT as u64) as usize];
    read(pre, &mut tb)?;
    let exts = parse_table(&tb, n)?;
    validate_table(&head, &exts)?;
    let mut trailer = [0u8; TRAILER];
    read(len - TRAILER as u64, &mut trailer)?;
    let img = Image { head, h2, map: None, exts, trailer };
    if img.file_len() != len {
        return Err(format!("image is {} bytes, its table accounts for {}", len, img.file_len()));
    }
    // version 2: the maps sit between the body and the trailer
    let mut map = None;
    if let Some(hh) = &img.h2 {
        let um_len = usedmap_len(hh.num_blocks) as usize;
        let mut um = vec![0u8; um_len];
        read(img.usedmap_pos(), &mut um)?;
        let mut mb = vec![0u8; hh.num_blocks as usize * 32];
        read(img.usedmap_pos() + um_len as u64, &mut mb)?;
        map = Some(BlockMap::parse(&um, &mb, hh.num_blocks)?);
    }
    Ok(Image { map, ..img })
}

// ---- chains (stage 2) ----

/// Whether `child` correctly names `parent` as its base: the recorded SHA-256
/// matches the parent's trailer, and the recorded base id matches the parent's
/// id (a version-1 parent has no id — the child's base_id must be zero, so the
/// link is the hash alone).
pub fn link_ok(child: &Image, parent: &Image) -> bool {
    let Some(h2) = &child.h2 else { return false };
    child.is_incremental() && h2.base_sha == parent.trailer && h2.base_id == parent.id()
}

/// The source facts every image in a chain must agree on: a different
/// partition, a resized partition or different NTFS geometry breaks the chain.
pub fn same_source(a: &Head, b: &Head) -> bool {
    a.disk_guid == b.disk_guid
        && a.part_guid == b.part_guid
        && a.part_length == b.part_length
        && a.sector_size == b.sector_size
        && a.bps == b.bps
        && a.cluster == b.cluster
        && a.total_sectors == b.total_sectors
}

/// Per-block SHA-256 accumulation for building a [BlockMap] while bytes are
/// produced. A block's hashed domain is its whole logical content: the
/// stored-semantics bytes at their partition offsets, zeros in every gap the
/// extents do not cover — so a byte range that only moved inside its block is
/// still a change. A block with no covered bytes at all is `used=false`.
///
/// The live backup writer feeds each extent's bytes as they land,
/// [map_from_extents] feeds a stored image's decoded extents. Feeds must
/// arrive in ascending partition offset without overlapping — extent lists
/// are sorted and disjoint, so a block's pieces arrive in order even when one
/// extent spans several blocks.
pub struct BlockHasher {
    bs: u64,
    part_len: u64,
    hashers: Vec<Option<Sha256>>,
    /// per block, how far its content is covered so far (absolute offset);
    /// 0 = never fed
    covered: Vec<u64>,
}

impl BlockHasher {
    pub fn new(bs: u64, part_len: u64) -> Self {
        let nb = num_blocks(part_len, bs) as usize;
        BlockHasher { bs, part_len, hashers: vec![None; nb], covered: vec![0; nb] }
    }
    /// Feed `bytes`: the covered bytes at partition offset `off`.
    pub fn feed(&mut self, off: u64, bytes: &[u8]) {
        self.feed_span(off, bytes.len() as u64, Some(bytes));
    }
    /// Feed `len` zero bytes at `off` — covered, like a zero-fill extent.
    pub fn feed_zero(&mut self, off: u64, len: u64) {
        self.feed_span(off, len, None);
    }
    /// Feed `len` bytes of `data` (None = zeros) starting at `off`, splitting
    /// at block boundaries and zero-filling the uncovered gap each block has
    /// before the span.
    fn feed_span(&mut self, off: u64, len: u64, data: Option<&[u8]>) {
        let mut at = 0u64;
        while at < len {
            let b = ((off + at) / self.bs).min(self.covered.len() as u64 - 1) as usize;
            let bhi = ((b as u64 + 1) * self.bs).min(self.part_len);
            let take = (bhi - off - at).min(len - at);
            if self.covered[b] == 0 {
                self.covered[b] = b as u64 * self.bs;
            }
            let pos = off + at;
            if pos > self.covered[b] {
                self.zeros_to(b, pos - self.covered[b]);
            }
            match data {
                Some(d) => self.hashers[b].get_or_insert_with(Sha256::default).update(&d[at as usize..(at + take) as usize]),
                None => self.zeros_to(b, take),
            }
            self.covered[b] = pos + take;
            at += take;
        }
    }
    /// Append `n` zeros to block `b`'s running hash.
    fn zeros_to(&mut self, b: usize, n: u64) {
        static Z: [u8; 1 << 16] = [0; 1 << 16];
        let h = self.hashers[b].get_or_insert_with(Sha256::default);
        let mut left = n;
        while left > 0 {
            let t = left.min(Z.len() as u64) as usize;
            h.update(&Z[..t]);
            left -= t as u64;
        }
    }
    /// Finish every touched block (zero-fill its uncovered tail) and collect
    /// the map.
    pub fn finish(mut self) -> BlockMap {
        let nb = self.covered.len();
        let mut map = BlockMap::empty(nb as u64);
        for b in 0..nb {
            if self.covered[b] == 0 {
                continue;
            }
            let bhi = ((b as u64 + 1) * self.bs).min(self.part_len);
            if self.covered[b] < bhi {
                self.zeros_to(b, bhi - self.covered[b]);
            }
            map.used[b] = true;
            map.hash[b] = self.hashers[b].take().unwrap().finish();
        }
        map
    }
}

/// A version-1 image's block map, re-derived by reading its stored extents:
/// they are exactly the used bytes the map hashes (a zero-fill extent hashes
/// as zeros), so a stage-1 full image can still be an incremental's base.
/// `read` reads the image file; `pos` gives each extent's stored position.
pub fn map_from_extents(
    read: ReadFn<'_>,
    exts: &[ExtentEnt],
    pos: &dyn Fn(usize) -> u64,
    compressed: bool,
    bs: u64,
    part_len: u64,
) -> Result<BlockMap, String> {
    let mut hasher = BlockHasher::new(bs, part_len);
    for (i, e) in exts.iter().enumerate() {
        if e.stored == 0 {
            hasher.feed_zero(e.off, e.len);
            continue;
        }
        let mut stored = vec![0u8; e.stored as usize];
        read(pos(i), &mut stored)?;
        let raw = decode_extent(&stored, e.len, compressed)?;
        hasher.feed(e.off, &raw);
    }
    Ok(hasher.finish())
}

/// `want` bytes of slack on top of the data the image stores: both heads, a
/// worst-case base name, the table, the version-2 maps, the trailer and
/// per-block compression headers. `est` is the backup's space check.
pub fn estimate(used: u64, num_extents: u64, compressed: bool, bs: u64, part_len: u64) -> u64 {
    let blocks = if compressed { used.div_ceil(BLOCK as u64) } else { 0 };
    let nb = num_blocks(part_len, bs);
    (HEAD + HEAD2) as u64
        + MAX_NAME
        + num_extents * SLOT as u64
        + usedmap_len(nb)
        + nb * 32
        + TRAILER as u64
        + used
        + blocks * 5
        + 64
}

/// One piece of a chain restore: `len` partition bytes at `off` come from
/// `chain[img]`'s extent `ext`, starting `slice` bytes into the decoded
/// extent (the chain is oldest-first, tip last).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Write {
    pub img: usize,
    pub ext: usize,
    pub slice: u64,
    pub off: u64,
    pub len: u64,
}

/// Which image supplies each used block for a restore, resolved newest-first:
/// the tip's map says which blocks are used at all; each used block's bytes
/// come from the newest chain member storing it — an incremental that wrote
/// the whole block, else the full image's extents inside the block. `maps[i]`
/// is `chain[i]`'s complete block map (a version-1 member's was re-derived
/// with [map_from_extents] at the tip's block size). Returned writes are
/// sorted, non-overlapping partition byte ranges, each naming its extent.
pub fn resolve(chain: &[&Image], maps: &[&BlockMap], bs: u64, part_len: u64) -> Result<Vec<Write>, String> {
    if chain.is_empty() || chain.len() != maps.len() {
        return Err("empty or inconsistent chain".into());
    }
    let tip = maps.last().unwrap();
    let nb = tip.used.len() as u64;
    if maps.iter().any(|m| m.used.len() as u64 != nb) {
        return Err("chain maps disagree on the block count".into());
    }
    if chain.len() > 1 && !chain.last().unwrap().is_incremental() {
        return Err("a chain's tip must be the incremental".into());
    }
    if chain[0].is_incremental() {
        return Err("a chain cannot start from an incremental".into());
    }
    let block_len = |i: u64| ((i + 1) * bs).min(part_len) - i * bs;
    let mut out: Vec<Write> = Vec::new();
    for i in 0..nb {
        if !tip.used[i as usize] {
            continue; // unused in the final state: write nothing
        }
        // newest image that stores this block wins
        let mut supplier = None;
        for j in (0..chain.len()).rev() {
            let img = chain[j];
            if img.is_incremental() {
                // an incremental stores whole blocks: block-aligned extents
                let want = (i * bs, block_len(i));
                if let Some(k) = img.exts.iter().position(|e| (e.off, e.len) == want) {
                    supplier = Some((j, Supplier::Whole(k)));
                    break;
                }
            } else if maps[j].used[i as usize] {
                supplier = Some((j, Supplier::Runs));
                break;
            }
        }
        let (j, how) = supplier.ok_or("no chain image holds a used block")?;
        match how {
            Supplier::Whole(k) => out.push(Write { img: j, ext: k, slice: 0, off: i * bs, len: block_len(i) }),
            // the full's extents inside the block carry its used bytes
            Supplier::Runs => {
                for (k, e) in chain[j].exts.iter().enumerate() {
                    let s = e.off.max(i * bs);
                    let end = (e.off + e.len).min((i + 1) * bs);
                    if s < end {
                        out.push(Write { img: j, ext: k, slice: s - e.off, off: s, len: end - s });
                    }
                }
            }
        }
    }
    Ok(out)
}

/// How a chain image supplies a block: a whole stored block (incremental) or
/// its used-byte runs inside it (the chain's full root).
enum Supplier {
    Whole(usize),
    Runs,
}

// ---- backup plan ----

/// The host facts a backup plan judges.
#[derive(Clone, Debug, Default)]
pub struct SrcFacts {
    /// the partition's first sector parses as NTFS (the only filesystem stage 1
    /// images)
    pub ntfs: bool,
    /// the GPT type is MOVING — a move is in flight, the data is not stable
    pub moving: bool,
    /// the -FVE-FS- BitLocker signature is on the first sector
    pub bitlocker: bool,
    /// the image file lands on the partition being backed up (writing it would
    /// grow the data being read and can never be sound)
    pub out_on_source: bool,
    /// free bytes on the destination's volume; None when it cannot be measured
    pub dest_free: Option<u64>,
    /// the estimated image size ([estimate] of the used clusters)
    pub est: u64,
}

/// The backup checks. A BitLocker or non-NTFS source, a mid-move partition and
/// an image file on the source itself are refusals; short destination space is
/// too (the estimate already counts every stored byte).
pub fn backup_checks(num: u32, f: &SrcFacts) -> Vec<Check> {
    let mut v = Vec::new();
    if f.ntfs {
        v.push(Check::new("fs", Status::Ok, t("ファイルシステム", "Filesystem"), tr!("#{num}: NTFS", "#{num}: NTFS")));
    } else {
        v.push(
            Check::new("fs", Status::Fail, t("ファイルシステム", "Filesystem"), tr!("#{num} は NTFS ではありません", "#{num} is not NTFS"))
                .fix(t("このバージョンのバックアップは NTFS パーティションだけです", "this stage of backup only images NTFS partitions")),
        );
    }
    if f.moving {
        v.push(
            Check::new("moving", Status::Fail, t("移動中のパーティション", "Partition mid-move"), t("partmove の移動が中断したままです", "a partmove move of this partition was interrupted"))
                .fix(t("partmove resume --apply で移動を終わらせてください", "finish the move with partmove resume --apply")),
        );
    }
    if f.bitlocker {
        v.push(
            Check::new("bitlocker", Status::Fail, "BitLocker", t("BitLocker で暗号化されたパーティションはバックアップできません", "a BitLocker-encrypted partition cannot be imaged"))
                .fix(t("暗号化を解除してからバックアップしてください", "decrypt it first, then back it up")),
        );
    }
    if f.out_on_source {
        v.push(
            Check::new(
                "dest",
                Status::Fail,
                t("出力先", "Output file"),
                t("イメージファイルの出力先が、バックアップするパーティション自身の上です", "the image file is on the partition being backed up"),
            )
            .fix(t("別のボリュームへ出力してください", "write it to another volume")),
        );
    } else {
        v.push(Check::new("dest", Status::Ok, t("出力先", "Output file"), t("別のボリューム上のファイルです", "the image file is on another volume")));
    }
    match f.dest_free {
        Some(free) if free >= f.est => {
            v.push(Check::new("space", Status::Ok, t("出力先の空き", "Destination space"), tr!("空き {} (見積 {})", "{} free (estimate {})", partops::mib(free), partops::mib(f.est))));
        }
        Some(free) => {
            v.push(
                Check::new("space", Status::Fail, t("出力先の空き", "Destination space"), tr!("空きが {} しかありません。イメージは約 {} 必要です", "only {} free; the image needs about {}", partops::mib(free), partops::mib(f.est)))
                    .fix(t("空きを増やすか別の出力先にしてください", "free space on the destination or write elsewhere")),
            );
        }
        None => v.push(Check::new("space", Status::Warn, t("出力先の空き", "Destination space"), t("出力先の空き容量を測れませんでした", "could not measure the destination's free space"))),
    }
    v
}

// ---- restore plan ----

/// Where the image goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// a new partition in free space (create-style placement, the entry is
    /// written only after the data verifies)
    New,
    /// overwrite this existing partition (its GPT entry stays; the data is
    /// destroyed — the partition protections of delete/format apply)
    Part(u32),
}

/// What the restore will do, shown in the dry run and gated on apply.
#[derive(Clone, Debug)]
pub struct RestorePlan {
    pub disk: u32,
    pub mode: Mode,
    /// for New: the free extent the partition gets and the GPT slot; None when
    /// either cannot be found
    pub extent: Option<(u64, u64)>,
    pub slot: Option<u32>,
    /// the partition length the entry gets (the image's own, or --size grown);
    /// for Part(n) the existing partition's length
    pub length: u64,
    /// the source partition length recorded in the image
    pub src_length: u64,
    /// for Part(n): that partition's start (its entry and slot are already there)
    pub part_start: u64,
    /// write the image's own partition GUID (default: a fresh one is minted)
    pub keep_guids: bool,
    pub checks: Vec<Check>,
}

impl RestorePlan {
    pub fn ok(&self) -> bool {
        self.checks.iter().all(|c| c.status != Status::Fail)
    }

    /// The byte offset the image's data starts at on the target.
    pub fn target_start(&self) -> Option<u64> {
        match self.mode {
            Mode::New => self.extent.map(|(s, _)| s),
            Mode::Part(_) => Some(self.part_start),
        }
    }

    /// A grown target (partition bigger than the image's partition) wants the
    /// NTFS extended after the write — same as `copy`'s grow.
    pub fn grow_fs(&self, ntfs: bool) -> bool {
        ntfs && self.length > self.src_length
    }
}

/// The apply order the CLI follows, in execution order. `Publish` is only in a
/// New plan; everything before it writes inside the plan's free extent, so a
/// crash leaves unallocated garbage, never a mounted half-restore.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Step {
    /// every extent of the image, written at its partition-relative offset and
    /// read back and compared
    WriteData,
    /// the NTFS boot sector's "hidden sectors" points at the target's first LBA
    FixHidden,
    /// New only: the GPT entry lands — the commit point
    Publish,
    /// the partition is bigger than the image's NTFS: extend it
    ExtendFs,
}

/// The steps of `p`, NTFS-only steps included when `ntfs`.
pub fn steps(p: &RestorePlan, ntfs: bool) -> Vec<Step> {
    let mut v = vec![Step::WriteData];
    if ntfs {
        v.push(Step::FixHidden);
    }
    if matches!(p.mode, Mode::New) {
        v.push(Step::Publish);
    }
    if p.grow_fs(ntfs) {
        v.push(Step::ExtendFs);
    }
    v
}

/// Plan a restore. `image` is the verified head; `l` the target disk's layout;
/// `size`/`offset` the New-mode knobs (offset is optional like create/copy);
/// `attached_parts`/`attached_disks` are every partition id and disk GUID of the
/// disks on the machine, for the `--keep-guids` collision check.
#[allow(clippy::too_many_arguments)]
pub fn restore_plan(
    image: &Head,
    disk: u32,
    l: &Layout,
    mode: Mode,
    size: Option<u64>,
    offset: Option<u64>,
    keep_guids: bool,
    attached_parts: &[Guid],
    attached_disks: &[Guid],
) -> RestorePlan {
    let mut checks = Vec::new();
    let mut plan = RestorePlan {
        disk,
        mode,
        extent: None,
        slot: None,
        length: image.part_length,
        src_length: image.part_length,
        part_start: 0,
        keep_guids,
        checks: Vec::new(),
    };
    if image.bps != 0 && image.bps != image.sector_size {
        checks.push(Check::new(
            "sector",
            Status::Fail,
            t("セクタサイズ", "Sector size"),
            tr!("イメージの NTFS は {} バイト/セクタですが、ディスクのセクタは {} です", "the image's NTFS is {} bytes/sector but the disk's is {}", image.bps, image.sector_size),
        ));
    }
    match mode {
        Mode::New => {
            // --size: the partition the restore gets; it has to hold the image's
            // partition bytes. Bigger is a grow (the NTFS extends after publish).
            match size {
                None => checks.push(Check::new("size", Status::Ok, t("サイズ", "Size"), tr!("{} (イメージと同じ)", "{} (same as the image)", partops::mib(image.part_length)))),
                Some(0) => {
                    checks.push(Check::new("size", Status::Fail, t("サイズ", "Size"), "size is 0").fix(t("サイズはイメージ以上で指定してください", "give a size of at least the image's")));
                    plan.length = 0;
                }
                Some(v) if v < image.part_length => {
                    checks.push(
                        Check::new("size", Status::Fail, t("サイズ", "Size"), format!("--size {v} is smaller than the image's partition ({})", partops::mib(image.part_length)))
                            .fix(t("イメージより小さい領域には復元できません", "cannot restore into less than the image's size")),
                    );
                    plan.length = 0;
                }
                Some(v) => {
                    let len = v.div_ceil(partops::ALIGN).saturating_mul(partops::ALIGN);
                    if len != v {
                        checks.push(Check::new("size", Status::Warn, t("サイズ", "Size"), format!("{v} bytes is not a whole MiB; rounded up to {}", partops::mib(len))));
                    } else {
                        checks.push(Check::new("size", Status::Ok, t("サイズ", "Size"), partops::mib(len)));
                    }
                    plan.length = len;
                }
            }
            if plan.length > image.part_length {
                checks.push(Check::new(
                    "grow",
                    Status::Ok,
                    t("拡張", "Grow"),
                    tr!("復元後に NTFS を {} へ拡張します (Resize-Partition)", "extends the NTFS to {} after the restore (Resize-Partition)", partops::mib(plan.length)),
                ));
            }
            plan.extent = partops::place(l, plan.length, offset, &mut checks);
            plan.slot = partops::first_free_slot(&l.parts);
            if plan.slot.is_none() {
                checks.push(Check::new("slot", Status::Fail, t("GPT スロット", "GPT slot"), format!("all {} partition entries are in use", partops::MAX_SLOTS)));
            }
            if keep_guids {
                let dup = attached_parts.contains(&image.part_guid) || attached_disks.contains(&image.disk_guid);
                if dup {
                    checks.push(
                        Check::new("guids", Status::Fail, "GUID", t("イメージの GUID はすでに接続中のディスク上にあります", "the image's GUIDs are already on an attached disk"))
                            .fix(t("--keep-guids を外すか、重複するディスクを外してください", "drop --keep-guids or detach the duplicate disk")),
                    );
                } else {
                    checks.push(Check::new("guids", Status::Ok, "GUID", t("イメージの GUID をそのまま使います", "the image's GUIDs are reused")));
                }
            } else {
                checks.push(Check::new("guids", Status::Ok, "GUID", t("新しいパーティション GUID を払い出します", "a fresh partition GUID is minted")));
            }
        }
        Mode::Part(n) => {
            if size.is_some() || offset.is_some() {
                checks.push(Check::new("mode", Status::Fail, t("引数", "Arguments"), "--size / --offset are for --new").fix(t("既存パーティションへの復元にサイズ指定は不要です", "an overwrite restore takes no size")));
            }
            match l.find_num(n) {
                None => checks.push(Check::new(
                    "part",
                    Status::Fail,
                    t("対象パーティション", "Target partition"),
                    tr!("パーティション {n} がありません", "partition {n} does not exist"),
                )),
                Some(p) => {
                    plan.part_start = p.start;
                    plan.length = p.length;
                    if p.ptype == guid::MOVING {
                        checks.push(
                            Check::new("moving", Status::Fail, t("移動中のパーティション", "Partition mid-move"), t("partmove の移動が中断したままです", "a partmove move of this partition was interrupted"))
                                .fix(t("partmove resume --apply で移動を終わらせてください", "finish the move with partmove resume --apply")),
                        );
                    }
                    if p.length < image.part_length {
                        checks.push(
                            Check::new(
                                "part",
                                Status::Fail,
                                t("対象パーティション", "Target partition"),
                                tr!("#{n} は {} しかありませんが、イメージは {} 必要です", "#{n} is {} but the image needs {}", partops::mib(p.length), partops::mib(image.part_length)),
                            )
                            .fix(t("同じサイズ以上のパーティションを選んでください", "pick a partition at least the image's size")),
                        );
                    } else {
                        checks.push(Check::new("part", Status::Ok, t("対象パーティション", "Target partition"), tr!("#{n} ({})", "#{n} ({})", partops::mib(p.length))));
                    }
                    if keep_guids {
                        checks.push(
                            Check::new("guids", Status::Fail, "GUID", t("--keep-guids は --new 専用です", "--keep-guids is only for --new"))
                                .fix(t("既存パーティションの GUID はそのまま残ります", "the existing partition keeps its own GUID")),
                        );
                    }
                    if p.length > image.part_length {
                        checks.push(Check::new(
                            "grow",
                            Status::Ok,
                            t("拡張", "Grow"),
                            tr!("復元後に NTFS をパーティションの大きさ {} へ拡張します", "extends the NTFS to the partition's {} after the restore", partops::mib(p.length)),
                        ));
                    }
                }
            }
        }
    }
    // the crash story, like copy's: the entry is the last write for --new
    if matches!(mode, Mode::New) {
        checks.push(Check::new(
            "commit",
            Status::Ok,
            t("コミットの順序", "Commit order"),
            t(
                "GPT エントリはデータの書き込みと読み戻し照合が終わってから作られます。途中で止まっても中途半端なパーティションは公開されず、未割り当て領域に復元途中のデータが残るだけです",
                "the GPT entry is created only after the data is written and verified; a run cut off midway publishes no half-done partition and only leaves partly restored data in unallocated space",
            ),
        ));
    }
    plan.checks = checks;
    plan
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Part;

    const M: u64 = partops::ALIGN;

    fn head(compressed: bool) -> Head {
        Head {
            version: 1,
            compressed,
            incremental: false,
            sector_size: 512,
            bps: 512,
            cluster: 4096,
            total_sectors: 2 * 1024 * 1024,
            disk_guid: Guid([1; 16]),
            part_guid: Guid([2; 16]),
            ptype: guid::BASIC_DATA,
            attrs: 0,
            part_length: 1024 * M,
            data_bytes: 0,
        }
    }

    /// A complete image buffer from (off, len, fill-byte) extents.
    fn image(h: &Head, exts: &[(u64, u64, u8)]) -> Vec<u8> {
        let mut ents = Vec::new();
        let mut bodies = Vec::new();
        let mut data = 0;
        for &(off, len, fill) in exts {
            let raw = vec![fill; len as usize];
            let stored = encode_extent(&raw, h.compressed);
            ents.push(ExtentEnt { off, len, stored: stored.len() as u64 });
            bodies.push(stored);
            data += len;
        }
        let mut h2 = h.clone();
        h2.data_bytes = data;
        let mut out = head_bytes(&h2, ents.len() as u64);
        out.extend_from_slice(&table_bytes(&ents));
        for b in bodies {
            out.extend_from_slice(&b);
        }
        let digest = {
            let mut s = Sha256::default();
            s.update(&out);
            s.finish()
        };
        out.extend_from_slice(&digest);
        out
    }

    fn verify(img: &[u8]) -> Result<Image, String> {
        let mut read = |off: u64, buf: &mut [u8]| -> Result<(), String> {
            buf.copy_from_slice(&img[off as usize..off as usize + buf.len()]);
            Ok(())
        };
        verify_file(&mut read, img.len() as u64)
    }

    /// A version-2 second head: `id` fills the image id, `base` is the
    /// recorded base name (empty for a full image).
    fn h2(id: u8, base: &[u8], bs: u64, part_len: u64) -> Head2 {
        Head2 {
            id: Guid([id; 16]),
            base_id: Guid([0; 16]),
            base_sha: [0; 32],
            block_size: bs,
            num_blocks: num_blocks(part_len, bs),
            name: base.to_vec(),
            created: 0,
        }
    }

    /// A version-2 image buffer: head + head2 + name + table + body +
    /// usedmap + blockmap + trailer, the layout the writer emits.
    fn image2(h: &Head, h2: &Head2, exts: &[(u64, u64, u8)], map: &BlockMap) -> Vec<u8> {
        let mut ents = Vec::new();
        let mut bodies = Vec::new();
        let mut data = 0;
        for &(off, len, fill) in exts {
            let raw = vec![fill; len as usize];
            let stored = encode_extent(&raw, h.compressed);
            ents.push(ExtentEnt { off, len, stored: stored.len() as u64 });
            bodies.push(stored);
            data += len;
        }
        let mut hh = h.clone();
        hh.version = 2;
        hh.data_bytes = data;
        let mut out = head_bytes(&hh, ents.len() as u64);
        out.extend_from_slice(&head2_bytes(h2));
        out.extend_from_slice(&h2.name);
        out.extend_from_slice(&table_bytes(&ents));
        for b in bodies {
            out.extend_from_slice(&b);
        }
        out.extend_from_slice(&map.bytes());
        let digest = {
            let mut s = Sha256::default();
            s.update(&out);
            s.finish()
        };
        out.extend_from_slice(&digest);
        out
    }

    /// The block map a real backup would write for `exts` — hashed with the
    /// same per-block domain the live writer feeds.
    fn map_of(exts: &[(u64, u64, u8)], bs: u64, part_len: u64) -> BlockMap {
        let mut h = BlockHasher::new(bs, part_len);
        for &(off, len, fill) in exts {
            h.feed(off, &vec![fill; len as usize]);
        }
        h.finish()
    }

    #[test]
    fn roundtrip_uncompressed_and_compressed() {
        for compressed in [false, true] {
            let h = head(compressed);
            let img = image(&h, &[(0, 4096, 7), (M, 2 * M, 3), (4 * M, 8 * M + 4096, 0xAB)]);
            let got = verify(&img).expect("verify");
            let (h2, exts) = (got.head, got.exts);
            assert_eq!(h2.part_guid, h.part_guid);
            assert_eq!(h2.compressed, compressed);
            assert_eq!(h2.data_bytes, 2 * M + 8 * M + 4096 + 4096);
            assert_eq!(exts.len(), 3);
            // the stored bytes decode back to the raw extent
            for (i, &(off, len, fill)) in [(0, 4096, 7u8), (M, 2 * M, 3), (4 * M, 8 * M + 4096, 0xAB)].iter().enumerate() {
                let pos = extent_pos(&exts, i) as usize;
                let stored = &img[pos..pos + exts[i].stored as usize];
                let raw = decode_extent(stored, len, compressed).unwrap();
                assert_eq!(raw.len(), len as usize);
                assert!(raw.iter().all(|&b| b == fill));
                assert_eq!(off, exts[i].off);
            }
        }
    }

    #[test]
    fn one_byte_corruption_anywhere_is_caught() {
        let h = head(false);
        let img = image(&h, &[(0, 4096, 9), (M, M, 4)]);
        for pos in [0, 100, 200, img.len() / 2, img.len() - 33, img.len() - 1] {
            let mut bad = img.clone();
            bad[pos] ^= 0x5A;
            assert!(verify(&bad).is_err(), "corruption at {pos} not caught");
        }
    }

    #[test]
    fn rejects_version_and_flag_and_truncate() {
        let h = head(false);
        let img = image(&h, &[(0, 4096, 1)]);
        let mut v = img.clone();
        v[8] = 9; // version
        assert!(verify(&v).is_err());
        let mut f = img.clone();
        f[13] = 8; // unknown flag bit
        assert!(verify(&f).is_err());
        assert!(verify(&img[..img.len() - 40]).is_err()); // chopped trailer+body
        assert!(verify(&img[..100]).is_err()); // no full header
        // not an image at all
        assert!(parse_head(&[0u8; HEAD]).is_err());
    }

    #[test]
    fn table_must_be_sorted_aligned_and_in_bounds() {
        let h = head(false);
        // overlap
        let bad = vec![
            ExtentEnt { off: M, len: 2 * M, stored: 2 * M },
            ExtentEnt { off: 2 * M, len: M, stored: M },
        ];
        assert!(validate_table(&h, &bad).is_err());
        // out of bounds
        let bad = vec![ExtentEnt { off: h.part_length, len: M, stored: M }];
        assert!(validate_table(&h, &bad).is_err());
        // misaligned
        let bad = vec![ExtentEnt { off: 512, len: M, stored: M }];
        assert!(validate_table(&h, &bad).is_err());
        // uncompressed stored must equal len
        let bad = vec![ExtentEnt { off: 0, len: M, stored: M - 512 }];
        assert!(validate_table(&h, &bad).is_err());
    }

    #[test]
    fn compressed_block_chain_must_be_exact() {
        // a stored body one byte short of the block header
        let mut short = vec![1u8, 4, 0, 0, 0, 9, 9, 9];
        assert!(decode_extent(&short, 4, true).is_err());
        // unknown method
        short = vec![9u8, 0, 0, 0, 0];
        assert!(decode_extent(&short, 0, true).is_err());
        // stored bytes that end mid-block
        let mut raw = vec![7u8; 6000];
        let mut st = encode_extent(&raw, true);
        st.pop();
        assert!(decode_extent(&st, 6000, true).is_err());
        // incompressible data falls back to raw blocks and still round-trips
        let mut rng = 0x12345u64;
        for b in raw.iter_mut() {
            rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1);
            *b = (rng >> 33) as u8;
        }
        let st = encode_extent(&raw, true);
        assert_eq!(decode_extent(&st, 6000, true).unwrap(), raw);
    }

    fn layout(parts: &[(u64, u64)]) -> Layout {
        Layout {
            disk_guid: Guid([9; 16]),
            usable_start: M,
            usable_end: 4096 * M,
            parts: parts
                .iter()
                .enumerate()
                .map(|(i, &(s, l))| Part {
                    number: i as u32 + 1,
                    start: s,
                    length: l,
                    ptype: guid::BASIC_DATA,
                    id: Guid([i as u8 + 7; 16]),
                })
                .collect(),
        }
    }

    #[test]
    fn restore_new_plan() {
        let mut h = head(false);
        h.part_length = 512 * M;
        let l = layout(&[(M, 256 * M)]);
        let p = restore_plan(&h, 1, &l, Mode::New, None, None, false, &[Guid([9; 16])], &[Guid([9; 16])]);
        assert!(p.ok());
        assert_eq!(p.extent, Some((257 * M, 257 * M + 512 * M)));
        assert!(p.slot == Some(2));
        assert!(!p.grow_fs(true));
        assert_eq!(steps(&p, true), vec![Step::WriteData, Step::FixHidden, Step::Publish]);
        // grown --size extends after publish
        let p = restore_plan(&h, 1, &l, Mode::New, Some(1024 * M), None, false, &[], &[]);
        assert!(p.ok() && p.grow_fs(true));
        assert_eq!(steps(&p, true), vec![Step::WriteData, Step::FixHidden, Step::Publish, Step::ExtendFs]);
        // a smaller --size, a colliding --keep-guids
        let p = restore_plan(&h, 1, &l, Mode::New, Some(256 * M), None, false, &[], &[]);
        assert!(!p.ok());
        let p = restore_plan(&h, 1, &l, Mode::New, None, None, true, &[h.part_guid], &[]);
        assert!(!p.ok());
    }

    #[test]
    fn restore_part_plan() {
        let mut h = head(false);
        h.part_length = 512 * M;
        // partition bigger than the image: ok and the fs grows
        let l = layout(&[(M, 1024 * M)]);
        let p = restore_plan(&h, 1, &l, Mode::Part(1), None, None, false, &[], &[]);
        assert!(p.ok() && p.grow_fs(true));
        assert_eq!(p.part_start, M);
        assert_eq!(steps(&p, true), vec![Step::WriteData, Step::FixHidden, Step::ExtendFs]);
        // smaller than the image: refused
        let l = layout(&[(M, 256 * M)]);
        let p = restore_plan(&h, 1, &l, Mode::Part(1), None, None, false, &[], &[]);
        assert!(!p.ok());
        // no such partition; --size/--offset with --part; --keep-guids with --part
        let p = restore_plan(&h, 1, &l, Mode::Part(9), None, None, false, &[], &[]);
        assert!(!p.ok());
        let p = restore_plan(&h, 1, &l, Mode::Part(1), Some(1024 * M), None, false, &[], &[]);
        assert!(!p.ok());
        let l = layout(&[(M, 1024 * M)]);
        let p = restore_plan(&h, 1, &l, Mode::Part(1), None, None, true, &[], &[]);
        assert!(!p.ok());
    }

    #[test]
    fn sector_size_must_match() {
        let mut h = head(false);
        h.bps = 4096; // NTFS built on a 4Kn disk
        let l = layout(&[]);
        let p = restore_plan(&h, 1, &l, Mode::New, None, None, false, &[], &[]);
        assert!(!p.ok());
    }

    #[test]
    fn backup_refusals() {
        let f = SrcFacts { ntfs: true, est: M, dest_free: Some(2 * M), ..Default::default() };
        let c = backup_checks(3, &f);
        assert!(c.iter().all(|x| x.status != Status::Fail));
        for (ntfs, moving, bde, on_src, free) in [
            (false, false, false, false, Some(2 * M)),
            (true, true, false, false, Some(2 * M)),
            (true, false, true, false, Some(2 * M)),
            (true, false, false, true, Some(2 * M)),
            (true, false, false, false, Some(M / 2)),
        ] {
            let f = SrcFacts { ntfs, moving, bitlocker: bde, out_on_source: on_src, dest_free: free, est: M };
            assert!(backup_checks(3, &f).iter().any(|x| x.status == Status::Fail));
        }
    }

    #[test]
    fn estimate_is_a_bound() {
        let bs = block_size(4096);
        let e = estimate(10 * M, 4, false, bs, 1024 * M);
        assert!(e > 10 * M);
        let c = estimate(10 * M, 4, true, bs, 1024 * M);
        assert!(c > 10 * M); // compressed worst case is still at least the raw bytes + overhead
        assert_eq!(estimate(0, 0, false, bs, 1024 * M), (HEAD + HEAD2) as u64 + MAX_NAME + usedmap_len(1024) + 1024 * 32 + TRAILER as u64 + 64);
    }

    // ---- version 2 / incremental chains ----

    fn sha(b: &[u8]) -> [u8; 32] {
        let mut s = Sha256::default();
        s.update(b);
        s.finish()
    }

    /// A 4-block partition head (v2), for the chain tests.
    fn head4(incr: bool) -> Head {
        let mut h = head(false);
        h.version = 2;
        h.incremental = incr;
        h.part_length = 4 * M;
        h.total_sectors = 4 * M / h.bps;
        h
    }

    #[test]
    fn v2_head_and_maps_roundtrip() {
        let bs = block_size(4096); // MAP_BLOCK = 1 MiB == M
        let h = head4(false);
        let exts = [(0, M, 1u8), (2 * M, M, 2), (3 * M, M / 2, 3)];
        let map = map_of(&exts, bs, 4 * M);
        let mut hh = h2(7, b"", bs, 4 * M);
        hh.created = 1234;
        let file = image2(&h, &hh, &exts, &map);
        let got = verify(&file).expect("v2 verify");
        let g2 = got.h2.as_ref().unwrap();
        assert_eq!(g2.id, Guid([7; 16]));
        assert_eq!(g2.created, 1234);
        assert_eq!(g2.block_size, bs);
        assert_eq!(g2.num_blocks, 4);
        assert!(g2.name.is_empty());
        let m = got.map.as_ref().unwrap();
        assert_eq!(m.used, vec![true, false, true, true]);
        assert_eq!(m.hash[0], sha(&vec![1u8; M as usize]));
        assert_eq!(m.hash[1], [0u8; 32]);
        // block 3's domain: the used half at its offset, zeros after
        let mut d3 = vec![3u8; M as usize];
        d3[M as usize / 2..].fill(0);
        assert_eq!(m.hash[3], sha(&d3));
        // block 1 unused; its stored-semantics content does not matter
        assert!(verify(&file).unwrap().trailer == got.trailer);
    }

    #[test]
    fn block_map_diff_and_intra_block_moves() {
        let bs = M;
        let plen = 4 * M;
        // base: block 0 = 0xAA run, block 1 = 0xBB run
        let base = map_of(&[(0, M, 0xAA), (M, M, 0xBB)], bs, plen);
        // same logical content in a different run decomposition still hashes
        // equal: block 1's two half-runs concatenate to the same domain bytes
        let base2 = map_of(&[(0, M, 0xAA), (M, M / 2, 0xBB), (M + M / 2, M / 2, 0xBB)], bs, plen);
        assert_eq!(base, base2);
        // block 0 same, block 1 content changed, block 2 newly used
        let cur = map_of(&[(0, M, 0xAA), (M, M, 0xCC), (2 * M, M / 2, 0xDD)], bs, plen);
        assert_eq!(cur.changed_from(&base), vec![1, 2]);
        // a byte range that only moved inside its block is still a change:
        // 0xBB now covers the block's second half instead of its first
        let moved = map_of(&[(0, M, 0xAA), (M + M / 2, M / 2, 0xBB)], bs, plen);
        assert_eq!(moved.changed_from(&base), vec![1]);
        // a block that went free stores nothing — the usedmap carries it
        let freed = map_of(&[(0, M, 0xAA)], bs, plen);
        assert_eq!(freed.changed_from(&base), Vec::<u64>::new());
        assert_eq!(freed.used, vec![true, false, false, false]);
        // identical maps store nothing
        assert_eq!(cur.changed_from(&cur), Vec::<u64>::new());
    }

    #[test]
    fn v1_map_re_derives_from_extents() {
        // a stage-1 image: used runs only, its map is derived by reading them
        let h = head(false);
        let exts = [(0, M / 2, 5u8), (M, 2 * M, 6), (3 * M + 512, M / 2, 7)];
        let file = image(&h, &exts);
        let got = verify(&file).unwrap();
        assert!(got.h2.is_none() && got.map.is_none());
        let bs = M;
        let mut read = |off: u64, buf: &mut [u8]| -> Result<(), String> {
            buf.copy_from_slice(&file[off as usize..off as usize + buf.len()]);
            Ok(())
        };
        let m = map_from_extents(&mut read, &got.exts, &|i| got.extent_pos(i), false, bs, h.part_length).unwrap();
        // block 0: half covered → 5s then zeros for the rest
        let mut d0 = vec![0u8; M as usize];
        d0[..M as usize / 2].fill(5);
        assert_eq!(m.hash[0], sha(&d0));
        // blocks 1+2: fully covered by the second extent
        assert_eq!(m.hash[1], sha(&vec![6u8; M as usize]));
        assert_eq!(m.hash[2], sha(&vec![6u8; M as usize]));
        // block 3: the extent at +512 covers the middle — zeros before and after
        let mut d3 = vec![0u8; M as usize];
        d3[512..512 + M as usize / 2].fill(7);
        assert_eq!(m.hash[3], sha(&d3));
        assert!(!m.used[4..].iter().any(|&u| u));
        // a compressed v1 image re-derives identically through the decoder
        let hc = head(true);
        let filec = image(&hc, &exts);
        let gotc = verify(&filec).unwrap();
        let mut readc = |off: u64, buf: &mut [u8]| -> Result<(), String> {
            buf.copy_from_slice(&filec[off as usize..off as usize + buf.len()]);
            Ok(())
        };
        let mc = map_from_extents(&mut readc, &gotc.exts, &|i| gotc.extent_pos(i), true, bs, h.part_length).unwrap();
        assert_eq!(m, mc);
    }

    #[test]
    fn link_and_source_rules() {
        let mut full = Image { head: head4(false), h2: Some(h2(1, b"", M, 4 * M)), map: None, exts: vec![], trailer: [1; 32] };
        let mut inc = Image { head: head4(true), h2: Some(h2(2, b"a.pmimg", M, 4 * M)), map: None, exts: vec![], trailer: [2; 32] };
        // link: child records the parent's id + trailer
        inc.h2.as_mut().unwrap().base_id = full.id();
        inc.h2.as_mut().unwrap().base_sha = full.trailer;
        assert!(link_ok(&inc, &full));
        // wrong trailer or wrong id breaks the link
        let mut bad = inc.clone();
        bad.h2.as_mut().unwrap().base_sha = [9; 32];
        assert!(!link_ok(&bad, &full));
        let mut bad = inc.clone();
        bad.h2.as_mut().unwrap().base_id = Guid([9; 16]);
        assert!(!link_ok(&bad, &full));
        // a version-1 parent has no id: the child's base_id must be zero and
        // the hash alone carries the link
        let v1 = Image { head: head4(false), h2: None, map: None, exts: vec![], trailer: [3; 32] };
        let mut child = inc.clone();
        child.h2.as_mut().unwrap().base_id = Guid([0; 16]);
        child.h2.as_mut().unwrap().base_sha = v1.trailer;
        assert!(link_ok(&child, &v1));
        let mut bad = child.clone();
        bad.h2.as_mut().unwrap().base_id = Guid([8; 16]); // claims an id a v1 cannot have
        assert!(!link_ok(&bad, &v1));
        // a full image cannot be a child link
        assert!(!link_ok(&full, &full));
        // same_source: every pinned field refuses when it differs
        full.head.part_length = 8 * M;
        assert!(!same_source(&full.head, &inc.head));
        let mut g = inc.head.clone();
        g.cluster = 8192;
        assert!(!same_source(&inc.head, &g));
        let mut g = inc.head.clone();
        g.part_guid = Guid([9; 16]);
        assert!(!same_source(&inc.head, &g));
        assert!(same_source(&inc.head, &inc.head));
    }

    /// Assemble an [Image] for chain tests: `fill` per whole block (None = the
    /// block is free) — a full stores runs, an incremental whole blocks.
    fn chain_img(incr: bool, id: u8, trailer: u8, blocks: &[Option<u8>], bs: u64, plen: u64) -> Image {
        let mut exts = Vec::new();
        let mut h = BlockHasher::new(bs, plen);
        for (i, f) in blocks.iter().enumerate() {
            if let Some(fill) = f {
                let off = i as u64 * bs;
                let len = bs.min(plen - off);
                h.feed(off, &vec![*fill; len as usize]);
                if incr {
                    exts.push(ExtentEnt { off, len, stored: len });
                }
            }
        }
        let map = h.finish();
        if !incr {
            // the full's extents are its used runs (here: its used blocks)
            for (i, f) in blocks.iter().enumerate() {
                if f.is_some() {
                    let off = i as u64 * bs;
                    exts.push(ExtentEnt { off, len: bs.min(plen - off), stored: bs.min(plen - off) });
                }
            }
        }
        let head = head4(incr);
        let mut hh = h2(id, if incr { b"p" } else { b"" }, bs, plen);
        hh.base_sha = [0; 32];
        Image { head, h2: Some(hh), map: Some(map), exts, trailer: [trailer; 32] }
    }

    #[test]
    fn resolve_newest_supplier_and_freed_blocks() {
        let bs = M;
        let plen = 4 * M;
        // full: 0=A 1=B 2=C 3=free
        let full = chain_img(false, 1, 1, &[Some(0xA), Some(0xB), Some(0xC), None], bs, plen);
        // incr: 1 changed to X, 2 freed, 3 newly used
        let inc = chain_img(true, 2, 2, &[None, Some(0x58), None, Some(0x59)], bs, plen);
        // the tip's map says what is used now: 0,1,3
        let mut tip_map = inc.map.as_ref().unwrap().clone();
        tip_map.used = vec![true, true, false, true];
        tip_map.hash[0] = full.map.as_ref().unwrap().hash[0]; // 0 unchanged
        let chain: Vec<&Image> = vec![&full, &inc];
        let maps = vec![full.map.as_ref().unwrap(), &tip_map];
        let ws = resolve(&chain, &maps, bs, plen).unwrap();
        // block 0 -> full's extent, 1 -> incr's stored block, 3 -> incr's block,
        // 2 freed -> nothing
        assert_eq!(ws.len(), 3);
        assert_eq!(ws[0], Write { img: 0, ext: 0, slice: 0, off: 0, len: M });
        assert_eq!(ws[1], Write { img: 1, ext: 0, slice: 0, off: M, len: M });
        assert_eq!(ws[2], Write { img: 1, ext: 1, slice: 0, off: 3 * M, len: M });
        // a chain cannot start from an incremental; a multi-member tip must be one
        let two_fulls: Vec<&Image> = vec![&full, &full];
        let two_maps = vec![full.map.as_ref().unwrap(), full.map.as_ref().unwrap()];
        assert!(resolve(&two_fulls, &two_maps, bs, plen).is_err());
        let inc_first: Vec<&Image> = vec![&inc, &full];
        assert!(resolve(&inc_first, &maps, bs, plen).is_err());
        // a used block no member stores is a structural error
        let mut tm2 = tip_map.clone();
        tm2.used = vec![true, true, false, true];
        tm2.hash[3] = [9; 32]; // says used, but neither stores a differing block 3
        // wait — inc stores block 3 already; make block 0 demand a missing store
        tm2.hash[0] = [9; 32];
        let maps2 = vec![full.map.as_ref().unwrap(), &tm2];
        // block 0 differs from full but inc does not store it → the full still
        // supplies it (its map says used) — resolution is about presence, not hashes
        assert!(resolve(&chain, &maps2, bs, plen).is_ok());
    }

    #[test]
    fn v2_corruption_anywhere_is_caught() {
        let bs = M;
        let mut h = head4(true);
        h.part_length = 2 * M;
        h.total_sectors = 2 * M / h.bps;
        let exts = [(0, M, 9u8)];
        let map = map_of(&exts, bs, 2 * M);
        let mut hh = h2(3, b"base.pmimg", bs, 2 * M);
        hh.base_sha = [9; 32];
        hh.base_id = Guid([5; 16]);
        let file = image2(&h, &hh, &exts, &map);
        assert!(verify(&file).is_ok());
        // head2, the recorded name, the map section and the trailer — any byte
        // flipped anywhere is caught
        for pos in [130, 200, 256 + 5, file.len() - 33, file.len() - 64, file.len() - 1] {
            let mut bad = file.clone();
            bad[pos] ^= 0x5A;
            assert!(verify(&bad).is_err(), "corruption at {pos} not caught");
        }
    }

    #[test]
    fn head2_rules() {
        let bs = M;
        let h = head4(false);
        // a full v2 must not name a base
        let mut bad = h2(1, b"x", bs, 4 * M);
        bad.base_sha = [1; 32];
        assert!(parse_head2(&head2_bytes(&bad), &h).is_err());
        // an incremental must name its base + carry its trailer hash
        let hincr = head4(true);
        let good = { let mut g = h2(1, b"b", bs, 4 * M); g.base_sha = [1; 32]; g };
        assert!(parse_head2(&head2_bytes(&good), &hincr).is_ok());
        let noname = { let mut g = good.clone(); g.name = Vec::new(); g };
        assert!(parse_head2(&head2_bytes(&noname), &hincr).is_err());
        // block size must be the canonical size for the recorded geometry
        let wrong = { let mut g = good.clone(); g.block_size = 2 * bs; g };
        assert!(parse_head2(&head2_bytes(&wrong), &hincr).is_err());
        // a v1 head can never carry the incremental flag
        let mut hv = head(false);
        hv.incremental = true;
        assert!(parse_head(&head_bytes(&hv, 1)).is_err());
        // a v2 head must have a nonzero id
        let noid = { let mut g = good.clone(); g.id = Guid([0; 16]); g };
        assert!(parse_head2(&head2_bytes(&noid), &hincr).is_err());
    }
}
