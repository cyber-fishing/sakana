fn main() {
    #[cfg(target_os = "macos")]
    {
        use std::path::PathBuf;

        println!("cargo:rerun-if-env-changed=SAKANA_SPARKLE_DIR");
        let root = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("manifest dir"))
            .join("../..");
        let sparkle_dir = std::env::var_os("SAKANA_SPARKLE_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| root.join("target/sparkle/2.11.0"))
            .canonicalize()
            .expect("Sparkle directory prepared by sakana-macos build script");
        // 原生依赖的链接搜索会向上传递，但依赖 crate 的 rustc-link-arg 不会
        // 自动成为最终二进制的 LC_RPATH；composition root 必须自己声明。
        println!(
            "cargo:rustc-link-search=framework={}",
            sparkle_dir.display()
        );
        println!("cargo:rustc-link-arg=-Wl,-rpath,{}", sparkle_dir.display());
        println!("cargo:rustc-link-arg=-Wl,-rpath,@executable_path/../Frameworks");
    }
}
