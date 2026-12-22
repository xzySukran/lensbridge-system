//! Embeds lensbridge.exe + lensbridge_vcam.dll (deflate-compressed) into setupinstaller.exe,
//! plus the icon and version information shown by Windows.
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
        let packed = if bytes.is_empty() { Vec::new() } else { miniz_oxide::deflate::compress_to_vec(&bytes, 9) };
        fs::write(out.join(format!("{f}.z")), packed).unwrap();
    }
    println!("cargo:rustc-check-cfg=cfg(payload_missing)");
    if !complete {
        println!("cargo:warning=payload not found in {} - setupinstaller.exe will refuse to install. Build lensbridge and lensbridge-vcam first.", src.display());
        println!("cargo:rustc-cfg=payload_missing");
    }

    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let icon = manifest.join("../assets/icon.ico");
        println!("cargo:rerun-if-changed={}", icon.display());
        let version = env::var("CARGO_PKG_VERSION").unwrap();
        let mut res = winresource::WindowsResource::new();
        res.set_icon(icon.to_str().unwrap())
            .set("ProductName", "LensBridge")
            .set("FileDescription", "LensBridge Setup")
            .set("CompanyName", "LensBridge")
            .set("LegalCopyright", "© LensBridge")
            .set("OriginalFilename", "LensBridge-Setup.exe")
            .set("InternalName", "setupinstaller")
            .set("ProductVersion", &version)
            .set("FileVersion", &version);
        if let Err(e) = res.compile() {
            println!("cargo:warning=icon/version resource not embedded: {e}");
        }
    }

    // Ask for administrator rights (writes to Program Files + HKLM, registers the camera DLL,
    // adds the firewall rule).
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg-bins=/MANIFESTUAC:level='requireAdministrator' uiAccess='false'");
    }
}
