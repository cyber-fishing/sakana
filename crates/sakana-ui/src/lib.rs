//! sakana-ui —— 基于 Rune 的原生 GPU 启动器界面。
//!
//! 职责边界：
//! - 只依赖 `sakana-core`、`sakana-protocol` 与 `rune`；
//! - 不认识具体 Module，不含平台 FFI 代码；
//! - 默认启用 Rune 最小内存策略（`GpuMemoryPolicy::MemoryUsage`、`WideColorDepth::Compact`、
//!   窗口休眠自动回收缓存）。

mod icon_cache;
mod state;
mod theme;
mod view;

#[cfg(test)]
mod tests;

pub use state::{
    EffectContext, EffectHandler, LauncherState, VISIBLE_ROWS, WINDOW_HEIGHT, WINDOW_WIDTH,
};
pub use view::launcher_view;

use rune::{GpuMemoryPolicy, WindowOptions};
use std::time::Duration;

/// 进程最早阶段调用：配置 Rune 低内存 GPU 子分配策略并异步预热管线。
pub fn prepare_desktop_startup() {
    rune::set_gpu_memory_policy(GpuMemoryPolicy::MemoryUsage);
    rune::prewarm_gpu();
}

/// 生成 macOS 原生非抢焦 `NSPanel` 启动器窗口配置（Linux/其他平台优雅降级为透明无边框窗）。
pub fn launcher_window_options() -> WindowOptions {
    WindowOptions::launcher_panel().rest_after(Duration::from_secs(2))
}
