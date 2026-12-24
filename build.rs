// The app icon in the .exe resources (Explorer, shortcuts, the taskbar when
// pinned). The tray (platform/windows/tray.rs) also reads ICON resource id 1.
fn main() {
    println!("cargo:rerun-if-changed=assets/icons/crate.ico");
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon_with_id("assets/icons/crate.ico", "1");
        // The Windows 11 taskbar labels the button with the file description
        // (by default the package name, "cratel").
        res.set("FileDescription", "CrateL");
        res.set("ProductName", "CrateL");
        if let Err(e) = res.compile() {
            panic!("embedding the icon resource failed: {e}");
        }
    }
}
