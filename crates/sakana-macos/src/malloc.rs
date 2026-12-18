//! macOS `MallocLargeCache=0` 堆页回收守卫（借鉴 Pica #501）。
//!
//! macOS `libmalloc` 默认保留大块空闲缓存不归还 OS，会导致常驻启动器在加载大图标/图片后
//! RSS 居高不下。打包为 `.app` 时应在 `Info.plist` 写入 `LSEnvironment.MallocLargeCache = "0"`；
//! 裸二进制开发运行时在 `main()` 最开头单次自重入补齐该环境变量。

#![forbid(unsafe_code)]

#[cfg(target_os = "macos")]
const MALLOC_LARGE_CACHE_ENV: &str = "MallocLargeCache";
#[cfg(target_os = "macos")]
const MALLOC_REEXEC_GUARD_ENV: &str = "SAKANA_MALLOC_REEXEC";

pub fn should_reexec(is_helper_or_help: bool, has_env: bool, already_attempted: bool) -> bool {
    !is_helper_or_help && !has_env && !already_attempted
}

pub fn ensure_malloc_large_cache_disabled(is_helper_or_help: bool) {
    #[cfg(target_os = "macos")]
    {
        use std::ffi::OsStr;
        use std::os::unix::process::CommandExt as _;

        let has_env = std::env::var_os(MALLOC_LARGE_CACHE_ENV).is_some();
        let attempted = std::env::var_os(MALLOC_REEXEC_GUARD_ENV)
            .is_some_and(|v| v.as_os_str() == OsStr::new("1"));
        if !should_reexec(is_helper_or_help, has_env, attempted) {
            return;
        }
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        let mut cmd = std::process::Command::new(exe);
        cmd.args(std::env::args_os().skip(1))
            .env(MALLOC_LARGE_CACHE_ENV, "0")
            .env(MALLOC_REEXEC_GUARD_ENV, "1");
        if let Some(arg0) = std::env::args_os().next() {
            cmd.arg0(arg0);
        }
        let _ = cmd.exec();
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = is_helper_or_help;
    }
}

#[cfg(test)]
mod tests {
    use super::should_reexec;

    #[test]
    fn reexec_guard_prevents_loops_and_skips_helpers() {
        assert!(should_reexec(false, false, false));
        assert!(!should_reexec(true, false, false));
        assert!(!should_reexec(false, true, false));
        assert!(!should_reexec(false, false, true));
    }
}
