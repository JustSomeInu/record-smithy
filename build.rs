// Embeds the logo and app name into clip-forge.exe (Explorer, Windows search, taskbar).
fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico")
            .set("ProductName", "Record Smithy")
            .set("FileDescription", "Record Smithy");
        res.compile().expect("failed to embed the Windows icon");
    }
}
