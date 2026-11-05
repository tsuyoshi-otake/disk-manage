//! VSS requester: one snapshot set for all the volumes being cloned, with the VSS writers involved
//! (IVssBackupComponents).
//!
//! windows-sys has no VSS bindings, and the `windows` crate would add a second binding stack
//! (windows-core and its proc-macro crates) for a dozen calls. So the two vssapi.dll exports are
//! declared here and the COM interfaces are called through their vtables. The slot numbers follow
//! the declaration order in the SDK's vsbackup.h and vss.h.
#![allow(dead_code)] // also used by examples/vss_probe.rs

use partmove::guid::Guid;
use std::ffi::c_void;
use std::fmt;
use std::ptr::{null, null_mut};
use windows_sys::core::{BSTR, GUID, HRESULT};
use windows_sys::Win32::Foundation::{SysFreeString, E_INVALIDARG, RPC_E_CHANGED_MODE, RPC_E_TOO_LATE};
use windows_sys::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoInitializeSecurity, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED,
    EOAC_DYNAMIC_CLOAKING, RPC_C_AUTHN_LEVEL_PKT_PRIVACY, RPC_C_IMP_LEVEL_IDENTIFY,
};

const VSS_CTX_BACKUP: i32 = 0;
const VSS_CTX_ALL: i32 = -1; // 0xffffffff
const VSS_VOLSNAP_ATTR_NO_AUTORECOVERY: i32 = 0x2;
const VSS_BT_COPY: i32 = 5;
const VSS_S_ASYNC_FINISHED: HRESULT = 0x0004_230A;
const VSS_WS_STABLE: i32 = 1;
const VSS_WS_WAITING_FOR_BACKUP_COMPLETE: i32 = 5;

/// Writers involved, non-persistent and auto-release (VSS_CTX_BACKUP): the snapshots exist only
/// while the backup components object does, and VSS deletes them even if this process dies
/// (asynchronously — the dead-client sweep can take several minutes).
/// Auto-recovery is off: with it, writers may change the snapshot after it is taken, and the
/// shadow copy optimization writer deletes whatever FilesNotToSnapshot lists from it
/// (%windir%\SoftwareDistribution, Outlook .ost files, ...), which would then be missing from the
/// clone.
pub const CONTEXT: i32 = VSS_CTX_BACKUP | VSS_VOLSNAP_ATTR_NO_AUTORECOVERY;

// IVssBackupComponents vtable slots (0-2 are IUnknown)
const INITIALIZE_FOR_BACKUP: usize = 5;
const SET_BACKUP_STATE: usize = 6;
const GATHER_WRITER_METADATA: usize = 9;
const PREPARE_FOR_BACKUP: usize = 14;
const ABORT_BACKUP: usize = 15;
const GATHER_WRITER_STATUS: usize = 16;
const GET_WRITER_STATUS_COUNT: usize = 17;
const FREE_WRITER_STATUS: usize = 18;
const GET_WRITER_STATUS: usize = 19;
const BACKUP_COMPLETE: usize = 27;
const SET_CONTEXT: usize = 35;
const START_SNAPSHOT_SET: usize = 36;
const ADD_TO_SNAPSHOT_SET: usize = 37;
const DO_SNAPSHOT_SET: usize = 38;
const DELETE_SNAPSHOTS: usize = 39;
const GET_SNAPSHOT_PROPERTIES: usize = 42;
// IVssAsync
const ASYNC_WAIT: usize = 4;
const ASYNC_QUERY_STATUS: usize = 5;

// VSS_OBJECT_TYPE (vss.h)
const VSS_OBJECT_SNAPSHOT: i32 = 3;
// VSS_MGMT_OBJECT_TYPE (vsmgmt.h)
const VSS_MGMT_OBJECT_DIFF_AREA: i32 = 3;

/// vsmgmt.h — CLSID_VssSnapshotMgmt (the VSS management COM object)
const CLSID_VSS_SNAPSHOT_MGMT: GUID = GUID::from_u128(0x0B5A2C52_3EB9_470A_96E2_6C6D4570E40F);
/// IID_IVssSnapshotMgmt
const IID_VSS_SNAPSHOT_MGMT: GUID = GUID::from_u128(0xFA7DF749_66E7_4986_A27F_E2F04AE53772);
/// IID_IVssDifferentialSoftwareSnapshotMgmt
const IID_VSS_DIFF_SOFTWARE_SNAPSHOT_MGMT: GUID = GUID::from_u128(0x214A0F28_B737_4026_B847_4F9E37D79529);
/// the Microsoft Software Shadow Copy Provider — the provider that keeps
/// persistent restore-point shadow copies on the volume itself
const VSS_SW_PROVIDER: GUID = GUID::from_u128(0xB5946137_7B9F_4925_AF80_51ABD60B20D5);

// IVssSnapshotMgmt slots
const GET_PROVIDER_MGMT_INTERFACE: usize = 3;
const QUERY_SNAPSHOTS_BY_VOLUME: usize = 5;
// IVssDifferentialSoftwareSnapshotMgmt slots
const QUERY_DIFF_AREAS_ON_VOLUME: usize = 7;
const QUERY_DIFF_AREAS_FOR_SNAPSHOT: usize = 8;
// IVssEnumObject and IVssEnumMgmtObject both put Next right after IUnknown
const ENUM_NEXT: usize = 3;

/// VSS_SNAPSHOT_PROP
#[repr(C)]
struct SnapshotProp {
    snapshot_id: GUID,
    snapshot_set_id: GUID,
    snapshots_count: i32,
    device_object: *mut u16,
    original_volume_name: *mut u16,
    originating_machine: *mut u16,
    service_machine: *mut u16,
    exposed_name: *mut u16,
    exposed_path: *mut u16,
    provider_id: GUID,
    attributes: i32,
    creation_timestamp: i64,
    status: i32,
}

// raw-dylib: no import library needed (the SDK's headers only wrap these in inline functions)
#[link(name = "vssapi", kind = "raw-dylib")]
unsafe extern "system" {
    fn CreateVssBackupComponentsInternal(backup: *mut *mut c_void) -> HRESULT;
    fn VssFreeSnapshotPropertiesInternal(prop: *mut SnapshotProp);
}

const NO_GUID: GUID = GUID::from_u128(0);

/// An owned COM interface pointer, released on drop.
struct Com(*mut c_void);

impl Com {
    /// Vtable entry `i` as a function pointer of type `F`.
    unsafe fn method<F>(&self, i: usize) -> F {
        unsafe { std::mem::transmute_copy(&*(*(self.0 as *const *const usize)).add(i)) }
    }
}

/// Call vtable entry `slot` of `com` with `this` and the given (value => type) arguments.
macro_rules! vcall {
    ($com:expr, $slot:expr $(, $a:expr => $t:ty)*) => {{
        let f: unsafe extern "system" fn(*mut c_void $(, $t)*) -> HRESULT = unsafe { $com.method($slot) };
        unsafe { f($com.0 $(, $a)*) }
    }};
}

impl Drop for Com {
    fn drop(&mut self) {
        let release: unsafe extern "system" fn(*mut c_void) -> u32 = unsafe { self.method(2) };
        unsafe { release(self.0) };
    }
}

/// HRESULT in hex, with the name of the common VSS ones.
pub fn hresult(hr: HRESULT) -> String {
    let name = match hr as u32 {
        0x8004_2301 => "VSS_E_BAD_STATE",
        0x8004_2302 => "VSS_E_UNEXPECTED",
        0x8004_2306 => "VSS_E_PROVIDER_VETO",
        0x8004_2308 => "VSS_E_OBJECT_NOT_FOUND",
        0x8004_230C => "VSS_E_VOLUME_NOT_SUPPORTED",
        0x8004_230E => "VSS_E_VOLUME_NOT_SUPPORTED_BY_PROVIDER",
        0x8004_230F => "VSS_E_UNEXPECTED_PROVIDER_ERROR",
        0x8004_2312 => "VSS_E_MAXIMUM_NUMBER_OF_VOLUMES_REACHED",
        0x8004_2313 => "VSS_E_FLUSH_WRITES_TIMEOUT",
        0x8004_2314 => "VSS_E_HOLD_WRITES_TIMEOUT",
        0x8004_2315 => "VSS_E_UNEXPECTED_WRITER_ERROR",
        0x8004_2316 => "VSS_E_SNAPSHOT_SET_IN_PROGRESS",
        0x8004_2317 => "VSS_E_MAXIMUM_NUMBER_OF_SNAPSHOTS_REACHED",
        0x8004_2318 => "VSS_E_WRITER_INFRASTRUCTURE",
        0x8004_2319 => "VSS_E_WRITER_NOT_RESPONDING",
        0x8004_231B => "VSS_E_UNSUPPORTED_CONTEXT",
        0x8004_231F => "VSS_E_INSUFFICIENT_STORAGE",
        0x8004_23F0 => "VSS_E_WRITERERROR_INCONSISTENTSNAPSHOT",
        0x8004_23F1 => "VSS_E_WRITERERROR_OUTOFRESOURCES",
        0x8004_23F2 => "VSS_E_WRITERERROR_TIMEOUT",
        0x8004_23F3 => "VSS_E_WRITERERROR_RETRYABLE",
        0x8004_23F4 => "VSS_E_WRITERERROR_NONRETRYABLE",
        0x8004_23F5 => "VSS_E_WRITERERROR_RECOVERY_FAILED",
        0x8007_0005 => "E_ACCESSDENIED",
        _ => return format!("{:#010x}", hr as u32),
    };
    format!("{:#010x} {name}", hr as u32)
}

fn check(hr: HRESULT, what: &str) -> Result<(), String> {
    if hr < 0 { Err(format!("VSS {what} failed: {}", hresult(hr))) } else { Ok(()) }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

unsafe fn from_wide(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut n = 0;
    while unsafe { *p.add(n) } != 0 {
        n += 1;
    }
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, n) })
}

fn guid(g: GUID) -> Guid {
    let mut b = [0u8; 16];
    b[0..4].copy_from_slice(&g.data1.to_le_bytes());
    b[4..6].copy_from_slice(&g.data2.to_le_bytes());
    b[6..8].copy_from_slice(&g.data3.to_le_bytes());
    b[8..16].copy_from_slice(&g.data4);
    Guid(b)
}

fn init_com() -> Result<(), String> {
    let hr = unsafe { CoInitializeEx(null(), COINIT_MULTITHREADED as u32) };
    if hr < 0 && hr != RPC_E_CHANGED_MODE {
        return Err(format!("CoInitializeEx failed: {}", hresult(hr)));
    }
    // Writers call back into the requester (IVssWriterCallback) under their own service accounts;
    // with the default security they get E_ACCESSDENIED (VSS event 8194). Same settings as vshadow.
    let hr = unsafe {
        CoInitializeSecurity(
            null_mut(),
            -1,
            null(),
            null(),
            RPC_C_AUTHN_LEVEL_PKT_PRIVACY,
            RPC_C_IMP_LEVEL_IDENTIFY,
            null(),
            EOAC_DYNAMIC_CLOAKING as u32,
            null(),
        )
    };
    if hr < 0 && hr != RPC_E_TOO_LATE {
        return Err(format!("CoInitializeSecurity failed: {}", hresult(hr)));
    }
    Ok(())
}

/// Call a method that starts an IVssAsync operation, and wait until it has finished.
fn run_async(bc: &Com, slot: usize, what: &str) -> Result<(), String> {
    let mut a = null_mut();
    check(vcall!(bc, slot, &mut a => *mut *mut c_void), what)?;
    let a = Com(a);
    check(vcall!(a, ASYNC_WAIT, u32::MAX => u32), what)?;
    let mut hr = 0;
    check(vcall!(a, ASYNC_QUERY_STATUS, &mut hr => *mut HRESULT, null_mut() => *mut i32), what)?;
    check(hr, what)?;
    if hr != VSS_S_ASYNC_FINISHED {
        return Err(format!("VSS {what} did not finish ({})", hresult(hr)));
    }
    Ok(())
}

const STATES: [&str; 16] = [
    "unknown",
    "stable",
    "waiting for freeze",
    "waiting for thaw",
    "waiting for post-snapshot",
    "waiting for backup complete",
    "failed at identify",
    "failed at prepare backup",
    "failed at prepare snapshot",
    "failed at freeze",
    "failed at thaw",
    "failed at post-snapshot",
    "failed at backup complete",
    "failed at pre-restore",
    "failed at post-restore",
    "failed at backup shutdown",
];

/// A writer as GetWriterStatus reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Writer {
    pub name: String,
    /// VSS_WRITER_STATE
    pub state: i32,
    pub error: HRESULT,
}

impl Writer {
    /// It did its part: stable, or waiting for BackupComplete after the snapshot, with no error.
    pub fn ok(&self) -> bool {
        matches!(self.state, VSS_WS_STABLE | VSS_WS_WAITING_FOR_BACKUP_COMPLETE) && self.error >= 0
    }
}

impl fmt::Display for Writer {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let state = usize::try_from(self.state).ok().and_then(|s| STATES.get(s)).unwrap_or(&"unknown state");
        write!(f, "'{}': {state} ({})", self.name, if self.error == 0 { "no error".into() } else { hresult(self.error) })
    }
}

/// A VSS snapshot set. Dropping it without `complete` aborts the backup; either way the release
/// of the backup components object deletes the snapshots.
pub struct SnapshotSet {
    bc: Com,
    pub id: Guid,
    /// (volume as given, snapshot device \\?\GLOBALROOT\Device\HarddiskVolumeShadowCopyN)
    pub snapshots: Vec<(String, String)>,
    /// writer states right after the snapshot
    pub writers: Vec<Writer>,
    completed: bool,
}

impl SnapshotSet {
    /// Snapshot all `volumes` (volume GUID paths or drive letters, with or without the trailing
    /// backslash) at one instant, with the writers involved: InitializeForBackup, SetContext,
    /// SetBackupState, GatherWriterMetadata, StartSnapshotSet, AddToSnapshotSet,
    /// PrepareForBackup, DoSnapshotSet, then GatherWriterStatus.
    pub fn create(volumes: &[String], context: i32) -> Result<SnapshotSet, String> {
        init_com()?;
        let mut bc = null_mut();
        check(unsafe { CreateVssBackupComponentsInternal(&mut bc) }, "CreateVssBackupComponents")?;
        let mut set = SnapshotSet { bc: Com(bc), id: guid(NO_GUID), snapshots: Vec::new(), writers: Vec::new(), completed: false };
        check(vcall!(set.bc, INITIALIZE_FOR_BACKUP, null() => BSTR), "InitializeForBackup")?;
        check(vcall!(set.bc, SET_CONTEXT, context => i32), "SetContext")?;
        // Not component mode: whole volumes are backed up, so every writer with data on them takes
        // part. A copy backup: writers leave their backup history and logs alone.
        check(
            vcall!(set.bc, SET_BACKUP_STATE, false => bool, false => bool, VSS_BT_COPY => i32, false => bool),
            "SetBackupState",
        )?;
        run_async(&set.bc, GATHER_WRITER_METADATA, "GatherWriterMetadata")?;
        let mut id = NO_GUID;
        check(vcall!(set.bc, START_SNAPSHOT_SET, &mut id => *mut GUID), "StartSnapshotSet")?;
        set.id = guid(id);
        let mut ids = Vec::new();
        for v in volumes {
            let name = wide(&format!("{}\\", v.trim_end_matches('\\')));
            let mut sid = NO_GUID;
            check(
                vcall!(set.bc, ADD_TO_SNAPSHOT_SET, name.as_ptr() => *const u16, NO_GUID => GUID, &mut sid => *mut GUID),
                &format!("AddToSnapshotSet {v}"),
            )?;
            ids.push(sid);
        }
        run_async(&set.bc, PREPARE_FOR_BACKUP, "PrepareForBackup")?;
        run_async(&set.bc, DO_SNAPSHOT_SET, "DoSnapshotSet")?;
        set.writers = set.writer_status()?;
        for (v, sid) in volumes.iter().zip(ids) {
            let mut p: SnapshotProp = unsafe { std::mem::zeroed() };
            check(vcall!(set.bc, GET_SNAPSHOT_PROPERTIES, sid => GUID, &mut p => *mut SnapshotProp), "GetSnapshotProperties")?;
            let dev = unsafe { from_wide(p.device_object) };
            unsafe { VssFreeSnapshotPropertiesInternal(&mut p) };
            set.snapshots.push((v.clone(), dev));
        }
        Ok(set)
    }

    /// Snapshot device of `volume` (as passed to `create`).
    pub fn device(&self, volume: &str) -> Option<&str> {
        self.snapshots.iter().find(|(v, _)| v == volume).map(|(_, d)| d.as_str())
    }

    fn writer_status(&self) -> Result<Vec<Writer>, String> {
        run_async(&self.bc, GATHER_WRITER_STATUS, "GatherWriterStatus")?;
        let mut n = 0;
        check(vcall!(self.bc, GET_WRITER_STATUS_COUNT, &mut n => *mut u32), "GetWriterStatusCount")?;
        let mut out = Vec::new();
        for i in 0..n {
            let (mut instance, mut writer, mut name, mut state, mut error) = (NO_GUID, NO_GUID, null(), 0, 0);
            check(
                vcall!(self.bc, GET_WRITER_STATUS, i => u32, &mut instance => *mut GUID, &mut writer => *mut GUID,
                    &mut name => *mut BSTR, &mut state => *mut i32, &mut error => *mut HRESULT),
                "GetWriterStatus",
            )?;
            out.push(Writer { name: unsafe { from_wide(name) }, state, error });
            unsafe { SysFreeString(name) };
        }
        vcall!(self.bc, FREE_WRITER_STATUS);
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    /// The copy is done: tell the writers (BackupComplete), then release the set, which deletes
    /// the snapshots. Returns the writer states after BackupComplete.
    pub fn complete(mut self) -> Result<Vec<Writer>, String> {
        run_async(&self.bc, BACKUP_COMPLETE, "BackupComplete")?;
        self.completed = true;
        self.writer_status()
    }
}

impl Drop for SnapshotSet {
    fn drop(&mut self) {
        if !self.completed {
            // writers get OnAbort; harmless (VSS_E_BAD_STATE) before StartSnapshotSet
            vcall!(self.bc, ABORT_BACKUP);
        }
    }
}

/// Snapshot all `volumes` in one set and report the writers. A failed writer only means its data
/// is crash-consistent (what the copy would be without writers, and what the application has to
/// survive after a power cut anyway), so that is a warning unless `strict`.
pub fn snapshot_set(volumes: &[String], strict: bool) -> Result<SnapshotSet, String> {
    use partmove::json;
    let set = SnapshotSet::create(volumes, CONTEXT)?;
    let failed: Vec<&Writer> = set.writers.iter().filter(|w| !w.ok()).collect();
    if json::enabled() {
        json::emit(&json::vss_event(&set.id, volumes.len(), set.writers.len(), &failed.iter().map(ToString::to_string).collect::<Vec<_>>()));
        for w in &failed {
            json::warn(&format!("VSS writer {w}"));
        }
    } else {
        println!(
            "VSS snapshot set {{{}}}: {} volumes frozen at one instant, {} writers, {} failed",
            set.id,
            volumes.len(),
            set.writers.len(),
            failed.len()
        );
        for w in &failed {
            eprintln!("{}: VSS writer {w}", if strict { "error" } else { "warning" });
        }
    }
    if !failed.is_empty() {
        if strict {
            return Err("VSS writers failed (--strict-writers): snapshot set discarded".into());
        }
        json::warn("the data of the failed writers is copied crash-consistent, not application-consistent");
    }
    Ok(set)
}

// ---- shadow-storage management (issue #13 stage A) ----
//
// The VSS management interfaces (vsmgmt.h): which diff areas are physically
// hosted on a volume — the "Shadow Copy Storage" whose files a shrink cannot
// move — and which shadow copies (restore points) occupy them. Used by
// `partmove shadows` and the online-shrink blocker diagnosis.

/// VSS_DIFF_AREA_PROP — also exactly the largest arm of VSS_MGMT_OBJECT_PROP's
/// union, so `MgmtObjectProp` below has the right size for the enumerator.
#[repr(C)]
struct DiffAreaProp {
    volume_name: *mut u16,       // volume the diff area protects
    diff_area_volume_name: *mut u16, // volume physically hosting the diff area
    maximum: i64,
    allocated: i64,
    used: i64,
}

/// VSS_MGMT_OBJECT_PROP: Type + the union (VSS_DIFF_AREA_PROP is its largest arm).
#[repr(C)]
struct MgmtObjectProp {
    ty: i32,
    obj: DiffAreaProp,
}

/// VSS_OBJECT_PROP: Type + the union (VSS_SNAPSHOT_PROP is its largest arm).
#[repr(C)]
struct ObjectProp {
    ty: i32,
    snap: SnapshotProp,
}

/// One diff-area association: protected volume -> hosting volume + byte counts.
#[derive(Debug)]
struct DiffArea {
    /// volume whose data is protected
    volume: String,
    /// volume physically hosting the diff data
    on_volume: String,
    maximum: i64,
    allocated: i64,
    used: i64,
}

fn guid_win(g: Guid) -> GUID {
    let b = g.0;
    GUID {
        data1: u32::from_le_bytes(b[0..4].try_into().unwrap()),
        data2: u16::from_le_bytes(b[4..6].try_into().unwrap()),
        data3: u16::from_le_bytes(b[6..8].try_into().unwrap()),
        data4: b[8..16].try_into().unwrap(),
    }
}

/// `volume` ("D:" or "\\?\Volume{…}", trailing backslash optional) as the VSS
/// APIs want it: a volume path ending in a backslash.
fn vol_name(volume: &str) -> Vec<u16> {
    wide(&format!("{}\\", volume.trim_end_matches('\\')))
}

/// Volume names compare caselessly and without the trailing backslash —
/// "\\?\Volume{guid}\\" vs the same without it (callers pass GUID paths).
fn same_volume(a: &str, b: &str) -> bool {
    a.trim_end_matches('\\').eq_ignore_ascii_case(b.trim_end_matches('\\'))
}

/// Free the strings of one MgmtObjectProp (caller-owned, CoTaskMem).
unsafe fn free_mgmt(p: &MgmtObjectProp) {
    // all three arms (VOLUME / DIFF_VOLUME / DIFF_AREA) lead with exactly two
    // string pointers, so they free the same way
    unsafe {
        let s = &p.obj as *const DiffAreaProp as *const *mut u16;
        CoTaskMemFree(*s as _);
        CoTaskMemFree(*s.add(1) as _);
    }
}

/// Every diff area an IVssEnumMgmtObject yields. Strings are copied out and
/// freed with CoTaskMemFree.
fn diff_areas(e: &Com) -> Result<Vec<DiffArea>, String> {
    let mut v = Vec::new();
    loop {
        let mut p: MgmtObjectProp = unsafe { std::mem::zeroed() };
        let mut got = 0u32;
        let hr = vcall!(e, ENUM_NEXT, 1u32 => u32, &mut p => *mut MgmtObjectProp, &mut got => *mut u32);
        if hr < 0 {
            return Err(format!("VSS enum Next failed: {}", hresult(hr)));
        }
        if got == 0 {
            break;
        }
        if p.ty == VSS_MGMT_OBJECT_DIFF_AREA {
            v.push(DiffArea {
                volume: unsafe { from_wide(p.obj.volume_name) },
                on_volume: unsafe { from_wide(p.obj.diff_area_volume_name) },
                maximum: p.obj.maximum,
                allocated: p.obj.allocated,
                used: p.obj.used,
            });
        }
        unsafe { free_mgmt(&p) };
    }
    Ok(v)
}

/// Every snapshot id an IVssEnumObject yields (snapshot props only —
/// QuerySnapshotsByVolume returns no other arm). The prop's strings are freed
/// with VssFreeSnapshotProperties, per the API contract.
fn snapshot_ids(e: &Com) -> Result<Vec<Guid>, String> {
    let mut v = Vec::new();
    loop {
        let mut p: ObjectProp = unsafe { std::mem::zeroed() };
        let mut got = 0u32;
        let hr = vcall!(e, ENUM_NEXT, 1u32 => u32, &mut p => *mut ObjectProp, &mut got => *mut u32);
        if hr < 0 {
            return Err(format!("VSS enum Next failed: {}", hresult(hr)));
        }
        if got == 0 {
            break;
        }
        if p.ty == VSS_OBJECT_SNAPSHOT {
            v.push(guid(p.snap.snapshot_id));
            unsafe { VssFreeSnapshotPropertiesInternal(&mut p.snap) };
        }
    }
    Ok(v)
}

/// The snapshot-management object (IVssSnapshotMgmt) plus the software
/// provider's diff-area interface (IVssDifferentialSoftwareSnapshotMgmt).
fn mgmt() -> Result<(Com, Com), String> {
    init_com()?;
    let mut sm = null_mut();
    check(
        unsafe {
            CoCreateInstance(&CLSID_VSS_SNAPSHOT_MGMT, null_mut(), CLSCTX_ALL, &IID_VSS_SNAPSHOT_MGMT, &mut sm)
        },
        "CoCreateInstance(VssSnapshotMgmt)",
    )?;
    let sm = Com(sm);
    let mut dm = null_mut();
    check(
        vcall!(sm, GET_PROVIDER_MGMT_INTERFACE,
            VSS_SW_PROVIDER => GUID,
            &IID_VSS_DIFF_SOFTWARE_SNAPSHOT_MGMT => *const GUID,
            &mut dm => *mut *mut c_void),
        "GetProviderMgmtInterface(IVssDifferentialSoftwareSnapshotMgmt)",
    )?;
    Ok((sm, Com(dm)))
}

/// The diff-area associations physically hosted on `volume`.
fn diff_areas_on(dm: &Com, volume: &str) -> Result<Vec<DiffArea>, String> {
    let mut e = null_mut();
    let hr = vcall!(dm, QUERY_DIFF_AREAS_ON_VOLUME,
        vol_name(volume).as_ptr() => *const u16,
        &mut e => *mut *mut c_void);
    // a volume that cannot host shadow storage at all (FAT32/exFAT, seen on a
    // card reader) answers E_INVALIDARG or VSS_E_VOLUME_NOT_SUPPORTED: no diff areas
    if hr == E_INVALIDARG || hr as u32 == 0x8004_230C {
        return Ok(Vec::new());
    }
    check(hr, &format!("QueryDiffAreasOnVolume {volume}"))?;
    diff_areas(&Com(e))
}

/// The diff-area associations of one snapshot (where its diff data lives).
fn diff_areas_of(dm: &Com, id: Guid) -> Result<Vec<DiffArea>, String> {
    let mut e = null_mut();
    check(
        vcall!(dm, QUERY_DIFF_AREAS_FOR_SNAPSHOT, guid_win(id) => GUID, &mut e => *mut *mut c_void),
        "QueryDiffAreasForSnapshot",
    )?;
    diff_areas(&Com(e))
}

/// Ids of the shadow copies OF `volume` (snapshots taken of that volume's data).
fn snapshots_of(sm: &Com, volume: &str) -> Result<Vec<Guid>, String> {
    let mut e = null_mut();
    check(
        vcall!(sm, QUERY_SNAPSHOTS_BY_VOLUME,
            vol_name(volume).as_ptr() => *const u16,
            VSS_SW_PROVIDER => GUID,
            &mut e => *mut *mut c_void),
        &format!("QuerySnapshotsByVolume {volume}"),
    )?;
    snapshot_ids(&Com(e))
}

/// Ids of the shadow copies whose diff data physically lives on `volume`:
/// every snapshot of a volume that has a diff area here — filtered back
/// through QueryDiffAreasForSnapshot so an association stored elsewhere is
/// not claimed (nor deleted).
fn shadows_on(sm: &Com, dm: &Com, volume: &str) -> Result<Vec<Guid>, String> {
    // the volumes the diff areas on `volume` protect — their snapshots are the
    // candidates for "stored on `volume`"
    let mut protected: Vec<String> = diff_areas_on(dm, volume)?.into_iter().map(|a| a.volume).collect();
    protected.sort();
    protected.dedup();
    let mut out = Vec::new();
    for pv in protected {
        for id in snapshots_of(sm, &pv)? {
            let here = diff_areas_of(dm, id)?
                .iter()
                .any(|d| same_volume(&d.volume, &pv) && same_volume(&d.on_volume, volume));
            if here && !out.contains(&id) {
                out.push(id);
            }
        }
    }
    Ok(out)
}

/// (shadow copies of `volume`, wherever their diff data lives; shadow copies
/// whose diff data is hosted on `volume`). volsnap tracks both by the
/// volume's cluster offsets, so an offline rewrite of its clusters silently
/// breaks either. An empty diff-area association is not counted: it holds
/// nothing, and `shadows --delete` (which deletes snapshots) cannot clear it.
pub fn shadow_ties(volume: &str) -> Result<(usize, usize), String> {
    let (sm, dm) = mgmt()?;
    Ok((snapshots_of(&sm, volume)?.len(), shadows_on(&sm, &dm, volume)?.len()))
}

/// The shadow storage physically hosted on `volume` (a drive letter or a
/// \\?\Volume{guid} path): the restore points it holds and the diff-area byte
/// counts — the shrink-blocker diagnosis. `maximum` is u64::MAX when a diff
/// area is uncapped (VSS_ASSOC_NO_MAX_SPACE).
pub fn shadow_storage_on(volume: &str) -> Result<partmove::blockers::ShadowStorage, String> {
    let (sm, dm) = mgmt()?;
    let mut out = partmove::blockers::ShadowStorage::default();
    let mut uncapped = false;
    for a in diff_areas_on(&dm, volume)? {
        out.used += a.used.max(0) as u64;
        out.allocated += a.allocated.max(0) as u64;
        if a.maximum < 0 {
            uncapped = true;
        } else {
            out.maximum += a.maximum as u64;
        }
    }
    if uncapped {
        out.maximum = u64::MAX;
    }
    out.snapshots = shadows_on(&sm, &dm, volume)?.len();
    Ok(out)
}

/// Delete every shadow copy whose diff data physically lives on `volume` —
/// `vssadmin delete shadows /on=<vol>` without the shell-out. Destructive:
/// those restore points are gone. Returns how many were deleted.
pub fn delete_shadows_on(volume: &str) -> Result<usize, String> {
    let (sm, dm) = mgmt()?;
    let ids = shadows_on(&sm, &dm, volume)?;
    if ids.is_empty() {
        return Ok(0);
    }
    let mut bc = null_mut();
    check(unsafe { CreateVssBackupComponentsInternal(&mut bc) }, "CreateVssBackupComponents")?;
    let bc = Com(bc);
    // DeleteSnapshots needs an initialized requester, and its context gates what it
    // can see: under VSS_CTX_BACKUP a restore point (CLIENT_ACCESSIBLE) is
    // VSS_E_OBJECT_NOT_FOUND — VSS_CTX_ALL, as vssadmin uses, reaches every kind
    check(vcall!(bc, INITIALIZE_FOR_BACKUP, null() => BSTR), "InitializeForBackup")?;
    check(vcall!(bc, SET_CONTEXT, VSS_CTX_ALL => i32), "SetContext")?;
    let mut n = 0usize;
    for id in ids {
        let mut del = 0i32;
        let mut nondeleted = NO_GUID;
        check(
            vcall!(bc, DELETE_SNAPSHOTS,
                guid_win(id) => GUID,
                VSS_OBJECT_SNAPSHOT => i32,
                true => bool,
                &mut del => *mut i32,
                &mut nondeleted => *mut GUID),
            &format!("DeleteSnapshots {}", id),
        )?;
        n += del as usize;
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(state: i32, error: u32) -> Writer {
        Writer { name: "System Writer".into(), state, error: error as HRESULT }
    }

    #[test]
    fn writer_ok_only_when_stable_or_waiting_for_backup_complete_without_error() {
        for state in -1..20 {
            assert_eq!(w(state, 0).ok(), state == 1 || state == 5, "state {state}");
            assert!(!w(state, 0x8004_23F2).ok(), "state {state} with an error");
        }
    }

    #[test]
    fn writer_display() {
        assert_eq!(w(5, 0).to_string(), "'System Writer': waiting for backup complete (no error)");
        assert_eq!(w(9, 0x8004_23F2).to_string(), "'System Writer': failed at freeze (0x800423f2 VSS_E_WRITERERROR_TIMEOUT)");
        assert_eq!(w(99, 0x8000_4005).to_string(), "'System Writer': unknown state (0x80004005)");
    }
}
