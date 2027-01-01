fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=res/app.rc");
    println!("cargo:rerun-if-changed=res/app.manifest");
    println!("cargo:rerun-if-changed=res/app.ico");
    // The exe says which version it is, in its Properties and to the uninstaller, from Cargo.toml.
    let version = |part: &str| format!("VERSION_{part}={}", std::env::var(format!("CARGO_PKG_VERSION_{part}")).unwrap_or_default());
    embed_resource::compile("res/app.rc", [version("MAJOR"), version("MINOR"), version("PATCH")]).manifest_required().unwrap();

    // Libraries that are only needed now and then are loaded when first called rather than at
    // startup, so sitting in the tray doesn't pay for them: UI Automation (only once a screen
    // reader or the like asks about a window) and signature checking (only when installing an
    // update).
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        for library in ["uiautomationcore.dll", "wintrust.dll", "crypt32.dll"] {
            println!("cargo:rustc-link-arg-bins=/DELAYLOAD:{library}");
        }
        println!("cargo:rustc-link-arg-bins=delayimp.lib");
        // Take every DLL the program names from Windows' own folder. See `src/windows_files.rs`.
        println!("cargo:rustc-link-arg=/DEPENDENTLOADFLAG:0x800");
    }
}
