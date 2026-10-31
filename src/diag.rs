//! `diag` (#62): the problem-report bundle — which files go in, and the redaction every one of
//! them passes through before it is written. Disk serial numbers, the user name and the
//! computer name are replaced by placeholders; the rest (layouts, logs, BCD, journals) is kept
//! as it is, because that is what a report needs.

/// What to hide. Serials are numbered so two disks stay apart in the report.
#[derive(Debug, Clone, Default)]
pub struct Secrets {
    pub serials: Vec<String>,
    pub user: Option<String>,
    pub computer: Option<String>,
}

/// The placeholders `redact` writes; never treated as secrets themselves.
pub const SERIAL: &str = "<serial>";
pub const USER: &str = "<user>";
pub const COMPUTER: &str = "<computer>";

/// Secrets shorter than this are not searched for: they would match all over the text.
pub const MIN_SECRET: usize = 3;

fn serial_n(i: usize) -> String {
    format!("<serial-{}>", i + 1)
}

/// ASCII-case-insensitive replacement of every occurrence of `needle` (byte lengths do not
/// change under ASCII lowercasing, so offsets carry over).
fn replace_ci(text: &str, needle: &str, with: &str) -> String {
    if needle.is_empty() {
        return text.to_string();
    }
    let hay = text.to_ascii_lowercase();
    let pat = needle.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    while let Some(i) = hay[at..].find(&pat) {
        let i = at + i;
        out.push_str(&text[at..i]);
        out.push_str(with);
        at = i + pat.len();
    }
    out.push_str(&text[at..]);
    out
}

/// Replace the value after each `marker` (matched ASCII-case-insensitively) up to the first
/// of `ends` (or the end of the line) with `with`.
fn mask_after(text: &str, marker: &str, ends: &[&str], with: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for (n, line) in text.split('\n').enumerate() {
        if n > 0 {
            out.push('\n');
        }
        let low = line.to_ascii_lowercase();
        let mut at = 0;
        while let Some(i) = low[at..].find(marker) {
            let v = at + i + marker.len();
            let rest = &line[v..];
            let cr = rest.ends_with('\r') as usize;
            let len = ends.iter().filter_map(|e| rest.find(e)).min().unwrap_or(rest.len() - cr);
            out.push_str(&line[at..v]);
            if rest[..len].trim().is_empty() || rest[..len].trim().starts_with('<') {
                out.push_str(&rest[..len]);
            } else {
                out.push_str(with);
            }
            at = v + len;
        }
        out.push_str(&line[at..]);
    }
    out
}

/// `\Users\<name>\` (any profile, any case) → `\Users\<user>\`.
fn mask_profiles(text: &str) -> String {
    let marker = "\\users\\";
    let low = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    while let Some(i) = low[at..].find(marker) {
        // JSON doubles the backslashes: `\\Users\\name`
        let v = at + i + marker.len();
        let v = v + text[v..].len() - text[v..].trim_start_matches('\\').len();
        // a profile name may hold spaces: up to the next separator (masking too much is safe)
        let end = text[v..].find(['\\', '/', '"', '\r', '\n', '\'']).map_or(text.len(), |e| v + e);
        out.push_str(&text[at..v]);
        let name = &text[v..end];
        let keep = name.is_empty() || name.starts_with('<') || ["public", "default", "all users"].contains(&name.to_ascii_lowercase().as_str());
        out.push_str(if keep { name } else { USER });
        at = end;
    }
    out.push_str(&text[at..]);
    out
}

/// Hide the secrets in `text`: every known serial / user / computer name, then whatever still
/// looks like a serial field (`serial  : …`, `, serial …,`, `"serial":"…"` — disks that are
/// gone but still in the logs) and every user profile path.
pub fn redact(text: &str, s: &Secrets) -> String {
    let mut known: Vec<(String, String)> = Vec::new();
    for (i, v) in s.serials.iter().enumerate() {
        known.push((v.trim().to_string(), serial_n(i)));
    }
    if let Some(u) = &s.user {
        known.push((u.trim().to_string(), USER.into()));
    }
    if let Some(c) = &s.computer {
        known.push((c.trim().to_string(), COMPUTER.into()));
    }
    known.retain(|(v, _)| v.len() >= MIN_SECRET);
    // longest first, so a secret inside a longer one cannot leave the rest of it behind
    known.sort_by_key(|k| std::cmp::Reverse(k.0.len()));
    let mut t = text.to_string();
    for (v, with) in &known {
        t = replace_ci(&t, v, with);
    }
    let t = mask_after(&t, "serial  : ", &[], SERIAL);
    let t = mask_after(&t, ", serial ", &[", "], SERIAL);
    let t = mask_after(&t, "\"serial\":\"", &["\""], SERIAL);
    mask_profiles(&t)
}

/// One file of the bundle and how collecting it went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// path inside the zip
    pub name: String,
    /// what it is, for the reader of the manifest
    pub what: String,
    /// bytes written, or why it is missing
    pub result: Result<u64, String>,
}

/// manifest.txt: what the bundle holds, what was hidden and what was not.
pub fn manifest(version: &str, time: &str, entries: &[Entry]) -> String {
    let mut m = format!("disk-manage diagnostic bundle\npartmove {version}, created {time}\n\n");
    m += "Hidden in every file: disk serial numbers (<serial-N>, <serial>), the user name and\n";
    m += "user profile folders (<user>), the computer name (<computer>). Volume labels, partition\n";
    m += "layouts, BCD entries and the logs' commands are kept: they are what the report is for.\n";
    m += "Nothing on any disk was changed to make this bundle.\n\n";
    let w = entries.iter().map(|e| e.name.len()).max().unwrap_or(0);
    for e in entries {
        match &e.result {
            Ok(n) => m += &format!("  {:<w$}  {:>9} B  {}\n", e.name, n, e.what),
            Err(why) => m += &format!("  {:<w$}  {:>11}  {} — not collected: {}\n", e.name, "-", e.what, why.replace('\n', " ")),
        }
    }
    m
}

/// `disk-manage-diag-<YYYYMMDD-HHMMSS>.zip` for an ISO-8601 UTC time (`2026-10-28T17:02:29Z`).
pub fn zip_name(iso: &str) -> String {
    let digits: String = iso.chars().filter(char::is_ascii_digit).collect();
    let (d, t) = digits.split_at(digits.len().min(8));
    format!("disk-manage-diag-{d}-{t}.zip")
}
