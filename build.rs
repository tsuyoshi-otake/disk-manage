//! Version-info resource for both exes, from the Cargo.toml version: Explorer's Details tab,
//! `(Get-Item partmove.exe).VersionInfo`, and SmartScreen / AV prompts show these fields.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let bins = [
        ("partmove", "partmove - move a GPT partition on the same disk"),
        ("ssdclone", "ssdclone - clone a GPT disk to another disk"),
    ];
    for (bin, description) in bins {
        let mut res = winresource::WindowsResource::new();
        res.set("ProductName", "disk-manage")
            .set("FileDescription", description)
            .set("InternalName", bin)
            .set("OriginalFilename", &format!("{bin}.exe"))
            .set("LegalCopyright", "Copyright (c) 2026 Tsuyoshi Otake. MIT OR Apache-2.0");
        if let Err(e) = res.compile_for(bin) {
            panic!("version resource for {bin}: {e} (rc.exe from the Windows SDK is needed; set RC_PATH to point at it)");
        }
    }
}
