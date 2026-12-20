//! Embeds a Windows version resource so the shell (Task Manager, file
//! properties, and the Windows media flyout / SMTC overlay) shows "Synthism"
//! instead of "Unknown app" for the unpackaged executable.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let version = env!("CARGO_PKG_VERSION");
    let mut res = winresource::WindowsResource::new();
    res.set("ProductName", "Synthism");
    res.set("FileDescription", "Synthism");
    res.set("CompanyName", "Synthism");
    res.set("InternalName", "Synthism");
    res.set("OriginalFilename", "synthism.exe");
    res.set("FileVersion", version);
    res.set("ProductVersion", version);
    res.set("LegalCopyright", "Synthism");
    if let Err(err) = res.compile() {
        println!("cargo:warning=failed to embed Windows version resource: {err}");
    }
}
