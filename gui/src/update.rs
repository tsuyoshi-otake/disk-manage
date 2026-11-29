//! Update check, step 1: notify only. The scheme is Sakura Input's updater's
//! (its verification/update-signing-v2.md) with disk-manage's names: every
//! release carries `release-manifest-v2.txt` and its detached signature
//! envelope `release-manifest-v2.sig`; the GUI fetches both from the newest
//! release (`releases/latest/download/...`) and says when a newer version
//! exists. Nothing is downloaded or run: the release page opens in the browser.
//!
//! No manifest field is read before the envelope binds the exact bytes and
//! every signature in it verifies against the keyring compiled into this build
//! (update-signing/public-keys-v1.txt). The GUI runs elevated and scheduled
//! backups run the installed exe as SYSTEM, so step 2 (install) will lean on
//! this check; SHA256SUMS alone would not do, since whoever controls a release
//! controls those too. Step 2 also brings the persisted highest-sequence state;
//! for a notice the embedded floor and the expiry are enough (a replayed old
//! manifest can only hide an update, which blocking the request does as well).

use sha2::{Digest, Sha256};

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

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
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

#[derive(Debug, PartialEq, Eq)]
pub struct Check {
    pub current: Version,
    pub latest: Version,
}

impl Check {
    pub fn newer(&self) -> bool {
        self.latest > self.current
    }
}

/// Fetch, verify and compare against the running build.
#[cfg(windows)]
pub fn check() -> Result<Check, String> {
    let current = parse_version(env!("CARGO_PKG_VERSION")).ok_or("bad build version")?;
    let keys = parse_keyring(KEYRING)?;
    let floor = parse_sequence(SEQUENCE)?;
    let ua = format!("disk-manage/{current}");
    let manifest = win::https_get(HOST, &latest_path(MANIFEST_NAME), &ua, MAX_MANIFEST)?;
    let envelope = win::https_get(HOST, &latest_path(SIG_NAME), &ua, MAX_SIG)?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(|_| "clock before 1970")?.as_secs();
    let m = verified_manifest(&manifest, &envelope, &Trust { keys: &keys, epoch: TRUST_EPOCH, floor }, now, win::verify_p256)?;
    Ok(Check { current, latest: m.version })
}

#[cfg(windows)]
pub mod win {
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Networking::WinHttp::*;
    use windows_sys::Win32::Security::Cryptography::*;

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
        assert!(Check { current: Version(0, 6, 3), latest: Version(0, 6, 4) }.newer());
        assert!(!Check { current: Version(0, 6, 3), latest: Version(0, 6, 3) }.newer());
        assert!(!Check { current: Version(0, 6, 3), latest: Version(0, 6, 2) }.newer());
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
        let e = win::https_get(HOST, &latest_path("no-such-asset.txt"), "disk-manage/test", 4096).unwrap_err();
        assert_eq!(e, "HTTP 404");
    }
}
