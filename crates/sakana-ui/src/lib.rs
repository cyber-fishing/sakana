//! sakana-ui —— 基于 Rune 的原生 GPU 启动器界面。
//!
//! 职责边界：
//! - 只依赖 `sakana-core`、`sakana-protocol` 与 `rune`；
//! - 不认识具体 Module，不含平台 FFI 代码；
//! - 默认启用 Rune 最小内存策略（`GpuMemoryPolicy::MemoryUsage`、`WideColorDepth::Compact`、
//!   窗口休眠自动回收缓存）。

mod icon_cache;
mod icons;
#[doc(hidden)]
pub mod layout_audit;
mod settings_window;
mod state;
mod theme;
mod view;

#[cfg(test)]
mod tests;

pub use settings_window::{
    BrowserSourceInfo, CustomFavKind, CustomFavoriteDraft, CustomFavoriteItemView, OnboardingStep,
    SETTINGS_TITLEBAR_HEIGHT, SETTINGS_WINDOW_HEIGHT, SETTINGS_WINDOW_WIDTH, SettingsAction,
    SettingsActionHandler, SettingsActionOutcome, SettingsDiagnostics, SettingsRefreshPayload,
    SettingsTab, SettingsTicketedActionHandler, SettingsWindowMode, SettingsWindowState,
    settings_window_view,
};
pub use state::{
    EffectContext, EffectHandler, LauncherState, QUERY_DEBOUNCE, VISIBLE_ROWS, WINDOW_HEIGHT,
    WINDOW_WIDTH,
};
pub use view::launcher_view;

use rune::{GpuMemoryPolicy, Titlebar, WindowOptions};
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

/// 独立设置中心与首次引导向导常规窗口配置（可拖拽、可缩放、失焦不自动关闭、关闭后释放显存）。
pub fn settings_window_options() -> WindowOptions {
    WindowOptions::default()
        .visible(false)
        .resizable(true)
        .min_size((740.0, 500.0))
        .rest_after(Duration::from_secs(2))
}

/// 独立设置/引导窗口统一的 macOS 自定义标题栏规格：
/// 48pt 标题栏内垂直居中定位红黄绿三点（`y = 17.0`），并启用 `.window_drag()` 显式拖拽区域，
/// 彻底避免内容与交通灯重叠且保证标题栏内步骤胶囊可点击。
pub fn settings_window_titlebar() -> Titlebar {
    Titlebar::new(SETTINGS_TITLEBAR_HEIGHT).traffic_lights(16.0, 17.0)
}
