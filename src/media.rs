//! `partmove media` (issue #14): bootable WinPE media the user starts by hand —
//! a FAT32 volume's file tree, a folder to burn or convert themselves, or an
//! .iso built by the ADK's oscdimg. The image is the same local winre.wim PreOS
//! stages (the host's own licensed image, DISM-injected with both tools and an
//! interactive shell); nothing is downloaded, nothing touches the system BCD.
//!
//! This module is the Win32-free half: the media's file list and write order,
//! the destination refusal rules, the bcdedit/oscdimg argument lists (every
//! bcdedit scoped to the media's own scratch store), and the launch files'
//! contents. main.rs measures the real volumes and runs the tools; win.rs
//! holds the thin execution wrappers.

/// The media file tree, relative to the destination root, in write order.
/// The BCD is last on purpose: it is the piece that makes the tree boot, so an
/// interrupted run leaves .tmp files or a complete tree — never a store that
/// points bootmgr at a half-written WIM.
pub const FILES: [&str; 4] = [
    r"EFI\Boot\bootx64.efi",   // <- %SystemRoot%\Boot\EFI\bootmgfw.efi
    r"boot\boot.sdi",          // <- %SystemRoot%\Boot\DVD\EFI\boot.sdi
    r"sources\boot.wim",       // <- the staged winre.wim
    r"EFI\Microsoft\Boot\BCD", // <- the generated store
];

const MIB: u64 = 1 << 20;

/// Free space a destination must have beyond the staged image: the loaders
/// (~5 MiB), the BCD and FAT allocation slack.
pub const MARGIN: u64 = MIB;

/// Media is UEFI x64 only: the tree hardcodes bootx64.efi, and the image it
/// carries is the host's own winre.wim, right only for the host's arch.
pub fn arch_supported(arch: &str) -> bool {
    arch == "x86_64"
}

/// What the `--to <letter>` checks need, measured by the host.
#[derive(Clone, Debug)]
pub struct Volume {
    /// filesystem name the volume reports ("FAT32"); "" when unreadable
    pub fs: String,
    /// an extent of the volume sits on the disk Windows runs from (the ESP is
    /// the FAT32 volume that tempts a --to; writing boot files to it is
    /// refused outright)
    pub on_system_disk: bool,
    /// the volume covers the partition the PreOS queue lives on
    pub holds_queue: bool,
    /// free bytes the volume reports
    pub free: u64,
    /// media destination paths already present (listed in the refusal)
    pub existing: Vec<String>,
    /// bytes those existing media files (and stale .tmp siblings) take: an
    /// --overwrite run deletes each before writing its replacement
    pub reclaim: u64,
    /// --overwrite given
    pub overwrite: bool,
}

/// Free space a destination offers the media: what is free, plus what the
/// replaced media files give back under --overwrite (the apply deletes each
/// one before writing it, so a stick that holds one image can take the next).
fn room(free: u64, reclaim: u64, overwrite: bool) -> u64 {
    if overwrite { free.saturating_add(reclaim) } else { free }
}

/// Err when the volume may not take the media.
pub fn check_volume(v: &Volume, wim: u64) -> Result<(), String> {
    if v.fs != "FAT32" {
        return Err(format!(
            "UEFI boot media needs a FAT32 volume; this one is {}",
            if v.fs.is_empty() { "unreadable" } else { &v.fs }
        ));
    }
    if v.on_system_disk {
        return Err("the volume is on the disk Windows runs from; boot media belongs on a separate disk".into());
    }
    if v.holds_queue {
        return Err("the volume holds the PreOS queue; pick another one".into());
    }
    if !v.existing.is_empty() && !v.overwrite {
        return Err(format!("the volume already has {} (use --overwrite to replace it)", v.existing.join(", ")));
    }
    let need = wim + MARGIN;
    let have = room(v.free, v.reclaim, v.overwrite);
    if have < need {
        return Err(format!(
            "not enough free space: the media needs {} MiB, the volume has {} MiB free",
            need / MIB,
            have / MIB
        ));
    }
    Ok(())
}

/// What the `--dir <folder>` checks need.
#[derive(Clone, Debug)]
pub struct Folder {
    /// entries outside the media file tree exist (the folder is not empty/new)
    pub other: bool,
    /// media files (or .tmp siblings of them) already exist
    pub media_files: bool,
    /// --overwrite given
    pub overwrite: bool,
    /// free bytes of the volume the folder is on
    pub free: u64,
    /// bytes the existing media files take (given back under --overwrite)
    pub reclaim: u64,
}

/// Err when the folder may not take the tree.
pub fn check_folder(f: &Folder, wim: u64) -> Result<(), String> {
    if f.other {
        return Err("the folder is not empty: --dir writes into an empty or new folder".into());
    }
    if f.media_files && !f.overwrite {
        return Err("the folder already holds media files (use --overwrite to rebuild it)".into());
    }
    let need = wim + MARGIN;
    let have = room(f.free, f.reclaim, f.overwrite);
    if have < need {
        return Err(format!(
            "not enough free space: the media needs {} MiB, the volume has {} MiB free",
            need / MIB,
            have / MIB
        ));
    }
    Ok(())
}

/// The `--iso` destination: refused when the file exists without --overwrite
/// or its volume cannot hold the image.
pub fn check_iso(exists: bool, overwrite: bool, free: u64, wim: u64) -> Result<(), String> {
    if exists && !overwrite {
        return Err("the .iso file already exists (use --overwrite to replace it)".into());
    }
    let need = wim + MARGIN;
    if free < need {
        return Err(format!(
            "not enough free space: the image needs {} MiB, the volume has {} MiB free",
            need / MIB,
            free / MIB
        ));
    }
    Ok(())
}

/// Whether a relative path inside the target folder is outside the media file
/// set — anything that is not a media file, an ancestor directory of one, or a
/// media file's `.tmp` sibling a crashed earlier run left. Case-insensitive
/// like the filesystems the folder lives on.
pub fn outside_tree(rel: &str, is_dir: bool) -> bool {
    if is_dir {
        !FILES.iter().any(|f| {
            f.len() > rel.len() && f.as_bytes()[rel.len()] == b'\\' && f[..rel.len()].eq_ignore_ascii_case(rel)
        })
    } else {
        !FILES.iter().any(|f| rel.eq_ignore_ascii_case(f) || format!("{f}.tmp").eq_ignore_ascii_case(rel))
    }
}

/// The osloader's identifier inside the generated store. A fixed GUID keeps
/// the whole command list deterministic — the store is fresh, nothing else
/// lives in it — and lets the tests pin the /store invariant down.
pub const LOADER: &str = "{7d0a1b2c-3e4f-4a5b-9c6d-8e7f0a1b2c3d}";

/// `bcdedit /createstore <store>` — the one invocation that may run without
/// `/store`: it creates the file the rest of the list is scoped to.
pub fn bcd_createstore(store: &str) -> Vec<String> {
    vec!["/createstore".into(), store.into()]
}

/// Every bcdedit invocation that builds the media BCD, in order: the bootmgr
/// of the standard WinPE media layout, the ramdiskoptions device object for
/// \boot\boot.sdi, the WinPE osloader, and the default/displayorder/timeout.
/// Each carries `/store <store>` first, so nothing here can reach the system
/// store — the invariant the tests and the win.rs wrapper both enforce.
/// `store` must be the scratch path the media build uses, never a live BCD.
pub fn bcd_commands(store: &str) -> Vec<Vec<String>> {
    let s = |args: &[&str]| {
        let mut v = Vec::with_capacity(args.len() + 2);
        v.push("/store".to_string());
        v.push(store.to_string());
        v.extend(args.iter().map(|a| a.to_string()));
        v
    };
    let ram = r"ramdisk=[boot]\sources\boot.wim,{ramdiskoptions}".to_string();
    vec![
        s(&["/create", "{bootmgr}", "/d", "Boot Manager"]),
        s(&["/set", "{bootmgr}", "device", "boot"]),
        s(&["/set", "{bootmgr}", "path", r"\EFI\Boot\bootx64.efi"]),
        s(&["/create", "{ramdiskoptions}", "/d", "ramdisk options"]),
        s(&["/set", "{ramdiskoptions}", "ramdisksdidevice", "boot"]),
        s(&["/set", "{ramdiskoptions}", "ramdisksdipath", r"\boot\boot.sdi"]),
        s(&["/create", LOADER, "/d", "disk-manage WinPE", "/application", "osloader"]),
        s(&["/set", LOADER, "device", &ram]),
        s(&["/set", LOADER, "osdevice", &ram]),
        s(&["/set", LOADER, "path", r"\windows\system32\boot\winload.efi"]),
        s(&["/set", LOADER, "systemroot", r"\windows"]),
        s(&["/set", LOADER, "winpe", "yes"]),
        s(&["/set", LOADER, "detecthal", "yes"]),
        s(&["/set", "{bootmgr}", "default", LOADER]),
        s(&["/set", "{bootmgr}", "displayorder", LOADER]),
        s(&["/set", "{bootmgr}", "timeout", "0"]),
    ]
}

/// The oscdimg invocation for a UEFI-only ISO of `root`: one El Torito entry,
/// platform EFI, no emulation, boot sector `efisys` (the host's own file —
/// %SystemRoot%\Boot\DVD\EFI or the ADK, never downloaded). The flags are the
/// set MakeWinPEMedia uses.
pub fn oscdimg_args(root: &str, efisys: &str, iso: &str) -> Vec<String> {
    vec![
        "-m".into(),
        "-o".into(),
        "-u2".into(),
        "-udfver102".into(),
        format!("-bootdata:1#pEF,e,b{efisys}"),
        root.into(),
        iso.into(),
    ]
}

/// The media's interactive launch — a cmd window that shows the banner and
/// stays open. No queue is run from the launch files and nothing reboots
/// itself: the media is a shell the user drives.
pub const WINPESHL_INI: &str = "[LaunchApps]\r\n%SYSTEMROOT%\\System32\\cmd.exe, /k X:\\media-banner.cmd\r\n";

/// The fallback when winpeshl.ini is ignored: wpeinit (drivers, network), the
/// banner, and an explicit interactive cmd — the boot still ends at a shell.
pub const STARTNET_CMD: &str = "@echo off\r\nwpeinit\r\ncall X:\\media-banner.cmd\r\ncmd\r\n";

/// X:\media-banner.cmd — the sign-on every launcher path shows. `version` is
/// baked in at inject time. The banner mirrors itself on COM1 for headless/VM
/// runs (silently skipped when no serial port exists). With `test_hook` (only
/// the VMware test asks for it, see main.rs) it then runs media-test.cmd from
/// any volume so the test can drive the shell without a keyboard — never in
/// real media: a script any user could drop on a data volume would run in the
/// WinPE shell of whoever boots the media.
pub fn banner_cmd(version: &str, test_hook: bool) -> String {
    let title = format!("echo  disk-manage WinPE media  (partmove {version} / ssdclone)");
    let com = format!("    echo disk-manage WinPE media, partmove {version} > COM1");
    let mut lines = vec![
        "@echo off",
        "echo ======================================================",
        &title,
        "echo  partmove and ssdclone are on PATH.",
        "echo  A move queued for PreOS runs with:  partmove preos-run",
        "echo ======================================================",
        "rem The same banner on COM1 for headless runs; skipped without one.",
        "mode com1 baud=115200 >nul 2>&1",
        "if not errorlevel 1 (",
        &com,
        "    echo partmove / ssdclone are on PATH; queued move: partmove preos-run > COM1",
        ")",
    ];
    if test_hook {
        lines.extend([
            "rem Test hook: media-test.cmd on any volume runs here (the VMware test",
            "rem drops it on the media next to the tree to drive the shell).",
            "for %%d in (C D E F G H I J K L M N O P Q R S T U V W X Y Z) do (",
            "    if exist %%d:\\media-test.cmd call %%d:\\media-test.cmd",
            ")",
        ]);
    }
    lines.join("\r\n") + "\r\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_are_the_four_and_bcd_is_last() {
        assert_eq!(FILES.len(), 4);
        assert_eq!(FILES[3], r"EFI\Microsoft\Boot\BCD");
        // every path is relative and stays inside the media root
        for f in FILES {
            assert!(!f.contains(':') && !f.starts_with('\\') && !f.contains(".."), "{f}");
        }
    }

    #[test]
    fn volume_refusals() {
        let good = Volume {
            fs: "FAT32".into(),
            on_system_disk: false,
            holds_queue: false,
            free: 2 << 30,
            existing: vec![],
            reclaim: 0,
            overwrite: false,
        };
        assert!(check_volume(&good, 400 * MIB).is_ok());
        for (mut v, why) in [
            (good.clone(), "ntfs"),
            (good.clone(), "system"),
            (good.clone(), "queue"),
            (good.clone(), "space"),
            (good.clone(), "exists"),
        ] {
            match why {
                "ntfs" => v.fs = "NTFS".into(),
                "system" => v.on_system_disk = true,
                "queue" => v.holds_queue = true,
                "space" => v.free = 100 * MIB,
                "exists" => v.existing = vec![r"sources\boot.wim".into()],
                _ => {}
            }
            assert!(check_volume(&v, 400 * MIB).is_err(), "{why}");
        }
        let mut v = good.clone();
        v.existing = vec![r"sources\boot.wim".into()];
        v.overwrite = true;
        assert!(check_volume(&v, 400 * MIB).is_ok());
        // a stick already full with the previous image: --overwrite gets that
        // image's bytes back, without it the existing files are the refusal
        v.free = 100 * MIB;
        v.reclaim = 450 * MIB;
        assert!(check_volume(&v, 400 * MIB).is_ok());
        v.overwrite = false;
        assert!(check_volume(&v, 400 * MIB).unwrap_err().contains("already"));
    }

    #[test]
    fn folder_refusals() {
        let good = Folder { other: false, media_files: false, overwrite: false, free: 2 << 30, reclaim: 0 };
        assert!(check_folder(&good, 400 * MIB).is_ok());
        assert!(check_folder(&Folder { other: true, ..good.clone() }, 400 * MIB).is_err());
        assert!(check_folder(&Folder { media_files: true, ..good.clone() }, 400 * MIB).is_err());
        // a folder that only holds an earlier media build can be rebuilt on
        assert!(check_folder(&Folder { media_files: true, overwrite: true, ..good.clone() }, 400 * MIB).is_ok());
        assert!(check_folder(&Folder { free: 10 * MIB, ..good }, 400 * MIB).is_err());
    }

    #[test]
    fn iso_refusals() {
        assert!(check_iso(false, false, 2 << 30, 400 * MIB).is_ok());
        assert!(check_iso(true, false, 2 << 30, 400 * MIB).is_err());
        assert!(check_iso(true, true, 2 << 30, 400 * MIB).is_ok());
        assert!(check_iso(false, false, 100 * MIB, 400 * MIB).is_err());
    }

    #[test]
    fn outside_tree_membership() {
        // (relative path, is_dir, is outside the media tree): ancestor dirs of
        // the four files, the files themselves and their .tmp siblings are
        // in-tree; everything else is not
        for (p, is_dir, want) in [
            ("EFI", true, false),
            (r"efi\boot", true, false),
            (r"EFI\Microsoft\Boot", true, false),
            ("boot", true, false),
            ("sources", true, false),
            (r"EFI\Boot\bootx64.efi", false, false),
            (r"SOURCES\BOOT.WIM", false, false),
            (r"sources\boot.wim.tmp", false, false),
            (r"efi\microsoft\boot\bcd.tmp", false, false),
            ("extra.txt", false, true),
            (r"EFI\Boot\other.efi", false, true),
            ("EFIX", true, true),
            (r"boot\boot.sdi\junk", false, true),
            ("Users", true, true),
        ] {
            assert_eq!(outside_tree(p, is_dir), want, "{p}");
        }
    }

    #[test]
    fn bcd_lists_are_scoped() {
        let store = r"C:\work\bcd";
        assert_eq!(bcd_createstore(store), vec!["/createstore".to_string(), store.to_string()]);
        let cmds = bcd_commands(store);
        assert!(cmds.len() >= 10);
        for c in &cmds {
            assert_eq!(c[0], "/store");
            assert_eq!(c[1], store);
            assert!(!c.iter().any(|a| a == "{current}" || a == "{default}"), "{c:?}");
        }
        // the loader, ramdisk and defaults the media needs
        let flat: Vec<String> = cmds.iter().flatten().cloned().collect();
        assert!(flat.iter().any(|a| a == "ramdisksdipath"));
        assert!(flat.iter().any(|a| a == r"\boot\boot.sdi"));
        assert!(flat.iter().any(|a| a.contains("ramdisk=[boot]\\sources\\boot.wim")));
        assert!(flat.iter().any(|a| a == r"\windows\system32\boot\winload.efi"));
        assert!(flat.iter().any(|a| a == "winpe"));
        assert!(flat.iter().any(|a| a == "detecthal"));
        assert!(flat.iter().any(|a| a == "disk-manage WinPE"));
        let has = |want: &[&str]| {
            cmds.iter().any(|c| c[2..].iter().map(String::as_str).collect::<Vec<_>>() == want)
        };
        assert!(has(&["/set", "{bootmgr}", "default", LOADER]));
        assert!(has(&["/set", "{bootmgr}", "displayorder", LOADER]));
        assert!(has(&["/set", "{bootmgr}", "timeout", "0"]));
    }

    #[test]
    fn oscdimg_line() {
        let a = oscdimg_args(r"D:\tree", r"C:\adk\efisys.bin", r"D:\out.iso");
        assert!(a.iter().any(|x| x == "-bootdata:1#pEF,e,bC:\\adk\\efisys.bin"));
        assert_eq!(a[a.len() - 2..], [r"D:\tree".to_string(), r"D:\out.iso".to_string()]);
    }

    #[test]
    fn arch_gate() {
        assert!(arch_supported("x86_64"));
        assert!(!arch_supported("aarch64"));
        assert!(!arch_supported("x86"));
    }

    #[test]
    fn launch_files() {
        assert_eq!(WINPESHL_INI, "[LaunchApps]\r\n%SYSTEMROOT%\\System32\\cmd.exe, /k X:\\media-banner.cmd\r\n");
        assert!(STARTNET_CMD.contains("wpeinit"));
        assert!(STARTNET_CMD.contains("media-banner.cmd"));
        assert!(STARTNET_CMD.ends_with("cmd\r\n"));
        // the banner: version, PATH claim, the queued-move hint, serial, hook
        let b = banner_cmd("1.2.3", false);
        assert!(b.contains("partmove 1.2.3"));
        assert!(b.contains("on PATH"));
        assert!(b.contains("partmove preos-run"));
        assert!(b.contains("COM1"));
        // real media never runs a script found on some volume
        assert!(!b.contains("media-test.cmd"));
        assert!(b.ends_with("\r\n"));
        let t = banner_cmd("1.2.3", true);
        assert!(t.starts_with(&b) && t.contains("call %%d:\\media-test.cmd"));
        // nothing in the media launch set reboots or runs a queue by itself
        for f in [WINPESHL_INI, STARTNET_CMD, &b] {
            assert!(!f.contains("wpeutil"), "{f}");
            assert!(!f.contains("partmove.exe, preos-run"), "{f}");
        }
    }
}
