//! macOS 前台应用与运行中应用状态查询 / 优雅退出（极薄 FFI 包装）。

use crate::launch;
use std::collections::HashSet;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrontmostApp {
    pub name: String,
    pub bundle_id: String,
}

#[cfg(target_os = "macos")]
mod ffi {
    use std::ffi::{c_char, c_int, c_void};

    unsafe extern "C" {
        pub fn sakana_frontmost_is_fullscreen() -> c_int;
        pub fn sakana_frontmost_app_info() -> *mut c_char;
        pub fn sakana_running_app_bundle_ids() -> *mut c_char;
        pub fn sakana_quit_app_by_bundle_id(bundle_id: *const c_char) -> c_int;
        pub fn sakana_free_bytes(ptr: *mut c_void);
    }
}

/// 仅在主快捷键触发时查询前台应用的全屏状态。无法判断时允许唤起。
pub fn frontmost_is_fullscreen() -> bool {
    #[cfg(target_os = "macos")]
    {
        // SAFETY: 无参数或外部所有权，桥接层在读取 NSApp 前检查主线程。
        unsafe { ffi::sakana_frontmost_is_fullscreen() != 0 }
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// 查询当前系统前台活跃应用名称与 bundle_id（用于剪贴板来源标记与忽略名单过滤）。
pub fn frontmost_app() -> Option<FrontmostApp> {
    #[cfg(target_os = "macos")]
    {
        use std::ffi::{CStr, c_void};

        // SAFETY: Objective-C 返回 `strdup` 字符串，经判空转换后立即由 `sakana_free_bytes` 释放。
        unsafe {
            let raw = ffi::sakana_frontmost_app_info();
            if raw.is_null() {
                return None;
            }
            let joined = CStr::from_ptr(raw).to_string_lossy().into_owned();
            ffi::sakana_free_bytes(raw.cast::<c_void>());
            let (name, bundle_id) = joined.split_once('\t').unwrap_or((joined.as_str(), ""));
            let name = name.trim().to_string();
            let bundle_id = bundle_id.trim().to_string();
            if name.is_empty() && bundle_id.is_empty() {
                None
            } else {
                Some(FrontmostApp { name, bundle_id })
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// 查询当前正在运行的常规桌面应用小写 `bundle_id` 集合（用于应用列表展示「运行中」徽章）。
pub fn running_bundle_ids() -> HashSet<String> {
    #[cfg(target_os = "macos")]
    {
        use std::ffi::{CStr, c_void};

        // SAFETY: Objective-C 返回 `strdup` 字符串，经判空转换后立即释放。
        unsafe {
            let raw = ffi::sakana_running_app_bundle_ids();
            if raw.is_null() {
                return HashSet::new();
            }
            let joined = CStr::from_ptr(raw).to_string_lossy().into_owned();
            ffi::sakana_free_bytes(raw.cast::<c_void>());
            joined
                .lines()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_ascii_lowercase)
                .collect()
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        HashSet::new()
    }
}

/// 向指定 `bundle_id` 的运行中应用发送优雅退出请求（`NSRunningApplication::terminate`）。
pub fn quit_app(bundle_id: &str) -> Result<(), String> {
    let bid = bundle_id.trim();
    if bid.is_empty() {
        return Err("缺少应用 Bundle ID，无法退出".into());
    }
    if launch::is_dry_run_for_tests() {
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    {
        let cstr = std::ffi::CString::new(bid).map_err(|e| e.to_string())?;
        // SAFETY: 有效 NUL 结尾 UTF-8 字符串，由 Objective-C 侧安全读取并调用 terminate。
        let count = unsafe { ffi::sakana_quit_app_by_bundle_id(cstr.as_ptr()) };
        if count > 0 {
            Ok(())
        } else {
            Err("该应用当前未运行或拒绝退出".into())
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err("仅 macOS 支持退出桌面应用".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quit_app_validates_empty_and_respects_dry_run() {
        assert!(quit_app("   ").is_err());
        launch::set_dry_run_for_tests(true);
        assert!(quit_app("com.apple.Safari").is_ok());
        launch::set_dry_run_for_tests(false);
        let _ = frontmost_app();
        let _ = frontmost_is_fullscreen();
        let _ = running_bundle_ids();
    }
}
