//! Target layout for `ssdclone --grow-c`: the partitions after the Windows partition move to the
//! end of a larger target, so the added space sits right after C: and Windows' own `extend` can
//! use it. ssdclone writes the target from scratch, so this only changes where each partition's
//! data is written and the LBAs in its GPT entry.

use crate::gpt::Entry;

/// Where `entries` go on the target (same order as given): every partition that starts after the
/// one with GPT index `c` moves right by the same shift, the target's extra usable space rounded
/// down to `align` LBAs. They keep their order, sizes, the gaps between them and their alignment
/// (the shift is a multiple of `align`), and end as far from the target's end as they did from
/// the source's. C and everything before it stay where they are. A target that is not larger
/// than the source moves nothing; one that cannot hold the layout is refused.
///
/// `src_last_usable` is the source GPT's last usable LBA; `dst_*_usable` are the target's.
pub fn grow_after(
    entries: &[Entry],
    c: u32,
    align: u64,
    src_last_usable: u64,
    dst_first_usable: u64,
    dst_last_usable: u64,
) -> Result<Vec<Entry>, String> {
    if align == 0 {
        return Err("alignment must be at least one sector".into());
    }
    let anchor = entries.iter().find(|e| e.index == c).ok_or(format!("no partition #{} on the source", c + 1))?;
    let mut sorted: Vec<&Entry> = entries.iter().collect();
    sorted.sort_by_key(|e| e.first_lba);
    for w in sorted.windows(2) {
        if w[0].last_lba >= w[1].first_lba {
            return Err(format!("source partitions #{} and #{} overlap", w[0].index + 1, w[1].index + 1));
        }
    }
    let shift = dst_last_usable.saturating_sub(src_last_usable) / align * align;
    let mut out = Vec::with_capacity(entries.len());
    for e in entries {
        let mut e = e.clone();
        if e.first_lba > anchor.first_lba {
            e.first_lba = e.first_lba.checked_add(shift).ok_or("partition offset overflows")?;
            e.last_lba = e.last_lba.checked_add(shift).ok_or("partition offset overflows")?;
        }
        if e.first_lba < dst_first_usable || e.last_lba > dst_last_usable {
            return Err(format!(
                "partition #{} (LBA {}..={}) does not fit the target's usable area {}..={}",
                e.index + 1,
                e.first_lba,
                e.last_lba,
                dst_first_usable,
                dst_last_usable
            ));
        }
        out.push(e);
    }
    Ok(out)
}

/// Point an NTFS boot sector's "hidden sectors" field (u32 at 0x1C, the partition's start LBA)
/// at `start_lba`, as `format` would have written it there. NTFS itself ignores the field, but
/// the boot code of a BIOS-booted volume uses it. Returns whether the sector changed; non-NTFS
/// sectors and starts past the field's 32 bits are left alone.
pub fn set_hidden_sectors(boot: &mut [u8], start_lba: u64) -> bool {
    let Ok(lba) = u32::try_from(start_lba) else { return false };
    if boot.len() < 512 || &boot[3..11] != b"NTFS    " || boot[0x1C..0x20] == lba.to_le_bytes() {
        return false;
    }
    boot[0x1C..0x20].copy_from_slice(&lba.to_le_bytes());
    true
}
