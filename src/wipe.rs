//! `partmove wipe`: zero-fill a partition's byte range or a whole disk, then
//! optionally read it all back (`--verify`) and issue a DSM TRIM (`--trim`).
//! The write/verify loops and the whole-disk refusals live here, Win32-free;
//! the single-partition refusal matrix is `partops::protect_checks(Op::Wipe)`,
//! shared with delete/format. The CLI adds the host facts (system disk,
//! volumes, pagefiles, BitLocker), the lock+dismount and the TRIM ioctls.

use crate::alloc::{Check, Status};
use crate::clone::{ReadAt, WriteAt};
use crate::engine;

/// Zero-fill [start, start+len) through `d`, in `zeros`-sized chunks (the buffer
/// is the pattern; its length is the chunk size — the caller keeps it
/// sector-aligned for unbuffered I/O). Idempotent, so no journal: a range that
/// crashed mid-wipe is simply wiped again. The loop writes front to back, so a
/// whole-disk wipe destroys the partition table first — a crash must never
/// leave a valid table above half-wiped partitions (Windows would mount them).
/// For a partition wipe it never writes outside the range, so the GPT entry —
/// and the whole table — is untouched by definition.
pub fn run<D: WriteAt>(
    d: &D,
    start: u64,
    len: u64,
    zeros: &[u8],
    crash_after: Option<u64>,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<(), String> {
    if len > 0 && zeros.is_empty() {
        return Err("empty wipe buffer".into());
    }
    let mut done = 0u64;
    let mut chunks = 0u64;
    while done < len {
        let n = (zeros.len() as u64).min(len - done) as usize;
        d.write_at(start + done, &zeros[..n])?;
        done += n as u64;
        chunks += 1;
        progress(done, len);
        if crash_after == Some(chunks) {
            return Err(engine::SIMULATED_CRASH.into());
        }
    }
    Ok(())
}

/// `--verify`: read every byte of [start, start+len) back and require zero.
/// Full coverage, not a sample — a write that silently did not land must fail.
pub fn verify<D: ReadAt>(d: &D, start: u64, len: u64, buf: &mut [u8], progress: &mut dyn FnMut(u64, u64)) -> Result<(), String> {
    if len > 0 && buf.is_empty() {
        return Err("empty verify buffer".into());
    }
    let mut done = 0u64;
    while done < len {
        let n = (buf.len() as u64).min(len - done) as usize;
        let b = &mut buf[..n];
        d.read_at(start + done, b)?;
        if let Some(i) = b.iter().position(|x| *x != 0) {
            return Err(format!(
                "verify failed: byte at {} reads {:#04x}, expected zero",
                start + done + i as u64,
                b[i]
            ));
        }
        done += n as u64;
        progress(done, len);
    }
    Ok(())
}

/// The checks a whole-disk wipe runs. `system` — the disk runs Windows: a Fail
/// no flag can downgrade (the wipe would erase the OS under itself). `mounted`
/// — volumes the apply pass locks and dismounts first, like `delete`.
/// `pagefiles` — drive letters holding a pagefile (a live one cannot be
/// locked); `bitlocked` — partitions with the -FVE-FS- signature. Those two
/// degrade from Fail to Warn under --force-system, like partition protections.
pub fn disk_checks(system: bool, mounted: usize, pagefiles: &[String], bitlocked: usize, force: bool) -> Vec<Check> {
    let mut v = Vec::new();
    if system {
        v.push(Check::new(
            "windows",
            Status::Fail,
            crate::lang::t("実行中の Windows", "Running Windows"),
            crate::lang::t("実行中の Windows があるディスクは、どのフラグを付けても消去できません", "the disk of the running Windows cannot be wiped, whatever the flags"),
        ));
    }
    if mounted > 0 {
        v.push(Check::new(
            "volume",
            Status::Ok,
            crate::lang::t("ボリューム", "Volumes"),
            crate::tr!("{mounted} 個のマウント中ボリュームをロックして dismount します", "locks and dismounts {mounted} mounted volume(s)"),
        ));
    }
    let flag = |id: &'static str, name: &str, detail: String| {
        if force {
            Check::new(id, Status::Warn, name, crate::tr!("{detail} --force-system で強制します", "{detail}; forced by --force-system"))
        } else {
            Check::new(id, Status::Fail, name, detail)
                .fix(crate::lang::t("本当に消去するなら --force-system を付けてください", "to wipe it anyway, add --force-system"))
        }
    };
    if !pagefiles.is_empty() {
        v.push(flag(
            "pagefile",
            crate::lang::t("ページファイル", "Pagefile"),
            crate::tr!(
                "{} にページファイルがあります (使用中のものはボリュームをロックできません)",
                "{} hold(s) a pagefile (a volume with a pagefile in use cannot be locked)",
                pagefiles.join(", ")
            ),
        ));
    }
    if bitlocked > 0 {
        v.push(flag("bitlocker", "BitLocker", crate::tr!("{bitlocked} 個の BitLocker パーティションを消去します", "wipes {bitlocked} BitLocker partition(s)")));
    }
    v
}
