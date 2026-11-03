//! `partmove backup` / `restore` / `image-info` (issue #85, stage 1): the image
//! format and the refusal rules, all Win32-free so every byte and every branch
//! is covered by unit tests.
//!
//! A `.pmimg` file is one NTFS partition's used clusters:
//!
//! ```text
//! header   128 bytes: magic, version, flags, the GPT facts of the source
//!          partition (disk/partition/type GUID, attributes, length), the NTFS
//!          geometry and the extent count
//! table    num_extents * 24 bytes: (offset, len, stored) per extent, in order
//! body     per extent in order: uncompressed = `len` raw bytes; compressed = a
//!          chain of [method:u8][stored_len:u32][payload] blocks (method 0 raw,
//!          1 deflate) that inflates to `len`
//! trailer  SHA-256 of every byte before it (32 bytes)
//! ```
//!
//! The writer sends the file to `<name>.tmp`; a full re-read (structure walk +
//! the trailer hash) is what turns it into the final name. Restore verifies the
//! trailer before it writes a byte, copies each extent into place and reads it
//! back, and only then publishes the GPT entry — the same commit order as
//! `partmove copy`, so a crash leaves unallocated garbage, never a mounted
//! half-restore.

use crate::alloc::{Check, Status};
use crate::engine::Layout;
use crate::guid::{self, Guid};
use crate::lang::t;
use crate::partops;
use crate::preos::Sha256;
use crate::tr;

/// Image magic: "PMIMG" plus the NULs a parser must not mistake for text.
pub const MAGIC: &[u8; 8] = b"PMIMG\0\0\0";
/// The only version this build reads.
pub const VERSION: u32 = 1;
/// Head flags bit 0: the body stores deflate blocks, not raw bytes.
pub const FLAG_DEFLATE: u32 = 1;
/// The fixed head size.
pub const HEAD: usize = 128;
/// One extent table entry.
pub const SLOT: usize = 24;
/// Raw bytes per compression block inside a compressed extent.
pub const BLOCK: usize = 1 << 20;
/// The SHA-256 trailer length.
pub const TRAILER: usize = 32;

/// The fixed head of an image file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Head {
    /// FLAG_DEFLATE was set: the body is block chains, not raw extents
    pub compressed: bool,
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
    b.extend_from_slice(&VERSION.to_le_bytes());
    b.extend_from_slice(&(if h.compressed { FLAG_DEFLATE } else { 0 }).to_le_bytes());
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
    if version != VERSION {
        return Err(format!("image version {version} is not supported (this build reads {VERSION})"));
    }
    let flags = u32::from_le_bytes(b[12..16].try_into().unwrap());
    if flags & !FLAG_DEFLATE != 0 {
        return Err(format!("image flags {flags:#x} are not supported"));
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
            compressed: flags & FLAG_DEFLATE != 0,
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

/// Where the stored bytes of extent `i` start in the file (the table sits right
/// after the head, the extents follow it in order).
pub fn extent_pos(exts: &[ExtentEnt], i: usize) -> u64 {
    HEAD as u64 + exts.len() as u64 * SLOT as u64 + exts[..i].iter().map(|e| e.stored).sum::<u64>()
}

/// The file length a valid image must have (header + table + body + trailer).
pub fn file_len(exts: &[ExtentEnt]) -> u64 {
    HEAD as u64 + exts.len() as u64 * SLOT as u64 + exts.iter().map(|e| e.stored).sum::<u64>() + TRAILER as u64
}

/// A positioned read into the image file: `read_at(off, buf)` fills `buf`.
pub type ReadFn<'a> = &'a mut dyn FnMut(u64, &mut [u8]) -> Result<(), String>;

/// Walk the whole file: parse the head and table, check the body's structure
/// (a compressed extent's block chain must exactly fill its stored bytes) and
/// compare the SHA-256 trailer. `read(off, buf)` reads the image file.
pub fn verify_file(
    read: ReadFn<'_>,
    len: u64,
) -> Result<(Head, Vec<ExtentEnt>), String> {
    if len < (HEAD + TRAILER) as u64 {
        return Err("file too small for an image".into());
    }
    let mut hash = Sha256::default();
    let mut hb = vec![0u8; HEAD];
    read(0, &mut hb)?;
    hash.update(&hb);
    let (head, n) = parse_head(&hb)?;
    let table_len = n.saturating_mul(SLOT as u64);
    let mut tb = vec![0u8; table_len as usize];
    read(HEAD as u64, &mut tb)?;
    hash.update(&tb);
    let exts = parse_table(&tb, n)?;
    validate_table(&head, &exts)?;
    // the body must end where the trailer starts
    if file_len(&exts) != len {
        return Err(format!("image is {} bytes, its table accounts for {}", len, file_len(&exts)));
    }
    let body_len = len - HEAD as u64 - table_len - TRAILER as u64;
    // hash the body in 4 MiB passes, block-structure check alongside
    let mut pos = HEAD as u64 + table_len;
    let mut left = body_len;
    let mut buf = vec![0u8; (4 << 20).min(body_len.max(1) as usize)];
    while left > 0 {
        let take = left.min(buf.len() as u64) as usize;
        read(pos, &mut buf[..take])?;
        hash.update(&buf[..take]);
        pos += take as u64;
        left -= take as u64;
    }
    if head.compressed {
        // re-walk each extent's block chain: it must fill `stored` exactly and
        // only carry method 0/1 blocks (their raw sum is checked at decode time)
        let mut at = HEAD as u64 + table_len;
        for e in &exts {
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
    Ok((head, exts))
}

/// `want` bytes of slack on top of the data the image stores: the head, table,
/// trailer and per-block block headers. `est` is the backup's space check.
pub fn estimate(used: u64, num_extents: u64, compressed: bool) -> u64 {
    let blocks = if compressed { used.div_ceil(BLOCK as u64) } else { 0 };
    HEAD as u64 + num_extents * SLOT as u64 + TRAILER as u64 + used + blocks * 5 + 64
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
            compressed,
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

    fn verify(img: &[u8]) -> Result<(Head, Vec<ExtentEnt>), String> {
        let mut read = |off: u64, buf: &mut [u8]| -> Result<(), String> {
            buf.copy_from_slice(&img[off as usize..off as usize + buf.len()]);
            Ok(())
        };
        verify_file(&mut read, img.len() as u64)
    }

    #[test]
    fn roundtrip_uncompressed_and_compressed() {
        for compressed in [false, true] {
            let h = head(compressed);
            let img = image(&h, &[(0, 4096, 7), (M, 2 * M, 3), (4 * M, 8 * M + 4096, 0xAB)]);
            let (h2, exts) = verify(&img).expect("verify");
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
        let e = estimate(10 * M, 4, false);
        assert!(e > 10 * M);
        let c = estimate(10 * M, 4, true);
        assert!(c > 10 * M); // compressed worst case is still at least the raw bytes + overhead
        assert_eq!(estimate(0, 0, false), (HEAD + TRAILER + 64) as u64);
    }
}
