//! fmifs.dll `FormatEx`: the formatting engine format.com and Disk Management call.
//!
//! Why fmifs and not VDS: the VDS format (`IVdsDiskPartitionMF::FormatPartition`) goes
//! through vds.exe — a second process and a COM vtable chain for what is one call — and
//! format.com/diskpart/PowerShell are off the table for a tool that manages disks itself.
//! fmifs is undocumented but stable since NT4 and is where the OS's own formatting lives;
//! raw-dylib binds it without an import library, like vssapi in src/vss.rs.
//!
//! FormatEx locks and dismounts the volume itself and reports only through the callback;
//! the function returns VOID, so success is the boolean the DONE callback carries.

use std::cell::RefCell;
use std::ffi::c_void;
use std::ptr::null;

// FMIFS_MEDIA_FLAG (fmifs.h): what ulib is told to format for.
const FMIFS_REMOVABLE: u32 = 11;
const FMIFS_HARDDISK: u32 = 12;

// CALLBACKCOMMAND values the run reads. PROGRESS carries a PULONG percent; DONE a
// BOOLEAN success flag — the only result FormatEx gives; OUTPUT a TEXTOUTPUT message;
// the rest are refusal reasons worth more than the generic "failed".
const PROGRESS: u32 = 0;
const INSUFFICIENTRIGHTS: u32 = 6;
const FSNOTSUPPORTED: u32 = 7;
const VOLUMEINUSE: u32 = 8;
const DONE: u32 = 11;
const OUTPUT: u32 = 14;
const CLUSTERSIZETOOSMALL: u32 = 16;

#[link(name = "fmifs", kind = "raw-dylib")]
unsafe extern "system" {
    fn FormatEx(
        root: *const u16,
        media: u32,
        fs: *const u16,
        label: *const u16,
        quick: u8,
        cluster: u32,
        cb: extern "system" fn(u32, u32, *mut c_void) -> u8,
    );
}

thread_local! {
    // FormatEx gives the callback no context pointer; it runs synchronously on the
    // calling thread, so thread-locals carry the state for this one call.
    static ON_PROGRESS: RefCell<Box<dyn FnMut(u32)>> = RefCell::new(Box::new(|_| {}));
    static LINES: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    static REASON: RefCell<Option<String>> = const { RefCell::new(None) };
}

fn reason(msg: &str) {
    REASON.with(|r| {
        let mut r = r.borrow_mut();
        if r.is_none() {
            *r = Some(msg.to_string());
        }
    });
}

extern "system" fn on_cmd(cmd: u32, _sub: u32, info: *mut c_void) -> u8 {
    match cmd {
        PROGRESS => {
            let pct = if info.is_null() {
                0
            } else {
                unsafe { *(info as *const u32) }
            };
            ON_PROGRESS.with(|f| (f.borrow_mut())(pct.min(100)));
        }
        DONE => {
            if info.is_null() || unsafe { *(info as *const u8) } == 0 {
                reason("the file system driver failed to write the volume");
            }
        }
        VOLUMEINUSE => reason("the volume is in use (files are open on it)"),
        FSNOTSUPPORTED => reason("this file system is not supported on the volume"),
        INSUFFICIENTRIGHTS => reason("insufficient rights (run elevated)"),
        CLUSTERSIZETOOSMALL => reason("the cluster size is too small"),
        // TEXTOUTPUT { ULONG Lines; PCHAR Output }: the fs driver's messages, as one
        // ANSI string; kept for the run log / the error when format fails
        OUTPUT if !info.is_null() => {
            let out = unsafe { *((info as *const usize).add(1)) as *const u8 };
            if !out.is_null() {
                let s = unsafe { std::ffi::CStr::from_ptr(out as *const _) }
                    .to_string_lossy()
                    .trim()
                    .to_string();
                if !s.is_empty() {
                    LINES.with(|v| v.borrow_mut().push(s));
                }
            }
        }
        _ => {}
    }
    1 // TRUE: continue
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// Format `root` ("X:" or a \\?\Volume{guid} path — FormatEx resolves mount points
/// itself) as `fs` ("NTFS" | "FAT32" | "EXFAT"), quick or full. `removable` picks the
/// FMIFS media flag. Calls `progress(0..100)` as the driver reports, then resolves the
/// DONE callback's verdict.
/// `cluster` = bytes per allocation unit, or 0 for the fs driver's default.
pub fn format(
    root: &str,
    fs: &str,
    label: Option<&str>,
    quick: bool,
    removable: bool,
    cluster: u32,
    progress: impl FnMut(u32) + 'static,
) -> Result<(), String> {
    let fs = match fs.to_ascii_uppercase().as_str() {
        ok @ ("NTFS" | "FAT32" | "EXFAT") => ok.to_string(),
        _ => return Err(format!("unsupported file system {fs:?}")),
    };
    let root = wide(&format!("{}\\", root.trim_end_matches('\\')));
    let fsn = wide(&fs);
    let lab = label.map(wide);
    LINES.with(|v| v.borrow_mut().clear());
    REASON.with(|r| *r.borrow_mut() = None);
    ON_PROGRESS.with(|f| *f.borrow_mut() = Box::new(progress));
    unsafe {
        FormatEx(
            root.as_ptr(),
            if removable {
                FMIFS_REMOVABLE
            } else {
                FMIFS_HARDDISK
            },
            fsn.as_ptr(),
            lab.as_ref().map_or(null(), |l| l.as_ptr()),
            quick as u8,
            cluster, // 0: the fs picks its default
            on_cmd,
        );
    }
    ON_PROGRESS.with(|f| *f.borrow_mut() = Box::new(|_| {}));
    match REASON.with(|r| r.borrow_mut().take()) {
        None => Ok(()),
        Some(e) => Err(match LINES.with(|v| v.borrow().last().cloned()) {
            Some(d) => format!("{e}: {d}"),
            None => e,
        }),
    }
}
