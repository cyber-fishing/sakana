//! Sparkle 2 更新器的窄桥接。Linux 保留无操作实现，便于无头测试与 CI。

/// 同步“自动检查更新”设置；不会开启自动下载或静默安装。
pub fn configure(automatically_checks: bool) {
    #[cfg(target_os = "macos")]
    {
        // SAFETY: 主程序只在 Rune 主线程调用；桥接内部也检查主线程。
        let _ = unsafe { sakana_updater_configure(i32::from(automatically_checks)) };
    }
    #[cfg(not(target_os = "macos"))]
    let _ = automatically_checks;
}

/// 通过 Sparkle 标准原生 UI 发起用户可见的更新检查。
pub fn check_now() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        // SAFETY: 设置动作由 Rune 主线程执行；C 函数不保留 Rust 指针。
        return match unsafe { sakana_updater_check_now() } {
            1 => Ok(()),
            2 => Err("上一次更新检查尚未结束，请稍候".to_string()),
            _ => Err("自动更新仅在配置完整的 macOS 正式 app 包中可用".to_string()),
        };
    }
    #[cfg(not(target_os = "macos"))]
    Err("自动更新目前仅支持 macOS 正式版".to_string())
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn sakana_updater_configure(automatically_checks: i32) -> i32;
    fn sakana_updater_check_now() -> i32;
}

#[cfg(all(test, not(target_os = "macos")))]
mod tests {
    #[test]
    fn non_macos_stub_is_safe_and_explicit() {
        super::configure(true);
        super::configure(false);
        assert!(super::check_now().unwrap_err().contains("macOS"));
    }
}
