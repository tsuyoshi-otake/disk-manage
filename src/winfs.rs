//! The Win32 side of `fmove::Fs`: cross-volume file moves for split/merge (#17).
//!
//! Every open uses backup semantics (SeBackup/SeRestore bypass the DACLs, as a
//! backup tool must) and FILE_FLAG_OPEN_REPARSE_POINT, so a link is always the
//! link itself and never what it points to. Files are copied with
//! BackupRead/BackupWrite, which carries everything NTFS keeps for a file (data,
//! alternate streams, EAs, security, reparse data, sparse layout) in one stream.
//! The hash is over the logical data (holes of a sparse file count as zeros), so
//! it does not depend on how either volume allocated the clusters.
#![allow(dead_code)] // shared by both binaries; each uses a subset

use partmove::fmove::{join, Entry, Fs, Hash, Kind};
use partmove::preos::Sha256;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, LocalFree, ERROR_ALREADY_EXISTS, FILETIME, ERROR_NO_MORE_FILES, ERROR_SHARING_VIOLATION,
    GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    BackupRead, BackupWrite, CreateDirectoryW, CreateFileW, FileBasicInfo, FileDispositionInfo, FileFullDirectoryInfo,
    FileFullDirectoryRestartInfo, FlushFileBuffers, GetDiskFreeSpaceExW, GetDiskFreeSpaceW, GetFileAttributesW,
    GetFileInformationByHandle, GetFileInformationByHandleEx, GetFileSizeEx, GetFullPathNameW, GetVolumePathNameW,
    FindClose, FindFirstStreamW, FindNextStreamW, MoveFileExW, ReadFile, SetFileInformationByHandle, SetFileTime,
    WriteFile, BackupSeek, BACKUP_DATA, BACKUP_REPARSE_DATA, BACKUP_SPARSE_BLOCK, BY_HANDLE_FILE_INFORMATION,
    COMPRESSION_FORMAT_DEFAULT, COMPRESSION_FORMAT_NONE, CREATE_NEW, DELETE, FILE_ATTRIBUTE_ARCHIVE,
    FILE_ATTRIBUTE_COMPRESSED, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_ENCRYPTED, FILE_ATTRIBUTE_HIDDEN,
    FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_NOT_CONTENT_INDEXED, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_READONLY,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SPARSE_FILE, FILE_ATTRIBUTE_SYSTEM, FILE_ATTRIBUTE_TEMPORARY,
    FILE_BASIC_INFO, FILE_DISPOSITION_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_FLAG_SEQUENTIAL_SCAN, FILE_FULL_DIR_INFO, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES, GetVolumeInformationW, INVALID_FILE_ATTRIBUTES,
    MOVEFILE_WRITE_THROUGH, OPEN_EXISTING, READ_CONTROL, SYNCHRONIZE, WRITE_DAC, WRITE_OWNER, WIN32_FIND_STREAM_DATA,
    FindStreamInfoStandard,
};
use windows_sys::Win32::Security::{
    GetAce, GetSecurityDescriptorDacl, ACCESS_ALLOWED_ACE, ACL, DACL_SECURITY_INFORMATION, INHERITED_ACE,
};
use windows_sys::Win32::Security::Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT};
use windows_sys::Win32::System::Ioctl::FSCTL_SET_COMPRESSION;
use windows_sys::Win32::System::IO::DeviceIoControl;

// winnt.h; the windows-sys versions sit behind features this crate does not enable
const ACCESS_SYSTEM_SECURITY: u32 = 0x0100_0000;
const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;
const IO_REPARSE_TAG_SYMLINK: u32 = 0xA000_000C;
const ERROR_FILE_NOT_FOUND: u32 = 2;
const ERROR_PATH_NOT_FOUND: u32 = 3;

const BUF: usize = 4 << 20;
/// What SetFileInformationByHandle(FileBasicInfo) can set. Reparse, sparse,
/// compressed and encrypted come with the data (BackupWrite, FSCTLs), not from here.
const SETTABLE: u32 = FILE_ATTRIBUTE_READONLY
    | FILE_ATTRIBUTE_HIDDEN
    | FILE_ATTRIBUTE_SYSTEM
    | FILE_ATTRIBUTE_ARCHIVE
    | FILE_ATTRIBUTE_TEMPORARY
    | FILE_ATTRIBUTE_OFFLINE
    | FILE_ATTRIBUTE_NOT_CONTENT_INDEXED;

/// A sharing/access error is not evidence of an interrupted format.
pub fn is_raw(root: &str) -> bool {
    let path = wide(&format!("{}\\", root.trim_end_matches('\\')));
    let mut name = [0u16; 64];
    let ok = unsafe { GetVolumeInformationW(path.as_ptr(), null_mut(), 0, null_mut(), null_mut(), null_mut(), name.as_mut_ptr(), name.len() as u32) };
    if ok == 0 {
        return unsafe { GetLastError() } == 1005; // ERROR_UNRECOGNIZED_VOLUME
    }
    String::from_utf16_lossy(&name).trim_end_matches('\0') == "RAW"
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn last_err(what: &str) -> String {
    let e = unsafe { GetLastError() };
    format!("{what} failed (Win32 error {e})")
}

/// `p` as a `\\?\` path, so long paths work and nothing is normalized behind our
/// back. A bare volume or drive root gets its trailing backslash: without it,
/// `\\?\Volume{..}` names the volume device rather than its root directory.
fn long(p: &str) -> Result<String, String> {
    let mut s = if p.starts_with(r"\\?\") || p.starts_with(r"\\.\") {
        p.to_string()
    } else {
        let p = if p.len() == 2 && p.ends_with(':') { format!("{p}\\") } else { p.to_string() };
        let w = wide(&p);
        let n = unsafe { GetFullPathNameW(w.as_ptr(), 0, null_mut(), null_mut()) };
        if n == 0 {
            return Err(last_err(&format!("full path of {p}")));
        }
        let mut buf = vec![0u16; n as usize];
        let m = unsafe { GetFullPathNameW(w.as_ptr(), n, buf.as_mut_ptr(), null_mut()) };
        if m == 0 || m >= n {
            return Err(last_err(&format!("full path of {p}")));
        }
        let full = String::from_utf16_lossy(&buf[..m as usize]);
        match full.strip_prefix(r"\\") {
            Some(unc) => format!(r"\\?\UNC\{unc}"),
            None => format!(r"\\?\{full}"),
        }
    };
    if !s[4..].contains('\\') {
        s.push('\\');
    }
    Ok(s)
}

struct H(HANDLE);

impl Drop for H {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

fn open_raw(path: &str, access: u32, share: u32, disp: u32, flags: u32) -> Result<H, u32> {
    let w = wide(&long(path).map_err(|_| ERROR_PATH_NOT_FOUND)?);
    let h = unsafe { CreateFileW(w.as_ptr(), access, share, null(), disp, flags, null_mut()) };
    if h == INVALID_HANDLE_VALUE { Err(unsafe { GetLastError() }) } else { Ok(H(h)) }
}

/// Always the object itself (never a link's target), past its DACL.
fn open(path: &str, access: u32, share: u32) -> Result<H, String> {
    open_raw(path, access, share, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .map_err(|e| format!("open {path} failed (Win32 error {e})"))
}

const SHARE_ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;

/// `open` for reading that leaves the last-access time alone: a last-access of -1
/// tells NTFS not to update it for this handle, so verifying a copy (or listing a
/// directory) does not make it differ from its source. Best effort: on a volume
/// where the attributes cannot be written it is a plain open.
fn open_quiet(path: &str, access: u32, share: u32, extra: u32) -> Result<H, String> {
    let flags = FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT | extra;
    match open_raw(path, access | FILE_WRITE_ATTRIBUTES, share, OPEN_EXISTING, flags) {
        Ok(h) => {
            let keep = FILETIME { dwLowDateTime: u32::MAX, dwHighDateTime: u32::MAX };
            unsafe { SetFileTime(h.0, null(), &keep, null()) };
            Ok(h)
        }
        Err(_) => open_raw(path, access, share, OPEN_EXISTING, flags).map_err(|e| format!("open {path} failed (Win32 error {e})")),
    }
}

fn basic(h: &H, path: &str) -> Result<FILE_BASIC_INFO, String> {
    let mut b: FILE_BASIC_INFO = unsafe { std::mem::zeroed() };
    let sz = size_of::<FILE_BASIC_INFO>() as u32;
    if unsafe { GetFileInformationByHandleEx(h.0, FileBasicInfo, &mut b as *mut _ as *mut c_void, sz) } == 0 {
        return Err(last_err(&format!("attributes of {path}")));
    }
    Ok(b)
}

/// Attributes and all three timestamps of `src` onto `h`. ChangeTime 0 leaves it to
/// the file system; attributes 0 would mean "unchanged", so none-at-all is NORMAL.
fn set_basic(h: &H, src: &FILE_BASIC_INFO, path: &str) -> Result<(), String> {
    let mut b = *src;
    b.ChangeTime = 0;
    b.FileAttributes = match src.FileAttributes & SETTABLE {
        0 => FILE_ATTRIBUTE_NORMAL,
        a => a,
    };
    let sz = size_of::<FILE_BASIC_INFO>() as u32;
    if unsafe { SetFileInformationByHandle(h.0, FileBasicInfo, &b as *const _ as *const c_void, sz) } == 0 {
        return Err(last_err(&format!("set attributes and times of {path}")));
    }
    Ok(())
}

fn set_compression(h: &H, on: bool, path: &str) -> Result<(), String> {
    let fmt: u16 = if on { COMPRESSION_FORMAT_DEFAULT } else { COMPRESSION_FORMAT_NONE };
    let mut n = 0u32;
    let ok = unsafe {
        DeviceIoControl(h.0, FSCTL_SET_COMPRESSION, &fmt as *const u16 as *const c_void, 2, null_mut(), 0, &mut n, null_mut())
    };
    if ok == 0 {
        return Err(last_err(&format!("set compression of {path}")));
    }
    Ok(())
}

fn flush(h: &H, path: &str) -> Result<(), String> {
    if unsafe { FlushFileBuffers(h.0) } == 0 {
        return Err(last_err(&format!("flush {path}")));
    }
    Ok(())
}

/// Best effort, and reports whether the privilege is now enabled.
fn enable_privilege(name: &str) -> bool {
    use windows_sys::Win32::Security::{
        AdjustTokenPrivileges, LookupPrivilegeValueW, LUID_AND_ATTRIBUTES, SE_PRIVILEGE_ENABLED, TOKEN_ADJUST_PRIVILEGES,
        TOKEN_PRIVILEGES,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    const ERROR_NOT_ALL_ASSIGNED: u32 = 1300;
    unsafe {
        let mut tok = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES, &mut tok) == 0 {
            return false;
        }
        let tok = H(tok);
        let mut tp = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES { Luid: std::mem::zeroed(), Attributes: SE_PRIVILEGE_ENABLED }],
        };
        if LookupPrivilegeValueW(null(), wide(name).as_ptr(), &mut tp.Privileges[0].Luid) == 0 {
            return false;
        }
        // reports success even when it assigned nothing; GetLastError tells
        let ok = AdjustTokenPrivileges(tok.0, 0, &tp, 0, null_mut(), null_mut());
        ok != 0 && GetLastError() != ERROR_NOT_ALL_ASSIGNED
    }
}

fn backup_privileges() -> Result<(), String> {
    for p in ["SeBackupPrivilege", "SeRestorePrivilege"] {
        if !enable_privilege(p) {
            return Err(format!("could not enable {p} (needs an elevated prompt)"));
        }
    }
    // restoring a symlink's reparse data needs it; admins hold it
    enable_privilege("SeCreateSymbolicLinkPrivilege");
    Ok(())
}

/// Frees a BackupRead/BackupWrite context; dropped before the handle it uses.
struct Ctx {
    h: HANDLE,
    ctx: *mut c_void,
    write: bool,
}

impl Drop for Ctx {
    fn drop(&mut self) {
        if self.ctx.is_null() {
            return;
        }
        let mut n = 0u32;
        unsafe {
            if self.write {
                BackupWrite(self.h, null(), 0, &mut n, 1, 0, &mut self.ctx);
            } else {
                BackupRead(self.h, null_mut(), 0, &mut n, 1, 0, &mut self.ctx);
            }
        }
    }
}

/// Follows the WIN32_STREAM_ID framing of a backup stream fed in arbitrary
/// chunks and hashes the logical data and the reparse data.
struct Streams {
    hdr: [u8; 20],
    have: usize,
    name_left: u64,
    body_left: u64,
    id: u32,
    /// a sparse block's body starts with its 8-byte offset
    off: [u8; 8],
    off_have: usize,
    pos: u64,
    data: Sha256,
    reparse: Option<Sha256>,
}

static ZEROS: [u8; 65536] = [0; 65536];

impl Streams {
    fn new() -> Streams {
        Streams {
            hdr: [0; 20],
            have: 0,
            name_left: 0,
            body_left: 0,
            id: 0,
            off: [0; 8],
            off_have: 0,
            pos: 0,
            data: Sha256::default(),
            reparse: None,
        }
    }

    fn zeros_to(&mut self, to: u64) {
        while self.pos < to {
            let k = (to - self.pos).min(ZEROS.len() as u64) as usize;
            self.data.update(&ZEROS[..k]);
            self.pos += k as u64;
        }
    }

    fn feed(&mut self, mut b: &[u8]) -> Result<(), String> {
        while !b.is_empty() {
            if self.have < 20 {
                let k = (20 - self.have).min(b.len());
                self.hdr[self.have..self.have + k].copy_from_slice(&b[..k]);
                self.have += k;
                b = &b[k..];
                if self.have == 20 {
                    let h = &self.hdr;
                    self.id = u32::from_le_bytes([h[0], h[1], h[2], h[3]]);
                    let size = i64::from_le_bytes(h[8..16].try_into().unwrap());
                    let name = u32::from_le_bytes([h[16], h[17], h[18], h[19]]);
                    if size < 0 || (self.id == BACKUP_SPARSE_BLOCK && size < 8) {
                        return Err(format!("bad backup stream header (id {} size {size})", self.id));
                    }
                    self.body_left = size as u64;
                    self.name_left = name as u64;
                    self.off_have = 0;
                    self.end_of_stream();
                }
                continue;
            }
            if self.name_left > 0 {
                let k = self.name_left.min(b.len() as u64) as usize;
                self.name_left -= k as u64;
                b = &b[k..];
                self.end_of_stream();
                continue;
            }
            let k = self.body_left.min(b.len() as u64) as usize;
            let (chunk, rest) = b.split_at(k);
            self.body(chunk)?;
            self.body_left -= k as u64;
            b = rest;
            self.end_of_stream();
        }
        Ok(())
    }

    /// The current stream's body was skipped with BackupSeek.
    fn skip_body(&mut self) {
        self.body_left = 0;
        self.end_of_stream();
    }

    fn hashed(&self) -> bool {
        matches!(self.id, BACKUP_DATA | BACKUP_SPARSE_BLOCK | BACKUP_REPARSE_DATA)
    }

    fn end_of_stream(&mut self) {
        if self.have == 20 && self.name_left == 0 && self.body_left == 0 {
            self.have = 0;
        }
    }

    fn body(&mut self, mut c: &[u8]) -> Result<(), String> {
        match self.id {
            BACKUP_DATA => {
                self.data.update(c);
                self.pos += c.len() as u64;
            }
            BACKUP_SPARSE_BLOCK => {
                if self.off_have < 8 {
                    let k = (8 - self.off_have).min(c.len());
                    self.off[self.off_have..self.off_have + k].copy_from_slice(&c[..k]);
                    self.off_have += k;
                    c = &c[k..];
                    if self.off_have == 8 {
                        let off = u64::from_le_bytes(self.off);
                        if off < self.pos {
                            return Err(format!("sparse blocks out of order ({off} < {})", self.pos));
                        }
                        self.zeros_to(off);
                    }
                }
                self.data.update(c);
                self.pos += c.len() as u64;
            }
            BACKUP_REPARSE_DATA => self.reparse.get_or_insert_with(Sha256::default).update(c),
            _ => {}
        }
        Ok(())
    }

    /// `size`: the file's length, so trailing holes count too.
    fn finish(mut self, size: u64) -> Result<Hash, String> {
        if self.have != 0 {
            return Err("backup stream ended inside a stream".into());
        }
        self.zeros_to(size);
        let d = self.data.finish();
        Ok(match self.reparse {
            None => d,
            Some(r) => {
                let mut h = Sha256::default();
                h.update(&d);
                h.update(&r.finish());
                h.finish()
            }
        })
    }
}

fn size_of_handle(h: &H, attrs: u32, path: &str) -> Result<u64, String> {
    if attrs & FILE_ATTRIBUTE_DIRECTORY != 0 {
        return Ok(0);
    }
    let mut n = 0i64;
    if unsafe { GetFileSizeEx(h.0, &mut n) } == 0 {
        return Err(last_err(&format!("size of {path}")));
    }
    Ok(n as u64)
}

/// Copies all of `s` as a backup stream to `d`, following it to hash the data.
fn stream(s: &H, d: &H, src: &str, dst: &str) -> Result<Streams, String> {
    let mut buf = vec![0u8; BUF];
    let mut st = Streams::new();
    let mut rc = Ctx { h: s.0, ctx: null_mut(), write: false };
    let mut wc = Ctx { h: d.0, ctx: null_mut(), write: true };
    loop {
        let mut n = 0u32;
        if unsafe { BackupRead(s.0, buf.as_mut_ptr(), BUF as u32, &mut n, 0, 1, &mut rc.ctx) } == 0 {
            return Err(last_err(&format!("read {src}")));
        }
        if n == 0 {
            break;
        }
        let chunk = &buf[..n as usize];
        st.feed(chunk)?;
        let mut off = 0usize;
        while off < chunk.len() {
            let mut w = 0u32;
            let rest = &chunk[off..];
            if unsafe { BackupWrite(d.0, rest.as_ptr(), rest.len() as u32, &mut w, 0, 1, &mut wc.ctx) } == 0 {
                return Err(last_err(&format!("write {dst}")));
            }
            if w == 0 {
                return Err(format!("write {dst} made no progress"));
            }
            off += w as usize;
        }
    }
    Ok(st)
}

/// Fills `buf` from the backup stream unless it ends first; the count read.
fn read_full(h: &H, buf: &mut [u8], ctx: &mut Ctx, path: &str) -> Result<usize, String> {
    let mut got = 0;
    while got < buf.len() {
        let mut n = 0u32;
        let want = (buf.len() - got) as u32;
        if unsafe { BackupRead(h.0, buf[got..].as_mut_ptr(), want, &mut n, 0, 0, &mut ctx.ctx) } == 0 {
            return Err(last_err(&format!("read {path}")));
        }
        if n == 0 {
            break;
        }
        got += n as usize;
    }
    Ok(got)
}

/// Hashes `s` like `stream` does, without reading what the hash does not cover:
/// BackupRead reads alternate streams through handles of its own, and reading one
/// would bump the file's last-access time past the one the copy was given.
fn hash_stream(s: &H, path: &str) -> Result<Streams, String> {
    let mut buf = vec![0u8; BUF];
    let mut st = Streams::new();
    let mut rc = Ctx { h: s.0, ctx: null_mut(), write: false };
    loop {
        match read_full(s, &mut buf[..20], &mut rc, path)? {
            0 => break,
            20 => st.feed(&buf[..20])?,
            _ => return Err(format!("read {path}: short backup stream header")),
        }
        let name = st.name_left as usize;
        if name > 0 {
            if name > BUF || read_full(s, &mut buf[..name], &mut rc, path)? != name {
                return Err(format!("read {path}: bad backup stream name"));
            }
            st.feed(&buf[..name])?;
        }
        if st.hashed() {
            while st.body_left > 0 {
                let k = st.body_left.min(BUF as u64) as usize;
                if read_full(s, &mut buf[..k], &mut rc, path)? != k {
                    return Err(format!("read {path}: backup stream ended early"));
                }
                st.feed(&buf[..k])?;
            }
        } else if st.body_left > 0 {
            let want = st.body_left;
            let (mut lo, mut hi) = (0u32, 0u32);
            unsafe { BackupSeek(s.0, want as u32, (want >> 32) as u32, &mut lo, &mut hi, &mut rc.ctx) };
            if (hi as u64) << 32 | lo as u64 != want {
                return Err(last_err(&format!("skip a stream of {path}")));
            }
            st.skip_body();
        }
    }
    Ok(st)
}

#[derive(Clone)]
struct Item {
    rel: String,
    attrs: u32,
    tag: u32,
    size: u64,
    /// creation, last access, last write
    times: [i64; 3],
}

impl Item {
    fn kind(&self) -> Kind {
        if self.attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            Kind::Link
        } else if self.attrs & FILE_ATTRIBUTE_DIRECTORY != 0 {
            Kind::Dir
        } else {
            Kind::File
        }
    }
    fn entry(&self) -> Entry {
        let kind = self.kind();
        Entry { rel: self.rel.clone(), kind, size: if kind == Kind::File { self.size } else { 0 } }
    }
}

/// One directory's entries (no `.`/`..`), listed through a backup-semantics
/// handle so a restrictive DACL does not hide anything, and the directory's own
/// times (asked of it: the copies in its parent's index entry can be stale).
fn list(path: &str) -> Result<([i64; 3], Vec<Item>), String> {
    let h = open_quiet(path, FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | SYNCHRONIZE, SHARE_ALL, 0)?;
    let b = basic(&h, path)?;
    let times = [b.CreationTime, b.LastAccessTime, b.LastWriteTime];
    let mut buf = vec![0u64; 8192];
    let bytes = (buf.len() * 8) as u32;
    let mut out = Vec::new();
    let mut class = FileFullDirectoryRestartInfo;
    loop {
        if unsafe { GetFileInformationByHandleEx(h.0, class, buf.as_mut_ptr() as *mut c_void, bytes) } == 0 {
            let error = unsafe { GetLastError() };
            if error == ERROR_NO_MORE_FILES {
                break;
            }
            // An empty NTFS volume root can return FILE_NOT_FOUND on the
            // first query. Confirm emptiness with a separate enumeration.
            // Never mistake an interrupted enumeration for an empty tree.
            if error == ERROR_FILE_NOT_FOUND && class == FileFullDirectoryRestartInfo
                && std::fs::read_dir(long(path)?).is_ok_and(|mut entries| entries.next().is_none())
            {
                break;
            }
            return Err(format!("list {path} failed (Win32 error {error})"));
        }
        class = FileFullDirectoryInfo;
        let base = buf.as_ptr() as *const u8;
        let mut at = 0usize;
        loop {
            // SAFETY: the file system packs 8-aligned FILE_FULL_DIR_INFO records into buf
            let e = unsafe { &*(base.add(at) as *const FILE_FULL_DIR_INFO) };
            let name = unsafe {
                let p = base.add(at + std::mem::offset_of!(FILE_FULL_DIR_INFO, FileName)) as *const u16;
                String::from_utf16_lossy(std::slice::from_raw_parts(p, e.FileNameLength as usize / 2))
            };
            if name != "." && name != ".." {
                // for a reparse point, EaSize holds the reparse tag
                let tag = if e.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 { e.EaSize } else { 0 };
                out.push(Item {
                    rel: name,
                    attrs: e.FileAttributes,
                    tag,
                    size: e.EndOfFile as u64,
                    times: [e.CreationTime, e.LastAccessTime, e.LastWriteTime],
                });
            }
            if e.NextEntryOffset == 0 {
                break;
            }
            at += e.NextEntryOffset as usize;
        }
    }
    Ok((times, out))
}

fn attrs_of(path: &str) -> Result<Option<u32>, String> {
    let a = unsafe { GetFileAttributesW(wide(&long(path)?).as_ptr()) };
    if a == INVALID_FILE_ATTRIBUTES {
        return match unsafe { GetLastError() } {
            ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Ok(None),
            e => Err(format!("attributes of {path} failed (Win32 error {e})")),
        };
    }
    Ok(Some(a))
}

/// Pre-order (a directory, then everything in it), never descending into a
/// reparse point; also the root's own times.
fn walk_items(root: &str, skip: &[&str]) -> Result<([i64; 3], Vec<Item>), String> {
    match attrs_of(root)? {
        None => return Err(format!("{root} not found")),
        Some(a) if a & FILE_ATTRIBUTE_DIRECTORY == 0 => return Err(format!("{root} is not a directory")),
        Some(a) if a & FILE_ATTRIBUTE_REPARSE_POINT != 0 => return Err(format!("{root} is a link, not a directory")),
        Some(_) => {}
    }
    let skipped = |n: &str| skip.iter().any(|s| s.to_lowercase() == n.to_lowercase());
    let mut stack: Vec<Item> = Vec::new();
    let push = |stack: &mut Vec<Item>, prefix: &str, kids: Vec<Item>| {
        for mut k in kids.into_iter().rev() {
            if !prefix.is_empty() {
                k.rel = format!("{prefix}\\{}", k.rel);
            }
            stack.push(k);
        }
    };
    let (root_times, top) = list(root)?;
    push(&mut stack, "", top.into_iter().filter(|k| !skipped(&k.rel)).collect());
    let mut out = Vec::new();
    while let Some(mut it) = stack.pop() {
        if it.kind() == Kind::Dir {
            let kids;
            (it.times, kids) = list(&join(root, &it.rel))?;
            push(&mut stack, &it.rel, kids);
        }
        out.push(it);
    }
    Ok((root_times, out))
}

/// A file the move must refuse, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    /// the full path (root joined with the entry's rel)
    pub path: String,
    pub why: String,
}

impl Problem {
    /// Only an open handle stops it (a PreOS run, where nothing runs, can move it).
    pub fn in_use(&self) -> bool {
        self.why == IN_USE_FILE || self.why == IN_USE_DIR
    }
}

const IN_USE_FILE: &str = "open in another process";
const IN_USE_DIR: &str = "folder is in use by another process";

/// `Fs::walk`, plus every entry the move cannot carry faithfully: EFS-encrypted
/// files, hard-linked files (each name would become its own copy), reparse points
/// other than symlinks and junctions (cloud placeholders, dedup, WOF: their data
/// is not in the file), and anything open in another process (the copy would race
/// its writer, the delete would fail).
pub fn scan(root: &str, skip: &[&str]) -> Result<(Vec<Entry>, Vec<Problem>), String> {
    backup_privileges()?;
    let (_, items) = walk_items(root, skip)?;
    let mut problems = Vec::new();
    for it in &items {
        let path = join(root, &it.rel);
        let mut why = |w: String| problems.push(Problem { path: path.clone(), why: w });
        if it.attrs & FILE_ATTRIBUTE_ENCRYPTED != 0 {
            why("efs-encrypted".into());
            continue;
        }
        if it.attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 && it.tag != IO_REPARSE_TAG_SYMLINK && it.tag != IO_REPARSE_TAG_MOUNT_POINT {
            why(format!("reparse point with tag 0x{:08x} (not a symlink or junction)", it.tag));
            continue;
        }
        if it.kind() == Kind::Dir {
            // fails only when a handle without FILE_SHARE_DELETE is open, as a
            // process's current directory is; change watchers share delete
            match open_raw(&path, DELETE | FILE_READ_ATTRIBUTES, SHARE_ALL, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT) {
                Ok(_) => {}
                Err(ERROR_SHARING_VIOLATION) => why(IN_USE_DIR.into()),
                Err(e) => why(format!("cannot be opened (Win32 error {e})")),
            }
            continue;
        }
        match open_raw(&path, DELETE | GENERIC_READ, 0, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT) {
            Ok(h) => {
                let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
                if unsafe { GetFileInformationByHandle(h.0, &mut info) } == 0 {
                    why(last_err("file information"));
                } else if info.nNumberOfLinks > 1 {
                    why(format!("has {} hard links", info.nNumberOfLinks));
                }
            }
            Err(ERROR_SHARING_VIOLATION) => why(IN_USE_FILE.into()),
            Err(e) => why(format!("cannot be opened exclusively (Win32 error {e})")),
        }
    }
    Ok((items.iter().map(Item::entry).collect(), problems))
}

/// `path` carries at least one alternate data stream (the default `::$DATA`
/// is not counted). Links are never asked — FAT drops them whole anyway.
fn has_ads(path: &str) -> bool {
    let Ok(p) = long(path) else { return false };
    let w = wide(&p);
    let mut data: WIN32_FIND_STREAM_DATA = unsafe { std::mem::zeroed() };
    let h = unsafe { FindFirstStreamW(w.as_ptr(), FindStreamInfoStandard, &mut data as *mut _ as *mut c_void, 0) };
    if h == INVALID_HANDLE_VALUE {
        return false;
    }
    loop {
        let n = data.cStreamName.iter().position(|c| *c == 0).unwrap_or(data.cStreamName.len());
        let name = String::from_utf16_lossy(&data.cStreamName[..n]);
        // stream names arrive as ":<name>:$DATA"; the unnamed one is "::$DATA"
        if name != "::$DATA" {
            unsafe { FindClose(h) };
            return true;
        }
        if unsafe { FindNextStreamW(h, &mut data as *mut _ as *mut c_void) } == 0 {
            break;
        }
    }
    unsafe { FindClose(h) };
    false
}

/// `path`'s DACL holds at least one ACE that is not inherited — a permission
/// FAT32 cannot carry (an all-inherited DACL converts to "everyone" anyway).
fn has_nondefault_acl(path: &str) -> bool {
    let Ok(p) = long(path) else { return false };
    let w = wide(&p);
    let (mut sd, mut dacl) = (null_mut(), null_mut::<ACL>());
    let r = unsafe {
        GetNamedSecurityInfoW(w.as_ptr(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, null_mut(), null_mut(), &mut dacl, null_mut(), &mut sd)
    };
    if r != 0 || sd.is_null() {
        return false;
    }
    let out = (|| {
        let (mut present, mut acl, mut _defaulted) = (0, null_mut::<ACL>(), 0);
        if unsafe { GetSecurityDescriptorDacl(sd, &mut present, &mut acl, &mut _defaulted) } == 0 || present == 0 || acl.is_null() {
            return false;
        }
        let count = unsafe { (*acl).AceCount };
        for i in 0..count as u32 {
            let mut ace: *mut ACCESS_ALLOWED_ACE = null_mut();
            if unsafe { GetAce(acl, i, &mut ace as *mut _ as *mut *mut c_void) } == 0 || ace.is_null() {
                continue;
            }
            if unsafe { (*ace).Header.AceFlags } & INHERITED_ACE as u8 == 0 {
                return true;
            }
        }
        false
    })();
    unsafe { LocalFree(sd) };
    out
}

/// What `scan_fat` hands back: the walk entries, every FAT loss, and the
/// fatal move problems.
pub type FatScan = (Vec<Entry>, Vec<partmove::fsconvert::FatProblem>, Vec<Problem>);

/// `scan` for the NTFS -> FAT32 conversion (#82): the same fatal move
/// problems, plus every entry's FAT losses — what converts with less metadata
/// and what is dropped outright. `winfs::scan`'s EFS/hard-link fatals become
/// `FatProblem`s here: on FAT32 they are accepted losses, not refusals.
pub fn scan_fat(root: &str, skip: &[&str]) -> Result<FatScan, String> {
    use partmove::fsconvert::{FatKind, FatProblem};
    backup_privileges()?;
    let (_, items) = walk_items(root, skip)?;
    let mut losses: Vec<FatProblem> = Vec::new();
    let mut problems = Vec::new();
    for it in &items {
        let path = join(root, &it.rel);
        let kind = it.kind();
        let mut loss = |k: FatKind| losses.push(FatProblem { rel: it.rel.clone(), kind: k });
        let mut fatal = |w: String| problems.push(Problem { path: path.clone(), why: w });
        if it.attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 && it.tag != IO_REPARSE_TAG_SYMLINK && it.tag != IO_REPARSE_TAG_MOUNT_POINT {
            fatal(format!("reparse point with tag 0x{:08x} (not a symlink or junction)", it.tag));
            continue;
        }
        // what can never reach FAT32
        if it.attrs & FILE_ATTRIBUTE_ENCRYPTED != 0 {
            loss(FatKind::Efs);
        }
        if kind == Kind::Link {
            loss(FatKind::Link);
        }
        match partmove::fsconvert::fat_path_bad(&it.rel) {
            Some("path too long") => loss(FatKind::LongPath),
            Some(_) => loss(FatKind::BadName),
            None => {}
        }
        if kind == Kind::File && it.size > partmove::fsconvert::MAX_FAT32_FILE {
            loss(FatKind::TooBig);
        }
        // what converts with less than it has on NTFS
        if it.attrs & FILE_ATTRIBUTE_COMPRESSED != 0 {
            loss(FatKind::Compressed);
        }
        if it.attrs & FILE_ATTRIBUTE_SPARSE_FILE != 0 {
            loss(FatKind::Sparse);
        }
        if kind != Kind::Link {
            if has_ads(&path) {
                loss(FatKind::AltStreams);
            }
            if has_nondefault_acl(&path) {
                loss(FatKind::Acl);
            }
        }
        // the exclusive opens also tell links and in-use apart
        if kind == Kind::Dir {
            match open_raw(&path, DELETE | FILE_READ_ATTRIBUTES, SHARE_ALL, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT) {
                Ok(_) => {}
                Err(ERROR_SHARING_VIOLATION) => fatal("folder is in use by another process".into()),
                Err(e) => fatal(format!("cannot be opened (Win32 error {e})")),
            }
            continue;
        }
        if kind == Kind::Link {
            continue; // a link's target open check is meaningless: it converts to nothing
        }
        match open_raw(&path, DELETE | GENERIC_READ, 0, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT) {
            Ok(h) => {
                let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
                if unsafe { GetFileInformationByHandle(h.0, &mut info) } == 0 {
                    fatal(last_err("file information"));
                } else if info.nNumberOfLinks > 1 {
                    loss(FatKind::HardLink);
                }
                unsafe { CloseHandle(h.0) };
            }
            Err(ERROR_SHARING_VIOLATION) => fatal("open in another process".into()),
            Err(e) => fatal(format!("cannot be opened exclusively (Win32 error {e})")),
        }
    }
    Ok((items.iter().map(Item::entry).collect(), losses, problems))
}

/// Free bytes (for this caller, so quotas count) and the cluster size of the
/// volume holding `root`.
pub fn space(root: &str) -> Result<(u64, u64), String> {
    let mut p = long(root)?;
    if !p.ends_with('\\') {
        p.push('\\');
    }
    let w = wide(&p);
    let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
    if unsafe { GetDiskFreeSpaceExW(w.as_ptr(), &mut avail, &mut total, &mut free) } == 0 {
        return Err(last_err(&format!("free space of {root}")));
    }
    let mut vol = vec![0u16; p.len() + 64];
    if unsafe { GetVolumePathNameW(w.as_ptr(), vol.as_mut_ptr(), vol.len() as u32) } == 0 {
        return Err(last_err(&format!("volume of {root}")));
    }
    let (mut spc, mut bps, mut nf, mut nt) = (0u32, 0u32, 0u32, 0u32);
    if unsafe { GetDiskFreeSpaceW(vol.as_ptr(), &mut spc, &mut bps, &mut nf, &mut nt) } == 0 {
        return Err(last_err(&format!("cluster size of {root}")));
    }
    Ok((avail, spc as u64 * bps as u64))
}

/// `fmove::Fs` on real volumes. `new` enables the backup/restore privileges;
/// the SACL travels too when SeSecurityPrivilege could be enabled.
pub struct WinFs {
    sacl: bool,
    /// Directory timestamps as `walk` saw them (key: lowercased full path). By the
    /// time `dir_meta` runs, deleting the moved children has bumped the source's
    /// last-write time. A re-run after a crash only sees the bumped times.
    dir_times: RefCell<HashMap<String, [i64; 3]>>,
    /// Lowercased rels the NTFS -> FAT32 conversion drops (the accepted
    /// losses); an ancestor's drop covers its whole subtree.
    drops: std::collections::BTreeSet<String>,
    /// Per-volume-root FAT flag cache (a FAT target can only take plain data).
    fat: RefCell<HashMap<String, bool>>,
}

impl WinFs {
    pub fn new() -> Result<WinFs, String> {
        backup_privileges()?;
        Ok(WinFs { sacl: enable_privilege("SeSecurityPrivilege"), dir_times: RefCell::default(), drops: Default::default(), fat: RefCell::default() })
    }

    /// The accepted-loss rels `carries` skips — from the fsconvert journal's
    /// drop set, so a resumed run drops exactly what the plan listed.
    pub fn set_drops(&mut self, d: std::collections::BTreeSet<String>) {
        self.drops = d;
    }

    /// Whether the volume holding `path` is FAT of any flavor: only the
    /// default stream plus basic attributes/timestamps can be written there.
    fn fat_of(&self, path: &str) -> bool {
        let Ok(p) = long(path) else { return false };
        let w = wide(&p);
        let mut vol = vec![0u16; p.len() + 64];
        if unsafe { GetVolumePathNameW(w.as_ptr(), vol.as_mut_ptr(), vol.len() as u32) } == 0 {
            return false; // cannot tell → treat as a full-fidelity target
        }
        let n = vol.iter().position(|c| *c == 0).unwrap_or(vol.len());
        let root = String::from_utf16_lossy(&vol[..n]);
        if let Some(v) = self.fat.borrow().get(&root) {
            return *v;
        }
        let mut fs = [0u16; 64];
        let ok = unsafe {
            GetVolumeInformationW(wide(&root).as_ptr(), null_mut(), 0, null_mut(), null_mut(), null_mut(), fs.as_mut_ptr(), fs.len() as u32)
        };
        let v = ok != 0 && String::from_utf16_lossy(&fs).trim_end_matches('\0').starts_with("FAT");
        self.fat.borrow_mut().insert(root, v);
        v
    }

    fn sec(&self) -> u32 {
        if self.sacl { ACCESS_SYSTEM_SECURITY } else { 0 }
    }

    fn hash_of(&self, path: &str) -> Result<Hash, String> {
        let h = open_quiet(path, GENERIC_READ, FILE_SHARE_READ, FILE_FLAG_SEQUENTIAL_SCAN)?;
        let attrs = basic(&h, path)?.FileAttributes;
        let st = hash_stream(&h, path)?;
        st.finish(size_of_handle(&h, attrs, path)?)
    }

    /// The digest of the default stream only — what `copy_plain` wrote, what
    /// `hash` must compare on a FAT path.
    fn hash_plain(&self, path: &str) -> Result<Hash, String> {
        let h = open_quiet(path, GENERIC_READ, FILE_SHARE_READ, FILE_FLAG_SEQUENTIAL_SCAN)?;
        let mut sha = Sha256::default();
        let mut buf = vec![0u8; 1 << 20];
        loop {
            let mut n = 0u32;
            if unsafe { ReadFile(h.0, buf.as_mut_ptr(), buf.len() as u32, &mut n, null_mut()) } == 0 {
                return Err(last_err(&format!("read {path}")));
            }
            if n == 0 {
                break;
            }
            sha.update(&buf[..n as usize]);
        }
        Ok(sha.finish())
    }

    /// FAT32-side copy: the default stream only — no ADS, ACL, EFS,
    /// compression, sparse or reparse handling exists on FAT. Attributes and
    /// timestamps are the subset FAT honors.
    fn copy_plain(&mut self, src: &str, dst: &str) -> Result<Hash, String> {
        let s = open_quiet(src, GENERIC_READ, FILE_SHARE_READ, FILE_FLAG_SEQUENTIAL_SCAN)?;
        let info = basic(&s, src)?;
        if info.FileAttributes & FILE_ATTRIBUTE_ENCRYPTED != 0 {
            return Err(format!("{src} is efs-encrypted; it is not copied"));
        }
        let d = match open_raw(dst, GENERIC_WRITE | GENERIC_READ, 0, CREATE_NEW, FILE_FLAG_BACKUP_SEMANTICS) {
            Ok(d) => d,
            Err(e) => return Err(format!("create {dst} failed (Win32 error {e})")),
        };
        // from here dst is ours: any failure removes it
        let r = (|| {
            let mut sha = Sha256::default();
            let mut buf = vec![0u8; 1 << 20];
            loop {
                let mut n = 0u32;
                if unsafe { ReadFile(s.0, buf.as_mut_ptr(), buf.len() as u32, &mut n, null_mut()) } == 0 {
                    return Err(last_err(&format!("read {src}")));
                }
                if n == 0 {
                    break;
                }
                sha.update(&buf[..n as usize]);
                let mut off = 0usize;
                while off < n as usize {
                    let mut w = 0u32;
                    if unsafe { WriteFile(d.0, buf[off..].as_ptr(), (n as usize - off) as u32, &mut w, null_mut()) } == 0 {
                        return Err(last_err(&format!("write {dst}")));
                    }
                    if w == 0 {
                        return Err(format!("write {dst} wrote nothing"));
                    }
                    off += w as usize;
                }
            }
            set_basic(&d, &info, dst)?;
            flush(&d, dst)?;
            Ok(sha.finish())
        })();
        if r.is_err() {
            drop(d);
            let _ = self.remove(dst);
        }
        r
    }

    /// Everything after `d` exists: the streams, compression, then the
    /// attributes and timestamps last (writing would bump them), flushed.
    fn fill(&self, s: &H, d: &H, info: &FILE_BASIC_INFO, src: &str, dst: &str) -> Result<Hash, String> {
        let a = info.FileAttributes;
        let link = a & FILE_ATTRIBUTE_REPARSE_POINT != 0;
        if !link {
            // compress before the data goes in; undo a compressed parent's inheritance
            let want = a & FILE_ATTRIBUTE_COMPRESSED != 0;
            let has = basic(d, dst)?.FileAttributes & FILE_ATTRIBUTE_COMPRESSED != 0;
            if want != has {
                set_compression(d, want, dst)?;
            }
        }
        let st = stream(s, d, src, dst)?;
        let hash = st.finish(size_of_handle(s, a, src)?)?;
        set_basic(d, info, dst)?;
        flush(d, dst)?;
        Ok(hash)
    }
}

impl Fs for WinFs {
    fn walk(&self, root: &str, skip: &[&str]) -> Result<Vec<Entry>, String> {
        let (root_times, items) = walk_items(root, skip)?;
        let mut t = self.dir_times.borrow_mut();
        t.insert(root.to_lowercase(), root_times);
        for it in items.iter().filter(|i| i.kind() == Kind::Dir) {
            t.insert(join(root, &it.rel).to_lowercase(), it.times);
        }
        Ok(items.iter().map(Item::entry).collect())
    }

    fn exists(&self, path: &str) -> Result<bool, String> {
        Ok(attrs_of(path)?.is_some())
    }

    fn mkdir(&mut self, path: &str) -> Result<(), String> {
        match attrs_of(path)? {
            Some(a) if a & FILE_ATTRIBUTE_REPARSE_POINT != 0 => Err(format!("{path} exists and is a link")),
            Some(a) if a & FILE_ATTRIBUTE_DIRECTORY != 0 => Ok(()),
            Some(_) => Err(format!("{path} exists and is not a directory")),
            None => {
                if unsafe { CreateDirectoryW(wide(&long(path)?).as_ptr(), null()) } == 0 {
                    let e = unsafe { GetLastError() };
                    // lost a race with ourselves only; re-check what is there
                    if e == ERROR_ALREADY_EXISTS && attrs_of(path)?.is_some_and(|a| a & FILE_ATTRIBUTE_DIRECTORY != 0) {
                        return Ok(());
                    }
                    return Err(format!("create directory {path} failed (Win32 error {e})"));
                }
                Ok(())
            }
        }
    }

    fn copy(&mut self, src: &str, dst: &str) -> Result<Hash, String> {
        if self.fat_of(dst) {
            // FAT holds the default stream only — plain data + basic meta
            return self.copy_plain(src, dst);
        }
        let sec = self.sec();
        // share read only: no writer may change the data between the copy and the hash
        let s = open_quiet(src, GENERIC_READ | READ_CONTROL | sec, FILE_SHARE_READ, FILE_FLAG_SEQUENTIAL_SCAN)?;
        let info = basic(&s, src)?;
        let a = info.FileAttributes;
        if a & FILE_ATTRIBUTE_ENCRYPTED != 0 {
            return Err(format!("{src} is efs-encrypted; it is not copied"));
        }
        let access = GENERIC_WRITE | GENERIC_READ | WRITE_OWNER | WRITE_DAC | sec;
        let flags = FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT;
        // a directory link (junction, directory symlink) must be a directory before its reparse data goes on
        let d = if a & FILE_ATTRIBUTE_DIRECTORY != 0 {
            if unsafe { CreateDirectoryW(wide(&long(dst)?).as_ptr(), null()) } == 0 {
                return Err(last_err(&format!("create {dst}")));
            }
            open_raw(dst, access, 0, OPEN_EXISTING, flags)
        } else {
            open_raw(dst, access, 0, CREATE_NEW, flags)
        };
        let d = match d {
            Ok(d) => d,
            Err(e) => {
                if a & FILE_ATTRIBUTE_DIRECTORY != 0 {
                    let _ = self.remove(dst);
                }
                return Err(format!("create {dst} failed (Win32 error {e})"));
            }
        };
        // from here dst is ours: any failure removes it
        let r = self.fill(&s, &d, &info, src, dst);
        if r.is_err() {
            drop(d);
            let _ = self.remove(dst);
        }
        r
    }

    fn hash(&self, path: &str) -> Result<Hash, String> {
        match attrs_of(path)? {
            Some(a) if a & FILE_ATTRIBUTE_REPARSE_POINT != 0 => self.hash_of(path),
            // a non-link's digest is its logical data — identical on NTFS and
            // FAT, so cross-filesystem verify still matches
            _ => self.hash_plain(path),
        }
    }

    fn rename(&mut self, from: &str, to: &str) -> Result<(), String> {
        let (f, t) = (wide(&long(from)?), wide(&long(to)?));
        if unsafe { MoveFileExW(f.as_ptr(), t.as_ptr(), MOVEFILE_WRITE_THROUGH) } == 0 {
            return Err(last_err(&format!("rename {from} to {to}")));
        }
        // WRITE_THROUGH does not cover a same-volume rename: flush the directory
        // that now holds the name, so it is on disk before the source is deleted
        // on the other volume
        let parent = to.rsplit_once('\\').map(|(p, _)| p).ok_or(format!("{to} has no parent"))?;
        let h = open(parent, GENERIC_WRITE, SHARE_ALL)?;
        flush(&h, parent)
    }

    fn remove(&mut self, path: &str) -> Result<(), String> {
        let h = match open_raw(
            path,
            DELETE | FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES,
            SHARE_ALL,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
        ) {
            Ok(h) => h,
            Err(ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) => return Ok(()),
            Err(e) => return Err(format!("open {path} for delete failed (Win32 error {e})")),
        };
        let info = basic(&h, path)?;
        let ro = info.FileAttributes & FILE_ATTRIBUTE_READONLY != 0;
        let keep_times = FILE_BASIC_INFO { FileAttributes: info.FileAttributes & !FILE_ATTRIBUTE_READONLY, ..info };
        if ro {
            set_basic(&h, &keep_times, path)?;
        }
        let d = FILE_DISPOSITION_INFO { DeleteFile: 1 };
        let sz = size_of::<FILE_DISPOSITION_INFO>() as u32;
        if unsafe { SetFileInformationByHandle(h.0, FileDispositionInfo, &d as *const _ as *const c_void, sz) } == 0 {
            // a non-empty directory ends up here; leave it as it was
            let e = last_err(&format!("delete {path}"));
            if ro {
                let _ = set_basic(&h, &info, path);
            }
            return Err(e);
        }
        Ok(())
    }

    fn dir_meta(&mut self, src: &str, dst: &str) -> Result<(), String> {
        let sec = self.sec();
        let s = open_quiet(src, GENERIC_READ | READ_CONTROL | sec, SHARE_ALL, 0)?;
        let mut info = basic(&s, src)?;
        if let Some([c, a, w]) = self.dir_times.borrow().get(&src.to_lowercase()) {
            (info.CreationTime, info.LastAccessTime, info.LastWriteTime) = (*c, *a, *w);
        }
        if self.fat_of(dst) {
            // FAT dirs take attributes and times only — no ACLs/streams exist
            let d = open(dst, GENERIC_WRITE | GENERIC_READ, SHARE_ALL)?;
            if basic(&d, dst)?.FileAttributes & FILE_ATTRIBUTE_DIRECTORY == 0 {
                return Err(format!("{dst} is not a directory"));
            }
            set_basic(&d, &info, dst)?;
            return flush(&d, dst);
        }
        let d = open(dst, GENERIC_WRITE | GENERIC_READ | WRITE_OWNER | WRITE_DAC | sec, SHARE_ALL)?;
        if basic(&d, dst)?.FileAttributes & FILE_ATTRIBUTE_DIRECTORY == 0 {
            return Err(format!("{dst} is not a directory"));
        }
        // a directory's backup stream: security, EAs, alternate streams
        stream(&s, &d, src, dst)?;
        // only sets the default for files created later; the moved files kept their own
        let want = info.FileAttributes & FILE_ATTRIBUTE_COMPRESSED != 0;
        if want != (basic(&d, dst)?.FileAttributes & FILE_ATTRIBUTE_COMPRESSED != 0) {
            set_compression(&d, want, dst)?;
        }
        set_basic(&d, &info, dst)?;
        flush(&d, dst)
    }

    fn check_stage_path(&self, path: &str) -> Result<(), String> {
        let p = long(path)?;
        let mut parts = p[4..].split('\\');
        let mut prefix = format!(r"\\?\{}", parts.next().unwrap_or_default());
        for name in parts.filter(|s| !s.is_empty()) {
            if name == "." || name == ".." || name.contains([':', '/']) {
                return Err(format!("invalid stage path {path}"));
            }
            prefix.push('\\');
            prefix.push_str(name);
            if attrs_of(&prefix)?.is_some_and(|a| a & FILE_ATTRIBUTE_REPARSE_POINT != 0 || a & FILE_ATTRIBUTE_DIRECTORY == 0) {
                return Err(format!("stage path crosses a link or file: {prefix}"));
            }
        }
        Ok(())
    }

    fn create_marker(&mut self, path: &str, value: &str) -> Result<(), String> {
        use std::io::Write as _;
        let p = long(path)?;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&p)
            .map_err(|e| format!("create stage marker {path}: {e}"))?;
        f.write_all(value.as_bytes())
            .and_then(|_| f.sync_all())
            .map_err(|e| format!("write stage marker {path}: {e}"))
    }

    fn marker(&self, path: &str) -> Result<Option<String>, String> {
        let p = long(path)?;
        if attrs_of(path)?.is_some_and(|a| a & FILE_ATTRIBUTE_REPARSE_POINT != 0 || a & FILE_ATTRIBUTE_DIRECTORY != 0) {
            return Err(format!("invalid stage marker {path}"));
        }
        match std::fs::read_to_string(&p) {
            Ok(v) => Ok(Some(v)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("read stage marker {path}: {e}")),
        }
    }

    fn carries(&self, e: &Entry, dst: &str) -> bool {
        // the entry or one of its ancestors sits in the accepted-loss drop set
        let mut p = e.rel.to_lowercase();
        loop {
            if self.drops.contains(&p) {
                return false;
            }
            let Some((a, _)) = p.rsplit_once('\\') else { break };
            p = a.to_string();
        }
        // a link can never land on a FAT volume
        e.kind != Kind::Link || !self.fat_of(dst)
    }
}
