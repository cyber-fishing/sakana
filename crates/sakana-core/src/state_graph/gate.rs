//! 运行时状态节点模型与「状态机访问范围门控」（`AccessScopeGate`）。
//!
//! 生产代码（`Core` 与 `sakana-ui::LauncherState`）直接依赖本模块，确保：
//! 1. **白名单/访问范围硬门控**：不在合法状态节点时，拒绝修改 `S1Session`、`S2Settings`、
//!    `S4Clipboard`、`S5Favorites` 并将每次允许/拒绝记录写入有界 [`TransitionTrace`]；
//! 2. **模态数据隔离**：例如 `SearchApp` 永远无法触碰 `S4Clipboard`/`S5Favorites`，
//!    `ActionMenuOverlay` 永远阻断搜索列表选择与背景点击，`Settings` 独占 UI 侧 `Write(S2)`；
//! 3. **IME 僵尸提交吞噬**：`G3Node::ImeCancelledDrain` 吸收滞后的 `Ime::Commit`。

use super::{
    StoreAccess, StoreId, StoreOp, SubgraphId, TransitionEntry, TransitionOutcome, TransitionTrace,
};

/// `G1` 运行时节点（镜像 `catalog::g1_surface_modal_spec`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum G1Node {
    Hidden,
    SearchApp,
    SearchClipboard,
    SearchFavorites,
    SearchExt,
    Settings,
}

impl G1Node {
    pub const ALL: [Self; 6] = [
        Self::Hidden,
        Self::SearchApp,
        Self::SearchClipboard,
        Self::SearchFavorites,
        Self::SearchExt,
        Self::Settings,
    ];

    #[must_use]
    pub const fn node_id(self) -> &'static str {
        match self {
            Self::Hidden => "Hidden",
            Self::SearchApp => "SearchApp",
            Self::SearchClipboard => "SearchClipboard",
            Self::SearchFavorites => "SearchFavorites",
            Self::SearchExt => "SearchExt",
            Self::Settings => "Settings",
        }
    }

    #[must_use]
    pub fn from_core_state(visible: bool, in_settings: bool, active_module: Option<&str>) -> Self {
        if !visible {
            return Self::Hidden;
        }
        if in_settings {
            return Self::Settings;
        }
        match active_module {
            Some("clipboard") => Self::SearchClipboard,
            Some("favorites") => Self::SearchFavorites,
            Some("ext") => Self::SearchExt,
            Some(_) => Self::SearchApp,
            None => Self::Hidden,
        }
    }

    #[must_use]
    pub const fn is_search(self) -> bool {
        matches!(
            self,
            Self::SearchApp | Self::SearchClipboard | Self::SearchFavorites | Self::SearchExt
        )
    }

    /// 本状态节点是否允许指定的数据真源操作（严格按状态机限制访问范围）。
    #[must_use]
    pub const fn allows_store(self, op: StoreOp) -> bool {
        use StoreAccess as A;
        use StoreId as S;
        match (self, op.access, op.store) {
            (Self::Hidden, A::Read, S::S2Settings) => true,
            (Self::Hidden, _, _) => false,

            (Self::SearchApp | Self::SearchExt, A::Read | A::Write, S::S1Session) => true,
            (Self::SearchApp | Self::SearchExt, A::Read, S::S2Settings) => true,
            (Self::SearchApp | Self::SearchExt, A::Read | A::Write, S::S3Usage) => true,
            (Self::SearchApp | Self::SearchExt, A::AsyncCommit, S::S6HostSystem) => true,
            (Self::SearchApp | Self::SearchExt, _, _) => false,

            (Self::SearchClipboard, A::Read | A::Write, S::S1Session) => true,
            (Self::SearchClipboard, A::Read, S::S2Settings) => true,
            (Self::SearchClipboard, A::Read | A::Write, S::S3Usage) => true,
            (Self::SearchClipboard, A::Read | A::Write | A::Delete, S::S4Clipboard) => true,
            (Self::SearchClipboard, A::Write | A::Delete, S::S5Favorites) => true,
            (Self::SearchClipboard, A::AsyncCommit, S::S6HostSystem) => true,
            (Self::SearchClipboard, _, _) => false,

            (Self::SearchFavorites, A::Read | A::Write, S::S1Session) => true,
            (Self::SearchFavorites, A::Read, S::S2Settings) => true,
            (Self::SearchFavorites, A::Read | A::Write, S::S3Usage) => true,
            (Self::SearchFavorites, A::Read | A::Write | A::Delete, S::S5Favorites) => true,
            (Self::SearchFavorites, A::AsyncCommit, S::S6HostSystem) => true,
            (Self::SearchFavorites, _, _) => false,

            (Self::Settings, A::Read | A::Write, S::S2Settings) => true,
            (Self::Settings, A::AsyncCommit, S::S6HostSystem) => true,
            (Self::Settings, _, _) => false,
        }
    }
}

/// `G2` 运行时节点（浮层、焦点与键盘路由仲裁）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum G2Node {
    Inactive,
    SearchInput,
    ActionMenuOverlay,
    InlinePromptOverlay,
    SettingsNav,
    SettingsTextEdit,
    HotkeyCapture,
}

impl G2Node {
    pub const ALL: [Self; 7] = [
        Self::Inactive,
        Self::SearchInput,
        Self::ActionMenuOverlay,
        Self::InlinePromptOverlay,
        Self::SettingsNav,
        Self::SettingsTextEdit,
        Self::HotkeyCapture,
    ];

    #[must_use]
    pub const fn node_id(self) -> &'static str {
        match self {
            Self::Inactive => "Inactive",
            Self::SearchInput => "SearchInput",
            Self::ActionMenuOverlay => "ActionMenuOverlay",
            Self::InlinePromptOverlay => "InlinePromptOverlay",
            Self::SettingsNav => "SettingsNav",
            Self::SettingsTextEdit => "SettingsTextEdit",
            Self::HotkeyCapture => "HotkeyCapture",
        }
    }

    /// 是否阻断主搜索输入框与结果列表的直接修改/激活。
    #[must_use]
    pub const fn blocks_search_input(self) -> bool {
        !matches!(self, Self::SearchInput)
    }

    /// 是否允许 UI 侧提交设置写入。
    #[must_use]
    pub const fn allows_settings_write(self) -> bool {
        matches!(
            self,
            Self::SettingsNav | Self::SettingsTextEdit | Self::HotkeyCapture
        )
    }

    /// 当前焦点节点是否允许点击背景结果行。
    #[must_use]
    pub const fn allows_result_row_press(self) -> bool {
        matches!(self, Self::SearchInput)
    }
}

/// `G3` 运行时节点（IME 强切英文与预编辑/僵尸提交防线）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum G3Node {
    Restored,
    ForcedEnglish,
    UserSwitchedIme,
    ImeComposing,
    ImeCancelledDrain,
}

impl G3Node {
    pub const ALL: [Self; 5] = [
        Self::Restored,
        Self::ForcedEnglish,
        Self::UserSwitchedIme,
        Self::ImeComposing,
        Self::ImeCancelledDrain,
    ];

    #[must_use]
    pub const fn node_id(self) -> &'static str {
        match self {
            Self::Restored => "Restored",
            Self::ForcedEnglish => "ForcedEnglish",
            Self::UserSwitchedIme => "UserSwitchedIme",
            Self::ImeComposing => "ImeComposing",
            Self::ImeCancelledDrain => "ImeCancelledDrain",
        }
    }

    #[must_use]
    pub const fn is_composing(self) -> bool {
        matches!(self, Self::ImeComposing)
    }

    #[must_use]
    pub const fn is_draining_stale_commit(self) -> bool {
        matches!(self, Self::ImeCancelledDrain)
    }
}

/// `G4` 运行时节点（剪贴板捕获与内存回收）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum G4Node {
    Idle,
    ChangeDetected,
    Capturing,
    ThumbSubprocess,
    Trimmed,
}

impl G4Node {
    pub const ALL: [Self; 5] = [
        Self::Idle,
        Self::ChangeDetected,
        Self::Capturing,
        Self::ThumbSubprocess,
        Self::Trimmed,
    ];

    #[must_use]
    pub const fn node_id(self) -> &'static str {
        match self {
            Self::Idle => "Idle",
            Self::ChangeDetected => "ChangeDetected",
            Self::Capturing => "Capturing",
            Self::ThumbSubprocess => "ThumbSubprocess",
            Self::Trimmed => "Trimmed",
        }
    }
}

/// `G5` 运行时节点（零常驻 L0 扩展与异步票据防陈旧）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum G5Node {
    Dormant,
    QueryPending,
    Activating,
    StaleDiscarded,
    ScriptTimedOut,
}

impl G5Node {
    pub const ALL: [Self; 5] = [
        Self::Dormant,
        Self::QueryPending,
        Self::Activating,
        Self::StaleDiscarded,
        Self::ScriptTimedOut,
    ];

    #[must_use]
    pub const fn node_id(self) -> &'static str {
        match self {
            Self::Dormant => "Dormant",
            Self::QueryPending => "QueryPending",
            Self::Activating => "Activating",
            Self::StaleDiscarded => "StaleDiscarded",
            Self::ScriptTimedOut => "ScriptTimedOut",
        }
    }
}

/// 综合访问范围上下文（由活跃的 `G1` + `G2` + `G3` 决定）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccessScopeContext {
    pub g1: G1Node,
    pub g2: G2Node,
    pub g3: G3Node,
}

/// 校验当前状态机节点是否允许修改搜索会话（`Write(S1Session)`）。
pub fn check_search_mutation(
    ctx: AccessScopeContext,
    actor: &str,
    action: &str,
    trace: Option<&mut TransitionTrace>,
) -> Result<(), &'static str> {
    let denied = if !ctx.g1.is_search() {
        Some((
            SubgraphId::G1SurfaceModal,
            ctx.g1.node_id(),
            "active surface is not a search modal",
        ))
    } else if ctx.g2.blocks_search_input() {
        Some((
            SubgraphId::G2FocusOverlay,
            ctx.g2.node_id(),
            "blocking overlay active",
        ))
    } else if ctx.g3.is_draining_stale_commit() {
        Some((
            SubgraphId::G3ImeLifecycle,
            ctx.g3.node_id(),
            "draining stale IME commit",
        ))
    } else {
        None
    };

    if let Some((subgraph, node, reason)) = denied {
        if let Some(t) = trace {
            t.record(TransitionEntry {
                subgraph,
                actor: actor.to_owned(),
                from_node: node.to_owned(),
                action: action.to_owned(),
                to_node: node.to_owned(),
                outcome: TransitionOutcome::Denied(reason.to_owned()),
                effects: Vec::new(),
            });
        }
        return Err(reason);
    }

    if let Some(t) = trace {
        t.record(TransitionEntry {
            subgraph: SubgraphId::G1SurfaceModal,
            actor: actor.to_owned(),
            from_node: ctx.g1.node_id().to_owned(),
            action: action.to_owned(),
            to_node: ctx.g1.node_id().to_owned(),
            outcome: TransitionOutcome::Allowed,
            effects: vec![StoreOp::new(StoreAccess::Write, StoreId::S1Session)],
        });
    }
    Ok(())
}

/// 校验当前状态机节点是否允许 UI 侧写入设置（`Write(S2Settings)`）。
pub fn check_settings_write(
    ctx: AccessScopeContext,
    actor: &str,
    action: &str,
    trace: Option<&mut TransitionTrace>,
) -> Result<(), &'static str> {
    let denied = if ctx.g1 != G1Node::Settings {
        Some((
            SubgraphId::G1SurfaceModal,
            ctx.g1.node_id(),
            "settings write denied outside Settings surface",
        ))
    } else if !ctx.g2.allows_settings_write() {
        Some((
            SubgraphId::G2FocusOverlay,
            ctx.g2.node_id(),
            "settings overlay not active",
        ))
    } else {
        None
    };

    if let Some((subgraph, node, reason)) = denied {
        if let Some(t) = trace {
            t.record(TransitionEntry {
                subgraph,
                actor: actor.to_owned(),
                from_node: node.to_owned(),
                action: action.to_owned(),
                to_node: node.to_owned(),
                outcome: TransitionOutcome::Denied(reason.to_owned()),
                effects: Vec::new(),
            });
        }
        return Err(reason);
    }

    if let Some(t) = trace {
        t.record(TransitionEntry {
            subgraph: SubgraphId::G1SurfaceModal,
            actor: actor.to_owned(),
            from_node: ctx.g1.node_id().to_owned(),
            action: action.to_owned(),
            to_node: ctx.g1.node_id().to_owned(),
            outcome: TransitionOutcome::Allowed,
            effects: vec![StoreOp::new(StoreAccess::Write, StoreId::S2Settings)],
        });
    }
    Ok(())
}

/// 通用存储范围校验：检验当前 `G1` 节点是否拥有指定 [`StoreOp`] 权限。
pub fn check_store_access(
    g1: G1Node,
    op: StoreOp,
    actor: &str,
    action: &str,
    trace: Option<&mut TransitionTrace>,
) -> Result<(), &'static str> {
    if g1.allows_store(op) {
        if let Some(t) = trace {
            t.record(TransitionEntry {
                subgraph: SubgraphId::G1SurfaceModal,
                actor: actor.to_owned(),
                from_node: g1.node_id().to_owned(),
                action: action.to_owned(),
                to_node: g1.node_id().to_owned(),
                outcome: TransitionOutcome::Allowed,
                effects: vec![op],
            });
        }
        Ok(())
    } else {
        let reason = "store access outside active state node scope";
        if let Some(t) = trace {
            t.record(TransitionEntry {
                subgraph: SubgraphId::G1SurfaceModal,
                actor: actor.to_owned(),
                from_node: g1.node_id().to_owned(),
                action: action.to_owned(),
                to_node: g1.node_id().to_owned(),
                outcome: TransitionOutcome::Denied(format!("{reason}: {op}")),
                effects: Vec::new(),
            });
        }
        Err(reason)
    }
}
