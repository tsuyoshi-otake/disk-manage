//! Regression cases for issue #130. No disk devices or BCD access.
use super::*;
use std::fs;

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("partmove-{}-{stamp}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn preos_unreadable_is_never_initial_and_can_resume() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = Scratch::new();
    let path = dir.0.join(preos::JOURNAL_FILE);
    assert!(read_preos_progress(&dir.0).unwrap().is_none());
    fs::write(&path, [0xff]).unwrap();
    assert!(read_preos_progress(&dir.0).is_err());
    assert_eq!(fs::read(&path).unwrap(), [0xff]);
    let id = guid::Guid([1; 16]);
    let queue = preos::Journal::initial(0, id, id, vec![alloc::Step::Move {
        num: 3, part: id, orig_type: guid::BASIC_DATA, from: 20, to: 60, length: 40,
    }]);
    let mut saved = queue.clone();
    saved.done = 1;
    fs::write(&path, saved.to_signed()).unwrap();
    let lock = fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap();
    assert!(read_preos_progress(&dir.0).is_err());
    drop(lock);
    let restored = read_preos_progress(&dir.0).unwrap();
    assert_eq!(queue.resume_from(restored.as_deref()).unwrap().done, 1);
}

fn head(len: u64) -> image::Head {
    image::Head {
        version: 2, compressed: false, incremental: false, sector_size: 512, bps: 512, cluster: 4096,
        total_sectors: len / 512 - 1, disk_guid: guid::Guid([1; 16]), part_guid: guid::Guid([2; 16]),
        ptype: guid::BASIC_DATA, attrs: 0, part_length: len, data_bytes: len,
    }
}

#[test]
fn raw_fallback_covers_the_tail_exactly_once() {
    for len in [8 * MIB, RUN, RUN + 512, 3 * RUN + 4096] {
        let h = head(len);
        let n = h.total_sectors / 8;
        for map in [None, Some((vec![], n)), Some((vec![255; n.div_ceil(8) as usize], n))] {
            let extents = raw_image_extents(len, n, h.cluster, map);
            let table: Vec<_> = extents.iter().map(|e| image::ExtentEnt { off: e.off, len: e.len, stored: e.len }).collect();
            image::validate_table(&h, &table).unwrap();
            assert_eq!(table.last().map(|e| e.off + e.len), Some(len));
        }
    }
}

// A real v2 image with one block, optionally linked to the previous file.
fn fixture(path: &Path, base: Option<(&str, &image::Image)>, fill: u8) -> image::Image {
    let mut h = head(8192);
    h.incremental = base.is_some();
    let bs = image::block_size(h.cluster);
    let h2 = image::Head2 {
        id: guid::Guid([fill; 16]),
        base_id: base.map_or(guid::Guid([0; 16]), |(_, b)| b.id()),
        base_sha: base.map_or([0; 32], |(_, b)| b.trailer),
        name: base.map_or_else(Vec::new, |(n, _)| n.as_bytes().to_vec()),
        created: 1, block_size: bs, num_blocks: 1,
    };
    let mut bytes = image::head_bytes(&h, 1);
    bytes.extend(image::head2_bytes(&h2));
    bytes.extend(h2.name);
    bytes.extend(image::table_bytes(&[image::ExtentEnt { off: 0, len: h.data_bytes, stored: h.data_bytes }]));
    let data = vec![fill; h.data_bytes as usize];
    let mut hasher = image::BlockHasher::new(bs, h.part_length);
    hasher.feed(0, &data);
    bytes.extend(data);
    bytes.extend(hasher.finish().bytes());
    let mut digest = preos::Sha256::default();
    digest.update(&bytes);
    bytes.extend(digest.finish());
    fs::write(path, &bytes).unwrap();
    let mut f = fs::File::open(path).unwrap();
    image::verify_file(&mut img_read(&mut f), bytes.len() as u64).unwrap()
}

#[test]
fn backup_refuses_every_ancestor_and_existing_scratch() {
    let dir = Scratch::new();
    let a = dir.0.join("A.pmimg");
    let b = dir.0.join("B.pmimg");
    let c = dir.0.join("C.pmimg");
    let root = fixture(&a, None, 1);
    fixture(&b, Some(("A.pmimg", &root)), 2);
    let base = b.to_str().unwrap();
    for output in [&a, &b, &dir.0.join("a.pmimg")] {
        assert!(backup_base(base, output).is_err());
    }
    let scratch = dir.0.join("C.pmimg.tmp");
    fs::hard_link(&a, &scratch).unwrap();
    assert!(new_image_temp(&scratch).is_err());
    assert_eq!(fs::read(&scratch).unwrap(), fs::read(&a).unwrap());
    let (_, guards) = backup_base(base, &c).unwrap();
    assert!(fs::remove_file(&a).is_err());
    drop(guards);
    let chain = resolve_chain(&b, None).unwrap();
    assert_eq!(chain.len(), 2);
    for (p, img) in chain {
        let mut f = fs::File::open(p).unwrap();
        let len = f.metadata().unwrap().len();
        assert_eq!(image::verify_file(&mut img_read(&mut f), len).unwrap().trailer, img.trailer);
    }
}
