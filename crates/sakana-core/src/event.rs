use crate::session::SessionId;
use sakana_protocol::{ModuleEvent, ModuleId, ModuleOutcome, QueryResult};

/// QueryTicket —— query 有效性由 Core 四元组判定。
#[derive(Clone, Debug)]
pub struct QueryTicket {
    pub session_id: SessionId,
    pub module_id: ModuleId,
    pub module_epoch: u64,
    pub generation: u64,
}

/// Activation ticket。session 处置只对发起它的 session 生效；usage 记录不受 session 影响。
#[derive(Clone, Debug)]
pub struct ActivationTicket {
    pub session_id: SessionId,
    pub module_id: ModuleId,
    pub module_epoch: u64,
}

/// Host → Core 的输入事件（OS-neutral）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostEvent {
    /// 全局热键按下（toggle）。
    HotkeyPressed,
    /// 第二实例或托盘请求 show / focus。
    ShowRequested,
    /// 打开并预填指定前缀（如托盘直达剪贴板 `"c "` 或收藏夹 `"f "`）。
    OpenWithInput(String),
    /// 前台焦点离开 Launcher 窗口或系统锁屏。
    FocusLost,
    FocusGained,
    /// 打开设置页。
    OpenSettings,
    QuitRequested,
}

/// 单一事件队列：所有异步完成都回流到 UI 线程。
pub enum CoreEvent {
    QueryCompleted {
        ticket: QueryTicket,
        result: QueryResult,
    },
    ActivationCompleted {
        ticket: ActivationTicket,
        outcome: ModuleOutcome,
    },
    ModuleEvent {
        module_id: ModuleId,
        module_epoch: u64,
        event: ModuleEvent,
    },
    Host(HostEvent),
}
