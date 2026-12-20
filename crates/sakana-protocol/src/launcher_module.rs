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

    /// 与搜索框共享该模块的类型过滤词，避免鼠标和键盘使用两套语法。
    fn query_filters(&self) -> &'static [QueryFilter] {
        &[]
    }

    /// 模块可将一个常用筛选直接放在启动器首页。
    fn home_filter(&self) -> Option<QueryFilter> {
        None
    }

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

#[derive(Clone, Copy, Debug)]
pub struct QueryFilter {
    pub label: &'static str,
    pub token: &'static str,
    pub aliases: &'static [&'static str],
}

impl QueryFilter {
    /// 最后一个类型词生效。未知词保留为搜索内容。
    pub fn split(filters: &[Self], input: &str) -> (Option<&'static str>, String) {
        let mut active = None;
        let mut terms = Vec::new();
        for word in input.split_whitespace() {
            if let Some(filter) = filters.iter().find(|f| {
                f.token.eq_ignore_ascii_case(word)
                    || f.aliases.iter().any(|a| a.eq_ignore_ascii_case(word))
            }) {
                active = Some(filter.token);
            } else {
                terms.push(word);
            }
        }
        (active, terms.join(" "))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::ModuleContext;
    use crate::module::{ModuleDescriptor, ModuleId};
    use crate::settings::{SettingsChangeSet, SettingsSchema};
    use std::task::{Context, Poll, Waker};

    struct DummyModule {
        desc: ModuleDescriptor,
    }

    impl Module for DummyModule {
        fn descriptor(&self) -> &ModuleDescriptor {
            &self.desc
        }
        fn load(&mut self, _ctx: ModuleContext) -> Result<(), ModuleError> {
            Ok(())
        }
        fn unload(&mut self) {}
        fn settings_schema(&self) -> SettingsSchema {
            Vec::new()
        }
        fn try_apply_settings(&mut self, _changes: SettingsChangeSet) -> Result<(), ModuleError> {
            Ok(())
        }
    }

    impl LauncherModule for DummyModule {
        fn launcher_descriptor(&self) -> LauncherDescriptor {
            LauncherDescriptor::default_module()
        }
        fn query(&mut self, _ctx: QueryContext) -> QueryFuture {
            Box::pin(async { Ok(QueryResponse { items: Vec::new() }) })
        }
        fn present(&self, _item: &ModuleItem) -> ResultPresentation {
            ResultPresentation::new("x")
        }
        fn actions(&self, _item: &ModuleItem) -> Vec<ActionDescriptor> {
            Vec::new()
        }
        fn activate(&mut self, _item: &ModuleItem, _action: ActionId) -> ActivationFuture {
            Box::pin(async { ModuleOutcome::keep_open_and_refresh() })
        }
    }

    #[test]
    fn descriptor_builders_and_default_submit_prompt() {
        let def = LauncherDescriptor::default_module();
        assert!(def.is_default && def.trigger.is_none() && !def.participate_in_global_search);

        let trig = LauncherDescriptor::triggered("f", &["b"]).with_global_search();
        assert_eq!(trig.trigger.as_deref(), Some("f"));
        assert_eq!(trig.aliases, vec!["b".to_string()]);
        assert!(!trig.is_default && trig.participate_in_global_search);

        let mut m = DummyModule {
            desc: ModuleDescriptor {
                id: ModuleId::from_static("dummy"),
                name: "Dummy",
                version: "0.1.0",
            },
        };
        let item = ModuleItem::new(crate::item::ItemId(1), ());
        let mut fut = m.submit_prompt(&item, ActionId::PRIMARY, "hi".into());
        let mut cx = Context::from_waker(Waker::noop());
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(out) => assert!(matches!(
                out.status,
                crate::outcome::OutcomeStatus::Failed(ModuleError::InvalidState(_))
            )),
            other => panic!("expected InvalidState outcome, got {other:?}"),
        }
    }
}
