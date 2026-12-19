//! macOS 原生应用与文件图标提取（对标 Wox `NSWorkspace iconForFile:`）。
//!
//! 现代 macOS（Big Sur / Sonoma / Sequoia）系统应用与 SwiftUI/Catalyst 应用的图标大多位于
//! `Assets.car` 而非独立 `.icns` 文件。在 macOS 上优先通过 AppKit `NSWorkspace.iconForFile:`
//! 离屏渲染为 `target_size × target_size` PNG，再解码为 RGBA8；非 macOS 或提取失败时回退
//! 纯 Rust `.icns` 解析。

use crate::icns;
use sakana_protocol::IconImage;
use std::path::Path;

#[cfg(target_os = "macos")]
mod ffi {
    use std::ffi::{c_char, c_int, c_void};

    unsafe extern "C" {
        pub fn sakana_workspace_icon_png(
            file_path: *const c_char,
            target_px: c_int,
            out_data: *mut *mut u8,
            out_len: *mut usize,
        ) -> c_int;
        pub fn sakana_free_bytes(ptr: *mut c_void);
    }
}

/// 在 macOS 上调用 `[[NSWorkspace sharedWorkspace] iconForFile:]` 提取 PNG 字节。
/// 非 macOS 平台返回 `None`。
pub fn workspace_icon_png(path: &Path, target_px: u32) -> Option<Vec<u8>> {
    if target_px == 0 || !path.exists() {
        return None;
    }
    #[cfg(target_os = "macos")]
    {
        use std::ffi::{CString, c_int, c_void};

        let raw = path.to_string_lossy();
        let c_path = CString::new(raw.as_bytes()).ok()?;
        let mut out_data: *mut u8 = std::ptr::null_mut();
        let mut out_len: usize = 0;
        // SAFETY: 传入有效 NUL 结尾 UTF-8 路径，Objective-C 侧在离屏 NSBitmapImageRep 中渲染
        // 并 malloc 返回 PNG 缓冲区，由 `sakana_free_bytes` 立即释放。
        let ok = unsafe {
            ffi::sakana_workspace_icon_png(
                c_path.as_ptr(),
                target_px.min(512) as c_int,
                &mut out_data,
                &mut out_len,
            )
        };
        if ok == 0 || out_data.is_null() || out_len == 0 {
            if !out_data.is_null() {
                // SAFETY: 释放由 ObjC malloc 分配的非空缓冲。
                unsafe { ffi::sakana_free_bytes(out_data.cast::<c_void>()) };
            }
            return None;
        }
        // SAFETY: `out_data` 指向 `out_len` 有效字节。
        let bytes = unsafe { std::slice::from_raw_parts(out_data, out_len) }.to_vec();
        // SAFETY: 与 ObjC malloc 成对释放。
        unsafe { ffi::sakana_free_bytes(out_data.cast::<c_void>()) };
        Some(bytes)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (path, target_px);
        None
    }
}

/// 统一提取应用 RGBA8 图标：
/// - macOS：优先 `NSWorkspace iconForFile(bundle_path)`（100% 覆盖 `Assets.car` 系统应用与现代 App），
///   失败时回退 `.icns`；
/// - 其他平台：直接解析 `.icns` / PNG 兜底路径。
pub fn load_app_icon_rgba(
    bundle_path: &Path,
    icns_fallback: Option<&Path>,
    target_size: u32,
) -> Option<IconImage> {
    if let Some(png) = workspace_icon_png(bundle_path, target_size)
        && let Some(icon) = icns::decode_and_resize_rgba(&png, target_size)
    {
        return Some(icon);
    }
    icns_fallback.and_then(|p| icns::load_icon_rgba(p, target_size))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_paths_and_zero_size_return_none_safely() {
        assert!(workspace_icon_png(Path::new("/nonexistent/sakana-missing.app"), 64).is_none());
        assert!(workspace_icon_png(Path::new("/tmp"), 0).is_none());
        assert!(
            load_app_icon_rgba(Path::new("/nonexistent/sakana-missing.app"), None, 64).is_none()
        );
    }
}
