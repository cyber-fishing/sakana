use crate::action::{ActionDescriptor, ActionId};
use crate::error::ModuleError;
use crate::item::ModuleItem;
use crate::module::Module;
use crate::outcome::ModuleOutcome;
use crate::presentation::ResultPresentation;
use std::future::Future;
use std::pin::Pin;

/// LauncherModule —— 能参与 Launcher 输入交互的 Module。
pub trait LauncherModule: Module {
    fn launcher_descriptor(&self) -> LauncherDescriptor;

    fn query(&mut self, ctx: QueryContext) -> QueryFuture;

    fn present(&self, item: &ModuleItem) -> ResultPresentation;

    fn actions(&self, item: &ModuleItem) -> Vec<ActionDescriptor>;

    fn activate(&mut self, item: &ModuleItem, action: ActionId) -> ActivationFuture;

    /// 提交行内单行输入浮层的值（仅对声明返回 `ModuleOutcome::open_prompt` 的模块生效）。
    fn submit_prompt(
        &mut self,
        _item: &ModuleItem,
        _action: ActionId,
        _text: String,
    ) -> ActivationFuture {
        Box::pin(async {
            ModuleOutcome::failed(ModuleError::InvalidState(
                "当前模块不支持行内输入提交".into(),
            ))
        })
    }
}

#[derive(Clone, Debug)]
pub struct LauncherDescriptor {
    /// 主触发词；`None` 表示无前缀默认模态。
    pub trigger: Option<String>,
    /// 附加触发别名（例如剪贴板主触发 `c`，别名 `cb`；收藏夹主触发 `f`，别名 `b`）。
    pub aliases: Vec<String>,
    pub is_default: bool,
    /// 为 true 时，无触发词的非空默认搜索也会并发查询本模块并按 `ModuleItem::score()` 与默认模块混排。
    pub participate_in_global_search: bool,
}

impl LauncherDescriptor {
    pub fn default_module() -> Self {
        Self {
            trigger: None,
            aliases: Vec::new(),
            is_default: true,
            participate_in_global_search: false,
        }
    }

    pub fn triggered(trigger: impl Into<String>, aliases: &[&str]) -> Self {
        Self {
            trigger: Some(trigger.into()),
            aliases: aliases.iter().map(|s| (*s).to_string()).collect(),
            is_default: false,
            participate_in_global_search: false,
        }
    }

    /// 声明该触发式模块同时参与无前缀全局混搜（如统一收藏夹与 Chrome 书签）。
    pub fn with_global_search(mut self) -> Self {
        self.participate_in_global_search = true;
        self
    }
}

#[derive(Clone, Debug)]
pub struct QueryContext {
    pub query: String,
    pub result_limit: usize,
}

/// Module 只回答「结果是什么」；有效性判定全部在 Core 侧。
#[derive(Debug)]
pub struct QueryResponse {
    pub items: Vec<ModuleItem>,
}

pub type QueryFuture = Pin<Box<dyn Future<Output = QueryResult> + Send>>;

pub type QueryResult = Result<QueryResponse, ModuleError>;

pub type ActivationFuture = Pin<Box<dyn Future<Output = ModuleOutcome> + Send>>;
