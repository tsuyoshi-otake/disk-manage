//! The gate in front of `--apply` writes and the run log: confirmation token derivation and
//! matching, the decision with/without `--yes` and a console, `--yes`/`--log` parsing, the
//! storage descriptor parsers, identity rendering, log records and timestamps.

use partmove::confirm::{self, ApplyArgs, DeviceDescriptor, DiskIdentity, ExpectedDevice, PartSummary, Token};
use partmove::guid::Guid;
use partmove::runlog;
use proptest::prelude::*;
use std::path::PathBuf;

fn cfg() -> ProptestConfig {
    ProptestConfig { cases: 400, failure_persistence: None, ..ProptestConfig::default() }
}

fn disk(serial: &str, size: u64) -> DiskIdentity {
    DiskIdentity {
        number: 3,
        vendor: "Msft".into(),
        product: "Virtual Disk".into(),
        revision: "1.0".into(),
        serial: serial.into(),
        size,
        bus: "File Backed Virtual".into(),
        style: "GPT".into(),
        ..Default::default()
    }
}

fn strings(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}

#[test]
fn token_is_the_last_four_serial_alphanumerics() {
    let cases = [
        ("S4EWNX0R123456", "3456"),
        ("  WD-WCC4N7KX1234  ", "1234"),
        ("E823_8FA6_BF53_0001_001B_448B_4A1D_2b0d.", "2B0D"),
        ("ab12", "AB12"),
        ("1 2 3 4", "1234"),
    ];
    for (serial, want) in cases {
        assert_eq!(Token::for_disk(&disk(serial, 1 << 40)), Token::Serial(want.into()), "{serial:?}");
    }
}

#[test]
fn token_falls_back_to_the_label_size_without_a_serial() {
    for serial in ["", "   ", "A-B.C", "..._"] {
        assert_eq!(Token::for_disk(&disk(serial, 4 << 30)), Token::Size(4, "GB"), "{serial:?}");
    }
    assert_eq!(Token::for_disk(&disk("", 5 << 30)), Token::Size(5, "GB"));
    assert_eq!(Token::for_disk(&disk("", 1_000_204_886_016)), Token::Size(1000, "GB")); // "1TB" SSD
    assert_eq!(Token::for_disk(&disk("", 512_110_190_592)), Token::Size(512, "GB"));
    assert_eq!(Token::for_disk(&disk("", 512 << 20)), Token::Size(536, "MB"));
}

#[test]
fn serial_token_matching() {
    let t = Token::Serial("2B0D".into());
    for ok in ["2B0D", "2b0d", " 2b0d \r\n", "2B-0D", "_2B0D."] {
        assert!(t.matches(ok), "{ok:?}");
    }
    for bad in ["", "\r\n", "2B0", "2B0DD", "B0D2", "0D2B", "y", "yes", "3"] {
        assert!(!t.matches(bad), "{bad:?}");
    }
}

#[test]
fn size_token_matching() {
    let t = Token::Size(4, "GB");
    for ok in ["4", " 4\r\n", "4GB", "4 gb", "4 GB\n"] {
        assert!(t.matches(ok), "{ok:?}");
    }
    for bad in ["", "\r\n", "4.29", "4.0", "5", "40", "4 MB", "4GiB", "GB", "-4", "+4", "y", "3"] {
        assert!(!t.matches(bad), "{bad:?}");
    }
    assert!(Token::Size(536, "MB").matches("536 MB"));
    assert!(!Token::Size(536, "MB").matches("536 GB"));
}

#[test]
fn prompt_does_not_give_the_answer_away() {
    let d = DiskIdentity { number: 7, ..disk("XYZ98765", 1 << 40) };
    assert!(!Token::for_disk(&d).prompt(7).contains("8765"));
    let d = DiskIdentity { number: 7, ..disk("", 4 << 30) };
    let p = Token::for_disk(&d).prompt(7);
    assert!(p.contains("GB") && !p.contains('4'), "{p}");
}

#[test]
fn yes_skips_the_prompt_even_without_a_console() {
    let d = disk("", 4 << 30);
    assert_eq!(confirm::confirm(&d, true, false, |_| panic!("prompted")), Ok("--yes"));
    assert_eq!(confirm::confirm(&d, true, true, |_| panic!("prompted")), Ok("--yes"));
}

#[test]
fn no_console_and_no_yes_refuses_without_asking() {
    let e = confirm::confirm(&disk("SN0001", 1 << 40), false, false, |_| panic!("prompted")).unwrap_err();
    assert!(e.contains("--yes") && e.contains("nothing was written"), "{e}");
}

#[test]
fn the_typed_answer_decides() {
    let d = disk("SN-77AB", 1 << 40);
    let r = confirm::confirm(&d, false, true, |p| {
        assert!(p.contains("disk 3") && p.contains("serial"), "{p}");
        Ok("77ab\r\n".into())
    });
    assert_eq!(r, Ok("typed at the prompt"));
    for bad in ["", "3", "y", "yes", "77AC", "SN-77AB"] {
        let e = confirm::confirm(&d, false, true, |_| Ok(format!("{bad}\r\n"))).unwrap_err();
        assert!(e.contains("nothing was written"), "{e}");
    }
    let e = confirm::confirm(&d, false, true, |_| Err(std::io::Error::other("closed"))).unwrap_err();
    assert!(e.contains("nothing was written"), "{e}");
    let vhdx = disk("", 4 << 30);
    assert_eq!(confirm::confirm(&vhdx, false, true, |_| Ok("4\r\n".into())), Ok("typed at the prompt"));
    assert!(confirm::confirm(&vhdx, false, true, |_| Ok("3\r\n".into())).is_err()); // the disk number is not the answer
}

#[test]
fn a_setting_change_needs_yes_or_typed_yes() {
    assert_eq!(confirm::confirm_setting(true, false, |_| panic!("prompted")), Ok("--yes"));
    let e = confirm::confirm_setting(false, false, |_| panic!("prompted")).unwrap_err();
    assert!(e.contains("--yes") && e.contains("nothing was changed"), "{e}");
    for ok in ["yes\r\n", " YES ", "Yes"] {
        assert_eq!(confirm::confirm_setting(false, true, |_| Ok(ok.into())), Ok("typed at the prompt"), "{ok:?}");
    }
    for bad in ["", "y", "no", "yess"] {
        let e = confirm::confirm_setting(false, true, |_| Ok(format!("{bad}\r\n"))).unwrap_err();
        assert!(e.contains("nothing was changed"), "{e}");
    }
    assert!(confirm::confirm_setting(false, true, |_| Err(std::io::Error::other("closed"))).is_err());
}

#[test]
fn split_takes_out_yes_and_log() {
    let args = strings(&["move", "2", "3", "--yes", "--by", "600M", "--log", r"X:\t\pm.log", "--apply"]);
    let (a, rest) = ApplyArgs::split(args).unwrap();
    assert_eq!(a, ApplyArgs { yes: true, log: Some(PathBuf::from(r"X:\t\pm.log")), json: false });
    assert_eq!(rest, strings(&["move", "2", "3", "--by", "600M", "--apply"]));

    // --json is taken out the same way
    let (a, rest) = ApplyArgs::split(strings(&["disks", "--json", "--yes"])).unwrap();
    assert_eq!(a, ApplyArgs { yes: true, log: None, json: true });
    assert_eq!(rest, strings(&["disks"]));

    let (a, rest) = ApplyArgs::split(strings(&["clone", "0", "1", "--apply"])).unwrap();
    assert_eq!(a, ApplyArgs::default());
    assert_eq!(rest, strings(&["clone", "0", "1", "--apply"]));

    for bad in [&["--log"][..], &["clone", "0", "1", "--log", "--apply"], &["--log", ""]] {
        assert!(ApplyArgs::split(strings(bad)).is_err(), "{bad:?}");
    }
}

/// A STORAGE_DEVICE_DESCRIPTOR as the IOCTL returns it: 40-byte header, then the strings.
fn device_descriptor(vendor: Option<&str>, product: &str, rev: &str, serial: Option<&str>, bus: u32, removable: bool) -> Vec<u8> {
    let mut b = vec![0u8; 40];
    b[0..4].copy_from_slice(&40u32.to_le_bytes());
    b[10] = removable as u8;
    b[28..32].copy_from_slice(&bus.to_le_bytes());
    for (at, s) in [(12, vendor), (16, Some(product)), (20, Some(rev)), (24, serial)] {
        if let Some(s) = s {
            let off = b.len() as u32;
            b.extend_from_slice(s.as_bytes());
            b.push(0);
            b[at..at + 4].copy_from_slice(&off.to_le_bytes());
        }
    }
    let size = b.len() as u32;
    b[4..8].copy_from_slice(&size.to_le_bytes());
    b
}

#[test]
fn device_descriptor_parsing() {
    let vhdx = DeviceDescriptor::parse(&device_descriptor(Some("Msft    "), "Virtual Disk    ", "1.0 ", None, 15, false)).unwrap();
    assert_eq!(
        vhdx,
        DeviceDescriptor { vendor: "Msft".into(), product: "Virtual Disk".into(), revision: "1.0".into(), serial: "".into(), bus_type: 15, removable: false }
    );
    let nvme = DeviceDescriptor::parse(&device_descriptor(None, "Samsung SSD 970 EVO Plus 1TB", "2B2QEXM7", Some("0025_3851_91B0_4E1D."), 17, false)).unwrap();
    assert_eq!((nvme.vendor.as_str(), nvme.serial.as_str(), nvme.bus_type), ("", "0025_3851_91B0_4E1D.", 17));
    let usb = DeviceDescriptor::parse(&device_descriptor(Some("JMicron"), "Generic", "0508", Some("  0123456789ABCDEF  "), 7, true)).unwrap();
    assert_eq!((usb.serial.as_str(), usb.removable), ("0123456789ABCDEF", true));

    // a string past the descriptor's Size, or an offset past the buffer, is not reported
    let mut b = device_descriptor(Some("V"), "P", "R", None, 11, false);
    let size = b.len() as u32;
    b.extend_from_slice(b"SERIAL\0");
    b[24..28].copy_from_slice(&size.to_le_bytes());
    assert_eq!(DeviceDescriptor::parse(&b).unwrap().serial, "");
    b[24..28].copy_from_slice(&10_000u32.to_le_bytes());
    assert_eq!(DeviceDescriptor::parse(&b).unwrap().serial, "");
    // too short to hold BusType
    assert_eq!(DeviceDescriptor::parse(&b[..31]), None);
    assert_eq!(DeviceDescriptor::parse(&[]), None);
}

#[test]
fn adapter_descriptor_and_bus_labels() {
    let mut a = vec![0u8; 32];
    a[4..8].copy_from_slice(&32u32.to_le_bytes());
    a[24] = 8;
    assert_eq!(confirm::adapter_bus_type(&a), Some(8));
    assert_eq!(confirm::adapter_bus_type(&a[..20]), None);

    assert_eq!(confirm::bus_label(17, Some(17)), "NVMe");
    assert_eq!(confirm::bus_label(17, Some(8)), "NVMe (adapter: RAID)");
    assert_eq!(confirm::bus_label(11, Some(7)), "SATA (adapter: USB)");
    assert_eq!(confirm::bus_label(0, Some(7)), "USB");
    assert_eq!(confirm::bus_label(11, Some(0)), "SATA");
    assert_eq!(confirm::bus_label(15, None), "File Backed Virtual");
    assert_eq!(confirm::bus_label(0, None), "unknown");
    assert_eq!(confirm::bus_label(99, None), "unknown");
}

#[test]
fn identity_rendering() {
    let mut d = disk("", 4 << 30);
    d.parts = vec![
        PartSummary { number: 1, start: 1 << 20, length: 1500 << 20, kind: "data".into(), id: None, mount: r"R:\".into() },
        PartSummary { number: 2, start: 1501 << 20, length: 300 << 20, kind: "recov".into(), id: None, mount: "(no letter)".into() },
    ];
    let r = d.render("target");
    for want in [
        "target disk 3: Msft Virtual Disk (rev 1.0)\n",
        "serial  : (none)\n",
        "size    : 4 GB  (4,294,967,296 bytes = 4.00 GiB)\n",
        "bus     : File Backed Virtual\n",
        "contents: GPT, 2 partitions\n",
        r"#1   data        1.46 GiB @     1.0 MiB  R:\",
        "#2   recov      300.0 MiB @    1.47 GiB  (no letter)\n",
    ] {
        assert!(r.contains(want), "missing {want:?} in\n{r}");
    }
    assert!(!r.contains("running Windows"));
    d.system = true;
    d.removable = true;
    let r = d.render("target");
    assert!(r.contains("holds the running Windows") && r.contains("removable media"), "{r}");
    assert_eq!(
        disk("S4EW123456", 1_000_204_886_016).summary("source"),
        "source disk 3: Msft Virtual Disk, serial S4EW123456, 1000 GB, File Backed Virtual"
    );

    let model = |v: &str, p: &str| DiskIdentity { vendor: v.into(), product: p.into(), ..Default::default() }.model();
    assert_eq!(model("Samsung", "Samsung SSD 860 EVO 1TB"), "Samsung SSD 860 EVO 1TB");
    assert_eq!(model("", "WDC WDS100T2B0A"), "WDC WDS100T2B0A");
    assert_eq!(model("JMicron", "Generic"), "JMicron Generic");
    assert_eq!(model(" ", ""), "(unknown model)");
}

#[test]
fn expected_device_rejects_a_same_size_replacement_or_layout_change() {
    let mut planned = disk("SN-ONE", 4 << 30);
    planned.disk_guid = Some(Guid([1; 16]));
    planned.parts = vec![PartSummary {
        number: 1,
        start: 1 << 20,
        length: 3 << 30,
        kind: "data".into(),
        id: Some(Guid([2; 16])),
        mount: "R:\\".into(),
    }];
    let expected = ExpectedDevice::from_identity(&planned);
    assert!(expected.matches(&planned).is_ok());

    let same_size_other_disk = DiskIdentity { serial: "SN-TWO".into(), ..planned.clone() };
    assert!(expected.matches(&same_size_other_disk).unwrap_err().contains("serial changed"));

    let rewritten_table = DiskIdentity {
        parts: vec![PartSummary { id: Some(Guid([3; 16])), ..planned.parts[0].clone() }],
        ..planned.clone()
    };
    assert!(expected.matches(&rewritten_table).unwrap_err().contains("partition table changed"));

    // A malformed non-ASCII hex field is rejected rather than slicing in the
    // middle of a UTF-8 character.
    assert!(ExpectedDevice::parse("v2:1:é:-:-").is_err());
}

proptest! {
    #![proptest_config(cfg())]

    // whatever the serial, its last 4 letters/digits are accepted and any other 4 are not
    #[test]
    fn serial_token_accepts_exactly_its_last_four(serial in "[ -~]{0,24}", other in "[A-Z0-9]{4}") {
        let alnum: String = serial.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_uppercase();
        match Token::for_disk(&disk(&serial, 2 << 40)) {
            Token::Serial(t) => {
                prop_assert!(alnum.len() >= 4);
                prop_assert_eq!(&t, &alnum[alnum.len() - 4..]);
                let token = Token::Serial(t.clone());
                prop_assert!(token.matches(&t.to_ascii_lowercase()));
                prop_assert_eq!(token.matches(&other), other == t);
            }
            Token::Size(n, unit) => {
                prop_assert!(alnum.len() < 4);
                prop_assert_eq!((n, unit), (2199, "GB")); // 2 TiB
            }
        }
    }

    // the size answer is the number on the identity's size line, and nothing else
    #[test]
    fn size_token_is_the_size_line_number(size in 1u64..(1 << 50), typed in 0u64..2_000_000) {
        let d = disk("", size);
        let t = Token::for_disk(&d);
        let Token::Size(n, unit) = t.clone() else { panic!("no serial, still a serial token") };
        let size_line = format!("size    : {n} {unit}  (");
        prop_assert!(d.render("target").contains(&size_line));
        let with_unit = format!("{n} {unit}");
        prop_assert!(t.matches(&n.to_string()));
        prop_assert!(t.matches(&with_unit));
        prop_assert_eq!(t.matches(&typed.to_string()), typed == n);
    }

    // --yes / --log / --json are taken out wherever they are; everything else stays, in order
    #[test]
    fn split_keeps_the_rest_in_order(
        rest in prop::collection::vec(prop::sample::select(vec!["clone", "move", "0", "2", "--apply", "--by", "600M", "--journal", r"X:\j", "--no-vss"]), 0..8),
        yes_at in prop::option::of(any::<prop::sample::Index>()),
        log_at in prop::option::of(any::<prop::sample::Index>()),
        json_at in prop::option::of(any::<prop::sample::Index>()),
    ) {
        let mut args: Vec<String> = rest.iter().map(|s| s.to_string()).collect();
        if let Some(i) = yes_at {
            args.insert(i.index(args.len() + 1), "--yes".into());
        }
        if let Some(i) = json_at {
            args.insert(i.index(args.len() + 1), "--json".into());
        }
        if let Some(i) = log_at {
            let i = i.index(args.len() + 1);
            args.splice(i..i, ["--log".to_string(), r"X:\logs\a b.log".to_string()]);
        }
        let (a, left) = ApplyArgs::split(args).unwrap();
        prop_assert_eq!(a.yes, yes_at.is_some());
        prop_assert_eq!(a.json, json_at.is_some());
        prop_assert_eq!(a.log, log_at.map(|_| PathBuf::from(r"X:\logs\a b.log")));
        prop_assert_eq!(left, rest.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    }
}

#[test]
fn utc_timestamps() {
    assert_eq!(runlog::utc(0), "1970-01-01T00:00:00Z");
    assert_eq!(runlog::utc(86_399), "1970-01-01T23:59:59Z");
    assert_eq!(runlog::utc(951_782_400), "2000-02-29T00:00:00Z");
    assert_eq!(runlog::utc(1_700_000_000), "2023-11-14T22:13:20Z");
    assert_eq!(runlog::utc(4_102_444_800), "2100-01-01T00:00:00Z");
}

// day after day for 200 years: the calendar advances by exactly one day each time, and Feb 29
// shows up in leap years only
#[test]
fn utc_calendar_is_continuous() {
    let field = |s: &str, r: std::ops::Range<usize>| s[r].parse::<u32>().unwrap();
    let mut prev = (1969, 12, 31);
    let mut leap_days = 0;
    for day in 0..73_049u64 {
        let s = runlog::utc(day * 86_400 + 43_200);
        assert!(s.ends_with("T12:00:00Z"), "{s}");
        let cur = (field(&s, 0..4), field(&s, 5..7), field(&s, 8..10));
        let next_day = (prev.0, prev.1, prev.2 + 1);
        let next_month = (prev.0, prev.1 + 1, 1);
        let next_year = (prev.0 + 1, 1, 1);
        assert!(cur == next_day || cur == next_month || cur == next_year, "{prev:?} -> {s}");
        assert!((1..=12).contains(&cur.1) && (1..=31).contains(&cur.2), "{s}");
        if (cur.1, cur.2) == (2, 29) {
            let y = cur.0;
            assert!(y % 4 == 0 && (y % 100 != 0 || y % 400 == 0), "{s}");
            leap_days += 1;
        }
        if cur.2 == 1 {
            let last = prev.2;
            let want = match prev.1 {
                2 if prev.0 % 4 == 0 && (prev.0 % 100 != 0 || prev.0 % 400 == 0) => 29,
                2 => 28,
                4 | 6 | 9 | 11 => 30,
                _ => 31,
            };
            assert!(prev == (1969, 12, 31) || last == want, "{prev:?} -> {s}");
        }
        prev = cur;
    }
    assert_eq!(prev, (2169, 12, 31));
    assert_eq!(leap_days, 49); // 1972..=2168 step 4 is 50, minus 2100
}

#[test]
fn command_line_quoting() {
    let argv = strings(&[r"C:\x\partmove.exe", "move", "--journal", r"X:\a b\j", "", r#"say"hi"#]);
    assert_eq!(runlog::command_line(&argv), r#"C:\x\partmove.exe move --journal "X:\a b\j" "" "say\"hi""#);
}

#[test]
fn log_records() {
    assert!(runlog::default_path("ssdclone").ends_with(r"disk-manage\logs\ssdclone.log"));

    let (src, dst) = (disk("S4EW123456", 1 << 40), disk("", 4 << 30));
    let rec = runlog::start_record("ssdclone", "9.8.7", &strings(&["ssdclone.exe", "clone", "0", "3", "--apply"]), &[("source", &src), ("target", &dst)], &strings(&["plan: one"]));
    let first = rec.lines().next().unwrap();
    assert!(first.starts_with("==== ") && first.contains(" ssdclone 9.8.7, pid "), "{first}");
    let order = ["command: ssdclone.exe clone 0 3 --apply\n", "source disk 3:", "serial  : S4EW123456", "target disk 3:", "serial  : (none)", "plan: one\n"];
    let pos: Vec<usize> = order.iter().map(|w| rec.find(w).unwrap_or_else(|| panic!("missing {w:?} in\n{rec}"))).collect();
    assert!(pos.windows(2).all(|w| w[0] < w[1]), "{rec}");

    // begin / note / finish append to one file; once finished, nothing more is written
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("runlog-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join("sub").join("t.log");
    for (i, r) in [Ok(()), Err("boom".to_string())].iter().enumerate() {
        runlog::begin(&path, &format!("==== run {i}\n")).unwrap();
        runlog::note(&strings(&["confirmed: --yes", "plan: x"]));
        runlog::finish(r);
        runlog::finish(&Ok(()));
        runlog::note(&strings(&["late"]));
    }
    let text = std::fs::read_to_string(&path).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 10, "{text}");
    assert_eq!(&lines[..3], &["==== run 0", "confirmed: --yes", "plan: x"]);
    assert!(lines[3].ends_with("Z result: ok (0 s)"), "{text}");
    assert_eq!(lines[4], "");
    assert_eq!(lines[5], "==== run 1");
    assert!(lines[8].ends_with("Z result: error after 0 s: boom"), "{text}");
    assert!(!text.contains("late"));

    // a log that cannot be written stops the run
    let e = runlog::begin(&path.join("under-a-file.log"), "x").unwrap_err();
    assert!(e.contains("--log") && e.contains("nothing was written"), "{e}");
    let _ = std::fs::remove_dir_all(&dir);
}
