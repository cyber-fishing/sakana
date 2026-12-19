//! Rune 无头自动化 UI 与交互回归套件（零显示器依赖，Linux / macOS CI 均可执行）。

use crate::{LauncherState, WINDOW_HEIGHT, WINDOW_WIDTH, launcher_view};
use futures::future::BoxFuture;
use rune::{Env, Key, KeyEvent, Runtime};
use sakana_core::{Core, CoreConfig, ModuleRegistry, TaskSpawner};
use sakana_protocol::*;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct ManualSpawner {
    queue: Mutex<VecDeque<BoxFuture<'static, ()>>>,
}

impl ManualSpawner {
    fn pump(&self) {
        while let Some(f) = self.queue.lock().unwrap().pop_front() {
            futures::executor::block_on(f);
        }
    }
}

impl TaskSpawner for ManualSpawner {
    fn spawn(&self, fut: BoxFuture<'static, ()>) {
        self.queue.lock().unwrap().push_back(fut);
    }
}

struct MockModule {
    desc: ModuleDescriptor,
    launcher: LauncherDescriptor,
    with_preview: bool,
}

impl Module for MockModule {
    fn descriptor(&self) -> &ModuleDescriptor {
        &self.desc
    }
    fn load(&mut self, _: ModuleContext) -> Result<(), ModuleError> {
        Ok(())
    }
    fn unload(&mut self) {}
    fn settings_schema(&self) -> SettingsSchema {
        Vec::new()
    }
    fn try_apply_settings(&mut self, _: SettingsChangeSet) -> Result<(), ModuleError> {
        Ok(())
    }
}

impl LauncherModule for MockModule {
    fn launcher_descriptor(&self) -> LauncherDescriptor {
        self.launcher.clone()
    }
    fn query(&mut self, ctx: QueryContext) -> QueryFuture {
        let name = self.desc.name;
        let q = ctx.query;
        Box::pin(async move {
            Ok(QueryResponse {
                items: vec![
                    ModuleItem::new(ItemId(1), format!("{name} 第一项 {q}")),
                    ModuleItem::new(ItemId(2), format!("{name} 第二项 {q}")),
                ],
            })
        })
    }
    fn present(&self, item: &ModuleItem) -> ResultPresentation {
        let title = item.downcast_ref::<String>().cloned().unwrap_or_default();
        let mut pres = ResultPresentation::new(title.clone());
        pres.subtitle = Some(Arc::from("子标题描述"));
        pres.glyph = Some(Arc::from(if self.with_preview { "⎘" } else { "⌘" }));
        if self.with_preview {
            pres.preview = Some(ResultPreview::Text {
                content: Arc::from(format!("完整多模态预览：{title}")),
                metadata: vec![
                    (Arc::from("类型"), Arc::from("文本")),
                    (Arc::from("时间"), Arc::from("刚刚")),
                ],
            });
        }
        pres
    }
    fn actions(&self, _: &ModuleItem) -> Vec<ActionDescriptor> {
        vec![
            ActionDescriptor::primary("主动作"),
            ActionDescriptor {
                id: ActionId(1),
                label: "次级动作".into(),
                shortcut: None,
            },
        ]
    }
    fn activate(&mut self, _: &ModuleItem, action: ActionId) -> ActivationFuture {
        if action == ActionId(1) {
            return Box::pin(async {
                ModuleOutcome::open_prompt(PromptRequest {
                    title: Arc::from("设置别名"),
                    placeholder: Arc::from("输入别名"),
                    initial_value: "init".into(),
                    submit_action: ActionId(1),
                })
            });
        }
        Box::pin(async { ModuleOutcome::success(SessionDisposition::Close, None) })
    }
    fn submit_prompt(&mut self, _: &ModuleItem, _: ActionId, _: String) -> ActivationFuture {
        Box::pin(async { ModuleOutcome::keep_open_and_refresh() })
    }
}

struct MockWakeProvider;
impl WakeWidgetProvider for MockWakeProvider {
    fn id(&self) -> &str {
        "schedule"
    }
    fn snapshot(&self) -> Option<WakeWidget> {
        Some(WakeWidget {
            id: "schedule".into(),
            title: "今日日程".into(),
            items: vec![WakeWidgetItem {
                primary: "架构评审".into(),
                secondary: Some("19:00".into()),
                done: false,
            }],
        })
    }
}

fn build_state(with_wake: bool) -> (LauncherState, Arc<ManualSpawner>) {
    let spawner = Arc::new(ManualSpawner::default());
    let mut reg = ModuleRegistry::new();
    reg.register(Box::new(MockModule {
        desc: ModuleDescriptor {
            id: ModuleId::from_static("app"),
            name: "应用",
            version: "0.8.0",
        },
        launcher: LauncherDescriptor::default_module(),
        with_preview: false,
    }))
    .unwrap();
    reg.register(Box::new(MockModule {
        desc: ModuleDescriptor {
            id: ModuleId::from_static("clipboard"),
            name: "剪贴板",
            version: "0.8.0",
        },
        launcher: LauncherDescriptor::triggered("c", &["cb"]),
        with_preview: true,
    }))
    .unwrap();
    let mut core = Core::new(CoreConfig::default(), reg, spawner.clone()).unwrap();
    if with_wake {
        core.register_wake_widget(Box::new(MockWakeProvider));
    }
    core.open_session();
    let mut state = LauncherState::new(core);
    let mut rx = state.core.take_event_receiver();
    spawner.pump();
    while let Ok(ev) = rx.try_recv() {
        state.core.handle_event(ev);
    }
    state.refresh_snapshot();
    // 保留一个轻量演示测试用 rx 不被丢弃即可
    let _ = rx;
    (state, spawner)
}

#[test]
fn headless_renders_dark_and_light_modes_with_wake_widget() {
    for system_dark in [true, false] {
        let (state, _) = build_state(true);
        let mut rt = Runtime::new(
            state,
            launcher_view,
            (WINDOW_WIDTH, WINDOW_HEIGHT),
            Env {
                system_dark,
                scale: 2.0,
            },
        );
        rt.frame(0.0);
        assert!(rt.find("sakana-shell").is_some());
        assert!(rt.find("search-input").is_some());
        assert!(rt.find("wake-widgets").is_some());
        assert!(rt.find("result-row-0").is_some());
        assert!(rt.find("footer-bar").is_some());
        // 默认无预览单列布局
        assert!(rt.find("preview-pane").is_none());
    }
}

#[test]
fn headless_clipboard_modal_shows_badge_split_preview_and_action_menu() {
    let spawner = Arc::new(ManualSpawner::default());
    let mut reg = ModuleRegistry::new();
    reg.register(Box::new(MockModule {
        desc: ModuleDescriptor {
            id: ModuleId::from_static("app"),
            name: "应用",
            version: "0.8.0",
        },
        launcher: LauncherDescriptor::default_module(),
        with_preview: false,
    }))
    .unwrap();
    reg.register(Box::new(MockModule {
        desc: ModuleDescriptor {
            id: ModuleId::from_static("clipboard"),
            name: "剪贴板",
            version: "0.8.0",
        },
        launcher: LauncherDescriptor::triggered("c", &["cb"]),
        with_preview: true,
    }))
    .unwrap();
    let mut core = Core::new(CoreConfig::default(), reg, spawner.clone()).unwrap();
    let mut rx = core.take_event_receiver();
    core.open_with_input("cb ".into());
    spawner.pump();
    while let Ok(ev) = rx.try_recv() {
        core.handle_event(ev);
    }
    let mut state = LauncherState::new(core);
    state.refresh_snapshot();

    let mut rt = Runtime::new(
        state,
        launcher_view,
        (WINDOW_WIDTH, WINDOW_HEIGHT),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    rt.frame(0.0);
    assert!(rt.find("modal-badge").is_some());
    assert!(rt.find("preview-pane").is_some());
    assert!(rt.find("action-menu").is_none());

    // Tab 打开动作菜单并暴露无障碍 Dialog 角色
    rt.update(|s, tx| {
        s.handle_input_key(&KeyEvent::from(Key::Tab), tx);
    });
    rt.frame(0.1);
    assert!(rt.find("action-menu").is_some());
    let tree = rt.accessibility_tree();
    assert!(
        tree.nodes
            .iter()
            .any(|(_, n)| n.role() == rune::a11y::Role::Dialog && n.label() == Some("动作菜单"))
    );

    // 选中次级动作触发协议级 InlinePromptOverlay（聚焦独立输入框且阻断背景搜索输入）
    rt.update(|s, tx| {
        s.handle_input_key(&KeyEvent::from(Key::Down), tx);
        s.handle_input_key(&KeyEvent::from(Key::Enter), tx);
    });
    spawner.pump();
    rt.update(|s, tx| {
        while let Ok(ev) = rx.try_recv() {
            s.dispatch_core_event(ev, tx);
        }
    });
    rt.frame(0.15);
    assert!(rt.find("inline-prompt").is_some());
    assert!(rt.find("inline-prompt-input").is_some());
    assert!(!rt.state.query.focused);
    assert!(rt.state.prompt_edit.focused);
    let prompt_tree = rt.accessibility_tree();
    assert!(
        prompt_tree
            .nodes
            .iter()
            .any(|(_, n)| n.role() == rune::a11y::Role::Dialog && n.label() == Some("行内输入"))
    );

    // Esc 退出 InlinePromptOverlay 恢复 SearchInput 焦点
    rt.update(|s, tx| {
        s.handle_input_key(&KeyEvent::from(Key::Escape), tx);
    });
    rt.frame(0.18);
    assert!(rt.find("inline-prompt").is_none());
    assert!(rt.state.query.focused);

    // 打开设置页后渲染设置行，且休息态清空图标缓存
    rt.update(|s, tx| {
        s.core.open_settings();
        s.after_core_change(true, tx);
        let dummy = IconImage::new(Arc::from(vec![255u8; 16]), 2, 2);
        let _ = s.icon_cache.get_or_upload(&dummy);
        assert_eq!(s.icon_cache.len(), 1);
        s.trim_memory();
        assert_eq!(s.icon_cache.len(), 0);
    });
    rt.frame(0.2);
    assert!(rt.find("settings-view").is_some());
    assert!(rt.find("setting-row-0").is_some());
    let _opts = crate::launcher_window_options();
    let _ = PathBuf::new();
}
