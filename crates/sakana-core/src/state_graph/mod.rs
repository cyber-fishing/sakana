//! 强连通状态节点图内核（`G1`–`G5` + `S1`–`S6` 状态机访问范围限制）。
//!
//! 每个用户可见状态或子系统生命周期都建模为显式 [`NodeSpec`]，声明四要素：
//! 1. **呈现状态**（`label`、`user_visible_state`）
//! 2. **白名单操作**（`allowed_actions`，默认全拒）
//! 3. **有向边与退出清理不变量**（[`EdgeSpec`]、`on_exit`）
//! 4. **数据真源访问范围**（[`StoreOp`] 作用在 `S1`–`S6`，配合 `allowed_stores` / `forbidden_stores`）
//!
//! 所有活跃子图必须通过 **Tarjan 强连通分量校验（`scc_count == 1`）**，在编译与 CI 期
//! 消灭死锁态、孤儿浮层、IME 锁死与越权跨模态写入。

pub mod catalog;
pub mod gate;
pub mod harness;
pub mod trace;
pub mod verify;

use std::fmt;

pub use gate::{
    AccessScopeContext, G1Node, G2Node, G3Node, G4Node, G5Node, check_search_mutation,
    check_settings_write, check_store_access,
};
pub use trace::{
    DEFAULT_TRACE_CAPACITY, TransitionEntry, TransitionOutcome, TransitionRecord, TransitionTrace,
};
pub use verify::{
    GraphVerificationSummary, GraphViolation, bfs_return_distances, compute_sccs, render_mermaid,
    verify_graph,
};

/// Sakana 6 个权威数据真源（`S1`–`S6`），访问范围由当前活跃状态节点严格限定。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StoreId {
    /// `S1`: 搜索会话内存态（`SessionState`：活跃模块、输入、结果、选中项、动作菜单、generation）。
    S1Session,
    /// `S2`: 设置真源（`settings.tsv`、热键、强切英文、免打扰、模块触发词）。
    S2Settings,
    /// `S3`: 使用频率与近期排序记录（`usage.tsv`）。
    S3Usage,
    /// `S4`: 长时间多模态剪贴板库（`clipboard.sqlite` 与大图落盘媒体）。
    S4Clipboard,
    /// `S5`: 统一收藏夹真源（`favorites/pinned.toml`、`custom.toml`、`media/` 与只读浏览器书签）。
    S5Favorites,
    /// `S6`: 外部宿主边界（macOS IME 切换/恢复、`NSPasteboard` 写回、`CGEvent` Cmd+V、`open`、L0 脚本子进程）。
    S6HostSystem,
}

impl StoreId {
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::S1Session => "S1",
            Self::S2Settings => "S2",
            Self::S3Usage => "S3",
            Self::S4Clipboard => "S4",
            Self::S5Favorites => "S5",
            Self::S6HostSystem => "S6",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::S1Session => "SessionState",
            Self::S2Settings => "SettingsStore",
            Self::S3Usage => "UsageStore",
            Self::S4Clipboard => "ClipboardDb",
            Self::S5Favorites => "FavoritesStore",
            Self::S6HostSystem => "HostSystem",
        }
    }

    #[must_use]
    pub fn parse_code(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_uppercase().as_str() {
            "S1" => Some(Self::S1Session),
            "S2" => Some(Self::S2Settings),
            "S3" => Some(Self::S3Usage),
            "S4" => Some(Self::S4Clipboard),
            "S5" => Some(Self::S5Favorites),
            "S6" => Some(Self::S6HostSystem),
            _ => None,
        }
    }
}

/// 针对 [`StoreId`] 的访问类型。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StoreAccess {
    /// 只读访问，不产生变更。
    Read,
    /// 同步内存或本地原子写入。
    Write,
    /// 异步后台持久化或外部宿主副作用（启动应用、粘贴、脚本、子进程缩略图）。
    AsyncCommit,
    /// 显式删除或过期清理。
    Delete,
}

impl StoreAccess {
    #[must_use]
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::AsyncCommit => "async",
            Self::Delete => "delete",
        }
    }

    #[must_use]
    pub const fn is_mutating(self) -> bool {
        !matches!(self, Self::Read)
    }
}

/// 声明在节点或边上的单条数据真源操作。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StoreOp {
    pub access: StoreAccess,
    pub store: StoreId,
}

impl StoreOp {
    #[must_use]
    pub const fn new(access: StoreAccess, store: StoreId) -> Self {
        Self { access, store }
    }

    #[must_use]
    pub fn token(self) -> String {
        format!("{}:{}", self.access.slug(), self.store.code())
    }
}

impl fmt::Display for StoreOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.access.slug(), self.store.code())
    }
}

/// 五张正交强连通子图标识（`G1`–`G5`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SubgraphId {
    /// `G1`: 启动器表面与模态数据域边界（Hidden / SearchApp / SearchClipboard / SearchFavorites / SearchExt / Settings）。
    G1SurfaceModal,
    /// `G2`: 浮层、焦点与键盘路由仲裁（Inactive / SearchInput / ActionMenuOverlay / SettingsNav / SettingsTextEdit / HotkeyCapture）。
    G2FocusOverlay,
    /// `G3`: IME 强切英文与预编辑/僵尸提交防线（Restored / ForcedEnglish / UserSwitchedIme / ImeComposing / ImeCancelledDrain）。
    G3ImeLifecycle,
    /// `G4`: 剪贴板捕获、去重、落盘与内存回收（Idle / ChangeDetected / Capturing / ThumbSubprocess / Trimmed）。
    G4ClipboardMemory,
    /// `G5`: 零常驻 L0 扩展与异步票据防陈旧（Dormant / QueryPending / Activating / StaleDiscarded / ScriptTimedOut）。
    G5ExtAsyncTickets,
}

impl SubgraphId {
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::G1SurfaceModal => "G1",
            Self::G2FocusOverlay => "G2",
            Self::G3ImeLifecycle => "G3",
            Self::G4ClipboardMemory => "G4",
            Self::G5ExtAsyncTickets => "G5",
        }
    }
}

/// 状态节点声明（节点四要素 + 访问范围硬约束）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeSpec {
    pub id: String,
    pub label: String,
    pub user_visible_state: String,
    pub allowed_actions: Vec<String>,
    pub allowed_stores: Vec<StoreOp>,
    pub forbidden_stores: Vec<StoreOp>,
    pub on_exit: String,
    /// 为 true 时禁止任何 `Write(S1Session)` 变更（如 Hidden / Settings / ActionMenuOverlay）。
    pub blocks_search_input: bool,
    /// 为 true 时禁止任何 UI 侧 `Write(S2Settings)` 变更（如 Hidden / Search* / ActionMenuOverlay）。
    pub blocks_settings_write: bool,
}

/// 有向状态迁移边。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EdgeSpec {
    pub from: String,
    pub action: String,
    pub guard: String,
    pub to: String,
    pub store_effects: Vec<StoreOp>,
}

/// 完整的声明式子图规格。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GraphSpec {
    pub subgraph: SubgraphId,
    pub title: String,
    pub initial_node: String,
    pub nodes: Vec<NodeSpec>,
    pub edges: Vec<EdgeSpec>,
}

#[cfg(test)]
mod product_tests;
#[cfg(test)]
mod tests;
