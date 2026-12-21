fn main() {
    let config = slint_build::CompilerConfiguration::new().with_style("fluent".into());
    slint_build::compile_with_config("ui/main.slint", config).expect("Slint UI failed to compile");

    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        windows_resources();
    }
}

/// Exe icon and version info (file and product version come from Cargo.toml).
#[cfg(windows)]
fn windows_resources() {
    println!("cargo:rerun-if-changed=app-icon.ico");
    let mut res = winresource::WindowsResource::new();
    res.set_icon("app-icon.ico")
        .set("ProductName", "App Manager")
        .set("FileDescription", "App Manager")
        .set("LegalCopyright", "AGPL-3.0-only");
    res.compile().expect("compiling Windows resources failed");
}
