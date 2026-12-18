//! 跨平台安全拉起助手（纯参数数组，零 shell 拼接）。

#![forbid(unsafe_code)]

use std::path::Path;
use std::process::Command;

/// 启动 `.app` 应用或使用系统默认程序打开本地路径。
pub fn open_path(path: &Path) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = Command::new("/usr/bin/open");
        c.arg(path);
        c
    };
    #[cfg(target_os = "linux")]
    let mut cmd = {
        let mut c = Command::new("xdg-open");
        c.arg(path);
        c
    };
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let mut cmd = {
        let mut c = Command::new("open");
        c.arg(path);
        c
    };

    cmd.spawn()
        .map(|_| ())
        .map_err(|e| format!("打开失败 ({}): {e}", path.display()))
}

/// 在 Finder（或系统文件管理器）中定位并高亮文件/应用。
pub fn reveal_in_finder(path: &Path) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        Command::new("/usr/bin/open")
            .arg("-R")
            .arg(path)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("在 Finder 中显示失败: {e}"))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let parent = path.parent().unwrap_or(path);
        open_path(parent)
    }
}

/// 打开网页链接；若指定浏览器名称（如 `"Google Chrome"` / `"Safari"` / `"Arc"`），
/// 在 macOS 上优先使用 `open -a <browser> <url>`，失败时回退系统默认浏览器。
pub fn open_url(url: &str, browser_app: Option<&str>) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        if let Some(app) = browser_app
            && !app.is_empty()
            && Command::new("/usr/bin/open")
                .args(["-a", app, url])
                .spawn()
                .is_ok()
        {
            return Ok(());
        }
        Command::new("/usr/bin/open")
            .arg(url)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("打开链接失败: {e}"))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = browser_app;
        Command::new("xdg-open")
            .arg(url)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("打开链接失败: {e}"))
    }
}
