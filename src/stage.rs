//! Durable proof shared by recluster and NTFS -> FAT32. A tally alone
//! cannot distinguish a different tree of the same size.
use crate::fmove::{self, Fs, Kind};
use crate::guid::Guid;
use crate::preos::Sha256;
use crate::splitmerge::ROOT_SKIP;

pub const MARKER: &str = ".partmove-stage";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Proof {
    pub digest: String,
    pub formatting: bool,
}

impl Proof {
    pub fn parse(value: &str) -> Result<Self, String> {
        let (flag, digest) = value.split_once(':').ok_or("journal: missing stage proof")?;
        if !(digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()) || digest.is_empty() && flag == "false") {
            return Err("journal: bad stage digest".into());
        }
        Ok(Self { digest: digest.into(), formatting: flag.parse().map_err(|_| "journal: bad format flag")? })
    }
}

/// Hash an unambiguous sequence of paths, kinds, lengths and file/link
/// digests. Only the pre-move source excludes explicitly accepted losses.
pub fn digest(fs: &dyn Fs, root: &str, skip: &[&str], destination: Option<&str>) -> Result<String, String> {
    let mut entries = fs.walk(root, skip)?;
    entries.sort_by(|a, b| a.rel.cmp(&b.rel));
    let mut hash = Sha256::default();
    for e in entries {
        if let Some(dst) = destination {
            if !fs.carries(&e, &fmove::join(dst, &e.rel)) {
                continue;
            }
            if e.rel.split('\\').next().is_some_and(|p| p.eq_ignore_ascii_case(MARKER))
                || e.rel.to_ascii_lowercase().ends_with(fmove::PARTIAL)
            {
                return Err(format!("{} conflicts with a staging name; rename it before retrying", e.rel));
            }
        }
        hash.update(&(e.rel.len() as u64).to_le_bytes());
        hash.update(e.rel.as_bytes());
        hash.update(&[match e.kind { Kind::Dir => 0, Kind::File => 1, Kind::Link => 2 }]);
        hash.update(&e.size.to_le_bytes());
        if e.kind != Kind::Dir {
            hash.update(&fs.hash(&fmove::join(root, &e.rel))?);
        }
    }
    Ok(hash.finish().iter().map(|b| format!("{b:02x}")).collect())
}

pub fn check(fs: &dyn Fs, path: &str, id: Guid) -> Result<(), String> {
    fs.check_stage_path(path)?;
    match fs.marker(&fmove::join(path, MARKER))? {
        Some(value) if value == id.to_string() => Ok(()),
        Some(_) => Err("the stage folder belongs to another run; refusing to touch it".into()),
        None => Err("cannot read the stage folder ownership marker; refusing to touch it".into()),
    }
}

/// Only an empty directory can be claimed. On resume require our original
/// marker. The proof is saved before the first source file is touched.
pub fn claim(fs: &mut dyn Fs, path: &str, id: Guid, proof: &Proof) -> Result<(), String> {
    fs.check_stage_path(path)?;
    if !proof.digest.is_empty() {
        return check(fs, path, id);
    }
    fs.mkdir(path)?;
    fs.check_stage_path(path)?;
    if !fs.walk(path, &[])?.is_empty() {
        check(fs, path, id)?;
        if !fs.walk(path, &[MARKER])?.is_empty() {
            return Err("stage folder must be empty before the first move".into());
        }
        return Ok(());
    }
    fs.create_marker(&fmove::join(path, MARKER), &id.to_string())
}

pub fn verify(fs: &dyn Fs, root: &str, staged: bool, proof: &Proof) -> Result<(), String> {
    let skip = if staged { &[MARKER][..] } else { ROOT_SKIP };
    if proof.digest.is_empty() || digest(fs, root, skip, None)? != proof.digest {
        return Err(if staged {
            "stage content changed; refusing to format".into()
        } else {
            "restored volume is incomplete or changed; retaining journal".into()
        });
    }
    Ok(())
}

/// Called only after the completed restore has been saved. A crash during
/// cleanup may already have removed either the marker or the empty folder.
pub fn cleanup(fs: &mut dyn Fs, path: &str, id: Guid) -> Result<(), String> {
    fs.check_stage_path(path)?;
    if fs.exists(path)? {
        if !fs.walk(path, &[])?.is_empty() {
            check(fs, path, id)?;
            if !fs.walk(path, &[MARKER])?.is_empty() {
                return Err("unexpected entries remain in the stage folder".into());
            }
            fs.remove(&fmove::join(path, MARKER))?;
        }
        fs.remove(path)?;
    }
    Ok(())
}
