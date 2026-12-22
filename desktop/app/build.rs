//! Windows: embed the app icon (taskbar, Start menu, Explorer) and version information.
fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let manifest = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let icon = manifest.join("../assets/icon.ico");
    println!("cargo:rerun-if-changed={}", icon.display());
    let version = std::env::var("CARGO_PKG_VERSION").unwrap();
    let mut res = winresource::WindowsResource::new();
    res.set_icon(icon.to_str().unwrap())
        .set("ProductName", "LensBridge")
        .set("FileDescription", "LensBridge – kamera iPhone sebagai webcam")
        .set("CompanyName", "LensBridge")
        .set("LegalCopyright", "© LensBridge")
        .set("OriginalFilename", "lensbridge.exe")
        .set("ProductVersion", &version)
        .set("FileVersion", &version);
    if let Err(e) = res.compile() {
        println!("cargo:warning=icon/version resource not embedded: {e}");
    }
}
