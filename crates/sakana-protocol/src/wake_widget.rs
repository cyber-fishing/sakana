//! 空态唤醒信息槽位（Wake Info Slot）。
//!
//! 为后续 To Do、日程等轻量信息卡片预留只读接口：
//! - 仅在搜索框为空时由 Core 采样并交给 UI 展示；
//! - 默认零注册、零常驻线程、零内存占用。

use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WakeWidget {
    pub id: Arc<str>,
    pub title: Arc<str>,
    pub items: Vec<WakeWidgetItem>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WakeWidgetItem {
    pub primary: Arc<str>,
    pub secondary: Option<Arc<str>>,
    pub done: bool,
}

/// 提供空输入态信息的只读 Provider。实现方必须保证 `snapshot()` 零阻塞（纯内存快照）。
pub trait WakeWidgetProvider: Send + Sync {
    fn id(&self) -> &str;
    fn snapshot(&self) -> Option<WakeWidget>;
}
