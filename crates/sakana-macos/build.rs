fn main() {
    println!("cargo:rerun-if-changed=native/macos_bridge.m");

    #[cfg(target_os = "macos")]
    {
        use std::path::PathBuf;
        use std::process::Command;

        println!("cargo:rerun-if-env-changed=SAKANA_SPARKLE_DIR");
        println!("cargo:rerun-if-changed=../../scripts/fetch-sparkle.sh");
        let root = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("manifest dir"))
            .join("../..");
        let sparkle_dir = std::env::var_os("SAKANA_SPARKLE_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| root.join("target/sparkle/2.11.0"));
        if !sparkle_dir
            .join("Sparkle.framework/Headers/Sparkle.h")
            .is_file()
            || !sparkle_dir.join("Sparkle.framework/Sparkle").is_file()
        {
            let status = Command::new("bash")
                .arg(root.join("scripts/fetch-sparkle.sh"))
                .arg(&sparkle_dir)
                .status()
                .expect("run pinned Sparkle fetcher");
            assert!(status.success(), "failed to fetch pinned Sparkle 2.11.0");
        }
        let sparkle_dir = sparkle_dir
            .canonicalize()
            .expect("canonical Sparkle framework directory");
        let framework_search = format!("-F{}", sparkle_dir.display());

        cc::Build::new()
            .file("native/macos_bridge.m")
            .flag("-fobjc-arc")
            .flag("-Wall")
            .flag("-Wextra")
            .flag(&framework_search)
            .compile("sakana_macos_bridge");

        println!(
            "cargo:rustc-link-search=framework={}",
            sparkle_dir.display()
        );
        println!("cargo:rustc-link-lib=framework=Sparkle");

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
