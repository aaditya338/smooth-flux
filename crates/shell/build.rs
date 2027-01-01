//! Gives the program its icon, its manifest and what Explorer says about it.
fn main() {
    println!("cargo:rerun-if-changed=res");
    let mut programs = vec![("smooth-flux", "res/smooth.ico", "Smooth Flux")];
    if cfg!(feature = "setup") {
        programs.push(("smooth-flux-setup", "res/smooth.ico", "Smooth Flux Setup"));
    }
    if cfg!(feature = "setup") {
        let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
        println!("cargo:rustc-env=FLUX_BIN_DIR={}", out.ancestors().find(|p| p.ends_with("build")).unwrap().parent().unwrap().display());
    }
    for (binary, icon, description) in programs {
        let mut r = winresource::WindowsResource::new();
        r.set_icon(icon)
            .set_manifest_file("res/smooth.manifest")
            .set("ProductName", "Smooth Flux")
            .set("FileDescription", description)
            .set("CompanyName", "Smooth contributors")
            .set("OriginalFilename", &format!("{binary}.exe"))
            .set("InternalName", binary)
            .set("LegalCopyright", "Smooth contributors, GPL-3.0");
        if let Err(e) = r.compile_for(binary) {
            assert!(!cfg!(feature = "setup"), "Release resources are required: {e}");
            // The program works without it, for those who build without the resource compiler.
            println!("cargo:warning=no icon: {e}");
        }
    }
}
