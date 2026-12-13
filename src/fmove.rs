//! Cross-volume file moves for `split` / `merge` (#17).
//!
//! A move between volumes is a copy plus a delete, so it is never atomic. Every
//! file goes through: copy to `<dst>.dm-partial` -> hash both sides -> rename to
//! `<dst>` -> delete the source. The final name only ever appears after the
//! contents matched, so at any crash point each file is at the source, or at
//! both (verified), or at the destination only — never nowhere. That makes the
//! move restartable without a per-file journal: a re-run walks what is left at
//! the source; a destination that already exists under its final name is a
//! verified copy (the destination root is created by us and starts empty), so
//! only the source delete is redone.
//!
//! Directories are created before their contents and get their own metadata
//! (attributes, security, timestamps) after them, then the emptied source
//! directory is removed. Links (symlinks, junctions) are moved as links, never
//! followed.

use std::collections::HashMap;
use std::fmt::Write as _;

pub const PARTIAL: &str = ".dm-partial";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
    /// a symbolic link or junction: recreated as a link at the destination
    Link,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// relative to the walked root, `\`-separated, never empty
    pub rel: String,
    pub kind: Kind,
    /// data bytes for files, 0 otherwise
    pub size: u64,
}

pub type Hash = [u8; 32];

/// The file system the move runs on. Paths are full paths; the Win32 side uses
/// `\\?\Volume{guid}\...` so neither volume needs a drive letter.
pub trait Fs {
    /// Everything under `root` except `skip` names at its top level, parents
    /// before children; links are listed, not followed.
    fn walk(&self, root: &str, skip: &[&str]) -> Result<Vec<Entry>, String>;
    fn exists(&self, path: &str) -> Result<bool, String>;
    /// Creates the directory if it is missing.
    fn mkdir(&mut self, path: &str) -> Result<(), String>;
    /// Copies a file or link with everything that belongs to it (data, alternate
    /// streams, security, attributes, timestamps) to a new `dst`, durably.
    /// Returns the hash of the source data as it was read.
    fn copy(&mut self, src: &str, dst: &str) -> Result<Hash, String>;
    /// The hash of a file's data (for a link: of its reparse data).
    fn hash(&self, path: &str) -> Result<Hash, String>;
    /// Same-volume rename that never replaces an existing `to`, durable.
    fn rename(&mut self, from: &str, to: &str) -> Result<(), String>;
    /// Removes a file, a link or an empty directory; a missing one is fine.
    fn remove(&mut self, path: &str) -> Result<(), String>;
    /// Gives `dst` the directory metadata of `src` (after its contents moved).
    fn dir_meta(&mut self, src: &str, dst: &str) -> Result<(), String>;
    /// Reject reparse points in the staging path before touching its contents.
    fn check_stage_path(&self, _path: &str) -> Result<(), String> { Ok(()) }
    /// Create a small, durable ownership marker.  Staged operations use this
    /// before accepting an existing destination directory after a crash.
    fn create_marker(&mut self, path: &str, value: &str) -> Result<(), String>;
    /// Read an ownership marker; `None` means it does not exist.
    fn marker(&self, path: &str) -> Result<Option<String>, String>;
    /// Whether `e` can be carried to `dst` at all: when false the source is
    /// removed without a copy — an accepted loss, it never reaches the
    /// destination (a link or an over-4 GiB file heading for FAT32). Always
    /// true for a full-fidelity move.
    fn carries(&self, _e: &Entry, _dst: &str) -> bool {
        true
    }
}

pub fn join(root: &str, rel: &str) -> String {
    if rel.is_empty() {
        root.to_string()
    } else if root.ends_with('\\') {
        format!("{root}{rel}")
    } else {
        format!("{root}\\{rel}")
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    pub files: u64,
    pub bytes: u64,
}

/// What is left to move under `src` (for the plan and the progress total).
pub fn tally(entries: &[Entry]) -> Tally {
    let mut t = Tally::default();
    for e in entries {
        if e.kind != Kind::Dir {
            t.files += 1;
            t.bytes += e.size;
        }
    }
    t
}

/// The room a `move_tree(src, dst)` run still needs at `dst` when an earlier
/// run may already have moved part of it: a file whose final destination name
/// is published costs nothing more (`move_one` re-hashes it and only drops
/// the source), and a `<rel>.dm-partial` is removed before its file's fresh
/// copy, so its bytes come back. `dst` maps the destination's current files
/// rel -> size. Returns (bytes the run still writes, bytes it frees first).
pub fn remaining_need(entries: &[Entry], dst: &HashMap<String, u64>, per_file: u64) -> (u64, u64) {
    let (mut need, mut freed) = (0u64, 0u64);
    for e in entries {
        if e.kind == Kind::Dir || dst.contains_key(&e.rel) {
            continue;
        }
        need += e.size + per_file;
        if let Some(p) = dst.get(&format!("{}{PARTIAL}", e.rel)) {
            freed += p;
        }
    }
    (need, freed)
}

fn hex(h: &Hash) -> String {
    let mut s = String::new();
    for b in h {
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// Moves everything under `src` into `dst` (created if missing). `skip` names at
/// the top of `src` stay (a volume root's System Volume Information and
/// $RECYCLE.BIN). When `remove_root`, the emptied `src` itself goes too.
/// `progress(files_done, bytes_done)` counts what this call moved.
pub fn move_tree(
    fs: &mut dyn Fs,
    src: &str,
    dst: &str,
    skip: &[&str],
    remove_root: bool,
    progress: &mut dyn FnMut(Tally),
) -> Result<Tally, String> {
    let entries = fs.walk(src, skip)?;
    fs.mkdir(dst)?;
    let mut done = Tally::default();
    for e in &entries {
        let s = join(src, &e.rel);
        let d = join(dst, &e.rel);
        match e.kind {
            Kind::Dir => {
                if fs.carries(e, &d) {
                    fs.mkdir(&d)?;
                }
            }
            Kind::File | Kind::Link => {
                if fs.carries(e, &d) {
                    move_one(fs, &s, &d)?;
                    done.files += 1;
                    done.bytes += e.size;
                    progress(done);
                } else {
                    // an accepted loss: the source goes without a copy
                    fs.remove(&s)?;
                }
            }
        }
    }
    // deepest first, so a parent is empty when its turn comes
    for e in entries.iter().rev().filter(|e| e.kind == Kind::Dir) {
        let s = join(src, &e.rel);
        let d = join(dst, &e.rel);
        if fs.carries(e, &d) {
            fs.dir_meta(&s, &d)?;
        }
        fs.remove(&s)?;
    }
    if remove_root {
        fs.dir_meta(src, dst)?;
        fs.remove(src)?;
    }
    Ok(done)
}

fn move_one(fs: &mut dyn Fs, s: &str, d: &str) -> Result<(), String> {
    if fs.exists(d)? {
        // published earlier, so it was verified; a crash came before the delete.
        // Check once more before the only destructive step.
        let (hs, hd) = (fs.hash(s)?, fs.hash(d)?);
        if hs != hd {
            return Err(format!("{d} already exists and differs from {s}; nothing was deleted"));
        }
        return fs.remove(s);
    }
    let tmp = format!("{d}{PARTIAL}");
    fs.remove(&tmp)?;
    let hs = fs.copy(s, &tmp)?;
    let ht = fs.hash(&tmp)?;
    if hs != ht {
        let _ = fs.remove(&tmp);
        return Err(format!("copy of {s} does not match (sha256 {} vs {}); the source is kept", hex(&hs), hex(&ht)));
    }
    fs.rename(&tmp, d)?;
    fs.remove(s)
}

#[cfg(test)]
pub mod mem {
    //! An in-memory file system with crash injection, for the unit tests and the PBT.
    use super::*;
    use std::collections::BTreeMap;

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum Node {
        Dir,
        File(Vec<u8>),
        Link(String),
    }

    #[derive(Clone, Debug, Default)]
    pub struct MemFs {
        pub nodes: BTreeMap<String, Node>,
        /// mutating calls left before a simulated crash (None: never)
        pub budget: Option<usize>,
        /// corrupt the data of the next copy (a bad cable, a lying disk)
        pub corrupt_next: bool,
        /// lowercase rel paths `carries` drops (the conversion's accepted losses)
        pub drops: std::collections::BTreeSet<String>,
        /// volume roots whose fs is FAT: links cannot be carried into them
        pub fat: std::collections::BTreeSet<String>,
    }

    pub const CRASH: &str = "crash";

    pub fn sha(b: &[u8]) -> Hash {
        crate::preos::sha256(b)
    }

    impl MemFs {
        fn tick(&mut self) -> Result<(), String> {
            match &mut self.budget {
                Some(0) => Err(CRASH.into()),
                Some(n) => {
                    *n -= 1;
                    Ok(())
                }
                None => Ok(()),
            }
        }
        fn parent(p: &str) -> &str {
            p.rsplit_once('\\').map(|(a, _)| a).unwrap_or("")
        }
        fn check_parent(&self, p: &str) -> Result<(), String> {
            let up = Self::parent(p);
            match self.nodes.get(up) {
                Some(Node::Dir) => Ok(()),
                _ => Err(format!("no parent directory for {p}")),
            }
        }
        fn data(n: &Node) -> Vec<u8> {
            match n {
                Node::File(b) => b.clone(),
                Node::Link(t) => t.as_bytes().to_vec(),
                Node::Dir => Vec::new(),
            }
        }
    }

    impl Fs for MemFs {
        fn walk(&self, root: &str, skip: &[&str]) -> Result<Vec<Entry>, String> {
            if self.nodes.get(root) != Some(&Node::Dir) {
                return Err(format!("{root} is not a directory"));
            }
            let pre = format!("{root}\\");
            let mut v = Vec::new();
            // BTreeMap order puts "a" before "a\b": parents first
            for (k, n) in self.nodes.range(pre.clone()..) {
                let Some(rel) = k.strip_prefix(&pre) else { break };
                let top = rel.split('\\').next().unwrap_or("");
                if skip.iter().any(|s| s.eq_ignore_ascii_case(top)) {
                    continue;
                }
                // a link's target is never descended into: the map has no children under it
                let (kind, size) = match n {
                    Node::Dir => (Kind::Dir, 0),
                    Node::File(b) => (Kind::File, b.len() as u64),
                    Node::Link(_) => (Kind::Link, 0),
                };
                v.push(Entry { rel: rel.to_string(), kind, size });
            }
            Ok(v)
        }
        fn exists(&self, path: &str) -> Result<bool, String> {
            Ok(self.nodes.contains_key(path))
        }
        fn mkdir(&mut self, path: &str) -> Result<(), String> {
            match self.nodes.get(path) {
                Some(Node::Dir) => Ok(()),
                Some(_) => Err(format!("{path} exists and is not a directory")),
                None => {
                    self.tick()?;
                    self.check_parent(path)?;
                    self.nodes.insert(path.into(), Node::Dir);
                    Ok(())
                }
            }
        }
        fn copy(&mut self, src: &str, dst: &str) -> Result<Hash, String> {
            self.tick()?;
            let n = self.nodes.get(src).cloned().ok_or(format!("{src} not found"))?;
            if self.nodes.contains_key(dst) {
                return Err(format!("{dst} exists"));
            }
            self.check_parent(dst)?;
            let h = sha(&Self::data(&n));
            let mut copy = n;
            if std::mem::take(&mut self.corrupt_next)
                && let Node::File(b) = &mut copy
            {
                b.push(0xee);
            }
            self.nodes.insert(dst.into(), copy);
            Ok(h)
        }
        fn hash(&self, path: &str) -> Result<Hash, String> {
            let n = self.nodes.get(path).ok_or(format!("{path} not found"))?;
            Ok(sha(&Self::data(n)))
        }
        fn rename(&mut self, from: &str, to: &str) -> Result<(), String> {
            self.tick()?;
            if self.nodes.contains_key(to) {
                return Err(format!("{to} exists"));
            }
            let n = self.nodes.remove(from).ok_or(format!("{from} not found"))?;
            self.nodes.insert(to.into(), n);
            Ok(())
        }
        fn remove(&mut self, path: &str) -> Result<(), String> {
            if !self.nodes.contains_key(path) {
                return Ok(());
            }
            let pre = format!("{path}\\");
            if self.nodes.range(pre.clone()..).next().is_some_and(|(k, _)| k.starts_with(&pre)) {
                return Err(format!("{path} is not empty"));
            }
            self.tick()?;
            self.nodes.remove(path);
            Ok(())
        }
        fn dir_meta(&mut self, _src: &str, dst: &str) -> Result<(), String> {
            match self.nodes.get(dst) {
                Some(Node::Dir) => Ok(()),
                _ => Err(format!("{dst} is not a directory")),
            }
        }
        fn create_marker(&mut self, path: &str, value: &str) -> Result<(), String> {
            if self.nodes.contains_key(path) {
                return Err(format!("{path} already exists"));
            }
            self.check_parent(path)?;
            self.nodes.insert(path.into(), Node::File(value.as_bytes().to_vec()));
            Ok(())
        }
        fn marker(&self, path: &str) -> Result<Option<String>, String> {
            match self.nodes.get(path) {
                None => Ok(None),
                Some(Node::File(b)) => String::from_utf8(b.clone())
                    .map(Some)
                    .map_err(|_| format!("{path} is not a text marker")),
                Some(_) => Err(format!("{path} is not a marker file")),
            }
        }
        fn carries(&self, e: &Entry, dst: &str) -> bool {
            // the entry or one of its ancestors sits in the drop set
            let mut p = e.rel.to_lowercase();
            loop {
                if self.drops.contains(&p) {
                    return false;
                }
                let Some((a, _)) = p.rsplit_once('\\') else { break };
                p = a.to_string();
            }
            // a link cannot land on a FAT volume
            !(e.kind == Kind::Link && self.fat.iter().any(|r| dst == *r || dst.starts_with(&format!("{r}\\"))))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::mem::*;
    use super::*;

    fn world() -> MemFs {
        let mut m = MemFs::default();
        for d in ["B:", "B:\\docs", "B:\\docs\\old", "B:\\System Volume Information", "A:"] {
            m.nodes.insert(d.into(), Node::Dir);
        }
        m.nodes.insert("B:\\a.txt".into(), Node::File(b"alpha".to_vec()));
        m.nodes.insert("B:\\docs\\b.bin".into(), Node::File(vec![7; 3000]));
        m.nodes.insert("B:\\docs\\old\\c".into(), Node::File(Vec::new()));
        m.nodes.insert("B:\\docs\\link".into(), Node::Link("C:\\target".into()));
        m.nodes.insert("B:\\System Volume Information\\x".into(), Node::File(b"vss".to_vec()));
        m
    }

    const SKIP: &[&str] = &["System Volume Information", "$RECYCLE.BIN"];

    fn files(m: &MemFs, root: &str) -> Vec<(String, Node)> {
        let pre = format!("{root}\\");
        m.nodes
            .iter()
            .filter_map(|(k, n)| k.strip_prefix(&pre).map(|r| (r.to_string(), n.clone())))
            .filter(|(_, n)| *n != Node::Dir)
            .collect()
    }

    #[test]
    fn moves_everything_but_the_skipped_names() {
        let mut m = world();
        let before = files(&m, "B:");
        let mut seen = Vec::new();
        let t = move_tree(&mut m, "B:", "A:\\_merged_B", SKIP, false, &mut |t| seen.push(t)).unwrap();
        assert_eq!(t, Tally { files: 4, bytes: 3005 });
        assert_eq!(seen.last(), Some(&t));
        let after: Vec<_> = files(&m, "A:\\_merged_B");
        let moved: Vec<_> = before.iter().filter(|(r, _)| !r.starts_with("System")).cloned().collect();
        assert_eq!(after, moved);
        // the source keeps only its root and the skipped tree
        let left: Vec<_> = m.nodes.keys().filter(|k| k.starts_with("B:")).cloned().collect();
        assert_eq!(left, ["B:", "B:\\System Volume Information", "B:\\System Volume Information\\x"]);
        assert!(m.nodes.keys().all(|k| !k.ends_with(PARTIAL)));
    }

    #[test]
    fn remove_root_takes_the_folder_too() {
        let mut m = world();
        move_tree(&mut m, "B:\\docs", "A:\\docs", &[], true, &mut |_| {}).unwrap();
        assert!(!m.nodes.contains_key("B:\\docs"));
        assert_eq!(m.nodes.get("A:\\docs\\old\\c"), Some(&Node::File(Vec::new())));
        assert_eq!(m.nodes.get("A:\\docs\\link"), Some(&Node::Link("C:\\target".into())));
    }

    #[test]
    fn a_bad_copy_keeps_the_source_and_publishes_nothing() {
        let mut m = world();
        m.corrupt_next = true;
        let e = move_tree(&mut m, "B:", "A:\\m", SKIP, false, &mut |_| {}).unwrap_err();
        assert!(e.contains("does not match"), "{e}");
        assert_eq!(m.nodes.get("B:\\a.txt"), Some(&Node::File(b"alpha".to_vec())));
        assert!(!m.nodes.contains_key("A:\\m\\a.txt"));
        assert!(!m.nodes.contains_key(&format!("A:\\m\\a.txt{PARTIAL}")));
    }

    #[test]
    fn a_different_file_under_the_final_name_is_never_overwritten_or_deleted_for() {
        let mut m = world();
        m.nodes.insert("A:\\m".into(), Node::Dir);
        m.nodes.insert("A:\\m\\a.txt".into(), Node::File(b"other".to_vec()));
        let e = move_tree(&mut m, "B:", "A:\\m", SKIP, false, &mut |_| {}).unwrap_err();
        assert!(e.contains("differs"), "{e}");
        assert_eq!(m.nodes.get("B:\\a.txt"), Some(&Node::File(b"alpha".to_vec())));
        assert_eq!(m.nodes.get("A:\\m\\a.txt"), Some(&Node::File(b"other".to_vec())));
    }

    /// `remaining_need` prices a resumed move: published destinations cost
    /// nothing and a `.dm-partial`'s bytes are freed before its file's copy.
    #[test]
    fn remaining_need_counts_only_what_is_left() {
        let entries = vec![
            Entry { rel: "dir".into(), kind: Kind::Dir, size: 0 },
            Entry { rel: "dir\\a".into(), kind: Kind::File, size: 100 },
            Entry { rel: "b".into(), kind: Kind::File, size: 200 },
            Entry { rel: "c".into(), kind: Kind::File, size: 300 },
        ];
        let mut dst = HashMap::new();
        // `a` published: only the source delete is left — nothing to write
        dst.insert("dir\\a".into(), 100);
        // `b` interrupted mid-copy: the partial frees its 50 before b's 200
        dst.insert(format!("b{PARTIAL}"), 50);
        assert_eq!(remaining_need(&entries, &dst, 4), (200 + 300 + 2 * 4, 50));
        // a fresh destination needs everything
        assert_eq!(remaining_need(&entries, &HashMap::new(), 4), (600 + 3 * 4, 0));
        // a stray partial for a file not in the entries frees nothing
        let mut odd = HashMap::new();
        odd.insert(format!("ghost{PARTIAL}"), 50);
        assert_eq!(remaining_need(&entries, &odd, 4), (600 + 3 * 4, 0));
    }

    /// Every file is somewhere at every crash point, and re-running after any
    /// crash finishes the same move.
    #[test]
    fn crash_anywhere_then_rerun() {
        let base = world();
        let want = files(&base, "B:").into_iter().filter(|(r, _)| !r.starts_with("System")).collect::<Vec<_>>();
        let mut k = 0;
        loop {
            let mut m = base.clone();
            m.budget = Some(k);
            let r = move_tree(&mut m, "B:", "A:\\m", SKIP, false, &mut |_| {});
            for (rel, n) in &want {
                let at_src = m.nodes.get(&join("B:", rel)) == Some(n);
                let at_dst = m.nodes.get(&join("A:\\m", rel)) == Some(n);
                assert!(at_src || at_dst, "crash after {k} ops lost {rel}");
                // only verified copies carry the final name
                if let Some(d) = m.nodes.get(&join("A:\\m", rel)) {
                    assert_eq!(d, n, "crash after {k}: unverified {rel} published");
                }
            }
            if r.is_ok() {
                break;
            }
            assert_eq!(r.unwrap_err(), CRASH);
            m.budget = None;
            move_tree(&mut m, "B:", "A:\\m", SKIP, false, &mut |_| {}).unwrap();
            assert_eq!(files(&m, "A:\\m"), want, "re-run after crash at {k}");
            assert!(m.nodes.keys().all(|p| !p.ends_with(PARTIAL)), "re-run after crash at {k} left a partial");
            assert_eq!(files(&m, "B:").len(), 1, "only the skipped file stays");
            k += 1;
        }
        assert!(k > 10);
    }

    #[test]
    fn rerun_on_a_finished_move_is_a_no_op() {
        let mut m = world();
        move_tree(&mut m, "B:", "A:\\m", SKIP, false, &mut |_| {}).unwrap();
        let snap = m.nodes.clone();
        let t = move_tree(&mut m, "B:", "A:\\m", SKIP, false, &mut |_| {}).unwrap();
        assert_eq!(t, Tally::default());
        assert_eq!(m.nodes, snap);
    }

    #[test]
    fn join_and_tally() {
        assert_eq!(join("A:\\", "x"), "A:\\x");
        assert_eq!(join("A:", "x"), "A:\\x");
        assert_eq!(join("A:\\m", ""), "A:\\m");
        let e = [
            Entry { rel: "d".into(), kind: Kind::Dir, size: 0 },
            Entry { rel: "d\\f".into(), kind: Kind::File, size: 10 },
            Entry { rel: "l".into(), kind: Kind::Link, size: 0 },
        ];
        assert_eq!(tally(&e), Tally { files: 2, bytes: 10 });
    }
}
