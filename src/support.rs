//! Which disks the tools accept, decided from what Windows reports for the disk
//! (IOCTL_DISK_GET_DRIVE_LAYOUT_EX, see src/win.rs). Win32-free, so it is unit-tested.
//!
//! - partmove and the ssdclone source need a basic GPT disk. MBR disks are refused: partmove's
//!   crash safety rests on GPT (the MOVING type, one atomic layout update) and ssdclone copies
//!   the GPT itself.
//! - dynamic disks (LDM) and Storage Spaces pool members are refused, as source and as target:
//!   their volumes are described by metadata the tools do not understand (and may span other
//!   disks), so moving or copying partitions would corrupt them.
//! - ssdclone needs the same logical sector size on both disks: every LBA in the GPT and the
//!   NTFS boot sectors is in units of it.

use crate::guid::Guid;

// GPT partition types from the Windows SDK (shared/diskguid.h); the LDM ones are also documented
// for PARTITION_INFORMATION_GPT and MSFT_Partition.GptType.
pub const LDM_METADATA: Guid = Guid::from_str_const("5808c8aa-7e8f-42e0-85d2-e1e90434cfb3");
pub const LDM_DATA: Guid = Guid::from_str_const("af9b60a0-1431-4f62-bc68-3311714a69ad");
/// Storage Spaces protective partitions on a pool member (PARTITION_SPACES_GUID,
/// PARTITION_SPACES_DATA_GUID).
pub const SPACES: Guid = Guid::from_str_const("e75caf8f-f680-4cee-afa3-b001e56efc2d");
pub const SPACES_DATA: Guid = Guid::from_str_const("e7addcb4-dc34-4539-9a76-ebbd07be6f7e");
// The MBR equivalents (winioctl.h PARTITION_LDM, PARTITION_SPACES, PARTITION_SPACES_DATA).
pub const MBR_LDM: u8 = 0x42;
pub const MBR_SPACES: u8 = 0xE7;
pub const MBR_SPACES_DATA: u8 = 0xD7;

/// Partition style of a disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    Gpt,
    Mbr,
    /// not initialized (no partition table)
    Raw,
}

/// A partition's type: a GUID on GPT disks, a type byte on MBR disks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PartType {
    Gpt(Guid),
    Mbr(u8),
}

/// If a partition of type `t` makes its disk one the tools refuse: (what the disk is, refusal).
pub fn foreign(t: PartType) -> Option<(&'static str, &'static str)> {
    match t {
        PartType::Gpt(LDM_METADATA | LDM_DATA) | PartType::Mbr(MBR_LDM) => {
            Some(("a dynamic disk (LDM)", "dynamic disks are not supported"))
        }
        PartType::Gpt(SPACES | SPACES_DATA) | PartType::Mbr(MBR_SPACES | MBR_SPACES_DATA) => {
            Some(("a Storage Spaces pool member", "Storage Spaces are not supported"))
        }
        _ => None,
    }
}

fn check_types(disk: u32, types: &[PartType]) -> Result<(), String> {
    match types.iter().find_map(|t| foreign(*t)) {
        Some((what, refusal)) => Err(format!("disk {disk} is {what}: {refusal}")),
        None => Ok(()),
    }
}

/// A disk partmove may change, or ssdclone may clone from: a basic GPT disk.
pub fn check_source(disk: u32, style: Style, types: &[PartType]) -> Result<(), String> {
    check_types(disk, types)?;
    match style {
        Style::Gpt => Ok(()),
        Style::Mbr => Err(format!("disk {disk} is an MBR disk: MBR disks are not supported (GPT only)")),
        Style::Raw => Err(format!("disk {disk} has no partition table: only GPT disks are supported")),
    }
}

/// A disk ssdclone may overwrite: any partition style (it is wiped), but not a dynamic disk or a
/// pool member, whose volumes may live partly on other disks.
pub fn check_target(disk: u32, types: &[PartType]) -> Result<(), String> {
    check_types(disk, types).map_err(|e| format!("target {e}"))
}

/// ssdclone copies sectors and GPT LBAs as they are, so both disks need the same logical sector
/// size (512-byte or 4Kn on both sides).
pub fn check_sector_sizes(src: u64, dst: u64) -> Result<(), String> {
    if src == dst {
        return Ok(());
    }
    Err(format!(
        "logical sector sizes differ (source {src}, target {dst}): cloning between 512-byte-sector and 4Kn disks is not supported"
    ))
}
