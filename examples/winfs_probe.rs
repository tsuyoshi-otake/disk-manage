//! Host check of src/winfs.rs (the Win32 `fmove::Fs`). Elevated, on scratch folders only:
//!   cargo run --release --example winfs_probe -- move <src> <dst>   # fmove::move_tree, remove_root
//!   cargo run --release --example winfs_probe -- scan <root>        # entries and problems
//!   cargo run --release --example winfs_probe -- hash <path>...     # WinFs::hash
//!   cargo run --release --example winfs_probe -- space <root>

#[path = "../src/winfs.rs"]
mod winfs;

use partmove::fmove::{self, Fs};

fn hex(h: &[u8]) -> String {
    h.iter().map(|b| format!("{b:02x}")).collect()
}

fn main() {
    if let Err(e) = run() {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    match a.first().map(String::as_str) {
        Some("move") if a.len() == 3 => {
            let mut fs = winfs::WinFs::new()?;
            let t = fmove::move_tree(&mut fs, &a[1], &a[2], &[], true, &mut |_| {})?;
            println!("moved {} files, {} bytes", t.files, t.bytes);
        }
        Some("scan") if a.len() == 2 => {
            let (entries, problems) = winfs::scan(&a[1], &[])?;
            for e in &entries {
                println!("{:?} {} {}", e.kind, e.size, e.rel);
            }
            for p in &problems {
                println!("PROBLEM {} : {}", p.path, p.why);
            }
            println!("{} entries, {} problems", entries.len(), problems.len());
        }
        Some("hash") if a.len() >= 2 => {
            let fs = winfs::WinFs::new()?;
            for p in &a[1..] {
                println!("{} {p}", hex(&fs.hash(p)?));
            }
        }
        Some("space") if a.len() == 2 => {
            let (free, cluster) = winfs::space(&a[1])?;
            println!("free {free} cluster {cluster}");
        }
        _ => return Err("usage: move <src> <dst> | scan <root> | hash <path>... | space <root>".into()),
    }
    Ok(())
}
