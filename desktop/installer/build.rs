//! Embeds lensbridge.exe + lensbridge_vcam.dll into setupinstaller.exe.
//!
//! Build order (see ../build-windows.ps1):
//!   cargo build --release -p lensbridge -p lensbridge-vcam
//!   cargo build --release -p setupinstaller        # picks the files up from target/release
//! Override the source folder with LB_PAYLOAD_DIR.
use std::{env, fs, path::PathBuf};

const FILES: [&str; 2] = ["lensbridge.exe", "lensbridge_vcam.dll"];

fn main() {
    println!("cargo:rerun-if-env-changed=LB_PAYLOAD_DIR");
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let profile = env::var("PROFILE").unwrap_or_else(|_| "release".into());
    let src = env::var("LB_PAYLOAD_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| manifest.join("../../target").join(&profile));

    let mut complete = true;
    for f in FILES {
        let from = src.join(f);
        println!("cargo:rerun-if-changed={}", from.display());
        let bytes = fs::read(&from).unwrap_or_else(|_| {
            complete = false;
            Vec::new()
        });
        fs::write(out.join(f), bytes).unwrap();
    }
    println!("cargo:rustc-check-cfg=cfg(payload_missing)");
    if !complete {
        println!("cargo:warning=payload not found in {} - setupinstaller.exe will refuse to install. Build lensbridge and lensbridge-vcam first.", src.display());
        println!("cargo:rustc-cfg=payload_missing");
    }

    // Ask for administrator rights (writes to Program Files + HKLM, registers the camera DLL).
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg-bins=/MANIFESTUAC:level='requireAdministrator' uiAccess='false'");
    }
}
