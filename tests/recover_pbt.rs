//! Properties of the platform-independent recover pieces: scan-position
//! coverage, boot-sector detection and validation on synthetic disks (planted,
//! corrupted, truncated), candidate dedup, and the restore-time checks.

use partmove::alloc::Status;
use partmove::clone::ReadAt;
use partmove::engine::{Layout, Part};
use partmove::guid::{self, Guid};
use partmove::partops;
use partmove::recover::{self, Candidate, Confidence, Fs};
use proptest::prelude::*;
use std::cell::RefCell;

fn cfg() -> ProptestConfig {
    ProptestConfig { cases: 400, failure_persistence: None, ..ProptestConfig::default() }
}

struct Mem(RefCell<Vec<u8>>);

impl ReadAt for Mem {
    fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<(), String> {
        let d = self.0.borrow();
        let end = off as usize + buf.len();
        if end > d.len() {
            return Err("read past end".into());
        }
        buf.copy_from_slice(&d[off as usize..end]);
        Ok(())
    }
}

fn plant(d: &Mem, off: u64, b: &[u8]) {
    d.0.borrow_mut()[off as usize..off as usize + b.len()].copy_from_slice(b);
}

const BPS: u64 = 512;

// ---------------- synthetic volumes ----------------

/// A synthetic NTFS volume: 512-byte sectors, 1-sector clusters, `ts` data
/// sectors (the partition to restore is ts+1, including the last-sector
/// backup). $MFT at cluster 2, $MFTMirr in the middle, 1 KiB records.
#[derive(Clone, Debug)]
struct Nv {
    start: u64,
    ts: u64,
    label: bool,
}

fn ntfs_vol() -> impl Strategy<Value = Nv> {
    ((0u64..48).prop_map(|m| m * recover::MIB), 12u64..600, prop::bool::ANY)
        .prop_map(|(start, ts, label)| Nv { start, ts, label })
}

/// $MFTMirr's cluster: somewhere past the records zone (records 0..3 of $MFT
/// occupy 4 KiB from cluster 2), still inside the volume (ts >= 12).
fn mirr_lcn(v: &Nv) -> u64 {
    (v.ts / 2).max(11)
}

fn ntfs_boot(v: &Nv) -> Vec<u8> {
    let mut b = vec![0u8; 512];
    b[0..3].copy_from_slice(&[0xEB, 0x52, 0x90]);
    b[3..11].copy_from_slice(b"NTFS    ");
    b[0x0B..0x0D].copy_from_slice(&(BPS as u16).to_le_bytes());
    b[0x0D] = 1;
    b[0x28..0x30].copy_from_slice(&v.ts.to_le_bytes());
    b[0x30..0x38].copy_from_slice(&2u64.to_le_bytes()); // $MFT at cluster 2
    b[0x38..0x40].copy_from_slice(&mirr_lcn(v).to_le_bytes()); // $MFTMirr
    b[0x40] = 0xF6; // 1 KiB records (1 << 10)
    b[510..512].copy_from_slice(&[0x55, 0xAA]);
    b
}

/// A 1024-byte $Volume record (MFT record 3) carrying `label` in a resident
/// $VOLUME_NAME attribute, with a consistent update-sequence fixup.
fn volume_record(label: &str) -> Vec<u8> {
    let mut r = vec![0u8; 1024];
    r[0..4].copy_from_slice(b"FILE");
    r[4..6].copy_from_slice(&0x30u16.to_le_bytes());
    r[6..8].copy_from_slice(&3u16.to_le_bytes()); // 2 sectors + the sequence number
    r[0x30..0x32].copy_from_slice(&0xAAAAu16.to_le_bytes());
    r[0x32..0x34].copy_from_slice(&0x1111u16.to_le_bytes());
    r[0x34..0x36].copy_from_slice(&0x2222u16.to_le_bytes());
    r[510..512].copy_from_slice(&0xAAAAu16.to_le_bytes());
    r[1022..1024].copy_from_slice(&0xAAAAu16.to_le_bytes());
    r[0x14..0x16].copy_from_slice(&0x38u16.to_le_bytes()); // first attribute at 0x38
    let name: Vec<u16> = label.encode_utf16().collect();
    let vlen = name.len() * 2;
    let alen = 0x18 + vlen;
    r[0x38..0x3C].copy_from_slice(&0x60u32.to_le_bytes()); // $VOLUME_NAME
    r[0x3C..0x40].copy_from_slice(&(alen as u32).to_le_bytes());
    r[0x48..0x4C].copy_from_slice(&(vlen as u32).to_le_bytes());
    r[0x4C..0x4E].copy_from_slice(&0x18u16.to_le_bytes()); // resident value right after the header
    for (i, c) in name.iter().enumerate() {
        r[0x50 + 2 * i..0x52 + 2 * i].copy_from_slice(&c.to_le_bytes());
    }
    r[0x38 + alen..0x38 + alen + 4].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    r
}

/// Write the volume: `primary`/`backup` boot sectors, "FILE" records at
/// $MFT/$MFTMirr, and the label record when the volume carries one.
fn ntfs_write(d: &Mem, v: &Nv, primary: bool, backup: bool, records: bool) {
    let b = ntfs_boot(v);
    if primary {
        plant(d, v.start, &b);
    }
    if backup {
        plant(d, v.start + v.ts * BPS, &b);
    }
    if records {
        let mut r = vec![0u8; 512];
        r[0..4].copy_from_slice(b"FILE");
        plant(d, v.start + 2 * BPS, &r);
        plant(d, v.start + mirr_lcn(v) * BPS, &r);
        if v.label {
            plant(d, v.start + 2 * BPS + 3 * 1024, &volume_record("DATA"));
        }
    }
}

fn fat32_boot(ts: u32, label: bool) -> Vec<u8> {
    let mut b = vec![0u8; 512];
    b[0..3].copy_from_slice(&[0xEB, 0x58, 0x90]);
    b[0x0B..0x0D].copy_from_slice(&512u16.to_le_bytes());
    b[0x0D] = 1;
    b[0x0E..0x10].copy_from_slice(&32u16.to_le_bytes()); // reserved sectors
    b[0x10] = 2; // fats
    b[0x15] = 0xF8; // media
    b[0x20..0x24].copy_from_slice(&ts.to_le_bytes());
    b[0x24..0x28].copy_from_slice(&64u32.to_le_bytes()); // fatsz32
    b[0x47..0x52].copy_from_slice(if label { b"DATA       " } else { b"NO NAME    " });
    b[0x52..0x5A].copy_from_slice(b"FAT32   ");
    b[510..512].copy_from_slice(&[0x55, 0xAA]);
    b
}

/// A 12-sector exFAT boot region (primary or backup — they are copies), with a
/// valid boot checksum in its last sector. heap_off = 56, one cluster = 4 KiB.
fn exfat_region(volume_len: u64) -> Vec<u8> {
    let bps = 512usize;
    let mut r = vec![0u8; 12 * bps];
    let b = &mut r[..bps];
    b[0..3].copy_from_slice(&[0xEB, 0x76, 0x90]);
    b[3..11].copy_from_slice(b"EXFAT   ");
    b[0x48..0x50].copy_from_slice(&volume_len.to_le_bytes());
    b[0x50..0x54].copy_from_slice(&24u32.to_le_bytes()); // fat right after the boot regions
    b[0x54..0x58].copy_from_slice(&32u32.to_le_bytes()); // fat length
    b[0x58..0x5C].copy_from_slice(&56u32.to_le_bytes()); // heap offset
    b[0x5C..0x60].copy_from_slice(&128u32.to_le_bytes()); // cluster count
    b[0x60..0x64].copy_from_slice(&4u32.to_le_bytes()); // root dir at cluster 4
    b[0x6C] = 9; // 512 bytes/sector
    b[0x6D] = 3; // 8 sectors/cluster
    b[0x6E] = 1; // one FAT
    b[510..512].copy_from_slice(&[0x55, 0xAA]);
    // boot checksum over sectors 0..10, skipping VolumeFlags (106/107) and
    // PercentInUse (112), stored as a u32 stream in sector 11
    let mut sum = 0u32;
    for (i, &x) in r[..11 * bps].iter().enumerate() {
        if matches!(i, 106 | 107 | 112) {
            continue;
        }
        sum = sum.rotate_right(1).wrapping_add(x as u32);
    }
    for i in (11 * bps..12 * bps).step_by(4) {
        r[i..i + 4].copy_from_slice(&sum.to_le_bytes());
    }
    r
}

/// The exFAT root directory's first cluster: a volume-label entry then the
/// end-of-directory marker.
fn exfat_root(label: &str) -> Vec<u8> {
    let mut d = vec![0u8; 4096];
    let name: Vec<u16> = label.encode_utf16().collect();
    d[0] = 0x83;
    d[1] = name.len() as u8;
    for (i, c) in name.iter().enumerate() {
        d[2 + 2 * i..4 + 2 * i].copy_from_slice(&c.to_le_bytes());
    }
    d
}

fn exfat_write(d: &Mem, start: u64, volume_len: u64, backup: bool, label: bool) {
    plant(d, start, &exfat_region(volume_len));
    if backup {
        plant(d, start + 12 * BPS, &exfat_region(volume_len));
    }
    if label {
        // root dir: heap_off 56, root cluster 4 -> byte (56 + 2*8) * 512 from start
        plant(d, start + (56 + (4 - 2) * 8) * BPS, &exfat_root("XDATA"));
    }
}

// ---------------- scan positions ----------------

proptest! {
    #![proptest_config(cfg())]

    #[test]
    fn fast_scan_only_aligned_offsets(su in 0u64..(1 << 13), lu in 0u64..(1 << 13), ss in prop_oneof![Just(512u64), Just(4096u64)]) {
        let (s, len) = (su * ss, lu * ss);
        let pos = recover::scan_positions(s, len, ss, false);
        let end = s + len;
        for &o in &pos {
            prop_assert_eq!(o % recover::MIB, 0);
            prop_assert!(o >= s && o < end);
        }
        let first = s.div_ceil(recover::MIB) * recover::MIB;
        prop_assert_eq!(pos.len(), (first..end).step_by(recover::MIB as usize).count());
    }

    #[test]
    fn deep_scan_every_sector(su in 0u64..(1 << 13), lu in 0u64..(1 << 9), ss in prop_oneof![Just(512u64), Just(4096u64)]) {
        let (s, len) = (su * ss, lu * ss);
        let pos = recover::scan_positions(s, len, ss, true);
        prop_assert_eq!(pos.len() as u64, len / ss);
        for (i, &o) in pos.iter().enumerate() {
            prop_assert_eq!(o, s + i as u64 * ss);
        }
    }
}

// ---------------- detection & validation ----------------

proptest! {
    #![proptest_config(cfg())]

    #[test]
    fn ntfs_intact_is_high_confidence(v in ntfs_vol()) {
        let end = v.start + (v.ts + 1) * BPS;
        let d = Mem(RefCell::new(vec![0u8; end as usize]));
        ntfs_write(&d, &v, true, true, true);
        let c = recover::inspect(&d, BPS, v.start, end).unwrap();
        prop_assert_eq!((c.start, c.length, c.fs), (v.start, (v.ts + 1) * BPS, Fs::Ntfs));
        prop_assert_eq!(c.confidence, Confidence::High);
        prop_assert!(!c.via_backup);
        prop_assert_eq!(c.label.as_deref(), v.label.then_some("DATA"));
    }

    #[test]
    fn ntfs_missing_backup_is_low(v in ntfs_vol()) {
        let end = v.start + (v.ts + 1) * BPS;
        let d = Mem(RefCell::new(vec![0u8; end as usize]));
        ntfs_write(&d, &v, true, false, true);
        let c = recover::inspect(&d, BPS, v.start, end).unwrap();
        prop_assert_eq!(c.start, v.start);
        prop_assert_eq!(c.confidence, Confidence::Low);
        prop_assert!(!c.via_backup);
    }

    #[test]
    fn ntfs_found_through_its_backup(v in ntfs_vol()) {
        // the primary is gone but $MFT still lands where the volume's start says:
        // a hit on the last-sector backup reconstructs the real start
        let end = v.start + (v.ts + 1) * BPS;
        let d = Mem(RefCell::new(vec![0u8; end as usize]));
        ntfs_write(&d, &v, false, true, true);
        let c = recover::inspect(&d, BPS, v.start + v.ts * BPS, end).unwrap();
        prop_assert_eq!(c.start, v.start);
        prop_assert!(c.via_backup);
        prop_assert_eq!(c.confidence, Confidence::Low);
    }

    #[test]
    fn ntfs_geom_corruption_never_high(
        v in ntfs_vol(),
        at in prop::sample::select(vec![0x0Busize, 0x0C, 0x0D, 0x28, 0x29, 0x2A, 0x2B, 0x2C, 0x2D, 0x2E, 0x2F]),
        val in 1u8..=255,
    ) {
        // corrupt one byte the geometry parser reads (bytes/sector, sectors/
        // cluster, total sectors) — the intact backup then disagrees, so a
        // corrupted volume can never fully verify
        let end = v.start + (v.ts + 1) * BPS;
        let d = Mem(RefCell::new(vec![0u8; end as usize]));
        ntfs_write(&d, &v, true, true, true);
        let mut b = ntfs_boot(&v);
        b[at] ^= val;
        plant(&d, v.start, &b);
        if let Some(c) = recover::inspect(&d, BPS, v.start, end) {
            prop_assert_eq!(c.confidence, Confidence::Low);
        }
    }

    #[test]
    fn ntfs_bpb_corruption_no_panic(v in ntfs_vol(), at in 0x0Busize..0x48, val in 1u8..=255) {
        // the rest of the BPB (hidden sectors, record sizes, serial): anything
        // goes, but no panic and no out-of-range read
        let end = v.start + (v.ts + 1) * BPS;
        let d = Mem(RefCell::new(vec![0u8; end as usize]));
        ntfs_write(&d, &v, true, true, true);
        let mut b = ntfs_boot(&v);
        b[at] ^= val;
        plant(&d, v.start, &b);
        let _ = recover::inspect(&d, BPS, v.start, end);
    }

    #[test]
    fn random_sector_is_not_ntfs(data in prop::collection::vec(any::<u8>(), 512..=512)) {
        // detection may fire on a "FAT32   "/exFAT signature but NTFS needs the OEM
        // name too — and nothing may panic on arbitrary BPB bytes
        prop_assume!(&data[3..11] != b"NTFS    ");
        let d = Mem(RefCell::new(data));
        let _ = recover::inspect(&d, BPS, 0, 512);
        prop_assert_ne!(recover::looks_like(d.0.borrow().as_slice()), Some(Fs::Ntfs));
    }

    #[test]
    fn fat32_intact_and_degraded(ts in 8u32..2048, corrupt in prop::bool::ANY, label in prop::bool::ANY) {
        let (start, end) = (recover::MIB, recover::MIB + ts as u64 * BPS + BPS);
        let d = Mem(RefCell::new(vec![0u8; end as usize]));
        let boot = fat32_boot(ts, label);
        plant(&d, start, &boot);
        if !corrupt {
            plant(&d, start + 6 * BPS, &boot);
        }
        let c = recover::inspect(&d, BPS, start, end).unwrap();
        prop_assert_eq!((c.start, c.length, c.fs), (start, ts as u64 * BPS, Fs::Fat32));
        prop_assert_eq!(c.confidence, if corrupt { Confidence::Low } else { Confidence::High });
        prop_assert_eq!(c.label.as_deref(), label.then_some("DATA"));
    }

    #[test]
    fn fat32_bpb_corruption_rejected_or_low(ts in 8u32..2048, at in 0x0Busize..0x52, val in 1u8..=255) {
        let (start, end) = (recover::MIB, recover::MIB + ts as u64 * BPS + BPS);
        let d = Mem(RefCell::new(vec![0u8; end as usize]));
        let mut boot = fat32_boot(ts, true);
        boot[at] ^= val;
        plant(&d, start, &boot);
        if let Some(c) = recover::inspect(&d, BPS, start, end) {
            prop_assert_eq!(c.confidence, Confidence::Low);
        }
    }

    #[test]
    fn exfat_intact_and_degraded(volume_len in 128u64..4096, corrupt_cksum in prop::bool::ANY, corrupt_backup in prop::bool::ANY, label in prop::bool::ANY) {
        // the volume must hold the boot regions (24 sectors), fats and the root cluster
        prop_assume!(volume_len > 56 + 4 * 8);
        let (start, end) = (recover::MIB, recover::MIB + volume_len * BPS);
        let d = Mem(RefCell::new(vec![0u8; end as usize]));
        exfat_write(&d, start, volume_len, !corrupt_backup, label);
        if corrupt_cksum {
            // a zeroed checksum sector cannot match any content but an all-zero region
            let mut bad = exfat_region(volume_len);
            bad[11 * BPS as usize..12 * BPS as usize].fill(0xEE);
            plant(&d, start, &bad);
        }
        let c = recover::inspect(&d, BPS, start, end).unwrap();
        prop_assert_eq!((c.start, c.length, c.fs), (start, volume_len * BPS, Fs::Exfat));
        prop_assert_eq!(c.confidence, if corrupt_cksum || corrupt_backup { Confidence::Low } else { Confidence::High });
        if !corrupt_cksum && !corrupt_backup {
            prop_assert_eq!(c.label.as_deref(), label.then_some("XDATA"));
        }
    }

    #[test]
    fn inspect_needs_its_sector(v in ntfs_vol(), cut in 1usize..512) {
        // a hit whose sector does not fit the disk is no candidate at all
        let end = v.start + (v.ts + 1) * BPS;
        let d = Mem(RefCell::new(vec![0u8; end as usize]));
        ntfs_write(&d, &v, true, true, true);
        prop_assert!(recover::inspect(&d, BPS, v.start, v.start + cut as u64).is_none());
    }
}

// ---------------- dedup & restore checks ----------------

fn cand(start: u64, length: u64, conf: Confidence) -> Candidate {
    Candidate { start, length, fs: Fs::Ntfs, label: None, via_backup: false, notes: vec![], confidence: conf }
}

fn layout(us_mib: u64, ue_mib: u64, parts: &[(u64, u64, u32)]) -> Layout {
    let m = recover::MIB;
    Layout {
        disk_guid: Guid([9; 16]),
        usable_start: us_mib * m,
        usable_end: ue_mib * m,
        parts: parts
            .iter()
            .enumerate()
            .map(|(i, &(s, l, n))| Part { number: if n == 0 { i as u32 + 1 } else { n }, start: s * m, length: l * m, ptype: guid::BASIC_DATA, id: Guid([i as u8 + 1; 16]) })
            .collect(),
    }
}

proptest! {
    #![proptest_config(cfg())]

    #[test]
    fn dedup_drops_duplicates_and_nested(cs in prop::collection::vec(cand_strat(), 1..16)) {
        let got = recover::dedup(cs.clone());
        // sorted by start (equal starts survive — only exact duplicates drop)
        for w in got.windows(2) {
            prop_assert!(w[0].start <= w[1].start);
        }
        // no two survivors share a (start, length)
        for (i, a) in got.iter().enumerate() {
            prop_assert!(!got[i + 1..].iter().any(|b| b.start == a.start && b.length == a.length));
        }
        // a High survivor swallows candidates starting strictly inside its range
        for a in &got {
            if a.confidence == Confidence::High {
                prop_assert!(!got.iter().any(|b| b.start > a.start && b.start < a.start + a.length));
            }
        }
    }

    #[test]
    fn restore_checks_only_fails_what_is_broken(
        us_mib in 1u64..16,
        span_mib in 32u64..128,
        parts in prop::collection::vec((0u64..40, 1u64..12), 0..8),
        c_start_mib in 0u64..48,
        c_len_mib in 1u64..16,
        unalign in prop::bool::ANY,
        full in prop::bool::ANY,
    ) {
        let m = recover::MIB;
        let mut ps = Vec::new();
        let mut x = us_mib;
        for (gap, len) in &parts {
            x += gap;
            ps.push((x, *len, 0));
            x += len;
        }
        let mut l = layout(us_mib, us_mib + span_mib, &ps);
        if full {
            l.parts = (1..=partops::MAX_SLOTS)
                .map(|n| Part { number: n, start: (us_mib - 1) * m / 2, length: m, ptype: guid::BASIC_DATA, id: Guid([n as u8; 16]) })
                .collect();
            // keep them inside the usable area and non-overlapping is impossible;
            // what matters is only that every slot is taken
        }
        let c = cand(c_start_mib * m + if unalign { 1 } else { 0 }, c_len_mib * m, Confidence::High);
        let checks = recover::restore_checks(&l, 512, &c);
        let has = |id: &str| checks.iter().find(|x| x.id == id).map(|x| x.status);
        let end = c.start + c.length;
        let aligned = !unalign;
        let inside = aligned && c.start >= l.usable_start && end <= l.usable_end;
        prop_assert_eq!(has("fit"), (!inside).then_some(Status::Fail));
        let overlaps = inside && l.parts.iter().any(|p| c.start < p.start + p.length && p.start < end);
        prop_assert_eq!(has("overlap"), overlaps.then_some(Status::Fail));
        prop_assert_eq!(has("slot"), (partops::first_free_slot(&l.parts).is_none()).then_some(Status::Fail));
    }
}

/// (start, length, confidence) tuples for dedup: aligned and not.
fn cand_strat() -> impl Strategy<Value = Candidate> {
    (0u64..128, 1u64..64, prop::bool::ANY).prop_map(|(s, l, high)| cand(s * recover::MIB, l * recover::MIB, if high { Confidence::High } else { Confidence::Low }))
}
