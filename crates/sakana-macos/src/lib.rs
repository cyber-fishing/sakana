//! sakana-macos —— 极薄 macOS 原生能力适配层。
//!
//! 绝大多数桌面能力（launcher_panel / 全局热键 / 托盘 / 登录项 / 单实例 / 剪贴板监听信号）
//! 均直接由 Rune 原生承担；本 crate 仅补齐 macOS 特有的窄接口：
//! - `ime`: 唤起强制切英文输入法（Carbon TIS），隐藏恢复
//! - `pasteboard`: `NSPasteboard` 隐私过滤、多模态捕获（大图直落盘）与写入
//! - `paste`: 关窗后向原前台应用发送 `Cmd+V`
//! - `apps` / `icns` / `icon`: `.app` 发现、`Info.plist`/本地化名与 `NSWorkspace`+`.icns` 图标提取
//! - `launch`: 无 shell 参数数组拉起应用/URL/Finder/系统设置隐私页
//! - `malloc`: `MallocLargeCache=0` 堆页回收自重入守卫

pub mod apps;
pub mod icns;
pub mod icon;
pub mod ime;
pub mod launch;
pub mod malloc;
pub mod paste;
pub mod pasteboard;
pub mod process;
pub mod updater;
