use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    // The e2e feature swaps in tauri.e2e.conf.json, which turns on the WebView2
    // remote debugging port for the CDP driver inside the test VM. TAURI_CONFIG
    // is read by tauri::generate_context! at compile time; a release profile
    // with e2e is a build error so the port can never ship.
    if env::var("CARGO_FEATURE_E2E").is_ok() {
        assert_eq!(
            env::var("PROFILE").as_deref(),
            Ok("debug"),
            "the e2e feature opens a debugging port and must never be built in release"
        );
        let dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
        let base: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(dir.join("tauri.conf.json")).unwrap()).unwrap();
        let extra: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(dir.join("tauri.e2e.conf.json")).unwrap(),
        )
        .unwrap();
        let merged = merge(base, extra);
        println!("cargo:rustc-env=TAURI_CONFIG={}", merged);
        println!("cargo:rerun-if-changed=tauri.e2e.conf.json");
        println!("cargo:warning=e2e build: WebView2 remote debugging on port 9222");
    }
    println!("cargo:rerun-if-changed=tauri.conf.json");

    let attrs = tauri_build::Attributes::new().windows_attributes(
        tauri_build::WindowsAttributes::new().app_manifest(include_str!("app.manifest")),
    );
    tauri_build::try_build(attrs).expect("tauri-build failed");
}

// deep-merge: objects recurse, anything else (arrays, scalars) replaces
fn merge(base: serde_json::Value, extra: serde_json::Value) -> serde_json::Value {
    match (base, extra) {
        (serde_json::Value::Object(mut a), serde_json::Value::Object(b)) => {
            for (k, v) in b {
                let prev = a.remove(&k).unwrap_or(serde_json::Value::Null);
                a.insert(k, merge(prev, v));
            }
            serde_json::Value::Object(a)
        }
        (_, v) => v,
    }
}
