//! Properties of the platform-independent wipe pieces: zero-fill coverage and
//! boundaries, verify read-back, the simulated crash path, and the whole-disk
//! refusals.

use partmove::alloc::Status;
use partmove::clone::{ReadAt, WriteAt};
use partmove::engine;
use partmove::wipe;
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

impl WriteAt for Mem {
    fn write_at(&self, off: u64, buf: &[u8]) -> Result<(), String> {
        let mut d = self.0.borrow_mut();
        let end = off as usize + buf.len();
        if end > d.len() {
            return Err("write past end".into());
        }
        d[off as usize..end].copy_from_slice(buf);
        Ok(())
    }
}

/// A Mem that records every write's byte range — a wipe must never write
/// outside [start, start+len): that is the whole "a partition wipe cannot
/// touch the partition table" argument, so it is a property, not a review note.
struct Track {
    mem: Mem,
    writes: RefCell<Vec<(u64, u64)>>,
}

impl ReadAt for Track {
    fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<(), String> {
        self.mem.read_at(off, buf)
    }
}

impl WriteAt for Track {
    fn write_at(&self, off: u64, buf: &[u8]) -> Result<(), String> {
        self.writes.borrow_mut().push((off, buf.len() as u64));
        self.mem.write_at(off, buf)
    }
}

/// (random disk bytes, wipe start, wipe len, chunk size): the range inside the disk.
fn wipe_case() -> impl Strategy<Value = (Vec<u8>, u64, u64, usize)> {
    (1usize..(256 << 10))
        .prop_flat_map(|disk| (prop::collection::vec(any::<u8>(), disk..=disk), 0..disk as u64))
        .prop_flat_map(|(data, start)| {
            let disk = data.len() as u64;
            (Just(data), Just(start), 0..disk - start)
        })
        .prop_flat_map(|(data, start, len)| {
            (Just(data), Just(start), Just(len), prop_oneof![Just(64usize), Just(512), Just(4096), Just(65536)])
        })
}

proptest! {
    #![proptest_config(cfg())]

    #[test]
    fn run_zeroes_exactly_the_range((data, start, len, chunk) in wipe_case()) {
        let d = Track { mem: Mem(RefCell::new(data.clone())), writes: RefCell::new(Vec::new()) };
        let zeros = vec![0u8; chunk];
        let mut p = Vec::new();
        wipe::run(&d, start, len, &zeros, None, &mut |done, total| p.push((done, total))).unwrap();
        let disk = d.mem.0.borrow();
        prop_assert!(disk[start as usize..start as usize + len as usize].iter().all(|b| *b == 0));
        prop_assert_eq!(&disk[..start as usize], &data[..start as usize]);
        prop_assert_eq!(&disk[start as usize + len as usize..], &data[start as usize + len as usize..]);
        prop_assert!(p.iter().all(|&(done, total)| total == len && done <= len));
        prop_assert_eq!(p.last().map(|&(done, _)| done), (len > 0).then_some(len));
        prop_assert_eq!(p.len() as u64, len.div_ceil(chunk as u64));
        for &(off, n) in d.writes.borrow().iter() {
            prop_assert!(off >= start && off + n <= start + len);
        }
    }

    #[test]
    fn crash_after_stops_mid_range((data, start, len, chunk) in wipe_case(), k in 1u64..64) {
        let d = Track { mem: Mem(RefCell::new(data)), writes: RefCell::new(Vec::new()) };
        let zeros = vec![0u8; chunk];
        let r = wipe::run(&d, start, len, &zeros, Some(k), &mut |_, _| {});
        let chunks = len.div_ceil(chunk as u64);
        let done_bytes = (k.min(chunks) * chunk as u64).min(len);
        if k <= chunks {
            prop_assert_eq!(r.unwrap_err(), engine::SIMULATED_CRASH);
        } else {
            prop_assert!(r.is_ok());
        }
        let disk = d.mem.0.borrow();
        prop_assert!(disk[start as usize..start as usize + done_bytes as usize].iter().all(|b| *b == 0));
    }

    #[test]
    fn verify_accepts_zero_and_rejects_any_nonzero((data, start, len, chunk) in wipe_case(), bad in any::<prop::sample::Index>()) {
        let d = Mem(RefCell::new(data));
        let zeros = vec![0u8; chunk];
        wipe::run(&d, start, len, &zeros, None, &mut |_, _| {}).unwrap();
        let mut buf = vec![0xAA; chunk];
        prop_assert!(wipe::verify(&d, start, len, &mut buf, &mut |_, _| {}).is_ok(), "clean verify failed");
        if len > 0 {
            let at = start + bad.index(len as usize) as u64;
            d.0.borrow_mut()[at as usize] = 0x5A;
            let e = wipe::verify(&d, start, len, &mut buf, &mut |_, _| {}).unwrap_err();
            prop_assert!(e.contains(&at.to_string()), "{} should name {}", e, at);
        }
    }

    #[test]
    fn disk_checks_rules(
        system in any::<bool>(),
        mounted in 0usize..4,
        pagefiles in prop::collection::vec(prop::sample::select(vec!["C:".to_string(), "D:".to_string(), "E:".to_string()]), 0..3),
        bitlocked in 0usize..3,
        force in any::<bool>(),
    ) {
        let checks = wipe::disk_checks(system, mounted, &pagefiles, bitlocked, force);
        let has = |id: &str| checks.iter().find(|c| c.id == id).map(|c| c.status);
        // the running Windows' disk is a Fail no flag downgrades
        prop_assert_eq!(has("windows"), system.then_some(Status::Fail));
        prop_assert_eq!(has("volume"), (mounted > 0).then_some(Status::Ok));
        match pagefiles.is_empty() {
            true => prop_assert!(has("pagefile").is_none()),
            false => prop_assert_eq!(has("pagefile"), Some(if force { Status::Warn } else { Status::Fail })),
        }
        match bitlocked > 0 {
            true => prop_assert_eq!(has("bitlocker"), Some(if force { Status::Warn } else { Status::Fail })),
            false => prop_assert!(has("bitlocker").is_none()),
        }
    }
}
