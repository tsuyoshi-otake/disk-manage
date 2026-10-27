//! Property tests of the media planner (src/media.rs) — the destination
//! refusal rules, the store-scoped bcdedit list, the oscdimg line, the media
//! file set, and the injected launch files.
//!
//! Invariants checked here:
//! - random target volumes/folders pass their check iff every refusal
//!   condition is clear — a plan never lands on a refused destination;
//! - every bcdedit invocation the media builds is scoped to the media's own
//!   scratch store (`/store <store>`); none can reach the system store or name
//!   {current}/{default};
//! - the media file set is exactly the four destination paths, relative and
//!   BCD-last, so a plan can never write outside them;
//! - the PreOS launch files the staging refactor lifted into constants are
//!   byte-for-byte what the original code wrote.

use partmove::{media, preos};
use proptest::prelude::*;

fn arb_volume() -> impl Strategy<Value = media::Volume> {
    (
        prop::sample::select(vec!["FAT32", "NTFS", "exFAT", "ReFS", "", "fat32"]),
        any::<bool>(),
        any::<bool>(),
        any::<u64>(),
        prop::collection::vec(prop::sample::select(media::FILES.to_vec()).prop_map(String::from), 0..=4),
        0u64..4 << 30,
        any::<bool>(),
    )
        .prop_map(|(fs, system, queue, free, existing, reclaim, overwrite)| media::Volume {
            fs: fs.to_string(),
            on_system_disk: system,
            holds_queue: queue,
            free,
            existing,
            reclaim,
            overwrite,
        })
}

/// Relative paths for outside_tree: in-tree candidates (with random case) and
/// arbitrary junk, so hits and misses both occur.
fn arb_rel() -> impl Strategy<Value = (String, bool)> {
    let in_tree = prop::sample::select(vec![
        ("EFI", true),
        (r"EFI\Boot", true),
        (r"EFI\Microsoft", true),
        (r"EFI\Microsoft\Boot", true),
        ("boot", true),
        ("sources", true),
        (r"EFI\Boot\bootx64.efi", false),
        (r"boot\boot.sdi", false),
        (r"sources\boot.wim", false),
        (r"EFI\Microsoft\Boot\BCD", false),
        (r"EFI\Boot\bootx64.efi.tmp", false),
        (r"boot\boot.sdi.tmp", false),
        (r"sources\boot.wim.tmp", false),
        (r"EFI\Microsoft\Boot\BCD.tmp", false),
    ]);
    let seg = prop::sample::select(vec!["EFI", "boot", "sources", "x", "EFI2", "Boot", "bootx64.efi", "BCD", "tmp", "other.sdi"]);
    let rand_path = (prop::collection::vec(seg, 1..=3), any::<bool>());
    prop_oneof![
        in_tree.prop_map(|(p, d)| (p.to_string(), d)),
        rand_path.prop_map(|(segs, d)| (segs.join("\\"), d)),
    ]
}

proptest! {
    /// A random --to volume: the check passes iff every refusal condition is
    /// clear — FAT32, off the system disk, off the queue's partition, room for
    /// the image + margin (counting what --overwrite deletes first), and no
    /// existing media file without --overwrite.
    #[test]
    fn volume_check_iff_rules(v in arb_volume(), wim in 0u64..4 << 30) {
        let room = if v.overwrite { v.free.saturating_add(v.reclaim) } else { v.free };
        let ok = v.fs == "FAT32"
            && !v.on_system_disk
            && !v.holds_queue
            && room >= wim + media::MARGIN
            && (v.existing.is_empty() || v.overwrite);
        prop_assert_eq!(media::check_volume(&v, wim).is_ok(), ok, "{:?} wim={}", v, wim);
    }

    /// A random --dir folder: empty/new, or only-media-files with --overwrite,
    /// and room for the image.
    #[test]
    fn folder_check_iff_rules(
        other in any::<bool>(),
        media_files in any::<bool>(),
        overwrite in any::<bool>(),
        free in any::<u64>(),
        reclaim in 0u64..4 << 30,
        wim in 0u64..4 << 30,
    ) {
        let f = media::Folder { other, media_files, overwrite, free, reclaim };
        let room = if overwrite { free.saturating_add(reclaim) } else { free };
        let ok = !other && (!media_files || overwrite) && room >= wim + media::MARGIN;
        prop_assert_eq!(media::check_folder(&f, wim).is_ok(), ok);
    }

    /// A random --iso destination: no existing file without --overwrite, room
    /// for the image.
    #[test]
    fn iso_check_iff_rules(exists in any::<bool>(), overwrite in any::<bool>(), free in any::<u64>(), wim in 0u64..4 << 30) {
        let ok = (!exists || overwrite) && free >= wim + media::MARGIN;
        prop_assert_eq!(media::check_iso(exists, overwrite, free, wim).is_ok(), ok);
    }

    /// Random scratch store paths: every bcdedit invocation carries
    /// /store <that path> first, and none names {current} or {default}.
    #[test]
    fn bcd_every_invocation_scoped(seed in any::<u64>()) {
        let store = format!(r"D:\scratch\bcd-{seed:x}");
        let cmds = media::bcd_commands(&store);
        prop_assert!(cmds.len() >= 10);
        for c in &cmds {
            prop_assert_eq!(c[0].as_str(), "/store", "{:?}", c);
            prop_assert_eq!(&c[1], &store, "{:?}", c);
            prop_assert!(!c.iter().any(|a| a == "{current}" || a == "{default}"), "{:?}", c);
        }
        // /createstore is the one exception: it creates the file the rest use
        prop_assert_eq!(media::bcd_createstore(&store), vec!["/createstore".to_string(), store]);
    }

    /// outside_tree is true iff the path is outside the media file set —
    /// files must be a FILES entry or its .tmp sibling, dirs a path prefix
    /// of one (case-insensitive like the target filesystems).
    #[test]
    fn outside_tree_iff_media_path((rel, is_dir) in arb_rel()) {
        let lower = rel.to_ascii_lowercase();
        let expect = if is_dir {
            !media::FILES.iter().any(|f| {
                let f = f.to_ascii_lowercase();
                f.len() > lower.len() && f.starts_with(&lower) && f.as_bytes()[lower.len()] == b'\\'
            })
        } else {
            !media::FILES.iter().any(|f| {
                let f = f.to_ascii_lowercase();
                lower == f || lower == format!("{f}.tmp")
            })
        };
        prop_assert_eq!(media::outside_tree(&rel, is_dir), expect, "{} dir={}", rel, is_dir);
    }

    /// The four destinations joined under any root stay under it — a plan
    /// cannot write outside the media root.
    #[test]
    fn dest_paths_stay_under_root(root in r"[A-Za-z]:\\([a-z]{1,6}\\?){0,3}") {
        for f in media::FILES {
            prop_assert!(std::path::Path::new(&root).join(f).starts_with(&root), "{f}");
        }
        prop_assert_eq!(media::FILES.len(), 4);
        prop_assert_eq!(media::FILES[3], r"EFI\Microsoft\Boot\BCD");
    }

    /// Only x64 builds make media — the tree hardcodes bootx64.efi and the
    /// staged image is the host's own.
    #[test]
    fn arch_only_x64(arch in r"[a-z0-9_]{3,8}") {
        prop_assert_eq!(media::arch_supported(&arch), arch == "x86_64");
    }

    /// Whatever the version string, the banner prints it and the launch set
    /// never runs a queue or reboots by itself — preos-run is only named in
    /// banner text, winpeshl.ini and startnet.cmd cannot contain it.
    #[test]
    fn launch_files_never_autorun(version in r"[0-9]+\.[0-9]+\.[0-9]+", hook in any::<bool>()) {
        let b = media::banner_cmd(&version, hook);
        prop_assert!(b.contains(&version));
        // the test hook (a script from any volume) only when asked for
        prop_assert_eq!(b.contains("media-test.cmd"), hook);
        prop_assert!(!media::WINPESHL_INI.contains("preos"));
        prop_assert!(!media::STARTNET_CMD.contains("preos"));
        for f in [media::WINPESHL_INI, media::STARTNET_CMD, b.as_str()] {
            prop_assert!(!f.contains("wpeutil"), "{}", f);
        }
    }
}

/// The refactor must not have changed the PreOS injection set: the constants
/// the staging now writes are byte-for-byte the strings the original code had.
#[test]
fn preos_injection_set_unchanged() {
    assert_eq!(preos::WINPESHL_INI, "[LaunchApps]\r\nX:\\partmove.exe, preos-run\r\n");
    assert_eq!(preos::STARTNET_CMD, "@echo off\r\nX:\\partmove.exe preos-run\r\nwpeutil reboot\r\n");
}
