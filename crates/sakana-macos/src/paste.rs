//! 关窗后向原前台应用发送 `Cmd+V`（受 `AXIsProcessTrusted` 守卫，无权限时静默退化为仅复制）。

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn sakana_is_accessibility_trusted() -> i32;
    fn sakana_send_cmd_v() -> i32;
}

/// 检查进程是否已获 macOS 辅助功能权限（不弹系统授权框）。
pub fn is_accessibility_trusted() -> bool {
    #[cfg(target_os = "macos")]
    {
        // SAFETY: 纯查询型 Carbon/ApplicationServices API。
        unsafe { sakana_is_accessibility_trusted() != 0 }
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// 轻探测进程是否具备 macOS 完全磁盘访问权限（用于 Safari 书签与受 TCC 保护路径）。
/// 绝不弹窗，仅通过只读探测 `~/Library/Safari` 判断是否返回 `PermissionDenied`。
pub fn has_full_disk_access() -> bool {
    #[cfg(target_os = "macos")]
    {
        let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from) else {
            return false;
        };
        let safari_dir = home.join("Library/Safari");
        match std::fs::read_dir(&safari_dir) {
            Ok(_) => true,
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => false,
            Err(_) => {
                // 若用户从未开启过 Safari，回退探测受同级 TCC 保护的 Mail 目录
                let mail_dir = home.join("Library/Mail");
                std::fs::read_dir(&mail_dir).is_ok()
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// 在后台线程等待窗口焦点交还前一个前台应用后发送 `Cmd+V`。
/// 45 ms 退避足以覆盖非抢焦 `NSPanel` 隐藏后的焦点回归。
pub fn trigger_paste_after_hide() {
    #[cfg(target_os = "macos")]
    {
        std::thread::Builder::new()
            .name("sakana-paste".into())
            .spawn(|| {
                std::thread::sleep(std::time::Duration::from_millis(45));
                // SAFETY: `sakana_send_cmd_v` 内部检查 `AXIsProcessTrusted()` 并释放事件句柄。
                let _ = unsafe { sakana_send_cmd_v() };
            })
            .ok();
    }
}

#[cfg(all(test, not(target_os = "macos")))]
mod tests {
    use super::*;

    #[test]
    fn non_macos_paste_stubs_are_safe_noops() {
        assert!(!is_accessibility_trusted());
        assert!(!has_full_disk_access());
        trigger_paste_after_hide();
    }
}
