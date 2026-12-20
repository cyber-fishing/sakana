use sakana_protocol::{ActionDescriptor, ActionId, ItemId, ModuleError, ModuleId, ModuleItem};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// Session 标识。跨 session 的旧结果由它保证必死——
/// generation 在每个 session 内从 0 递增即可。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SessionId(pub u64);

/// 次级动作菜单(Tab 打开):打开时对选中项快照
/// `Module::actions`(同步、廉价)，输入变化或所属条目被替换时关闭。
pub struct ActionMenuState {
    pub actions: Vec<ActionDescriptor>,
    pub selected: usize,
    /// 菜单归属的选中项标题(打开时 present 快照,UI 头部展示)。
    pub item_title: Arc<str>,
}

/// 协议级单行行内输入浮层态（如设置剪贴板/收藏夹别名，对应 `G2::InlinePromptOverlay`）。
pub struct InlinePromptState {
    pub item: ModuleItem,
    pub item_title: Arc<str>,
    pub title: Arc<str>,
    pub placeholder: Arc<str>,
    pub initial_value: String,
    pub submit_action: ActionId,
}

/// 触发一次异步激活时的 `G2` 来源节点（用于回执到达时精确记录状态图声明边）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ActivationOrigin {
    #[default]
    SearchInput,
    ActionMenuOverlay,
    InlinePromptOverlay,
}

/// SessionState。
pub struct SessionState {
    pub id: SessionId,
    /// 输入框中的可见查询。非默认模态不包含已消费的触发前缀。
    pub raw_input: String,
    pub active_module: ModuleId,
    /// session 内单调递增;输入每次变化 +1。
    pub generation: u64,
    /// 可见输入已更新，但查询仍在 UI 防抖窗口内，尚未分发给模块。
    pub query_deferred: bool,
    /// 本次 generation 参与并发查询的模块集合（非空默认搜索可包含全局混搜模块，其余仅 1 个）。
    pub query_participants: Vec<ModuleId>,
    /// 本次 generation 仍在途的模块集合。
    pub pending_query_modules: HashSet<ModuleId>,
    /// 本次 generation 各参与模块已返回的最新批次（用于确定性混排合并）。
    pub merged_batches: HashMap<ModuleId, Vec<ModuleItem>>,
    pub results: Vec<ModuleItem>,
    pub selected: Option<usize>,
    /// 用户主动移动过选择或打开了动作菜单，后续结果合并需跟随该条目。
    pub(crate) selection_explicit: bool,
    pub error: Option<ModuleError>,
    /// 当前 generation 有 query 在途、结果尚未提交。§102 要求输入
    /// 变化立即清空 results(激活安全),但视图层若把"已清空"立刻
    /// 画出来,每次击键都会把结果区闪成空态(bug 3:选中带上边缘
    /// 的逐键频闪被用户看成"分割线抖动")。视图据此位保持绘制
    /// 上一批行,直到提交到达(空结果也算提交,见 §115 增补)。
    pub results_pending: bool,
    /// Enter 后 activation 在途,期间忽略重复 Enter。
    pub activation_in_flight: bool,
    /// 本次在途激活的 `G2` 来源节点。
    pub activation_origin: ActivationOrigin,
    /// 正在激活中的条目与标题快照，用于在 `ModuleOutcome::open_prompt` 回到 Core 时打开行内输入浮层。
    pub pending_activation_item: Option<(ModuleItem, Arc<str>)>,
    /// Some 时 UI 渲染动作菜单,↑↓/Enter/Esc 路由给菜单。
    pub action_menu: Option<ActionMenuState>,
    /// Some 时 UI 渲染单行行内输入浮层，阻断搜索输入与背景列表点击。
    pub inline_prompt: Option<InlinePromptState>,
}

impl SessionState {
    pub fn new(id: SessionId, active_module: ModuleId) -> Self {
        Self {
            id,
            raw_input: String::new(),
            active_module,
            generation: 0,
            query_deferred: false,
            query_participants: Vec::new(),
            pending_query_modules: HashSet::new(),
            merged_batches: HashMap::new(),
            results: Vec::new(),
            selected: None,
            selection_explicit: false,
            error: None,
            results_pending: false,
            activation_in_flight: false,
            activation_origin: ActivationOrigin::SearchInput,
            pending_activation_item: None,
            action_menu: None,
            inline_prompt: None,
        }
    }

    pub fn selected_item(&self) -> Option<&ModuleItem> {
        self.selected.and_then(|i| self.results.get(i))
    }

    pub fn contains_item(&self, id: ItemId) -> bool {
        self.results.iter().any(|r| r.id() == id)
    }
}
