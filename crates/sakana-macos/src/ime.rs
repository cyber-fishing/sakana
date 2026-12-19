//! 唤起强制切换英文输入法（Carbon HIToolbox `TISSelectInputSource`），隐藏时恢复。

#[cfg(target_os = "macos")]
use std::ffi::c_void;

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn sakana_ime_switch_to_english() -> *mut c_void;
    fn sakana_ime_restore(saved_source: *mut c_void);
    fn sakana_ime_release(saved_source: *mut c_void);
}

/// 唤起时保存的原输入源句柄；隐藏时调用 `restore()` 恢复，丢弃时自动释放。
pub struct SavedInputSource {
    #[cfg(target_os = "macos")]
    raw: *mut c_void,
}

impl SavedInputSource {
    /// 切换到英文（ASCII-capable）输入源；若当前已是英文或平台不支持则返回 `None`。
    pub fn switch_to_english() -> Option<Self> {
        #[cfg(target_os = "macos")]
        {
            // SAFETY: Carbon TIS API 在主线程调用，返回拥有的 CF 对象或 NULL。
            let raw = unsafe { sakana_ime_switch_to_english() };
            if raw.is_null() {
                None
            } else {
                Some(Self { raw })
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            None
        }
    }

    /// 恢复唤起前保存的原输入源。
    pub fn restore(self) {
        #[cfg(target_os = "macos")]
        {
            let raw = self.raw;
            std::mem::forget(self);
            // SAFETY: `raw` 是 `sakana_ime_switch_to_english` 返回的有效 CF 对象；
            // `sakana_ime_restore` 内部负责 `CFRelease`。
            unsafe {
                sakana_ime_restore(raw);
            }
        }
    }
}

#[cfg(target_os = "macos")]
impl Drop for SavedInputSource {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            // SAFETY: 释放由 `TISCopyCurrentKeyboardInputSource` 拥有的引用。
            unsafe {
                sakana_ime_release(self.raw);
            }
            self.raw = std::ptr::null_mut();
        }
    }
}

#[cfg(all(test, not(target_os = "macos")))]
mod tests {
    use super::*;

    #[test]
    fn non_macos_ime_stub_returns_none() {
        assert!(SavedInputSource::switch_to_english().is_none());
        SavedInputSource {}.restore();
    }
}
