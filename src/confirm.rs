//! The gate in front of every write: show which physical disk is about to be written, then
//! require `--yes` or a typed token that can only be answered by reading that identity. Disk
//! numbers change when disks are plugged in or out, so the number on the command line alone is
//! not enough. Everything here except the stdin read is pure; win.rs fills `DiskIdentity`.

use crate::runlog;
use crate::guid::Guid;
use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::sync::OnceLock;

/// `--yes`, `--log <file>` and `--json`, shared by both CLIs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ApplyArgs {
    pub yes: bool,
    pub log: Option<PathBuf>,
    /// machine output (docs/json-protocol.md); every subcommand takes it
    pub json: bool,
}

impl ApplyArgs {
    /// Take `--yes`, `--log <file>` and `--json` out of `args`, leaving the rest in order for
    /// the tool's own parser.
    pub fn split(args: Vec<String>) -> Result<(ApplyArgs, Vec<String>), String> {
        let mut a = ApplyArgs::default();
        let mut rest = Vec::new();
        let mut it = args.into_iter();
        while let Some(s) = it.next() {
            match s.as_str() {
                "--yes" => a.yes = true,
                "--json" => a.json = true,
                "--log" => match it.next() {
                    // `--log --apply` must not silently eat the --apply
                    Some(v) if !v.is_empty() && !v.starts_with("--") => a.log = Some(PathBuf::from(v)),
                    _ => return Err("--log needs a file name".into()),
                },
                _ => rest.push(s),
            }
        }
        Ok((a, rest))
    }
}

static ARGS: OnceLock<ApplyArgs> = OnceLock::new();

/// Parse and remember `--yes` / `--log` / `--json` for `gate`; returns the remaining arguments.
pub fn init(args: Vec<String>) -> Result<Vec<String>, String> {
    let (a, rest) = ApplyArgs::split(args)?;
    crate::json::set_enabled(a.json);
    let _ = ARGS.set(a);
    Ok(rest)
}

/// Whether `--yes` was given on the command line.
pub fn yes() -> bool {
    ARGS.get().map(|a| a.yes).unwrap_or(false)
}

/// One partition (or MBR entry) as shown in the identity block.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PartSummary {
    pub number: u32,
    pub start: u64,
    pub length: u64,
    pub kind: String,
    /// GPT partition GUID; absent for MBR/RAW layouts.
    pub id: Option<Guid>,
    /// drive letters / mount points, "(no letter)", or empty when Windows has no volume there
    pub mount: String,
}

/// Who a physical disk is, from IOCTL_STORAGE_QUERY_PROPERTY and the drive layout.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiskIdentity {
    pub number: u32,
    pub vendor: String,
    pub product: String,
    pub revision: String,
    pub serial: String,
    /// bytes
    pub size: u64,
    pub bus: String,
    pub removable: bool,
    /// holds the running Windows
    pub system: bool,
    /// "GPT", "MBR", "RAW" (no partition table) or why the layout could not be read
    pub style: String,
    pub parts: Vec<PartSummary>,
    /// STORAGE_BUS_TYPE of the device and its adapter, for the JSON `bus`/`virtual`/`removable`
    /// fields (the `bus` string alone mixes both)
    pub bus_type: u32,
    pub adapter_bus_type: Option<u32>,
    /// The GPT disk GUID, when this disk has a readable GPT layout.  Unlike a
    /// bus number, it survives a re-enumeration and lets a GUI bind an apply
    /// request to the disk it planned for.
    pub disk_guid: Option<Guid>,
}

/// A device identity captured by a GUI dry run and supplied again for its
/// `--apply` invocation.  A usable storage serial is sufficient for a raw
/// target; a GPT target also carries its disk GUID.  Without either, the GUI
/// must refuse to automate `--yes`: the OS disk number is not an identity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExpectedDevice {
    pub serial: String,
    pub size: u64,
    pub disk_guid: Option<Guid>,
    pub parts: Vec<ExpectedPart>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExpectedPart {
    pub number: u32,
    pub start: u64,
    pub length: u64,
    pub id: Option<Guid>,
}

impl ExpectedDevice {
    pub fn from_identity(id: &DiskIdentity) -> Self {
        Self {
            serial: id.serial.clone(),
            size: id.size,
            disk_guid: id.disk_guid,
            parts: id
                .parts
                .iter()
                .map(|part| ExpectedPart { number: part.number, start: part.start, length: part.length, id: part.id })
                .collect(),
        }
    }

    /// Compact, argv-safe representation.  The serial is UTF-8 hex so device
    /// descriptors containing whitespace or punctuation need no shell quoting.
    pub fn parse(s: &str) -> Result<Self, String> {
        let mut fields = s.split(':');
        let version = fields.next();
        let size = fields.next().and_then(|v| v.parse().ok());
        let serial_hex = fields.next();
        let guid = fields.next();
        let parts = fields.next();
        if version != Some("v2") || fields.next().is_some() {
            return Err("bad --expect-device".into());
        }
        let size = size.ok_or("bad --expect-device size")?;
        let hex = serial_hex.ok_or("bad --expect-device serial")?;
        if !hex.is_ascii() || !hex.len().is_multiple_of(2) {
            return Err("bad --expect-device serial".into());
        }
        let bytes = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).map_err(|_| "bad --expect-device serial"))
            .collect::<Result<Vec<_>, _>>()?;
        let serial = String::from_utf8(bytes).map_err(|_| "bad --expect-device serial")?;
        let disk_guid = match guid.ok_or("bad --expect-device guid")? {
            "-" => None,
            v => Some(Guid::parse(v).ok_or("bad --expect-device guid")?),
        };
        if serial.trim().is_empty() && disk_guid.is_none() {
            return Err("cannot prove the target disk identity: it has neither a serial number nor a GPT disk GUID".into());
        }
        let parts = match parts.ok_or("bad --expect-device parts")? {
            "-" => Vec::new(),
            text => text
                .split(';')
                .map(|part| {
                    let mut fields = part.split(',');
                    let number = fields.next().and_then(|v| v.parse().ok()).ok_or("bad --expect-device part")?;
                    let start = fields.next().and_then(|v| v.parse().ok()).ok_or("bad --expect-device part")?;
                    let length = fields.next().and_then(|v| v.parse().ok()).ok_or("bad --expect-device part")?;
                    let id = match fields.next().ok_or("bad --expect-device part")? {
                        "-" => None,
                        v => Some(Guid::parse(v).ok_or("bad --expect-device part")?),
                    };
                    if fields.next().is_some() { return Err("bad --expect-device part"); }
                    Ok(ExpectedPart { number, start, length, id })
                })
                .collect::<Result<Vec<_>, _>>()?,
        };
        Ok(Self { serial, size, disk_guid, parts })
    }

    /// Refuse before a write if a disk number now denotes another physical
    /// device, or if its GPT table was replaced after planning.
    pub fn matches(&self, actual: &DiskIdentity) -> Result<(), String> {
        if self.size != actual.size {
            return Err("target disk size changed since the plan; re-run the dry run".into());
        }
        if self.serial.trim() != actual.serial.trim() {
            return Err("target disk serial changed since the plan; re-run the dry run".into());
        }
        if self.disk_guid != actual.disk_guid {
            return Err("target disk GUID changed since the plan; re-run the dry run".into());
        }
        let actual_parts = Self::from_identity(actual).parts;
        if self.parts != actual_parts {
            return Err("target partition table changed since the plan; re-run the dry run".into());
        }
        Ok(())
    }
}

const GB: u64 = 1_000_000_000;
const MB: u64 = 1_000_000;

impl DiskIdentity {
    pub fn model(&self) -> String {
        let (v, p) = (self.vendor.trim(), self.product.trim());
        let m = if v.is_empty() || p.starts_with(v) { p.to_string() } else { format!("{v} {p}") };
        if m.is_empty() { "(unknown model)".into() } else { m }
    }

    /// The size the way a drive's label states it: whole decimal GB (MB below 1 GB).
    pub fn label_size(&self) -> (u64, &'static str) {
        if self.size >= GB { (self.size / GB, "GB") } else { (self.size / MB, "MB") }
    }

    fn serial_shown(&self) -> &str {
        if self.serial.trim().is_empty() { "(none)" } else { self.serial.trim() }
    }

    /// One line, e.g. for the source disk of a clone.
    pub fn summary(&self, role: &str) -> String {
        let (n, unit) = self.label_size();
        format!(
            "{role} disk {}: {}, serial {}, {n} {unit}, {}{}",
            self.number,
            self.model(),
            self.serial_shown(),
            self.bus,
            if self.system { "  [running Windows]" } else { "" }
        )
    }

    /// The block shown before a write and recorded in the run log.
    pub fn render(&self, role: &str) -> String {
        let (n, unit) = self.label_size();
        let rev = self.revision.trim();
        let mut s = format!(
            "{role} disk {}: {}{}\n",
            self.number,
            self.model(),
            if rev.is_empty() { String::new() } else { format!(" (rev {rev})") }
        );
        s += &format!("  serial  : {}\n", self.serial_shown());
        s += &format!("  size    : {n} {unit}  ({} bytes = {:.2} GiB)\n", thousands(self.size), self.size as f64 / (1u64 << 30) as f64);
        s += &format!("  bus     : {}{}\n", self.bus, if self.removable { ", removable media" } else { "" });
        if self.system {
            s += "  ** this disk holds the running Windows **\n";
        }
        let n = self.parts.len();
        s += &format!("  contents: {}, {n} partition{}\n", self.style, if n == 1 { "" } else { "s" });
        for p in &self.parts {
            let line = format!("    #{:<3} {:<8} {:>11} @ {:>11}  {}", p.number, p.kind, human(p.length), human(p.start), p.mount);
            s += line.trim_end();
            s.push('\n');
        }
        s
    }
}

fn thousands(v: u64) -> String {
    let d = v.to_string();
    let mut out = String::new();
    for (i, c) in d.chars().enumerate() {
        if i > 0 && (d.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn human(b: u64) -> String {
    if b >= 1 << 30 { format!("{:.2} GiB", b as f64 / (1u64 << 30) as f64) } else { format!("{:.1} MiB", b as f64 / (1u64 << 20) as f64) }
}

/// What the user has to type to let a write go ahead.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Token {
    /// last 4 letters/digits of the serial number, upper case
    Serial(String),
    /// the size as on the identity's size line, for disks without a usable serial (VHDX, some
    /// USB bridges)
    Size(u64, &'static str),
}

impl Token {
    pub fn for_disk(d: &DiskIdentity) -> Token {
        let alnum: Vec<char> = d.serial.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_uppercase()).collect();
        if alnum.len() >= 4 {
            Token::Serial(alnum[alnum.len() - 4..].iter().collect())
        } else {
            let (n, unit) = d.label_size();
            Token::Size(n, unit)
        }
    }

    pub fn prompt(&self, disk: u32) -> String {
        match self {
            Token::Serial(_) => format!("To write to disk {disk}, type the last 4 letters/digits of its serial number: "),
            Token::Size(_, unit) => {
                format!("Disk {disk} reports no serial number. To write to it, type its size in {unit} (see \"size\" above): ")
            }
        }
    }

    /// Case, spaces and punctuation do not matter; a size may carry its unit ("4 GB").
    pub fn matches(&self, input: &str) -> bool {
        match self {
            Token::Serial(t) => {
                let s: String = input.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_uppercase()).collect();
                s == *t
            }
            Token::Size(n, unit) => {
                let s: String = input.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_ascii_uppercase();
                let s = s.strip_suffix(unit).unwrap_or(&s);
                !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) && s.parse::<u64>().ok() == Some(*n)
            }
        }
    }
}

/// The decision itself. `read_line` shows the prompt and returns what was typed; it is only
/// called when a human has to answer. Ok tells the run log how the write was confirmed.
pub fn confirm(
    target: &DiskIdentity,
    yes: bool,
    interactive: bool,
    read_line: impl FnOnce(&str) -> std::io::Result<String>,
) -> Result<&'static str, String> {
    if yes {
        return Ok("--yes");
    }
    if !interactive {
        return Err("stdin is not an interactive console: refusing to write without --yes; nothing was written".into());
    }
    let token = Token::for_disk(target);
    let input = read_line(&token.prompt(target.number)).map_err(|e| format!("reading the confirmation: {e}; nothing was written"))?;
    if token.matches(&input) {
        Ok("typed at the prompt")
    } else {
        Err(format!("{:?} does not match disk {}: aborted, nothing was written", input.trim(), target.number))
    }
}

fn read_console_line(prompt: &str) -> std::io::Result<String> {
    let mut err = std::io::stderr();
    write!(err, "{prompt}")?;
    err.flush()?;
    let mut s = String::new();
    std::io::stdin().read_line(&mut s)?;
    Ok(s)
}

/// Call right before the first write of an `--apply` run. Starts the run log (no log, no
/// write), then asks for confirmation. `disks` are (role, identity) with the disk to be written
/// last; `plan` goes into the log.
pub fn gate(tool: &str, disks: &[(&str, &DiskIdentity)], plan: &[String]) -> Result<(), String> {
    let args = ARGS.get().cloned().unwrap_or_default();
    // in --json mode the GUI has already done the confirmation: --yes is mandatory and the
    // prompt must never be reached (stdout is reserved for the JSON event stream)
    if crate::json::enabled() && !args.yes {
        return Err("--json with --apply requires --yes (the GUI does the confirmation); nothing was written".into());
    }
    let path = args.log.clone().unwrap_or_else(|| runlog::default_path(tool));
    let argv: Vec<String> = std::env::args().collect();
    runlog::begin(&path, &runlog::start_record(tool, env!("CARGO_PKG_VERSION"), &argv, disks, plan))?;
    crate::json::info(&format!("run log: {}", path.display()));
    let &(role, target) = disks.last().ok_or("no target disk")?;
    let interactive = std::io::stdin().is_terminal();
    if interactive && !args.yes && !std::io::stdout().is_terminal() {
        // stdout is redirected: make sure the identity is on screen next to the prompt
        eprint!("{}", target.render(role));
    }
    let how = confirm(target, args.yes, interactive, read_console_line)?;
    runlog::note(&[format!("confirmed: {how}")]);
    Ok(())
}

/// The decision for a run that changes a Windows setting instead of a disk: there is no
/// identity to read a token from, so the prompt asks for `yes`.
pub fn confirm_setting(
    yes: bool,
    interactive: bool,
    read_line: impl FnOnce(&str) -> std::io::Result<String>,
) -> Result<&'static str, String> {
    if yes {
        return Ok("--yes");
    }
    if !interactive {
        return Err("stdin is not an interactive console: refusing to change the setting without --yes; nothing was changed".into());
    }
    let input = read_line("type yes to apply: ").map_err(|e| format!("reading the confirmation: {e}; nothing was changed"))?;
    if input.trim().eq_ignore_ascii_case("yes") {
        Ok("typed at the prompt")
    } else {
        Err(format!("{:?} is not yes: aborted, nothing was changed", input.trim()))
    }
}

/// `gate` for a setting change (`partmove pagefile --apply`): the same run log and `--json`
/// rule, then `confirm_setting`.
pub fn gate_setting(tool: &str, plan: &[String]) -> Result<(), String> {
    let args = ARGS.get().cloned().unwrap_or_default();
    if crate::json::enabled() && !args.yes {
        return Err("--json with --apply requires --yes (the GUI does the confirmation); nothing was changed".into());
    }
    let path = args.log.clone().unwrap_or_else(|| runlog::default_path(tool));
    let argv: Vec<String> = std::env::args().collect();
    runlog::begin(&path, &runlog::start_record(tool, env!("CARGO_PKG_VERSION"), &argv, &[], plan))?;
    crate::json::info(&format!("run log: {}", path.display()));
    let how = confirm_setting(args.yes, std::io::stdin().is_terminal(), read_console_line)?;
    runlog::note(&[format!("confirmed: {how}")]);
    Ok(())
}

/// STORAGE_BUS_TYPE as a name.
pub fn bus_type_name(t: u32) -> &'static str {
    match t {
        1 => "SCSI",
        2 => "ATAPI",
        3 => "ATA",
        4 => "1394",
        5 => "SSA",
        6 => "Fibre Channel",
        7 => "USB",
        8 => "RAID",
        9 => "iSCSI",
        10 => "SAS",
        11 => "SATA",
        12 => "SD",
        13 => "MMC",
        14 => "Virtual",
        15 => "File Backed Virtual",
        16 => "Storage Spaces",
        17 => "NVMe",
        18 => "SCM",
        19 => "UFS",
        20 => "NVMe over Fabrics",
        _ => "unknown",
    }
}

/// The device's bus, with the adapter's when it differs (e.g. NVMe behind RAID, SATA behind
/// a USB bridge).
pub fn bus_label(device: u32, adapter: Option<u32>) -> String {
    let dev = bus_type_name(device);
    match adapter.map(bus_type_name) {
        Some(a) if dev == "unknown" => a.to_string(),
        Some(a) if a != dev && a != "unknown" => format!("{dev} (adapter: {a})"),
        _ => dev.to_string(),
    }
}

/// The parts of a STORAGE_DEVICE_DESCRIPTOR shown to the user.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceDescriptor {
    pub vendor: String,
    pub product: String,
    pub revision: String,
    pub serial: String,
    pub bus_type: u32,
    pub removable: bool,
}

fn u32_at(b: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(off..off + 4)?.try_into().ok()?))
}

/// NUL-terminated ASCII at `off`; offset 0 means "not reported".
fn c_string_at(b: &[u8], off: u32) -> String {
    let off = off as usize;
    if off == 0 || off >= b.len() {
        return String::new();
    }
    let s = &b[off..];
    let s = &s[..s.iter().position(|c| *c == 0).unwrap_or(s.len())];
    String::from_utf8_lossy(s).chars().filter(|c| !c.is_control()).collect::<String>().trim().to_string()
}

impl DeviceDescriptor {
    /// Parse the bytes IOCTL_STORAGE_QUERY_PROPERTY(StorageDeviceProperty) returned.
    /// Layout: Version, Size, DeviceType u8, DeviceTypeModifier u8, RemovableMedia u8,
    /// CommandQueueing u8, VendorIdOffset, ProductIdOffset, ProductRevisionOffset,
    /// SerialNumberOffset, BusType (u32 each unless noted).
    pub fn parse(b: &[u8]) -> Option<DeviceDescriptor> {
        // the strings live inside the descriptor's own Size
        let size = (u32_at(b, 4)? as usize).min(b.len());
        let b = &b[..size];
        Some(DeviceDescriptor {
            removable: *b.get(10)? != 0,
            vendor: c_string_at(b, u32_at(b, 12)?),
            product: c_string_at(b, u32_at(b, 16)?),
            revision: c_string_at(b, u32_at(b, 20)?),
            serial: c_string_at(b, u32_at(b, 24)?),
            bus_type: u32_at(b, 28)?,
        })
    }
}

/// BusType (a single byte at offset 24) of a STORAGE_ADAPTER_DESCRIPTOR.
pub fn adapter_bus_type(b: &[u8]) -> Option<u32> {
    let size = (u32_at(b, 4)? as usize).min(b.len());
    b[..size].get(24).map(|t| *t as u32)
}
