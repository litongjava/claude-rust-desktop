fn main() {
    println!("cargo:rerun-if-changed=src/platform/macos_virtual_display.m");

    #[cfg(target_os = "macos")]
    {
        if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
            cc::Build::new()
                .file("src/platform/macos_virtual_display.m")
                .flag("-fobjc-arc")
                .compile("dc_macos_virtual_display");
            println!("cargo:rustc-link-lib=framework=CoreGraphics");
            println!("cargo:rustc-link-lib=framework=Foundation");
        }
    }
}
