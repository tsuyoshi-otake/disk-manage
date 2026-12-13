//! Update check and install. The scheme is Sakura Input's updater's (its
//! verification/update-signing-v2.md and docs/decisions/update-trust-state.md)
//! with disk-manage's names: every release carries `release-manifest-v2.txt`
//! and its detached signature envelope `release-manifest-v2.sig`; the GUI
//! fetches both from the newest release (`releases/latest/download/...`) and
//! says when a newer version exists.
//!
//! No manifest field is read before the envelope binds the exact bytes and
//! every signature in it verifies against the keyring compiled into this build
//! (update-signing/public-keys-v1.txt). The GUI runs elevated and scheduled
//! backups run the installed exe as SYSTEM, so the install leans on this check;
//! SHA256SUMS alone would not do, since whoever controls a release controls
//! those too.
//!
//! Install (「今すぐ更新」) exists only in the copy setup.iss put in Program
//! Files, because its staging folder `<app>\update\` inherits Program Files'
//! ACL: standard users can neither plant nor swap a file there. The manifest is
//! fetched and verified again and held against the persisted highest sequence
//! (`trust-state.txt`: replay, equivocation, rollback); the installer is
//! downloaded, then a read handle that shares neither write nor delete is held
//! from the size + SHA-256 check through WinVerifyTrust (given that handle) to
//! the setup process's creation. The signed `authenticode` must agree with
//! WinVerifyTrust: `required` = a valid signature, `unsigned` = exactly
//! TRUST_E_NOSIGNATURE. Setup runs /SILENT /RELAUNCH, the GUI exits, and
//! setup.iss starts the new GUI when it is done.

use sha2::{Digest, Sha256};
use std::path::{Component, Path, PathBuf};

pub const PRODUCT: &str = "disk-manage";
pub const REPOSITORY: &str = "tsuyoshi-otake/disk-manage";
pub const CHANNEL: &str = "stable";
pub const PLATFORM: &str = "windows-x86_64";
pub const ALG: &str = "ecdsa-p256-sha256-p1363";
pub const HOST: &str = "github.com";
pub const MANIFEST_NAME: &str = "release-manifest-v2.txt";
pub const SIG_NAME: &str = "release-manifest-v2.sig";
/// Where a release asset download may end up after GitHub's redirects.
pub const ASSET_HOSTS: &[&str] = &["github.com", "objects.githubusercontent.com", "release-assets.githubusercontent.com"];
pub const MAX_MANIFEST: usize = 4 * 1024;
pub const MAX_SIG: usize = 8 * 1024;
pub const MAX_INSTALLER: u64 = 200 * 1024 * 1024;
const MAX_SIGNATURES: u64 = 3;
const MAX_KEYS: u64 = 32;
/// The keyring's epoch. A new epoch (a new keyring after a lost or retired
/// key) ships in a GUI users install by hand.
pub const TRUST_EPOCH: u64 = 1;
const MANIFEST_DOMAIN: &[u8] = b"disk-manage update manifest v2\0";
const ALGORITHM_DOMAIN: &[u8] = b"ecdsa-p256-sha256-p1363\0";
const KEY_ID_DOMAIN: &[u8] = b"disk-manage update key v1\0";

/// The pinned public keys (scripts/update-key.ps1 prints a record).
pub const KEYRING: &[u8] = include_bytes!("../update-signing/public-keys-v1.txt");
/// This release's `release_sequence`: the floor. A manifest below it is older
/// than the running build and refused. Bumped with the version.
pub const SEQUENCE: &[u8] = include_bytes!("../update-signing/release-sequence.txt");

const FIELDS: [&str; 17] = [
    "schema",
    "product",
    "repository",
    "channel",
    "platform",
    "trust_epoch",
    "release_sequence",
    "version",
    "tag",
    "source_commit",
    "asset_name",
    "installer_url",
    "sha256",
    "size",
    "authenticode",
    "minimum_updater_version",
    "expires_unix",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(pub u32, pub u32, pub u32);

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

/// `X.Y.Z`, decimal, no sign, no leading zeros, nothing else.
pub fn parse_version(s: &str) -> Option<Version> {
    let mut it = s.split('.');
    let mut part = || -> Option<u32> {
        let p = it.next()?;
        if p.is_empty() || p.len() > 9 || !p.bytes().all(|b| b.is_ascii_digit()) || (p.len() > 1 && p.starts_with('0')) {
            return None;
        }
        p.parse().ok()
    };
    let v = Version(part()?, part()?, part()?);
    if it.next().is_some() {
        return None;
    }
    Some(v)
}

/// The release page for a version — always built here, never read from the
/// manifest, so a manifest cannot point the browser anywhere else.
pub fn release_url(v: Version) -> String {
    format!("https://github.com/{REPOSITORY}/releases/tag/v{v}")
}

pub fn asset_name(v: Version) -> String {
    format!("disk-manage-v{v}-setup.exe")
}

pub fn installer_url(v: Version) -> String {
    format!("https://github.com/{REPOSITORY}/releases/download/v{v}/{}", asset_name(v))
}

/// The path of an asset of the newest (non-pre-release) release.
pub fn latest_path(name: &str) -> String {
    format!("/{REPOSITORY}/releases/latest/download/{name}")
}

/// The installer's path on github.com: `installer_url` without the origin.
pub fn installer_path(v: Version) -> String {
    format!("/{REPOSITORY}/releases/download/v{v}/{}", asset_name(v))
}

/// The staging folder inside the install dir, and what lives in it.
pub const STAGING: &str = "update";
pub const STATE_NAME: &str = "trust-state.txt";
pub const PENDING_NAME: &str = "pending.txt";
pub const LOG_NAME: &str = "install.log";
const MAX_STATE: usize = 1024;

/// The folder of an installed copy: the exe's own folder when it lies inside
/// Program Files (setup.iss refuses any other install dir). Only there is the
/// install offered: `<app>\update\` then inherits Program Files' ACL.
pub fn installed_dir(exe: &Path, program_files: &Path) -> Option<PathBuf> {
    let dir = exe.parent()?;
    if dir.components().any(|c| matches!(c, Component::ParentDir | Component::CurDir)) {
        return None;
    }
    let pf = format!("{}\\", program_files.to_str()?.trim_end_matches('\\')).to_ascii_lowercase();
    let d = format!("{}\\", dir.to_str()?.trim_end_matches('\\')).to_ascii_lowercase();
    (d.len() > pf.len() && d.starts_with(&pf)).then(|| dir.to_path_buf())
}

/// Setup's command line: silent with a progress window (the GUI is about to
/// close, so something must show), no message boxes, no reboot, a log next to
/// the installer, and /RELAUNCH, which setup.iss answers by starting the GUI.
pub fn setup_args(log: &Path) -> String {
    format!("/SILENT /SUPPRESSMSGBOXES /NORESTART /RELAUNCH /LOG=\"{}\"", log.display())
}

/// `pending.txt`: the version an install was started for, read back by the
/// next GUI to say whether it took.
pub fn pending_text(v: Version) -> String {
    format!("version={v}\n")
}

pub fn parse_pending(bytes: &[u8]) -> Option<Version> {
    match lines(bytes, 64).ok()?.as_slice() {
        [("version", v)] => parse_version(v),
        _ => None,
    }
}

/// What the previous install attempt came to.
#[derive(Debug, PartialEq, Eq)]
pub struct Outcome {
    pub target: Version,
    pub ok: bool,
    pub log: Option<PathBuf>,
}

/// Read and clear `pending.txt`, and delete any staged installer: it either
/// ran or failed, and the next update downloads afresh.
pub fn take_outcome(dir: &Path, current: Version) -> Option<Outcome> {
    let pending = dir.join(PENDING_NAME);
    let bytes = std::fs::read(&pending).ok()?;
    let _ = std::fs::remove_file(&pending);
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let name = e.file_name();
            let name = name.to_string_lossy();
            if name.starts_with("disk-manage-v") && name.ends_with("-setup.exe") {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    let target = parse_pending(&bytes)?;
    let log = dir.join(LOG_NAME);
    let ok = current >= target;
    Some(Outcome { target, ok, log: (!ok && log.exists()).then_some(log) })
}

/// Why an update must wait. Setup replaces partmove, ssdclone and the GUI:
/// never under a running CLI (this GUI's, another window's, or a scheduled
/// backup running as SYSTEM), an interrupted journal or a PreOS reservation
/// (the new build would pick them up mid-way), or another GUI window (setup
/// would close it, maybe mid-wizard).
#[derive(Debug, PartialEq, Eq)]
pub enum Busy {
    Run,
    Cli(String),
    OtherGui,
    Journal,
    Preos(String),
    Unknown(String),
}

pub fn busy(
    own_run: bool,
    procs: &[(u32, String)],
    own_pid: u32,
    journal: &Result<serde_json::Value, String>,
    preos: &Result<serde_json::Value, String>,
) -> Option<Busy> {
    if own_run {
        return Some(Busy::Run);
    }
    if let Some((_, n)) = procs.iter().find(|(_, n)| n.eq_ignore_ascii_case("partmove.exe") || n.eq_ignore_ascii_case("ssdclone.exe")) {
        return Some(Busy::Cli(n.to_ascii_lowercase()));
    }
    if procs.iter().any(|(pid, n)| *pid != own_pid && n.eq_ignore_ascii_case("disk-manage-gui.exe")) {
        return Some(Busy::OtherGui);
    }
    match journal {
        Err(e) => return Some(Busy::Unknown(e.clone())),
        Ok(v) => match v.get("exists").and_then(|e| e.as_bool()) {
            Some(false) => {}
            Some(true) => return Some(Busy::Journal),
            None => return Some(Busy::Unknown("the journal status has no exists".into())),
        },
    }
    match preos {
        Err(e) => Some(Busy::Unknown(e.clone())),
        Ok(v) => match v.get("status").and_then(|s| s.as_str()) {
            // a finished run leaves `done` until the next reservation
            Some("idle" | "done") => None,
            Some(s) => Some(Busy::Preos(s.to_string())),
            None => Some(Busy::Unknown("the PreOS status has no status".into())),
        },
    }
}

/// The final URL of a download must stay on GitHub.
pub fn allowed_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else { return false };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = host.strip_suffix(":443").unwrap_or(host);
    ASSET_HOSTS.iter().any(|h| host.eq_ignore_ascii_case(h))
}

fn sha256(parts: &[&[u8]]) -> [u8; 32] {
    let mut h = Sha256::new();
    for p in parts {
        h.update(p);
    }
    h.finalize().into()
}

/// What every signature signs: SHA-256(manifest domain || algorithm domain || M).
pub fn manifest_digest(manifest: &[u8]) -> [u8; 32] {
    sha256(&[MANIFEST_DOMAIN, ALGORITHM_DOMAIN, manifest])
}

/// SHA-256(key domain || X || Y): a key's id, fixed by its coordinates.
pub fn key_id(point: &[u8; 64]) -> [u8; 32] {
    sha256(&[KEY_ID_DOMAIN, point])
}

fn hex_bytes<const N: usize>(s: &str) -> Option<[u8; N]> {
    if s.len() != N * 2 || !s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    let mut out = [0u8; N];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn parse_sha256(s: &str) -> Option<[u8; 32]> {
    hex_bytes(s)
}

/// Unsigned decimal, no sign, no leading zeros.
fn decimal(s: &str) -> Option<u64> {
    if s.is_empty() || s.len() > 20 || !s.bytes().all(|b| b.is_ascii_digit()) || (s.len() > 1 && s.starts_with('0')) {
        return None;
    }
    s.parse().ok()
}

fn positive(s: &str) -> Option<u64> {
    decimal(s).filter(|&n| n > 0)
}

/// Split canonical `key=value` lines: printable ASCII only (so no BOM, NUL or
/// CR), LF after every line including the last, no blank line, no empty or
/// padded value.
fn lines(bytes: &[u8], max: usize) -> Result<Vec<(&str, &str)>, String> {
    if bytes.len() > max {
        return Err("file too large".into());
    }
    if !bytes.iter().all(|&b| b == b'\n' || (0x20..0x7f).contains(&b)) {
        return Err("not plain ascii lf lines".into());
    }
    let text = std::str::from_utf8(bytes).map_err(|_| "not utf-8".to_string())?;
    let body = text.strip_suffix('\n').ok_or("last line not terminated")?;
    body.split('\n')
        .map(|l| {
            let (k, v) = l.split_once('=').ok_or_else(|| format!("line without '=': {l:?}"))?;
            if k.is_empty() || !k.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'.') {
                return Err(format!("bad key {k:?}"));
            }
            if v.is_empty() || v.trim() != v {
                return Err(format!("empty or padded value for {k}"));
            }
            Ok((k, v))
        })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Active,
    Standby,
    Retired,
    Revoked,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Key {
    pub id: [u8; 32],
    pub role: Role,
    pub point: [u8; 64],
    pub trust_epoch: u64,
    pub not_before: u64,
    pub not_after: u64,
}

/// `schema=1`, `key_count=N`, then N records of id/role/x/y/trust_epoch/
/// not_before_sequence/not_after_sequence in that order; each id must be the
/// hash of its point.
pub fn parse_keyring(bytes: &[u8]) -> Result<Vec<Key>, String> {
    let ls = lines(bytes, 16 * 1024)?;
    let [("schema", "1"), ("key_count", count), rest @ ..] = ls.as_slice() else {
        return Err("keyring does not start with schema=1 / key_count".into());
    };
    let count = positive(count).filter(|&n| n <= MAX_KEYS).ok_or("bad key_count")? as usize;
    if rest.len() != count * 7 {
        return Err("key_count does not match the records".into());
    }
    let names = ["id", "role", "x", "y", "trust_epoch", "not_before_sequence", "not_after_sequence"];
    let mut keys: Vec<Key> = Vec::new();
    for (i, rec) in rest.chunks(7).enumerate() {
        for (j, (k, _)) in rec.iter().enumerate() {
            if *k != format!("key.{i}.{}", names[j]) {
                return Err(format!("keyring record {i}: {k} out of order"));
            }
        }
        let bad = || format!("keyring record {i} is malformed");
        let id = hex_bytes::<32>(rec[0].1).ok_or_else(bad)?;
        let role = match rec[1].1 {
            "active" => Role::Active,
            "standby" => Role::Standby,
            "retired" => Role::Retired,
            "revoked" => Role::Revoked,
            _ => return Err(bad()),
        };
        let mut point = [0u8; 64];
        point[..32].copy_from_slice(&hex_bytes::<32>(rec[2].1).ok_or_else(bad)?);
        point[32..].copy_from_slice(&hex_bytes::<32>(rec[3].1).ok_or_else(bad)?);
        let trust_epoch = positive(rec[4].1).ok_or_else(bad)?;
        let not_before = positive(rec[5].1).ok_or_else(bad)?;
        let not_after = positive(rec[6].1).filter(|&n| n >= not_before).ok_or_else(bad)?;
        if key_id(&point) != id {
            return Err(format!("keyring record {i}: the id is not the hash of its point"));
        }
        if keys.iter().any(|k| k.id == id) {
            return Err(format!("keyring record {i}: duplicate key"));
        }
        keys.push(Key { id, role, point, trust_epoch, not_before, not_after });
    }
    Ok(keys)
}

/// `release-sequence.txt`: one positive decimal and LF.
pub fn parse_sequence(bytes: &[u8]) -> Result<u64, String> {
    std::str::from_utf8(bytes)
        .ok()
        .and_then(|s| s.strip_suffix('\n'))
        .and_then(positive)
        .ok_or_else(|| "bad release-sequence.txt".into())
}

#[derive(Debug, PartialEq, Eq)]
pub struct Envelope {
    pub manifest_sha256: [u8; 32],
    pub sigs: Vec<([u8; 32], [u8; 64])>,
}

/// schema/algorithm/manifest_sha256/signature_count, then exactly that many
/// `signature.<i>=<key id>:<r || s>` records with strictly ascending ids.
pub fn parse_envelope(bytes: &[u8]) -> Result<Envelope, String> {
    let ls = lines(bytes, MAX_SIG)?;
    let [("schema", "1"), ("algorithm", alg), ("manifest_sha256", h), ("signature_count", n), rest @ ..] = ls.as_slice() else {
        return Err("signature envelope is not schema=1/algorithm/manifest_sha256/signature_count".into());
    };
    if *alg != ALG {
        return Err(format!("unsupported signature algorithm {alg:?}"));
    }
    let manifest_sha256 = hex_bytes::<32>(h).ok_or("bad manifest_sha256")?;
    let n = positive(n).filter(|&n| n <= MAX_SIGNATURES).ok_or("bad signature_count")? as usize;
    if rest.len() != n {
        return Err("signature_count does not match the records".into());
    }
    let mut sigs: Vec<([u8; 32], [u8; 64])> = Vec::new();
    for (i, (k, v)) in rest.iter().enumerate() {
        if *k != format!("signature.{i}") {
            return Err(format!("signature record {i} is {k}"));
        }
        let (id, sig) = v.split_once(':').ok_or("bad signature record")?;
        let id = hex_bytes::<32>(id).ok_or("bad signature key id")?;
        let sig = hex_bytes::<64>(sig).ok_or("bad signature bytes")?;
        if sigs.last().is_some_and(|(prev, _)| *prev >= id) {
            return Err("signature key ids not strictly ascending".into());
        }
        sigs.push((id, sig));
    }
    Ok(Envelope { manifest_sha256, sigs })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Authenticode {
    Required,
    Unsigned,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Manifest {
    pub trust_epoch: u64,
    pub release_sequence: u64,
    pub version: Version,
    pub source_commit: String,
    pub sha256: [u8; 32],
    pub size: u64,
    pub authenticode: Authenticode,
    pub minimum_updater_version: Version,
    pub expires_unix: u64,
}

/// The 17 fields in their fixed order, no other line; the identity is
/// disk-manage's, the asset name and URL are the canonical ones for the tag.
pub fn parse_manifest(bytes: &[u8]) -> Result<Manifest, String> {
    let ls = lines(bytes, MAX_MANIFEST)?;
    if ls.len() != FIELDS.len() || ls.iter().zip(FIELDS).any(|((k, _), f)| *k != f) {
        return Err("manifest is not the canonical field list".into());
    }
    let f: Vec<&str> = ls.iter().map(|(_, v)| *v).collect();
    let bad = |what: &str| format!("manifest {what} is invalid");
    if f[0] != "2" {
        return Err(format!("unsupported manifest schema {:?}", f[0]));
    }
    if (f[1], f[2], f[3], f[4]) != (PRODUCT, REPOSITORY, CHANNEL, PLATFORM) {
        return Err("manifest is for another product, repository, channel or platform".into());
    }
    let trust_epoch = positive(f[5]).ok_or_else(|| bad("trust_epoch"))?;
    let release_sequence = positive(f[6]).ok_or_else(|| bad("release_sequence"))?;
    let version = parse_version(f[7]).ok_or_else(|| bad("version"))?;
    if f[8] != format!("v{version}") {
        return Err(format!("tag {:?} does not match version {version}", f[8]));
    }
    if f[9].len() != 40 || !f[9].bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(bad("source_commit"));
    }
    if f[10] != asset_name(version) || f[11] != installer_url(version) {
        return Err("manifest asset name or installer url is not the canonical one".into());
    }
    let sha256 = hex_bytes::<32>(f[12]).ok_or_else(|| bad("sha256"))?;
    let size = positive(f[13]).filter(|&n| n <= MAX_INSTALLER).ok_or_else(|| bad("size"))?;
    let authenticode = match f[14] {
        "required" => Authenticode::Required,
        "unsigned" => Authenticode::Unsigned,
        _ => return Err(bad("authenticode")),
    };
    let minimum_updater_version = parse_version(f[15]).filter(|&m| m <= version).ok_or_else(|| bad("minimum_updater_version"))?;
    let expires_unix = decimal(f[16]).ok_or_else(|| bad("expires_unix"))?;
    Ok(Manifest {
        trust_epoch,
        release_sequence,
        version,
        source_commit: f[9].to_string(),
        sha256,
        size,
        authenticode,
        minimum_updater_version,
        expires_unix,
    })
}

/// What this build trusts: its keyring, its epoch and its sequence floor.
pub struct Trust<'a> {
    pub keys: &'a [Key],
    pub epoch: u64,
    pub floor: u64,
}

/// The envelope must bind these exact bytes and every signature in it must
/// verify with a pinned, unrevoked key before a single field is read; then the
/// epoch, each key's sequence window, the floor and the expiry are checked.
/// `verify(point, digest, sig)` is the P-256 check (CNG in the app, a fake in
/// the pure tests).
pub fn verified_manifest(
    manifest: &[u8],
    envelope: &[u8],
    trust: &Trust,
    now_unix: u64,
    verify: impl Fn(&[u8; 64], &[u8; 32], &[u8; 64]) -> Result<bool, String>,
) -> Result<Manifest, String> {
    if manifest.len() > MAX_MANIFEST {
        return Err("manifest too large".into());
    }
    let env = parse_envelope(envelope)?;
    if sha256(&[manifest]) != env.manifest_sha256 {
        return Err("the signature envelope is for another manifest".into());
    }
    let digest = manifest_digest(manifest);
    let mut used = Vec::new();
    for (id, sig) in &env.sigs {
        let key = trust.keys.iter().find(|k| k.id == *id).ok_or_else(|| format!("unknown signing key {}", hex(id)))?;
        if key.role == Role::Revoked {
            return Err(format!("signing key {} is revoked", hex(id)));
        }
        if !verify(&key.point, &digest, sig)? {
            return Err("manifest signature does not verify".into());
        }
        used.push(key);
    }
    let m = parse_manifest(manifest)?;
    if m.trust_epoch != trust.epoch {
        return Err(format!("manifest trust epoch {} is not this build's {}", m.trust_epoch, trust.epoch));
    }
    for k in used {
        if k.trust_epoch != m.trust_epoch || m.release_sequence < k.not_before || m.release_sequence > k.not_after {
            return Err(format!("signing key {} may not sign release sequence {}", hex(&k.id), m.release_sequence));
        }
    }
    if m.release_sequence < trust.floor {
        return Err(format!("the published manifest (sequence {}) is older than this build ({})", m.release_sequence, trust.floor));
    }
    if m.expires_unix <= now_unix {
        return Err("the published manifest has expired".into());
    }
    Ok(m)
}

/// The persisted anti-replay record (`<app>\update\trust-state.txt`): the
/// highest sequence a verified manifest has shown this install, with its
/// version and manifest hash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrustState {
    pub trust_epoch: u64,
    pub highest_sequence: u64,
    pub highest_version: Version,
    pub manifest_sha256: [u8; 32],
}

impl TrustState {
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        let ls = lines(bytes, MAX_STATE)?;
        let [("schema", "1"), ("trust_epoch", e), ("highest_sequence", s), ("highest_version", v), ("manifest_sha256", h)] = ls.as_slice() else {
            return Err("not schema=1/trust_epoch/highest_sequence/highest_version/manifest_sha256".into());
        };
        let st = TrustState {
            trust_epoch: positive(e).ok_or("bad trust_epoch")?,
            highest_sequence: positive(s).ok_or("bad highest_sequence")?,
            highest_version: parse_version(v).ok_or("bad highest_version")?,
            manifest_sha256: hex_bytes::<32>(h).ok_or("bad manifest_sha256")?,
        };
        if st.text().as_bytes() != bytes {
            return Err("not canonical".into());
        }
        Ok(st)
    }

    pub fn text(&self) -> String {
        format!(
            "schema=1\ntrust_epoch={}\nhighest_sequence={}\nhighest_version={}\nmanifest_sha256={}\n",
            self.trust_epoch,
            self.highest_sequence,
            self.highest_version,
            hex(&self.manifest_sha256)
        )
    }

    /// A record from another epoch or below this build's floor says nothing
    /// the floor does not: it counts as absent.
    fn bounds(&self, floor: u64) -> bool {
        self.trust_epoch == TRUST_EPOCH && self.highest_sequence >= floor
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Current,
    Available,
}

/// Sakura's authorize_manifest over a verified manifest. Never older than the
/// running build. A stored record that cannot bound anything counts as absent,
/// never as an error: it sits where anyone with admin rights can delete it,
/// and a manual install raises the floor past it (Sakura #150: a stale record
/// must not fail harder than a missing one). Otherwise: no sequence below the
/// highest seen (replay), the same sequence only with the same version and
/// manifest hash (equivocation), a higher one only with a higher version.
/// Returns the record to persist when it moves.
pub fn authorize(
    current: Version,
    floor: u64,
    m: &Manifest,
    manifest_sha256: [u8; 32],
    previous: Option<&TrustState>,
) -> Result<(Decision, Option<TrustState>), String> {
    if m.version < current {
        return Err(format!("rollback refused: release {} is older than this build {current}", m.version));
    }
    if m.release_sequence < floor {
        return Err(format!("rollback refused: sequence {} is below this build's {floor}", m.release_sequence));
    }
    let decide = if m.version > current { Decision::Available } else { Decision::Current };
    let next = TrustState { trust_epoch: m.trust_epoch, highest_sequence: m.release_sequence, highest_version: m.version, manifest_sha256 };
    let Some(p) = previous.filter(|p| p.bounds(floor)) else {
        return Ok((decide, Some(next)));
    };
    if m.trust_epoch != p.trust_epoch {
        return Err("the manifest's trust epoch is not the recorded one".into());
    }
    if m.release_sequence < p.highest_sequence {
        return Err(format!("replay refused: sequence {} is below the {} already seen", m.release_sequence, p.highest_sequence));
    }
    if m.release_sequence == p.highest_sequence {
        if m.version != p.highest_version || manifest_sha256 != p.manifest_sha256 {
            return Err(format!("equivocation refused: sequence {} now names another release", m.release_sequence));
        }
        return Ok((decide, None));
    }
    if m.version <= p.highest_version {
        return Err(format!("refused: sequence {} rose but version {} is not above {}", m.release_sequence, m.version, p.highest_version));
    }
    Ok((decide, Some(next)))
}

/// What WinVerifyTrust said about the installer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signed {
    Valid,
    Absent,
}

pub const TRUST_E_NOSIGNATURE: i32 = 0x800B_0100_u32 as i32;

/// 0 is a valid signature and exactly TRUST_E_NOSIGNATURE is none; anything
/// else (an invalid, expired or revoked signature, a file WinVerifyTrust does
/// not know how to read) is an error, never "unsigned".
pub fn classify_trust(status: i32) -> Result<Signed, String> {
    match status {
        0 => Ok(Signed::Valid),
        TRUST_E_NOSIGNATURE => Ok(Signed::Absent),
        s => Err(format!("WinVerifyTrust refused the installer (0x{:08x})", s as u32)),
    }
}

/// The signed policy and the file must agree, both ways: a valid signature
/// on an `unsigned` release is as wrong as none on a `required` one.
pub fn authenticode_ok(policy: Authenticode, got: Signed) -> bool {
    matches!((policy, got), (Authenticode::Required, Signed::Valid) | (Authenticode::Unsigned, Signed::Absent))
}

/// Why a newer version must be installed by hand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Manual {
    /// not the copy setup.iss installed (the zip, a build tree)
    Portable,
    /// the release asks for a newer updater than this GUI
    Updater(Version),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Check {
    pub current: Version,
    pub latest: Version,
    /// SHA-256 of the exact signed manifest that supplied `latest`.  The UI
    /// returns this with the user's confirmation so a later fetch cannot
    /// silently install a different release.
    pub manifest_sha256: [u8; 32],
    pub manual: Option<Manual>,
}

impl Check {
    pub fn newer(&self) -> bool {
        self.latest > self.current
    }

    /// 「今すぐ更新」 is offered.
    pub fn auto(&self) -> bool {
        self.newer() && self.manual.is_none()
    }
}

#[cfg(windows)]
pub fn build_version() -> Result<Version, String> {
    parse_version(env!("CARGO_PKG_VERSION")).ok_or_else(|| "bad build version".into())
}

/// The newest manifest, verified, and the SHA-256 of its exact bytes.
#[cfg(windows)]
fn fetch(current: Version, floor: u64) -> Result<(Manifest, [u8; 32]), String> {
    let keys = parse_keyring(KEYRING)?;
    let ua = format!("disk-manage/{current}");
    let manifest = win::https_get(HOST, &latest_path(MANIFEST_NAME), &ua, MAX_MANIFEST)?;
    let envelope = win::https_get(HOST, &latest_path(SIG_NAME), &ua, MAX_SIG)?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(|_| "clock before 1970")?.as_secs();
    let m = verified_manifest(&manifest, &envelope, &Trust { keys: &keys, epoch: TRUST_EPOCH, floor }, now, win::verify_p256)?;
    Ok((m, sha256(&[&manifest])))
}

/// `authorize` against the record in `dir`, under its lock; the record is
/// replaced (tmp + rename) when it moves. A record that does not parse is an
/// error naming the file, since deleting it is the way out.
#[cfg(windows)]
fn authorize_stored(dir: &Path, current: Version, floor: u64, m: &Manifest, sha: [u8; 32]) -> Result<Decision, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let _lock = win::lock(&dir.join("trust-state.lock"), std::time::Duration::from_secs(2))?;
    let path = dir.join(STATE_NAME);
    let previous = match std::fs::read(&path) {
        Ok(b) => Some(TrustState::parse(&b).map_err(|e| format!("{}: {e} (delete it to start over)", path.display()))?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let (d, next) = authorize(current, floor, m, sha, previous.as_ref())?;
    if let Some(n) = next {
        let tmp = dir.join(format!("{STATE_NAME}.tmp"));
        let write = || -> std::io::Result<()> {
            use std::io::Write;
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(n.text().as_bytes())?;
            f.sync_all()?;
            drop(f);
            std::fs::rename(&tmp, &path)
        };
        write().map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(d)
}

/// Fetch, verify and compare against the running build. An installed copy
/// also holds the manifest against its trust record; a portable one has only
/// the floor and is told to update by hand.
#[cfg(windows)]
pub fn check() -> Result<Check, String> {
    let current = build_version()?;
    let floor = parse_sequence(SEQUENCE)?;
    let (m, sha) = fetch(current, floor)?;
    let manual = match win::installed_dir() {
        None => Some(Manual::Portable),
        Some(app) => {
            authorize_stored(&app.join(STAGING), current, floor, &m, sha)?;
            (m.minimum_updater_version > current).then_some(Manual::Updater(m.minimum_updater_version))
        }
    };
    Ok(Check { current, latest: m.version, manifest_sha256: sha, manual })
}

/// A confirmation is bound to both the displayed version and the exact
/// manifest bytes.  A newer release may appear between checking and pressing
/// "Update"; require a fresh confirmation in that case.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExpectedUpdate {
    pub version: Version,
    pub manifest_sha256: [u8; 32],
}

/// Stable marker the frontend recognizes to return to the refreshed
/// confirmation screen rather than reporting a failed installation.
pub const STALE_CONFIRMATION: &str = "UPDATE_CONFIRMATION_STALE";

pub fn confirmation_matches(expected: ExpectedUpdate, version: Version, manifest_sha256: [u8; 32]) -> bool {
    expected.version == version && expected.manifest_sha256 == manifest_sha256
}

/// A downloaded, verified installer, held by its guard until `launch`.
#[cfg(windows)]
pub struct Staged {
    guard: win::Guard,
    dir: PathBuf,
    path: PathBuf,
    pub version: Version,
    _apply: win::Lock,
}

/// Everything up to the launch: the single-flight lock, the manifest again,
/// the trust record, the download, the size + hash through the guard, and
/// WinVerifyTrust on the guard's handle against the signed policy. On any
/// failure the staged file is deleted.
#[cfg(windows)]
pub fn stage(dir: &Path, current: Version, floor: u64, expected: ExpectedUpdate) -> Result<Staged, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let apply = win::lock(&dir.join("apply.lock"), std::time::Duration::ZERO).map_err(|_| "another update is already running".to_string())?;
    let (m, sha) = fetch(current, floor)?;
    if !confirmation_matches(expected, m.version, sha) {
        return Err(STALE_CONFIRMATION.into());
    }
    if authorize_stored(dir, current, floor, &m, sha)? != Decision::Available {
        return Err(format!("{current} is already the newest version"));
    }
    if m.minimum_updater_version > current {
        return Err(format!("v{} needs updater {} or newer: install it from the release page", m.version, m.minimum_updater_version));
    }
    let path = dir.join(asset_name(m.version));
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("{}: {e}", path.display())),
    }
    let guard = download_verified(&path, &m, &format!("disk-manage/{current}"))?;
    Ok(Staged { guard, dir: dir.to_path_buf(), path, version: m.version, _apply: apply })
}

/// Download the manifest's installer to `path` (created new) and check it:
/// size + SHA-256 in memory, then again through the guard, then
/// WinVerifyTrust on the guard's handle against the signed policy. The file
/// is deleted on any failure.
#[cfg(windows)]
fn download_verified(path: &Path, m: &Manifest, ua: &str) -> Result<win::Guard, String> {
    let staged = (|| -> Result<win::Guard, String> {
        let body = win::https_get(HOST, &installer_path(m.version), ua, m.size as usize)?;
        if body.len() as u64 != m.size || sha256(&[&body]) != m.sha256 {
            return Err(format!("the downloaded installer is not the one the manifest names ({} bytes)", body.len()));
        }
        {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(path).map_err(|e| format!("{}: {e}", path.display()))?;
            f.write_all(&body).and_then(|_| f.sync_all()).map_err(|e| format!("{}: {e}", path.display()))?;
        }
        // from here the bytes are checked through this handle, and nobody can
        // write, rename or delete the file until setup's process exists
        let mut guard = win::Guard::open(path)?;
        guard.verify(m.size, m.sha256)?;
        let signed = win::authenticode(path, &guard)?;
        if !authenticode_ok(m.authenticode, signed) {
            return Err(format!("the installer's Authenticode ({signed:?}) contradicts the signed policy ({:?})", m.authenticode));
        }
        guard.same_path()?;
        Ok(guard)
    })();
    if staged.is_err() {
        let _ = std::fs::remove_file(path);
    }
    staged
}

#[cfg(windows)]
impl Staged {
    /// Abandon a verified download when the post-download busy check finds
    /// work that began while it was fetching.  The next attempt starts clean.
    pub fn discard(self) {
        let path = self.path.clone();
        drop(self);
        let _ = std::fs::remove_file(path);
    }

    /// Write pending.txt and start setup, the guard held until its process
    /// exists. A setup that exits within the first moments (a refusal) is
    /// reported here, while the GUI is still open.
    pub fn launch(self) -> Result<Version, String> {
        use std::os::windows::process::CommandExt;
        let log = self.dir.join(LOG_NAME);
        let pending = self.dir.join(PENDING_NAME);
        std::fs::write(&pending, pending_text(self.version)).map_err(|e| format!("{}: {e}", pending.display()))?;
        let child = self
            .guard
            .same_path()
            .and_then(|_| {
                std::process::Command::new(&self.path)
                    .raw_arg(setup_args(&log))
                    .current_dir(&self.dir)
                    .spawn()
                    .map_err(|e| format!("could not start {}: {e}", self.path.display()))
            });
        let mut child = match child {
            Ok(c) => c,
            Err(e) => {
                drop(self.guard);
                let _ = std::fs::remove_file(&pending);
                let _ = std::fs::remove_file(&self.path);
                return Err(e);
            }
        };
        drop(self.guard);
        let t0 = std::time::Instant::now();
        while t0.elapsed() < std::time::Duration::from_millis(1500) {
            match child.try_wait() {
                Ok(Some(st)) if !st.success() => {
                    let _ = std::fs::remove_file(&pending);
                    return Err(format!("setup stopped at once (exit code {}); log: {}", st.code().unwrap_or(-1), log.display()));
                }
                Ok(Some(_)) => break,
                Ok(None) => std::thread::sleep(std::time::Duration::from_millis(100)),
                // setup exists and runs; only its early result is unknown
                Err(_) => break,
            }
        }
        Ok(self.version)
    }
}

/// The previous install attempt's result, read once at startup.
#[cfg(windows)]
pub fn last_outcome() -> Option<Outcome> {
    let current = build_version().ok()?;
    take_outcome(&win::installed_dir()?.join(STAGING), current)
}

#[cfg(windows)]
pub mod win {
    use sha2::{Digest, Sha256};
    use std::ffi::c_void;
    use std::fs::{File, OpenOptions};
    use std::io::{Read, Seek, SeekFrom};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use std::path::{Path, PathBuf};
    use std::ptr::{null, null_mut};
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Networking::WinHttp::*;
    use windows_sys::Win32::Security::Cryptography::*;
    use windows_sys::Win32::Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_SHARE_READ};

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// ECDSA P-256 over a precomputed digest. Ok(false) for a well-formed
    /// signature that does not match; Err for a key CNG will not import or
    /// any other failure.
    pub fn verify_p256(point: &[u8; 64], digest: &[u8; 32], sig: &[u8; 64]) -> Result<bool, String> {
        const STATUS_INVALID_SIGNATURE: i32 = 0xC000_A000_u32 as i32;
        let mut blob = Vec::with_capacity(8 + 64);
        blob.extend_from_slice(&BCRYPT_ECDSA_PUBLIC_P256_MAGIC.to_le_bytes());
        blob.extend_from_slice(&32u32.to_le_bytes());
        blob.extend_from_slice(point);
        let mut key: BCRYPT_KEY_HANDLE = null_mut();
        let st = unsafe {
            BCryptImportKeyPair(BCRYPT_ECDSA_P256_ALG_HANDLE, null_mut(), BCRYPT_ECCPUBLIC_BLOB, &mut key, blob.as_ptr(), blob.len() as u32, 0)
        };
        if st != 0 {
            return Err(format!("BCryptImportKeyPair failed (NTSTATUS {st:#x})"));
        }
        let st = unsafe { BCryptVerifySignature(key, null(), digest.as_ptr(), 32, sig.as_ptr(), 64, 0) };
        unsafe { BCryptDestroyKey(key) };
        match st {
            0 => Ok(true),
            STATUS_INVALID_SIGNATURE => Ok(false),
            _ => Err(format!("BCryptVerifySignature failed (NTSTATUS {st:#x})")),
        }
    }

    struct H(*mut c_void);
    impl Drop for H {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { WinHttpCloseHandle(self.0) };
            }
        }
    }

    fn last(what: &str) -> String {
        format!("{what} failed (error {})", std::io::Error::last_os_error().raw_os_error().unwrap_or(0))
    }

    /// The URL the request ended at, after redirects.
    unsafe fn final_url(req: *mut c_void) -> Result<String, String> {
        let mut buf = vec![0u16; 2048];
        let mut len = (buf.len() * 2) as u32;
        if WinHttpQueryOption(req, WINHTTP_OPTION_URL, buf.as_mut_ptr().cast(), &mut len) == 0 {
            return Err(last("WinHttpQueryOption(URL)"));
        }
        let n = (len as usize / 2).min(buf.len());
        Ok(String::from_utf16_lossy(&buf[..n]).trim_end_matches('\0').to_string())
    }

    /// GET https://host/path through the system proxy settings, following
    /// redirects (never https -> http, never off GitHub), 200 only, at most
    /// `max` bytes.
    pub fn https_get(host: &str, path: &str, ua: &str, max: usize) -> Result<Vec<u8>, String> {
        unsafe {
            let ses = H(WinHttpOpen(wide(ua).as_ptr(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, null(), null(), 0));
            if ses.0.is_null() {
                return Err(last("WinHttpOpen"));
            }
            // resolve, connect, send, receive (ms)
            WinHttpSetTimeouts(ses.0, 10_000, 10_000, 10_000, 15_000);
            let policy: u32 = WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP;
            WinHttpSetOption(ses.0, WINHTTP_OPTION_REDIRECT_POLICY, (&policy as *const u32).cast(), 4);
            let con = H(WinHttpConnect(ses.0, wide(host).as_ptr(), INTERNET_DEFAULT_HTTPS_PORT, 0));
            if con.0.is_null() {
                return Err(last("WinHttpConnect"));
            }
            let req = H(WinHttpOpenRequest(con.0, wide("GET").as_ptr(), wide(path).as_ptr(), null(), null(), null(), WINHTTP_FLAG_SECURE));
            if req.0.is_null() {
                return Err(last("WinHttpOpenRequest"));
            }
            if WinHttpSendRequest(req.0, null(), 0, null(), 0, 0, 0) == 0 {
                return Err(last("WinHttpSendRequest"));
            }
            if WinHttpReceiveResponse(req.0, null_mut()) == 0 {
                return Err(last("WinHttpReceiveResponse"));
            }
            let url = final_url(req.0)?;
            if !super::allowed_url(&url) {
                return Err(format!("redirected off github: {url}"));
            }
            let mut status: u32 = 0;
            let mut len: u32 = 4;
            if WinHttpQueryHeaders(
                req.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                null(),
                (&mut status as *mut u32).cast(),
                &mut len,
                null_mut(),
            ) == 0
            {
                return Err(last("WinHttpQueryHeaders"));
            }
            if status != 200 {
                return Err(format!("HTTP {status}"));
            }
            let mut out = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                let mut n: u32 = 0;
                if WinHttpReadData(req.0, buf.as_mut_ptr().cast(), buf.len() as u32, &mut n) == 0 {
                    return Err(last("WinHttpReadData"));
                }
                if n == 0 {
                    return Ok(out);
                }
                out.extend_from_slice(&buf[..n as usize]);
                if out.len() > max {
                    return Err("response too large".into());
                }
            }
        }
    }

    /// This exe's folder when it is the installed copy (under %ProgramW6432%,
    /// the folder the CLIs' own installed-path checks use).
    pub fn installed_dir() -> Option<PathBuf> {
        let exe = std::env::current_exe().ok()?;
        let pf = std::env::var_os("ProgramW6432").or_else(|| std::env::var_os("ProgramFiles"))?;
        super::installed_dir(&exe, Path::new(&pf))
    }

    /// An exclusive (share-nothing) handle on a lock file, waited for up to
    /// `wait`.
    pub struct Lock(#[allow(dead_code)] File);

    pub fn lock(path: &Path, wait: Duration) -> Result<Lock, String> {
        const ERROR_SHARING_VIOLATION: i32 = 32;
        let t0 = Instant::now();
        loop {
            match OpenOptions::new().read(true).write(true).create(true).truncate(false).share_mode(0).open(path) {
                Ok(f) => return Ok(Lock(f)),
                Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION) && t0.elapsed() < wait => std::thread::sleep(Duration::from_millis(50)),
                Err(e) => return Err(format!("{}: {e}", path.display())),
            }
        }
    }

    fn identity(f: &File) -> Result<(u32, u64), String> {
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe { GetFileInformationByHandle(f.as_raw_handle() as HANDLE, &mut info) } == 0 {
            return Err(last("GetFileInformationByHandle"));
        }
        Ok((info.dwVolumeSerialNumber, (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow)))
    }

    /// A read handle on the staged installer that shares read only: while it
    /// lives nobody can write, rename or delete the file, yet WinVerifyTrust
    /// and the image loader can still open it. Every check goes through it.
    #[derive(Debug)]
    pub struct Guard {
        file: File,
        id: (u32, u64),
        path: PathBuf,
    }

    impl Guard {
        pub fn open(path: &Path) -> Result<Self, String> {
            let file = OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(path).map_err(|e| format!("{}: {e}", path.display()))?;
            let id = identity(&file)?;
            Ok(Guard { file, id, path: path.to_path_buf() })
        }

        /// The path still names the very file this handle has open.
        pub fn same_path(&self) -> Result<(), String> {
            let again = OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(&self.path).map_err(|e| format!("{}: {e}", self.path.display()))?;
            if identity(&again)? != self.id || identity(&self.file)? != self.id {
                return Err(format!("{} is no longer the file that was checked", self.path.display()));
            }
            Ok(())
        }

        /// Size and SHA-256 read back through this handle.
        pub fn verify(&mut self, size: u64, sha: [u8; 32]) -> Result<(), String> {
            self.same_path()?;
            let len = self.file.metadata().map_err(|e| e.to_string())?.len();
            if len != size {
                return Err(format!("the staged installer is {len} bytes, not {size}"));
            }
            self.file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
            let mut h = Sha256::new();
            let mut total = 0u64;
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                let n = self.file.read(&mut buf).map_err(|e| e.to_string())?;
                if n == 0 {
                    break;
                }
                total += n as u64;
                if total > size {
                    return Err("the staged installer grew".into());
                }
                h.update(&buf[..n]);
            }
            if total != size || <[u8; 32]>::from(h.finalize()) != sha {
                return Err("the staged installer does not match the manifest's SHA-256".into());
            }
            self.same_path()
        }

        fn raw(&self) -> HANDLE {
            self.file.as_raw_handle() as HANDLE
        }
    }

    /// WinVerifyTrust (Authenticode, whole-chain revocation) on the guard's
    /// own handle, the path given for the provider's sake.
    pub fn authenticode(path: &Path, guard: &Guard) -> Result<super::Signed, String> {
        use windows_sys::Win32::Security::WinTrust::*;
        let wpath: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        let mut fi = WINTRUST_FILE_INFO {
            cbStruct: std::mem::size_of::<WINTRUST_FILE_INFO>() as u32,
            pcwszFilePath: wpath.as_ptr(),
            hFile: guard.raw(),
            pgKnownSubject: null_mut(),
        };
        let mut data = WINTRUST_DATA {
            cbStruct: std::mem::size_of::<WINTRUST_DATA>() as u32,
            dwUIChoice: WTD_UI_NONE,
            fdwRevocationChecks: WTD_REVOKE_WHOLECHAIN,
            dwUnionChoice: WTD_CHOICE_FILE,
            Anonymous: WINTRUST_DATA_0 { pFile: &mut fi },
            dwStateAction: WTD_STATEACTION_VERIFY,
            dwProvFlags: WTD_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT | WTD_DISABLE_MD2_MD4,
            dwUIContext: WTD_UICONTEXT_INSTALL,
            ..Default::default()
        };
        let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
        let status = unsafe { WinVerifyTrust(null_mut(), &mut action, (&mut data as *mut WINTRUST_DATA).cast()) };
        // every VERIFY is paired with a CLOSE on the same state, failures included
        data.dwStateAction = WTD_STATEACTION_CLOSE;
        let close = unsafe { WinVerifyTrust(null_mut(), &mut action, (&mut data as *mut WINTRUST_DATA).cast()) };
        if close != 0 {
            return Err(format!("WinVerifyTrust cleanup failed (0x{:08x})", close as u32));
        }
        super::classify_trust(status)
    }

    /// Every running process's id and exe name.
    pub fn processes() -> Result<Vec<(u32, String)>, String> {
        use windows_sys::Win32::System::Diagnostics::ToolHelp::*;
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap == INVALID_HANDLE_VALUE {
                return Err(last("CreateToolhelp32Snapshot"));
            }
            let mut e: PROCESSENTRY32W = std::mem::zeroed();
            e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            let mut out = Vec::new();
            let mut ok = Process32FirstW(snap, &mut e);
            while ok != 0 {
                let n = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
                out.push((e.th32ProcessID, String::from_utf16_lossy(&e.szExeFile[..n])));
                ok = Process32NextW(snap, &mut e);
            }
            CloseHandle(snap);
            if out.is_empty() {
                return Err(last("Process32FirstW"));
            }
            Ok(out)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // two throwaway keys (generated for this test, never persisted) and a
    // manifest each signed through .NET's ECDsa.SignHash over the domain digest
    // — what update-key.ps1 -Sign does
    const POINT_1: &str = "48400be02de728af53c0efc3578b339157b64d07c4070756187b90abb6f71e95c3b72475a399e0c93dea2cc1ed25e3a48af87a6e3298e587ad961fb35e2ddbed";
    const ID_1: &str = "1255856457bbcf7e714a88365fc462b899865f09a808d2c2ec0a984c9254f968";
    const SIG_1: &str = "2cf004b3eef10df22980b1a9c6fe89480900f47ba52833024f46f23c9acb012842c24d5d05b3321588261497ba552f2bd74be42d0bd3f1dae32ccfaa4e064305";
    const POINT_2: &str = "b1b91dd923dcb2155de590c4af900bea993ff12275fe014a7734f9a53d45e9e2e68b090400da859c9719f6500e7e25d90b6d6e33b1a58abf63df9af7a628d63f";
    const ID_2: &str = "c7a16be445d6520725e7bcb6733d0ec3d51e1d790a473035b0336b841b7410e3";
    const SIG_2: &str = "f6c32ee0c5e8030c0ff7ce635b09dee94abc9818cc4301b3b48090db3755c79d223652ba5eca0b8a14d98cd0f621232792136951b64dce114a97267edbdf06d4";
    const MANIFEST_SHA: &str = "146a8c86368d46156a45ef959dc0b215ec7897cc701744bc7390cd3e99a99fe2";
    const DIGEST: &str = "146b8a6f19db375943353d8c941a448a47b5a25b787f3138618584c590e0fa81";
    const MANIFEST: &str = "schema=2\nproduct=disk-manage\nrepository=tsuyoshi-otake/disk-manage\nchannel=stable\n\
platform=windows-x86_64\ntrust_epoch=1\nrelease_sequence=7\nversion=9.8.7\ntag=v9.8.7\n\
source_commit=abababababababababababababababababababab\nasset_name=disk-manage-v9.8.7-setup.exe\n\
installer_url=https://github.com/tsuyoshi-otake/disk-manage/releases/download/v9.8.7/disk-manage-v9.8.7-setup.exe\n\
sha256=0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f\nsize=5871071\nauthenticode=unsigned\n\
minimum_updater_version=0.6.4\nexpires_unix=1900000000\n";
    const NOW: u64 = 1_800_000_000;

    fn key(point: &str, role: Role, not_before: u64, not_after: u64) -> Key {
        let point = hex_bytes::<64>(point).unwrap();
        Key { id: key_id(&point), role, point, trust_epoch: 1, not_before, not_after }
    }

    fn keys() -> Vec<Key> {
        vec![key(POINT_1, Role::Active, 1, u64::MAX), key(POINT_2, Role::Standby, 1, u64::MAX)]
    }

    fn envelope_for(manifest: &[u8], sigs: &[(&str, &str)]) -> String {
        let mut s = format!("schema=1\nalgorithm={ALG}\nmanifest_sha256={}\nsignature_count={}\n", hex(&sha256(&[manifest])), sigs.len());
        for (i, (id, sig)) in sigs.iter().enumerate() {
            s += &format!("signature.{i}={id}:{sig}\n");
        }
        s
    }

    fn keyring_text(keys: &[(&str, &str, &str)]) -> String {
        let mut s = format!("schema=1\nkey_count={}\n", keys.len());
        for (i, (id, role, point)) in keys.iter().enumerate() {
            s += &format!(
                "key.{i}.id={id}\nkey.{i}.role={role}\nkey.{i}.x={}\nkey.{i}.y={}\nkey.{i}.trust_epoch=1\nkey.{i}.not_before_sequence=1\nkey.{i}.not_after_sequence=18446744073709551615\n",
                &point[..64],
                &point[64..]
            );
        }
        s
    }

    fn yes(_: &[u8; 64], _: &[u8; 32], _: &[u8; 64]) -> Result<bool, String> {
        Ok(true)
    }

    fn never(_: &[u8; 64], _: &[u8; 32], _: &[u8; 64]) -> Result<bool, String> {
        panic!("verifier called")
    }

    fn trust(keys: &[Key]) -> Trust<'_> {
        Trust { keys, epoch: 1, floor: 1 }
    }

    #[test]
    fn versions_are_strict_and_ordered() {
        assert_eq!(parse_version("0.6.3"), Some(Version(0, 6, 3)));
        assert_eq!(parse_version("10.0.12"), Some(Version(10, 0, 12)));
        for bad in ["", "0.6", "0.6.3.1", "v0.6.3", "0.06.3", "0.6.-3", "0.6.3 ", "0.6.3-rc1", "1..2", "+1.2.3"] {
            assert_eq!(parse_version(bad), None, "{bad:?}");
        }
        assert!(Version(0, 10, 0) > Version(0, 9, 9));
        assert!(Version(1, 0, 0) > Version(0, 99, 99));
        let c = |cur, lat, manual| Check { current: cur, latest: lat, manifest_sha256: [0; 32], manual };
        assert!(c(Version(0, 6, 3), Version(0, 6, 4), None).newer());
        assert!(!c(Version(0, 6, 3), Version(0, 6, 3), None).newer());
        assert!(!c(Version(0, 6, 3), Version(0, 6, 2), None).newer());
        // the install is offered only for a newer version, in the installed copy
        assert!(c(Version(0, 6, 3), Version(0, 6, 4), None).auto());
        assert!(!c(Version(0, 6, 4), Version(0, 6, 4), None).auto());
        assert!(!c(Version(0, 6, 3), Version(0, 6, 4), Some(Manual::Portable)).auto());
        assert!(!c(Version(0, 6, 3), Version(0, 6, 4), Some(Manual::Updater(Version(0, 6, 4)))).auto());
    }

    #[test]
    fn confirmation_binds_the_version_and_exact_manifest() {
        let expected = ExpectedUpdate { version: Version(0, 6, 6), manifest_sha256: [7; 32] };
        assert!(confirmation_matches(expected, Version(0, 6, 6), [7; 32]));
        assert!(!confirmation_matches(expected, Version(0, 6, 7), [7; 32]), "a newer release needs a new confirmation");
        assert!(!confirmation_matches(expected, Version(0, 6, 6), [8; 32]), "different signed bytes need a new confirmation");
    }

    #[test]
    fn installer_path_is_the_url_on_github() {
        let v = Version(0, 6, 5);
        assert_eq!(format!("https://{HOST}{}", installer_path(v)), installer_url(v));
    }

    #[test]
    fn installed_only_inside_program_files() {
        let pf = Path::new(r"C:\Program Files");
        let at = |exe: &str| installed_dir(Path::new(exe), pf);
        assert_eq!(at(r"C:\Program Files\disk-manage\disk-manage-gui.exe"), Some(PathBuf::from(r"C:\Program Files\disk-manage")));
        assert!(at(r"c:\program files\Disk-Manage\disk-manage-gui.exe").is_some(), "case-insensitive");
        assert!(installed_dir(Path::new(r"C:\Program Files\dm\x.exe"), Path::new(r"C:\Program Files\")).is_some());
        for bad in [
            r"C:\Program Files\disk-manage-gui.exe",          // Program Files itself
            r"C:\Program FilesX\disk-manage\disk-manage-gui.exe",
            r"C:\Program Files (x86)\disk-manage\disk-manage-gui.exe",
            r"C:\Users\me\Downloads\disk-manage-v0.6.5-windows-x64\disk-manage-gui.exe",
            r"C:\Program Files\..\Users\me\disk-manage-gui.exe",
            r"D:\Program Files\disk-manage\disk-manage-gui.exe",
            "disk-manage-gui.exe",
        ] {
            assert_eq!(at(bad), None, "{bad}");
        }
    }

    #[test]
    fn setup_command_line_and_pending() {
        assert_eq!(
            setup_args(Path::new(r"C:\Program Files\disk-manage\update\install.log")),
            r#"/SILENT /SUPPRESSMSGBOXES /NORESTART /RELAUNCH /LOG="C:\Program Files\disk-manage\update\install.log""#
        );
        assert_eq!(pending_text(Version(0, 6, 5)), "version=0.6.5\n");
        assert_eq!(parse_pending(pending_text(Version(1, 2, 3)).as_bytes()), Some(Version(1, 2, 3)));
        for bad in [&b"version=0.6\n"[..], b"version=0.6.5", b"version=0.6.5\r\n", b"x=0.6.5\n", b"version=0.6.5\nx=1\n", b""] {
            assert_eq!(parse_pending(bad), None, "{bad:?}");
        }
    }

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("dm-update-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn the_outcome_is_read_once() {
        let d = temp_dir("outcome");
        assert_eq!(take_outcome(&d, Version(0, 6, 5)), None, "nothing pending");
        // the update took: the leftover installer goes, other files stay
        std::fs::write(d.join(PENDING_NAME), pending_text(Version(0, 6, 5))).unwrap();
        std::fs::write(d.join("disk-manage-v0.6.5-setup.exe"), b"x").unwrap();
        std::fs::write(d.join(STATE_NAME), b"keep").unwrap();
        std::fs::write(d.join(LOG_NAME), b"log").unwrap();
        assert_eq!(take_outcome(&d, Version(0, 6, 5)), Some(Outcome { target: Version(0, 6, 5), ok: true, log: None }));
        assert!(!d.join(PENDING_NAME).exists() && !d.join("disk-manage-v0.6.5-setup.exe").exists());
        assert!(d.join(STATE_NAME).exists());
        assert_eq!(take_outcome(&d, Version(0, 6, 5)), None, "only once");
        // it did not: the log is pointed at
        std::fs::write(d.join(PENDING_NAME), pending_text(Version(0, 6, 6))).unwrap();
        assert_eq!(take_outcome(&d, Version(0, 6, 5)), Some(Outcome { target: Version(0, 6, 6), ok: false, log: Some(d.join(LOG_NAME)) }));
        // a garbled marker is cleared and ignored
        std::fs::write(d.join(PENDING_NAME), b"junk").unwrap();
        assert_eq!(take_outcome(&d, Version(0, 6, 5)), None);
        assert!(!d.join(PENDING_NAME).exists());
        std::fs::remove_dir_all(&d).unwrap();
    }

    fn manifest(seq: u64, v: Version) -> Manifest {
        Manifest {
            trust_epoch: 1,
            release_sequence: seq,
            version: v,
            source_commit: "ab".repeat(20),
            sha256: [7; 32],
            size: 1,
            authenticode: Authenticode::Unsigned,
            minimum_updater_version: Version(0, 6, 4),
            expires_unix: 2_000_000_000,
        }
    }

    fn state(seq: u64, v: Version, sha: u8) -> TrustState {
        TrustState { trust_epoch: 1, highest_sequence: seq, highest_version: v, manifest_sha256: [sha; 32] }
    }

    #[test]
    fn trust_state_is_canonical() {
        let s = state(3, Version(0, 6, 6), 0xab);
        let text = s.text();
        assert_eq!(text, format!("schema=1\ntrust_epoch=1\nhighest_sequence=3\nhighest_version=0.6.6\nmanifest_sha256={}\n", "ab".repeat(32)));
        assert_eq!(TrustState::parse(text.as_bytes()), Ok(s));
        let cases = [
            text.replace('\n', "\r\n"),
            text.trim_end().to_string(),
            text.replace("schema=1", "schema=2"),
            text.replace("highest_sequence=3", "highest_sequence=03"),
            text.replace("highest_sequence=3", "highest_sequence=0"),
            text.replace("highest_version=0.6.6", "highest_version=0.6"),
            text.replace("trust_epoch=1\nhighest_sequence=3\n", "highest_sequence=3\ntrust_epoch=1\n"),
            text.replace(&"ab".repeat(32), &"AB".repeat(32)),
            format!("{text}x=1\n"),
            format!("\u{feff}{text}"),
        ];
        for (i, c) in cases.iter().enumerate() {
            assert!(TrustState::parse(c.as_bytes()).is_err(), "case {i}");
        }
    }

    #[test]
    fn authorize_keeps_sakuras_rules() {
        let cur = Version(0, 6, 5);
        let floor = 2;
        let m3 = manifest(3, Version(0, 6, 6));
        let (s3, sha3) = (state(3, Version(0, 6, 6), 3), [3; 32]);
        // nothing recorded: decided and recorded
        assert_eq!(authorize(cur, floor, &m3, sha3, None), Ok((Decision::Available, Some(s3.clone()))));
        assert_eq!(authorize(cur, floor, &manifest(2, cur), [2; 32], None).unwrap().0, Decision::Current);
        // the same release again: nothing to write
        assert_eq!(authorize(cur, floor, &m3, sha3, Some(&s3)), Ok((Decision::Available, None)));
        // equivocation: sequence 3 naming another version or other bytes
        assert!(authorize(cur, floor, &manifest(3, Version(0, 6, 7)), sha3, Some(&s3)).unwrap_err().contains("equivocation"));
        assert!(authorize(cur, floor, &m3, [9; 32], Some(&s3)).unwrap_err().contains("equivocation"));
        // replay: a lower sequence than seen, though still newer than this build
        let s4 = state(4, Version(0, 6, 7), 4);
        assert!(authorize(cur, floor, &m3, sha3, Some(&s4)).unwrap_err().contains("replay"));
        // forward: recorded; but a rise without a newer version is refused
        assert_eq!(authorize(cur, floor, &manifest(4, Version(0, 6, 7)), [4; 32], Some(&s3)), Ok((Decision::Available, Some(s4.clone()))));
        assert!(authorize(cur, floor, &manifest(4, Version(0, 6, 6)), [4; 32], Some(&s3)).is_err());
        // never older than this build, never below its floor
        assert!(authorize(cur, floor, &manifest(5, Version(0, 6, 4)), [5; 32], None).unwrap_err().contains("rollback"));
        assert!(authorize(cur, floor, &manifest(1, Version(0, 6, 6)), [1; 32], None).unwrap_err().contains("rollback"));
    }

    #[test]
    fn a_stale_record_never_fails_harder_than_a_missing_one() {
        // Sakura #150: a record below the floor (a manual install raised it) or
        // from another epoch is treated as absent, with the same result
        let cur = Version(0, 6, 8);
        let floor = 5;
        let m = manifest(6, Version(0, 6, 9));
        let missing = authorize(cur, floor, &m, [6; 32], None);
        assert!(missing.is_ok());
        let below = state(3, Version(0, 6, 6), 3);
        assert_eq!(authorize(cur, floor, &m, [6; 32], Some(&below)), missing);
        let mut epoch = state(6, Version(0, 6, 9), 9);
        epoch.trust_epoch = 2;
        assert_eq!(authorize(cur, floor, &m, [6; 32], Some(&epoch)), missing);
        // and the current release, just installed by hand, is Current either way
        let here = manifest(5, cur);
        assert_eq!(authorize(cur, floor, &here, [5; 32], Some(&below)).unwrap().0, Decision::Current);
        assert_eq!(authorize(cur, floor, &here, [5; 32], None).unwrap().0, Decision::Current);
    }

    #[test]
    fn authenticode_must_match_the_signed_policy() {
        assert_eq!(classify_trust(0), Ok(Signed::Valid));
        assert_eq!(classify_trust(TRUST_E_NOSIGNATURE), Ok(Signed::Absent));
        // TRUST_E_SUBJECT_FORM_UNKNOWN, TRUST_E_BAD_DIGEST, CERT_E_EXPIRED,
        // CERT_E_REVOKED, TRUST_E_PROVIDER_UNKNOWN: errors, never "unsigned"
        for s in [0x800B_0003_u32, 0x8009_6010, 0x800B_0101, 0x800B_010C, 0x800B_0001] {
            assert!(classify_trust(s as i32).is_err(), "{s:#x}");
        }
        assert!(authenticode_ok(Authenticode::Required, Signed::Valid));
        assert!(authenticode_ok(Authenticode::Unsigned, Signed::Absent));
        assert!(!authenticode_ok(Authenticode::Required, Signed::Absent));
        assert!(!authenticode_ok(Authenticode::Unsigned, Signed::Valid));
    }

    #[test]
    fn busy_refuses_whatever_a_new_build_could_disturb() {
        let me = 100;
        let procs = |names: &[(u32, &str)]| names.iter().map(|(p, n)| (*p, n.to_string())).collect::<Vec<_>>();
        let idle = procs(&[(4, "System"), (me, "disk-manage-gui.exe"), (7, "explorer.exe")]);
        let no_journal: Result<serde_json::Value, String> = Ok(serde_json::json!({ "exists": false }));
        let preos_idle: Result<serde_json::Value, String> = Ok(serde_json::json!({ "status": "idle" }));
        assert_eq!(busy(false, &idle, me, &no_journal, &preos_idle), None);
        assert_eq!(busy(false, &idle, me, &no_journal, &Ok(serde_json::json!({ "status": "done" }))), None);
        assert_eq!(busy(true, &idle, me, &no_journal, &preos_idle), Some(Busy::Run));
        let backup = procs(&[(me, "disk-manage-gui.exe"), (9, "PARTMOVE.EXE")]);
        assert_eq!(busy(false, &backup, me, &no_journal, &preos_idle), Some(Busy::Cli("partmove.exe".into())));
        assert_eq!(busy(false, &procs(&[(9, "ssdclone.exe")]), me, &no_journal, &preos_idle), Some(Busy::Cli("ssdclone.exe".into())));
        let two = procs(&[(me, "disk-manage-gui.exe"), (101, "disk-manage-gui.exe")]);
        assert_eq!(busy(false, &two, me, &no_journal, &preos_idle), Some(Busy::OtherGui));
        assert_eq!(busy(false, &idle, me, &Ok(serde_json::json!({ "exists": true, "error": "bad" })), &preos_idle), Some(Busy::Journal));
        for s in ["queued", "queued-disarmed", "interrupted", "failed", "failed-flying", "missing"] {
            assert_eq!(busy(false, &idle, me, &no_journal, &Ok(serde_json::json!({ "status": s }))), Some(Busy::Preos(s.into())), "{s}");
        }
        // not knowing is a refusal
        assert!(matches!(busy(false, &idle, me, &Err("timeout".into()), &preos_idle), Some(Busy::Unknown(_))));
        assert!(matches!(busy(false, &idle, me, &no_journal, &Err("bcdedit".into())), Some(Busy::Unknown(_))));
        assert!(matches!(busy(false, &idle, me, &Ok(serde_json::json!({})), &preos_idle), Some(Busy::Unknown(_))));
        assert!(matches!(busy(false, &idle, me, &no_journal, &Ok(serde_json::json!({}))), Some(Busy::Unknown(_))));
    }

    #[cfg(windows)]
    #[test]
    fn the_guard_pins_the_checked_file() {
        let d = temp_dir("guard");
        let p = d.join("setup.exe");
        let body = b"pretend installer bytes".to_vec();
        std::fs::write(&p, &body).unwrap();
        let sha = sha256(&[&body]);
        let mut g = win::Guard::open(&p).unwrap();
        g.verify(body.len() as u64, sha).unwrap();
        assert!(g.verify(body.len() as u64 + 1, sha).is_err(), "size");
        assert!(g.verify(body.len() as u64, [0; 32]).is_err(), "hash");
        // while it is held: no write, no rename, no delete, but readers may open it
        assert!(std::fs::OpenOptions::new().write(true).open(&p).is_err());
        assert!(std::fs::rename(&p, d.join("other.exe")).is_err());
        assert!(std::fs::remove_file(&p).is_err());
        assert!(std::fs::rename(&d, d.with_extension("moved")).is_err(), "its folder cannot be renamed either");
        assert_eq!(std::fs::read(&p).unwrap(), body);
        g.same_path().unwrap();
        drop(g);
        // once released the file can go, and a guard on a vanished path fails
        std::fs::rename(&p, d.join("old.exe")).unwrap();
        assert!(win::Guard::open(&p).is_err());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn winverifytrust_reads_the_guarded_file() {
        let d = temp_dir("trust");
        // this test binary is unsigned: exactly TRUST_E_NOSIGNATURE
        let exe = d.join("unsigned.exe");
        std::fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
        let g = win::Guard::open(&exe).unwrap();
        assert_eq!(win::authenticode(&exe, &g), Ok(Signed::Absent));
        drop(g);
        // not a PE at all: an error, not "unsigned"
        let txt = d.join("notes.txt");
        std::fs::write(&txt, b"hello").unwrap();
        let g = win::Guard::open(&txt).unwrap();
        assert!(win::authenticode(&txt, &g).is_err());
        drop(g);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn the_process_list_sees_this_process() {
        let me = std::process::id();
        assert!(win::processes().unwrap().iter().any(|(pid, _)| *pid == me));
    }

    #[test]
    fn urls_are_built_from_the_version_only() {
        let v = Version(0, 6, 4);
        assert_eq!(release_url(v), "https://github.com/tsuyoshi-otake/disk-manage/releases/tag/v0.6.4");
        assert_eq!(asset_name(v), "disk-manage-v0.6.4-setup.exe");
        assert_eq!(installer_url(v), "https://github.com/tsuyoshi-otake/disk-manage/releases/download/v0.6.4/disk-manage-v0.6.4-setup.exe");
        assert_eq!(latest_path(MANIFEST_NAME), "/tsuyoshi-otake/disk-manage/releases/latest/download/release-manifest-v2.txt");
    }

    #[test]
    fn downloads_stay_on_github() {
        assert!(allowed_url("https://github.com/tsuyoshi-otake/disk-manage/releases/latest/download/x"));
        assert!(allowed_url("https://release-assets.githubusercontent.com/github-production-release-asset/1?sp=r"));
        assert!(allowed_url("https://objects.githubusercontent.com:443/x"));
        for bad in [
            "http://github.com/x",
            "https://github.com.evil.example/x",
            "https://evil.example/github.com",
            "https://user@github.com/x",
            "https://github.com:8443/x",
            "https://raw.githubusercontent.com/x",
            "",
        ] {
            assert!(!allowed_url(bad), "{bad}");
        }
    }

    #[test]
    fn domains_and_key_ids() {
        assert_eq!(hex(&sha256(&[MANIFEST.as_bytes()])), MANIFEST_SHA);
        assert_eq!(hex(&manifest_digest(MANIFEST.as_bytes())), DIGEST);
        assert_eq!(hex(&key_id(&hex_bytes::<64>(POINT_1).unwrap())), ID_1);
        assert_eq!(hex(&key_id(&hex_bytes::<64>(POINT_2).unwrap())), ID_2);
        assert!(ID_1 < ID_2, "the fixtures' envelope order");
    }

    #[test]
    fn embedded_keyring_and_floor() {
        let keys = parse_keyring(KEYRING).unwrap();
        assert!(keys.iter().any(|k| k.role == Role::Active), "no active key: every manifest would be refused");
        assert!(keys.iter().all(|k| k.trust_epoch == TRUST_EPOCH), "a key outside this build's epoch");
        assert!(parse_sequence(SEQUENCE).unwrap() >= 1);
    }

    #[test]
    fn keyring_refusals() {
        let good = keyring_text(&[(ID_1, "active", POINT_1), (ID_2, "standby", POINT_2)]);
        assert_eq!(parse_keyring(good.as_bytes()).unwrap().len(), 2);
        let cases = [
            good.replace(ID_1, ID_2),                                      // id is not its point's hash
            good.replace("key.1.role=standby", "key.1.role=spare"),
            good.replace("key_count=2", "key_count=3"),
            good.replace("key_count=2", "key_count=02"),
            good.replace("key.0.not_before_sequence=1", "key.0.not_before_sequence=0"),
            good.replace("key.0.not_after_sequence=18446744073709551615", "key.0.not_after_sequence=18446744073709551616"),
            keyring_text(&[(ID_1, "active", POINT_1), (ID_1, "standby", POINT_1)]), // duplicate
            good.replace("key.1.", "key.2."),                              // numbering
            good.replace("schema=1", "schema=2"),
            good.replace('\n', "\r\n"),
            format!("\u{feff}{good}"),
        ];
        for (i, c) in cases.iter().enumerate() {
            assert!(parse_keyring(c.as_bytes()).is_err(), "case {i}");
        }
        let window = good.replace("key.0.not_after_sequence=18446744073709551615", "key.0.not_after_sequence=5")
            .replace("key.0.not_before_sequence=1", "key.0.not_before_sequence=6");
        assert!(parse_keyring(window.as_bytes()).is_err(), "not_after < not_before");
    }

    #[test]
    fn sequence_file() {
        assert_eq!(parse_sequence(b"1\n"), Ok(1));
        assert_eq!(parse_sequence(b"44\n"), Ok(44));
        for bad in [&b"0\n"[..], b"1", b"01\n", b"1\r\n", b"1\n\n", b" 1\n", b""] {
            assert!(parse_sequence(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn manifest_parses() {
        let m = parse_manifest(MANIFEST.as_bytes()).unwrap();
        assert_eq!(m.version, Version(9, 8, 7));
        assert_eq!(m.release_sequence, 7);
        assert_eq!(m.size, 5871071);
        assert_eq!(m.authenticode, Authenticode::Unsigned);
        assert_eq!(m.minimum_updater_version, Version(0, 6, 4));
        assert_eq!(m.expires_unix, 1_900_000_000);
    }

    #[test]
    fn manifest_refusals() {
        let ok = MANIFEST.to_string();
        let swap = ok.replace("trust_epoch=1\nrelease_sequence=7\n", "release_sequence=7\ntrust_epoch=1\n");
        let cases = [
            ok.trim_end().to_string(),                                               // last line unterminated
            ok.replace('\n', "\r\n"),                                                // CRLF
            format!("\u{feff}{ok}"),                                                 // BOM
            format!("{ok}extra=1\n"),                                                // unknown field
            ok.replace("channel=stable\n", ""),                                      // missing field
            swap,                                                                    // reordered
            ok.replace("schema=2", "schema=1"),
            ok.replace("product=disk-manage", "product=sakura-input"),
            ok.replace("repository=tsuyoshi-otake/disk-manage", "repository=evil/disk-manage"),
            ok.replace("channel=stable", "channel=beta"),
            ok.replace("platform=windows-x86_64", "platform=windows-arm64"),
            ok.replace("trust_epoch=1", "trust_epoch=0"),
            ok.replace("release_sequence=7", "release_sequence=07"),
            ok.replace("tag=v9.8.7", "tag=v9.8.8"),
            ok.replace("source_commit=abab", "source_commit=ABAB"),
            ok.replace("asset_name=disk-manage-v9.8.7-setup.exe", "asset_name=other.exe"),
            ok.replace("https://github.com/tsuyoshi", "https://evil.example/tsuyoshi"),
            ok.replace("setup.exe\nsha256", "setup.exe?x=1\nsha256"),
            ok.replace("sha256=0f0f", "sha256=0F0F"),
            ok.replace("size=5871071", "size=0"),
            ok.replace("size=5871071", format!("size={}", MAX_INSTALLER + 1).as_str()),
            ok.replace("authenticode=unsigned", "authenticode=none"),
            ok.replace("minimum_updater_version=0.6.4", "minimum_updater_version=9.8.8"),
            ok.replace("expires_unix=1900000000", "expires_unix=-1"),
            ok.replace("size=5871071", "size= 5871071"),                            // padding
            ok.replace("size=5871071\n", "size=5871071\n\n"),                       // blank line
            format!("{ok}{}", "x=".to_string() + &"a".repeat(MAX_MANIFEST)),         // too large
        ];
        for (i, c) in cases.iter().enumerate() {
            assert!(parse_manifest(c.as_bytes()).is_err(), "case {i}: {c:?}");
        }
    }

    #[test]
    fn envelope_refusals() {
        let m = MANIFEST.as_bytes();
        let good = envelope_for(m, &[(ID_1, SIG_1), (ID_2, SIG_2)]);
        assert_eq!(parse_envelope(good.as_bytes()).unwrap().sigs.len(), 2);
        let s4: Vec<(&str, &str)> = vec![(ID_1, SIG_1); 4];
        let cases = [
            good.replace(ALG, "ecdsa-p384-sha384-p1363"),
            good.replace("signature_count=2", "signature_count=1"),
            good.replace("signature_count=2", "signature_count=0"),
            envelope_for(m, &[]),
            envelope_for(m, &s4),                                         // more than 3
            envelope_for(m, &[(ID_2, SIG_2), (ID_1, SIG_1)]),            // unsorted
            envelope_for(m, &[(ID_1, SIG_1), (ID_1, SIG_1)]),            // duplicate
            good.replace(&SIG_1[..8], &SIG_1[..8].to_uppercase()),
            good.replace(SIG_1, &SIG_1[..126]),                           // short r || s
            good.replace("signature.1=", "signature.2="),
            format!("{good}extra=1\n"),
            good.replace("schema=1", "schema=2"),
            good.trim_end().to_string(),
        ];
        for (i, c) in cases.iter().enumerate() {
            assert!(parse_envelope(c.as_bytes()).is_err(), "case {i}: {c:?}");
        }
    }

    #[test]
    fn verification_gates_every_field() {
        let m = MANIFEST.as_bytes();
        let ks = keys();
        let one = envelope_for(m, &[(ID_1, SIG_1)]);
        let both = envelope_for(m, &[(ID_1, SIG_1), (ID_2, SIG_2)]);
        assert_eq!(verified_manifest(m, one.as_bytes(), &trust(&ks), NOW, yes).unwrap().version, Version(9, 8, 7));
        assert!(verified_manifest(m, both.as_bytes(), &trust(&ks), NOW, yes).is_ok());
        // every supplied signature must verify, not just one
        let first_only = |p: &[u8; 64], _: &[u8; 32], _: &[u8; 64]| Ok(*p == ks[0].point);
        assert!(verified_manifest(m, one.as_bytes(), &trust(&ks), NOW, first_only).is_ok());
        assert!(verified_manifest(m, both.as_bytes(), &trust(&ks), NOW, first_only).is_err());
        // the verifier sees the domain digest, never the raw manifest
        let digest_only = |_: &[u8; 64], d: &[u8; 32], _: &[u8; 64]| Ok(hex(d) == DIGEST);
        assert!(verified_manifest(m, one.as_bytes(), &trust(&ks), NOW, digest_only).is_ok());
        // an unknown key id, or an envelope for other bytes, never reaches the verifier
        let zero = "00".repeat(32);
        let stranger = envelope_for(m, &[(zero.as_str(), SIG_1)]);
        assert!(verified_manifest(m, stranger.as_bytes(), &trust(&ks), NOW, never).unwrap_err().contains("unknown"));
        let mut tampered = m.to_vec();
        tampered[MANIFEST.find("size=").unwrap() + 5] = b'6';
        let e = verified_manifest(&tampered, one.as_bytes(), &trust(&ks), NOW, never).unwrap_err();
        assert!(e.contains("another manifest"), "{e}");
        // a bad signature over garbage is a signature error, not a parse error
        let g = envelope_for(b"garbage", &[(ID_1, SIG_1)]);
        let no = |_: &[u8; 64], _: &[u8; 32], _: &[u8; 64]| Ok(false);
        assert!(verified_manifest(b"garbage", g.as_bytes(), &trust(&ks), NOW, no).unwrap_err().contains("signature"));
        // a revoked key fails even with a good signature
        let revoked = vec![key(POINT_1, Role::Revoked, 1, u64::MAX)];
        assert!(verified_manifest(m, one.as_bytes(), &trust(&revoked), NOW, never).unwrap_err().contains("revoked"));
        // a retired key signs only inside its window (the manifest is sequence 7)
        let retired_in = vec![key(POINT_1, Role::Retired, 1, 7)];
        assert!(verified_manifest(m, one.as_bytes(), &trust(&retired_in), NOW, yes).is_ok());
        let retired_out = vec![key(POINT_1, Role::Retired, 1, 6)];
        assert!(verified_manifest(m, one.as_bytes(), &trust(&retired_out), NOW, yes).is_err());
        let not_yet = vec![key(POINT_1, Role::Active, 8, u64::MAX)];
        assert!(verified_manifest(m, one.as_bytes(), &trust(&not_yet), NOW, yes).is_err());
        let mut other_epoch = keys();
        other_epoch[0].trust_epoch = 2;
        assert!(verified_manifest(m, one.as_bytes(), &trust(&other_epoch), NOW, yes).is_err());
        assert!(verified_manifest(m, one.as_bytes(), &Trust { keys: &ks, epoch: 2, floor: 1 }, NOW, yes).is_err());
        // the floor: a manifest older than this build
        assert!(verified_manifest(m, one.as_bytes(), &Trust { keys: &ks, epoch: 1, floor: 7 }, NOW, yes).is_ok());
        assert!(verified_manifest(m, one.as_bytes(), &Trust { keys: &ks, epoch: 1, floor: 8 }, NOW, yes).unwrap_err().contains("older"));
        // the expiry is strict
        assert!(verified_manifest(m, one.as_bytes(), &trust(&ks), 1_899_999_999, yes).is_ok());
        assert!(verified_manifest(m, one.as_bytes(), &trust(&ks), 1_900_000_000, yes).unwrap_err().contains("expired"));
    }

    #[cfg(windows)]
    #[test]
    fn dotnet_signatures_verify_with_cng() {
        let m = MANIFEST.as_bytes();
        let ks = keys();
        for (point, sig) in [(POINT_1, SIG_1), (POINT_2, SIG_2)] {
            let point = hex_bytes::<64>(point).unwrap();
            let sig = hex_bytes::<64>(sig).unwrap();
            assert!(win::verify_p256(&point, &manifest_digest(m), &sig).unwrap());
            let mut bad = sig;
            bad[10] ^= 1;
            assert!(!win::verify_p256(&point, &manifest_digest(m), &bad).unwrap());
        }
        // the raw-manifest hash (no domain) is not what was signed
        let p1 = hex_bytes::<64>(POINT_1).unwrap();
        assert!(!win::verify_p256(&p1, &sha256(&[m]), &hex_bytes::<64>(SIG_1).unwrap()).unwrap());
        // the end-to-end path with the real verifier, one and two signatures
        for env in [envelope_for(m, &[(ID_1, SIG_1)]), envelope_for(m, &[(ID_1, SIG_1), (ID_2, SIG_2)])] {
            let got = verified_manifest(m, env.as_bytes(), &trust(&ks), NOW, win::verify_p256).unwrap();
            assert_eq!(got.version, Version(9, 8, 7));
        }
        // a signature by the other key under this key's id fails
        let swapped = envelope_for(m, &[(ID_1, SIG_2)]);
        assert!(verified_manifest(m, swapped.as_bytes(), &trust(&ks), NOW, win::verify_p256).is_err());
    }

    // network: `cargo test --release --manifest-path gui/Cargo.toml -- --ignored live`.
    // The real path: github.com's releases/latest/download -> the asset CDN,
    // then the embedded keyring, floor and expiry.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn live_latest_manifest() {
        let c = check().unwrap();
        assert!(c.latest >= c.current, "{c:?}");
        // a test binary is never the installed copy
        assert_eq!(c.manual, Some(Manual::Portable));
        let e = win::https_get(HOST, &latest_path("no-such-asset.txt"), "disk-manage/test", 4096).unwrap_err();
        assert_eq!(e, "HTTP 404");
    }

    // The latest release's real installer through download_verified: the
    // download, the guard's size + hash, WinVerifyTrust against the signed
    // policy, and the guard holding the file. A folder with a space, like
    // Program Files.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn live_download_latest_installer() {
        let (m, _) = fetch(Version(0, 0, 1), 1).unwrap();
        let d = temp_dir("live dl");
        let p = d.join(asset_name(m.version));
        let g = download_verified(&p, &m, "disk-manage/test").unwrap();
        assert_eq!(std::fs::metadata(&p).unwrap().len(), m.size);
        assert!(std::fs::rename(&p, d.join("x.exe")).is_err());
        assert!(std::fs::remove_file(&p).is_err());
        drop(g);
        // the file exists now, so a second download refuses to overwrite it
        assert!(download_verified(&p, &m, "disk-manage/test").is_err());
        assert!(!p.exists(), "a failed download leaves nothing behind");
        let mut bad = m;
        bad.sha256[0] ^= 1;
        assert!(download_verified(&p, &bad, "disk-manage/test").unwrap_err().contains("not the one"));
        assert!(!p.exists());
        std::fs::remove_dir_all(&d).unwrap();
    }

    // Runs the latest release's setup for real with setup_args (from an
    // elevated shell): it reinstalls that release into Program Files.
    // DM_LIVE_SETUP=1 to opt in.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn live_launch_latest_setup() {
        if std::env::var_os("DM_LIVE_SETUP").is_none() {
            return;
        }
        let (m, _) = fetch(Version(0, 0, 1), 1).unwrap();
        let d = temp_dir("live setup");
        let path = d.join(asset_name(m.version));
        let guard = download_verified(&path, &m, "disk-manage/test").unwrap();
        let staged = Staged { guard, dir: d.clone(), path: path.clone(), version: m.version, _apply: win::lock(&d.join("apply.lock"), std::time::Duration::ZERO).unwrap() };
        assert_eq!(staged.launch().unwrap(), m.version);
        assert_eq!(parse_pending(&std::fs::read(d.join(PENDING_NAME)).unwrap()), Some(m.version));
        // wait for setup (setup.exe stays until setup.tmp is done) and read its log
        let t0 = std::time::Instant::now();
        while t0.elapsed() < std::time::Duration::from_secs(300) {
            let running = win::processes().unwrap().iter().any(|(_, n)| n.eq_ignore_ascii_case(&asset_name(m.version)));
            if !running {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        let log = std::fs::read_to_string(d.join(LOG_NAME)).unwrap();
        assert!(log.contains("Installation process succeeded"), "{log}");
    }
}
