//! 跨平台安全拉起助手（纯参数数组，零 shell 拼接，防 `-` 参数注入）。

#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

static DRY_RUN_FOR_TESTS: AtomicBool = AtomicBool::new(false);

/// 供集成/猴子测试启用：跳过真实 OS 进程拉起（仍执行完整路径/URL 合法性校验），
/// 避免测试在 macOS / Linux 上弹出真实浏览器或应用窗口。
pub fn set_dry_run_for_tests(enabled: bool) {
    DRY_RUN_FOR_TESTS.store(enabled, Ordering::Relaxed);
}

pub(crate) fn is_dry_run_for_tests() -> bool {
    DRY_RUN_FOR_TESTS.load(Ordering::Relaxed)
}

fn sanitize_path_arg(path: &Path) -> Result<PathBuf, String> {
    let raw = path.as_os_str().to_string_lossy();
    if raw.is_empty() || raw.contains('\0') {
        return Err("非法空路径或包含 NUL 字节".into());
    }
    // 防止相对路径以 `-` 开头被 `open` / `xdg-open` 误解析为命令行选项。
    if raw.starts_with('-') {
        Ok(PathBuf::from(".").join(path))
    } else {
        Ok(path.to_path_buf())
    }
}

fn validate_safe_url(url: &str) -> Result<&str, String> {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err("URL 包含非法控制字符或为空".into());
    }
    let lower = trimmed.to_ascii_lowercase();
    let allowed = lower.starts_with("https://")
        || lower.starts_with("http://")
        || lower.starts_with("mailto:")
        || lower.starts_with("file://");
    if !allowed {
        return Err(format!("拒绝不安全 URL 协议: {trimmed}"));
    }
    Ok(trimmed)
}

/// 启动 `.app` 应用或使用系统默认程序打开本地路径。
pub fn open_path(path: &Path) -> Result<(), String> {
    let safe_path = sanitize_path_arg(path)?;
    if DRY_RUN_FOR_TESTS.load(Ordering::Relaxed) {
        return Ok(());
    }

    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = Command::new("/usr/bin/open");
        c.arg(&safe_path);
        c
    };
    #[cfg(target_os = "linux")]
    let mut cmd = {
        let mut c = Command::new("xdg-open");
        c.arg(&safe_path);
        c
    };
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let mut cmd = {
        let mut c = Command::new("open");
        c.arg(&safe_path);
        c
    };

    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("打开失败 ({}): {e}", safe_path.display()))
}

/// 在 Finder（或系统文件管理器）中定位并高亮文件/应用。
pub fn reveal_in_finder(path: &Path) -> Result<(), String> {
    let safe_path = sanitize_path_arg(path)?;
    if DRY_RUN_FOR_TESTS.load(Ordering::Relaxed) {
        return Ok(());
    }

    #[cfg(target_os = "macos")]
    {
        Command::new("/usr/bin/open")
            .arg("-R")
            .arg(&safe_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("在 Finder 中显示失败: {e}"))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let parent = safe_path.parent().unwrap_or(&safe_path);
        open_path(parent)
    }
}

/// 打开网页链接；若指定浏览器名称（如 `"Google Chrome"` / `"Safari"` / `"Arc"`），
/// 在 macOS 上优先使用 `open -a <browser> <url>`，失败时回退系统默认浏览器。
pub fn open_url(url: &str, browser_app: Option<&str>) -> Result<(), String> {
    let safe_url = validate_safe_url(url)?;
    if DRY_RUN_FOR_TESTS.load(Ordering::Relaxed) {
        return Ok(());
    }

    #[cfg(target_os = "macos")]
    {
        if let Some(app) = browser_app
            && !app.is_empty()
            && !app.starts_with('-')
            && !app.bytes().any(|b| b < 0x20 || b == 0x7f)
            && Command::new("/usr/bin/open")
                .args(["-a", app, safe_url])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .is_ok()
        {
            return Ok(());
        }
        Command::new("/usr/bin/open")
            .arg(safe_url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("打开链接失败: {e}"))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = browser_app;
        Command::new("xdg-open")
            .arg(safe_url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("打开链接失败: {e}"))
    }
}

/// 只接受应用内定义的隐私面板，不能从用户输入拼接系统 URL。
#[derive(Clone, Copy)]
enum PrivacyPane {
    Accessibility,
    FullDiskAccess,
}

impl PrivacyPane {
    fn anchor(self) -> &'static str {
        match self {
            Self::Accessibility => "Privacy_Accessibility",
            Self::FullDiskAccess => "Privacy_AllFiles",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Accessibility => "辅助功能",
            Self::FullDiskAccess => "完全磁盘访问权限",
        }
    }

    fn open_with(self, mut open: impl FnMut(&str) -> bool) -> Result<(), String> {
        for pane in [
            "com.apple.settings.PrivacySecurity.extension",
            "com.apple.preference.security",
        ] {
            let uri = format!("x-apple.systempreferences:{pane}?{}", self.anchor());
            if open(&uri) {
                return Ok(());
            }
        }
        Err(format!(
            "无法跳转。请打开「系统设置 → 隐私与安全性 → {}」，为 sakana 打开开关。",
            self.name()
        ))
    }

    fn open(self) -> Result<(), String> {
        if DRY_RUN_FOR_TESTS.load(Ordering::Relaxed) {
            return Ok(());
        }
        if !cfg!(target_os = "macos") {
            return Err("此权限仅适用于 macOS".into());
        }
        self.open_with(|uri| {
            // open 返回的是系统接受链接的结果，不能据此推断权限已开启。
            Command::new("/usr/bin/open")
                .arg(uri)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|status| status.success())
        })
    }
}

pub fn open_accessibility_settings() -> Result<(), String> {
    PrivacyPane::Accessibility.open()
}

pub fn open_full_disk_access_settings() -> Result<(), String> {
    PrivacyPane::FullDiskAccess.open()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unsafe_url_schemes_and_flag_injection() {
        assert!(validate_safe_url("-a /Applications/Calculator.app").is_err());
        assert!(validate_safe_url("javascript:alert(1)").is_err());
        assert!(validate_safe_url("https://example.com\n--evil").is_err());
        assert!(validate_safe_url("https://github.com/cyber-fishing/sakana").is_ok());
        assert_eq!(
            sanitize_path_arg(Path::new("-rf")).unwrap(),
            PathBuf::from("./-rf")
        );
        assert!(sanitize_path_arg(Path::new("")).is_err());
    }

    #[test]
    fn each_privacy_link_opens_the_requested_pane_and_preserves_its_anchor_on_fallback() {
        for (pane, anchor, name) in [
            (
                PrivacyPane::Accessibility,
                "Privacy_Accessibility",
                "辅助功能",
            ),
            (
                PrivacyPane::FullDiskAccess,
                "Privacy_AllFiles",
                "完全磁盘访问权限",
            ),
        ] {
            for success_at in [1, 2, 3] {
                let mut attempts = Vec::new();
                let result = pane.open_with(|url| {
                    attempts.push(url.to_owned());
                    attempts.len() == success_at
                });
                assert_eq!(attempts.len(), success_at.min(2));
                assert_eq!(
                    attempts[0],
                    format!(
                        "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?{anchor}"
                    )
                );
                if success_at > 1 {
                    assert_eq!(
                        attempts[1],
                        format!("x-apple.systempreferences:com.apple.preference.security?{anchor}")
                    );
                }
                if success_at == 3 {
                    let error = result.unwrap_err();
                    assert!(error.contains(&format!("系统设置 → 隐私与安全性 → {name}")));
                    assert!(error.contains("sakana"));
                } else {
                    result.unwrap();
                }
            }
        }
    }

    #[test]
    fn privacy_pane_helpers_respect_dry_run() {
        set_dry_run_for_tests(true);
        assert!(open_accessibility_settings().is_ok());
        assert!(open_full_disk_access_settings().is_ok());
        set_dry_run_for_tests(false);
    }
}
