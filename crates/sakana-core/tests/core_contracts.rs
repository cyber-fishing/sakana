//! Retty 风格的核心契约测试：
//! 1. 纵向影响半径分级（Blast Radius L0–L3，无通配符穷尽 match）
//! 2. 模态路由（默认模块 / 主触发词 / 别名 / 冲突拒绝）
//! 3. 粘贴闭环（HideLauncher 必须先于 PasteToPreviousApp）
//! 4. 空态 WakeWidget 槽位（无输入采样、有输入零输出）

use futures::future::BoxFuture;
use sakana_core::{
    Core, CoreConfig, CoreEffect, CoreEvent, HostEvent, KEY_FORCE_ENGLISH, ModuleRegistry,
    TaskSpawner,
};
use sakana_protocol::*;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum BlastRadius {
    L0MemoryOnly,
    L1WindowFocus,
    L2ExternalPaste,
    L3ProcessLifecycle,
}

fn classify_effect(effect: CoreEffect) -> BlastRadius {
    // 穷尽无通配符 match：未来新增任何 CoreEffect 必须显式登记影响半径。
    match effect {
        CoreEffect::ShowLauncher | CoreEffect::HideLauncher | CoreEffect::FocusInput => {
            BlastRadius::L1WindowFocus
        }
        CoreEffect::PasteToPreviousApp => BlastRadius::L2ExternalPaste,
        CoreEffect::QuitApplication => BlastRadius::L3ProcessLifecycle,
    }
}

fn max_radius(effects: &[CoreEffect]) -> BlastRadius {
    effects
        .iter()
        .copied()
        .map(classify_effect)
        .max()
        .unwrap_or(BlastRadius::L0MemoryOnly)
}

#[derive(Default)]
struct ManualSpawner {
    queue: Mutex<VecDeque<BoxFuture<'static, ()>>>,
}

impl ManualSpawner {
    fn pump(&self) {
        while let Some(fut) = self.queue.lock().unwrap().pop_front() {
            futures::executor::block_on(fut);
        }
    }
}

impl TaskSpawner for ManualSpawner {
    fn spawn(&self, fut: BoxFuture<'static, ()>) {
        self.queue.lock().unwrap().push_back(fut);
    }
}

struct StubModule {
    desc: ModuleDescriptor,
    launcher: LauncherDescriptor,
    paste_on_activate: bool,
    refresh_on_secondary: bool,
    query_count: Arc<Mutex<usize>>,
}

impl Module for StubModule {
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

impl LauncherModule for StubModule {
    fn launcher_descriptor(&self) -> LauncherDescriptor {
        self.launcher.clone()
    }
    fn query(&mut self, ctx: QueryContext) -> QueryFuture {
        *self.query_count.lock().unwrap() += 1;
        let label = format!("{}:{}", self.desc.id, ctx.query);
        Box::pin(async move {
            Ok(QueryResponse {
                items: vec![ModuleItem::new(ItemId(1), label)],
            })
        })
    }
    fn present(&self, item: &ModuleItem) -> ResultPresentation {
        let title = item.downcast_ref::<String>().cloned().unwrap_or_default();
        ResultPresentation::new(title)
    }
    fn actions(&self, _item: &ModuleItem) -> Vec<ActionDescriptor> {
        vec![
            ActionDescriptor::primary("主动作"),
            ActionDescriptor {
                id: ActionId(1),
                label: "刷新动作".into(),
                shortcut: None,
            },
        ]
    }
    fn activate(&mut self, _item: &ModuleItem, action: ActionId) -> ActivationFuture {
        let paste = self.paste_on_activate && action == ActionId::PRIMARY;
        let refresh = self.refresh_on_secondary && action == ActionId(1);
        Box::pin(async move {
            if paste {
                ModuleOutcome::close_and_paste(None)
            } else if refresh {
                ModuleOutcome::keep_open_and_refresh()
            } else {
                ModuleOutcome::success(SessionDisposition::Close, None)
            }
        })
    }
}

struct StubWakeProvider;
impl WakeWidgetProvider for StubWakeProvider {
    fn id(&self) -> &str {
        "todo"
    }
    fn snapshot(&self) -> Option<WakeWidget> {
        Some(WakeWidget {
            id: "todo".into(),
            title: "今日待办".into(),
            items: vec![WakeWidgetItem {
                primary: "核对 macOS CI".into(),
                secondary: Some("18:30".into()),
                done: false,
            }],
        })
    }
}

fn drain_events(core: &mut Core, rx: &mut futures::channel::mpsc::UnboundedReceiver<CoreEvent>) {
    while let Ok(ev) = rx.try_recv() {
        core.handle_event(ev);
    }
}

#[test]
fn alias_routing_and_paste_order_and_refresh_contract() {
    let spawner = Arc::new(ManualSpawner::default());
    let clip_queries = Arc::new(Mutex::new(0usize));

    let mut reg = ModuleRegistry::new();
    reg.register(Box::new(StubModule {
        desc: ModuleDescriptor {
            id: ModuleId::from_static("app"),
            name: "应用",
            version: "0.8.0",
        },
        launcher: LauncherDescriptor::default_module(),
        paste_on_activate: false,
        refresh_on_secondary: false,
        query_count: Arc::new(Mutex::new(0)),
    }))
    .unwrap();
    reg.register(Box::new(StubModule {
        desc: ModuleDescriptor {
            id: ModuleId::from_static("clipboard"),
            name: "剪贴板",
            version: "0.8.0",
        },
        launcher: LauncherDescriptor::triggered("c", &["cb"]),
        paste_on_activate: true,
        refresh_on_secondary: true,
        query_count: Arc::clone(&clip_queries),
    }))
    .unwrap();

    let mut core = Core::new(CoreConfig::default(), reg, spawner.clone()).unwrap();
    core.register_wake_widget(Box::new(StubWakeProvider));
    let mut rx = core.take_event_receiver();

    // 默认开启强切英文
    assert!(core.force_english());
    core.apply_setting(KEY_FORCE_ENGLISH, SettingValue::Bool(false))
        .unwrap();
    assert!(!core.force_english());

    // 空输入态应采样 WakeWidget，且影响半径不超过 L1
    core.open_session();
    let effects = core.take_effects();
    assert!(max_radius(&effects) <= BlastRadius::L1WindowFocus);
    assert_eq!(core.wake_widgets().len(), 1);
    assert!(core.active_modal_badge().is_none());

    // 别名 `cb ` 路由到剪贴板，且有输入时 WakeWidget 不展示
    core.input_changed("cb hello".into());
    assert!(core.wake_widgets().is_empty());
    assert_eq!(core.active_modal_badge().as_deref(), Some("剪贴板"));
    spawner.pump();
    drain_events(&mut core, &mut rx);
    assert_eq!(*clip_queries.lock().unwrap(), 1);

    // 次级动作 KeepOpen + refresh_query 应留在当前会话并触发一次新查询（L0 影响半径）
    core.open_action_menu();
    core.action_menu_select_next();
    core.activate_action_menu_selection();
    spawner.pump();
    drain_events(&mut core, &mut rx);
    let effects = core.take_effects();
    assert_eq!(max_radius(&effects), BlastRadius::L0MemoryOnly);
    assert!(core.is_visible());
    assert_eq!(*clip_queries.lock().unwrap(), 2);

    // 主动作 Paste 必须严格产出 [HideLauncher, PasteToPreviousApp]
    core.activate_selected();
    spawner.pump();
    drain_events(&mut core, &mut rx);
    let effects = core.take_effects();
    assert_eq!(
        effects,
        vec![CoreEffect::HideLauncher, CoreEffect::PasteToPreviousApp]
    );
    assert_eq!(max_radius(&effects), BlastRadius::L2ExternalPaste);
    assert!(!core.is_visible());

    // HostEvent::OpenWithInput 直达剪贴板模态
    core.handle_event(CoreEvent::Host(HostEvent::OpenWithInput("c ".into())));
    assert_eq!(core.active_modal_badge().as_deref(), Some("剪贴板"));
}

#[test]
fn alias_conflict_rejected_at_registration() {
    let mut reg = ModuleRegistry::new();
    reg.register(Box::new(StubModule {
        desc: ModuleDescriptor {
            id: ModuleId::from_static("clipboard"),
            name: "剪贴板",
            version: "0.8.0",
        },
        launcher: LauncherDescriptor::triggered("c", &["cb"]),
        paste_on_activate: false,
        refresh_on_secondary: false,
        query_count: Arc::new(Mutex::new(0)),
    }))
    .unwrap();
    let err = reg.register(Box::new(StubModule {
        desc: ModuleDescriptor {
            id: ModuleId::from_static("other"),
            name: "其他",
            version: "0.8.0",
        },
        launcher: LauncherDescriptor::triggered("cb", &[]),
        paste_on_activate: false,
        refresh_on_secondary: false,
        query_count: Arc::new(Mutex::new(0)),
    }));
    assert!(err.is_err());
}

struct SwitchStubModule {
    desc: ModuleDescriptor,
    launcher: LauncherDescriptor,
    target: ModuleId,
    initial_query: String,
}

impl Module for SwitchStubModule {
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

impl LauncherModule for SwitchStubModule {
    fn launcher_descriptor(&self) -> LauncherDescriptor {
        self.launcher.clone()
    }
    fn query(&mut self, ctx: QueryContext) -> QueryFuture {
        let q = ctx.query;
        Box::pin(async move {
            Ok(QueryResponse {
                items: vec![ModuleItem::new(ItemId(42), format!("switch:{q}"))],
            })
        })
    }
    fn present(&self, item: &ModuleItem) -> ResultPresentation {
        ResultPresentation::new(item.downcast_ref::<String>().cloned().unwrap_or_default())
    }
    fn actions(&self, _item: &ModuleItem) -> Vec<ActionDescriptor> {
        vec![ActionDescriptor::primary("打开")]
    }
    fn activate(&mut self, _item: &ModuleItem, _action: ActionId) -> ActivationFuture {
        let target = self.target.clone();
        let initial_query = self.initial_query.clone();
        Box::pin(async move { ModuleOutcome::switch_to_module(target, initial_query) })
    }
}

#[test]
fn module_hotkey_toggle_dnd_and_switch_module_outcome() {
    let spawner = Arc::new(ManualSpawner::default());
    let clip_queries = Arc::new(Mutex::new(0usize));
    let fullscreen = Arc::new(Mutex::new(true));
    let fs_probe = Arc::clone(&fullscreen);

    let mut reg = ModuleRegistry::new();
    reg.register(Box::new(SwitchStubModule {
        desc: ModuleDescriptor {
            id: ModuleId::from_static("app"),
            name: "应用",
            version: "0.8.0",
        },
        launcher: LauncherDescriptor::default_module(),
        target: ModuleId::from_static("clipboard"),
        initial_query: "@img ".into(),
    }))
    .unwrap();
    reg.register(Box::new(StubModule {
        desc: ModuleDescriptor {
            id: ModuleId::from_static("clipboard"),
            name: "剪贴板",
            version: "0.8.0",
        },
        launcher: LauncherDescriptor::triggered("c", &["cb", "jtb", "剪贴板"]),
        paste_on_activate: false,
        refresh_on_secondary: false,
        query_count: Arc::clone(&clip_queries),
    }))
    .unwrap();

    let cfg = CoreConfig {
        fullscreen_probe: Some(Box::new(move || *fs_probe.lock().unwrap())),
        ..CoreConfig::default()
    };
    let mut core = Core::new(cfg, reg, spawner.clone()).unwrap();
    let mut rx = core.take_event_receiver();

    // 1. 全屏免打扰开启时，隐藏态按模块热键必须被静默拦住
    core.apply_setting(sakana_core::KEY_DND_MODE, SettingValue::Bool(true))
        .unwrap();
    core.module_hotkey_pressed(ModuleId::from_static("clipboard"));
    assert!(!core.is_visible());
    assert!(core.take_effects().is_empty());

    // 2. 退出全屏后按热键直接进入剪贴板，再按一次 Toggle 隐藏
    *fullscreen.lock().unwrap() = false;
    core.module_hotkey_pressed(ModuleId::from_static("clipboard"));
    assert!(core.is_visible());
    assert_eq!(core.active_modal_badge().as_deref(), Some("剪贴板"));
    assert_eq!(
        core.take_effects(),
        vec![CoreEffect::ShowLauncher, CoreEffect::FocusInput]
    );
    spawner.pump();
    drain_events(&mut core, &mut rx);
    assert_eq!(*clip_queries.lock().unwrap(), 1);

    // 未聚焦时按同一热键应重新聚焦而非关闭
    core.apply_setting(
        sakana_core::KEY_HIDE_ON_FOCUS_LOSS,
        SettingValue::Bool(false),
    )
    .unwrap();
    core.focus_lost();
    core.module_hotkey_pressed(ModuleId::from_static("clipboard"));
    assert!(core.is_visible());
    assert_eq!(core.take_effects(), vec![CoreEffect::FocusInput]);

    // 聚焦态再按一次同一热键应关闭启动器
    core.module_hotkey_pressed(ModuleId::from_static("clipboard"));
    assert!(!core.is_visible());
    assert_eq!(core.take_effects(), vec![CoreEffect::HideLauncher]);

    // 3. 在设置页或默认应用搜索态按剪贴板热键，应切换至剪贴板
    core.open_settings();
    core.take_effects();
    core.module_hotkey_pressed(ModuleId::from_static("clipboard"));
    assert!(core.is_visible());
    assert!(!core.in_settings());
    assert_eq!(core.active_modal_badge().as_deref(), Some("剪贴板"));
    core.close_session();
    core.take_effects();

    // 4. 默认模态中激活返回 ModuleOutcome::switch_to_module 的条目，平滑切入目标模态并预填查询
    core.open_session();
    spawner.pump();
    drain_events(&mut core, &mut rx);
    core.take_effects();

    core.activate_selected();
    spawner.pump();
    drain_events(&mut core, &mut rx);
    assert!(core.is_visible());
    assert_eq!(core.active_modal_badge().as_deref(), Some("剪贴板"));
    assert_eq!(core.session().unwrap().raw_input, "@img ");
    spawner.pump();
    drain_events(&mut core, &mut rx);
}
