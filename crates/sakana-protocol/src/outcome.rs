use crate::action::ActionId;
use crate::error::ModuleError;
use crate::module::ModuleId;
use std::sync::Arc;

/// 协议级单行行内输入请求（如设置剪贴板/收藏夹别名），由 Core 路由至 `G2::InlinePromptOverlay`。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptRequest {
    pub title: Arc<str>,
    pub placeholder: Arc<str>,
    pub initial_value: String,
    pub submit_action: ActionId,
}

/// ModuleOutcome：Module 不直接操控窗口，只声明意图，由 Core 统一裁决。
#[derive(Clone, Debug)]
pub struct ModuleOutcome {
    pub status: OutcomeStatus,
    pub session: SessionDisposition,
    pub usage: Option<UsageRecordRequest>,
    /// 仅在 `SessionDisposition::Close` 且成功时生效的关窗后动作。
    pub post_close: PostCloseAction,
    /// 在 `SessionDisposition::KeepOpen` 时请求 Core 重新查询当前输入（如收藏/删除条目后即时刷新）。
    pub refresh_query: bool,
    /// 在 `SessionDisposition::KeepOpen` 时请求 Core 打开单行行内输入浮层（如设置别名）。
    pub prompt: Option<PromptRequest>,
    /// 在 `SessionDisposition::KeepOpen` 时请求 Core 切换到指定模块模态并带入初始查询（如主搜索进入剪贴板）。
    pub switch_module: Option<(ModuleId, String)>,
    /// 可选状态图声明边标签（供 Core 轨迹与 `catalog.rs` 逐边对账，不影响业务逻辑）。
    pub trace_action: Option<&'static str>,
}

impl ModuleOutcome {
    pub fn success(session: SessionDisposition, usage: Option<UsageRecordRequest>) -> Self {
        Self {
            status: OutcomeStatus::Success,
            session,
            usage,
            post_close: PostCloseAction::None,
            refresh_query: false,
            prompt: None,
            switch_module: None,
            trace_action: None,
        }
    }

    pub fn close_and_paste(usage: Option<UsageRecordRequest>) -> Self {
        Self {
            status: OutcomeStatus::Success,
            session: SessionDisposition::Close,
            usage,
            post_close: PostCloseAction::Paste,
            refresh_query: false,
            prompt: None,
            switch_module: None,
            trace_action: None,
        }
    }

    pub fn keep_open_and_refresh() -> Self {
        Self {
            status: OutcomeStatus::Success,
            session: SessionDisposition::KeepOpen,
            usage: None,
            post_close: PostCloseAction::None,
            refresh_query: true,
            prompt: None,
            switch_module: None,
            trace_action: None,
        }
    }

    pub fn open_prompt(prompt: PromptRequest) -> Self {
        Self {
            status: OutcomeStatus::Success,
            session: SessionDisposition::KeepOpen,
            usage: None,
            post_close: PostCloseAction::None,
            refresh_query: false,
            prompt: Some(prompt),
            switch_module: None,
            trace_action: None,
        }
    }

    /// 切换到另一个已注册模块并带入初始查询（保持启动器打开）。
    pub fn switch_to_module(
        module_id: impl Into<ModuleId>,
        initial_query: impl Into<String>,
    ) -> Self {
        Self {
            status: OutcomeStatus::Success,
            session: SessionDisposition::KeepOpen,
            usage: None,
            post_close: PostCloseAction::None,
            refresh_query: false,
            prompt: None,
            switch_module: Some((module_id.into(), initial_query.into())),
            trace_action: None,
        }
    }

    /// activation 失败默认 KeepOpen —— 普通启动失败不得关掉 Launcher。
    pub fn failed(error: ModuleError) -> Self {
        Self {
            status: OutcomeStatus::Failed(error),
            session: SessionDisposition::KeepOpen,
            usage: None,
            post_close: PostCloseAction::None,
            refresh_query: false,
            prompt: None,
            switch_module: None,
            trace_action: None,
        }
    }

    /// 为成功结果附加状态图声明边动作标签。
    #[must_use]
    pub fn with_trace_action(mut self, action: &'static str) -> Self {
        self.trace_action = Some(action);
        self
    }
}

#[derive(Clone, Debug)]
pub enum OutcomeStatus {
    Success,
    Failed(ModuleError),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionDisposition {
    Close,
    KeepOpen,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PostCloseAction {
    #[default]
    None,
    /// 隐藏启动器并把焦点还给前一个前台应用后，触发粘贴（macOS Cmd+V）。
    Paste,
}

/// Activation 成功后 Module 请求记录的 usage。
#[derive(Clone, Debug)]
pub struct UsageRecordRequest {
    pub item_key: String,
    pub action_id: ActionId,
}
