fn main() {
    println!("cargo:rerun-if-changed=native/macos_bridge.m");

    #[cfg(target_os = "macos")]
    {
        cc::Build::new()
            .file("native/macos_bridge.m")
            .flag("-fobjc-arc")
            .flag("-Wall")
            .flag("-Wextra")
            .compile("sakana_macos_bridge");

        for fw in [
            "AppKit",
            "Foundation",
            "ImageIO",
            "Carbon",
            "CoreGraphics",
            "ApplicationServices",
        ] {
            println!("cargo:rustc-link-lib=framework={fw}");
        }
    }
}
