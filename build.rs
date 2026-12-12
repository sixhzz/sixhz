//! Puts the icon, the file properties and the manifest in the Windows executable.

/// Brazilian Portuguese.
const LANGUAGE: u16 = 0x0416;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/sixhz.ico");
    println!("cargo:rerun-if-changed=assets/sixhz.manifest");
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        winresource::WindowsResource::new()
            .set_icon("assets/sixhz.ico")
            .set_manifest_file("assets/sixhz.manifest")
            .set_language(LANGUAGE)
            .set("ProductName", "sixhz")
            // Windows shows this as the name of the app, in "Abrir com" and in the volume mixer.
            .set("FileDescription", "sixhz")
            .set("Comments", env!("CARGO_PKG_DESCRIPTION"))
            .set("OriginalFilename", "sixhz.exe")
            .set("InternalName", "sixhz")
            .set("LegalCopyright", "sixhz")
            .compile()
            .expect("add the resources to the executable");
    }
}
