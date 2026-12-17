fn main() {
    println!("cargo:rerun-if-changed=src/platform/macos_virtual_display.m");
    println!("cargo:rerun-if-changed=src/platform/macos_secure.m");

    #[cfg(target_os = "macos")]
    {
        if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
            cc::Build::new()
                .file("src/platform/macos_virtual_display.m")
                .file("src/platform/macos_secure.m")
                .flag("-fobjc-arc")
                .compile("dc_macos_virtual_display");
            println!("cargo:rustc-link-lib=framework=CoreGraphics");
            println!("cargo:rustc-link-lib=framework=Foundation");
            println!("cargo:rustc-link-lib=framework=Security");
        }
    }
}
