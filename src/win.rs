//! Thin wrappers over the Win32 disk/volume IOCTLs partmove needs, and the real `engine::Dev`.
#![allow(dead_code)] // shared by both binaries; each uses a subset

use partmove::engine::{Dev, Layout, Part};
use partmove::guid::Guid;
use partmove::support::{self, PartType, Style};
use std::cell::RefCell;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, DeleteVolumeMountPointW, FindFirstVolumeW, FindNextVolumeW, FindVolumeClose, FlushFileBuffers,
    GetDiskFreeSpaceExW, GetLogicalDrives, GetVolumeInformationW, GetVolumeNameForVolumeMountPointW, GetVolumePathNameW,
    GetVolumePathNamesForVolumeNameW, MoveFileExW, QueryDosDeviceW, ReadFile,
    SetFilePointerEx, SetVolumeLabelW, SetVolumeMountPointW, WriteFile,
    FILE_BEGIN, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_NO_BUFFERING, FILE_FLAG_WRITE_THROUGH, FILE_READ_ATTRIBUTES,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, OPEN_EXISTING,
};
use windows_sys::Win32::System::Ioctl::{
    DISK_EXTENT, DISK_GEOMETRY_EX, DRIVE_LAYOUT_INFORMATION_EX, DRIVE_LAYOUT_INFORMATION_GPT, FSCTL_DISMOUNT_VOLUME,
    FSCTL_LOCK_VOLUME, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, IOCTL_DISK_GET_DRIVE_LAYOUT_EX, IOCTL_DISK_SET_DRIVE_LAYOUT_EX,
    IOCTL_DISK_UPDATE_PROPERTIES, PARTITION_INFORMATION_EX, PARTITION_STYLE_GPT, PARTITION_STYLE_MBR,
};
use windows_sys::Win32::System::IO::DeviceIoControl;

// CTL_CODE(IOCTL_VOLUME_BASE, 0, METHOD_BUFFERED, FILE_ANY_ACCESS); not exported by windows-sys
const IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS: u32 = 0x0056_0000;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// UTF-16 up to the first NUL, as a String (GPT partition names are fixed-size arrays).
fn wide_string(s: &[u16]) -> String {
    let n = s.iter().position(|c| *c == 0).unwrap_or(s.len());
    String::from_utf16_lossy(&s[..n])
}

fn last_err(what: &str) -> String {
    let e = unsafe { GetLastError() };
    format!("{what} failed (Win32 error {e})")
}

const ERROR_FILE_NOT_FOUND: u32 = 2;
const ERROR_ACCESS_DENIED: u32 = 5;
const ERROR_SHARING_VIOLATION: u32 = 32;
const ERROR_PATH_NOT_FOUND: u32 = 3;
const ERROR_INVALID_FUNCTION: u32 = 1;
const ERROR_NO_MORE_FILES: u32 = 18;
const ERROR_HANDLE_EOF: u32 = 38;
const ERROR_MORE_DATA: u32 = 234;
const ERROR_NOT_ALL_ASSIGNED: u32 = 1300;

/// The Win32 code inside an error from `last_err` ("... failed (Win32 error N)"), so
/// callers compare numbers: matching "error 234" as text would also match 2340-2349.
fn err_code(e: &str) -> Option<u32> {
    e.strip_suffix(')')?.rsplit_once("Win32 error ")?.1.parse().ok()
}

/// Every disk number Windows has a `PhysicalDriveN` name for, in order — the
/// whole set, not a probe up to a guessed ceiling (a safety inventory that
/// stopped at 64 would miss disk 64 and up).
pub fn disk_numbers() -> Result<Vec<u32>, String> {
    let mut buf = vec![0u16; 1 << 16];
    loop {
        let n = unsafe { QueryDosDeviceW(null(), buf.as_mut_ptr(), buf.len() as u32) };
        if n != 0 {
            let mut out: Vec<u32> = buf[..n as usize]
                .split(|c| *c == 0)
                .filter_map(|s| String::from_utf16_lossy(s).strip_prefix("PhysicalDrive").and_then(|d| d.parse().ok()))
                .collect();
            out.sort_unstable();
            out.dedup();
            return Ok(out);
        }
        let e = last_err("QueryDosDeviceW");
        // ERROR_INSUFFICIENT_BUFFER: the list grew past the buffer
        if err_code(&e) != Some(122) || buf.len() >= 1 << 24 {
            return Err(e);
        }
        buf.resize(buf.len() * 4, 0);
    }
}

/// A drive with no medium in it (an empty card-reader slot): the device opens,
/// but its layout query fails ERROR_NOT_READY or ERROR_NO_MEDIA_IN_DRIVE.
pub fn no_media(e: &str) -> bool {
    matches!(err_code(e), Some(21 | 1112))
}

pub struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

impl Handle {
    pub fn open(path: &str, write: bool, flags: u32) -> Result<Handle, String> {
        let access = GENERIC_READ | if write { GENERIC_WRITE } else { 0 };
        let h = unsafe {
            CreateFileW(wide(path).as_ptr(), access, FILE_SHARE_READ | FILE_SHARE_WRITE, null(), OPEN_EXISTING, flags, null_mut())
        };
        if h == INVALID_HANDLE_VALUE {
            return Err(last_err(&format!("open {path}")));
        }
        Ok(Handle(h))
    }

    /// Metadata-only open (desired access 0): enough for the FILE_ANY_ACCESS IOCTLs on
    /// volumes we may not be allowed to read.
    pub fn open_query(path: &str, flags: u32) -> Result<Handle, String> {
        let h = unsafe {
            CreateFileW(wide(path).as_ptr(), 0, FILE_SHARE_READ | FILE_SHARE_WRITE, null(), OPEN_EXISTING, flags, null_mut())
        };
        if h == INVALID_HANDLE_VALUE {
            return Err(last_err(&format!("open {path}")));
        }
        Ok(Handle(h))
    }

    pub fn ioctl(&self, code: u32, input: &[u8], output: &mut [u8]) -> Result<usize, String> {
        let mut ret = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                self.0,
                code,
                if input.is_empty() { null() } else { input.as_ptr() as *const c_void },
                input.len() as u32,
                if output.is_empty() { null_mut() } else { output.as_mut_ptr() as *mut c_void },
                output.len() as u32,
                &mut ret,
                null_mut(),
            )
        };
        if ok == 0 {
            return Err(last_err(&format!("ioctl {code:#x}")));
        }
        Ok(ret as usize)
    }
}

fn guid_from_win(g: &windows_sys::core::GUID) -> Guid {
    let mut b = [0u8; 16];
    b[0..4].copy_from_slice(&g.data1.to_le_bytes());
    b[4..6].copy_from_slice(&g.data2.to_le_bytes());
    b[6..8].copy_from_slice(&g.data3.to_le_bytes());
    b[8..16].copy_from_slice(&g.data4);
    Guid(b)
}

fn guid_to_win(g: Guid) -> windows_sys::core::GUID {
    let b = g.0;
    windows_sys::core::GUID {
        data1: u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        data2: u16::from_le_bytes([b[4], b[5]]),
        data3: u16::from_le_bytes([b[6], b[7]]),
        data4: [b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]],
    }
}

/// Sector-aligned buffer (required by FILE_FLAG_NO_BUFFERING).
pub struct AlignedBuf {
    ptr: *mut u8,
    len: usize,
    layout: std::alloc::Layout,
}

impl AlignedBuf {
    pub fn new(len: usize) -> AlignedBuf {
        let layout = std::alloc::Layout::from_size_align(len.max(4096), 4096).unwrap();
        let ptr = unsafe { std::alloc::alloc_zeroed(layout) };
        assert!(!ptr.is_null());
        AlignedBuf { ptr, len, layout }
    }
}

impl AsMut<[u8]> for AlignedBuf {
    /// Exactly the requested length: the allocation is padded to 4 KiB for alignment, but
    /// handing out the padding would make a one-sector write spill into the next sectors.
    fn as_mut(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) }
    }
}

impl Drop for AlignedBuf {
    fn drop(&mut self) {
        unsafe { std::alloc::dealloc(self.ptr, self.layout) };
    }
}

pub struct Disk {
    h: Handle,
    pub number: u32,
    pub sector_size: u32,
    /// bytes
    pub size: u64,
    /// volume locks held until the Disk is dropped
    locks: RefCell<Vec<Handle>>,
}

const LAYOUT_BUF: usize = 64 * 1024;
const HEAD: usize = std::mem::offset_of!(DRIVE_LAYOUT_INFORMATION_EX, PartitionEntry);
const ENTRY: usize = std::mem::size_of::<PARTITION_INFORMATION_EX>();

/// The fixed header of a returned DRIVE_LAYOUT_INFORMATION_EX, copied field by field:
/// the variable-length entry tail overlaps the same buffer and must not be aliased.
#[derive(Clone, Copy)]
struct LayoutHead {
    style: u32,
    count: usize,
    disk_guid: Guid,
    usable_start: u64,
    usable_end: u64,
}

/// One non-empty PARTITION_INFORMATION_EX, for reporting (any style).
pub struct RawPart {
    pub number: u32,
    pub start: u64,
    pub length: u64,
    /// GPT partition type GUID (zero on MBR)
    pub ptype: Guid,
    /// GPT partition id (zero on MBR)
    pub id: Guid,
    /// MBR type byte (0 on GPT)
    pub mbr_type: u8,
    /// GPT attributes (0 on MBR)
    pub attrs: u64,
    /// GPT name as text ("" on MBR)
    pub name: String,
}

/// A drive layout for reporting: the style as Windows numbers it (0=MBR, 1=GPT, 2=RAW),
/// the GPT fields (meaningless on other styles), and every non-empty partition entry.
pub struct RawLayout {
    pub style: u32,
    pub disk_guid: Guid,
    pub usable_start: u64,
    pub usable_end: u64,
    pub parts: Vec<RawPart>,
}

/// Read the header of a layout buffer, or None if the ioctl did not even fill it.
fn read_head(buf: &[u64], nbytes: usize) -> Option<LayoutHead> {
    if nbytes.min(buf.len() * 8) < HEAD {
        return None;
    }
    let b = buf.as_ptr() as *const u8;
    let (style, count, gpt) = unsafe {
        (
            std::ptr::read_unaligned(b as *const u32),
            std::ptr::read_unaligned(b.add(4) as *const u32),
            std::ptr::read_unaligned(b.add(8) as *const DRIVE_LAYOUT_INFORMATION_GPT),
        )
    };
    Some(LayoutHead {
        style,
        count: count as usize,
        disk_guid: guid_from_win(&gpt.DiskId),
        usable_start: gpt.StartingUsableOffset as u64,
        usable_end: (gpt.StartingUsableOffset + gpt.UsableLength) as u64,
    })
}

impl Disk {
    pub fn open(n: u32, write: bool) -> Result<Disk, String> {
        let flags = if write { FILE_FLAG_NO_BUFFERING | FILE_FLAG_WRITE_THROUGH } else { 0 };
        let h = Handle::open(&format!(r"\\.\PhysicalDrive{n}"), write, flags)?;
        let mut g = vec![0u8; std::mem::size_of::<DISK_GEOMETRY_EX>() + 256];
        h.ioctl(IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, &[], &mut g)?;
        // Vec<u8> is only byte-aligned; copy the struct out rather than reference it
        let geo = unsafe { std::ptr::read_unaligned(g.as_ptr() as *const DISK_GEOMETRY_EX) };
        Ok(Disk { h, number: n, sector_size: geo.Geometry.BytesPerSector, size: geo.DiskSize as u64, locks: RefCell::new(Vec::new()) })
    }

    /// `open(n, false)`, with Ok(None) when the drive number does not exist. For `disks`,
    /// which enumerates PhysicalDrive0..63: gaps in the numbering are normal.
    pub fn open_if_exists(n: u32) -> Result<Option<Disk>, String> {
        match Disk::open(n, false) {
            Ok(d) => Ok(Some(d)),
            Err(e) if matches!(err_code(&e), Some(ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// The bytes of a IOCTL_DISK_GET_DRIVE_LAYOUT_EX response and how many it returned
    /// (8-byte aligned via Vec<u64>).
    fn layout_raw(&self) -> Result<(Vec<u64>, usize), String> {
        let mut buf = vec![0u64; LAYOUT_BUF / 8];
        let bytes = unsafe { std::slice::from_raw_parts_mut(buf.as_mut_ptr() as *mut u8, LAYOUT_BUF) };
        let got = self.h.ioctl(IOCTL_DISK_GET_DRIVE_LAYOUT_EX, &[], bytes)?;
        Ok((buf, got))
    }

    /// (header, entries) of a layout_raw buffer. Splitting the buffer (rather than
    /// referencing the whole struct, which embeds PartitionEntry[1]) keeps the two
    /// from aliasing, and PartitionCount is clamped to what the ioctl actually wrote.
    fn split_layout(buf: &mut [u64], nbytes: usize) -> (Option<LayoutHead>, &mut [PARTITION_INFORMATION_EX]) {
        let head = read_head(buf, nbytes);
        let avail = nbytes.min(buf.len() * 8).saturating_sub(HEAD);
        let n = head.map(|h| h.count).unwrap_or(0).min(avail / ENTRY);
        let base = unsafe { (buf.as_mut_ptr() as *mut u8).add(HEAD.min(buf.len() * 8)) };
        (head, unsafe { std::slice::from_raw_parts_mut(base as *mut PARTITION_INFORMATION_EX, n) })
    }

    /// The raw table of a supported disk: basic GPT, see `support::check_source`.
    fn raw_layout(&self) -> Result<(Vec<u64>, usize), String> {
        let (mut buf, got) = self.layout_raw()?;
        let (head, entries) = Self::split_layout(&mut buf, got);
        let h = head.ok_or("short drive layout")?;
        let (style, types) = Self::kinds(h.style, entries);
        support::check_source(self.number, style, &types)?;
        Ok((buf, got))
    }

    /// One GPT entry rewrite in a single layout update: `edit` mutates the
    /// matching entry inside the layout buffer; after the write the table is
    /// read back and `check` must accept the entry on disk. Shared by
    /// `Dev::set_part` and `set_attrs`.
    fn update_gpt_entry(
        &self,
        id: &Guid,
        edit: impl Fn(&mut PARTITION_INFORMATION_EX),
        check: impl Fn(&PARTITION_INFORMATION_EX) -> bool,
    ) -> Result<(), String> {
        let (mut buf, got) = self.raw_layout()?;
        let (head, entries) = Self::split_layout(&mut buf, got);
        let count = head.map(|h| h.count).unwrap_or(0);
        if count > entries.len() {
            // SET_DRIVE_LAYOUT replaces the whole table: a truncated buffer would
            // silently delete the partitions it does not mention
            return Err("layout holds more partitions than the buffer".into());
        }
        let mut found = false;
        for e in entries.iter_mut() {
            e.RewritePartition = 1;
            if e.PartitionLength > 0 && guid_from_win(unsafe { &e.Anonymous.Gpt.PartitionId }) == *id {
                edit(e);
                found = true;
            }
        }
        if !found {
            return Err(format!("partition {id} not in layout"));
        }
        let size = HEAD + count * ENTRY;
        let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const u8, size) };
        self.h.ioctl(IOCTL_DISK_SET_DRIVE_LAYOUT_EX, bytes, &mut [])?;
        if unsafe { FlushFileBuffers(self.h.0) } == 0 {
            return Err(last_err("flush after layout change"));
        }
        let _ = self.h.ioctl(IOCTL_DISK_UPDATE_PROPERTIES, &[], &mut []);
        // read the table back: the entry on disk must really carry the change
        let (mut buf, got) = self.raw_layout()?;
        let (_, entries) = Self::split_layout(&mut buf, got);
        let e = entries
            .iter()
            .find(|e| e.PartitionLength > 0 && guid_from_win(unsafe { &e.Anonymous.Gpt.PartitionId }) == *id)
            .ok_or("partition vanished from the table after layout update")?;
        if !check(e) {
            return Err("layout update did not stick".into());
        }
        Ok(())
    }

    /// One GPT entry's byte length, through the same layout-write path as
    /// `set_part`: PreOS's extend grows the partition this way (#86). The
    /// volume on it must already be locked and dismounted (`lock_volume`) —
    /// the same rule `delete_partition` documents for a layout write.
    pub fn set_part_length(&self, id: &Guid, new_len: u64) -> Result<(), String> {
        self.update_gpt_entry(
            id,
            |e| {
                e.PartitionLength = new_len as i64;
            },
            |e| e.PartitionLength as u64 == new_len,
        )
    }

    /// One GPT entry's byte length and type in a single layout write: the
    /// offline shrink's last step (the volume locked and dismounted).
    pub fn set_part_length_type(&self, id: &Guid, new_len: u64, ptype: Guid) -> Result<(), String> {
        self.update_gpt_entry(
            id,
            |e| {
                e.PartitionLength = new_len as i64;
                e.Anonymous.Gpt.PartitionType = guid_to_win(ptype);
            },
            |e| e.PartitionLength as u64 == new_len && guid_from_win(unsafe { &e.Anonymous.Gpt.PartitionType }) == ptype,
        )
    }

    /// One GPT entry's attribute bits, through the same layout-write path as `set_part`.
    pub fn set_attrs(&self, id: &Guid, attrs: u64) -> Result<(), String> {
        self.update_gpt_entry(
            id,
            |e| {
                e.Anonymous.Gpt.Attributes = attrs;
            },
            |e| unsafe { e.Anonymous.Gpt.Attributes } == attrs,
        )
    }

    /// The disk's partition style (0=MBR, 1=GPT, 2=RAW) and the (offset, length) of every
    /// non-empty partition entry, whatever the style. For the "is the target really
    /// empty" check: a Linux or Storage Spaces disk has no Windows volumes yet is not empty.
    pub fn partition_map(&self) -> Result<(u32, Vec<(u64, u64)>), String> {
        let (mut buf, got) = self.layout_raw()?;
        let (head, entries) = Self::split_layout(&mut buf, got);
        let Some(h) = head else { return Err("short drive layout".into()) };
        let parts = entries
            .iter()
            .filter(|e| e.PartitionLength > 0)
            .map(|e| (e.StartingOffset as u64, e.PartitionLength as u64))
            .collect();
        Ok((h.style, parts))
    }

    /// The full layout for reporting (any style — unlike `raw_layout`, it does not refuse
    /// MBR or foreign types): the style as Windows numbers it, the GPT usable range, and
    /// every non-empty entry with its type, id, attributes and name.
    pub fn full_layout(&self) -> Result<RawLayout, String> {
        let (mut buf, got) = self.layout_raw()?;
        let (head, entries) = Self::split_layout(&mut buf, got);
        let h = head.ok_or("short drive layout")?;
        let parts = entries
            .iter()
            .filter(|e| e.PartitionLength > 0)
            .map(|e| {
                let g = unsafe { e.Anonymous.Gpt };
                RawPart {
                    number: e.PartitionNumber,
                    start: e.StartingOffset as u64,
                    length: e.PartitionLength as u64,
                    ptype: guid_from_win(&g.PartitionType),
                    id: guid_from_win(&g.PartitionId),
                    mbr_type: unsafe { e.Anonymous.Mbr.PartitionType },
                    attrs: g.Attributes,
                    name: wide_string(&g.Name),
                }
            })
            .collect();
        Ok(RawLayout { style: h.style, disk_guid: h.disk_guid, usable_start: h.usable_start, usable_end: h.usable_end, parts })
    }

    fn seek(&self, off: u64) -> Result<(), String> {
        if unsafe { SetFilePointerEx(self.h.0, off as i64, null_mut(), FILE_BEGIN) } == 0 {
            return Err(last_err("seek"));
        }
        Ok(())
    }

    fn read_exact(&self, off: u64, buf: &mut [u8]) -> Result<(), String> {
        self.seek(off)?;
        let mut n = 0u32;
        if unsafe { ReadFile(self.h.0, buf.as_mut_ptr(), buf.len() as u32, &mut n, null_mut()) } == 0 || n as usize != buf.len() {
            return Err(last_err(&format!("read at {off}")));
        }
        Ok(())
    }
}

impl Dev for Disk {
    type Buf = AlignedBuf;

    fn buffer(&self, len: usize) -> AlignedBuf {
        AlignedBuf::new(len)
    }

    fn sector_size(&self) -> u64 {
        self.sector_size as u64
    }

    fn layout(&self) -> Result<Layout, String> {
        let (mut buf, got) = self.raw_layout()?;
        let (head, entries) = Self::split_layout(&mut buf, got);
        let h = head.ok_or("short drive layout")?; // unreachable: raw_layout checked
        let parts = entries
            .iter()
            .filter(|e| e.PartitionLength > 0)
            .map(|e| {
                let g = unsafe { e.Anonymous.Gpt };
                Part {
                    number: e.PartitionNumber,
                    start: e.StartingOffset as u64,
                    length: e.PartitionLength as u64,
                    ptype: guid_from_win(&g.PartitionType),
                    id: guid_from_win(&g.PartitionId),
                }
            })
            .collect();
        Ok(Layout { disk_guid: h.disk_guid, usable_start: h.usable_start, usable_end: h.usable_end, parts })
    }

    fn set_part(&self, id: &Guid, start: u64, ptype: Guid) -> Result<(), String> {
        self.update_gpt_entry(
            id,
            |e| {
                e.StartingOffset = start as i64;
                e.Anonymous.Gpt.PartitionType = guid_to_win(ptype);
            },
            |e| e.StartingOffset as u64 == start && guid_from_win(unsafe { &e.Anonymous.Gpt.PartitionType }) == ptype,
        )
    }

    fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<(), String> {
        // a partial-sector request (a 512-byte boot sector on a 4Kn disk, #104) reads its
        // covering sectors through an aligned buffer; writes stay exact, a read-modify-write
        // is the caller's to make
        let (lo, hi) = partmove::clone::sector_span(off, buf.len() as u64, self.sector_size as u64);
        if (lo, hi) != (off, off + buf.len() as u64) {
            let mut b = AlignedBuf::new((hi - lo) as usize);
            self.read_exact(lo, b.as_mut())?;
            let s = (off - lo) as usize;
            buf.copy_from_slice(&b.as_mut()[s..s + buf.len()]);
            return Ok(());
        }
        self.read_exact(off, buf)
    }

    fn write_at(&self, off: u64, buf: &[u8]) -> Result<(), String> {
        self.seek(off)?;
        let mut n = 0u32;
        if unsafe { WriteFile(self.h.0, buf.as_ptr(), buf.len() as u32, &mut n, null_mut()) } == 0 || n as usize != buf.len() {
            return Err(last_err(&format!("write at {off}")));
        }
        Ok(())
    }

    fn flush(&self) -> Result<(), String> {
        if unsafe { FlushFileBuffers(self.h.0) } == 0 {
            return Err(last_err("flush the disk's write cache"));
        }
        Ok(())
    }

    fn lock_volume(&self, start: u64, len: u64) -> Result<(), String> {
        for h in lock_volumes_overlapping(self.number, start, len)? {
            self.locks.borrow_mut().push(h);
        }
        Ok(())
    }
}

/// One enumerated volume: GUID device path (no trailing backslash) and every disk extent
/// it spans, as (disk number, byte offset, byte length).
pub struct Volume {
    pub dev: String,
    pub extents: Vec<(u32, u64, u64)>,
}

/// Any of the volume's extents overlaps [start, start + len) on `disk`?
fn covers(v: &Volume, disk: u32, start: u64, len: u64) -> bool {
    v.extents.iter().any(|&(d, off, n)| d == disk && off < start + len && off + n > start)
}

/// Every volume Windows knows about. Fails rather than silently skipping a volume it
/// cannot inspect: the callers make keep-out and system-disk decisions from this list.
pub fn volumes() -> Result<Vec<Volume>, String> {
    let mut out = Vec::new();
    let mut name = [0u16; 64];
    let fh = unsafe { FindFirstVolumeW(name.as_mut_ptr(), name.len() as u32) };
    if fh == INVALID_HANDLE_VALUE {
        return Err(last_err("FindFirstVolume"));
    }
    let r = collect_volumes(fh, &mut name, &mut out);
    unsafe { FindVolumeClose(fh) };
    r.map(|_| out)
}

fn collect_volumes(fh: HANDLE, name: &mut [u16; 64], out: &mut Vec<Volume>) -> Result<(), String> {
    loop {
        let len = name.iter().position(|c| *c == 0).unwrap_or(0);
        let dev = String::from_utf16_lossy(&name[..len]).trim_end_matches('\\').to_string();
        // access 0: the extents IOCTL is FILE_ANY_ACCESS and works on volumes we may not read
        let h = Handle::open_query(&dev, 0)?;
        out.push(Volume { dev, extents: disk_extents(&h)? });
        if unsafe { FindNextVolumeW(fh, name.as_mut_ptr(), name.len() as u32) } == 0 {
            let e = unsafe { GetLastError() };
            return if e == ERROR_NO_MORE_FILES { Ok(()) } else { Err(last_err("FindNextVolume")) };
        }
    }
}

/// Every extent (disk, offset, length) of an open volume, growing the buffer until it fits.
fn disk_extents(h: &Handle) -> Result<Vec<(u32, u64, u64)>, String> {
    let mut b = vec![0u64; 4]; // header + one extent
    for _ in 0..4 {
        let bytes = unsafe { std::slice::from_raw_parts_mut(b.as_mut_ptr() as *mut u8, b.len() * 8) };
        match h.ioctl(IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, &[], bytes) {
            Ok(_) => {
                let n = (b[0] as u32 as usize).min((b.len() * 8 - 8) / DISK_EXTENT_SIZE);
                return Ok((0..n)
                    .map(|i| {
                        let e = unsafe { std::ptr::read_unaligned(b.as_ptr().add(1 + 3 * i) as *const DISK_EXTENT) };
                        (e.DiskNumber, e.StartingOffset as u64, e.ExtentLength as u64)
                    })
                    .collect());
            }
            Err(e) if err_code(&e) == Some(ERROR_MORE_DATA) => {
                // NumberOfDiskExtents already holds the full count on a truncated reply
                b = vec![0u64; 1 + 3 * (b[0] as u32 as usize) + 1];
            }
            // a CD/DVD drive or a mounted ISO (CDFS/UDF) has no disk extents at all:
            // it lies on no disk partmove touches, and must not fail the whole listing
            Err(e) if err_code(&e) == Some(ERROR_INVALID_FUNCTION) => return Ok(Vec::new()),
            Err(e) => return Err(e),
        }
    }
    Err("volume extents kept growing".into())
}

const DISK_EXTENT_SIZE: usize = std::mem::size_of::<DISK_EXTENT>();

/// Disk number that holds the Windows directory.
pub fn system_disk() -> Result<u32, String> {
    let windir = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let letter = windir.get(..2).ok_or("cannot tell the system drive letter")?;
    let h = Handle::open_query(&format!(r"\\.\{letter}"), 0)?;
    disk_extents(&h)?.first().map(|e| e.0).ok_or_else(|| "system volume has no disk extents".into())
}

/// Disk number and byte offset of the partition that holds the Windows directory (C:).
pub fn system_partition() -> Option<(u32, u64)> {
    let windir = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let h = Handle::open_query(&format!(r"\\.\{}", windir.get(..2)?), 0).ok()?;
    disk_extents(&h).ok()?.first().map(|e| (e.0, e.1))
}

/// First volume in `vols` with an extent covering (disk, start..start+1).
pub fn find_volume(vols: &[Volume], disk: u32, start: u64) -> Option<&Volume> {
    vols.iter().find(|v| covers(v, disk, start, 1))
}

/// Drive letters ("C:") a volume is mounted at, for `dev` a GUID path like
/// \\?\Volume{guid}. Folder mount points are not letters and are left out.
pub fn volume_letters(dev: &str) -> Vec<String> {
    let mut buf = [0u16; 512];
    let mut n = 0u32;
    let vname = wide(&format!("{}\\", dev.trim_end_matches('\\')));
    if unsafe { GetVolumePathNamesForVolumeNameW(vname.as_ptr(), buf.as_mut_ptr(), buf.len() as u32, &mut n) } == 0 {
        return Vec::new();
    }
    buf[..n as usize]
        .split(|c| *c == 0)
        .filter(|p| !p.is_empty())
        .filter_map(|p| {
            let s = String::from_utf16_lossy(p);
            (s.len() == 3 && s.ends_with(":\\")).then(|| s[..2].to_string())
        })
        .collect()
}

/// (label, filesystem name) of the volume at `dev`; None when it cannot be queried
/// (RAW, no filesystem).
pub fn volume_info(dev: &str) -> Option<(String, String)> {
    let root = wide(&format!("{}\\", dev.trim_end_matches('\\')));
    let mut label = [0u16; 256];
    let mut fs = [0u16; 64];
    let ok = unsafe {
        GetVolumeInformationW(
            root.as_ptr(),
            label.as_mut_ptr(),
            label.len() as u32,
            null_mut(),
            null_mut(),
            null_mut(),
            fs.as_mut_ptr(),
            fs.len() as u32,
        )
    };
    if ok == 0 {
        return None;
    }
    Some((wide_string(&label), wide_string(&fs)))
}

// CTL_CODE(FILE_DEVICE_FILE_SYSTEM, 30, METHOD_BUFFERED, FILE_ANY_ACCESS)
const FSCTL_IS_VOLUME_DIRTY: u32 = 0x0009_0078;

/// The volume's dirty flag (VOLUME_IS_DIRTY in the returned bits): set after an
/// unclean shutdown or by chkdsk's own decision, and what `convert` refuses on.
/// `dev` is a volume GUID path or `\\.\X:`; a read-only open is enough.
pub fn volume_dirty(dev: &str) -> Result<bool, String> {
    let h = Handle::open(dev.trim_end_matches('\\'), false, 0)?;
    let mut out = [0u8; 4];
    h.ioctl(FSCTL_IS_VOLUME_DIRTY, &[], &mut out)?;
    Ok(u32::from_le_bytes(out) & 1 != 0)
}

/// (total bytes, free bytes) of the volume at `dev`; None when it cannot be queried.
pub fn volume_space(dev: &str) -> Option<(u64, u64)> {
    let root = wide(&format!("{}\\", dev.trim_end_matches('\\')));
    let (mut _avail, mut total, mut free) = (0u64, 0u64, 0u64);
    let ok = unsafe { GetDiskFreeSpaceExW(root.as_ptr(), &mut _avail, &mut total, &mut free) };
    (ok != 0).then_some((total, free))
}

/// SetVolumeMountPointW: mount the volume `dev` (\\?\Volume{guid}) at `letter`
/// ("X:"). Adds to the volume's mount points; it does not remove any.
pub fn mount_volume(dev: &str, letter: &str) -> Result<(), String> {
    let root = wide(&format!("{letter}\\"));
    let vol = wide(&format!("{}\\", dev.trim_end_matches('\\')));
    if unsafe { SetVolumeMountPointW(root.as_ptr(), vol.as_ptr()) } == 0 {
        return Err(last_err(&format!("mount {dev} at {letter}")));
    }
    Ok(())
}

/// DeleteVolumeMountPointW on `X:\`: the letter goes away, the volume stays.
pub fn unmount_letter(letter: &str) -> Result<(), String> {
    let root = wide(&format!("{letter}\\"));
    if unsafe { DeleteVolumeMountPointW(root.as_ptr()) } == 0 {
        return Err(last_err(&format!("remove {letter}")));
    }
    Ok(())
}

/// SetVolumeLabelW on the volume `dev` (\\?\Volume{guid}); an empty label clears it.
pub fn set_volume_label(dev: &str, label: &str) -> Result<(), String> {
    let root = wide(&format!("{}\\", dev.trim_end_matches('\\')));
    let wname = wide(label);
    let ptr = if label.is_empty() { null() } else { wname.as_ptr() };
    if unsafe { SetVolumeLabelW(root.as_ptr(), ptr) } == 0 {
        return Err(last_err(&format!("label {dev}")));
    }
    Ok(())
}

/// Mount points (drive letters) of the volume covering disk/offset, for display.
pub fn volume_label_for(disk: u32, start: u64) -> Option<String> {
    let v = volumes().ok()?.into_iter().find(|v| covers(v, disk, start, 1))?;
    let mut buf = [0u16; 512];
    let mut n = 0u32;
    let vname = wide(&format!("{}\\", v.dev));
    if unsafe { GetVolumePathNamesForVolumeNameW(vname.as_ptr(), buf.as_mut_ptr(), buf.len() as u32, &mut n) } == 0 {
        return None;
    }
    let s: Vec<String> = buf[..n as usize]
        .split(|c| *c == 0)
        .filter(|p| !p.is_empty())
        .map(String::from_utf16_lossy)
        .collect();
    Some(if s.is_empty() { "(no letter)".into() } else { s.join(" ") })
}

/// Lock and dismount every volume device with an extent overlapping [start, start + len).
/// Probes the \Device\HarddiskVolumeN namespace rather than FindFirstVolumeW: a volume
/// dismounted while its partition was retyped (our crash window) loses its \\?\Volume{guid}
/// name but keeps a mounted filesystem that still write-protects the extent — invisible to
/// the MountManager enumeration. Absent numbers fail with ERROR_FILE_NOT_FOUND; anything
/// else that cannot be opened or queried is a hard error, never a silent skip.
fn lock_volumes_overlapping(disk: u32, start: u64, len: u64) -> Result<Vec<Handle>, String> {
    let mut out = Vec::new();
    for n in 1..=4096 {
        let dev = format!(r"\\.\HarddiskVolume{n}");
        let q = match Handle::open_query(&dev, 0) {
            Ok(h) => h,
            Err(e) if err_code(&e) == Some(ERROR_FILE_NOT_FOUND) => continue,
            Err(e) => return Err(e),
        };
        let exts = disk_extents(&q)?;
        if !exts.iter().any(|&(d, off, x)| d == disk && off < start + len && off + x > start) {
            continue;
        }
        let h = Handle::open(&dev, true, 0)?;
        // a lock refused while something still holds the volume open can be momentary
        // (seen in PreOS right after WinPE starts): retry for a few seconds first
        let mut tries = 0;
        loop {
            match h.ioctl(FSCTL_LOCK_VOLUME, &[], &mut []) {
                Ok(_) => break,
                Err(e) if tries < 20 && matches!(err_code(&e), Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION)) => {
                    tries += 1;
                    std::thread::sleep(std::time::Duration::from_millis(500));
                }
                Err(e) => return Err(format!("cannot lock {dev} (files open? pagefile?): {e}")),
            }
        }
        h.ioctl(FSCTL_DISMOUNT_VOLUME, &[], &mut [])?;
        out.push(h);
    }
    Ok(out)
}

/// Volume GUID path (no trailing backslash) of the volume covering disk/offset.
pub fn volume_at(disk: u32, start: u64) -> Result<Option<String>, String> {
    Ok(volumes()?.into_iter().find(|v| covers(v, disk, start, 1)).map(|v| v.dev))
}

// CTL_CODE(FILE_DEVICE_FILE_SYSTEM, 27, METHOD_NEITHER, FILE_ANY_ACCESS)
const FSCTL_GET_VOLUME_BITMAP: u32 = 0x0009_006F;

/// NTFS cluster allocation bitmap of an open volume-ish handle: (bitmap bytes,
/// cluster count). Only usable on a mounted volume: on a handle that already
/// holds FSCTL_LOCK_VOLUME the ioctl fails with ERROR_NOT_READY — which is why
/// partmove reconstructs the bitmap from the raw disk (ntfs.rs) instead. Used
/// for ssdclone's VSS snapshots, where it works.
fn volume_bitmap(h: &Handle) -> Result<(Vec<u8>, u64), String> {
    let mut out = vec![0u64; 2 + 1024]; // header + first guess; grown below
    for _ in 0..4 {
        let bytes = unsafe { std::slice::from_raw_parts_mut(out.as_mut_ptr() as *mut u8, out.len() * 8) };
        match h.ioctl(FSCTL_GET_VOLUME_BITMAP, &0i64.to_le_bytes(), bytes) {
            Ok(_) => {
                let clusters = out[1];
                if clusters > (out.len() as u64 - 2) * 64 {
                    return Err("volume bitmap header inconsistent".into());
                }
                let b = unsafe { std::slice::from_raw_parts(out.as_ptr().add(2) as *const u8, clusters.div_ceil(8) as usize) };
                return Ok((b.to_vec(), clusters));
            }
            Err(e) if err_code(&e) == Some(ERROR_MORE_DATA) && out[1] > 0 => {
                // the header holds the total cluster count; grow and ask again
                out = vec![0u64; 2 + (out[1] as usize).div_ceil(64) + 1];
            }
            Err(e) => return Err(e),
        }
    }
    Err("volume bitmap kept growing".into())
}

/// A volume-like device (e.g. a VSS snapshot) opened read-only.
pub struct RawVol(Handle);

impl RawVol {
    pub fn open(path: &str) -> Result<RawVol, String> {
        Ok(RawVol(Handle::open(path, false, 0)?))
    }

    /// NTFS cluster allocation bitmap: (bitmap bytes, cluster count).
    pub fn bitmap(&self) -> Result<(Vec<u8>, u64), String> {
        volume_bitmap(&self.0)
    }
}

impl partmove::clone::ReadAt for RawVol {
    fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<(), String> {
        if unsafe { SetFilePointerEx(self.0 .0, off as i64, null_mut(), FILE_BEGIN) } == 0 {
            return Err(last_err("seek"));
        }
        let mut n = 0u32;
        if unsafe { ReadFile(self.0 .0, buf.as_mut_ptr(), buf.len() as u32, &mut n, null_mut()) } == 0 || n as usize != buf.len() {
            return Err(last_err(&format!("read at {off}")));
        }
        Ok(())
    }
}

impl partmove::clone::ReadAt for Disk {
    fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<(), String> {
        Dev::read_at(self, off, buf)
    }
}

impl partmove::clone::WriteAt for Disk {
    fn write_at(&self, off: u64, buf: &[u8]) -> Result<(), String> {
        Dev::write_at(self, off, buf)
    }
}

/// `len` bytes read from `d` at byte offset `off`, through an aligned buffer.
pub fn read_sector(d: &Disk, off: u64, len: u64) -> Result<Vec<u8>, String> {
    let mut b = AlignedBuf::new(len as usize);
    Dev::read_at(d, off, b.as_mut())?;
    Ok(b.as_mut().to_vec())
}

/// `data` written at `off`; the aligned copy is what FILE_FLAG_NO_BUFFERING needs.
pub fn write_aligned(d: &Disk, off: u64, data: &[u8]) -> Result<(), String> {
    let mut b = AlignedBuf::new(data.len());
    b.as_mut().copy_from_slice(data);
    Dev::write_at(d, off, b.as_mut())
}

/// The first `len` bytes of any clone::ReadAt (a disk or a VSS snapshot device).
pub fn read_start(r: &dyn partmove::clone::ReadAt, len: u64) -> Result<Vec<u8>, String> {
    let mut b = AlignedBuf::new(len as usize);
    r.read_at(0, b.as_mut())?;
    Ok(b.as_mut().to_vec())
}

/// The boot sectors of an NTFS volume that moved (the first sector, and the backup at the
/// volume's end) still carry the source's start in "hidden sectors"; point them at the new one.
pub fn fix_hidden_sectors(dst: &Disk, e: &partmove::gpt::Entry, ss: u64) -> Result<(), String> {
    use partmove::{clone::NtfsGeom, layout};
    let start = e.first_lba * ss;
    let Some(geom) = NtfsGeom::parse(&read_sector(dst, start, ss)?) else { return Ok(()) };
    let mut at = vec![start, e.last_lba * ss];
    let backup = start + geom.total_sectors * geom.bytes_per_sector;
    if backup.is_multiple_of(ss) && backup < e.last_lba * ss {
        at.push(backup);
    }
    for off in at {
        let mut s = read_sector(dst, off, ss)?;
        if layout::set_hidden_sectors(&mut s, e.first_lba) {
            write_aligned(dst, off, &s)?;
            if read_sector(dst, off, ss)? != s {
                return Err(format!("verify failed: boot sector at target offset {off}"));
            }
        }
    }
    Ok(())
}

/// (name, runs, zero on target)
pub type UnstableFile = (String, Vec<(u64, u64)>, bool);

/// Files whose clusters a VSS snapshot does not freeze, so two reads through the snapshot can
/// differ: VSS does not copy-on-write its own store (System Volume Information\
/// *{3808876b-c176-4e48-b7ae-04046e6cc752}, which may also hold other volumes' stores), and
/// Windows does not preserve paging-file contents in snapshots. None of them is copied. The VSS
/// store and hiberfil.sys are zeroed on the target (no stale shadow copies, no stale resume
/// image); the paging files are left as they are (Windows never reads old contents back).
/// Returns (name, runs, zero on target).
pub fn unstable_files(dev: &str) -> Result<Vec<UnstableFile>, String> {
    const VSS_STORE: &str = "{3808876b-c176-4e48-b7ae-04046e6cc752}";
    let mut names: Vec<(String, bool)> =
        vec![("pagefile.sys".into(), false), ("swapfile.sys".into(), false), ("hiberfil.sys".into(), true)];
    let svi = format!("{dev}\\System Volume Information");
    match std::fs::read_dir(&svi) {
        Ok(dir) => {
            for f in dir {
                let f = f.map_err(|e| format!("{svi}: {e}"))?.file_name().to_string_lossy().to_string();
                if f.to_ascii_lowercase().ends_with(VSS_STORE) {
                    names.push((format!("System Volume Information\\{f}"), true));
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("{svi}: {e} (needs an elevated prompt, for SeBackupPrivilege)")),
    }
    let mut out = Vec::new();
    for (name, zero) in names {
        if let Some(runs) = file_runs(&format!("{dev}\\{name}"))? {
            out.push((name, runs, zero));
        }
    }
    Ok(out)
}

/// The raw-sector access `convert` plans and writes through. The buffers are
/// copied into an AlignedBuf because a FILE_FLAG_NO_BUFFERING handle requires
/// sector-aligned memory; every call is a separate WRITE_THROUGH write, so the
/// crash-safe order convert::Plan prescribes is durable step by step.
impl partmove::convert::Sectors for Disk {
    fn sector_size(&self) -> u64 {
        self.sector_size as u64
    }

    fn total_lba(&self) -> u64 {
        self.size / self.sector_size as u64
    }

    fn read_at(&self, lba: u64, buf: &mut [u8]) -> Result<(), String> {
        let mut a = AlignedBuf::new(buf.len());
        Dev::read_at(self, lba * self.sector_size as u64, &mut a.as_mut()[..buf.len()])?;
        buf.copy_from_slice(&a.as_mut()[..buf.len()]);
        Ok(())
    }

    fn write_at(&self, lba: u64, buf: &[u8]) -> Result<(), String> {
        let mut a = AlignedBuf::new(buf.len());
        a.as_mut()[..buf.len()].copy_from_slice(buf);
        Dev::write_at(self, lba * self.sector_size as u64, &a.as_mut()[..buf.len()])
    }
}

impl Disk {
    pub fn refresh(&self) {
        let _ = self.h.ioctl(IOCTL_DISK_UPDATE_PROPERTIES, &[], &mut []);
    }
}

/// A new GPT partition as `create` writes it.
pub struct NewPart {
    /// 1-based GPT slot
    pub number: u32,
    /// byte offset
    pub start: u64,
    /// bytes
    pub length: u64,
    pub ptype: Guid,
    /// the partition's unique id, minted when the plan was made (the plan text and the
    /// JSON event show exactly the entry that is written)
    pub id: Guid,
    /// GPT attributes
    pub attrs: u64,
}

impl Disk {
    /// Fill GPT slot `p.number` with a new partition, through the same whole-table
    /// SET_DRIVE_LAYOUT_EX write as `set_part` (every entry marked rewrite, the target
    /// slot filled in), then re-read the table to prove the entry landed.
    pub fn create_partition(&self, p: &NewPart) -> Result<(), String> {
        let (mut buf, got) = self.raw_layout()?;
        let count = {
            let (head, entries) = Self::split_layout(&mut buf, got);
            let count = head.map(|h| h.count).unwrap_or(0);
            if count > entries.len() {
                return Err("layout holds more partitions than the buffer".into());
            }
            for e in entries.iter_mut() {
                e.RewritePartition = 1;
            }
            count
        };
        let slot = p.number as usize;
        let max = (LAYOUT_BUF - HEAD) / ENTRY;
        if slot == 0 || slot > max {
            return Err(format!("GPT slot {slot} is out of range"));
        }
        // the layout array is not indexed by slot: Windows reports the used entries
        // packed (a deleted #2 leaves [#1, #3]), so the new entry takes the first
        // empty element, or one appended after the last
        let idx = {
            let (_, entries) = Self::split_layout(&mut buf, got);
            let entries = &entries[..count];
            if entries.iter().any(|e| e.PartitionLength != 0 && e.PartitionNumber as usize == slot) {
                return Err(format!("GPT slot {slot} is in use"));
            }
            entries.iter().position(|e| e.PartitionLength == 0)
        };
        let idx = match idx {
            Some(i) => i,
            None => {
                if count >= max {
                    return Err("the layout buffer has no room for another entry".into());
                }
                let b = buf.as_mut_ptr() as *mut u8;
                unsafe {
                    std::ptr::write_bytes(b.add(HEAD + count * ENTRY), 0, ENTRY);
                    std::ptr::write_unaligned(b.add(4) as *mut u32, (count + 1) as u32);
                }
                count
            }
        };
        let n = count.max(idx + 1);
        let entries =
            unsafe { std::slice::from_raw_parts_mut((buf.as_mut_ptr() as *mut u8).add(HEAD) as *mut PARTITION_INFORMATION_EX, n) };
        let e = &mut entries[idx];
        *e = unsafe { std::mem::zeroed() };
        e.PartitionStyle = PARTITION_STYLE_GPT;
        e.StartingOffset = p.start as i64;
        e.PartitionLength = p.length as i64;
        e.PartitionNumber = p.number;
        e.RewritePartition = 1;
        let g = unsafe { &mut e.Anonymous.Gpt };
        g.PartitionType = guid_to_win(p.ptype);
        g.PartitionId = guid_to_win(p.id);
        g.Attributes = p.attrs;
        let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const u8, HEAD + n * ENTRY) };
        self.h.ioctl(IOCTL_DISK_SET_DRIVE_LAYOUT_EX, bytes, &mut [])?;
        if unsafe { FlushFileBuffers(self.h.0) } == 0 {
            return Err(last_err("flush after layout change"));
        }
        let _ = self.h.ioctl(IOCTL_DISK_UPDATE_PROPERTIES, &[], &mut []);
        let (mut buf, got) = self.raw_layout()?;
        let (_, entries) = Self::split_layout(&mut buf, got);
        let e = entries
            .iter()
            .find(|e| e.PartitionLength > 0 && guid_from_win(unsafe { &e.Anonymous.Gpt.PartitionId }) == p.id)
            .ok_or("new partition vanished from the table after layout update")?;
        if e.StartingOffset as u64 != p.start
            || e.PartitionLength as u64 != p.length
            || guid_from_win(unsafe { &e.Anonymous.Gpt.PartitionType }) != p.ptype
        {
            return Err("layout update did not stick".into());
        }
        Ok(())
    }

    /// Free the GPT slot holding partition `id`: its entry goes back in the table write
    /// with a zeroed body (PartitionLength 0 clears it). The volume on it must already
    /// be locked and dismounted (`lock_volume`) or the layout write is refused.
    pub fn delete_partition(&self, id: &Guid) -> Result<(), String> {
        let (mut buf, got) = self.raw_layout()?;
        let (head, entries) = Self::split_layout(&mut buf, got);
        let count = head.map(|h| h.count).unwrap_or(0);
        if count > entries.len() {
            return Err("layout holds more partitions than the buffer".into());
        }
        let mut found = false;
        for e in entries.iter_mut() {
            e.RewritePartition = 1;
            if e.PartitionLength > 0 && guid_from_win(unsafe { &e.Anonymous.Gpt.PartitionId }) == *id {
                // an entry is deleted by rewriting it as an empty one: zero it, keep the
                // slot's style/number coherent, and put the rewrite flag back — without
                // it the ioctl keeps the on-disk entry and the delete silently no-ops
                let number = e.PartitionNumber;
                *e = unsafe { std::mem::zeroed() };
                e.PartitionStyle = PARTITION_STYLE_GPT;
                e.PartitionNumber = number;
                e.RewritePartition = 1;
                found = true;
            }
        }
        if !found {
            return Err(format!("partition {id} not in layout"));
        }
        let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const u8, HEAD + count * ENTRY) };
        self.h.ioctl(IOCTL_DISK_SET_DRIVE_LAYOUT_EX, bytes, &mut [])?;
        if unsafe { FlushFileBuffers(self.h.0) } == 0 {
            return Err(last_err("flush after layout change"));
        }
        let _ = self.h.ioctl(IOCTL_DISK_UPDATE_PROPERTIES, &[], &mut []);
        let (mut buf, got) = self.raw_layout()?;
        let (_, entries) = Self::split_layout(&mut buf, got);
        if entries.iter().any(|e| guid_from_win(unsafe { &e.Anonymous.Gpt.PartitionId }) == *id) {
            return Err("partition is still in the table after the delete".into());
        }
        Ok(())
    }
}

impl Disk {
    /// Partition style and the types of the (non-empty) partitions, as Windows reports them.
    fn kinds(style: u32, entries: &[PARTITION_INFORMATION_EX]) -> (Style, Vec<PartType>) {
        let style = match style as i32 {
            PARTITION_STYLE_GPT => Style::Gpt,
            PARTITION_STYLE_MBR => Style::Mbr,
            _ => Style::Raw,
        };
        let types = entries
            .iter()
            .filter(|e| e.PartitionLength > 0)
            .filter_map(|e| match style {
                Style::Gpt => Some(PartType::Gpt(guid_from_win(unsafe { &e.Anonymous.Gpt.PartitionType }))),
                Style::Mbr => Some(PartType::Mbr(unsafe { e.Anonymous.Mbr.PartitionType })),
                Style::Raw => None,
            })
            .collect();
        (style, types)
    }

    /// Refuse a source disk the tools do not support (MBR, dynamic, Storage Spaces).
    pub fn check_source(&self) -> Result<(), String> {
        self.raw_layout().map(|_| ())
    }

    /// Refuse a dynamic disk or Storage Spaces pool member as the clone target.
    pub fn check_target(&self) -> Result<(), String> {
        let (mut buf, got) = self.layout_raw()?;
        let (head, entries) = Self::split_layout(&mut buf, got);
        let h = head.ok_or("short drive layout")?;
        support::check_target(self.number, &Self::kinds(h.style, entries).1)
    }
}

/// Clear a file's hidden / system / read-only attributes (FILE_ATTRIBUTE_NORMAL).
pub fn set_normal_attributes(path: &Path) -> Result<(), String> {
    use windows_sys::Win32::Storage::FileSystem::{SetFileAttributesW, FILE_ATTRIBUTE_NORMAL};
    let p = wide(&path.display().to_string());
    if unsafe { SetFileAttributesW(p.as_ptr(), FILE_ATTRIBUTE_NORMAL) } == 0 {
        return Err(last_err(&format!("attributes of {}", path.display())));
    }
    Ok(())
}

/// Rename like `std::fs::rename`, but durable: MOVEFILE_WRITE_THROUGH makes the rename
/// itself reach the disk before returning. A plain rename can be lost to a power failure
/// (directory metadata is only cached), which would roll a journal back to an older state.
pub fn rename_durable(from: &Path, to: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    let w = |p: &Path| p.as_os_str().encode_wide().chain(Some(0)).collect::<Vec<u16>>();
    let (f, t) = (w(from), w(to));
    if unsafe { MoveFileExW(f.as_ptr(), t.as_ptr(), MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH) } == 0 {
        return Err(last_err(&format!("rename {}", from.display())));
    }
    // MOVEFILE_WRITE_THROUGH only waits for a copy+delete move; a same-volume
    // rename leaves the directory entry in the cache. FAT (the ESP that holds a
    // PreOS journal) ignores a flush of a non-root directory, so flush the whole
    // volume: a power cut otherwise rolls the journal back by seconds of chunks,
    // and an overlapping move resumed from there re-reads sources it already
    // overwrote (seen in the PreOS power-loss test)
    flush_volume_of(to)
}

/// FlushFileBuffers on the volume that holds `path` (a drive letter or a
/// folder mount point): every cached file and metadata write of that volume
/// reaches the disk. Needs an elevated process.
pub fn flush_volume_of(path: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    let p: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut root = [0u16; 1024];
    if unsafe { GetVolumePathNameW(p.as_ptr(), root.as_mut_ptr(), root.len() as u32) } == 0 {
        return Err(last_err(&format!("volume of {}", path.display())));
    }
    let mut name = [0u16; 64];
    if unsafe { GetVolumeNameForVolumeMountPointW(root.as_ptr(), name.as_mut_ptr(), name.len() as u32) } == 0 {
        return Err(last_err(&format!("volume name of {}", wide_string(&root))));
    }
    // \\?\Volume{guid}\ names the root directory; without the slash, the volume
    let dev = wide_string(&name);
    let h = Handle::open(dev.trim_end_matches('\\'), true, 0)?;
    if unsafe { FlushFileBuffers(h.0) } == 0 {
        return Err(last_err(&format!("flush {}", wide_string(&root))));
    }
    Ok(())
}

// CTL_CODE(FILE_DEVICE_FILE_SYSTEM, 28, METHOD_NEITHER, FILE_ANY_ACCESS)
const FSCTL_GET_RETRIEVAL_POINTERS: u32 = 0x0009_0073;

/// Clusters of a file as (LCN, count) runs, sparse ranges left out; Ok(None) if it does not
/// exist. Opened with backup semantics, so System Volume Information works once
/// `enable_backup_privilege` has run.
pub fn file_runs(path: &str) -> Result<Option<Vec<(u64, u64)>>, String> {
    let h = unsafe {
        CreateFileW(
            wide(path).as_ptr(),
            FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE {
        return match unsafe { GetLastError() } {
            2 | 3 => Ok(None), // file / path not found
            _ => Err(last_err(&format!("open {path}"))),
        };
    }
    let h = Handle(h);
    let mut runs = Vec::new();
    let mut vcn = 0i64;
    // RETRIEVAL_POINTERS_BUFFER: ExtentCount (u32 + pad), StartingVcn, then (NextVcn, Lcn) pairs
    let mut out = vec![0i64; 2 + 2 * 1024];
    loop {
        let bytes = unsafe { std::slice::from_raw_parts_mut(out.as_mut_ptr() as *mut u8, out.len() * 8) };
        let more = match h.ioctl(FSCTL_GET_RETRIEVAL_POINTERS, &vcn.to_le_bytes(), bytes) {
            Ok(_) => false,
            Err(e) if err_code(&e) == Some(ERROR_MORE_DATA) => true, // continue after the last extent
            // EOF: nothing was written to the buffer this call; the extents so far are complete
            Err(e) if err_code(&e) == Some(ERROR_HANDLE_EOF) => return Ok(Some(runs)),
            Err(e) => return Err(format!("{path}: {e}")),
        };
        let n = out[0] as u32 as usize;
        let mut prev = out[1];
        for i in 0..n {
            let (next, lcn) = (out[2 + 2 * i], out[3 + 2 * i]);
            if lcn >= 0 {
                runs.push((lcn as u64, (next - prev) as u64));
            }
            prev = next;
        }
        if !more || n == 0 {
            return Ok(Some(runs));
        }
        vcn = prev;
    }
}

/// Enable a named privilege the process token holds but has disabled (admins hold
/// SeBackup/SeShutdown this way). Best effort: without it the calls that need it
/// fail with a clear error.
fn enable_privilege(name: &str) {
    use windows_sys::Win32::Security::{
        AdjustTokenPrivileges, LookupPrivilegeValueW, LUID_AND_ATTRIBUTES, SE_PRIVILEGE_ENABLED, TOKEN_ADJUST_PRIVILEGES,
        TOKEN_PRIVILEGES,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut tok = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES, &mut tok) == 0 {
            return;
        }
        let tok = Handle(tok);
        let mut tp = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES { Luid: std::mem::zeroed(), Attributes: SE_PRIVILEGE_ENABLED }],
        };
        if LookupPrivilegeValueW(null(), wide(name).as_ptr(), &mut tp.Privileges[0].Luid) != 0 {
            // AdjustTokenPrivileges reports success even when it assigned nothing;
            // GetLastError distinguishes ERROR_NOT_ALL_ASSIGNED
            let ok = AdjustTokenPrivileges(tok.0, 0, &tp, 0, null_mut(), null_mut());
            let e = GetLastError();
            if ok == 0 || e == ERROR_NOT_ALL_ASSIGNED {
                eprintln!("warning: could not enable {name} (Win32 error {e})");
            }
        }
    }
}

/// Enable SeBackupPrivilege (Administrators hold it, disabled) so files in System Volume
/// Information can be opened. Best effort: without it those opens fail with a clear error.
pub fn enable_backup_privilege() {
    enable_privilege("SeBackupPrivilege");
}

impl Disk {
    /// (device descriptor, adapter bus type) from IOCTL_STORAGE_QUERY_PROPERTY.
    /// Best effort: what the device does not report stays empty/None.
    pub fn storage_props(&self) -> (partmove::confirm::DeviceDescriptor, Option<u32>) {
        use partmove::confirm::{self, DeviceDescriptor};
        use windows_sys::Win32::System::Ioctl::{
            PropertyStandardQuery, StorageAdapterProperty, StorageDeviceProperty, IOCTL_STORAGE_QUERY_PROPERTY,
            STORAGE_PROPERTY_ID, STORAGE_PROPERTY_QUERY,
        };
        let query = |id: STORAGE_PROPERTY_ID| -> Option<Vec<u8>> {
            let q = STORAGE_PROPERTY_QUERY { PropertyId: id, QueryType: PropertyStandardQuery, AdditionalParameters: [0] };
            let input = unsafe { std::slice::from_raw_parts(&q as *const _ as *const u8, std::mem::size_of_val(&q)) };
            let mut out = vec![0u8; 4096];
            let n = self.h.ioctl(IOCTL_STORAGE_QUERY_PROPERTY, input, &mut out).ok()?;
            out.truncate(n);
            Some(out)
        };
        let dev = query(StorageDeviceProperty).and_then(|b| DeviceDescriptor::parse(&b)).unwrap_or_default();
        let adapter = query(StorageAdapterProperty).and_then(|b| confirm::adapter_bus_type(&b));
        (dev, adapter)
    }

    /// BytesPerPhysicalSector of the device (STORAGE_ACCESS_ALIGNMENT_DESCRIPTOR), when
    /// reported — the physical sector size, which can differ from `sector_size`.
    pub fn physical_sector_size(&self) -> Option<u32> {
        use windows_sys::Win32::System::Ioctl::{
            PropertyStandardQuery, StorageAccessAlignmentProperty, IOCTL_STORAGE_QUERY_PROPERTY, STORAGE_PROPERTY_QUERY,
        };
        let q = STORAGE_PROPERTY_QUERY {
            PropertyId: StorageAccessAlignmentProperty,
            QueryType: PropertyStandardQuery,
            AdditionalParameters: [0],
        };
        let input = unsafe { std::slice::from_raw_parts(&q as *const _ as *const u8, std::mem::size_of_val(&q)) };
        let mut out = vec![0u8; 64];
        let n = self.h.ioctl(IOCTL_STORAGE_QUERY_PROPERTY, input, &mut out).ok()?;
        out.truncate(n);
        if out.len() < 24 {
            return None;
        }
        Some(u32::from_le_bytes(out[20..24].try_into().unwrap()))
    }

    /// TrimEnabled of the device (StorageDeviceTrimProperty -> DEVICE_TRIM_DESCRIPTOR);
    /// None when the device does not answer the query. `wipe --trim` reports rather
    /// than aborts on a None/false.
    pub fn trim_supported(&self) -> Option<bool> {
        use windows_sys::Win32::System::Ioctl::{
            PropertyStandardQuery, StorageDeviceTrimProperty, IOCTL_STORAGE_QUERY_PROPERTY, STORAGE_PROPERTY_QUERY,
        };
        let q = STORAGE_PROPERTY_QUERY {
            PropertyId: StorageDeviceTrimProperty,
            QueryType: PropertyStandardQuery,
            AdditionalParameters: [0],
        };
        let input = unsafe { std::slice::from_raw_parts(&q as *const _ as *const u8, std::mem::size_of_val(&q)) };
        let mut out = vec![0u8; std::mem::size_of::<windows_sys::Win32::System::Ioctl::DEVICE_TRIM_DESCRIPTOR>()];
        let n = self.h.ioctl(IOCTL_STORAGE_QUERY_PROPERTY, input, &mut out).ok()?;
        if n < 9 {
            return None;
        }
        // Version, Size, then the BOOLEAN flag
        Some(out[8] != 0)
    }

    /// DeviceDsmAction_Trim over [off, off+len) on the disk handle (disk-level DSM —
    /// a volume handle would scope the ranges differently). The input is
    /// DEVICE_DATA_MANAGEMENT_SET_ACTION + one DEVICE_DATA_SET_RANGE, declared by
    /// hand because windows-sys carries the ioctl but not the header.
    pub fn trim(&self, off: u64, len: u64) -> Result<(), String> {
        use windows_sys::Win32::System::Ioctl::{DEVICE_DATA_SET_RANGE, IOCTL_STORAGE_MANAGE_DATA_SET_ATTRIBUTES};
        // ntddstor.h DEVICE_DATA_MANAGEMENT_SET_ACTION: the ranges' byte offset is
        // measured from the start of the whole input buffer
        #[repr(C)]
        struct DsmInput {
            size: u32,
            action: u32,
            flags: u32,
            param_off: u32,
            param_len: u32,
            ranges_off: u32,
            ranges_len: u32,
        }
        const DEVICE_DSM_ACTION_TRIM: u32 = 1;
        const HDR: usize = std::mem::size_of::<DsmInput>();
        // Size is the header's own size (28); the range array must sit 8-byte
        // aligned after it, or the storage stack rejects the request
        const RANGES: usize = HDR.next_multiple_of(8);
        const RLEN: usize = std::mem::size_of::<DEVICE_DATA_SET_RANGE>();
        let h = DsmInput {
            size: HDR as u32,
            action: DEVICE_DSM_ACTION_TRIM,
            flags: 0,
            param_off: 0,
            param_len: 0,
            ranges_off: RANGES as u32,
            ranges_len: RLEN as u32,
        };
        let r = DEVICE_DATA_SET_RANGE { StartingOffset: off as i64, LengthInBytes: len };
        let mut input = [0u8; RANGES + RLEN];
        input[..HDR].copy_from_slice(unsafe { std::slice::from_raw_parts(&h as *const _ as *const u8, HDR) });
        input[RANGES..].copy_from_slice(unsafe { std::slice::from_raw_parts(&r as *const _ as *const u8, RLEN) });
        self.h.ioctl(IOCTL_STORAGE_MANAGE_DATA_SET_ATTRIBUTES, &input, &mut [])?;
        Ok(())
    }

    /// Who this disk is and what is on it, for the confirmation before a write and the run log.
    /// Best effort: what cannot be read stays empty (with no serial, the prompt asks for the
    /// size instead).
    pub fn identity(&self) -> partmove::confirm::DiskIdentity {
        use partmove::confirm::{self, DiskIdentity, PartSummary};
        use windows_sys::Win32::System::Ioctl::{PARTITION_STYLE_MBR, PARTITION_STYLE_RAW};
        let (dev, adapter) = self.storage_props();

        // not raw_layout(): that refuses MBR, and a clone target may be MBR or blank
        let (style, parts, disk_guid) = match self.layout_raw() {
            Err(e) => (format!("layout unreadable ({e})"), Vec::new(), None),
            Ok((mut buf, got)) => {
                let (head, entries) = Self::split_layout(&mut buf, got);
                let style = head.map_or(PARTITION_STYLE_RAW, |h| h.style as i32);
                let parts = entries
                    .iter()
                    .filter(|e| e.PartitionLength > 0)
                    .map(|e| {
                        let kind = if style == PARTITION_STYLE_MBR {
                            format!("mbr {:#04x}", unsafe { e.Anonymous.Mbr.PartitionType })
                        } else {
                            let t = guid_from_win(unsafe { &e.Anonymous.Gpt.PartitionType });
                            match t.type_name() {
                                "other" => t.to_string(),
                                name => name.to_string(),
                            }
                        };
                        let start = e.StartingOffset as u64;
                        PartSummary {
                            number: e.PartitionNumber,
                            start,
                            length: e.PartitionLength as u64,
                            kind,
                            id: (style != PARTITION_STYLE_MBR && style != PARTITION_STYLE_RAW)
                                .then(|| guid_from_win(unsafe { &e.Anonymous.Gpt.PartitionId })),
                            mount: volume_label_for(self.number, start).unwrap_or_default(),
                        }
                    })
                    .collect();
                let name = match style {
                    PARTITION_STYLE_MBR => "MBR",
                    PARTITION_STYLE_RAW => "RAW (no partition table)",
                    _ => "GPT",
                };
                (name.to_string(), parts, head.filter(|h| h.style as i32 == windows_sys::Win32::System::Ioctl::PARTITION_STYLE_GPT).map(|h| h.disk_guid))
            }
        };
        DiskIdentity {
            number: self.number,
            vendor: dev.vendor,
            product: dev.product,
            revision: dev.revision,
            serial: dev.serial,
            size: self.size,
            bus: confirm::bus_label(dev.bus_type, adapter),
            removable: dev.removable,
            system: system_disk().ok() == Some(self.number),
            style,
            parts,
            bus_type: dev.bus_type,
            adapter_bus_type: adapter,
            disk_guid,
        }
    }
}

/// Run a PowerShell one-liner (pwsh first, Windows PowerShell fallback) and return
/// trimmed stdout; stderr on failure. How the tools delegate NTFS-aware work
/// (Resize-Partition, supported-size queries) to Windows itself.
pub fn powershell(script: &str) -> Result<String, String> {
    powershell_within(script, None)
}

/// `diskpart /s` needs an absolute script path, so it goes to the temp dir
/// (writable in WinPE's ramdisk too). One hour: a big shrink's file moves can
/// take a while, but not forever.
const DISKPART: std::time::Duration = std::time::Duration::from_secs(3600);

/// `diskpart /s <script>` — no longer used by PreOS: the image's NTFS shrink
/// and extend run on direct IOCTLs (a shrink happens online on the host while
/// the queue is reserved; an extend is `set_part_length` + `extend_volume`),
/// after diskpart's shrink was seen to fail inside the WinRE-derived image
/// with no diagnosable output (#86). Kept for the diagnostics callers may
/// still need; its error keeps the exit code and the tail of BOTH streams —
/// diskpart writes its real errors to stdout, so picking only stderr loses
/// exactly what mattered.
pub fn diskpart(lines: &[String]) -> Result<String, String> {
    use std::process::Command;
    let script = std::env::temp_dir().join("partmove-diskpart.txt");
    std::fs::write(&script, lines.join("\r\n") + "\r\n").map_err(|e| format!("{}: {e}", script.display()))?;
    match partmove::deadline::output(Command::new("diskpart").arg("/s").arg(&script), Some(DISKPART)) {
        Ok(o) if o.status.success() => Ok(format!("{}{}", oem_text(&o.stdout), oem_text(&o.stderr))),
        Ok(o) => {
            let tail = |s: &str| s.trim_end().lines().rev().take(20).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n");
            Err(format!(
                "diskpart (exit {}):\nstdout:\n{}\nstderr:\n{}",
                o.status.code().map_or_else(|| "?".into(), |c| c.to_string()),
                tail(&oem_text(&o.stdout)),
                tail(&oem_text(&o.stderr)),
            ))
        }
        Err(e) => Err(format!("diskpart: {e}")),
    }
}

/// `powershell`, killed after `limit` (a query, not long work like Resize-Partition).
pub fn powershell_within(script: &str, limit: Option<std::time::Duration>) -> Result<String, String> {
    use std::process::Command;
    let mut last = String::new();
    for exe in ["pwsh", "powershell"] {
        match partmove::deadline::output(Command::new(exe).args(["-NoProfile", "-NonInteractive", "-Command", script]), limit) {
            Ok(o) if o.status.success() => return Ok(String::from_utf8_lossy(&o.stdout).trim().to_string()),
            Ok(o) => return Err(format!("{exe}: {}", String::from_utf8_lossy(&o.stderr).trim())),
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => return Err(e.to_string()),
            Err(e) => last = format!("{exe}: {e}"),
        }
    }
    Err(last)
}

/// bcdedit and reg answer in well under a second; a minute means they are stuck
const QUICK_TOOL: std::time::Duration = std::time::Duration::from_secs(60);
/// reagentc /enable copies winre.wim around; give it time, but not forever
const REAGENTC: std::time::Duration = std::time::Duration::from_secs(600);
/// mounting the ESP to a folder (Add-/Remove-PartitionAccessPath)
const MOUNT: std::time::Duration = std::time::Duration::from_secs(120);

const MEMORY_MANAGEMENT: &str = "HKLM:\\SYSTEM\\CurrentControlSet\\Control\\Session Manager\\Memory Management";

/// The pagefiles the running Windows uses now (Win32_PageFileUsage paths) and the
/// PagingFiles registry entries it will use after the next boot. The two differ
/// after the setting was changed and before the reboot; src/pagefile.rs reads them.
pub fn pagefile_state() -> Result<(Vec<String>, Vec<String>), String> {
    let out = powershell(&format!(
        "$ErrorActionPreference = 'Stop'; \
         Get-CimInstance Win32_PageFileUsage | ForEach-Object {{ 'U|' + $_.Name }}; \
         @((Get-ItemProperty '{MEMORY_MANAGEMENT}').PagingFiles) | ForEach-Object {{ 'R|' + $_ }}"
    ))?;
    let (mut active, mut configured) = (Vec::new(), Vec::new());
    for l in out.lines() {
        if let Some(p) = l.strip_prefix("U|") {
            active.push(p.trim().to_string());
        } else if let Some(e) = l.strip_prefix("R|")
            && !e.trim().is_empty() {
                configured.push(e.trim().to_string());
            }
    }
    Ok((active, configured))
}

/// The pagefiles in use with their allocated size in MB (Win32_PageFileUsage).
pub fn pagefile_usage() -> Result<Vec<(String, u64)>, String> {
    let out = powershell(
        "$ErrorActionPreference = 'Stop'; \
         Get-CimInstance Win32_PageFileUsage | ForEach-Object { $_.Name + '|' + $_.AllocatedBaseSize }",
    )?;
    out.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let (p, mb) = l.trim().rsplit_once('|').ok_or_else(|| format!("unexpected Win32_PageFileUsage line {l:?}"))?;
            Ok((p.to_string(), mb.parse().map_err(|_| format!("unexpected pagefile size {mb:?}"))?))
        })
        .collect()
}

/// Replace the PagingFiles registry value (REG_MULTI_SZ). Takes effect at the next
/// boot; the pagefile in use stays open until then.
pub fn set_paging_files(entries: &[String]) -> Result<(), String> {
    if entries.is_empty() {
        return Err("refusing to write an empty PagingFiles list".into());
    }
    // single-quoted PowerShell literals: only ' needs escaping
    let list: Vec<String> = entries.iter().map(|e| format!("'{}'", e.replace('\'', "''"))).collect();
    powershell(&format!(
        "$ErrorActionPreference = 'Stop'; \
         Set-ItemProperty -LiteralPath '{MEMORY_MANAGEMENT}' -Name PagingFiles -Type MultiString -Value @({})",
        list.join(", ")
    ))
    .map(|_| ())
}

/// The running Windows' drive letter (`C:`), from %SystemDrive%.
pub fn system_drive() -> Result<String, String> {
    let v = std::env::var("SystemDrive").map_err(|_| "%SystemDrive% is not set".to_string())?;
    partmove::pagefile::parse_letter(&v).ok_or_else(|| format!("%SystemDrive% is {v:?}, not a drive letter"))
}

/// Does `<letter>\<name>` exist? For pagefile.sys / hiberfil.sys / swapfile.sys at
/// a volume root — evidence even where the WMI and registry queries cannot see it
/// (another Windows' files on a data volume).
pub fn root_file_exists(letter: &str, name: &str) -> bool {
    Path::new(&format!("{letter}\\{name}")).exists()
}

/// The byte length of `<letter>\<name>` (attributes only — a file open elsewhere
/// still answers). None when absent or unreadable.
pub fn root_file_len(letter: &str, name: &str) -> Option<u64> {
    std::fs::metadata(format!("{letter}\\{name}")).ok().map(|m| m.len())
}

/// Is `<letter>:\hiberfil.sys` a real hibernation image (preos::hiber_image)?
/// Ok(None) when the file is absent; Err when it exists but cannot be read — a
/// moved partition with an unreadable hiberfil cannot be called safe.
pub fn hibernation_active(letter: &str) -> Result<Option<bool>, String> {
    Ok(hiberfil_header(letter)?.map(|sig| partmove::preos::hiber_image(&sig)))
}

/// The first 4 bytes of `<letter>:\hiberfil.sys` (the PO_MEMORY_IMAGE
/// signature); Ok(None) when there is no such file.
pub fn hiberfil_header(letter: &str) -> Result<Option<[u8; 4]>, String> {
    let path = format!("{letter}\\hiberfil.sys");
    if !Path::new(&path).exists() {
        return Ok(None);
    }
    let h = unsafe {
        CreateFileW(
            wide(&path).as_ptr(),
            GENERIC_READ,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE {
        return Err(last_err(&format!("open {path}")));
    }
    let h = Handle(h);
    let mut b = [0u8; 4];
    let mut n = 0u32;
    if unsafe { ReadFile(h.0, b.as_mut_ptr(), 4, &mut n, null_mut()) } == 0 {
        return Err(last_err(&format!("read {path}")));
    }
    // a file shorter than the signature holds no image: the zeros stay
    Ok(Some(b))
}

/// CallNtPowerInformation(SystemReserveHiberFile, reserve) — the documented
/// API behind `powercfg /hibernate on|off`: with `reserve` false it deletes
/// hiberfil.sys on the system drive and disables hibernation + fast startup;
/// with true it recreates the file. Used instead of spawning powercfg: the
/// tool already runs elevated, and a documented call has a checkable return
/// code instead of a localized message. Needs SE_SHUTDOWN_NAME, enabled first.
/// Effective immediately — no reboot.
pub fn hibernation_reserve(reserve: bool) -> Result<(), String> {
    use windows_sys::Win32::System::Power::{CallNtPowerInformation, SystemReserveHiberFile};
    enable_privilege("SeShutdownPrivilege");
    let mut on = u8::from(reserve);
    let st = unsafe {
        CallNtPowerInformation(SystemReserveHiberFile, &mut on as *mut u8 as *mut _, 1, null_mut(), 0)
    };
    // NTSTATUS: 0 STATUS_SUCCESS; negatives are failures (e.g. 0xC0000061
    // STATUS_PRIVILEGE_NOT_HELD when not elevated)
    if st != 0 {
        return Err(format!("CallNtPowerInformation(SystemReserveHiberFile, {reserve}) failed: NTSTATUS {st:#010x}"));
    }
    Ok(())
}

/// (SizeMin, SizeMax) of Get-PartitionSupportedSize: how far Windows can shrink
/// this partition's filesystem (immovable files included). Err when the volume
/// cannot be shrunk at all (no NTFS, or no volume).
pub fn partition_supported_size(disk: u32, part: u32) -> Result<(u64, u64), String> {
    let out = powershell(&format!(
        "$p = Get-PartitionSupportedSize -DiskNumber {disk} -PartitionNumber {part} -ErrorAction Stop; \
         \"{{0}} {{1}}\" -f [uint64]$p.SizeMin,[uint64]$p.SizeMax"
    ))?;
    let mut it = out.split_whitespace();
    let min = it.next().and_then(|v| v.parse::<u64>().ok());
    let max = it.next().and_then(|v| v.parse::<u64>().ok());
    match (min, max) {
        (Some(min), Some(max)) => Ok((min, max)),
        _ => Err(format!("Get-PartitionSupportedSize returned {out:?}")),
    }
}

/// Resize-Partition `part` to exactly `new_len` bytes (NTFS included).
pub fn resize_partition(disk: u32, part: u32, new_len: u64) -> Result<(), String> {
    powershell(&format!(
        "Resize-Partition -DiskNumber {disk} -PartitionNumber {part} -Size {new_len} -ErrorAction Stop | Out-Null"
    ))
    .map(|_| ())
}

// CTL_CODE(FILE_DEVICE_FILE_SYSTEM, 15, BUFFERED, ANY_ACCESS)
const FSCTL_EXTEND_VOLUME: u32 = 0x0009_00F0;
// CTL_CODE(FILE_DEVICE_FILE_SYSTEM, 25, BUFFERED, ANY_ACCESS)
const FSCTL_GET_NTFS_VOLUME_DATA: u32 = 0x0009_0064;

/// The mounted NTFS's own size in bytes (NumberSectors * BytesPerSector from
/// FSCTL_GET_NTFS_VOLUME_DATA), or None when the volume is not a mounted NTFS.
/// Diagnostics only: tells a stale pre-write mount from the restored image's fs.
fn ntfs_mounted_size(dev: &str) -> Option<u64> {
    let h = Handle::open(dev, false, 0).ok()?;
    // NTFS_VOLUME_DATA_BUFFER: NumberSectors @8, BytesPerSector @40 (u32)
    let mut buf = [0u8; 96];
    h.ioctl(FSCTL_GET_NTFS_VOLUME_DATA, &[], &mut buf).ok()?;
    let sectors = u64::from_le_bytes(buf[8..16].try_into().ok()?);
    let bps = u32::from_le_bytes(buf[40..44].try_into().ok()?);
    Some(sectors * bps as u64)
}

/// A mounted NTFS's (total, free, reserved) clusters from
/// FSCTL_GET_NTFS_VOLUME_DATA. `reserved` (TotalReserved) includes Windows'
/// reserved storage, which NTFS keeps out of every other file's reach: a
/// shrink that leaves less free than it fills the volume for everything else.
pub fn ntfs_cluster_counts(dev: &str) -> Result<NtfsCounts, String> {
    let h = Handle::open(dev, false, 0)?;
    let mut buf = [0u8; 96];
    h.ioctl(FSCTL_GET_NTFS_VOLUME_DATA, &[], &mut buf).map_err(|e| format!("FSCTL_GET_NTFS_VOLUME_DATA {dev}: {e}"))?;
    let at = |o: usize| u64::from_le_bytes(buf[o..o + 8].try_into().unwrap());
    // TotalClusters @16, FreeClusters @24, TotalReserved @32, BytesPerCluster @44
    let cluster = u32::from_le_bytes(buf[44..48].try_into().unwrap()) as u64;
    if cluster == 0 || at(24) > at(16) {
        return Err(format!("FSCTL_GET_NTFS_VOLUME_DATA {dev}: implausible counts"));
    }
    Ok(NtfsCounts { total: at(16), free: at(24), reserved: at(32), cluster })
}

pub struct NtfsCounts {
    pub total: u64,
    pub free: u64,
    pub reserved: u64,
    pub cluster: u64,
}

/// FSCTL_EXTEND_VOLUME: grow a mounted NTFS to `sectors` (what diskpart's
/// `extend filesystem` does). `restore --part` onto a bigger partition lands
/// the filesystem at the image's size; this extends it in place once the
/// volume is mounted again. `dev` is the volume's device path. The docs mark
/// the input buffer unused, but the filesystem driver wants the new volume
/// size in sectors — a NULL buffer comes back ERROR_INVALID_PARAMETER. The
/// filesystem mount lags the volume object's surfacing — retry briefly.
pub fn extend_volume(dev: &str, sectors: u64) -> Result<(), String> {
    let mut last = String::new();
    for _ in 0..40 {
        match Handle::open(dev, true, 0)
            .and_then(|h| h.ioctl(FSCTL_EXTEND_VOLUME, &sectors.to_le_bytes(), &mut []))
        {
            Ok(_) => return Ok(()),
            Err(e) => last = e,
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    let size = ntfs_mounted_size(dev).map(|n| format!(" (mounted fs is {n} bytes)")).unwrap_or_default();
    Err(format!("{last}{size}"))
}

/// Where reagentc says the running Windows' WinRE lives, as (disk, partition
/// number). `reagentc /info` is localized, but the WinRE location line carries a
/// locale-independent \\?\GLOBALROOT\device\harddiskN\partitionM path — absent
/// when WinRE is disabled or unconfigured.
pub fn winre_location() -> Result<Option<(u32, u32)>, String> {
    let out = reagentc(&["/info"])?;
    Ok(find_winre_path(&out))
}

/// `reagentc.exe` with args; stdout on success, the localized output as the error
/// text otherwise.
fn reagentc(args: &[&str]) -> Result<String, String> {
    use std::process::Command;
    match partmove::deadline::output(Command::new("reagentc").args(args), Some(REAGENTC)) {
        Ok(o) if o.status.success() => Ok(format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))),
        Ok(o) => Err(format!("reagentc {}: {}", args.join(" "), String::from_utf8_lossy(&o.stderr).trim())),
        Err(e) => Err(format!("reagentc: {e}")),
    }
}

/// The `harddiskN\partitionM` inside reagentc /info output (any locale, any case).
fn find_winre_path(out: &str) -> Option<(u32, u32)> {
    let l = out.to_ascii_lowercase();
    let mut i = 0;
    while let Some(pos) = l[i..].find("harddisk") {
        let at = i + pos + "harddisk".len();
        let (disk, nd) = take_num(&l[at..]);
        if nd == 0 {
            i = at;
            continue;
        }
        if !l[at + nd..].starts_with("\\partition") {
            i = at;
            continue;
        }
        let pat = at + nd + "\\partition".len();
        let (part, np) = take_num(&l[pat..]);
        if np > 0 {
            return Some((disk, part));
        }
        i = at;
    }
    None
}

/// The folder of the WinRE image on its partition, from `reagentc /info` (the
/// rest of the `...\partitionM\Recovery\WindowsRE` path, original case, no
/// leading backslash); None when no location line is present.
pub fn winre_dir() -> Result<Option<String>, String> {
    Ok(find_winre_dir(&reagentc(&["/info"])?))
}

fn find_winre_dir(out: &str) -> Option<String> {
    for line in out.lines() {
        let l = line.to_ascii_lowercase();
        let Some(h) = l.find("harddisk") else { continue };
        let Some(p) = l[h..].find("\\partition") else { continue };
        let at = h + p + "\\partition".len();
        let (_, n) = take_num(&l[at..]);
        if n == 0 {
            continue;
        }
        // to_ascii_lowercase keeps byte offsets, so `at + n` indexes `line` too
        let dir = line[at + n..].trim().trim_matches('\\');
        return (!dir.is_empty()).then(|| dir.to_string());
    }
    None
}

fn take_num(s: &str) -> (u32, usize) {
    let n = s.bytes().take_while(|b| b.is_ascii_digit()).count();
    match s[..n].parse::<u32>() {
        Ok(v) if n > 0 => (v, n),
        _ => (0, 0),
    }
}

/// reagentc /disable, or /enable — the latter optionally after re-registering
/// the image at its (possibly moved) home. reagentc records the WinRE location
/// by disk offset, so after the partition moves `/enable` alone cannot find the
/// image ("The Windows RE image was not found"); `/setreimage` pins it to the
/// partition's new `harddiskD\partitionP` location first. Enabling then verifies
/// `/info` reports a location again — anything else and recovery is stranded.
///
/// Where `/disable` leaves the image depends on how WinRE was installed: one that
/// reagentc staged itself (Windows Setup, OEM images) goes back to
/// `%SystemRoot%\System32\Recovery\Winre.wim` and the partition is emptied, so
/// `/setreimage` on the partition fails ("no valid image found"). `/enable` alone
/// cannot be trusted with it either: it searches every recovery partition for an
/// "OEM" WinRE first and stages onto an old one it finds there (seen failing with
/// 0x64e on a disk with a second recovery partition). So the image is copied onto
/// the moved partition here, pinned with `/setreimage`, and the System32 copy is
/// removed only once `/info` shows WinRE enabled on that partition.
pub fn winre_set(enable: bool, at: Option<(u32, u32)>) -> Result<(), String> {
    // alloc::run redoes a WinRE step after a crash between running it and journaling
    // it (spec/Alloc.tla), and reagentc refuses some no-op requests: so a state that
    // /info already shows is a success, not a reagentc call
    let before = winre_location()?;
    if !enable {
        if before.is_some() {
            reagentc(&["/disable"])?;
        }
        return Ok(());
    }
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let local = Path::new(&root).join(r"System32\Recovery\Winre.wim");
    // already enabled at the goal: at most the System32 leftover is still to go
    let done = before.is_some() && (at.is_none() || before == at);
    let (staged, now) = if done {
        (at.is_some(), before)
    } else {
        let staged = match at {
            Some((disk, part)) => {
                if local.is_file() {
                    stage_winre(disk, part, &local)?;
                }
                let path = format!("\\\\?\\GLOBALROOT\\device\\harddisk{disk}\\partition{part}\\Recovery\\WindowsRE");
                reagentc(&["/setreimage", "/path", &path, "/target", &root])?;
                local.is_file()
            }
            None => false,
        };
        reagentc(&["/enable"])?;
        (staged, winre_location()?)
    };
    if now.is_none() {
        return Err("reagentc /enable ran but /info still reports no WinRE location".into());
    }
    // the copy in System32 is a leftover only once WinRE runs from the partition
    if staged && now == at && local.is_file() {
        // reagentc leaves it hidden+system, and possibly read-only
        if let Ok(m) = std::fs::metadata(&local) {
            let mut p = m.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            p.set_readonly(false);
            let _ = std::fs::set_permissions(&local, p);
        }
        std::fs::remove_file(&local).map_err(|e| format!("WinRE is enabled, but removing {} failed: {e}", local.display()))?;
    }
    Ok(())
}

/// Copy `wim` to `\Recovery\WindowsRE\Winre.wim` on the (letterless) recovery
/// partition, through a temporary mount folder.
fn stage_winre(disk: u32, part: u32, wim: &Path) -> Result<(), String> {
    let base = std::env::var("ProgramData").unwrap_or_else(|_| r"C:\ProgramData".into());
    let mnt = Path::new(&base).join(r"disk-manage\winre-mnt");
    let q = |p: &Path| p.display().to_string().replace('\'', "''");
    powershell(&format!(
        "$ErrorActionPreference = 'Stop'; \
         $p = Get-Partition -DiskNumber {disk} -PartitionNumber {part}; \
         $m = '{mnt}'; \
         New-Item -ItemType Directory -Force $m | Out-Null; \
         $p | Add-PartitionAccessPath -AccessPath \"$m\\\"; \
         try {{ \
           $wim = Get-Item -Force -LiteralPath '{wim}'; \
           $free = ($p | Get-Volume).SizeRemaining; \
           if ($free -lt $wim.Length + 16MB) {{ throw \"recovery partition #{part} has $free bytes free, Winre.wim needs $($wim.Length)\" }}; \
           $d = Join-Path $m 'Recovery\\WindowsRE'; \
           New-Item -ItemType Directory -Force $d | Out-Null; \
           Copy-Item -LiteralPath $wim.FullName -Destination (Join-Path $d 'Winre.wim') -Force \
         }} finally {{ \
           $p | Remove-PartitionAccessPath -AccessPath \"$m\\\"; \
           Remove-Item -LiteralPath $m \
         }}",
        mnt = q(&mnt),
        wim = q(wim),
    ))
    .map(|_| ())
}

/// Get-Partition's IsSystem (the ESP the running Windows booted from on this disk) and
/// IsBoot (the partition it runs from) — the two flags delete/format refuse on sight.
pub fn partition_flags(disk: u32, part: u32) -> Result<(bool, bool), String> {
    let out = powershell(&format!(
        "$p = Get-Partition -DiskNumber {disk} -PartitionNumber {part} -ErrorAction Stop; \
         \"{{0}} {{1}}\" -f [int]$p.IsSystem,[int]$p.IsBoot"
    ))?;
    let mut it = out.split_whitespace();
    match (it.next(), it.next()) {
        (Some(s), Some(b)) => Ok((s == "1", b == "1")),
        _ => Err(format!("Get-Partition returned {out:?}")),
    }
}

/// `buf` filled from the system CSPRNG (BCryptGenRandom, system-preferred RNG).
pub fn random_bytes(buf: &mut [u8]) -> Result<(), String> {
    use windows_sys::Win32::Security::Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG};
    let st = unsafe { BCryptGenRandom(null_mut(), buf.as_mut_ptr(), buf.len() as u32, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    if st != 0 {
        return Err(format!("BCryptGenRandom failed (NTSTATUS {st:#x})"));
    }
    Ok(())
}

/// A fresh GUID (CoCreateGuid), for a new partition's unique id.
pub fn new_guid() -> Result<Guid, String> {
    use windows_sys::Win32::System::Com::CoCreateGuid;
    let mut g = windows_sys::core::GUID { data1: 0, data2: 0, data3: 0, data4: [0; 8] };
    let r = unsafe { CoCreateGuid(&mut g) };
    if r < 0 {
        return Err(format!("CoCreateGuid failed (HRESULT {r:#x})"));
    }
    Ok(guid_from_win(&g))
}

/// The volume GUID path covering disk/offset once Windows surfaces it; partition arrival
/// after a layout write is asynchronous (PNP), so poll for a while. Ok(None) means no
/// volume appeared — expected for types that get no volume (MSR), so it is not an error.
pub fn wait_volume(disk: u32, start: u64) -> Result<Option<String>, String> {
    for _ in 0..40 {
        if let Some(v) = volume_at(disk, start)? {
            return Ok(Some(v));
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    Ok(None)
}

/// Drive letters not in use anywhere (the GetLogicalDrives bitmask).
pub fn free_letters() -> Vec<char> {
    let used = unsafe { GetLogicalDrives() };
    (b'A'..=b'Z').filter(|c| used & (1 << (c - b'A')) == 0).map(char::from).collect()
}

/// Mount the volume at `dev` (a \\?\Volume{guid} path) on a drive letter. A volume
/// takes one drive letter only (a second is refused with ERROR_DIR_NOT_EMPTY), and
/// automount may already have given a fresh volume one: that letter is taken off first.
pub fn assign_letter(dev: &str, letter: char) -> Result<(), String> {
    let want = format!("{}:", letter.to_ascii_uppercase());
    let held = volume_letters(dev);
    if held.iter().any(|l| l.eq_ignore_ascii_case(&want)) {
        return Ok(());
    }
    for l in held {
        let path = wide(&format!("{l}\\"));
        if unsafe { DeleteVolumeMountPointW(path.as_ptr()) } == 0 {
            return Err(last_err(&format!("remove letter {l} from {dev}")));
        }
    }
    let mount = wide(&format!("{want}\\"));
    let name = wide(&format!("{}\\", dev.trim_end_matches('\\')));
    if unsafe { SetVolumeMountPointW(mount.as_ptr(), name.as_ptr()) } == 0 {
        return Err(last_err(&format!("assign {letter}: to {dev}")));
    }
    Ok(())
}

// ---- PreOS (issue #14): thin wrappers for bcdedit/dism/wpeutil and the
// MiniNT check. Every decision (queue site, WIM staging order, BCD wiring) is
// in the Win32-free core (partmove::preos) and main.rs.

/// bcdedit with args; stdout on success, the output as the error text otherwise.
fn bcdedit(args: &[&str]) -> Result<String, String> {
    use std::process::Command;
    match partmove::deadline::output(Command::new("bcdedit").args(args), Some(QUICK_TOOL)) {
        Ok(o) if o.status.success() => Ok(format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))),
        Ok(o) => Err(format!("bcdedit {}: {}", args.join(" "), String::from_utf8_lossy(&o.stderr).trim())),
        Err(e) => Err(format!("bcdedit: {e}")),
    }
}

/// A `bcdedit /enum` line's value (locale-independent: the field names are fixed).
fn bcd_field(out: &str, name: &str) -> Option<String> {
    out.lines().find_map(|l| l.trim().strip_prefix(name).map(str::trim).filter(|s| !s.is_empty()).map(String::from))
}

/// The {guid} of the running Windows' registered WinRE loader entry
/// ({current}'s recoverysequence); None when WinRE is not configured.
pub fn bcd_winre_entry() -> Result<Option<String>, String> {
    Ok(bcdedit(&["/enum", "{current}"]).ok().and_then(|o| bcd_field(&o, "recoverysequence")))
}

/// (device, osdevice) of a BCD entry — for a ramdisk loader both are
/// `ramdisk=[<locator>]<path>,{options-guid}`.
pub fn bcd_devices(entry: &str) -> Result<(String, String), String> {
    let out = bcdedit(&["/enum", entry])?;
    let dev = bcd_field(&out, "device").ok_or("the WinRE entry has no device")?;
    let os = bcd_field(&out, "osdevice").ok_or("the WinRE entry has no osdevice")?;
    Ok((dev, os))
}

/// `bcdedit /copy {entry} /d <desc>` -> the new entry's {guid}.
pub fn bcd_copy(entry: &str, desc: &str) -> Result<String, String> {
    let out = bcdedit(&["/copy", entry, "/d", desc])?;
    out.rsplit_once('{')
        .and_then(|(_, rest)| rest.find('}').map(|i| format!("{{{}}}", &rest[..i])))
        .ok_or_else(|| format!("bcdedit /copy reported no new entry: {out}"))
}

pub fn bcd_set(entry: &str, key: &str, value: &str) -> Result<(), String> {
    bcdedit(&["/set", entry, key, value]).map(|_| ())
}

/// `bcdedit /bootsequence {entry}`: boots `entry` on the next restart only
/// (the firmware consumes it — a failed boot always returns to {default}).
pub fn bcd_arm(entry: &str) -> Result<(), String> {
    bcdedit(&["/bootsequence", entry]).map(|_| ())
}

/// The {guid} of the entry this boot came from — only when that entry is ours
/// (`desc`): `preos-run` from the WinPE media or any other boot gets an error.
pub fn bcd_self_entry(desc: &str) -> Result<String, String> {
    let out = bcdedit(&["/enum", "{current}", "/v"])?;
    let id = bcd_field(&out, "identifier").ok_or("no {current} boot entry")?;
    if bcd_field(&out, "description").as_deref() != Some(desc) {
        return Err(format!("this boot ({id}) is not the staged PreOS entry"));
    }
    Ok(id)
}

/// Inside the staged image: arm the entry this boot came from for the next
/// restart too, so the media or any other boot never writes a one-shot.
/// Returns its {guid}.
pub fn bcd_arm_self(desc: &str) -> Result<String, String> {
    let id = bcd_self_entry(desc)?;
    bcd_arm(&id)?;
    Ok(id)
}

/// Remove the one-shot boot: {bootmgr}'s bootsequence value is deleted
/// ({default} itself is never touched).
pub fn bcd_disarm() -> Result<(), String> {
    bcdedit(&["/deletevalue", "{bootmgr}", "bootsequence"]).map(|_| ())
}

/// {bootmgr}'s default entry as a raw `{guid}` (`/v`), if it has one.
pub fn bcd_default() -> Result<Option<String>, String> {
    Ok(bcd_field(&bcdedit(&["/enum", "{bootmgr}", "/v"])?, "default"))
}

/// Make `entry` {bootmgr}'s default. Only the PreOS pin uses it: our staged entry while
/// C: is in flight, and back to the saved (or the running Windows') entry after.
pub fn bcd_set_default(entry: &str) -> Result<(), String> {
    bcdedit(&["/default", entry]).map(|_| ())
}

/// The PreOS pin: `entry` first in {bootmgr}'s displayorder, then the default — a
/// default missing from displayorder is passed over (seen in VMware: it booted the
/// Windows entry instead).
pub fn bcd_pin(entry: &str) -> Result<(), String> {
    bcdedit(&["/displayorder", entry, "/addfirst"])?;
    bcd_set_default(entry)
}

/// Undo bcd_pin: `old` is the default again, and the entry that was the default
/// leaves displayorder — only when it is ours (`desc`), never someone else's entry.
pub fn bcd_unpin(old: &str, desc: &str) -> Result<(), String> {
    let cur = bcd_default()?;
    bcd_set_default(old)?;
    if let Some(cur) = cur.filter(|c| !c.eq_ignore_ascii_case(old))
        && bcd_field(&bcdedit(&["/enum", &cur, "/v"])?, "description").as_deref() == Some(desc)
    {
        bcdedit(&["/displayorder", &cur, "/remove"])?;
    }
    Ok(())
}

/// The currently armed one-shot entry, if any (for --status).
pub fn bcd_bootsequence() -> Result<Option<String>, String> {
    Ok(bcdedit(&["/enum", "{bootmgr}"]).ok().and_then(|o| bcd_field(&o, "bootsequence")))
}

/// `bcdedit /delete {entry}` — only ever the copy we created (bcd in state.txt),
/// never {default} or the registered WinRE entry.
pub fn bcd_delete(entry: &str) -> Result<(), String> {
    bcdedit(&["/delete", entry]).map(|_| ())
}

// ---- system conversion (issue #87): the facts `convert --allow-system-disk`
// gathers before handing the disk to mbr2gpt.exe, and the tool itself.

/// The firmware the running Windows booted under: $env:firmware_type
/// (GetFirmwareType): "UEFI" or "BIOS" (Legacy). Err when it cannot be read.
pub fn firmware_type() -> Result<String, String> {
    powershell("$env:firmware_type")
}

/// Whether fast startup (hibernate-boot) is enabled: HiberbootEnabled under
/// Session Manager\Power. Ok(None) when the value is absent or unreadable.
pub fn fast_startup() -> Result<Option<bool>, String> {
    let out = powershell(
        "$ErrorActionPreference='Stop'; \
         (Get-ItemProperty 'HKLM:\\SYSTEM\\CurrentControlSet\\Control\\Session Manager\\Power' -Name HiberbootEnabled).HiberbootEnabled",
    )?;
    Ok(match out.trim() {
        "1" => Some(true),
        "0" => Some(false),
        _ => None,
    })
}

/// Absolute paths Windows resolves to user profile roots (ProfileList) and to
/// known folders sitting outside them (each loaded hive's User Shell Folders,
/// %USERPROFILE% expanded to that SID's profile path). `split --dir` refuses
/// to move what a login still points at — a profile redirected to a data
/// volume is just as stranded as the system volume's own. Returns (profile
/// roots, redirected known folders); every failure is an error, never a guess.
pub fn profile_paths() -> Result<(Vec<String>, Vec<String>), String> {
    let out = powershell(
        "$ErrorActionPreference='Stop'; \
         $pl = @{}; \
         Get-ChildItem 'HKLM:\\SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\ProfileList' | ForEach-Object { \
           $v = (Get-ItemProperty $_.PSPath -Name ProfileImagePath -ErrorAction SilentlyContinue).ProfileImagePath; \
           if ($v) { $pl[$_.PSChildName] = $v; Write-Output ('P|' + $_.PSChildName + '|' + $v) } \
         }; \
         Get-ChildItem 'Registry::HKEY_USERS' -ErrorAction SilentlyContinue | ForEach-Object { \
           $sid = $_.PSChildName; \
           $k = 'Registry::HKEY_USERS\\' + $sid + '\\Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\User Shell Folders'; \
           $v = Get-ItemProperty $k -ErrorAction SilentlyContinue; \
           if ($v) { $v.PSObject.Properties | Where-Object { $_.Name -notmatch '^PS' -and $_.Value -is [string] } | ForEach-Object { \
             Write-Output ('K|' + $sid + '|' + $_.Value) \
           } } \
         }",
    )?;
    let (mut roots, mut known) = (Vec::new(), Vec::new());
    let mut pl: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    for line in out.lines() {
        let mut f = line.trim().splitn(3, '|');
        match (f.next(), f.next(), f.next()) {
            (Some("P"), Some(sid), Some(p)) => {
                pl.insert(sid.to_string(), p.to_string());
                roots.push(p.to_string());
            }
            (Some("K"), Some(sid), Some(v)) => {
                // User Shell Folders hold REG_EXPAND_SZ values: resolve
                // %USERPROFILE% against that hive's profile path, the
                // machine-wide names from the environment
                let mut e = v.to_string();
                if let Some(p) = pl.get(sid) {
                    e = replace_ci(&e, "%userprofile%", p);
                }
                for var in ["PUBLIC", "ALLUSERSPROFILE", "ProgramData"] {
                    if let Ok(x) = std::env::var(var) {
                        e = replace_ci(&e, &format!("%{}%", var.to_ascii_lowercase()), &x);
                    }
                }
                if !e.contains('%') && e.contains(':') {
                    known.push(e);
                }
            }
            _ => {}
        }
    }
    Ok((roots, known))
}

/// Case-insensitive replace of a %name% token (REG_EXPAND_SZ is case-insensitive).
fn replace_ci(s: &str, pat: &str, val: &str) -> String {
    let low = s.to_ascii_lowercase();
    let mut out = String::with_capacity(s.len());
    let mut at = 0;
    while let Some(i) = low[at..].find(pat).map(|i| i + at) {
        out.push_str(&s[at..i]);
        out.push_str(val);
        at = i + pat.len();
    }
    out.push_str(&s[at..]);
    out
}

/// The Windows build number (mbr2gpt.exe ships since 15063 / 1703).
pub fn windows_build() -> Result<u32, String> {
    powershell("(Get-ItemProperty 'HKLM:\\SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion').CurrentBuild")?
        .trim()
        .parse()
        .map_err(|_| "unexpected CurrentBuild value".into())
}

/// %SystemRoot%\System32\mbr2gpt.exe when present (Windows 10 1703+).
pub fn mbr2gpt_path() -> Option<std::path::PathBuf> {
    let root = std::env::var_os("SystemRoot").map_or_else(|| std::path::PathBuf::from(r"C:\Windows"), std::path::PathBuf::from);
    let p = root.join(r"System32\mbr2gpt.exe");
    p.is_file().then_some(p)
}

/// mbr2gpt's bound: /validate answers in seconds; /convert shrinks the OS
/// partition, builds the ESP and rewrites the BCD — minutes, not forever.
const MBR2GPT: std::time::Duration = std::time::Duration::from_secs(900);

/// Run %windir%\System32\mbr2gpt.exe <args>: (exit code, combined output).
/// A nonzero exit code is NOT an error here — the caller reads it.
pub fn mbr2gpt(args: &[String]) -> Result<(i32, String), String> {
    use std::process::Command;
    let exe = mbr2gpt_path().ok_or("no %SystemRoot%\\System32\\mbr2gpt.exe")?;
    match partmove::deadline::output(Command::new(exe).args(args), Some(MBR2GPT)) {
        Ok(o) => Ok((o.status.code().unwrap_or(-1), format!("{}{}", oem_text(&o.stdout), oem_text(&o.stderr)))),
        Err(e) => Err(format!("mbr2gpt: {e}")),
    }
}

/// The {bootmgr} default entry's osdevice (`partition=…`): the partition the
/// boot manager hands off to, checked against the running Windows' partition.
pub fn bcd_default_osdevice() -> Result<String, String> {
    let out = bcdedit(&["/enum", "{bootmgr}"])?;
    let def = bcd_field(&out, "default").ok_or("{bootmgr} has no default entry")?;
    let out = bcdedit(&["/enum", &def])?;
    bcd_field(&out, "osdevice").ok_or_else(|| format!("{def} has no osdevice"))
}

/// A BCD `partition=…` value resolved to (disk, byte offset) of its first
/// extent — `partition=C:` and `partition=\Device\HarddiskVolumeN` both. None
/// for ramdisk/locate forms and references that do not resolve to a volume.
pub fn bcd_partition_ref(s: &str) -> Option<(u32, u64)> {
    let v = s.trim().strip_prefix("partition=")?;
    let dev = if let Some(l) = v.strip_suffix(':') {
        if l.len() != 1 {
            return None;
        }
        format!(r"\\.\{l}:")
    } else {
        let rest = v.strip_prefix(r"\Device\HarddiskVolume")?;
        format!(r"\\.\HarddiskVolume{rest}")
    };
    let h = Handle::open_query(&dev, 0).ok()?;
    disk_extents(&h).ok()?.first().map(|e| (e.0, e.1))
}

/// Run one bcdedit command of the media build's list (partmove::media builds
/// the full arg vectors). Every one must already be scoped to `store` —
/// `/createstore <store>` creates the file, everything else carries
/// `/store <store>` first — and the well-known system-store objects must never
/// appear as operands. A list that fails the check is refused before bcdedit
/// sees it: the system store is never in reach here.
pub fn bcd_media(store: &str, args: &[String]) -> Result<(), String> {
    let scoped = match args.first().map(String::as_str) {
        Some("/createstore") => args.len() == 2 && args[1] == store,
        Some("/store") => args.len() >= 3 && args[1] == store,
        _ => false,
    };
    if !scoped || args.iter().any(|a| a == "{current}" || a == "{default}") {
        return Err(format!("a media bcdedit command escaped its store: {}", args.join(" ")));
    }
    let v: Vec<&str> = args.iter().map(String::as_str).collect();
    bcdedit(&v).map(|_| ())
}

/// Whether this process runs elevated — `media` refuses early when it is not
/// (DISM and bcdedit would fail later anyway, with less clear errors).
pub fn is_elevated() -> bool {
    use windows_sys::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut tok = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok) == 0 {
            return false;
        }
        let tok = Handle(tok);
        let mut e: TOKEN_ELEVATION = std::mem::zeroed();
        let mut n = 0u32;
        GetTokenInformation(
            tok.0,
            TokenElevation,
            &mut e as *mut _ as *mut std::ffi::c_void,
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut n,
        ) != 0
            && e.TokenIsElevated != 0
    }
}

/// `\\?\Volume{guid}` (no trailing slash) of the volume an open file is on,
/// read off the handle (GetFinalPathNameByHandleW, VOLUME_NAME_GUID): where
/// the file really is, whatever its path names by now.
pub fn volume_of_handle(f: &std::fs::File) -> Result<String, String> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{GetFinalPathNameByHandleW, VOLUME_NAME_GUID};
    let mut buf = vec![0u16; 2048];
    let n = unsafe { GetFinalPathNameByHandleW(f.as_raw_handle() as HANDLE, buf.as_mut_ptr(), buf.len() as u32, VOLUME_NAME_GUID) };
    if n == 0 {
        return Err(last_err("final path of an open file"));
    }
    if n as usize >= buf.len() {
        return Err("final path of an open file: longer than 2047 characters".into());
    }
    let s = String::from_utf16_lossy(&buf[..n as usize]);
    match s.find('}') {
        Some(i) if s.starts_with(r"\\?\Volume{") => Ok(s[..=i].to_string()),
        _ => Err(format!("{s}: not on a volume GUID path")),
    }
}

/// `\\?\Volume{guid}` (no trailing slash) of the volume `path` lives on, for
/// the media --dir/--iso free-space and gate lookups. `path` itself may not
/// exist yet; its volume root always does.
pub fn volume_of_path(path: &Path) -> Result<String, String> {
    use std::os::windows::ffi::OsStrExt;
    let p: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut root = [0u16; 1024];
    if unsafe { GetVolumePathNameW(p.as_ptr(), root.as_mut_ptr(), root.len() as u32) } == 0 {
        return Err(last_err(&format!("volume of {}", path.display())));
    }
    let mut name = [0u16; 64];
    if unsafe { GetVolumeNameForVolumeMountPointW(root.as_ptr(), name.as_mut_ptr(), name.len() as u32) } == 0 {
        return Err(last_err(&format!("volume name of {}", wide_string(&root))));
    }
    Ok(wide_string(&name).trim_end_matches('\\').to_string())
}

/// The ADK's oscdimg with `args` (partmove::media builds the list); the output
/// text on failure, like bcdedit/dism.
pub fn oscdimg(exe: &Path, args: &[String]) -> Result<(), String> {
    use std::process::Command;
    match Command::new(exe).args(args).output() {
        Ok(o) if o.status.success() => Ok(()),
        Ok(o) => Err(format!("oscdimg: {}{}", String::from_utf8_lossy(&o.stdout).trim(), String::from_utf8_lossy(&o.stderr).trim())),
        Err(e) => Err(format!("oscdimg: {e}")),
    }
}

/// `dism` with args (callers pass /English where useful); like bcdedit.
pub fn dism(args: &[&str]) -> Result<String, String> {
    use std::process::Command;
    match Command::new("dism").args(args).output() {
        Ok(o) if o.status.success() => Ok(format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))),
        // dism prints its errors on stdout
        Ok(o) => Err(format!(
            "dism {}: {}{}",
            args.join(" "),
            String::from_utf8_lossy(&o.stdout).trim(),
            String::from_utf8_lossy(&o.stderr).trim()
        )),
        Err(e) => Err(format!("dism: {e}")),
    }
}

/// Mount an image for injection / commit or discard the mount afterwards.
pub fn dism_mount(wim: &Path, dir: &Path) -> Result<(), String> {
    dism(&["/English", "/Mount-Image", &format!("/ImageFile:{}", wim.display()), &format!("/MountDir:{}", dir.display()), "/Index:1"])
        .map(|_| ())
}

pub fn dism_unmount(dir: &Path, commit: bool) -> Result<(), String> {
    dism(&["/English", "/Unmount-Image", &format!("/MountDir:{}", dir.display()), if commit { "/Commit" } else { "/Discard" }])
        .map(|_| ())
}

/// Drop a mount a crash or power loss left behind at `dir` (DISM keeps it
/// registered and refuses a new mount there with 0xc1420127); best effort —
/// nothing mounted is the normal case.
pub fn dism_discard_stale(dir: &Path) {
    let _ = dism_unmount(dir, false);
    let _ = dism(&["/English", "/Cleanup-Mountpoints"]);
}

/// Whether this process runs inside Windows PE / WinRE: the MiniNT key exists
/// only there — preos-run refuses to run on a live Windows.
pub fn is_winpe() -> bool {
    use windows_sys::Win32::System::Registry::{RegCloseKey, RegOpenKeyExW, HKEY_LOCAL_MACHINE, KEY_READ};
    let mut h: HANDLE = null_mut();
    let ok = unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, wide(r"SYSTEM\ControlSet001\Control\MiniNT").as_ptr(), 0, KEY_READ, &mut h) };
    if ok == 0 {
        unsafe { RegCloseKey(h) };
        true
    } else {
        false
    }
}

/// `wpeutil reboot` — WinPE's clean restart (always from the ramdisk itself).
pub fn wpeutil_reboot() -> Result<(), String> {
    use std::process::Command;
    match Command::new("wpeutil").arg("reboot").status() {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(format!("wpeutil reboot: exit {s}")),
        Err(e) => Err(format!("wpeutil: {e}")),
    }
}

/// The Win32_EncryptableVolume lookup the BitLocker queries below share ($v, $null when there
/// is none): by volume GUID path (`\\?\Volume{...}`, trailing backslash optional) or drive
/// letter ("C:").
fn bde_volume(vol: &str) -> String {
    let v = vol.trim_end_matches('\\').replace('\'', "''");
    format!(
        "$v = Get-CimInstance -Namespace root/cimv2/Security/MicrosoftVolumeEncryption -ClassName Win32_EncryptableVolume | \
         Where-Object {{ $_.DeviceID.TrimEnd('\\') -eq '{v}' -or $_.DriveLetter -eq '{v}' }}; "
    )
}

const BDE_NONE: &str = "if (-not $v) { throw 'no Win32_EncryptableVolume for it' }; ";

/// Conversion and lock state of a BitLocker volume (Win32_EncryptableVolume), by volume GUID
/// path or drive letter.
pub fn bde_state(vol: &str) -> Result<partmove::bitlocker::VolumeState, String> {
    let out = powershell(&format!(
        "{}{BDE_NONE}$c = Invoke-CimMethod -InputObject $v -MethodName GetConversionStatus; \
         $l = Invoke-CimMethod -InputObject $v -MethodName GetLockStatus; \
         \"$($c.ConversionStatus)|$($c.EncryptionPercentage)|$($l.LockStatus)\"",
        bde_volume(vol)
    ))
    .map_err(|e| format!("BitLocker state of {vol}: {e}"))?;
    partmove::bitlocker::VolumeState::parse(out.lines().last().unwrap_or(""))
        .ok_or_else(|| format!("BitLocker state of {vol}: unexpected output {out:?}"))
}

/// GetProtectionStatus of a volume: Some(true) protectors on, Some(false) off (decrypted or
/// suspended — a clear key unlocks it), None when it is not a BitLocker volume at all.
pub fn bde_protected(vol: &str) -> Result<Option<bool>, String> {
    let out = powershell(&format!(
        "{}if (-not $v) {{ 'none' }} else {{ \"$((Invoke-CimMethod -InputObject $v -MethodName GetProtectionStatus).ProtectionStatus)\" }}",
        bde_volume(vol)
    ))
    .map_err(|e| format!("BitLocker protection of {vol}: {e}"))?;
    match out.lines().last().unwrap_or("").trim() {
        "none" => Ok(None),
        "0" => Ok(Some(false)),
        "1" => Ok(Some(true)),
        s => Err(format!("BitLocker protection of {vol}: status {s:?}")),
    }
}

/// Take BitLocker's driver out of a mounted WinPE / WinRE image (`mnt`, its SYSTEM hive
/// edited offline): fvevol refuses raw writes into an encrypted volume's range, which a
/// move of one is made of. Its service is disabled and it is dropped from the class
/// filter lists (a filter that does not load would keep every volume from starting).
/// The image then cannot unlock BitLocker volumes — nothing in it needs to.
/// Returns the filter lists it changed, for the log.
pub fn pe_disable_fvevol(mnt: &Path) -> Result<Vec<String>, String> {
    use std::process::Command;
    const KEY: &str = r"HKLM\partmove-pe";
    let hive = mnt.join(r"Windows\System32\config\SYSTEM");
    let reg = |args: &[&str]| -> Result<(), String> {
        match partmove::deadline::output(Command::new("reg").args(args), Some(QUICK_TOOL)) {
            Ok(o) if o.status.success() => Ok(()),
            Ok(o) => Err(format!("reg {}: {}{}", args[0], String::from_utf8_lossy(&o.stdout).trim(), String::from_utf8_lossy(&o.stderr).trim())),
            Err(e) => Err(format!("reg: {e}")),
        }
    };
    reg(&["load", KEY, &hive.display().to_string()])?;
    let edit = powershell(
        "$ErrorActionPreference = 'Stop'; $root = 'HKLM:\\partmove-pe'; \
         $sets = @(Get-ChildItem $root | Where-Object PSChildName -like 'ControlSet*'); \
         if (-not $sets) { throw 'no ControlSet in the image hive' }; \
         foreach ($cs in $sets) { \
           $svc = Join-Path $cs.PSPath 'Services\\fvevol'; \
           if (Test-Path $svc) { Set-ItemProperty $svc Start 4 -Type DWord }; \
           foreach ($c in Get-ChildItem (Join-Path $cs.PSPath 'Control\\Class')) { \
             foreach ($n in 'LowerFilters', 'UpperFilters') { \
               $f = (Get-ItemProperty $c.PSPath -Name $n -ErrorAction SilentlyContinue).$n; \
               if ($f -and ($f -contains 'fvevol')) { \
                 Set-ItemProperty $c.PSPath $n -Type MultiString -Value ([string[]]@($f | Where-Object { $_ -ne 'fvevol' })); \
                 \"$($cs.PSChildName)\\$($c.PSChildName) $n\" } } } }; \
         [GC]::Collect()",
    );
    // the hive must be unloaded whatever happened; a handle the shell kept can delay it
    let mut un = reg(&["unload", KEY]);
    for _ in 0..5 {
        if un.is_ok() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
        un = reg(&["unload", KEY]);
    }
    let out = edit.map_err(|e| format!("disable fvevol in the image: {e}"))?;
    un?;
    Ok(out.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect())
}

/// Mount a letterless partition's volume at `dir` (Add-PartitionAccessPath —
/// the same mechanism stage_winre uses); drop it with `unmount_dir`.
pub fn mount_dir(disk: u32, part: u32, dir: &Path) -> Result<(), String> {
    let q = |p: &Path| p.display().to_string().replace('\'', "''");
    powershell_within(
        &format!(
            "$ErrorActionPreference = 'Stop'; \
             $p = Get-Partition -DiskNumber {disk} -PartitionNumber {part} -ErrorAction Stop; \
             New-Item -ItemType Directory -Force '{d}' | Out-Null; \
             $p | Add-PartitionAccessPath -AccessPath '{d}\\'",
            d = q(dir)
        ),
        Some(MOUNT),
    )
    .map(|_| ())
}

/// Remove the access path `mount_dir` added (the mount point dir may remain).
pub fn unmount_dir(disk: u32, part: u32, dir: &Path) -> Result<(), String> {
    let q = |p: &Path| p.display().to_string().replace('\'', "''");
    powershell_within(
        &format!(
            "$ErrorActionPreference = 'Stop'; \
             $p = Get-Partition -DiskNumber {disk} -PartitionNumber {part} -ErrorAction Stop; \
             $p | Remove-PartitionAccessPath -AccessPath '{d}\\'",
            d = q(dir)
        ),
        Some(MOUNT),
    )
    .map(|_| ())
}

/// `\Device\HarddiskVolumeN` of the volume covering (disk, start), for the BCD
/// ramdisk locator (the form a real WinRE entry uses).
pub fn volume_device(disk: u32, start: u64) -> Result<Option<String>, String> {
    for n in 1..=4096 {
        let dev = format!(r"\\.\HarddiskVolume{n}");
        let q = match Handle::open_query(&dev, 0) {
            Ok(h) => h,
            Err(e) if err_code(&e) == Some(ERROR_FILE_NOT_FOUND) => continue,
            Err(e) => return Err(e),
        };
        if disk_extents(&q)?.iter().any(|&(d, off, _)| d == disk && off == start) {
            return Ok(Some(format!(r"\Device\HarddiskVolume{n}")));
        }
    }
    Ok(None)
}

/// The user's Windows display language (a LANGID), for `lang::init`.
pub fn ui_language() -> u16 {
    unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() }
}

/// What a console child wrote in the OEM codepage (chkdsk and friends) as
/// UTF-8; falls back to a lossy decode when the conversion cannot run.
pub fn oem_text(b: &[u8]) -> String {
    use windows_sys::Win32::Globalization::{MultiByteToWideChar, CP_OEMCP};
    if b.is_empty() {
        return String::new();
    }
    let n = unsafe { MultiByteToWideChar(CP_OEMCP, 0, b.as_ptr(), b.len() as i32, null_mut(), 0) };
    if n <= 0 {
        return String::from_utf8_lossy(b).into_owned();
    }
    let mut w = vec![0u16; n as usize];
    let m = unsafe { MultiByteToWideChar(CP_OEMCP, 0, b.as_ptr(), b.len() as i32, w.as_mut_ptr(), n) };
    if m <= 0 {
        return String::from_utf8_lossy(b).into_owned();
    }
    String::from_utf16_lossy(&w[..m as usize])
}

/// The OEM-codepage bytes of `s` — the encoding console children read piped
/// stdin in (convert's volume-label prompt). A character with no OEM mapping
/// falls back to UTF-8 for the whole string.
pub fn oem_bytes(s: &str) -> Vec<u8> {
    use windows_sys::Win32::Globalization::{WideCharToMultiByte, CP_OEMCP};
    let w = wide(s);
    let n = unsafe { WideCharToMultiByte(CP_OEMCP, 0, w.as_ptr(), w.len() as i32, null_mut(), 0, null(), null_mut()) };
    if n <= 0 {
        return s.as_bytes().to_vec();
    }
    let mut b = vec![0u8; n as usize];
    let m = unsafe { WideCharToMultiByte(CP_OEMCP, 0, w.as_ptr(), w.len() as i32, b.as_mut_ptr(), n, null(), null_mut()) };
    if m <= 0 {
        return s.as_bytes().to_vec();
    }
    b.truncate(m as usize);
    b
}

// ---- scheduled backups (#85): the protected definitions folder, its ACL check,
// the run lock, schtasks and the installed-executable path ----

/// Owner BA + `D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)`: SYSTEM and Administrators
/// get full control, nothing inherits from %ProgramData%. A definition a normal
/// user could write would let them aim a SYSTEM image anywhere (e.g. SAM on C:).
const SCHED_SD: &str = "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)";

/// The descriptor schedule-state *files* are born with: owner Administrators,
/// protected DACL of SYSTEM + Administrators full — no OICI bits (files take
/// none). Applied at CREATE time so there is no window where an inherited
/// DACL exposes the content, and so the owner is BA even where the host's
/// default-owner policy would make an admin's file owned by their user SID
/// (EnableLUA=0, or "object creator" instead of "Administrators group").
const SECURE_FILE_SD: &str = "O:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)";

/// FILE_FLAG_OPEN_REPARSE_POINT: never follow a planted link. On CREATE_NEW a
/// dangling symlink at our name would otherwise have *its target* created by
/// SYSTEM — with the flag the create just fails. On OPEN_ALWAYS a planted
/// link is opened as the reparse point itself, not through to the target.
const REPARSE_FLAG: u32 = 0x0020_0000;

/// `sddl` as a SECURITY_ATTRIBUTES (+ the raw SD to LocalFree after the
/// CreateFileW/CreateDirectoryW call — it must outlive the call).
fn attrs_for(sddl: &str) -> Result<(windows_sys::Win32::Security::SECURITY_ATTRIBUTES, *mut c_void), String> {
    use windows_sys::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    let mut sd = null_mut();
    let mut sz = 0u32;
    if unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(wide(sddl).as_ptr(), 1, &mut sd, &mut sz) } == 0 {
        return Err(last_err("secure SDDL"));
    }
    Ok((
        SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd,
            bInheritHandle: 0,
        },
        sd,
    ))
}

/// Create `path` with CREATE_NEW under `SECURE_FILE_SD` — never opens a
/// pre-existing file, and the protected descriptor lands at birth: no window
/// where a permissive inherited DACL lets a watcher read the content.
pub fn create_secure(path: &Path) -> Result<std::fs::File, String> {
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::Foundation::LocalFree;
    const CREATE_NEW: u32 = 1;
    let (sa, sd) = attrs_for(SECURE_FILE_SD)?;
    let w = wide(&path.to_string_lossy());
    let h = unsafe { CreateFileW(w.as_ptr(), GENERIC_READ | GENERIC_WRITE, 0, &sa, CREATE_NEW, 0x80 | REPARSE_FLAG, null_mut()) };
    unsafe { LocalFree(sd as _) };
    if h == INVALID_HANDLE_VALUE {
        return Err(last_err(&format!("create {}", path.display())));
    }
    Ok(unsafe { std::fs::File::from_raw_handle(h as *mut _) })
}

/// Open `path` for appending (OPEN_ALWAYS — the descriptor applies only when
/// the call creates the file). The run log's creator: a fresh log is owned by
/// BA with the protected DACL whatever the caller's default-owner policy says.
pub fn create_append(path: &Path) -> Result<std::fs::File, String> {
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::Foundation::LocalFree;
    const OPEN_ALWAYS: u32 = 4;
    const FILE_APPEND_DATA: u32 = 0x0004;
    let (sa, sd) = attrs_for(SECURE_FILE_SD)?;
    let w = wide(&path.to_string_lossy());
    let h = unsafe {
        CreateFileW(w.as_ptr(), FILE_APPEND_DATA, FILE_SHARE_READ | FILE_SHARE_WRITE, &sa, OPEN_ALWAYS, 0x80 | REPARSE_FLAG, null_mut())
    };
    unsafe { LocalFree(sd as _) };
    if h == INVALID_HANDLE_VALUE {
        return Err(last_err(&format!("open {}", path.display())));
    }
    Ok(unsafe { std::fs::File::from_raw_handle(h as *mut _) })
}
const SID_SYSTEM: &str = "S-1-5-18";
const SID_ADMINS: &str = "S-1-5-32-544";

/// MAXIMUM_ALLOWED: re-owning needs READ_CONTROL | WRITE_DAC | WRITE_OWNER,
/// which an administrator gets here — and SetSecurityInfo on a handle opened
/// with MAXIMUM_ALLOWED does not propagate inheritable ACEs into existing
/// children (documented). A child someone planted before `add` (a junction
/// included) is then never walked and never re-DACLed.
const SEC_RIGHTS: u32 = 0x0200_0000;
/// FILE_FLAG_BACKUP_SEMANTICS — opens directories; harmless on files.
const BACKUP_SEMANTICS: u32 = 0x0200_0000;
const DIR_ATTR: u32 = 0x10; // FILE_ATTRIBUTE_DIRECTORY
const REPARSE_ATTR: u32 = 0x400; // FILE_ATTRIBUTE_REPARSE_POINT

/// Open `path` for re-owning — never through a reparse point — then prove by
/// handle it is the expected kind of object (a directory iff `want_dir`, never
/// a reparse point). The guarantee lives on the handle: racing the name into
/// a junction cannot redirect the SetSecurityInfo to the link's target.
fn secured_handle(path: &Path, want_dir: bool) -> Result<HANDLE, String> {
    use windows_sys::Win32::Storage::FileSystem::{FileAttributeTagInfo, GetFileInformationByHandleEx, FILE_ATTRIBUTE_TAG_INFO};
    const OPEN_EXISTING: u32 = 3;
    let w = wide(&path.to_string_lossy());
    let h = unsafe {
        CreateFileW(
            w.as_ptr(),
            SEC_RIGHTS,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            null(),
            OPEN_EXISTING,
            BACKUP_SEMANTICS | REPARSE_FLAG,
            null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE {
        return Err(last_err(&format!("open {}", path.display())));
    }
    let mut tag: FILE_ATTRIBUTE_TAG_INFO = unsafe { std::mem::zeroed() };
    let ok = unsafe {
        GetFileInformationByHandleEx(h, FileAttributeTagInfo, &mut tag as *mut _ as *mut _, std::mem::size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32)
    };
    let bad = ok == 0 || (tag.FileAttributes & DIR_ATTR == 0) == want_dir || tag.FileAttributes & REPARSE_ATTR != 0;
    if bad {
        unsafe { CloseHandle(h) };
        return Err(format!("{}: not a plain {}", path.display(), if want_dir { "directory" } else { "file" }));
    }
    Ok(h)
}

/// The `sddl`'s owner + protected DACL set on an open *handle* — never by
/// name, so a reparse point swapped in after a caller's checks cannot
/// redirect the write to its target.
fn apply_sd(h: HANDLE, sddl: &str, what: &str) -> Result<(), String> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SetSecurityInfo, SE_FILE_OBJECT,
    };
    use windows_sys::Win32::Security::{
        GetSecurityDescriptorDacl, GetSecurityDescriptorOwner, DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
        PROTECTED_DACL_SECURITY_INFORMATION,
    };
    let mut sd = null_mut();
    let mut sz = 0u32;
    if unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(wide(sddl).as_ptr(), 1, &mut sd, &mut sz) } == 0 {
        return Err(last_err("secure SDDL"));
    }
    let (mut owner, mut odef, mut dacl, mut present, mut ddef) = (null_mut(), 0i32, null_mut(), 0i32, 0i32);
    let ok = unsafe {
        GetSecurityDescriptorOwner(sd, &mut owner, &mut odef) != 0 && GetSecurityDescriptorDacl(sd, &mut present, &mut dacl, &mut ddef) != 0
    };
    let rc = if ok && present != 0 {
        unsafe {
            SetSecurityInfo(
                h,
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                owner,
                null_mut(),
                dacl,
                null_mut(),
            )
        }
    } else {
        u32::MAX
    };
    unsafe { LocalFree(sd as _) };
    if !(ok && present != 0) {
        return Err("secure SDDL produced no owner/DACL".into());
    }
    if rc != 0 {
        return Err(format!("{what}: Win32 error {rc}"));
    }
    Ok(())
}

/// `dir` protected with `SCHED_SD`. A fresh one is *born* protected —
/// CreateDirectoryW under the descriptor leaves no window where an inherited
/// DACL lets a user plant a junction inside. One that already exists is
/// opened by handle (never through a link), proven a real directory, then
/// re-owned — a junction swapped in after the caller's is_reparse check
/// cannot redirect the DACL write to its target. Call in parent-first order
/// so a created parent already protects its children.
pub fn secure_dir(dir: &Path) -> Result<(), String> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Storage::FileSystem::CreateDirectoryW;
    const ERROR_ALREADY_EXISTS: u32 = 183;
    let (sa, raw) = attrs_for(SCHED_SD)?;
    let w = wide(&dir.to_string_lossy());
    if unsafe { CreateDirectoryW(w.as_ptr(), &sa) } != 0 {
        unsafe { LocalFree(raw as _) };
        return Ok(());
    }
    unsafe { LocalFree(raw as _) };
    if unsafe { GetLastError() } != ERROR_ALREADY_EXISTS {
        return Err(last_err(&format!("create {}", dir.display())));
    }
    let h = secured_handle(dir, true)?;
    let r = apply_sd(h, SCHED_SD, &format!("protecting {}", dir.display()));
    unsafe { CloseHandle(h) };
    r
}

fn sid_string(sid: *const c_void) -> Option<String> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    let mut s: *mut u16 = null_mut();
    if unsafe { ConvertSidToStringSidW(sid as *mut c_void, &mut s) } == 0 {
        return None;
    }
    let mut n = 0;
    while unsafe { *s.add(n) } != 0 {
        n += 1;
    }
    let out = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(s, n) });
    unsafe { LocalFree(s as _) };
    Some(out)
}

/// FILE_WRITE_DATA | FILE_APPEND_DATA | FILE_DELETE_CHILD | DELETE | WRITE_DAC
/// | WRITE_OWNER | GENERIC_WRITE | GENERIC_ALL — the rights a scheduled
/// definition must never grant beyond SYSTEM/Administrators.
const WRITE_MASK: u32 = 0x0002 | 0x0004 | 0x0040 | 0x0001_0000 | 0x0004_0000 | 0x0008_0000 | 0x4000_0000 | 0x1000_0000;

/// `path` itself is a reparse point (symlink, junction, cloud/dedup stub) —
/// checked on the path, not its target. A planted junction under ProgramData
/// must never redirect a SYSTEM write.
pub fn is_reparse(path: &Path) -> Result<bool, String> {
    use std::os::windows::fs::MetadataExt;
    Ok(std::fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?.file_attributes() & 0x400 != 0)
}

/// Whether `vol` (a `\\?\Volume{guid}` mount — `volume_of_path` strips the
/// trailing slash) persists ACLs — FILE_PERSISTENT_ACLS: NTFS yes, FAT/exFAT
/// no. GetVolumeInformationW wants the root path, slash included.
pub fn volume_acls(vol: &str) -> Result<bool, String> {
    let root = format!("{}\\", vol.trim_end_matches('\\'));
    let w = wide(&root);
    let mut flags = 0u32;
    let ok = unsafe {
        GetVolumeInformationW(w.as_ptr(), null_mut(), 0, null_mut(), null_mut(), &mut flags, null_mut(), 0)
    };
    if ok == 0 {
        return Err(last_err(&format!("volume {root}")));
    }
    const FILE_PERSISTENT_ACLS: u32 = 0x0000_0008;
    Ok(flags & FILE_PERSISTENT_ACLS != 0)
}

/// `secure_dir` for a single file: owner Administrators, DACL protected from
/// inheritance, SYSTEM + Administrators full control only. Scheduled images can
/// hold admin-only content (a C: SAM), so the file itself is locked down even
/// in a world-readable folder. The descriptor is applied to an open handle —
/// never by name, never through a reparse point.
pub fn secure_file(path: &Path) -> Result<(), String> {
    let h = secured_handle(path, false)?;
    let r = apply_sd(h, SECURE_FILE_SD, &format!("protecting {}", path.display()));
    unsafe { CloseHandle(h) };
    r
}

/// `path` (the schedules dir or a definition file) is trusted only when its
/// owner is SYSTEM or Administrators and no allow-ACE hands write-capable
/// rights to any other SID. Fail closed: anything we cannot read — or an ACE
/// type we do not model (object/callback) — is refused.
pub fn acl_check(path: &Path) -> Result<(), String> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT};
    use windows_sys::Win32::Security::{DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION};
    let w = wide(&path.to_string_lossy());
    let (mut owner, mut dacl, mut sd) = (null_mut(), null_mut(), null_mut());
    let rc = unsafe {
        GetNamedSecurityInfoW(
            w.as_ptr(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            &mut dacl,
            null_mut(),
            &mut sd,
        )
    };
    if rc != 0 || sd.is_null() {
        return Err(format!("{}: cannot read its security (Win32 error {rc})", path.display()));
    }
    let out = trusted_sd(&path.display().to_string(), owner, dacl);
    unsafe { LocalFree(sd as _) };
    out
}

/// `acl_check`'s rules on an owner + DACL already read: owner SYSTEM or
/// Administrators, allow-ACEs with write-capable rights only for those two,
/// deny-ACEs ignored (they only remove rights), any other ACE type refused.
fn trusted_sd(who: &str, owner: *mut c_void, dacl: *mut windows_sys::Win32::Security::ACL) -> Result<(), String> {
    use windows_sys::Win32::Security::{GetAce, ACE_HEADER};
    let os = sid_string(owner).ok_or_else(|| format!("{who}: unreadable owner SID"))?;
    if os != SID_SYSTEM && os != SID_ADMINS {
        return Err(format!("{who}: owned by {os}, not SYSTEM or Administrators; refusing to trust it"));
    }
    if dacl.is_null() {
        return Err(format!("{who}: no DACL; refusing to trust it"));
    }
    let acl = unsafe { &*(dacl as *const windows_sys::Win32::Security::ACL) };
    for i in 0..acl.AceCount as u32 {
        let mut ace = null_mut();
        if unsafe { GetAce(dacl, i, &mut ace) } == 0 {
            return Err(format!("{who}: cannot read ACE {i}; refusing to trust it"));
        }
        let header = unsafe { &*(ace as *const ACE_HEADER) };
        match header.AceType {
            0 => {}       // ACCESS_ALLOWED — inspected below
            1 => continue, // ACCESS_DENIED can only remove rights
            t => return Err(format!("{who}: ACE type {t} (object/callback) — refusing to trust it")),
        }
        #[repr(C)]
        struct AllowAce {
            header: ACE_HEADER,
            mask: u32,
            sid_start: u32,
        }
        let a = unsafe { &*(ace as *const AllowAce) };
        if a.mask & WRITE_MASK == 0 {
            continue;
        }
        let sid = sid_string(&a.sid_start as *const u32 as *const c_void).ok_or_else(|| format!("{who}: unreadable ACE SID"))?;
        if sid != SID_SYSTEM && sid != SID_ADMINS {
            return Err(format!("{who}: {sid} holds write rights (mask {:#x}); refusing to trust it", a.mask & WRITE_MASK));
        }
    }
    Ok(())
}

/// `path` is a plain directory, proven on a handle opened without following
/// a reparse point, and, when `acls`, one only SYSTEM/Administrators can
/// change (`acl_check`'s rules, read off the same handle, so a name swapped
/// between two lookups cannot pass one check as one object and the other as
/// another). This is the scheduled run's destination chain. Anyone who can
/// rename a folder on the way can put a junction in its place, and SYSTEM's
/// next image (a C: image holds the SAM hive) would follow it to a volume they
/// control.
pub fn trusted_dir(path: &Path, acls: bool) -> Result<(), String> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::{GetSecurityInfo, SE_FILE_OBJECT};
    use windows_sys::Win32::Security::{DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION};
    use windows_sys::Win32::Storage::FileSystem::{FileAttributeTagInfo, GetFileInformationByHandleEx, FILE_ATTRIBUTE_TAG_INFO};
    const READ_CONTROL: u32 = 0x0002_0000;
    const FILE_READ_ATTRIBUTES: u32 = 0x0080;
    let w = wide(&path.to_string_lossy());
    let h = unsafe {
        CreateFileW(
            w.as_ptr(),
            READ_CONTROL | FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            null(),
            OPEN_EXISTING,
            BACKUP_SEMANTICS | REPARSE_FLAG,
            null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE {
        return Err(last_err(&format!("open {}", path.display())));
    }
    let out = (|| -> Result<(), String> {
        let mut tag: FILE_ATTRIBUTE_TAG_INFO = unsafe { std::mem::zeroed() };
        let ok = unsafe {
            GetFileInformationByHandleEx(h, FileAttributeTagInfo, &mut tag as *mut _ as *mut _, std::mem::size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32)
        };
        if ok == 0 || tag.FileAttributes & DIR_ATTR == 0 || tag.FileAttributes & REPARSE_ATTR != 0 {
            return Err(format!(
                "{}: not a plain folder (a junction, link or mounted folder); a scheduled backup never writes through one",
                path.display()
            ));
        }
        if !acls {
            return Ok(());
        }
        let (mut owner, mut dacl, mut sd) = (null_mut(), null_mut(), null_mut());
        let rc = unsafe {
            GetSecurityInfo(
                h,
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut owner,
                null_mut(),
                &mut dacl,
                null_mut(),
                &mut sd,
            )
        };
        if rc != 0 || sd.is_null() {
            return Err(format!("{}: cannot read its security (Win32 error {rc})", path.display()));
        }
        let r = trusted_sd(&path.display().to_string(), owner, dacl);
        unsafe { LocalFree(sd as _) };
        r
    })();
    unsafe { CloseHandle(h) };
    out
}

/// `dir` created fresh under `SCHED_SD`: SYSTEM/Administrators only from birth,
/// with no children and nothing inherited. It never adopts an existing folder.
/// One that appeared first (ERROR_ALREADY_EXISTS) fails the call, because
/// re-DACLing a folder someone else could fill is exactly what this avoids.
pub fn create_dir_secure(dir: &Path) -> Result<(), String> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Storage::FileSystem::CreateDirectoryW;
    let (sa, raw) = attrs_for(SCHED_SD)?;
    let w = wide(&dir.to_string_lossy());
    // the error is read before LocalFree can touch the thread's last error
    let r = if unsafe { CreateDirectoryW(w.as_ptr(), &sa) } != 0 { Ok(()) } else { Err(last_err(&format!("create {}", dir.display()))) };
    unsafe { LocalFree(raw as _) };
    r
}

/// How many directory entries name this file (hard links). The scheduled
/// run's log is trusted only at 1: a planted second link would let SYSTEM
/// append to a file it never chose.
pub fn link_count(path: &Path) -> Result<u32, String> {
    use windows_sys::Win32::Storage::FileSystem::GetFileInformationByHandle;
    let w = wide(&path.to_string_lossy());
    let h = unsafe {
        CreateFileW(
            w.as_ptr(),
            GENERIC_READ,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            null(),
            OPEN_EXISTING,
            0,
            null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE {
        return Err(last_err(&format!("open {}", path.display())));
    }
    let mut info: windows_sys::Win32::Storage::FileSystem::BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    let ok = unsafe { GetFileInformationByHandle(h, &mut info) };
    unsafe { CloseHandle(h) };
    if ok == 0 {
        return Err(last_err(&format!("stat {}", path.display())));
    }
    Ok(info.nNumberOfLinks)
}

/// `<name>.lock` held open with no sharing for the run's whole duration — a
/// second `schedule run` (or a fired task) fails immediately instead of two
/// runs fighting over the same directory.
pub struct SchedLock(Handle);
pub fn sched_lock(path: &Path) -> Result<SchedLock, String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::LocalFree;
    let w: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    const CREATE_ALWAYS: u32 = 2;
    let (sa, sd) = attrs_for(SECURE_FILE_SD)?;
    let h = unsafe { CreateFileW(w.as_ptr(), GENERIC_READ | GENERIC_WRITE, 0, &sa, CREATE_ALWAYS, 0x80 | REPARSE_FLAG, null_mut()) };
    unsafe { LocalFree(sd as _) };
    if h == INVALID_HANDLE_VALUE {
        return Err(last_err(&format!("lock {}", path.display())));
    }
    Ok(SchedLock(Handle(h)))
}

/// The local broken-down time for schedule maths (`wd`: 0 = Sunday).
pub fn local_now() -> partmove::schedule::DTime {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    let mut t: SYSTEMTIME = unsafe { std::mem::zeroed() };
    unsafe { GetLocalTime(&mut t) };
    partmove::schedule::DTime {
        y: t.wYear as i32,
        mo: t.wMonth as u8,
        d: t.wDay as u8,
        h: t.wHour as u8,
        mi: t.wMinute as u8,
        s: t.wSecond as u8,
        wd: t.wDayOfWeek as u8,
    }
}

/// `schtasks.exe <args>` -> (exit code, combined output). A nonzero exit code is
/// NOT an error here — the caller reads it (a missing task is just code 1).
pub fn schtasks(args: &[&str]) -> Result<(i32, String), String> {
    use std::process::Command;
    match partmove::deadline::output(Command::new("schtasks").args(args), Some(QUICK_TOOL)) {
        Ok(o) => Ok((o.status.code().unwrap_or(-1), format!("{}{}", oem_text(&o.stdout), oem_text(&o.stderr)))),
        Err(e) => Err(format!("schtasks: {e}")),
    }
}

/// Whether the named task is registered (`/Query /XML` — never the
/// locale-dependent CSV listing).
pub fn task_exists(name: &str) -> Result<bool, String> {
    let (rc, _) = schtasks(&["/Query", "/TN", name, "/XML"])?;
    Ok(rc == 0)
}

/// The real Program Files directory — `%ProgramW6432%`, not the x86 one a
/// 32-bit process would see. `schedule add` refuses an exe outside it: the task
/// runs that path as SYSTEM, so it must not be user-writable.
pub fn program_files() -> Result<PathBuf, String> {
    std::env::var("ProgramW6432")
        .or_else(|_| std::env::var("ProgramFiles"))
        .map(PathBuf::from)
        .map_err(|_| "no %ProgramW6432%".to_string())
}

/// This process's exe, reparse points resolved: the path the task will run.
pub fn normalized_exe() -> Result<PathBuf, String> {
    let p = std::env::current_exe().map_err(|e| format!("current exe: {e}"))?;
    let p = std::fs::canonicalize(&p).map_err(|e| format!("canonicalize {}: {e}", p.display()))?;
    // canonicalize leaves a \\?\ prefix on Windows — strip it for the task XML
    let s = p.to_string_lossy();
    Ok(PathBuf::from(s.strip_prefix(r"\\?\").unwrap_or(&s)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn winre_info_location() {
        let out = concat!(
            "Windows Recovery Environment (Windows RE) and system reset configuration\r\n",
            "Information:\r\n\r\n    Windows RE status:         Enabled\r\n",
            r"    Windows RE location:       \\?\GLOBALROOT\device\harddisk0\partition4\Recovery\WindowsRE",
            "\r\n    Boot Configuration Data (BCD) identifier: 1b0c8e1a-0000\r\n"
        );
        assert_eq!(find_winre_path(out), Some((0, 4)));
        assert_eq!(find_winre_dir(out).as_deref(), Some(r"Recovery\WindowsRE"));
        let off = "    Windows RE status:         Disabled\r\n    Windows RE location:\r\n";
        assert_eq!(find_winre_path(off), None);
        assert_eq!(find_winre_dir(off), None);
        let bare = concat!(r"Windows RE の場所: \\?\GLOBALROOT\device\HardDisk1\Partition12", "\r\n");
        assert_eq!(find_winre_path(bare), Some((1, 12)));
        assert_eq!(find_winre_dir(bare), None);
    }
}
