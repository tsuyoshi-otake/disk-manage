//! Thin wrappers over the Win32 disk/volume IOCTLs partmove needs, and the real `engine::Dev`.
#![allow(dead_code)] // shared by both binaries; each uses a subset

use partmove::engine::{Dev, Layout, Part};
use partmove::guid::Guid;
use std::cell::RefCell;
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FindFirstVolumeW, FindNextVolumeW, FindVolumeClose, GetVolumePathNamesForVolumeNameW, ReadFile,
    SetFilePointerEx, WriteFile, FILE_BEGIN, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_NO_BUFFERING, FILE_FLAG_WRITE_THROUGH,
    FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::Ioctl::{
    DISK_GEOMETRY_EX, DRIVE_LAYOUT_INFORMATION_EX, DRIVE_LAYOUT_INFORMATION_GPT, FSCTL_DISMOUNT_VOLUME, FSCTL_LOCK_VOLUME,
    IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, IOCTL_DISK_GET_DRIVE_LAYOUT_EX, IOCTL_DISK_SET_DRIVE_LAYOUT_EX,
    IOCTL_DISK_UPDATE_PROPERTIES, PARTITION_INFORMATION_EX, PARTITION_STYLE_GPT, VOLUME_DISK_EXTENTS,
};
use windows_sys::Win32::System::IO::DeviceIoControl;

// CTL_CODE(IOCTL_VOLUME_BASE, 0, METHOD_BUFFERED, FILE_ANY_ACCESS); not exported by windows-sys
const IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS: u32 = 0x0056_0000;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn last_err(what: &str) -> String {
    let e = unsafe { GetLastError() };
    format!("{what} failed (Win32 error {e})")
}

const ERROR_HANDLE_EOF: u32 = 38;
const ERROR_MORE_DATA: u32 = 234;
const ERROR_NOT_ALL_ASSIGNED: u32 = 1300;

/// The Win32 code inside an error from `last_err` ("... failed (Win32 error N)"), so
/// callers compare numbers: matching "error 234" as text would also match 2340-2349.
fn err_code(e: &str) -> Option<u32> {
    e.strip_suffix(')')?.rsplit_once("Win32 error ")?.1.parse().ok()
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
    usable_start: u64,
    usable_end: u64,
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

    /// The raw table, GPT only.
    fn raw_layout(&self) -> Result<(Vec<u64>, usize), String> {
        let (mut buf, got) = self.layout_raw()?;
        match Self::split_layout(&mut buf, got).0 {
            Some(h) if h.style == PARTITION_STYLE_GPT as u32 => Ok((buf, got)),
            Some(_) => Err("only GPT disks are supported".into()),
            None => Err("short drive layout".into()),
        }
    }

    fn seek(&self, off: u64) -> Result<(), String> {
        if unsafe { SetFilePointerEx(self.h.0, off as i64, null_mut(), FILE_BEGIN) } == 0 {
            return Err(last_err("seek"));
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
        Ok(Layout { usable_start: h.usable_start, usable_end: h.usable_end, parts })
    }

    fn set_part(&self, id: &Guid, start: u64, ptype: Guid) -> Result<(), String> {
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
                e.StartingOffset = start as i64;
                e.Anonymous.Gpt.PartitionType = guid_to_win(ptype);
                found = true;
            }
        }
        if !found {
            return Err(format!("partition {id} not in layout"));
        }
        let size = HEAD + count * ENTRY;
        let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const u8, size) };
        self.h.ioctl(IOCTL_DISK_SET_DRIVE_LAYOUT_EX, bytes, &mut [])?;
        let _ = self.h.ioctl(IOCTL_DISK_UPDATE_PROPERTIES, &[], &mut []);
        Ok(())
    }

    fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<(), String> {
        self.seek(off)?;
        let mut n = 0u32;
        if unsafe { ReadFile(self.h.0, buf.as_mut_ptr(), buf.len() as u32, &mut n, null_mut()) } == 0 || n as usize != buf.len() {
            return Err(last_err(&format!("read at {off}")));
        }
        Ok(())
    }

    fn write_at(&self, off: u64, buf: &[u8]) -> Result<(), String> {
        self.seek(off)?;
        let mut n = 0u32;
        if unsafe { WriteFile(self.h.0, buf.as_ptr(), buf.len() as u32, &mut n, null_mut()) } == 0 || n as usize != buf.len() {
            return Err(last_err(&format!("write at {off}")));
        }
        Ok(())
    }

    fn lock_volume(&self, start: u64) -> Result<(), String> {
        if let Some(h) = lock_volume_at(self.number, start)? {
            self.locks.borrow_mut().push(h);
        }
        Ok(())
    }
}

/// All volume GUID paths (without trailing backslash) with their first extent (disk, offset).
pub fn volumes() -> Vec<(String, u32, u64)> {
    let mut out = Vec::new();
    let mut name = [0u16; 64];
    let fh = unsafe { FindFirstVolumeW(name.as_mut_ptr(), name.len() as u32) };
    if fh == INVALID_HANDLE_VALUE {
        return out;
    }
    loop {
        let len = name.iter().position(|c| *c == 0).unwrap_or(0);
        let path = String::from_utf16_lossy(&name[..len]);
        let dev = path.trim_end_matches('\\').to_string();
        if let Ok(h) = Handle::open(&dev, false, 0) {
            if let Some((disk, off)) = first_extent(&h) {
                out.push((dev, disk, off));
            }
        }
        if unsafe { FindNextVolumeW(fh, name.as_mut_ptr(), name.len() as u32) } == 0 {
            break;
        }
    }
    unsafe { FindVolumeClose(fh) };
    out
}

fn first_extent(h: &Handle) -> Option<(u32, u64)> {
    let mut b = vec![0u64; 64];
    let bytes = unsafe { std::slice::from_raw_parts_mut(b.as_mut_ptr() as *mut u8, 512) };
    h.ioctl(IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, &[], bytes).ok()?;
    let ext = unsafe { &*(b.as_ptr() as *const VOLUME_DISK_EXTENTS) };
    (ext.NumberOfDiskExtents >= 1).then(|| (ext.Extents[0].DiskNumber, ext.Extents[0].StartingOffset as u64))
}

/// Disk number that holds the Windows directory.
pub fn system_disk() -> Option<u32> {
    let windir = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let letter = windir.get(..2)?;
    let h = Handle::open(&format!(r"\\.\{letter}"), false, 0).ok()?;
    first_extent(&h).map(|(d, _)| d)
}

/// Mount points (drive letters) of the volume at disk/offset, for display.
pub fn volume_label_for(disk: u32, start: u64) -> Option<String> {
    let (dev, ..) = volumes().into_iter().find(|(_, d, s)| *d == disk && *s == start)?;
    let mut buf = [0u16; 512];
    let mut n = 0u32;
    let vname = wide(&format!("{dev}\\"));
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

/// Lock and dismount the volume living at disk/offset, if Windows has one mounted there.
/// Returns the handle that holds the lock (None if no volume exists there).
fn lock_volume_at(disk: u32, start: u64) -> Result<Option<Handle>, String> {
    let Some((dev, ..)) = volumes().into_iter().find(|(_, d, s)| *d == disk && *s == start) else {
        return Ok(None);
    };
    let h = Handle::open(&dev, true, 0)?;
    h.ioctl(FSCTL_LOCK_VOLUME, &[], &mut [])
        .map_err(|e| format!("cannot lock {dev} (files open? pagefile?): {e}"))?;
    h.ioctl(FSCTL_DISMOUNT_VOLUME, &[], &mut [])?;
    Ok(Some(h))
}

/// Volume GUID path (no trailing backslash) of the volume at disk/offset.
pub fn volume_at(disk: u32, start: u64) -> Option<String> {
    volumes().into_iter().find(|(_, d, s)| *d == disk && *s == start).map(|(v, ..)| v)
}

// CTL_CODE(FILE_DEVICE_FILE_SYSTEM, 27, METHOD_NEITHER, FILE_ANY_ACCESS)
const FSCTL_GET_VOLUME_BITMAP: u32 = 0x0009_006F;

/// A volume-like device (e.g. a VSS snapshot) opened read-only.
pub struct RawVol(Handle);

impl RawVol {
    pub fn open(path: &str) -> Result<RawVol, String> {
        Ok(RawVol(Handle::open(path, false, 0)?))
    }

    /// NTFS cluster allocation bitmap: (bitmap bytes, cluster count).
    pub fn bitmap(&self) -> Result<(Vec<u8>, u64), String> {
        let mut out = vec![0u64; 2 + 1024]; // header + first guess; grown below
        for _ in 0..4 {
            let bytes = unsafe { std::slice::from_raw_parts_mut(out.as_mut_ptr() as *mut u8, out.len() * 8) };
            match self.0.ioctl(FSCTL_GET_VOLUME_BITMAP, &0i64.to_le_bytes(), bytes) {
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

impl Disk {
    pub fn refresh(&self) {
        let _ = self.h.ioctl(IOCTL_DISK_UPDATE_PROPERTIES, &[], &mut []);
    }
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

/// Enable SeBackupPrivilege (Administrators hold it, disabled) so files in System Volume
/// Information can be opened. Best effort: without it those opens fail with a clear error.
pub fn enable_backup_privilege() {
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
        if LookupPrivilegeValueW(null(), wide("SeBackupPrivilege").as_ptr(), &mut tp.Privileges[0].Luid) != 0 {
            AdjustTokenPrivileges(tok.0, 0, &tp, 0, null_mut(), null_mut());
        }
    }
}
