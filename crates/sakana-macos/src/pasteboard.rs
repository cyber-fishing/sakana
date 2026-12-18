//! macOS `NSPasteboard` 多模态读取/写入与自写静默窗。
//!
//! 参考 Wox `clipboard_darwin.m` 的低内存实践：
//! - 超过 `IMAGE_SPILL_THRESHOLD_BYTES`（256 KiB）的剪贴板图片在 ObjC 侧直接流式落盘，
//!   避免大截图在 Rust 堆中二次拷贝；
//! - 自写剪贴板前后维护 250 ms 静默窗，防止监听线程把自身粘贴操作误记为新复制；
//! - 过滤密码管理器/瞬态剪贴板标记（`org.nspasteboard.ConcealedType` 等）。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// 超过 256 KiB 的剪贴板图片在捕获期直接落盘到临时暂存路径。
pub const IMAGE_SPILL_THRESHOLD_BYTES: usize = 256 * 1024;

/// 自身写剪贴板后的静默窗（毫秒），避免回环捕获。
const SELF_WRITE_WINDOW_MS: i64 = 250;

static LAST_SELF_WRITE_MS: AtomicI64 = AtomicI64::new(0);

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn mark_self_write() {
    LAST_SELF_WRITE_MS.store(now_ms(), Ordering::Relaxed);
}

pub fn within_self_write_window() -> bool {
    let last = LAST_SELF_WRITE_MS.load(Ordering::Relaxed);
    last > 0 && now_ms().saturating_sub(last) < SELF_WRITE_WINDOW_MS
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CapturedImagePayload {
    /// 小图片字节（编码后的 PNG/JPEG/WebP/GIF）。
    InMemory(Vec<u8>),
    /// 大图片已由原生层直接流式写入暂存文件，消费方负责移动或清理。
    StagedFile(PathBuf),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipboardCapture {
    Text(String),
    Files(Vec<String>),
    Image {
        payload: CapturedImagePayload,
        width: u32,
        height: u32,
        byte_len: usize,
    },
}

#[cfg(target_os = "macos")]
mod ffi {
    use std::ffi::{c_char, c_int, c_void};

    unsafe extern "C" {
        pub fn sakana_pasteboard_change_count() -> i64;
        pub fn sakana_pasteboard_is_concealed() -> c_int;
        pub fn sakana_pasteboard_kind() -> c_int;
        pub fn sakana_pasteboard_read_text() -> *mut c_char;
        pub fn sakana_pasteboard_read_files() -> *mut c_char;
        pub fn sakana_pasteboard_capture_image(
            stage_path: *const c_char,
            spill_threshold: usize,
            out_data: *mut *mut u8,
            out_len: *mut usize,
            out_staged: *mut c_int,
            out_width: *mut c_int,
            out_height: *mut c_int,
        ) -> c_int;
        pub fn sakana_pasteboard_write_text(text: *const c_char);
        pub fn sakana_pasteboard_write_files(paths: *const *const c_char, count: c_int);
        pub fn sakana_pasteboard_write_image_png(data: *const u8, len: usize);
        pub fn sakana_free_bytes(ptr: *mut c_void);
    }
}

/// 读取当前剪贴板单调变更计数（O(1) 整型查询，零分配）。
pub fn change_count() -> i64 {
    #[cfg(target_os = "macos")]
    {
        // SAFETY: 无参数 Objective-C 整型查询。
        unsafe { ffi::sakana_pasteboard_change_count() }
    }
    #[cfg(not(target_os = "macos"))]
    {
        0
    }
}

/// 当前剪贴板是否带有密码管理器或瞬态隐私标记。
pub fn is_concealed() -> bool {
    #[cfg(target_os = "macos")]
    {
        // SAFETY: Objective-C 剪贴板类型只读查询。
        unsafe { ffi::sakana_pasteboard_is_concealed() != 0 }
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// 捕获当前剪贴板多模态快照。`stage_dir` 用于大图直落盘暂存。
pub fn capture_snapshot(stage_dir: &Path) -> Option<ClipboardCapture> {
    if is_concealed() {
        return None;
    }
    #[cfg(target_os = "macos")]
    {
        use std::ffi::{CStr, CString, c_void};

        // SAFETY: FFI 返回值经判空后立即转为 Rust 拥有数据并由 `sakana_free_bytes` 释放。
        unsafe {
            match ffi::sakana_pasteboard_kind() {
                3 => {
                    let raw = ffi::sakana_pasteboard_read_files();
                    if raw.is_null() {
                        return None;
                    }
                    let joined = CStr::from_ptr(raw).to_string_lossy().into_owned();
                    ffi::sakana_free_bytes(raw.cast::<c_void>());
                    let files: Vec<String> = joined
                        .lines()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string)
                        .collect();
                    (!files.is_empty()).then_some(ClipboardCapture::Files(files))
                }
                2 => {
                    let _ = std::fs::create_dir_all(stage_dir);
                    let stage_file = stage_dir.join(format!("stage-{}.bin", now_ms()));
                    let c_stage = CString::new(stage_file.to_string_lossy().as_bytes()).ok();
                    let mut out_data: *mut u8 = std::ptr::null_mut();
                    let mut out_len: usize = 0;
                    let mut out_staged: i32 = 0;
                    let mut out_w: i32 = 0;
                    let mut out_h: i32 = 0;
                    let ok = ffi::sakana_pasteboard_capture_image(
                        c_stage.as_ref().map_or(std::ptr::null(), |s| s.as_ptr()),
                        IMAGE_SPILL_THRESHOLD_BYTES,
                        &mut out_data,
                        &mut out_len,
                        &mut out_staged,
                        &mut out_w,
                        &mut out_h,
                    );
                    if ok == 0 || out_len == 0 {
                        if !out_data.is_null() {
                            ffi::sakana_free_bytes(out_data.cast::<c_void>());
                        }
                        let _ = std::fs::remove_file(&stage_file);
                        return None;
                    }
                    let payload = if out_staged != 0 {
                        CapturedImagePayload::StagedFile(stage_file)
                    } else {
                        let bytes = std::slice::from_raw_parts(out_data, out_len).to_vec();
                        ffi::sakana_free_bytes(out_data.cast::<c_void>());
                        CapturedImagePayload::InMemory(bytes)
                    };
                    Some(ClipboardCapture::Image {
                        payload,
                        width: out_w.max(0) as u32,
                        height: out_h.max(0) as u32,
                        byte_len: out_len,
                    })
                }
                1 => {
                    let raw = ffi::sakana_pasteboard_read_text();
                    if raw.is_null() {
                        return None;
                    }
                    let text = CStr::from_ptr(raw).to_string_lossy().into_owned();
                    ffi::sakana_free_bytes(raw.cast::<c_void>());
                    (!text.is_empty()).then_some(ClipboardCapture::Text(text))
                }
                _ => None,
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = stage_dir;
        None
    }
}

pub fn write_text(text: &str) -> Result<(), String> {
    mark_self_write();
    #[cfg(target_os = "macos")]
    {
        let clean = text.replace('\0', "");
        let cstr = std::ffi::CString::new(clean).map_err(|e| e.to_string())?;
        // SAFETY: 有效 NUL 结尾 UTF-8 字符串，内部拷贝进 NSString。
        unsafe {
            ffi::sakana_pasteboard_write_text(cstr.as_ptr());
        }
        mark_self_write();
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = text;
        Ok(())
    }
}

pub fn write_files(paths: &[String]) -> Result<(), String> {
    mark_self_write();
    #[cfg(target_os = "macos")]
    {
        let cstrings: Vec<std::ffi::CString> = paths
            .iter()
            .filter(|p| !p.is_empty())
            .filter_map(|p| std::ffi::CString::new(p.as_str()).ok())
            .collect();
        if cstrings.is_empty() {
            return Err("文件路径列表为空".into());
        }
        let ptrs: Vec<*const std::ffi::c_char> = cstrings.iter().map(|s| s.as_ptr()).collect();
        // SAFETY: `ptrs` 在调用期间借用存活的 `cstrings`。
        unsafe {
            ffi::sakana_pasteboard_write_files(ptrs.as_ptr(), ptrs.len() as i32);
        }
        mark_self_write();
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = paths;
        Ok(())
    }
}

pub fn write_image_png_file(path: &Path) -> Result<(), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("读取图片失败: {e}"))?;
    write_image_png_bytes(&bytes)
}

pub fn write_image_png_bytes(png_bytes: &[u8]) -> Result<(), String> {
    if png_bytes.is_empty() {
        return Err("图片数据为空".into());
    }
    mark_self_write();
    #[cfg(target_os = "macos")]
    {
        // SAFETY: 有效字节切片指针与长度，Objective-C 内部拷贝进 NSData。
        unsafe {
            ffi::sakana_pasteboard_write_image_png(png_bytes.as_ptr(), png_bytes.len());
        }
        mark_self_write();
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = png_bytes;
        Ok(())
    }
}
