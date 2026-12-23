//! Rune 无头自动化 UI 与交互回归套件（零显示器依赖，Linux / macOS CI 均可执行）。

use crate::{LauncherState, QUERY_DEBOUNCE, WINDOW_HEIGHT, WINDOW_WIDTH, launcher_view};
use futures::future::BoxFuture;
use rune::{App, AppSpec, Env, Key, KeyEvent, Runtime};
use sakana_core::{Core, CoreConfig, KEY_QUERY_DEBOUNCE_MS, ModuleRegistry, TaskSpawner};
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
    fn home_filter(&self) -> Option<QueryFilter> {
        (self.desc.id.as_str() == "favorites").then_some(QueryFilter {
            label: "浏览器书签",
            token: "@bm",
            aliases: &[],
        })
    }

    fn query_filters(&self) -> &'static [QueryFilter] {
        if !self.with_preview {
            return &[];
        }
        &[
            QueryFilter {
                label: "文本",
                token: "@text",
                aliases: &["@t"],
            },
            QueryFilter {
                label: "链接",
                token: "@link",
                aliases: &["@l"],
            },
            QueryFilter {
                label: "图片",
                token: "@img",
                aliases: &["@i"],
            },
            QueryFilter {
                label: "文件",
                token: "@file",
                aliases: &["@f"],
            },
        ]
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
        if let Some(sample) = item.downcast_ref::<ResultPresentation>() {
            return sample.clone();
        }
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
            ActionDescriptor::primary(if self.with_preview {
                "粘贴到上个应用"
            } else {
                "打开"
            }),
            ActionDescriptor {
                id: ActionId(1),
                label: "设置别名".into(),
                shortcut: Some(Shortcut::cmd(sakana_protocol::Key::Char('e'))),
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
    for (id, name, trigger) in [("favorites", "收藏夹", "f"), ("ext", "扩展", "x")] {
        reg.register(Box::new(MockModule {
            desc: ModuleDescriptor {
                id: ModuleId::from_static(id),
                name,
                version: "0.8.0",
            },
            launcher: LauncherDescriptor::triggered(trigger, &[]),
            with_preview: false,
        }))
        .unwrap();
    }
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
fn header_buttons_keep_search_context_and_ime_commit_replaces_selection() {
    let (state, _) = build_state(false);
    let mut rt = Runtime::new(
        state,
        launcher_view,
        (WINDOW_WIDTH, WINDOW_HEIGHT),
        Env {
            system_dark: false,
            scale: 2.0,
        },
    );
    rt.frame(0.0);
    assert!(rt.find("scope-favorites").is_some());
    assert!(rt.find("scope-ext").is_some());
    rt.click("scope-clipboard");
    rt.frame(0.01);
    assert!(rt.find("filter-all").is_some());
    rt.update(|s, tx| s.replace_query("项目 @i 草稿".into(), tx));
    rt.frame(0.02);
    rt.click("filter-@link");
    rt.frame(0.03);
    assert_eq!(rt.state.query.text, "@link 项目 草稿");
    rt.click("filter-all");
    rt.frame(0.04);
    assert_eq!(rt.state.query.text, "项目 草稿");
    rt.click("clear-query");
    rt.frame(0.05);
    assert_eq!(rt.state.query.text, "");
    assert!(rt.find("modal-badge").is_some());
    rt.click("modal-badge");
    rt.frame(0.06);
    assert!(rt.find("scope-clipboard").is_some());
    rt.update(|s, tx| {
        s.query = rune::TextEdit::new("ab拼cd");
        s.query.set_selection(2, 5);
        assert!(s.handle_ime(&rune::Ime::Commit("中".into()), tx));
        assert_eq!(s.query.text, "ab中cd");
        s.query.focused = false;
        assert!(s.handle_input_key(&KeyEvent::from(Key::Backspace), tx));
        assert_eq!(s.query.text, "abcd");
    });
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

    // 多行文本和长路径只在右侧预览中滚动，不能挤走底栏。
    for preview in [
        ResultPreview::Text {
            content: "长文本与 Unicode 🙂\n".repeat(300).into(),
            metadata: vec![("来源应用".into(), "示例应用".repeat(20).into())],
        },
        ResultPreview::FileList {
            paths: (0..75)
                .map(|idx| format!("/workspace/{}/{idx}.txt", "长目录".repeat(30)).into())
                .collect(),
            metadata: vec![("数量".into(), "75 项".into())],
        },
    ] {
        rt.update(|s, _| {
            s.rows[0].preview = Some(preview);
            s.rows[0].title = "长标题".repeat(100).into();
        });
        rt.frame(0.5);
        assert!(rt.find("preview-scroll").is_some());
        assert!(rt.find("footer-primary").unwrap().1 < WINDOW_HEIGHT);
        let issues =
            crate::layout_audit::layout_violations(&rt.elements(), (WINDOW_WIDTH, WINDOW_HEIGHT));
        assert!(issues.is_empty(), "{issues:?}");
    }

    // 点击背景只关闭菜单，不触发下层的粘贴动作。
    rt.click("footer-actions");
    rt.frame(0.01);
    assert!(rt.find("action-menu").is_some());
    rt.pointer_down(20.0, 90.0);
    rt.pointer_up(20.0, 90.0);
    rt.frame(0.02);
    assert!(rt.find("action-menu").is_none());
    assert!(rt.state.query.focused);
    assert!(!rt.state.core.session().unwrap().activation_in_flight);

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
    let _sw_opts = crate::settings_window_options();
    let _ = PathBuf::new();
}

#[test]
fn headless_trigger_space_latches_modality_through_arbitrary_input_and_deletion() {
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
    reg.register(Box::new(MockModule {
        desc: ModuleDescriptor {
            id: ModuleId::from_static("favorites"),
            name: "收藏夹",
            version: "0.8.0",
        },
        launcher: LauncherDescriptor::triggered("f", &["b"]),
        with_preview: false,
    }))
    .unwrap();
    let mut core = Core::new(CoreConfig::default(), reg, spawner.clone()).unwrap();
    core.open_session();
    let mut rx = core.take_event_receiver();
    let mut rt = App::new(AppSpec {
        poll: Some(|s: &mut LauncherState, _dt, tx| s.poll_ui(tx)),
        on_key: Some(|s: &mut LauncherState, ev, tx| s.handle_input_key(ev, tx)),
        ..AppSpec::without_init(
            "sakana-latched-modality-test",
            (WINDOW_WIDTH, WINDOW_HEIGHT),
            launcher_view,
        )
    })
    .with_state(LauncherState::new(core))
    .headless_runtime(
        (WINDOW_WIDTH, WINDOW_HEIGHT),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    rt.frame(0.0);

    // 裸 c 仍是应用查询；只有后续 Space 才确认模态并消费整个前缀。
    rt.key(KeyEvent::from(Key::Text("c".into())));
    rt.frame(0.01);
    assert_eq!(rt.state.query.text, "c");
    assert_eq!(
        rt.state.core.session().unwrap().active_module.as_str(),
        "app"
    );
    rt.key(KeyEvent::from(Key::Text(" ".into())));
    rt.frame(0.02);
    assert_eq!(rt.state.query.text, "");
    assert_eq!(
        rt.state.core.session().unwrap().active_module.as_str(),
        "clipboard"
    );
    assert_eq!(rt.state.modal_badge.as_deref(), Some("剪贴板"));

    // 模态内的另一个触发词只是普通文本，模块收到的查询与可见结果保持一致。
    for ch in "hello f ".chars() {
        rt.key(KeyEvent::from(Key::Text(ch.to_string())));
        rt.frame(0.03);
        assert_eq!(
            rt.state.core.session().unwrap().active_module.as_str(),
            "clipboard",
            "输入 {ch:?} 后意外退出剪贴板模态"
        );
    }
    rt.frame(0.09);
    spawner.pump();
    rt.update(|s, tx| {
        while let Ok(ev) = rx.try_recv() {
            s.dispatch_core_event(ev, tx);
        }
    });
    rt.frame(0.04);
    assert_eq!(rt.state.query.text, "hello f ");
    assert!(rt.find("modal-badge").is_some());
    assert_eq!(rt.state.rows[0].title.as_ref(), "剪贴板 第一项 hello f ");

    // 逐字删空以及空输入上的额外 Backspace 都不得隐式退出模态。
    for _ in 0.."hello f ".chars().count() + 1 {
        rt.key(KeyEvent::from(Key::Backspace));
        rt.frame(0.05);
        assert_eq!(
            rt.state.core.session().unwrap().active_module.as_str(),
            "clipboard"
        );
    }
    rt.frame(0.09);
    spawner.pump();
    rt.update(|s, tx| {
        while let Ok(ev) = rx.try_recv() {
            s.dispatch_core_event(ev, tx);
        }
    });
    rt.frame(0.06);
    assert_eq!(rt.state.query.text, "");
    assert_eq!(rt.state.rows[0].title.as_ref(), "剪贴板 第一项 ");

    // Esc 是唯一键盘模态退出路径：第一次回应用，第二次才关闭 Launcher。
    rt.key(KeyEvent::from(Key::Escape));
    rt.frame(0.07);
    assert_eq!(
        rt.state.core.session().unwrap().active_module.as_str(),
        "app"
    );
    assert_eq!(rt.state.query.text, "");
    assert!(rt.state.modal_badge.is_none());
    rt.key(KeyEvent::from(Key::Escape));
    rt.frame(0.08);
    assert!(!rt.state.core.is_visible());
}

#[test]
fn headless_typing_debounces_query_dispatch_without_flickering_rows() {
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
    let mut core = Core::new(CoreConfig::default(), reg, spawner.clone()).unwrap();
    core.open_session();
    let mut rx = core.take_event_receiver();
    let mut rt = App::new(AppSpec {
        poll: Some(|s: &mut LauncherState, _dt, tx| s.poll_ui(tx)),
        on_key: Some(|s: &mut LauncherState, ev, tx| s.handle_input_key(ev, tx)),
        ..AppSpec::without_init(
            "sakana-debounce-test",
            (WINDOW_WIDTH, WINDOW_HEIGHT),
            launcher_view,
        )
    })
    .with_state(LauncherState::new(core))
    .headless_runtime(
        (WINDOW_WIDTH, WINDOW_HEIGHT),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    spawner.pump();
    rt.update(|s, tx| {
        while let Ok(ev) = rx.try_recv() {
            s.dispatch_core_event(ev, tx);
        }
    });
    rt.frame(0.0);
    assert_eq!(rt.state.rows.len(), 2);
    assert_eq!(spawner.queue.lock().unwrap().len(), 0);

    for ch in "notes".chars() {
        rt.key(KeyEvent::from(Key::Text(ch.to_string())));
        rt.frame(0.01);
        assert!(rt.state.core.has_deferred_query());
        assert_eq!(spawner.queue.lock().unwrap().len(), 0);
        assert_eq!(rt.state.rows[0].title.as_ref(), "应用 第一项 ");
    }
    assert_eq!(rt.state.query.text, "notes");
    assert_eq!(rt.state.core.session().unwrap().raw_input, "notes");

    // 最后一键后 40ms 仍未发射；越过 80ms 只发射最终的 notes。
    rt.frame(0.04);
    assert_eq!(spawner.queue.lock().unwrap().len(), 0);
    rt.frame(QUERY_DEBOUNCE.as_secs_f64() - 0.04 + 0.001);
    assert!(!rt.state.core.has_deferred_query());
    assert_eq!(spawner.queue.lock().unwrap().len(), 1);
    spawner.pump();
    rt.update(|s, tx| {
        while let Ok(ev) = rx.try_recv() {
            s.dispatch_core_event(ev, tx);
        }
    });
    rt.frame(0.0);
    assert_eq!(rt.state.rows[0].title.as_ref(), "应用 第一项 notes");

    // 同一设置可切换为立即查询：按键后无需推进防抖时钟便已入队。
    rt.update(|s, _tx| {
        s.core
            .apply_setting(KEY_QUERY_DEBOUNCE_MS, SettingValue::Integer(0))
            .unwrap();
    });
    rt.key(KeyEvent::from(Key::Text("!".into())));
    rt.frame(0.0);
    assert!(!rt.state.core.has_deferred_query());
    assert_eq!(spawner.queue.lock().unwrap().len(), 1);
    spawner.pump();
    rt.update(|s, tx| {
        while let Ok(ev) = rx.try_recv() {
            s.dispatch_core_event(ev, tx);
        }
    });

    // 延迟也读取当前设置，而不是写死 80ms。
    rt.update(|s, _tx| {
        s.core
            .apply_setting(KEY_QUERY_DEBOUNCE_MS, SettingValue::Integer(120))
            .unwrap();
    });
    rt.key(KeyEvent::from(Key::Text("?".into())));
    rt.frame(0.0);
    rt.frame(0.08);
    assert!(rt.state.core.has_deferred_query());
    assert_eq!(spawner.queue.lock().unwrap().len(), 0);
    rt.frame(0.041);
    assert!(!rt.state.core.has_deferred_query());
    assert_eq!(spawner.queue.lock().unwrap().len(), 1);
}

const CLIP_PRIMARY_OPTS: &[SettingOption] = &[
    SettingOption {
        value: "paste",
        label: "粘贴到上个应用",
    },
    SettingOption {
        value: "copy",
        label: "仅复制到剪贴板",
    },
];

fn sample_settings_model() -> sakana_core::SettingsModel {
    sakana_core::SettingsModel {
        rows: vec![
            sakana_core::SettingsRow {
                key: Arc::from(sakana_core::KEY_LOG_FILE),
                label: Arc::from("诊断日志"),
                description: Some(Arc::from("打开诊断日志文件")),
                kind: SettingKind::Path,
                value: SettingValue::Path(PathBuf::from("/tmp/sakana.log")),
            },
            sakana_core::SettingsRow {
                key: Arc::from(sakana_core::KEY_HOTKEY),
                label: Arc::from("全局热键"),
                description: Some(Arc::from("唤起或隐藏启动器")),
                kind: SettingKind::Hotkey,
                value: SettingValue::Hotkey(Hotkey::default()),
            },
            sakana_core::SettingsRow {
                key: Arc::from(sakana_core::KEY_QUERY_DEBOUNCE_MS),
                label: Arc::from("查询响应延迟"),
                description: Some(Arc::from("停止输入多久后开始搜索。设为 0 可以立即搜索。")),
                kind: SettingKind::Integer {
                    min: 0,
                    max: 500,
                    step: 10,
                    unit: "ms",
                },
                value: SettingValue::Integer(80),
            },
            sakana_core::SettingsRow {
                key: Arc::from(sakana_core::KEY_RESULT_LIMIT),
                label: Arc::from("每次结果上限"),
                description: Some(Arc::from("单模块单次查询结果预算")),
                kind: SettingKind::Integer {
                    min: 5,
                    max: 100,
                    step: 5,
                    unit: "条",
                },
                value: SettingValue::Integer(20),
            },
            sakana_core::SettingsRow {
                key: Arc::from(sakana_core::KEY_FORCE_ENGLISH),
                label: Arc::from("唤起时切换到英文输入法"),
                description: Some(Arc::from("隐藏窗口后恢复原输入法。搜索时仍可手动切换。")),
                kind: SettingKind::Bool,
                value: SettingValue::Bool(true),
            },
            sakana_core::SettingsRow {
                key: Arc::from(sakana_core::KEY_HIDE_ON_FOCUS_LOSS),
                label: Arc::from("切换应用时隐藏"),
                description: Some("关闭后，点击其他窗口时保留搜索框。".into()),
                kind: SettingKind::Bool,
                value: SettingValue::Bool(true),
            },
            sakana_core::SettingsRow {
                key: Arc::from(sakana_core::KEY_START_ON_BOOT),
                label: Arc::from("开机自启"),
                description: None,
                kind: SettingKind::Bool,
                value: SettingValue::Bool(false),
            },
            sakana_core::SettingsRow {
                key: Arc::from(sakana_core::KEY_AUTO_UPDATE_CHECK),
                label: Arc::from("自动检查更新"),
                description: Some(Arc::from("每天检查，确认后安装")),
                kind: SettingKind::Bool,
                value: SettingValue::Bool(true),
            },
            sakana_core::SettingsRow {
                key: Arc::from(sakana_core::KEY_DND_MODE),
                label: Arc::from("全屏时免打扰"),
                description: Some("全屏时暂停主快捷键。仍可从菜单栏打开。".into()),
                kind: SettingKind::Bool,
                value: SettingValue::Bool(true),
            },
            sakana_core::SettingsRow {
                key: Arc::from("module.app.extra_dirs"),
                label: Arc::from("额外应用扫描目录"),
                description: Some(Arc::from("冒号分隔目录")),
                kind: SettingKind::String,
                value: SettingValue::String(String::new()),
            },
            sakana_core::SettingsRow {
                key: Arc::from("module.clipboard.trigger"),
                label: Arc::from("剪贴板 · 触发词"),
                description: Some("在主搜索框输入触发词进入。".into()),
                kind: SettingKind::String,
                value: SettingValue::String("c".into()),
            },
            sakana_core::SettingsRow {
                key: Arc::from("module.clipboard.hotkey"),
                label: Arc::from("剪贴板 · 全局直达热键"),
                description: Some(Arc::from("一键直达剪贴板历史")),
                kind: SettingKind::Hotkey,
                value: SettingValue::Hotkey("alt+shift+v".parse().unwrap()),
            },
            sakana_core::SettingsRow {
                key: Arc::from("module.clipboard.primary_action"),
                label: Arc::from("剪贴板 · 回车默认动作"),
                description: Some(Arc::from("按 ⇧⌘↵ 可临时使用另一个动作。")),
                kind: SettingKind::Enum(CLIP_PRIMARY_OPTS),
                value: SettingValue::Enum("paste".into()),
            },
            sakana_core::SettingsRow {
                key: Arc::from("module.clipboard.text_retention_days"),
                label: Arc::from("文本保留天数"),
                description: None,
                kind: SettingKind::Integer {
                    min: 1,
                    max: 365,
                    step: 1,
                    unit: "天",
                },
                value: SettingValue::Integer(30),
            },
            sakana_core::SettingsRow {
                key: Arc::from("module.favorites.hotkey"),
                label: Arc::from("收藏夹 · 全局直达热键"),
                description: Some("从任意应用直接搜索收藏和浏览器书签。".into()),
                kind: SettingKind::Hotkey,
                value: SettingValue::Hotkey("alt+shift+f".parse().unwrap()),
            },
            sakana_core::SettingsRow {
                key: Arc::from("module.favorites.extra_dirs"),
                label: Arc::from("额外书签来源"),
                description: None,
                kind: SettingKind::String,
                value: SettingValue::String("~/chrome-extra".into()),
            },
            sakana_core::SettingsRow {
                key: Arc::from("module.ext.dir"),
                label: Arc::from("扩展目录"),
                description: None,
                kind: SettingKind::Path,
                value: SettingValue::Path("~/Library/Application Support/sakana/extensions".into()),
            },
            sakana_core::SettingsRow {
                key: Arc::from("module.ext.trigger"),
                label: Arc::from("扩展 · 触发词"),
                description: None,
                kind: SettingKind::String,
                value: SettingValue::String("x".into()),
            },
        ],
        selected: 0,
        error: None,
        restart_required: false,
    }
}

fn sample_diagnostics(is_macos: bool) -> crate::SettingsDiagnostics {
    crate::SettingsDiagnostics {
        is_macos,
        ax_trusted: false,
        fda_granted: false,
        app_count: 68,
        clipboard_total: 120,
        clipboard_favorites: 8,
        clipboard_bytes: 2 * 1024 * 1024,
        pinned_count: 3,
        custom_favorites: vec![crate::CustomFavoriteItemView {
            title: "GitHub".into(),
            kind: crate::CustomFavKind::Url,
            target: "https://github.com".into(),
            alias: Some("gh".into()),
        }],
        browser_bookmark_count: 42,
        browser_sources: vec![
            crate::BrowserSourceInfo {
                browser_name: "Chrome".into(),
                profile: "Default".into(),
                count: 42,
                permission_denied: false,
                parse_error: false,
            },
            crate::BrowserSourceInfo {
                browser_name: "Safari".into(),
                profile: "Default".into(),
                count: 0,
                permission_denied: true,
                parse_error: false,
            },
            crate::BrowserSourceInfo {
                browser_name: "Edge".into(),
                profile: "Broken".into(),
                count: 0,
                permission_denied: false,
                parse_error: true,
            },
            crate::BrowserSourceInfo {
                browser_name: "Arc".into(),
                profile: "Sidebar".into(),
                count: 0,
                permission_denied: false,
                parse_error: false,
            },
        ],
        ext_count: 2,
        ext_dir: "/tmp/sakana/extensions".into(),
    }
}

fn click_key_sw(rt: &mut Runtime<crate::SettingsWindowState>, key: &str) {
    rt.update(|_, tx| {
        tx.scroll_into_view(key);
    });
    rt.frame(0.01);
    let (cx, cy) = rt
        .find(key)
        .unwrap_or_else(|| panic!("expected key `{key}` in settings window"));
    assert!(
        cx.is_finite() && cy.is_finite() && cx >= 0.0 && cy >= 0.0,
        "invalid center for `{key}`: ({cx}, {cy})"
    );
    rt.click(key);
}

#[test]
fn headless_onboarding_wizard_walks_all_four_steps_and_completes() {
    let actions: Arc<Mutex<Vec<crate::SettingsAction>>> = Arc::new(Mutex::new(Vec::new()));

    for dark in [true, false] {
        let model = sample_settings_model();
        let diag = sample_diagnostics(dark);
        let mut state = crate::SettingsWindowState::new(
            crate::SettingsWindowMode::Onboarding(crate::OnboardingStep::WelcomePermissions),
            model.clone(),
            diag.clone(),
        );
        let log = Arc::clone(&actions);
        let cur_model = Arc::new(Mutex::new(model));
        let cur_diag = Arc::new(Mutex::new(diag));
        state.set_action_handler(Box::new(move |act| {
            log.lock().unwrap().push(act.clone());
            let mut m = cur_model.lock().unwrap();
            let mut d = cur_diag.lock().unwrap();
            match act {
                crate::SettingsAction::ApplySetting { key, value } => {
                    if let Some(r) = m.rows.iter_mut().find(|r| r.key.as_ref() == key) {
                        r.value = value;
                    }
                }
                crate::SettingsAction::RefreshDiagnostics => {
                    d.ax_trusted = true;
                    d.fda_granted = true;
                }
                crate::SettingsAction::RescanApps => {
                    d.app_count += 1;
                }
                crate::SettingsAction::RescanFavorites => {
                    d.browser_bookmark_count += 5;
                }
                _ => {}
            }
            Ok(crate::SettingsActionOutcome::Applied(Box::new(
                crate::SettingsRefreshPayload {
                    model: m.clone(),
                    diagnostics: d.clone(),
                    notice: Some("已更新".into()),
                },
            )))
        }));

        let mut rt = Runtime::new(
            state,
            crate::settings_window_view,
            (crate::SETTINGS_WINDOW_WIDTH, crate::SETTINGS_WINDOW_HEIGHT),
            Env {
                system_dark: dark,
                scale: 2.0,
            },
        );
        rt.frame(0.0);
        assert!(rt.find("sw-ob-header").is_some());
        assert!(rt.find("sw-ax-open").is_some());

        // Step 1: 点击辅助功能、完全磁盘访问与重新检测
        click_key_sw(&mut rt, "sw-ax-open");
        click_key_sw(&mut rt, "sw-fda-open");
        click_key_sw(&mut rt, "sw-perm-refresh");
        rt.frame(0.05);
        assert!(rt.state.diagnostics.ax_trusted);
        assert!(rt.state.diagnostics.fda_granted);

        // Step 1 -> Step 2
        click_key_sw(&mut rt, "sw-ob-next");
        rt.frame(0.1);
        assert_eq!(
            rt.state.mode,
            crate::SettingsWindowMode::Onboarding(crate::OnboardingStep::HotkeyAndInput)
        );

        // 热键录制（主热键 + 剪贴板独立热键）：点击进入 -> Esc 取消 -> 再次点击 -> 按 Alt+K 生效
        click_key_sw(&mut rt, "sw-hotkey-core.hotkey");
        rt.frame(0.12);
        assert_eq!(
            rt.state.capturing_hotkey_key.as_deref(),
            Some("core.hotkey")
        );
        rt.update(|s, tx| {
            assert!(s.handle_key(&KeyEvent::from(Key::Escape), tx));
        });
        assert!(rt.state.capturing_hotkey_key.is_none());
        click_key_sw(&mut rt, "sw-hotkey-core.hotkey");
        rt.frame(0.14);
        rt.update(|s, tx| {
            let mut ev = KeyEvent::from(Key::Text("k".into()));
            ev.mods.alt = true;
            assert!(s.handle_key(&ev, tx));
        });
        assert!(rt.state.capturing_hotkey_key.is_none());

        click_key_sw(&mut rt, "sw-hotkey-module.clipboard.hotkey");
        rt.frame(0.15);
        assert_eq!(
            rt.state.capturing_hotkey_key.as_deref(),
            Some("module.clipboard.hotkey")
        );
        rt.update(|s, tx| {
            let mut ev = KeyEvent::from(Key::Text("v".into()));
            ev.mods.cmd = true;
            ev.mods.shift = true;
            assert!(s.handle_key(&ev, tx));
        });
        assert!(rt.state.capturing_hotkey_key.is_none());

        // 切换 Bool 开关
        click_key_sw(&mut rt, "sw-setting-core.force_english");
        rt.frame(0.16);

        // Step 2 -> Step 1 -> Step 3 via step pill
        click_key_sw(&mut rt, "sw-ob-prev");
        rt.frame(0.18);
        assert_eq!(
            rt.state.mode,
            crate::SettingsWindowMode::Onboarding(crate::OnboardingStep::WelcomePermissions)
        );
        click_key_sw(&mut rt, "sw-step-2");
        rt.frame(0.2);
        assert_eq!(
            rt.state.mode,
            crate::SettingsWindowMode::Onboarding(crate::OnboardingStep::SourcesVerify)
        );
        click_key_sw(&mut rt, "sw-rescan-apps");
        click_key_sw(&mut rt, "sw-rescan-favs");
        click_key_sw(&mut rt, "sw-enum-module.clipboard.primary_action-copy");
        rt.frame(0.24);

        // Step 3 -> Step 4 -> Finish / Skip
        click_key_sw(&mut rt, "sw-ob-next");
        rt.frame(0.28);
        assert_eq!(
            rt.state.mode,
            crate::SettingsWindowMode::Onboarding(crate::OnboardingStep::Ready)
        );
        if dark {
            click_key_sw(&mut rt, "sw-ob-finish");
        } else {
            click_key_sw(&mut rt, "sw-ob-skip");
        }
        rt.frame(0.32);
        assert_eq!(rt.state.mode, crate::SettingsWindowMode::Settings);
    }

    let recorded = actions.lock().unwrap();
    assert!(recorded.iter().any(|a| matches!(
        a,
        crate::SettingsAction::CompleteOnboarding {
            open_launcher: true
        }
    )));
    assert!(recorded.iter().any(|a| matches!(
        a,
        crate::SettingsAction::CompleteOnboarding {
            open_launcher: false
        }
    )));
}

#[test]
fn privacy_buttons_route_by_feature_and_refresh_only_on_return_from_settings() {
    let mut diag = sample_diagnostics(true);
    diag.browser_sources[0].permission_denied = true;
    diag.browser_sources[0].count = 0;
    diag.browser_bookmark_count = 0;
    let mut state = crate::SettingsWindowState::new(
        crate::SettingsWindowMode::Settings,
        sample_settings_model(),
        diag,
    );
    let log = Arc::new(Mutex::new(Vec::new()));
    let actions = log.clone();
    state.set_action_handler(Box::new(move |action| {
        actions.lock().unwrap().push(action);
        Ok(crate::SettingsActionOutcome::Pending)
    }));
    state.select_tab(crate::SettingsTab::Clipboard);
    let mut rt = Runtime::new(
        state,
        crate::settings_window_view,
        (crate::SETTINGS_WINDOW_WIDTH, crate::SETTINGS_WINDOW_HEIGHT),
        Env::new(false, 2.0),
    );
    rt.frame(0.0);
    click_key_sw(&mut rt, "sw-ax-open");
    rt.update(|state, _| {
        state.on_window_focus_gained();
        state.on_window_focus_gained();
    });
    click_key_sw(&mut rt, "sw-tab-favorites");
    rt.frame(0.1);
    assert!(rt.find("sw-bsrc-perm-0").is_none());
    assert!(rt.find("sw-bsrc-select-0").is_some());
    assert!(rt.find("sw-chrome-help").is_some());
    click_key_sw(&mut rt, "sw-bsrc-perm-1");
    rt.state.on_window_focus_gained();
    assert_eq!(
        *log.lock().unwrap(),
        vec![
            crate::SettingsAction::OpenAccessibilitySettings,
            crate::SettingsAction::RefreshDiagnostics,
            crate::SettingsAction::OpenFullDiskAccessSettings,
            crate::SettingsAction::RefreshDiagnostics,
        ]
    );
}

#[test]
fn headless_settings_controls_fit_minimum_window_on_general_and_clipboard_tabs() {
    let state = crate::SettingsWindowState::new(
        crate::SettingsWindowMode::Settings,
        sample_settings_model(),
        sample_diagnostics(true),
    );
    let viewport = (740.0, 500.0);
    let mut rt = rune::App::new(rune::AppSpec {
        on_key: Some(|s: &mut crate::SettingsWindowState, ev, tx| s.handle_key(ev, tx)),
        ..rune::AppSpec::without_init(
            "sakana-settings-minimum-test",
            viewport,
            crate::settings_window_view,
        )
    })
    .with_state(state)
    .headless_runtime(
        viewport,
        Env {
            system_dark: false,
            scale: 2.0,
        },
    );
    rt.frame(0.0);
    for tab in ["general", "clipboard"] {
        if tab != "general" {
            click_key_sw(&mut rt, &format!("sw-tab-{tab}"));
            rt.frame(0.05);
        }
        let issues = crate::layout_audit::layout_violations(&rt.elements(), viewport);
        assert!(
            issues.is_empty(),
            "minimum settings viewport overflow on {tab}:\n{}",
            issues.join("\n")
        );
        assert!(rt.find("sw-step-up-core.query_debounce_ms").is_some() == (tab == "general"));
        assert!(
            rt.find("sw-step-up-module.clipboard.text_retention_days")
                .is_some()
                == (tab == "clipboard")
        );
    }
}

#[test]
fn headless_settings_window_covers_all_tabs_inline_edits_and_custom_favorites() {
    let mut model = sample_settings_model();
    model.restart_required = true;
    let diag = sample_diagnostics(true);
    let state_model = Arc::new(Mutex::new(model.clone()));
    let state_diag = Arc::new(Mutex::new(diag.clone()));
    let update_checked = Arc::new(Mutex::new(false));

    let mut state =
        crate::SettingsWindowState::new(crate::SettingsWindowMode::Settings, model, diag);
    let m_h = Arc::clone(&state_model);
    let d_h = Arc::clone(&state_diag);
    let update_h = Arc::clone(&update_checked);
    state.set_action_handler(Box::new(move |act| {
        let mut m = m_h.lock().unwrap();
        let mut d = d_h.lock().unwrap();
        match act {
            crate::SettingsAction::ApplySetting { key, value } => {
                if let Some(r) = m.rows.iter_mut().find(|r| r.key.as_ref() == key) {
                    r.value = value;
                }
            }
            crate::SettingsAction::ApplySettingText { key, text } => {
                if text == "bad-int" {
                    return Err("请输入有效整数".into());
                }
                if let Some(r) = m.rows.iter_mut().find(|r| r.key.as_ref() == key) {
                    r.value = match r.kind {
                        SettingKind::Integer { .. } => {
                            SettingValue::Integer(text.parse().unwrap_or(15))
                        }
                        _ => SettingValue::String(text),
                    };
                }
            }
            crate::SettingsAction::AddCustomFavorite(draft) => {
                d.custom_favorites.push(crate::CustomFavoriteItemView {
                    title: draft.title,
                    kind: draft.kind,
                    target: draft.target,
                    alias: if draft.alias.is_empty() {
                        None
                    } else {
                        Some(draft.alias)
                    },
                });
            }
            crate::SettingsAction::ClearClipboardNonFavorites => {
                d.clipboard_total = d.clipboard_favorites;
                d.clipboard_bytes = 512;
            }
            crate::SettingsAction::UpdateCustomFavorite {
                old_title,
                old_target,
                draft,
            } => {
                if let Some(it) = d
                    .custom_favorites
                    .iter_mut()
                    .find(|x| x.title == old_title && x.target == old_target)
                {
                    it.title = draft.title;
                    it.kind = draft.kind;
                    it.target = draft.target;
                    it.alias = if draft.alias.is_empty() {
                        None
                    } else {
                        Some(draft.alias)
                    };
                }
            }
            crate::SettingsAction::RemoveCustomFavorite { title, target } => {
                d.custom_favorites
                    .retain(|x| !(x.title == title && x.target == target));
            }
            crate::SettingsAction::CheckForUpdates => {
                *update_h.lock().unwrap() = true;
            }
            crate::SettingsAction::OpenSettingPath { .. }
            | crate::SettingsAction::OpenFullDiskAccessSettings => {
                return Ok(crate::SettingsActionOutcome::Pending);
            }
            _ => {}
        }
        Ok(crate::SettingsActionOutcome::Applied(Box::new(
            crate::SettingsRefreshPayload {
                model: m.clone(),
                diagnostics: d.clone(),
                notice: None,
            },
        )))
    }));

    let mut rt = rune::App::new(rune::AppSpec {
        on_key: Some(|s: &mut crate::SettingsWindowState, ev, tx| s.handle_key(ev, tx)),
        ..rune::AppSpec::without_init(
            "sakana-settings-test",
            (crate::SETTINGS_WINDOW_WIDTH, crate::SETTINGS_WINDOW_HEIGHT),
            crate::settings_window_view,
        )
    })
    .with_state(state)
    .headless_runtime(
        (crate::SETTINGS_WINDOW_WIDTH, crate::SETTINGS_WINDOW_HEIGHT),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    rt.frame(0.0);
    assert!(rt.find("sw-dual-pane").is_some());
    assert!(rt.find("sw-banner-restart").is_some());
    // General tab Path button + 有单位的 Integer 步进控件
    click_key_sw(&mut rt, "sw-setting-core.log_file");
    click_key_sw(&mut rt, "sw-step-up-core.query_debounce_ms");
    rt.frame(0.02);
    assert!(rt.state.model.rows.iter().any(|r| {
        r.key.as_ref() == sakana_core::KEY_QUERY_DEBOUNCE_MS && r.value == SettingValue::Integer(90)
    }));
    click_key_sw(&mut rt, "sw-check-updates");
    click_key_sw(&mut rt, "sw-setting-core.auto_update_check");
    rt.frame(0.025);
    assert!(*update_checked.lock().unwrap());
    assert!(rt.state.model.rows.iter().any(|r| {
        r.key.as_ref() == sakana_core::KEY_AUTO_UPDATE_CHECK && r.value == SettingValue::Bool(false)
    }));
    click_key_sw(&mut rt, "sw-step-down-core.query_debounce_ms");
    rt.frame(0.03);
    click_key_sw(&mut rt, "sw-step-up-core.result_limit");
    rt.frame(0.04);
    assert!(rt.state.model.rows.iter().any(|r| {
        r.key.as_ref() == sakana_core::KEY_RESULT_LIMIT && r.value == SettingValue::Integer(25)
    }));
    assert!(
        crate::layout_audit::layout_violations(
            &rt.elements(),
            (crate::SETTINGS_WINDOW_WIDTH, crate::SETTINGS_WINDOW_HEIGHT)
        )
        .is_empty()
    );

    rt.update(|s, tx| {
        let mut cmd5 = KeyEvent::from(Key::Text("5".into()));
        cmd5.mods.cmd = true;
        assert!(s.handle_key(&cmd5, tx));
        assert_eq!(s.active_tab, crate::SettingsTab::Extensions);
    });
    rt.frame(0.04);
    // Apps tab + inline String edit (cancel + save)
    click_key_sw(&mut rt, "sw-tab-apps");
    rt.frame(0.05);
    assert_eq!(rt.state.active_tab, crate::SettingsTab::Apps);
    click_key_sw(&mut rt, "sw-rescan-apps");
    click_key_sw(&mut rt, "sw-setting-module.app.extra_dirs");
    rt.frame(0.08);
    assert!(rt.find("sw-edit-input").is_some());
    click_key_sw(&mut rt, "sw-edit-cancel");
    rt.frame(0.1);
    assert!(rt.state.editing_setting.is_none());

    click_key_sw(&mut rt, "sw-setting-module.app.extra_dirs");
    rt.frame(0.12);
    rt.state.inline_edit_mut().text = "~/MyTools".into();
    click_key_sw(&mut rt, "sw-edit-save");
    rt.frame(0.14);
    assert!(rt.state.editing_setting.is_none());

    // Clipboard tab + 清空非收藏历史 + Integer validation error + Enter commit
    click_key_sw(&mut rt, "sw-tab-clipboard");
    rt.frame(0.16);
    let history_before = rt.state.diagnostics.clipboard_total;
    click_key_sw(&mut rt, "sw-clip-clear");
    rt.frame(0.16);
    assert!(rt.find("sw-confirm-dialog").is_some());
    assert_eq!(rt.state.diagnostics.clipboard_total, history_before);
    rt.update(|s, tx| {
        assert!(s.handle_key(&KeyEvent::from(Key::Enter), tx));
        assert!(s.handle_key(&KeyEvent::from(Key::Escape), tx));
    });
    assert_eq!(rt.state.diagnostics.clipboard_total, history_before);
    click_key_sw(&mut rt, "sw-clip-clear");
    click_key_sw(&mut rt, "sw-confirm-delete");
    rt.frame(0.17);
    assert_eq!(
        rt.state.diagnostics.clipboard_total,
        rt.state.diagnostics.clipboard_favorites
    );
    click_key_sw(&mut rt, "sw-setting-module.clipboard.text_retention_days");
    rt.frame(0.18);
    rt.state.inline_edit_mut().text = "bad-int".into();
    rt.update(|s, tx| {
        assert!(s.handle_key(&KeyEvent::from(Key::Enter), tx));
    });
    rt.frame(0.2);
    assert!(rt.find("sw-banner-error").is_some());
    assert!(rt.state.editing_setting.is_some());
    rt.state.inline_edit_mut().text = "45".into();
    rt.update(|s, tx| {
        assert!(s.handle_key(&KeyEvent::from(Key::Enter), tx));
    });
    rt.frame(0.22);
    assert!(rt.state.editing_setting.is_none());
    assert!(rt.state.error.is_none());

    // Favorites tab: Safari 权限引导 + 自定义收藏增删 + 空表校验
    click_key_sw(&mut rt, "sw-tab-favorites");
    rt.frame(0.24);
    click_key_sw(&mut rt, "sw-add-bm-source");
    rt.frame(0.01);
    let (_, opts) = rt.file_dialog().expect("应打开系统来源选择器");
    assert!(opts.allow_directories && !opts.add_to_recent);
    rt.resolve_file_dialog(None).unwrap();
    rt.frame(0.01);
    let paths = |state: &crate::SettingsWindowState| {
        state
            .model
            .rows
            .iter()
            .find(|r| r.key.as_ref() == "module.favorites.extra_dirs")
            .unwrap()
            .value
            .clone()
    };
    assert_eq!(
        paths(&rt.state),
        SettingValue::String("~/chrome-extra".into())
    );
    for _ in 0..2 {
        click_key_sw(&mut rt, "sw-add-bm-source");
        rt.frame(0.01);
        rt.resolve_file_dialog(Some("/Users/example/Documents/我的书签.html".into()))
            .unwrap();
        rt.frame(0.01);
        assert_eq!(
            paths(&rt.state),
            SettingValue::String("~/chrome-extra:/Users/example/Documents/我的书签.html".into())
        );
    }
    click_key_sw(&mut rt, "sw-bsrc-perm-1");
    click_key_sw(&mut rt, "sw-fav-add"); // 空输入报错
    rt.frame(0.26);
    assert!(rt.state.error.is_some());

    click_key_sw(&mut rt, "sw-fav-kind-path");
    click_key_sw(&mut rt, "sw-fav-kind-snippet");
    click_key_sw(&mut rt, "sw-fav-kind-url");
    rt.state.fav_title.text = "Docs".into();
    rt.state.fav_target.text = "https://docs.rs".into();
    rt.state.fav_alias.text = "rs".into();
    click_key_sw(&mut rt, "sw-fav-add");
    rt.frame(0.28);
    assert_eq!(rt.state.diagnostics.custom_favorites.len(), 2);

    // 原地编辑已有自定义收藏（先取消，再修改保存）
    click_key_sw(&mut rt, "sw-fav-edit-0");
    rt.frame(0.285);
    assert!(rt.state.editing_custom_favorite.is_some());
    rt.update(|s, tx| {
        assert!(s.fav_title.focused);
        let mut tab = KeyEvent::from(Key::Tab);
        assert!(s.handle_key(&tab, tx));
        assert!(s.fav_alias.focused);
        tab.mods.shift = true;
        assert!(s.handle_key(&tab, tx));
        assert!(s.fav_title.focused);
    });
    click_key_sw(&mut rt, "sw-fav-cancel-edit");
    rt.frame(0.288);
    assert!(rt.state.editing_custom_favorite.is_none());

    click_key_sw(&mut rt, "sw-fav-edit-0");
    rt.frame(0.29);
    rt.state.fav_title.text = "GitHub Home".into();
    click_key_sw(&mut rt, "sw-fav-add");
    rt.frame(0.295);
    assert!(rt.state.editing_custom_favorite.is_none());
    assert_eq!(
        rt.state.diagnostics.custom_favorites[0].title,
        "GitHub Home"
    );

    click_key_sw(&mut rt, "sw-fav-del-0");
    click_key_sw(&mut rt, "sw-confirm-cancel");
    assert_eq!(rt.state.diagnostics.custom_favorites.len(), 2);
    click_key_sw(&mut rt, "sw-fav-del-0");
    click_key_sw(&mut rt, "sw-confirm-delete");
    rt.frame(0.3);
    assert_eq!(rt.state.diagnostics.custom_favorites.len(), 1);
    click_key_sw(&mut rt, "sw-fav-del-0");
    assert_eq!(rt.state.diagnostics.custom_favorites.len(), 1);
    click_key_sw(&mut rt, "sw-confirm-delete");
    rt.frame(0.32);
    assert!(rt.state.diagnostics.custom_favorites.is_empty());

    // Extensions tab（含空 ext_dir 与空 browser_sources 渲染分支）
    click_key_sw(&mut rt, "sw-tab-extensions");
    rt.frame(0.34);
    assert_eq!(rt.state.active_tab, crate::SettingsTab::Extensions);

    // 同步快照 & 外部刷新结果处理 & 重开引导 & 快捷键关闭
    rt.update(|s, _tx| {
        s.apply_refresh_result(Err("模拟错误".into()));
        assert_eq!(s.error.as_deref(), Some("模拟错误"));
        s.apply_refresh_result(Ok(crate::SettingsRefreshPayload {
            model: sample_settings_model(),
            diagnostics: crate::SettingsDiagnostics::default(),
            notice: Some("同步成功".into()),
        }));
    });
    rt.frame(0.36);
    assert!(rt.find("sw-banner-notice").is_some());

    click_key_sw(&mut rt, "sw-tab-favorites");
    rt.frame(0.38);
    click_key_sw(&mut rt, "sw-reopen-onboarding");
    rt.frame(0.4);
    assert_eq!(
        rt.state.mode,
        crate::SettingsWindowMode::Onboarding(crate::OnboardingStep::WelcomePermissions)
    );
    rt.update(|s, tx| {
        s.sync_snapshot(
            sample_settings_model(),
            sample_diagnostics(true),
            Some(crate::SettingsWindowMode::Settings),
        );
        assert!(s.handle_key(&KeyEvent::from(Key::Escape), tx));
        let mut cmd_w = KeyEvent::from(Key::Text("w".into()));
        cmd_w.mods.cmd = true;
        assert!(s.handle_key(&cmd_w, tx));
    });
}

#[test]
fn headless_settings_async_pending_form_preservation_and_fav_focus_exclusivity() {
    let mut state = crate::SettingsWindowState::new(
        crate::SettingsWindowMode::Settings,
        sample_settings_model(),
        sample_diagnostics(true),
    );
    let pending_tickets: Arc<Mutex<Vec<(u64, crate::SettingsAction)>>> =
        Arc::new(Mutex::new(Vec::new()));
    let pq = Arc::clone(&pending_tickets);
    state.set_ticketed_action_handler(Box::new(move |ticket, act| {
        pq.lock().unwrap().push((ticket, act));
        Ok(crate::SettingsActionOutcome::Pending)
    }));

    let mut rt = rune::App::new(rune::AppSpec {
        on_key: Some(|s: &mut crate::SettingsWindowState, ev, tx| s.handle_key(ev, tx)),
        ..rune::AppSpec::without_init(
            "sakana-settings-test",
            (crate::SETTINGS_WINDOW_WIDTH, crate::SETTINGS_WINDOW_HEIGHT),
            crate::settings_window_view,
        )
    })
    .with_state(state)
    .headless_runtime(
        (crate::SETTINGS_WINDOW_WIDTH, crate::SETTINGS_WINDOW_HEIGHT),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    rt.frame(0.0);

    // 1. 双窗异步 Pending 模式：行内编辑校验失败时必须保留编辑框与用户输入，成功回执后才关闭
    click_key_sw(&mut rt, "sw-tab-clipboard");
    rt.frame(0.05);
    click_key_sw(&mut rt, "sw-setting-module.clipboard.text_retention_days");
    rt.frame(0.08);
    rt.state.inline_edit_mut().text = "not-an-int".into();
    click_key_sw(&mut rt, "sw-edit-save");
    rt.frame(0.1);
    assert!(
        rt.state.editing_setting.is_some(),
        "Pending inline edit must stay open until async reply arrives"
    );
    let (bad_ticket, _) = pending_tickets.lock().unwrap().pop().expect("queued edit");
    assert!(
        rt.state
            .apply_refresh_result_for_ticket(bad_ticket, Err("请输入 1–365 之间的整数".into()))
    );
    rt.frame(0.12);
    assert_eq!(
        rt.state
            .editing_setting
            .as_ref()
            .map(|(_, e)| e.text.as_str()),
        Some("not-an-int"),
        "async validation Err must preserve user's typed text in inline edit box"
    );
    assert!(rt.state.error.is_some());

    rt.state.inline_edit_mut().text = "90".into();
    click_key_sw(&mut rt, "sw-edit-save");
    let (ok_ticket, _) = pending_tickets
        .lock()
        .unwrap()
        .pop()
        .expect("queued ok edit");
    assert!(rt.state.apply_refresh_result_for_ticket(
        ok_ticket,
        Ok(crate::SettingsRefreshPayload {
            model: sample_settings_model(),
            diagnostics: sample_diagnostics(true),
            notice: Some("设置已保存并生效".into()),
        }),
    ));
    assert!(
        rt.state.editing_setting.is_none(),
        "async Ok reply must close inline edit box"
    );

    // 2. 自定义收藏 3 个输入框单光标互斥 + Esc 不得关闭设置窗 + Pending 失败保留表单
    click_key_sw(&mut rt, "sw-tab-favorites");
    rt.frame(0.15);
    for key in [
        "sw-fav-title",
        "sw-fav-alias",
        "sw-fav-target",
        "sw-fav-title",
    ] {
        click_key_sw(&mut rt, key);
        rt.frame(0.18);
        let focused_cnt = usize::from(rt.state.fav_title.focused)
            + usize::from(rt.state.fav_target.focused)
            + usize::from(rt.state.fav_alias.focused);
        assert_eq!(
            focused_cnt, 1,
            "clicking {key} must keep exactly one favorite input focused"
        );
    }

    // 聚焦输入框时按 Esc：仅失焦（不关闭设置窗），保留已填草稿
    rt.state.fav_title.text = "保留草稿".into();
    rt.state.fav_target.text = "https://example.com".into();
    rt.state.fav_alias.text = "draft".into();
    rt.update(|s, tx| {
        assert!(s.handle_key(&KeyEvent::from(Key::Escape), tx));
    });
    assert!(!rt.state.has_fav_input_focus());
    assert_eq!(rt.state.fav_title.text, "保留草稿");

    // 异步 Pending 提交失败时必须保留表单输入，成功后才清空
    click_key_sw(&mut rt, "sw-fav-add");
    assert_eq!(
        rt.state.fav_title.text, "保留草稿",
        "Pending favorite submit must preserve form while in flight"
    );
    let (fav_err_ticket, _) = pending_tickets.lock().unwrap().pop().expect("queued fav");
    assert!(
        rt.state
            .apply_refresh_result_for_ticket(fav_err_ticket, Err("custom.toml 写入受阻".into()))
    );
    assert_eq!(rt.state.fav_title.text, "保留草稿");
    assert_eq!(rt.state.fav_target.text, "https://example.com");
    assert_eq!(rt.state.fav_alias.text, "draft");

    // 按 Enter 从聚焦框再次提交并收到异步 Ok 回执 -> 表单清空
    rt.frame(0.19);
    click_key_sw(&mut rt, "sw-fav-target");
    rt.frame(0.2);
    assert!(
        rt.state.fav_target.focused,
        "sw-fav-target must be focused after click"
    );
    rt.key(KeyEvent::from(Key::Text("/x".into())));
    rt.frame(0.01);
    assert_eq!(rt.state.fav_target.text, "https://example.com/x");
    rt.key(KeyEvent::from(Key::Enter));
    rt.frame(0.01);
    let (fav_ok_ticket, _) = pending_tickets
        .lock()
        .unwrap()
        .pop()
        .expect("queued fav ok");
    assert!(rt.state.apply_refresh_result_for_ticket(
        fav_ok_ticket,
        Ok(crate::SettingsRefreshPayload {
            model: sample_settings_model(),
            diagnostics: sample_diagnostics(true),
            notice: Some("已添加到统一收藏夹".into()),
        }),
    ));
    assert!(rt.state.fav_title.text.is_empty());
    assert!(rt.state.fav_target.text.is_empty());
    assert!(rt.state.fav_alias.text.is_empty());
    assert!(!rt.state.has_fav_input_focus());

    // 编辑现有收藏时按 Esc 取消编辑，而非关闭窗口
    click_key_sw(&mut rt, "sw-fav-edit-0");
    rt.frame(0.22);
    assert!(rt.state.editing_custom_favorite.is_some());
    rt.update(|s, tx| {
        assert!(s.handle_key(&KeyEvent::from(Key::Escape), tx));
    });
    assert!(rt.state.editing_custom_favorite.is_none());
    assert!(!rt.state.has_fav_input_focus());
}

#[test]
fn headless_launcher_compact_settings_click_and_footer_settings_hook() {
    let (state, _) = build_state(false);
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

    // 无独立设置窗回调时，点击底栏 `⌘, 设置` 打开启动器内置紧凑设置页
    assert!(rt.find("footer-settings-btn").is_some());
    rt.click("footer-settings-btn");
    rt.frame(0.05);
    assert!(rt.state.core.in_settings());
    assert!(rt.find("setting-row-2").is_some());

    // 按稳定设置 key 找到行，避免新增无关系项改变点击目标。
    let force_row = rt
        .state
        .core
        .settings_snapshot()
        .rows
        .iter()
        .position(|r| r.key.as_ref() == sakana_core::KEY_FORCE_ENGLISH)
        .unwrap();
    let before = rt.state.core.force_english();
    rt.click(&format!("setting-row-{force_row}"));
    rt.frame(0.1);
    assert_eq!(rt.state.core.force_english(), !before);

    // 返回搜索态并挂载独立设置窗回调：再次点击底栏按钮会隐藏启动器并触发独立窗口回调
    rt.update(|s, tx| {
        s.core.dismiss_settings();
        s.core.open_session();
        s.after_core_change(true, tx);
    });
    let opened = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let opened_flag = Arc::clone(&opened);
    rt.state.set_open_settings_window_hook(Box::new(move || {
        opened_flag.store(true, std::sync::atomic::Ordering::SeqCst);
    }));
    rt.frame(0.15);
    rt.click("footer-settings-btn");
    rt.frame(0.2);
    assert!(opened.load(std::sync::atomic::Ordering::SeqCst));
    assert!(!rt.state.core.is_visible());
}

struct ManyItemsModule {
    activations: Arc<Mutex<Vec<(ItemId, ActionId)>>>,
}

impl Module for ManyItemsModule {
    fn descriptor(&self) -> &ModuleDescriptor {
        Box::leak(Box::new(ModuleDescriptor {
            id: ModuleId::from_static("app"),
            name: "应用",
            version: "0.8.0",
        }))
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

impl LauncherModule for ManyItemsModule {
    fn launcher_descriptor(&self) -> LauncherDescriptor {
        LauncherDescriptor::default_module()
    }
    fn query(&mut self, _: QueryContext) -> QueryFuture {
        Box::pin(async move {
            let items = (1..=9u64)
                .map(|i| ModuleItem::new(ItemId(i), format!("Chrome 应用 {i}")))
                .collect();
            Ok(QueryResponse { items })
        })
    }
    fn present(&self, item: &ModuleItem) -> ResultPresentation {
        let title = item.downcast_ref::<String>().cloned().unwrap_or_default();
        let mut pres = ResultPresentation::new(title);
        pres.badges.push(ResultBadge {
            text: Arc::from("运行中"),
        });
        pres
    }
    fn actions(&self, _: &ModuleItem) -> Vec<ActionDescriptor> {
        vec![
            ActionDescriptor::primary("打开"),
            ActionDescriptor {
                id: ActionId(2),
                label: "复制路径".into(),
                shortcut: Some(Shortcut::cmd(sakana_protocol::Key::Char('c'))),
            },
        ]
    }
    fn activate(&mut self, item: &ModuleItem, action: ActionId) -> ActivationFuture {
        let id = item.id();
        let log = Arc::clone(&self.activations);
        Box::pin(async move {
            log.lock().unwrap().push((id, action));
            ModuleOutcome::success(SessionDisposition::KeepOpen, None)
        })
    }
}

#[test]
fn headless_launcher_wox_ergonomics_scroll_wrap_digits_highlights_and_shortcuts() {
    let spawner = Arc::new(ManualSpawner::default());
    let acts = Arc::new(Mutex::new(Vec::new()));
    let mut reg = ModuleRegistry::new();
    reg.register(Box::new(ManyItemsModule {
        activations: Arc::clone(&acts),
    }))
    .unwrap();
    let mut core = Core::new(CoreConfig::default(), reg, spawner.clone()).unwrap();
    let mut rx = core.take_event_receiver();
    core.open_session();
    spawner.pump();
    while let Ok(ev) = rx.try_recv() {
        core.handle_event(ev);
    }

    let mut state = LauncherState::new(core);
    state.set_dynamic_resize(true);
    state.refresh_snapshot();
    assert_eq!(state.rows.len(), 9);
    assert!(state.desired_window_height() <= WINDOW_HEIGHT);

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

    // 1. 输入关键词触发标题连续/子序列高亮 Span 渲染
    rt.update(|s, tx| {
        s.query.text = "chr 应".into();
        s.on_query_text_changed(tx);
        assert!(s.flush_query_now(tx));
    });
    spawner.pump();
    rt.update(|s, tx| {
        while let Ok(ev) = rx.try_recv() {
            s.dispatch_core_event(ev, tx);
        }
    });
    rt.frame(0.05);

    // 2. 首尾循环翻页 + Ctrl+N/P/J/K
    rt.update(|s, tx| {
        s.handle_input_key(&KeyEvent::from(Key::Up), tx); // 0 -> wrap to 8
    });
    assert_eq!(rt.state.selected, Some(8));
    rt.update(|s, tx| {
        s.handle_input_key(&KeyEvent::from(Key::Down), tx); // 8 -> wrap to 0
    });
    assert_eq!(rt.state.selected, Some(0));
    rt.update(|s, tx| {
        let mut ctrl_n = KeyEvent::from(Key::Text("n".into()));
        ctrl_n.mods.ctrl = true;
        assert!(s.handle_input_key(&ctrl_n, tx));
        let mut ctrl_k = KeyEvent::from(Key::Text("k".into()));
        ctrl_k.mods.ctrl = true;
        assert!(s.handle_input_key(&ctrl_k, tx));
    });
    assert_eq!(rt.state.selected, Some(0));

    // 3. 鼠标滚轮平滑翻页超出 VISIBLE_ROWS（6 行）
    rt.update(|s, tx| {
        assert!(s.handle_input_key(&KeyEvent::from(Key::PageDown), tx));
        assert_eq!(s.selected, Some(6));
        assert!(s.handle_input_key(&KeyEvent::from(Key::PageUp), tx));
        assert_eq!(s.selected, Some(0));
        assert!(s.handle_list_wheel(-50.0, tx));
        assert!(s.scroll_offset >= 1);
        assert_eq!(s.selected, Some(s.scroll_offset));
        assert!(s.handle_list_wheel(50.0, tx));
        assert_eq!(s.scroll_offset, 0);
    });
    rt.frame(0.1);

    // 4. 单击未选中行仅切换选中不触发激活；再点已选中行触发激活
    rt.click("result-row-2");
    rt.frame(0.12);
    assert_eq!(rt.state.selected, Some(2));
    assert!(acts.lock().unwrap().is_empty());
    rt.click("result-row-2");
    spawner.pump();
    rt.update(|s, tx| {
        while let Ok(ev) = rx.try_recv() {
            s.dispatch_core_event(ev, tx);
        }
    });
    assert_eq!(acts.lock().unwrap().len(), 1);
    assert_eq!(acts.lock().unwrap()[0], (ItemId(3), ActionId::PRIMARY));

    // 5. ⌘2 一键直达第 2 行（索引 1）
    rt.update(|s, tx| {
        let mut cmd2 = KeyEvent::from(Key::Text("2".into()));
        cmd2.mods.cmd = true;
        assert!(s.handle_input_key(&cmd2, tx));
    });
    spawner.pump();
    rt.update(|s, tx| {
        while let Ok(ev) = rx.try_recv() {
            s.dispatch_core_event(ev, tx);
        }
    });
    assert_eq!(
        acts.lock().unwrap().last(),
        Some(&(ItemId(2), ActionId::PRIMARY))
    );

    // 6. ⌘K 与 Tab 共用动作菜单，菜单内仍支持 ⌘C。
    rt.update(|s, tx| {
        let mut cmd_k = KeyEvent::from(Key::Text("k".into()));
        cmd_k.mods.cmd = true;
        assert!(s.handle_input_key(&cmd_k, tx));
        assert!(s.core.in_action_menu());
        assert!(s.handle_input_key(&cmd_k, tx));
        assert!(!s.core.in_action_menu());
    });

    // 7. ⌘C 直接动作快捷键（搜索框无文本选区时触发次级动作 ActionId(2)）
    rt.update(|s, tx| {
        let mut cmd_c = KeyEvent::from(Key::Text("c".into()));
        cmd_c.mods.cmd = true;
        assert!(s.handle_input_key(&cmd_c, tx));
    });
    spawner.pump();
    rt.update(|s, tx| {
        while let Ok(ev) = rx.try_recv() {
            s.dispatch_core_event(ev, tx);
        }
    });
    assert_eq!(acts.lock().unwrap().last(), Some(&(ItemId(2), ActionId(2))));
    rt.update(|s, tx| {
        assert!(s.handle_input_key(&KeyEvent::from(Key::Tab), tx));
        assert!(s.core.in_action_menu());
        let mut cmd_c = KeyEvent::from(Key::Text("c".into()));
        cmd_c.mods.cmd = true;
        assert!(s.handle_input_key(&cmd_c, tx));
    });
    spawner.pump();
    assert_eq!(acts.lock().unwrap()[3], (ItemId(2), ActionId(2)));
}

#[test]
fn headless_hidden_after_activation_blocks_ime_preedit() {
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
    let mut core = Core::new(CoreConfig::default(), reg, spawner.clone()).unwrap();
    let mut rx = core.take_event_receiver();
    let state = LauncherState::new(core);
    let mut rt = rune::App::new(rune::AppSpec {
        poll: Some(|s: &mut LauncherState, _dt, tx| s.drain_core_events(tx)),
        on_key: Some(|s: &mut LauncherState, ev, tx| s.handle_input_key(ev, tx)),
        ..rune::AppSpec::without_init(
            "sakana-ime-test",
            (WINDOW_WIDTH, WINDOW_HEIGHT),
            launcher_view,
        )
    })
    .on_ime(|s: &mut LauncherState, ime, tx| s.handle_ime(ime, tx))
    .with_state(state)
    .headless_runtime(
        (WINDOW_WIDTH, WINDOW_HEIGHT),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    rt.frame(1.0 / 60.0);

    // 1. OpenSession
    rt.update(|s, tx| {
        s.dispatch_core_event(
            sakana_core::CoreEvent::Host(sakana_core::HostEvent::ShowRequested),
            tx,
        );
    });
    rt.frame(1.0 / 60.0);

    // 2. PumpAsyncInOrder (query)
    spawner.pump();
    rt.update(|s, tx| {
        while let Ok(ev) = rx.try_recv() {
            s.dispatch_core_event(ev, tx);
        }
    });
    rt.frame(1.0 / 60.0);

    // 3. KeyEnter (activate -> async Close)
    rt.key(KeyEvent::from(Key::Enter));
    rt.frame(1.0 / 60.0);

    // 4. PumpAsyncInOrder：同一帧 rt.update 内先后收到 ModuleEvent（触发 focus_when_shown）
    //    与 ActivationCompleted（触发 HideLauncher + tx.blur），复现同 Tx 内 focus_to 覆写 blur 竞态
    spawner.pump();
    rt.update(|s, tx| {
        s.dispatch_core_event(
            sakana_core::CoreEvent::ModuleEvent {
                module_id: ModuleId::from_static("app"),
                module_epoch: 0,
                event: ModuleEvent::PresentationInvalidated { items: Vec::new() },
            },
            tx,
        );
        while let Ok(ev) = rx.try_recv() {
            s.dispatch_core_event(ev, tx);
        }
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.g1_node(), sakana_core::G1Node::Hidden);
    assert_eq!(rt.state.g2_node(), sakana_core::G2Node::Inactive);

    // 5. ImePreedit("zhong") while Hidden — must NOT leak preedit!
    rt.ime(rune::Ime::Preedit("zhong".into(), None, Vec::new()));
    rt.frame(1.0 / 60.0);
    assert!(
        rt.state.active_preedit().is_empty(),
        "Hidden leaked preedit: query_focused={}, query_preedit={:?}, state_preedit={:?}",
        rt.state.query.focused,
        rt.state.query.preedit(),
        rt.state.active_preedit(),
    );
}

fn render_rt_to_png<S: 'static>(
    rt: &mut Runtime<S>,
    out_path: &std::path::Path,
    size: (f32, f32),
    scale: f32,
    chrome: Option<rune::Chrome>,
) {
    use rune::render::cpu_boot::{CpuPainter, Scene, Target, attach_text};

    let core = rt.core_mut();
    attach_text(&mut core.text.atlas);
    rt.frame(0.0);
    // 推进两步 0.5s 确保进入/退出浮层过渡完全收敛，避免截到半透明过渡帧
    rt.frame(0.5);
    rt.frame(0.5);

    let issues = crate::layout_audit::layout_violations(&rt.elements(), size);
    assert!(issues.is_empty(), "{}: {issues:?}", out_path.display());
    let core = rt.core_mut();
    let (lw, lh) = size;
    let pw = (lw * scale).round().max(1.0) as u32;
    let ph = (lh * scale).round().max(1.0) as u32;
    let mut painter = CpuPainter::new(2);
    painter.fill_masks(&mut core.text.atlas);

    let scene = Scene::new(
        &core.instances,
        &core.text.atlas,
        &core.images,
        (pw, ph),
        core.clear_color(),
    )
    .srgb_blend(core.srgb_blend());

    let stride = (pw as usize) * 4;
    let mut bgra = vec![0u8; stride * (ph as usize)];
    painter
        .paint(&scene, &mut Target::with_stride(&mut bgra, pw, ph, stride))
        .unwrap_or_else(|e| panic!("CpuPainter failed for {}: {e:?}", out_path.display()));

    // Premultiplied BGRA -> straight RGBA over a realistic desktop backdrop
    let dark = core.env.system_dark;
    let bg_rgb: [f32; 3] = if dark {
        [14.0, 16.0, 22.0]
    } else {
        [226.0, 230.0, 238.0]
    };
    let mut rgba = vec![0u8; bgra.len()];
    for (src, dst) in bgra
        .as_chunks::<4>()
        .0
        .iter()
        .zip(rgba.as_chunks_mut::<4>().0.iter_mut())
    {
        let a = f32::from(src[3]) / 255.0;
        let inv = 1.0 - a;
        dst[0] = (f32::from(src[2]) + bg_rgb[0] * inv).clamp(0.0, 255.0) as u8;
        dst[1] = (f32::from(src[1]) + bg_rgb[1] * inv).clamp(0.0, 255.0) as u8;
        dst[2] = (f32::from(src[0]) + bg_rgb[2] * inv).clamp(0.0, 255.0) as u8;
        dst[3] = 255;
    }

    // 叠加真实 macOS 交通灯坐标（精确复现 AppKit 窗口左上角红黄绿三点）
    if let Some(ch) = chrome
        && let Some(rects) = ch.traffic_light_rects_in(lw, false)
    {
        let colors: [[u8; 3]; 3] = [[0xff, 0x5f, 0x57], [0xfe, 0xbc, 0x2e], [0x28, 0xc8, 0x40]];
        for (rect, rgb) in rects.iter().zip(colors.iter()) {
            let cx = (rect[0] + rect[2] * 0.5) * scale;
            let cy = (rect[1] + rect[3] * 0.5) * scale;
            let rad = (rect[2] * 0.5) * scale;
            let x0 = (cx - rad - 1.0).max(0.0) as u32;
            let x1 = (cx + rad + 1.0).min((pw - 1) as f32) as u32;
            let y0 = (cy - rad - 1.0).max(0.0) as u32;
            let y1 = (cy + rad + 1.0).min((ph - 1) as f32) as u32;
            for py in y0..=y1 {
                for px in x0..=x1 {
                    let dx = px as f32 + 0.5 - cx;
                    let dy = py as f32 + 0.5 - cy;
                    if dx * dx + dy * dy <= rad * rad {
                        let off = ((py as usize) * (pw as usize) + (px as usize)) * 4;
                        rgba[off] = rgb[0];
                        rgba[off + 1] = rgb[1];
                        rgba[off + 2] = rgb[2];
                        rgba[off + 3] = 255;
                    }
                }
            }
        }
    }

    rune::render::write_png(out_path, pw, ph, &rgba).expect("write png");
}

fn rects_intersect(a: [f32; 4], b: [f32; 4]) -> bool {
    a[0] < b[0] + b[2] && a[0] + a[2] > b[0] && a[1] < b[1] + b[3] && a[1] + a[3] > b[1]
}

#[test]
fn hotkey_display_formats_macos_symbols() {
    use crate::theme::format_hotkey_display;
    use sakana_protocol::{Hotkey, Key as PKey, Modifiers as PMods};

    assert_eq!(format_hotkey_display(&Hotkey::default()), "⌥ Space");
    assert_eq!(
        format_hotkey_display(&Hotkey {
            modifiers: PMods {
                alt: true,
                shift: true,
                ..PMods::NONE
            },
            key: PKey::Char('v'),
        }),
        "⌥⇧V"
    );
    assert_eq!(
        format_hotkey_display(&Hotkey {
            modifiers: PMods {
                super_key: true,
                ..PMods::NONE
            },
            key: PKey::Char('k'),
        }),
        "⌘K"
    );
    assert_eq!(
        format_hotkey_display(&Hotkey {
            modifiers: PMods {
                ctrl: true,
                alt: true,
                shift: true,
                super_key: true,
            },
            key: PKey::F5,
        }),
        "⌃⌥⇧⌘ F5"
    );
}

#[test]
fn settings_and_onboarding_clear_of_traffic_lights_and_bounds() {
    let chrome = crate::settings_window_titlebar().mac_chrome(rune::Chrome::DEFAULT);
    let lights = chrome
        .traffic_light_rects_in(crate::SETTINGS_WINDOW_WIDTH, false)
        .expect("macOS traffic lights");
    let insets = rune::ChromeInsets::new(
        chrome.titlebar_inset(),
        0.0,
        crate::SETTINGS_TITLEBAR_HEIGHT,
    );

    // 1. 引导向导 4 步：标题、步骤条与动作按钮严禁与红黄绿三点重叠，且完全位于窗口内
    for step in crate::OnboardingStep::ALL {
        let state = crate::SettingsWindowState::new(
            crate::SettingsWindowMode::Onboarding(step),
            sample_settings_model(),
            sample_diagnostics(false),
        );
        let mut rt = Runtime::new(
            state,
            crate::settings_window_view,
            (crate::SETTINGS_WINDOW_WIDTH, crate::SETTINGS_WINDOW_HEIGHT),
            Env::new(true, 2.0),
        );
        rt.set_chrome_insets(insets);
        rt.frame(0.0);
        rt.frame(0.5);

        let keys_to_check = [
            "sw-ob-title",
            "sw-step-0",
            "sw-step-1",
            "sw-step-2",
            "sw-step-3",
            "sw-ob-skip",
        ];
        for key in keys_to_check {
            let (rect, _) = rt
                .presented(key)
                .unwrap_or_else(|| panic!("step {step:?} missing presented key {key}"));
            assert!(
                rect[2] > 1.0 && rect[3] > 1.0,
                "step {step:?} key {key} collapsed: {rect:?}"
            );
            assert!(
                rect[0] >= 0.0
                    && rect[1] >= 0.0
                    && rect[0] + rect[2] <= crate::SETTINGS_WINDOW_WIDTH + 0.5
                    && rect[1] + rect[3] <= crate::SETTINGS_WINDOW_HEIGHT + 0.5,
                "step {step:?} key {key} out of bounds: {rect:?}"
            );
            for (li, light) in lights.iter().enumerate() {
                assert!(
                    !rects_intersect(rect, *light),
                    "step {step:?} key {key} {rect:?} overlaps macOS traffic light #{li} {light:?}"
                );
            }
        }
    }

    // 2. 设置中心 5 个 Tab：侧栏品牌、导航项、右侧标题栏和主按钮严禁与交通灯重叠
    for tab in crate::SettingsTab::ALL {
        let mut state = crate::SettingsWindowState::new(
            crate::SettingsWindowMode::Settings,
            sample_settings_model(),
            sample_diagnostics(true),
        );
        state.select_tab(tab);
        let mut rt = Runtime::new(
            state,
            crate::settings_window_view,
            (crate::SETTINGS_WINDOW_WIDTH, crate::SETTINGS_WINDOW_HEIGHT),
            Env::new(true, 2.0),
        );
        rt.set_chrome_insets(insets);
        rt.frame(0.0);
        rt.frame(0.5);

        let mut keys = vec![
            "sw-sidebar-brand",
            "sw-right-header",
            "sw-tab-general",
            "sw-tab-apps",
            "sw-tab-clipboard",
            "sw-tab-favorites",
            "sw-tab-extensions",
            "sw-reopen-onboarding",
        ];
        match tab {
            crate::SettingsTab::General => keys.extend(["sw-ax-open", "sw-fda-open"]),
            crate::SettingsTab::Apps => keys.push("sw-rescan-apps"),
            crate::SettingsTab::Clipboard => keys.push("sw-clip-clear"),
            crate::SettingsTab::Favorites => keys.push("sw-rescan-favs"),
            crate::SettingsTab::Extensions => {}
        }
        for key in keys {
            let (rect, _) = rt
                .presented(key)
                .unwrap_or_else(|| panic!("tab {tab:?} missing presented key {key}"));
            assert!(
                rect[2] > 1.0 && rect[3] > 1.0,
                "tab {tab:?} key {key} collapsed: {rect:?}"
            );
            assert!(
                rect[0] >= 0.0
                    && rect[1] >= 0.0
                    && rect[0] + rect[2] <= crate::SETTINGS_WINDOW_WIDTH + 0.5
                    && rect[1] + rect[3] <= crate::SETTINGS_WINDOW_HEIGHT + 0.5,
                "tab {tab:?} key {key} out of bounds: {rect:?}"
            );
            for (li, light) in lights.iter().enumerate() {
                assert!(
                    !rects_intersect(rect, *light),
                    "tab {tab:?} key {key} {rect:?} overlaps macOS traffic light #{li} {light:?}"
                );
            }
        }
    }
}

#[test]
#[ignore = "manual visual screenshot audit"]
fn visual_audit_render_all_pages() {
    let dir = PathBuf::from(
        std::env::var("SAKANA_SHOT_DIR").unwrap_or_else(|_| "/tmp/sakana-ui-audit".into()),
    );
    std::fs::create_dir_all(&dir).unwrap();

    let scale = 2.0_f32;
    let chrome = crate::settings_window_titlebar().mac_chrome(rune::Chrome::DEFAULT);
    let chrome_insets = rune::ChromeInsets::new(
        chrome.titlebar_inset(),
        0.0,
        crate::SETTINGS_TITLEBAR_HEIGHT,
    );

    // 1. 引导向导 4 步（深色 + 浅色）
    let ob_steps = [
        (
            crate::OnboardingStep::WelcomePermissions,
            "01_onboarding_step1_permissions",
        ),
        (
            crate::OnboardingStep::HotkeyAndInput,
            "02_onboarding_step2_hotkey",
        ),
        (
            crate::OnboardingStep::SourcesVerify,
            "03_onboarding_step3_sources",
        ),
        (crate::OnboardingStep::Ready, "04_onboarding_step4_ready"),
    ];
    for (step, name) in ob_steps {
        for dark in [true, false] {
            let state = crate::SettingsWindowState::new(
                crate::SettingsWindowMode::Onboarding(step),
                sample_settings_model(),
                sample_diagnostics(true),
            );
            let mut rt = Runtime::new(
                state,
                crate::settings_window_view,
                (crate::SETTINGS_WINDOW_WIDTH, crate::SETTINGS_WINDOW_HEIGHT),
                Env {
                    system_dark: dark,
                    scale,
                },
            );
            rt.set_chrome_insets(chrome_insets);
            let suffix = if dark { "dark" } else { "light" };
            render_rt_to_png(
                &mut rt,
                &dir.join(format!("{name}_{suffix}.png")),
                (crate::SETTINGS_WINDOW_WIDTH, crate::SETTINGS_WINDOW_HEIGHT),
                scale,
                Some(chrome),
            );
        }
    }

    // 2. 设置中心 5 个 Tab（深色 + 浅色）
    let tabs = [
        (crate::SettingsTab::General, "05_settings_general"),
        (crate::SettingsTab::Apps, "06_settings_apps"),
        (crate::SettingsTab::Clipboard, "07_settings_clipboard"),
        (crate::SettingsTab::Favorites, "08_settings_favorites"),
        (crate::SettingsTab::Extensions, "09_settings_extensions"),
    ];
    for (tab, name) in tabs {
        for dark in [true, false] {
            let mut state = crate::SettingsWindowState::new(
                crate::SettingsWindowMode::Settings,
                sample_settings_model(),
                sample_diagnostics(true),
            );
            state.select_tab(tab);
            let mut rt = Runtime::new(
                state,
                crate::settings_window_view,
                (crate::SETTINGS_WINDOW_WIDTH, crate::SETTINGS_WINDOW_HEIGHT),
                Env {
                    system_dark: dark,
                    scale,
                },
            );
            rt.set_chrome_insets(chrome_insets);
            let suffix = if dark { "dark" } else { "light" };
            render_rt_to_png(
                &mut rt,
                &dir.join(format!("{name}_{suffix}.png")),
                (crate::SETTINGS_WINDOW_WIDTH, crate::SETTINGS_WINDOW_HEIGHT),
                scale,
                Some(chrome),
            );
            if tab == crate::SettingsTab::Favorites {
                rt.update(|s, _| {
                    s.diagnostics
                        .browser_sources
                        .retain(|src| src.browser_name == "Safari");
                    s.diagnostics.browser_sources.insert(
                        0,
                        crate::BrowserSourceInfo {
                            browser_name: "Chrome".into(),
                            profile: "已安装，未找到书签文件".into(),
                            count: 0,
                            permission_denied: false,
                            parse_error: false,
                        },
                    );
                    s.diagnostics.browser_bookmark_count = 0;
                });
                render_rt_to_png(
                    &mut rt,
                    &dir.join(format!("08_settings_missing_chrome_{suffix}.png")),
                    (crate::SETTINGS_WINDOW_WIDTH, crate::SETTINGS_WINDOW_HEIGHT),
                    scale,
                    Some(chrome),
                );
                assert!(rt.find("sw-chrome-help").is_some());
            }
            if tab == crate::SettingsTab::Clipboard {
                click_key_sw(&mut rt, "sw-clip-clear");
                render_rt_to_png(
                    &mut rt,
                    &dir.join(format!("07_settings_confirm_clear_{suffix}.png")),
                    (crate::SETTINGS_WINDOW_WIDTH, crate::SETTINGS_WINDOW_HEIGHT),
                    scale,
                    Some(chrome),
                );
            }
        }
    }

    // 3. 启动器：空态 + Wake 卡片（深/浅）
    for dark in [true, false] {
        for with_wake in [false, true] {
            let (mut state, _) = build_state(with_wake);
            for (row, name) in state.rows.iter_mut().zip(["日历", "备忘录"]) {
                row.title = name.into();
                row.subtitle = None;
                row.accessory = Some(ResultAccessory::Text("应用".into()));
            }
            let size = (WINDOW_WIDTH, state.desired_window_height());
            let mut rt = Runtime::new(
                state,
                launcher_view,
                size,
                Env {
                    system_dark: dark,
                    scale,
                },
            );
            let suffix = if dark { "dark" } else { "light" };
            let mode = if with_wake { "wake" } else { "home" };
            render_rt_to_png(
                &mut rt,
                &dir.join(format!("10_launcher_{mode}_{suffix}.png")),
                size,
                scale,
                None,
            );
        }
    }

    // 4. 启动器：剪贴板分栏预览 + 动作菜单 + 行内别名输入 + 搜索高亮
    {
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
        core.open_session();
        core.input_changed("c ".into());
        spawner.pump();
        // 从查询回执注入示例，动作菜单和别名编辑也显示相同记录。
        let mut note = ResultPresentation::new("下周计划");
        note.glyph = Some("⎘".into());
        note.subtitle = Some("备忘录".into());
        note.accessory = Some(ResultAccessory::Text("刚刚".into()));
        note.preview = Some(ResultPreview::Text {
            content:
                "下周计划\n\n周一  10:00  产品例会\n周三  14:00  设计评审\n周五  16:30  版本回顾"
                    .into(),
            metadata: vec![
                ("类型".into(), "文本".into()),
                ("来源应用".into(), "备忘录".into()),
                ("时间".into(), "刚刚".into()),
            ],
        });
        let mut link = ResultPresentation::new("https://docs.rs/");
        link.glyph = Some("↗".into());
        link.subtitle = Some("Safari".into());
        link.accessory = Some(ResultAccessory::Text("4 分钟前".into()));
        while let Ok(mut ev) = rx.try_recv() {
            if let sakana_core::CoreEvent::QueryCompleted {
                result: Ok(resp), ..
            } = &mut ev
            {
                resp.items = vec![
                    ModuleItem::new(ItemId(1), note.clone()),
                    ModuleItem::new(ItemId(2), link.clone()),
                ];
            }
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
                scale,
            },
        );
        render_rt_to_png(
            &mut rt,
            &dir.join("11_launcher_clipboard_preview_dark.png"),
            (WINDOW_WIDTH, WINDOW_HEIGHT),
            scale,
            None,
        );

        // 动作菜单
        rt.update(|s, tx| {
            s.core.open_action_menu();
            s.after_core_change(true, tx);
        });
        render_rt_to_png(
            &mut rt,
            &dir.join("12_launcher_action_menu_dark.png"),
            (WINDOW_WIDTH, WINDOW_HEIGHT),
            scale,
            None,
        );

        // 行内输入浮层
        rt.update(|s, tx| {
            s.core.action_menu_select_next();
            s.core.activate_action_menu_selection();
            s.after_core_change(true, tx);
        });
        spawner.pump();
        rt.update(|s, tx| {
            while let Ok(ev) = rx.try_recv() {
                s.dispatch_core_event(ev, tx);
            }
        });
        render_rt_to_png(
            &mut rt,
            &dir.join("13_launcher_inline_prompt_dark.png"),
            (WINDOW_WIDTH, WINDOW_HEIGHT),
            scale,
            None,
        );
    }

    // 5. 启动器：多条结果 + 命中高亮 + 滚动条
    {
        let spawner = Arc::new(ManualSpawner::default());
        let acts = Arc::new(Mutex::new(Vec::new()));
        let mut reg = ModuleRegistry::new();
        reg.register(Box::new(ManyItemsModule { activations: acts }))
            .unwrap();
        let mut core = Core::new(CoreConfig::default(), reg, spawner.clone()).unwrap();
        let mut rx = core.take_event_receiver();
        core.open_session();
        core.input_changed("chrome".into());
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
                scale,
            },
        );
        render_rt_to_png(
            &mut rt,
            &dir.join("14_launcher_search_highlight_scroll_dark.png"),
            (WINDOW_WIDTH, WINDOW_HEIGHT),
            scale,
            None,
        );
    }

    // 6. 启动器内紧凑设置回退页
    {
        let (mut state, _) = build_state(false);
        state.core.open_settings();
        state.refresh_snapshot();
        let mut rt = Runtime::new(
            state,
            launcher_view,
            (WINDOW_WIDTH, WINDOW_HEIGHT),
            Env {
                system_dark: true,
                scale,
            },
        );
        render_rt_to_png(
            &mut rt,
            &dir.join("15_launcher_compact_settings_dark.png"),
            (WINDOW_WIDTH, WINDOW_HEIGHT),
            scale,
            None,
        );
    }
}

#[test]
fn all_surfaces_pass_universal_layout_audit_across_viewports_and_themes() {
    let assert_clean = |label: &str, elements: &[rune::ElementInfo], vp: (f32, f32)| {
        let issues = crate::layout_audit::layout_violations(elements, vp);
        assert!(
            issues.is_empty(),
            "layout audit failed for {label} at {vp:?}:\n{}",
            issues.join("\n")
        );
    };

    // 1. Launcher surfaces across narrow, default, and wide viewports in dark + light themes.
    let launcher_viewports = [
        (360.0_f32, 320.0_f32),
        (WINDOW_WIDTH, WINDOW_HEIGHT),
        (960.0_f32, 620.0_f32),
    ];
    for dark in [true, false] {
        for vp in launcher_viewports {
            // 1a. Home + wake widgets + extreme CJK/URL titles & error banner.
            let (mut state, _) = build_state(true);
            state.rows[0].title =
                "超长中文应用名称与无空格链接https://example.invalid/very/long/path/to/resource/item"
                    .into();
            state.rows[0].subtitle =
                Some("/Users/demo/Documents/超长目录名/子目录/project-alpha/README.md".into());
            state.rows[0].badges = vec![
                ResultBadge {
                    text: "运行中".into(),
                },
                ResultBadge {
                    text: "★ 收藏".into(),
                },
            ];
            state.rows[0].accessory = Some(ResultAccessory::Text("超长辅助说明文字".into()));
            state.error = Some("第一行错误\n第二行详细 TOML 解析失败：unexpected token".into());
            let mut rt = Runtime::new(state, launcher_view, vp, Env::new(dark, 2.0));
            rt.frame(0.0);
            rt.frame(0.5);
            assert_clean(&format!("launcher-home(dark={dark})"), &rt.elements(), vp);

            // 1b. Split clipboard preview (long unbreakable URL + FileList + Image placeholder)
            //     + Action menu + Inline prompt + Compact settings.
            rt.update(|s, _| {
                s.error = None;
                s.rows[0].preview = Some(ResultPreview::Text {
                    content: format!(
                        "https://example.invalid/{}\n中文段落测试：确保长行与不可拆 URL 不突破预览容器边界。",
                        "unbreakable_segment_".repeat(12)
                    )
                    .into(),
                    metadata: vec![
                        ("来源应用".into(), "Google Chrome Enterprise Extended Edition".into()),
                        ("时间".into(), "2026-12-21 21:00:00".into()),
                    ],
                });
            });
            rt.frame(0.5);
            assert_clean(
                &format!("launcher-preview-text(dark={dark})"),
                &rt.elements(),
                vp,
            );

            rt.update(|s, _| {
                s.rows[0].preview = Some(ResultPreview::FileList {
                    paths: vec![
                        "/Users/demo/Workspace/super-long-folder-name/sub/file_one.rs".into(),
                        "/Users/demo/Workspace/中文目录/截图 2026-12-21 21.00.00.png".into(),
                    ],
                    metadata: vec![("数量".into(), "2 项".into())],
                });
            });
            rt.frame(0.5);
            assert_clean(
                &format!("launcher-preview-files(dark={dark})"),
                &rt.elements(),
                vp,
            );

            rt.update(|s, tx| {
                s.core.open_action_menu();
                s.after_core_change(true, tx);
            });
            rt.frame(0.5);
            assert_clean(
                &format!("launcher-action-menu(dark={dark})"),
                &rt.elements(),
                vp,
            );

            // Trigger inline prompt overlay and audit it on narrow/default/wide viewports.
            let prompt_spawner = Arc::new(ManualSpawner::default());
            let mut prompt_reg = ModuleRegistry::new();
            prompt_reg
                .register(Box::new(MockModule {
                    desc: ModuleDescriptor {
                        id: ModuleId::from_static("app"),
                        name: "应用",
                        version: "0.8.0",
                    },
                    launcher: LauncherDescriptor::default_module(),
                    with_preview: false,
                }))
                .unwrap();
            let mut prompt_core =
                Core::new(CoreConfig::default(), prompt_reg, prompt_spawner.clone()).unwrap();
            let mut prx = prompt_core.take_event_receiver();
            prompt_core.open_session();
            prompt_spawner.pump();
            while let Ok(ev) = prx.try_recv() {
                prompt_core.handle_event(ev);
            }
            let mut prompt_state = LauncherState::new(prompt_core);
            prompt_state.refresh_snapshot();
            let mut prt = Runtime::new(prompt_state, launcher_view, vp, Env::new(dark, 2.0));
            prt.frame(0.0);
            prt.update(|s, tx| {
                s.core.open_action_menu();
                s.core.action_menu_select_next();
                s.core.activate_action_menu_selection();
                s.after_core_change(true, tx);
            });
            prompt_spawner.pump();
            prt.update(|s, tx| {
                while let Ok(ev) = prx.try_recv() {
                    s.dispatch_core_event(ev, tx);
                }
            });
            prt.frame(0.5);
            assert!(prt.find("inline-prompt").is_some());
            assert_clean(
                &format!("launcher-inline-prompt(dark={dark})"),
                &prt.elements(),
                vp,
            );

            rt.update(|s, tx| {
                s.core.close_action_menu();
                s.core.open_settings();
                s.after_core_change(true, tx);
            });
            rt.frame(0.5);
            assert_clean(
                &format!("launcher-compact-settings(dark={dark})"),
                &rt.elements(),
                vp,
            );
        }
    }

    // 2. Settings Window (all 5 tabs) + Onboarding Wizard (all 4 steps) at min & default sizes.
    let chrome = crate::settings_window_titlebar().mac_chrome(rune::Chrome::DEFAULT);
    let insets = rune::ChromeInsets::new(
        chrome.titlebar_inset(),
        0.0,
        crate::SETTINGS_TITLEBAR_HEIGHT,
    );
    let settings_viewports = [
        (740.0_f32, 500.0_f32),
        (crate::SETTINGS_WINDOW_WIDTH, crate::SETTINGS_WINDOW_HEIGHT),
    ];
    for dark in [true, false] {
        for vp in settings_viewports {
            for step in crate::OnboardingStep::ALL {
                let state = crate::SettingsWindowState::new(
                    crate::SettingsWindowMode::Onboarding(step),
                    sample_settings_model(),
                    sample_diagnostics(true),
                );
                let mut rt =
                    Runtime::new(state, crate::settings_window_view, vp, Env::new(dark, 2.0));
                rt.set_chrome_insets(insets);
                rt.frame(0.0);
                rt.frame(0.5);
                assert_clean(
                    &format!("onboarding-{step:?}(dark={dark})"),
                    &rt.elements(),
                    vp,
                );
            }

            for tab in crate::SettingsTab::ALL {
                let mut diag = sample_diagnostics(true);
                diag.custom_favorites.push(crate::CustomFavoriteItemView {
                    title: "超长自定义收藏标题用于检测单行截断与容器防溢出".into(),
                    kind: crate::CustomFavKind::Url,
                    target: "https://github.com/anomalyco/rune/issues/11131?very_long_query_parameter=1234567890".into(),
                    alias: Some("very-long-alias-token".into()),
                });
                let mut state = crate::SettingsWindowState::new(
                    crate::SettingsWindowMode::Settings,
                    sample_settings_model(),
                    diag,
                );
                state.select_tab(tab);
                let mut rt =
                    Runtime::new(state, crate::settings_window_view, vp, Env::new(dark, 2.0));
                rt.set_chrome_insets(insets);
                rt.frame(0.0);
                rt.frame(0.5);
                assert_clean(
                    &format!("settings-{tab:?}(dark={dark})"),
                    &rt.elements(),
                    vp,
                );
                if tab == crate::SettingsTab::Clipboard {
                    click_key_sw(&mut rt, "sw-clip-clear");
                    rt.frame(0.5);
                    assert_clean(
                        &format!("settings-clipboard-confirm(dark={dark})"),
                        &rt.elements(),
                        vp,
                    );
                }
                if tab == crate::SettingsTab::Favorites {
                    rt.update(|s, _| {
                        s.diagnostics.browser_sources[0].permission_denied = true;
                        s.diagnostics.browser_bookmark_count = 0;
                    });
                    rt.frame(0.5);
                    assert_clean(
                        &format!("settings-favorites-blocked-chrome(dark={dark})"),
                        &rt.elements(),
                        vp,
                    );
                }
            }
        }
    }
}

#[test]
fn module_hotkey_toggle_clipboard_hook_and_title_highlights_render() {
    let (mut state, spawner) = build_state(false);
    let hook_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hits_clone = Arc::clone(&hook_hits);
    state.set_clipboard_hook(Box::new(move || {
        hits_clone.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }));

    let mut rt = Runtime::new(
        state,
        launcher_view,
        (WINDOW_WIDTH, WINDOW_HEIGHT),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);

    // 1. 在默认应用搜索态按 ⌥⇧V → 切入剪贴板并触发剪贴板即时补采 hook
    rt.update(|s, tx| {
        s.trigger_module_hotkey(ModuleId::from_static("clipboard"), tx);
    });
    spawner.pump();
    rt.frame(0.2);
    assert!(rt.state.core.is_visible());
    assert_eq!(
        rt.state.modal_badge.as_deref(),
        Some("剪贴板"),
        "hotkey should switch to clipboard modal"
    );
    assert!(
        hook_hits.load(std::sync::atomic::Ordering::SeqCst) >= 1,
        "entering clipboard via hotkey must trigger clipboard hook"
    );

    // 2. 已在剪贴板且聚焦时再按 ⌥⇧V → Toggle 隐藏
    rt.update(|s, tx| {
        s.trigger_module_hotkey(ModuleId::from_static("clipboard"), tx);
    });
    rt.frame(0.2);
    assert!(
        !rt.state.core.is_visible(),
        "second press in focused clipboard should toggle hide"
    );

    // 3. 隐藏态再按 ⌥⇧V → 重新打开剪贴板并再次触发补采
    let hits_before_reopen = hook_hits.load(std::sync::atomic::Ordering::SeqCst);
    rt.update(|s, tx| {
        s.trigger_module_hotkey(ModuleId::from_static("clipboard"), tx);
    });
    rt.frame(0.2);
    assert!(rt.state.core.is_visible());
    assert_eq!(rt.state.modal_badge.as_deref(), Some("剪贴板"));
    assert!(
        hook_hits.load(std::sync::atomic::Ordering::SeqCst) > hits_before_reopen,
        "reopening clipboard must ping clipboard capture hook"
    );

    // 4. 带拼音 title_highlights 的中文结果行（含边界字节范围与异常范围防御）在深浅色模式渲染无重叠
    for dark in [true, false] {
        let (mut s, _) = build_state(false);
        s.rows = vec![
            {
                let mut p = ResultPresentation::new("微信");
                p.subtitle = Some(Arc::from("WeChat"));
                p.title_highlights = vec![(0, "微信".len())];
                p
            },
            {
                let mut p = ResultPresentation::new("系统设置");
                p.subtitle = Some(Arc::from("System Settings"));
                p.title_highlights = vec![(6, 12)];
                p
            },
            {
                // 故意放一个非法 UTF-8 边界，验证渲染侧不会 panic
                let mut p = ResultPresentation::new("终端");
                p.title_highlights = vec![(1, 5)];
                p
            },
        ];
        s.selected = Some(0);
        let mut hrt = Runtime::new(
            s,
            launcher_view,
            (WINDOW_WIDTH, WINDOW_HEIGHT),
            Env::new(dark, 2.0),
        );
        hrt.frame(0.2);
        assert!(hrt.find("result-row-0").is_some());
        assert!(hrt.find("result-row-1").is_some());
        assert!(hrt.find("result-row-2").is_some());
        let violations =
            crate::layout_audit::layout_violations(&hrt.elements(), (WINDOW_WIDTH, WINDOW_HEIGHT));
        assert!(
            violations.is_empty(),
            "title_highlights layout violations (dark={dark}): {violations:?}"
        );
    }
}
