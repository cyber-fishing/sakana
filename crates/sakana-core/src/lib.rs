//! sakana-core —— 薄的 Host Runtime。
//!
//! 单线程状态机,运行在 UI 线程上:
//! 异步工作以 Future 形式离开 Core,以事件形式回到 Core。
//!
//! 北极星:**Core 不取消异步工作;Core 通过 SessionId、ModuleEpoch
//! 和 Generation 判定异步结果是否仍然有效。**

mod effects;
mod event;
pub mod hotkey_controller;
mod registry;
mod session;
mod settings;
mod spawner;
pub mod state_graph;
mod usage;

pub use effects::CoreEffect;
pub use event::{ActivationTicket, CoreEvent, HostEvent, QueryTicket};
pub use hotkey_controller::{HotkeyBackend, HotkeyBindError, HotkeyController};
pub use registry::{ModuleRegistry, RegistryError};
pub use session::{ActionMenuState, ActivationOrigin, InlinePromptState, SessionId, SessionState};
pub use settings::{
    ApplyHotkey, ApplyModuleHotkey, ApplyStartOnBoot, DEFAULT_QUERY_DEBOUNCE_MS,
    DEFAULT_RESULT_LIMIT, KEY_AUTO_UPDATE_CHECK, KEY_DND_MODE, KEY_FORCE_ENGLISH,
    KEY_HIDE_ON_FOCUS_LOSS, KEY_HOTKEY, KEY_LOG_FILE, KEY_ONBOARDING_COMPLETED,
    KEY_QUERY_DEBOUNCE_MS, KEY_RESULT_LIMIT, KEY_START_ON_BOOT, NotifyDndMode, OpenPath,
    SettingsHost, SettingsModel, SettingsRow, SettingsViewState,
};
pub use spawner::TaskSpawner;
pub use state_graph::{
    AccessScopeContext, G1Node, G2Node, G3Node, G4Node, G5Node, StoreAccess, StoreId, StoreOp,
    SubgraphId, TransitionEntry, TransitionOutcome, TransitionTrace,
};
pub use usage::UsageStore;

use futures::channel::mpsc::{self, UnboundedReceiver, UnboundedSender};
use sakana_protocol::logln;
use sakana_protocol::*;
use std::path::PathBuf;
use std::sync::Arc;

/// Core 事件队列的生产端。可克隆、可跨线程;
/// host 事件、query 完成、activation 完成、module 自发事件都从这里回流。
pub type CoreEventSender = UnboundedSender<CoreEvent>;

pub struct CoreConfig {
    /// 存储根(由编排层解析,如 `%LOCALAPPDATA%\sakana`)。
    pub storage_root: PathBuf,
    /// usage 持久化文件;None = 纯内存(测试)。
    pub usage_file: Option<PathBuf>,
    /// 设置持久化文件;None = 纯内存(测试)。
    pub settings_file: Option<PathBuf>,
    /// Core/UI 请求预算的代码级默认值；`core.result_limit` 持久化值优先。
    pub result_limit: usize,
    /// core.hotkey 的同步 try-apply 回调。
    /// None(测试)时热键 try-apply 视为通过。
    pub apply_hotkey: Option<ApplyHotkey>,
    /// 模块独立全局热键（如 `module.clipboard.hotkey` / `module.favorites.hotkey`）的
    /// 同步 try-apply 回调；None(测试)时视为通过。
    pub apply_module_hotkey: Option<ApplyModuleHotkey>,
    /// core.start_on_boot 的同步 try-apply 回调(写登录启动项,同模式)。
    /// None(测试)时 try-apply 视为通过。
    pub apply_start_on_boot: Option<ApplyStartOnBoot>,
    /// Path 类设置行的"打开"动作回调(系统默认程序打开路径,同模式)。
    /// None(测试)时打开视为成功。
    pub open_path: Option<OpenPath>,
    /// 前台全屏探针(免打扰模式,§127):返回 true 时热键唤起被静默忽略。
    /// 同步、只在热键按下瞬间调用;同 host 回调模式(函数,不是 trait)。
    /// None(测试)时视为"非全屏",门控不生效。
    pub fullscreen_probe: Option<Box<dyn FnMut() -> bool>>,
    /// core.dnd_mode 的 commit 后通知(托盘状态图标;同 host 回调模式)。
    /// Core::new 以初始值调一次,之后每次成功 commit 调一次。
    /// None(测试)时不通知。
    pub notify_dnd_mode: Option<NotifyDndMode>,
}

impl Default for CoreConfig {
    fn default() -> Self {
        Self {
            storage_root: PathBuf::from("sakana-data"),
            usage_file: None,
            settings_file: None,
            result_limit: DEFAULT_RESULT_LIMIT,
            apply_hotkey: None,
            apply_module_hotkey: None,
            apply_start_on_boot: None,
            open_path: None,
            fullscreen_probe: None,
            notify_dnd_mode: None,
        }
    }
}

pub struct Core {
    config: CoreConfig,
    registry: ModuleRegistry,
    spawner: Arc<dyn TaskSpawner>,
    event_tx: CoreEventSender,
    event_rx: Option<UnboundedReceiver<CoreEvent>>,
    session: Option<SessionState>,
    next_session_id: u64,
    usage: UsageStore,
    /// Settings Host:设置的唯一所有者。
    settings: SettingsHost,
    /// 设置视图状态;Some 时 UI 渲染设置页而非搜索页。
    settings_view: Option<SettingsViewState>,
    /// 窗口可见 / 聚焦状态(toggle 的依据),由 host/UI 事件维护。
    visible: bool,
    focused: bool,
    /// 待执行的 CoreEffect 出站队列。
    effects: Vec<CoreEffect>,
    /// Core 拥有的 `module.<id>.trigger` 设置 key(§128):触发词归
    /// Core 路由管——校验/生效都在 Core,不走模块 try_apply。
    trigger_keys: std::collections::HashSet<String>,
    /// 空输入态唤醒信息槽位（为未来 To Do / 日程预留，默认空、零开销）。
    wake_widgets: Vec<Box<dyn WakeWidgetProvider>>,
    /// 有界状态图跃迁轨迹环（记录 G1/G2/G5 合法与拒绝记录，容量恒定 128）。
    graph_trace: TransitionTrace,
}

impl Core {
    pub fn new(
        mut config: CoreConfig,
        registry: ModuleRegistry,
        spawner: Arc<dyn TaskSpawner>,
    ) -> Result<Self, ModuleError> {
        let (event_tx, event_rx) = mpsc::unbounded();
        let usage = UsageStore::new(config.usage_file.clone());
        // Settings Host 必须先于 load_modules:ModuleContext 的设置快照
        // 依赖它(设置只存在这里)。apply_* 回调的所有权移交 host。
        let settings = SettingsHost::with_result_limit_default(
            config.settings_file.clone(),
            config.apply_hotkey.take(),
            config.apply_start_on_boot.take(),
            config.open_path.take(),
            config.result_limit,
        );
        config.result_limit = settings.result_limit();
        let mut core = Self {
            settings,
            config,
            registry,
            spawner,
            event_tx,
            event_rx: Some(event_rx),
            session: None,
            next_session_id: 1,
            usage,
            settings_view: None,
            visible: false,
            focused: false,
            effects: Vec::new(),
            trigger_keys: std::collections::HashSet::new(),
            wake_widgets: Vec::new(),
            graph_trace: TransitionTrace::default(),
        };
        core.load_modules()?;
        // 免打扰开关的初始值同步给 host(托盘状态图标,§127):
        // 此后每次成功 commit 在 apply_setting_inner 里通知。
        if let Some(notify) = core.config.notify_dnd_mode.as_mut() {
            notify(core.settings.dnd_mode());
        }
        Ok(core)
    }

    fn load_modules(&mut self) -> Result<(), ModuleError> {
        // 触发词 spec(§128)需要 descriptor;先取一份快照脱离 registry 借用。
        let launchers: Vec<(ModuleId, LauncherDescriptor)> = self
            .registry
            .launcher_descriptors()
            .map(|(id, d)| (id.clone(), d))
            .collect();
        for id in self.registry.ids() {
            // 触发词 spec(§128)先于模块 schema 注册:若模块 schema
            // 误带 module.<id>.trigger 条目,first-wins 去重让 Core
            // 的行生效——触发词归 Core,不归模块(§128)。
            if let Some((_, desc)) = launchers.iter().find(|(mid, _)| mid == &id)
                && !desc.is_default
                && let Some(trigger) = &desc.trigger
            {
                let name = self
                    .registry
                    .module(&id)
                    .map(|m| m.descriptor().name)
                    .unwrap_or(id.as_str());
                let key = self.settings.register_trigger_spec(&id, name, trigger);
                // 持久化文件里的空值(手工改坏)在路由层自愈回落声明值;
                // 显示层一并归一,设置页所见即生效值(仅内存,随下次
                // 事务的整体重写落盘)。
                if matches!(self.settings.value(&key), Some(SettingValue::String(v)) if v.is_empty())
                {
                    self.settings
                        .set_value_no_persist(&key, SettingValue::String(trigger.clone()));
                }
                self.trigger_keys.insert(key);
            }

            // 再注册模块 schema,然后 build_context——load 时的
            // ModuleSettings 快照才能带上该模块自己的默认值与持久化值。
            let schema = self
                .registry
                .module(&id)
                .map(|m| m.settings_schema())
                .unwrap_or_default();
            self.settings.register_module_specs(&id, schema);

            let epoch = self.registry.epoch(&id).unwrap_or(0);
            let ctx = self.build_context(&id, epoch);
            let module = self
                .registry
                .module_mut(&id)
                .ok_or_else(|| ModuleError::InvalidState(format!("module {id} vanished")))?;
            module.load(ctx)?;
            // 文件位置由模块拿到存储根后确定。只回填本模块声明的只读路径，
            // 兼容旧版在首次 load 前保存的空值，不能覆盖用户可编辑的设置。
            let prefix = format!("module.{id}.");
            for spec in module.settings_schema() {
                let key = spec.key.0.as_ref();
                if key.starts_with(&prefix)
                    && spec.kind == SettingKind::Path
                    && matches!(spec.default, SettingValue::Path(ref path) if !path.as_os_str().is_empty())
                    && self
                        .settings
                        .spec(key)
                        .is_some_and(|r| r.kind == SettingKind::Path)
                {
                    self.settings.set_value_no_persist(key, spec.default);
                }
            }
        }
        Ok(())
    }

    fn build_context(&self, id: &ModuleId, epoch: u64) -> ModuleContext {
        let module_root = self.config.storage_root.join("modules").join(id.as_str());
        let storage = ModuleStorage {
            data: module_root.join("data"),
            state: module_root.join("state"),
            cache: module_root.join("cache"),
        };
        // 目录创建失败不阻止 load;Module 自己的后续 IO 会以 ModuleError 正常上报。
        for dir in [&storage.data, &storage.state, &storage.cache] {
            let _ = std::fs::create_dir_all(dir);
        }
        ModuleContext {
            module_id: id.clone(),
            storage,
            settings: self.settings.values_for_module(id),
            usage: self.usage.reader_for(id),
            logger: Arc::new(StderrLogger {
                module: id.as_str().to_string(),
            }),
            events: Arc::new(CoreEventSink {
                tx: self.event_tx.clone(),
                module_id: id.clone(),
                module_epoch: epoch,
            }),
        }
    }

    /// 取走事件队列消费端(只能取一次)。由 UI 线程的泵消费。
    pub fn take_event_receiver(&mut self) -> UnboundedReceiver<CoreEvent> {
        self.event_rx.take().expect("event receiver already taken")
    }

    /// 事件队列生产端,供编排层接入 host 事件。
    pub fn event_sender(&self) -> CoreEventSender {
        self.event_tx.clone()
    }

    pub fn config(&self) -> &CoreConfig {
        &self.config
    }

    // ------------------------------------------------------------------
    // 状态迁移(Host/UI 事件入口)
    // ------------------------------------------------------------------

    pub fn open_session(&mut self) {
        if self.session.is_some() {
            return;
        }
        let from = self.g1_node();
        let from_g2 = self.g2_core_node();
        let id = SessionId(self.next_session_id);
        self.next_session_id += 1;
        let Some(default_module) = self.registry.default_module().cloned() else {
            return;
        };
        self.session = Some(SessionState::new(id, default_module));
        self.visible = true;
        self.focused = true;
        self.record_g1(
            "user",
            from,
            "open_session",
            self.g1_node(),
            vec![StoreOp::new(StoreAccess::Read, StoreId::S2Settings)],
        );
        self.record_g2(
            "user",
            from_g2,
            "focus_search",
            G2Node::SearchInput,
            Vec::new(),
        );
        self.effects.push(CoreEffect::ShowLauncher);
        self.effects.push(CoreEffect::FocusInput);
        // 空查询——打开后由 Module 决定空查询展示什么(usage Top Apps 等)。
        self.run_query();
    }

    pub fn close_session(&mut self) {
        let from = self.g1_node();
        let from_g2 = self.g2_core_node();
        if self.session.take().is_some() {
            self.visible = false;
            self.focused = false;
            self.record_g1("user", from, "close_or_blur", G1Node::Hidden, Vec::new());
            self.record_g2("user", from_g2, "deactivate", G2Node::Inactive, Vec::new());
            self.effects.push(CoreEffect::HideLauncher);
        }
    }

    /// toggle:隐藏 → 打开;可见且聚焦 → 关闭;可见未聚焦 → 聚焦。
    /// 设置页开着时,热键等价 Esc(关闭设置)。
    pub fn hotkey_pressed(&mut self) {
        if self.settings_view.is_some() {
            self.dismiss_settings();
        } else if !self.visible {
            // 免打扰模式(§127):前台全屏时静默忽略唤起。
            // 只门控 show 路径——hide/focus 半段、托盘唤起照常。
            if self.settings.dnd_mode()
                && self
                    .config
                    .fullscreen_probe
                    .as_mut()
                    .map(|probe| probe())
                    .unwrap_or(false)
            {
                return;
            }
            self.open_session();
        } else if self.focused {
            self.close_session();
        } else {
            self.focused = true;
            self.effects.push(CoreEffect::FocusInput);
        }
    }

    /// 模块直达全局热键（如 `⌥⇧V` 剪贴板 / `⌥⇧F` 收藏夹）的 Toggle 入口：
    /// 隐藏态遵循全屏免打扰打开该模块；已在目标模块且聚焦时再按一次隐藏；其他状态切至目标模块。
    pub fn module_hotkey_pressed(&mut self, id: ModuleId) {
        if self.registry.module(&id).is_none() {
            return;
        }
        if !self.visible {
            if self.settings.dnd_mode()
                && self
                    .config
                    .fullscreen_probe
                    .as_mut()
                    .map(|probe| probe())
                    .unwrap_or(false)
            {
                return;
            }
            self.open_module(id);
        } else if self.settings_view.is_some() {
            self.open_module(id);
        } else if self.session.as_ref().is_some_and(|s| s.active_module == id) {
            if self.focused {
                self.close_session();
            } else {
                self.focused = true;
                self.effects.push(CoreEffect::FocusInput);
            }
        } else {
            self.open_module(id);
        }
    }

    /// 注册空态唤醒信息 Provider（默认无注册、零开销）。
    pub fn register_wake_widget(&mut self, provider: Box<dyn WakeWidgetProvider>) {
        self.wake_widgets.push(provider);
    }

    /// 采样空输入态唤醒信息卡片；有输入时返回空。
    pub fn wake_widgets(&self) -> Vec<WakeWidget> {
        let Some(s) = self.session.as_ref() else {
            return Vec::new();
        };
        if !s.raw_input.is_empty() || self.wake_widgets.is_empty() {
            return Vec::new();
        }
        self.wake_widgets
            .iter()
            .filter_map(|p| p.snapshot())
            .collect()
    }

    /// 唤起时是否需要强制切换英文输入源。
    pub fn force_english(&self) -> bool {
        self.settings.force_english()
    }

    /// 是否每天自动检查更新；实际检查与安装由 macOS Sparkle 宿主承担。
    pub fn auto_update_check(&self) -> bool {
        self.settings.auto_update_check()
    }

    /// 当前查询防抖窗口；0 表示输入后立即分发。
    pub fn query_debounce_ms(&self) -> u64 {
        self.settings.query_debounce_ms()
    }

    /// 当前每次查询的结果预算。
    pub fn result_limit(&self) -> usize {
        self.config.result_limit
    }

    /// 当前活跃模块名称（供 UI 展示克制的模态徽章；默认模块返回 None）。
    pub fn active_modal_badge(&self) -> Option<Arc<str>> {
        let s = self.session.as_ref()?;
        if self.registry.default_module() == Some(&s.active_module) {
            return None;
        }
        self.registry
            .module(&s.active_module)
            .map(|m| Arc::from(m.descriptor().name))
    }

    /// 入口提示和手动输入使用同一份已生效的触发词。
    pub fn launcher_shortcuts(&self) -> impl Iterator<Item = (&ModuleId, &'static str, String)> {
        self.registry
            .launcher_descriptors()
            .filter_map(|(id, desc)| {
                let trigger = self.effective_trigger_of(id, desc.trigger.as_deref())?;
                Some((id, self.registry.module(id)?.descriptor().name, trigger))
            })
    }

    pub fn home_filter(&self, module: &ModuleId) -> Option<QueryFilter> {
        self.registry.module(module)?.home_filter()
    }

    pub fn query_filters(&self) -> &'static [QueryFilter] {
        self.session
            .as_ref()
            .and_then(|s| self.registry.module(&s.active_module))
            .map_or(&[], |m| m.query_filters())
    }

    /// 菜单栏和全局快捷键按模块 ID 直达，独立于可配置的触发词。
    pub fn open_module(&mut self, id: ModuleId) {
        self.open_module_with_query(id, String::new());
    }

    pub fn open_module_with_query(&mut self, id: ModuleId, query: String) {
        if self.registry.module(&id).is_some() {
            self.open_search(id, query);
        }
    }

    /// 非默认模态只把查询留在输入框，触发前缀不属于用户查询。
    pub fn open_with_input(&mut self, prefix: String) {
        if prefix.is_empty() {
            if let Some(id) = self.registry.default_module().cloned() {
                self.open_module(id);
            }
        } else {
            let (target, query) = self.route(&prefix);
            self.open_search(target, query);
        }
    }

    fn open_search(&mut self, target_module: ModuleId, query: String) {
        let from = self.g1_node();
        let from_g2 = self.g2_core_node();
        let was_visible = self.visible;
        let input = query.clone();
        self.settings_view = None;
        if let Some(s) = self.session.as_mut() {
            self.visible = true;
            self.focused = true;
            self.effects.push(CoreEffect::FocusInput);
            // 同一快捷键再次唤起也发起新查询，之前的回执不可跨次生效。
            s.generation += 1;
            if s.raw_input != input || s.active_module != target_module {
                s.raw_input = input;
                s.active_module = target_module.clone();
                s.selection_explicit = false;
                s.results.clear();
                s.selected = None;
                s.error = None;
                s.action_menu = None;
                s.inline_prompt = None;
            }
        } else {
            let id = SessionId(self.next_session_id);
            self.next_session_id += 1;
            let mut sess = SessionState::new(id, target_module.clone());
            sess.raw_input = input;
            self.session = Some(sess);
            self.visible = true;
            self.focused = true;
            if !was_visible {
                self.effects.push(CoreEffect::ShowLauncher);
            }
            self.effects.push(CoreEffect::FocusInput);
        }

        let to = self.g1_node();
        let g1_action = g1_transition_action(from, to);
        self.record_g1(
            "host",
            from,
            g1_action,
            to,
            vec![StoreOp::new(StoreAccess::Read, StoreId::S2Settings)],
        );
        if from_g2 == G2Node::Inactive {
            self.record_g2(
                "host",
                from_g2,
                "focus_search",
                G2Node::SearchInput,
                Vec::new(),
            );
        } else if from_g2 == G2Node::SettingsNav {
            self.record_g2(
                "host",
                from_g2,
                "switch_to_search",
                G2Node::SearchInput,
                Vec::new(),
            );
        }
        self.run_query_with(target_module, query);
    }

    /// 第二实例请求 show / focus。
    pub fn show_requested(&mut self) {
        if self.settings_view.is_some() {
            self.focused = true;
            self.effects.push(CoreEffect::FocusInput);
        } else if !self.visible {
            self.open_session();
        } else {
            self.focused = true;
            self.effects.push(CoreEffect::FocusInput);
        }
    }

    pub fn focus_lost(&mut self) {
        self.focused = false;
        if self.visible && self.settings.hide_on_focus_loss() {
            if self.settings_view.is_some() {
                self.dismiss_settings();
            } else {
                self.close_session();
            }
        }
    }

    pub fn focus_gained(&mut self) {
        self.focused = true;
    }

    // ------------------------------------------------------------------
    // Settings UI 的 Core 侧:出模型、收变更,永不渲染。
    // ------------------------------------------------------------------

    /// 打开设置视图(托盘菜单入口)。设置不是 module session:
    /// 搜索会话静默退场(其未完成的 query 由 ticket 自然失效)。
    pub fn open_settings(&mut self) {
        if self.settings_view.is_some() {
            return;
        }
        let from = self.g1_node();
        let from_g2 = self.g2_core_node();
        self.session = None;
        self.settings_view = Some(SettingsViewState::default());
        if !self.visible {
            self.visible = true;
            self.effects.push(CoreEffect::ShowLauncher);
        }
        self.focused = true;
        self.record_g1(
            "user",
            from,
            "open_settings",
            G1Node::Settings,
            vec![StoreOp::new(StoreAccess::Read, StoreId::S2Settings)],
        );
        let g2_action = if from_g2 == G2Node::Inactive {
            "focus_settings"
        } else {
            "open_settings"
        };
        self.record_g2("user", from_g2, g2_action, G2Node::SettingsNav, Vec::new());
        self.effects.push(CoreEffect::FocusInput);
    }

    pub fn dismiss_settings(&mut self) {
        if self.settings_view.take().is_some() {
            self.visible = false;
            self.focused = false;
            self.record_g1(
                "user",
                G1Node::Settings,
                "dismiss_settings",
                G1Node::Hidden,
                Vec::new(),
            );
            self.record_g2(
                "user",
                G2Node::SettingsNav,
                "deactivate",
                G2Node::Inactive,
                Vec::new(),
            );
            self.effects.push(CoreEffect::HideLauncher);
        }
    }

    pub fn in_settings(&self) -> bool {
        self.settings_view.is_some()
    }

    pub fn settings_model(&self) -> Option<SettingsModel> {
        self.settings_view
            .as_ref()
            .map(|view| self.settings.model(view))
    }

    /// 独立设置窗 / 首次引导向导读取全部设置的只读快照（与启动器当前是否可见或处于设置页无关）。
    pub fn settings_snapshot(&self) -> SettingsModel {
        self.settings.model(&SettingsViewState::default())
    }

    /// 首次启动配置向导是否已完成。
    pub fn onboarding_completed(&self) -> bool {
        self.settings.onboarding_completed()
    }

    /// 记录或重置首次启动配置向导完成状态（原子落盘至 `settings.tsv`）。
    pub fn set_onboarding_completed(&mut self, completed: bool) {
        self.settings.set_onboarding_completed(completed);
    }

    pub fn settings_select_next(&mut self) {
        if let Some(view) = self.settings_view.as_mut() {
            let max = self.settings.row_count().saturating_sub(1);
            view.selected = (view.selected + 1).min(max);
            self.record_g2(
                "user",
                G2Node::SettingsNav,
                "settings_nav_or_toggle",
                G2Node::SettingsNav,
                vec![StoreOp::new(StoreAccess::Write, StoreId::S2Settings)],
            );
        }
    }

    pub fn settings_select_prev(&mut self) {
        if let Some(view) = self.settings_view.as_mut() {
            view.selected = view.selected.saturating_sub(1);
            self.record_g2(
                "user",
                G2Node::SettingsNav,
                "settings_nav_or_toggle",
                G2Node::SettingsNav,
                vec![StoreOp::new(StoreAccess::Write, StoreId::S2Settings)],
            );
        }
    }

    /// 当前生效的热键(编排层启动注册时读取)。
    pub fn hotkey(&self) -> Hotkey {
        self.settings.hotkey()
    }

    /// 读取指定模块独立全局热键（如 `module.clipboard.hotkey`）。
    pub fn module_hotkey(&self, key: &str) -> Option<Hotkey> {
        self.settings.module_hotkey(key)
    }

    /// UI 侧设置写入门控：必须在 `G1 == Settings` 状态下才允许写 `S2Settings`。
    pub fn apply_setting_from_ui(
        &mut self,
        key: &str,
        candidate: SettingValue,
    ) -> Result<(), String> {
        let ctx = self.core_scope_ctx();
        if let Err(reason) = state_graph::check_settings_write(
            ctx,
            "ui",
            "apply_setting",
            Some(&mut self.graph_trace),
        ) {
            return Err(reason.to_string());
        }
        let res = self.apply_setting(key, candidate);
        if res.is_ok() {
            self.record_g1(
                "ui",
                G1Node::Settings,
                "apply_setting",
                G1Node::Settings,
                vec![StoreOp::new(StoreAccess::Write, StoreId::S2Settings)],
            );
            self.record_g2(
                "ui",
                G2Node::SettingsNav,
                "settings_nav_or_toggle",
                G2Node::SettingsNav,
                vec![StoreOp::new(StoreAccess::Write, StoreId::S2Settings)],
            );
        }
        res
    }

    /// UI 侧行内文本设置写入门控：仅在 `G1 == Settings` 下放行。
    pub fn apply_setting_text_from_ui(&mut self, key: &str, text: &str) -> Result<(), String> {
        let ctx = self.core_scope_ctx();
        if let Err(reason) = state_graph::check_settings_write(
            ctx,
            "ui",
            "apply_setting_text",
            Some(&mut self.graph_trace),
        ) {
            return Err(reason.to_string());
        }
        let res = self.apply_setting_text(key, text);
        if res.is_ok() {
            self.record_g1(
                "ui",
                G1Node::Settings,
                "apply_setting",
                G1Node::Settings,
                vec![StoreOp::new(StoreAccess::Write, StoreId::S2Settings)],
            );
        }
        res
    }

    /// UI 侧打开路径设置门控：仅在 `G1 == Settings` 下放行。
    pub fn open_setting_path_from_ui(&mut self, key: &str) -> Result<(), String> {
        let ctx = self.core_scope_ctx();
        if let Err(reason) = state_graph::check_settings_write(
            ctx,
            "ui",
            "open_setting_path",
            Some(&mut self.graph_trace),
        ) {
            return Err(reason.to_string());
        }
        self.record_g1(
            "ui",
            G1Node::Settings,
            "open_setting_path",
            G1Node::Settings,
            vec![StoreOp::new(
                StoreAccess::AsyncCommit,
                StoreId::S6HostSystem,
            )],
        );
        self.open_setting_path(key)
    }

    /// 事务入口:校验 → try-apply → commit → persist。
    /// 失败不 commit、返回错误;UI 展示错误并保留旧值显示。
    pub fn apply_setting(&mut self, key: &str, candidate: SettingValue) -> Result<(), String> {
        let result = self.apply_setting_inner(key, candidate);
        if let Some(view) = self.settings_view.as_mut() {
            view.error = match &result {
                Ok(()) => None,
                Err(msg) => Some(msg.as_str().into()),
            };
        }
        result
    }

    /// 文本编辑器只负责采集文本,数值解析和错误展示仍由设置宿主负责。
    pub fn apply_setting_text(&mut self, key: &str, text: &str) -> Result<(), String> {
        let candidate = match self.settings.spec(key).map(|s| s.kind) {
            Some(SettingKind::Integer { .. }) => text
                .trim()
                .parse::<i64>()
                .map(SettingValue::Integer)
                .map_err(|_| "请输入有效整数".to_string()),
            Some(SettingKind::String) => Ok(SettingValue::String(text.to_string())),
            _ => Err("该设置不支持文本编辑".to_string()),
        };
        match candidate {
            Ok(value) => self.apply_setting(key, value),
            Err(error) => {
                if let Some(view) = &mut self.settings_view {
                    view.error = Some(error.as_str().into());
                }
                Err(error)
            }
        }
    }

    /// Path 类设置行的激活:用系统默认程序打开该路径(不是值变更,
    /// 不走事务)。失败信息进模型,与 apply 错误同位置回显。
    pub fn open_setting_path(&mut self, key: &str) -> Result<(), String> {
        let result = self.settings.open_path(key);
        if let Some(view) = self.settings_view.as_mut() {
            view.error = match &result {
                Ok(()) => None,
                Err(msg) => Some(msg.as_str().into()),
            };
        }
        result
    }

    fn apply_setting_inner(&mut self, key: &str, candidate: SettingValue) -> Result<(), String> {
        // 第一步:规格存在性 + 类型/取值校验。
        let Some(spec) = self.settings.spec(key) else {
            return Err(format!("unknown setting: {key}"));
        };
        spec.kind.validate(&candidate)?;
        if let SettingValue::Hotkey(h) = &candidate
            && h.modifiers.is_empty()
        {
            return Err("热键至少需要一个修饰键".into());
        }
        let policy = spec.apply_policy;
        match policy {
            ApplyPolicy::Immediate => {
                // 触发词(§128):trim 归一 + Core 校验,不走模块 try_apply。
                let candidate = if self.trigger_keys.contains(key) {
                    let SettingValue::String(t) = &candidate else {
                        return Err("type mismatch".into());
                    };
                    let t = t.trim().to_string();
                    self.validate_trigger(key, &t)?;
                    SettingValue::String(t)
                } else {
                    candidate
                };
                // 锁键行(§140/§144,两个布尔):SettingKind 的类型校验
                // 已足够,无 Core 侧校验面;commit 后统一通知。
                // 第二步:try-apply(core.* 由所有者执行;module.* 经 registry)。
                if key == KEY_HOTKEY {
                    let SettingValue::Hotkey(h) = &candidate else {
                        return Err("type mismatch".into());
                    };
                    self.settings.try_apply_hotkey(h)?;
                } else if key == KEY_START_ON_BOOT {
                    let SettingValue::Bool(on) = &candidate else {
                        return Err("type mismatch".into());
                    };
                    self.settings.try_apply_start_on_boot(*on)?;
                } else if self.trigger_keys.contains(key) {
                    // 触发词归 Core 路由:校验已在上方完成,无宿主副作用。
                } else if key.starts_with("module.") {
                    if let SettingValue::Hotkey(h) = &candidate
                        && let Some(cb) = self.config.apply_module_hotkey.as_mut()
                    {
                        cb(key, h)?;
                    }
                    let mut cs = SettingsChangeSet::default();
                    cs.changes
                        .push((SettingKey(Arc::from(key)), candidate.clone()));
                    let Some(id) = module_id_of(key) else {
                        return Err(format!("malformed module setting key: {key}"));
                    };
                    let module = self
                        .registry
                        .module_mut(&id)
                        .ok_or_else(|| format!("module {id} not loaded"))?;
                    module.try_apply_settings(cs).map_err(|e| e.to_string())?;
                }
                // 第三、四步:commit + persist(host 内为原子的一对)。
                self.settings.commit(key, candidate);
                if key == KEY_RESULT_LIMIT {
                    self.config.result_limit = self.settings.result_limit();
                }
                // core.dnd_mode commit 后通知 host(托盘状态图标,§127)。
                if key == KEY_DND_MODE
                    && let Some(notify) = self.config.notify_dnd_mode.as_mut()
                {
                    notify(self.settings.dnd_mode());
                }
            }
            ApplyPolicy::RestartApplication => {
                self.settings.commit(key, candidate);
                self.settings.mark_restart_required();
            }
            ApplyPolicy::ReloadModule => {
                // 允许 V1 只实现 Immediate 与 RestartApplication。
                return Err("V1 不支持 ReloadModule 策略".into());
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------------
    // 输入与选择
    // ------------------------------------------------------------------

    /// 更新当前模态的查询并立即分发。只有默认模态识别触发前缀；非默认模态
    /// 一旦进入，后续文本（包括其他触发词与空白）全部属于当前模块。
    pub fn input_changed(&mut self, input: String) {
        self.change_input(input, false);
    }

    /// 更新可见输入与模态，但把查询分发留给 UI 的短防抖窗口。
    /// 每次输入仍推进 generation，因此在途旧结果不能提交或激活。
    pub fn input_changed_debounced(&mut self, input: String) {
        self.change_input(input, true);
    }

    fn change_input(&mut self, input: String, defer_query: bool) {
        let Some((current_input, active_module)) = self
            .session
            .as_ref()
            .map(|s| (s.raw_input.clone(), s.active_module.clone()))
        else {
            return;
        };
        let default_module = self
            .registry
            .default_module()
            .cloned()
            .expect("registry has no default module");
        let (module_id, visible_input, query) = if active_module == default_module {
            let (routed_module, query) = self.route(&input);
            if routed_module == default_module {
                (default_module, input, query)
            } else {
                // 触发词及边界空白被消费，不再靠保留前缀维持模态。
                (routed_module, query.clone(), query)
            }
        } else {
            (active_module.clone(), input.clone(), input)
        };
        // 输入与模态均未变(空输入上的 Backspace、粘贴相同内容)不视为变化:
        // 不 bump generation、不重查、不把选择重置回第 0 行。
        if current_input == visible_input && active_module == module_id {
            return;
        }
        self.apply_input(visible_input, module_id, query, defer_query);
    }

    /// 发射当前最新查询；没有延迟中的查询时返回 false。
    pub fn flush_deferred_query(&mut self) -> bool {
        let Some((module_id, query, deferred)) = self.session.as_ref().map(|s| {
            (
                s.active_module.clone(),
                s.raw_input.clone(),
                s.query_deferred,
            )
        }) else {
            return false;
        };
        if !deferred {
            return false;
        }
        self.run_query_with(module_id, query);
        true
    }

    pub fn has_deferred_query(&self) -> bool {
        self.session.as_ref().is_some_and(|s| s.query_deferred)
    }

    /// 显式离开非默认模态并回到空查询的默认模态。
    /// 返回是否发生了模态退出；默认模态返回 false。
    pub fn exit_modality(&mut self) -> bool {
        let Some(default_module) = self.registry.default_module().cloned() else {
            return false;
        };
        if self
            .session
            .as_ref()
            .is_none_or(|s| s.active_module == default_module)
        {
            return false;
        }
        self.apply_input(String::new(), default_module, String::new(), false);
        true
    }

    fn apply_input(
        &mut self,
        input: String,
        module_id: ModuleId,
        query: String,
        defer_query: bool,
    ) {
        let from_g1 = self.g1_node();
        {
            let s = self.session.as_mut().expect("session checked above");
            s.raw_input = input;
            s.active_module = module_id.clone();
            s.selection_explicit = false;
            // 输入变化立即清空——stale 结果永不可激活;
            // 动作菜单与行内输入浮层引用旧选中项的快照,一并关闭。
            s.generation += 1;
            s.query_deferred = defer_query;
            s.query_participants.clear();
            s.pending_query_modules.clear();
            s.merged_batches.clear();
            s.results.clear();
            s.selected = None;
            s.error = None;
            s.action_menu = None;
            s.inline_prompt = None;
            // 视图在防抖及后续查询期间保留同模态旧行，避免逐键闪空。
            s.results_pending = true;
        }
        let to_g1 = self.g1_node();
        let g1_action = g1_transition_action(from_g1, to_g1);
        self.record_g1(
            "user",
            from_g1,
            g1_action,
            to_g1,
            vec![StoreOp::new(StoreAccess::Write, StoreId::S1Session)],
        );
        self.record_g2(
            "user",
            G2Node::SearchInput,
            "type_or_nav",
            G2Node::SearchInput,
            vec![StoreOp::new(StoreAccess::Write, StoreId::S1Session)],
        );
        if !defer_query {
            self.run_query_with(module_id, query);
        }
    }

    pub fn push_text(&mut self, text: &str) {
        let Some(s) = self.session.as_ref() else {
            return;
        };
        let mut input = s.raw_input.clone();
        input.push_str(text);
        self.input_changed(input);
    }

    pub fn backspace(&mut self) {
        let Some(s) = self.session.as_ref() else {
            return;
        };
        let mut input = s.raw_input.clone();
        input.pop();
        self.input_changed(input);
    }

    /// 粘贴允许 Unicode(IME 禁用只针对 composition)。
    pub fn paste(&mut self, text: &str) {
        let cleaned: String = text
            .chars()
            .map(|c| {
                if c == '\n' || c == '\r' || c == '\t' {
                    ' '
                } else {
                    c
                }
            })
            .collect();
        // 不 trim:前导/尾随空格可能是用户有意粘贴的(接在已有输入后)。
        self.push_text(&cleaned);
    }

    pub fn select_next(&mut self) {
        let ctx = self.core_scope_ctx();
        if state_graph::check_search_mutation(
            ctx,
            "user",
            "select_next",
            Some(&mut self.graph_trace),
        )
        .is_err()
        {
            return;
        }
        let Some(s) = self.session.as_mut() else {
            return;
        };
        if s.results.is_empty() {
            s.selected = None;
            return;
        }
        s.selection_explicit = true;
        s.selected = Some(match s.selected {
            Some(i) => (i + 1).min(s.results.len() - 1),
            None => 0,
        });
        self.record_g2(
            "user",
            G2Node::SearchInput,
            "type_or_nav",
            G2Node::SearchInput,
            vec![StoreOp::new(StoreAccess::Write, StoreId::S1Session)],
        );
    }

    pub fn select_prev(&mut self) {
        let ctx = self.core_scope_ctx();
        if state_graph::check_search_mutation(
            ctx,
            "user",
            "select_prev",
            Some(&mut self.graph_trace),
        )
        .is_err()
        {
            return;
        }
        let Some(s) = self.session.as_mut() else {
            return;
        };
        if s.results.is_empty() {
            s.selected = None;
            return;
        }
        s.selection_explicit = true;
        s.selected = Some(match s.selected {
            Some(i) => i.saturating_sub(1),
            None => 0,
        });
        self.record_g2(
            "user",
            G2Node::SearchInput,
            "type_or_nav",
            G2Node::SearchInput,
            vec![StoreOp::new(StoreAccess::Write, StoreId::S1Session)],
        );
    }

    /// 直接跳转到指定结果下标（供 UI 首尾循环翻页、鼠标单击预览与 `⌘1–⌘9` 直达复用）。
    pub fn select_index(&mut self, index: usize) {
        let ctx = self.core_scope_ctx();
        if state_graph::check_search_mutation(
            ctx,
            "user",
            "select_index",
            Some(&mut self.graph_trace),
        )
        .is_err()
        {
            return;
        }
        let Some(s) = self.session.as_mut() else {
            return;
        };
        if s.results.is_empty() {
            s.selected = None;
            return;
        }
        s.selection_explicit = true;
        s.selected = Some(index.min(s.results.len() - 1));
        self.record_g2(
            "user",
            G2Node::SearchInput,
            "type_or_nav",
            G2Node::SearchInput,
            vec![StoreOp::new(StoreAccess::Write, StoreId::S1Session)],
        );
    }

    /// 读取当前选中项的可用动作列表（支持全局混搜时按条目真实归属模块查询）。
    pub fn selected_actions(&self) -> Vec<ActionDescriptor> {
        let Some(s) = self.session.as_ref() else {
            return Vec::new();
        };
        let Some(item) = s.selected_item() else {
            return Vec::new();
        };
        let owner = item.owner().unwrap_or(&s.active_module);
        self.registry
            .module(owner)
            .map(|m| m.actions(item))
            .unwrap_or_default()
    }

    /// 若当前选中项存在匹配 `shortcut` 的动作，直接执行该动作并返回 true（免进 Tab 二级菜单）。
    pub fn activate_selected_shortcut(&mut self, shortcut: Shortcut) -> bool {
        let ctx = self.core_scope_ctx();
        if state_graph::check_search_mutation(
            ctx,
            "user",
            "activate_shortcut",
            Some(&mut self.graph_trace),
        )
        .is_err()
        {
            return false;
        }
        let action_id = self
            .selected_actions()
            .into_iter()
            .find(|a| a.shortcut == Some(shortcut))
            .map(|a| a.id);
        let Some(id) = action_id else {
            return false;
        };
        self.activate_with(id, ActivationOrigin::SearchInput);
        true
    }

    // ------------------------------------------------------------------
    // 次级动作菜单(Tab 打开):状态在 session 上,键盘路由由
    // UI 按 in_action_menu() 决定(同设置页模式)。
    // ------------------------------------------------------------------

    /// Tab:对选中项快照 Module::actions 并打开菜单。无选中项或
    /// 模块返回空动作列表时不打开。
    pub fn open_action_menu(&mut self) {
        let opened = self
            .session
            .as_ref()
            .is_some_and(|s| s.action_menu.is_some() || s.inline_prompt.is_some());
        if opened {
            return;
        }
        let Some((module_id, item)) = self.session.as_ref().and_then(|s| {
            let item = s.selected_item()?.clone();
            let owner = item
                .owner()
                .cloned()
                .unwrap_or_else(|| s.active_module.clone());
            Some((owner, item))
        }) else {
            return;
        };
        let Some(module) = self.registry.module(&module_id) else {
            return;
        };
        let actions = module.actions(&item);
        if actions.is_empty() {
            return;
        }
        let item_title = module.present(&item).title;
        if let Some(s) = self.session.as_mut() {
            s.selection_explicit = true;
            s.action_menu = Some(ActionMenuState {
                actions,
                selected: 0,
                item_title,
            });
            self.graph_trace.record(TransitionEntry {
                subgraph: SubgraphId::G2FocusOverlay,
                actor: "user".to_owned(),
                from_node: G2Node::SearchInput.node_id().to_owned(),
                action: "open_action_menu".to_owned(),
                to_node: G2Node::ActionMenuOverlay.node_id().to_owned(),
                outcome: TransitionOutcome::Allowed,
                effects: vec![StoreOp::new(StoreAccess::Read, StoreId::S1Session)],
            });
        }
    }

    pub fn close_action_menu(&mut self) {
        if let Some(s) = self.session.as_mut()
            && s.action_menu.take().is_some()
        {
            self.graph_trace.record(TransitionEntry {
                subgraph: SubgraphId::G2FocusOverlay,
                actor: "user".to_owned(),
                from_node: G2Node::ActionMenuOverlay.node_id().to_owned(),
                action: "menu_close".to_owned(),
                to_node: G2Node::SearchInput.node_id().to_owned(),
                outcome: TransitionOutcome::Allowed,
                effects: Vec::new(),
            });
        }
    }

    pub fn in_action_menu(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|s| s.action_menu.is_some())
    }

    pub fn action_menu_select_next(&mut self) {
        let Some(menu) = self.session.as_mut().and_then(|s| s.action_menu.as_mut()) else {
            return;
        };
        menu.selected = (menu.selected + 1).min(menu.actions.len().saturating_sub(1));
        self.record_g2(
            "user",
            G2Node::ActionMenuOverlay,
            "menu_nav",
            G2Node::ActionMenuOverlay,
            vec![StoreOp::new(StoreAccess::Read, StoreId::S1Session)],
        );
    }

    pub fn action_menu_select_prev(&mut self) {
        let Some(menu) = self.session.as_mut().and_then(|s| s.action_menu.as_mut()) else {
            return;
        };
        menu.selected = menu.selected.saturating_sub(1);
        self.record_g2(
            "user",
            G2Node::ActionMenuOverlay,
            "menu_nav",
            G2Node::ActionMenuOverlay,
            vec![StoreOp::new(StoreAccess::Read, StoreId::S1Session)],
        );
    }

    /// 菜单的 UI 行模型(Core 出模型,UI 只渲染,同设置页)。
    pub fn action_menu_model(&self) -> Option<ActionMenuModel> {
        let menu = self.session.as_ref()?.action_menu.as_ref()?;
        Some(ActionMenuModel {
            item_title: menu.item_title.clone(),
            rows: menu
                .actions
                .iter()
                .map(|a| ActionMenuRow {
                    label: a.label.clone(),
                    shortcut: a.shortcut.map(Shortcut::display_keycap),
                })
                .collect(),
            selected: menu.selected,
        })
    }

    // ------------------------------------------------------------------
    // 协议级单行行内输入浮层（G2::InlinePromptOverlay，例如修改别名）
    // ------------------------------------------------------------------

    pub fn in_inline_prompt(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|s| s.inline_prompt.is_some())
    }

    pub fn inline_prompt_model(&self) -> Option<InlinePromptModel> {
        let prompt = self.session.as_ref()?.inline_prompt.as_ref()?;
        Some(InlinePromptModel {
            item_title: prompt.item_title.clone(),
            title: prompt.title.clone(),
            placeholder: prompt.placeholder.clone(),
            initial_value: prompt.initial_value.clone(),
        })
    }

    pub fn cancel_inline_prompt(&mut self) {
        if let Some(s) = self.session.as_mut()
            && s.inline_prompt.take().is_some()
        {
            self.graph_trace.record(TransitionEntry {
                subgraph: SubgraphId::G2FocusOverlay,
                actor: "user".to_owned(),
                from_node: G2Node::InlinePromptOverlay.node_id().to_owned(),
                action: "prompt_cancel".to_owned(),
                to_node: G2Node::SearchInput.node_id().to_owned(),
                outcome: TransitionOutcome::Allowed,
                effects: Vec::new(),
            });
        }
    }

    pub fn submit_inline_prompt(&mut self, text: String) {
        let Some(s) = self.session.as_mut() else {
            return;
        };
        if s.activation_in_flight {
            return;
        }
        let Some(prompt) = s.inline_prompt.take() else {
            return;
        };
        let owner_id = prompt
            .item
            .owner()
            .cloned()
            .unwrap_or_else(|| s.active_module.clone());
        let ticket = ActivationTicket {
            session_id: s.id,
            module_id: owner_id.clone(),
            module_epoch: self.registry.epoch(&owner_id).unwrap_or(0),
        };
        let Some(module) = self.registry.module_mut(&ticket.module_id) else {
            return;
        };
        s.activation_in_flight = true;
        s.activation_origin = ActivationOrigin::InlinePromptOverlay;
        s.pending_activation_item = Some((prompt.item.clone(), prompt.item_title.clone()));
        let fut = module.submit_prompt(&prompt.item, prompt.submit_action, text);
        self.record_g5(
            "user",
            G5Node::Dormant,
            "dispatch_activate",
            G5Node::Activating,
            vec![StoreOp::new(StoreAccess::Read, StoreId::S1Session)],
        );
        let tx = self.event_tx.clone();
        self.spawner.spawn(Box::pin(async move {
            let outcome = fut.await;
            let _ = tx.unbounded_send(CoreEvent::ActivationCompleted { ticket, outcome });
        }));
    }

    // ------------------------------------------------------------------
    // Query / Activation
    // ------------------------------------------------------------------

    /// Input Routing:Core 只解析 Module Trigger;
    /// trigger 之后的剩余输入原样交给 Module(如 `ext:pdf` 语义不属于 Core)。
    /// 触发词取生效值(设置覆盖 ?? 模块声明,§128)。
    fn route(&self, input: &str) -> (ModuleId, String) {
        // 最长的有效匹配优先:主触发词与别名均参与路由。
        if let Some((_, id, query)) = self
            .registry
            .launcher_descriptors()
            .flat_map(|(id, descriptor)| {
                let mut triggers = Vec::new();
                if let Some(primary) = self.effective_trigger_of(id, descriptor.trigger.as_deref())
                {
                    triggers.push(primary);
                }
                for alias in descriptor.aliases {
                    if !triggers.contains(&alias) {
                        triggers.push(alias);
                    }
                }
                triggers.into_iter().map(move |t| (id.clone(), t))
            })
            .filter_map(|(id, trigger)| {
                let query = match_trigger(input, &trigger)?;
                Some((trigger.len(), id, query))
            })
            .reduce(|best, cur| if cur.0 > best.0 { cur } else { best })
        {
            return (id, query);
        }
        // 不变量:session 存在 ⇒ 默认模块存在——open_session 在无默认
        // 模块时根本不开 session,§65 又保证 AppModule 不可禁用。
        let default = self
            .registry
            .default_module()
            .cloned()
            .expect("registry has no default module");
        (default, input.to_string())
    }

    /// 生效触发词 = 设置值(非空)?? 模块声明值(§128)。
    /// 空值只会来自手工改坏的 settings.tsv(设置事务拒绝空),
    /// 按"未设置"处理、回落声明值——自愈,不把模块入口弄丢。
    fn effective_trigger_of(&self, id: &ModuleId, declared: Option<&str>) -> Option<String> {
        let key = format!("module.{}.trigger", id.as_str());
        match self.settings.value(&key) {
            Some(SettingValue::String(s)) if !s.is_empty() => Some(s.clone()),
            _ => declared.map(str::to_string),
        }
    }

    /// 触发词校验(§128):非空、无空白、长度封顶、不与其他模块的
    /// 生效触发词冲突。纯 Core 校验——触发词不走模块 try_apply。
    fn validate_trigger(&self, self_key: &str, candidate: &str) -> Result<(), String> {
        if candidate.is_empty() {
            return Err("触发词不能为空".into());
        }
        if candidate.chars().any(char::is_whitespace) {
            return Err("触发词不能包含空白字符".into());
        }
        if candidate.chars().count() > 16 {
            return Err("触发词最长 16 个字符".into());
        }
        let self_id = module_id_of(self_key);
        for (id, descriptor) in self.registry.launcher_descriptors() {
            if self_id.as_ref() == Some(id) {
                continue;
            }
            if let Some(other) = self.effective_trigger_of(id, descriptor.trigger.as_deref())
                && other == candidate
            {
                return Err(format!(
                    "触发词 \"{candidate}\" 已被模块 {} 使用",
                    id.as_str()
                ));
            }
            if descriptor.aliases.iter().any(|a| a == candidate) {
                return Err(format!(
                    "触发词 \"{candidate}\" 与模块 {} 的别名冲突",
                    id.as_str()
                ));
            }
        }
        Ok(())
    }

    /// 外部数据源重扫完成后刷新当前查询。不能抢焦点、关闭浮层或让旧查询覆盖新数据。
    pub fn refresh_module_results(&mut self, module: &ModuleId) {
        let Some(s) = self.session.as_mut() else {
            return;
        };
        if !self.visible
            || self.settings_view.is_some()
            || s.query_deferred
            || s.activation_in_flight
            || s.action_menu.is_some()
            || s.inline_prompt.is_some()
            || !s.query_participants.contains(module)
        {
            return;
        }
        s.generation += 1;
        s.results.clear();
        s.selected = None;
        s.selection_explicit = false;
        self.run_query();
    }

    fn run_query(&mut self) {
        let Some((module_id, query)) = self
            .session
            .as_ref()
            .map(|s| (s.active_module.clone(), s.raw_input.clone()))
        else {
            return;
        };
        self.run_query_with(module_id, query);
    }

    fn run_query_with(&mut self, module_id: ModuleId, query: String) {
        let Some((session_id, generation)) = self.session.as_ref().map(|s| (s.id, s.generation))
        else {
            return;
        };
        let is_default_route = self.registry.default_module() == Some(&module_id);
        let mut participants = vec![module_id.clone()];
        // 非空默认无前缀查询自动并发纳入声明了 `participate_in_global_search` 的模块（如 Chrome 书签/收藏夹）。
        if is_default_route && !query.trim().is_empty() {
            for (id, desc) in self.registry.launcher_descriptors() {
                if *id != module_id && desc.participate_in_global_search {
                    participants.push(id.clone());
                }
            }
        }
        {
            let s = self.session.as_mut().expect("session checked above");
            s.query_deferred = false;
            s.query_participants = participants.clone();
            s.pending_query_modules = participants.iter().cloned().collect();
            s.merged_batches.clear();
            s.results_pending = true;
        }
        for target_id in participants {
            let ticket = QueryTicket {
                session_id,
                module_id: target_id.clone(),
                module_epoch: self.registry.epoch(&target_id).unwrap_or(0),
                generation,
            };
            let ctx = QueryContext {
                query: query.clone(),
                result_limit: self.config.result_limit,
            };
            let Some(module) = self.registry.module_mut(&target_id) else {
                if let Some(s) = self.session.as_mut() {
                    s.pending_query_modules.remove(&target_id);
                    s.results_pending = !s.pending_query_modules.is_empty();
                }
                continue;
            };
            // 创建 Future 必须 < 1 ms、不得触碰 IO;真正的执行在 executor 上。
            let fut = module.query(ctx);
            self.record_g5(
                &format!("module:{}", ticket.module_id),
                G5Node::Dormant,
                "dispatch_query",
                G5Node::QueryPending,
                vec![StoreOp::new(StoreAccess::Read, StoreId::S1Session)],
            );
            let tx = self.event_tx.clone();
            self.spawner.spawn(Box::pin(async move {
                let result = fut.await;
                let _ = tx.unbounded_send(CoreEvent::QueryCompleted { ticket, result });
            }));
        }
    }

    pub fn activate_selected(&mut self) {
        let ctx = self.core_scope_ctx();
        if state_graph::check_search_mutation(
            ctx,
            "user",
            "activate_selected",
            Some(&mut self.graph_trace),
        )
        .is_err()
        {
            return;
        }
        self.activate_with(ActionId::PRIMARY, ActivationOrigin::SearchInput);
    }

    /// Enter on 动作菜单:以菜单选中的 ActionId 激活当前选中项。
    /// 菜单先关——失败时用户看到的是结果列表 + 错误横幅。
    pub fn activate_action_menu_selection(&mut self) {
        let Some(s) = self.session.as_mut() else {
            return;
        };
        let Some(menu) = s.action_menu.take() else {
            return;
        };
        let Some(action) = menu.actions.get(menu.selected).map(|a| a.id) else {
            return;
        };
        self.activate_with(action, ActivationOrigin::ActionMenuOverlay);
    }

    fn activate_with(&mut self, action: ActionId, origin: ActivationOrigin) {
        let Some(s) = self.session.as_mut() else {
            return;
        };
        if s.activation_in_flight {
            return;
        }
        let Some(item) = s.selected_item().cloned() else {
            return;
        };
        let owner_id = item
            .owner()
            .cloned()
            .unwrap_or_else(|| s.active_module.clone());
        let ticket = ActivationTicket {
            session_id: s.id,
            module_id: owner_id.clone(),
            module_epoch: self.registry.epoch(&owner_id).unwrap_or(0),
        };
        // 先取模块再置 flag:查找失败提前返回时不会有 completion
        // 事件来复位,flag 会卡死本 session 的 Enter(今天不可达,
        // 但顺序必须防御)。
        let Some(module) = self.registry.module_mut(&ticket.module_id) else {
            return;
        };
        let item_title = module.present(&item).title;
        s.activation_in_flight = true;
        s.activation_origin = origin;
        s.pending_activation_item = Some((item.clone(), item_title));
        let fut = module.activate(&item, action);
        self.record_g5(
            "user",
            G5Node::Dormant,
            "dispatch_activate",
            G5Node::Activating,
            vec![StoreOp::new(StoreAccess::Read, StoreId::S1Session)],
        );
        let tx = self.event_tx.clone();
        self.spawner.spawn(Box::pin(async move {
            let outcome = fut.await;
            let _ = tx.unbounded_send(CoreEvent::ActivationCompleted { ticket, outcome });
        }));
    }

    // ------------------------------------------------------------------
    // 事件处理(ticket 校验; activation 处置)
    // ------------------------------------------------------------------

    /// 处理一个回流事件。返回 true 表示可见状态发生了变化(UI 应重绘)。
    pub fn handle_event(&mut self, event: CoreEvent) -> bool {
        match event {
            CoreEvent::QueryCompleted { ticket, result } => {
                self.on_query_completed(&ticket, result)
            }
            CoreEvent::ActivationCompleted { ticket, outcome } => {
                self.on_activation_completed(&ticket, outcome)
            }
            CoreEvent::ModuleEvent {
                module_id,
                module_epoch,
                event,
            } => self.on_module_event(&module_id, module_epoch, event),
            CoreEvent::Host(host) => {
                self.on_host_event(host);
                true
            }
        }
    }

    fn on_query_completed(&mut self, ticket: &QueryTicket, result: QueryResult) -> bool {
        let actor = format!("module:{}", ticket.module_id);
        let Some(s) = self.session.as_mut() else {
            self.record_g5(
                &actor,
                G5Node::QueryPending,
                "discard_stale_ticket",
                G5Node::StaleDiscarded,
                Vec::new(),
            );
            self.record_g5(
                &actor,
                G5Node::StaleDiscarded,
                "return_dormant",
                G5Node::Dormant,
                Vec::new(),
            );
            return false;
        };
        // 四项全部匹配才接受。epoch 与对应模块当前值比较——
        // reload 之后旧实例的结果必死。
        let current_epoch = self.registry.epoch(&ticket.module_id).unwrap_or(u64::MAX);
        let is_participant =
            s.query_participants.contains(&ticket.module_id) || ticket.module_id == s.active_module;
        if ticket.session_id != s.id
            || !is_participant
            || ticket.module_epoch != current_epoch
            || ticket.generation != s.generation
        {
            self.record_g5(
                &actor,
                G5Node::QueryPending,
                "discard_stale_ticket",
                G5Node::StaleDiscarded,
                Vec::new(),
            );
            self.record_g5(
                &actor,
                G5Node::StaleDiscarded,
                "return_dormant",
                G5Node::Dormant,
                Vec::new(),
            );
            return false;
        }
        s.pending_query_modules.remove(&ticket.module_id);
        let multi = s.query_participants.len() > 1;
        // 同一轮混搜里另一模块的增量回执不会替换菜单所属的条目快照。
        let menu_item_unchanged = s.action_menu.is_some()
            && s.selected_item()
                .and_then(ModuleItem::owner)
                .is_some_and(|id| id != &ticket.module_id && s.merged_batches.contains_key(id));
        // 附加源不可用时也要完成汇总。否则先到的默认模块兜底项会一直被隐藏。
        let result = match result {
            Err(_) if multi && ticket.module_id != s.active_module => {
                Ok(QueryResponse { items: Vec::new() })
            }
            other => other,
        };
        match result {
            Ok(resp) => {
                let owned: Vec<ModuleItem> = resp
                    .items
                    .into_iter()
                    .map(|it| it.with_owner(ticket.module_id.clone()))
                    .collect();
                s.merged_batches.insert(ticket.module_id.clone(), owned);
                if ticket.module_id == s.active_module {
                    s.error = None;
                }
                let mut combined: Vec<ModuleItem> = if !multi {
                    s.merged_batches
                        .get(&ticket.module_id)
                        .cloned()
                        .unwrap_or_default()
                } else {
                    let mut tagged: Vec<(i32, bool, usize, ModuleItem)> = Vec::new();
                    let mut seq = 0usize;
                    for pid in &s.query_participants {
                        let is_primary = *pid == s.active_module;
                        if let Some(batch) = s.merged_batches.get(pid) {
                            for it in batch {
                                tagged.push((it.score(), is_primary, seq, it.clone()));
                                seq += 1;
                            }
                        }
                    }
                    // 仅当全部混搜模块都没有正向命中时才保留负分兜底项（如默认浏览器搜索）
                    let has_real_match = tagged.iter().any(|(score, _, _, _)| *score >= 0);
                    // 书签还未返回时不能先显示并允许回车激活网络搜索兜底。
                    if has_real_match || !s.pending_query_modules.is_empty() {
                        tagged.retain(|(score, _, _, _)| *score >= 0);
                    }
                    tagged.sort_by(|a, b| {
                        b.0.cmp(&a.0)
                            .then_with(|| b.1.cmp(&a.1))
                            .then_with(|| a.2.cmp(&b.2))
                    });
                    tagged.into_iter().map(|(_, _, _, it)| it).collect()
                };
                // 混搜的第二批结果可能插到首位。用户主动选择后，跟随同一模块的
                // 同一条目，未操作时则仍让最高分结果排在光标下。
                let retained = s
                    .selected_item()
                    .filter(|_| s.selection_explicit)
                    .and_then(|old| {
                        combined
                            .iter()
                            .position(|item| item.owner() == old.owner() && item.id() == old.id())
                    })
                    .and_then(|pos| {
                        // 新的高分条目占满上限时，保留已选条目在最后一个位置。
                        let last = self.config.result_limit.checked_sub(1)?;
                        let slot = pos.min(last);
                        combined.swap(slot, pos);
                        Some(slot)
                    });
                combined.truncate(self.config.result_limit);
                s.selection_explicit = retained.is_some();
                s.selected = retained.or_else(|| (!combined.is_empty()).then_some(0));
                s.results = combined;
            }
            Err(e) => {
                s.merged_batches.remove(&ticket.module_id);
                if !multi {
                    s.results.clear();
                    s.selected = None;
                    s.selection_explicit = false;
                }
                s.error = Some(e);
            }
        }
        // 所有参与模块都返回后彻底清除 pending 态。
        s.results_pending = !s.pending_query_modules.is_empty();
        // 菜单对应条目被替换时关闭旧菜单。行内输入持有独立快照，不受后台刷新影响。
        if !menu_item_unchanged || !s.selection_explicit {
            s.action_menu = None;
        }
        if !s.results_pending {
            self.record_g5(
                &actor,
                G5Node::QueryPending,
                "commit_fresh_query",
                G5Node::Dormant,
                vec![StoreOp::new(StoreAccess::Write, StoreId::S1Session)],
            );
        }
        true
    }

    fn on_activation_completed(
        &mut self,
        ticket: &ActivationTicket,
        outcome: ModuleOutcome,
    ) -> bool {
        let actor = format!("module:{}", ticket.module_id);
        // usage 总是记录(激活真实发生过)。
        if let Some(req) = &outcome.usage {
            self.usage.record(&ticket.module_id, req);
        }
        // session 处置只对发起它的那个 session 生效。
        let Some(s) = self.session.as_mut() else {
            self.record_g5(
                &actor,
                G5Node::Activating,
                "activation_stale",
                G5Node::StaleDiscarded,
                vec![StoreOp::new(StoreAccess::Write, StoreId::S3Usage)],
            );
            self.record_g5(
                &actor,
                G5Node::StaleDiscarded,
                "return_dormant",
                G5Node::Dormant,
                Vec::new(),
            );
            return false;
        };
        if ticket.session_id != s.id {
            self.record_g5(
                &actor,
                G5Node::Activating,
                "activation_stale",
                G5Node::StaleDiscarded,
                vec![StoreOp::new(StoreAccess::Write, StoreId::S3Usage)],
            );
            self.record_g5(
                &actor,
                G5Node::StaleDiscarded,
                "return_dormant",
                G5Node::Dormant,
                Vec::new(),
            );
            return false;
        }
        s.activation_in_flight = false;
        let origin = std::mem::take(&mut s.activation_origin);
        let pending_item = s.pending_activation_item.take();
        // epoch 失配(模块 reload 换过实例):处置是旧实例激活的意图,
        // 不落到当前实例上;flag 已复位、usage 已记录(§96 三元绑定)。
        let current_epoch = self.registry.epoch(&ticket.module_id).unwrap_or(u64::MAX);
        if ticket.module_epoch != current_epoch {
            self.record_g5(
                &actor,
                G5Node::Activating,
                "activation_stale",
                G5Node::StaleDiscarded,
                vec![StoreOp::new(StoreAccess::Write, StoreId::S3Usage)],
            );
            self.record_g5(
                &actor,
                G5Node::StaleDiscarded,
                "return_dormant",
                G5Node::Dormant,
                Vec::new(),
            );
            return true;
        }
        let from_g1 = self.g1_node();
        match &outcome.status {
            OutcomeStatus::Success => {
                self.record_g5(
                    &actor,
                    G5Node::Activating,
                    "activation_ok",
                    G5Node::Dormant,
                    vec![
                        StoreOp::new(StoreAccess::Write, StoreId::S3Usage),
                        StoreOp::new(StoreAccess::AsyncCommit, StoreId::S6HostSystem),
                    ],
                );
                if let Some(prompt) = outcome.prompt {
                    if let Some((item, item_title)) = pending_item {
                        if let Some(s) = self.session.as_mut() {
                            s.action_menu = None;
                            s.inline_prompt = Some(InlinePromptState {
                                item,
                                item_title,
                                title: prompt.title,
                                placeholder: prompt.placeholder,
                                initial_value: prompt.initial_value,
                                submit_action: prompt.submit_action,
                            });
                        }
                        match origin {
                            ActivationOrigin::ActionMenuOverlay => {
                                self.record_g2(
                                    &actor,
                                    G2Node::ActionMenuOverlay,
                                    "menu_activate",
                                    G2Node::InlinePromptOverlay,
                                    vec![StoreOp::new(StoreAccess::Read, StoreId::S1Session)],
                                );
                            }
                            ActivationOrigin::SearchInput
                            | ActivationOrigin::InlinePromptOverlay => {
                                self.record_g2(
                                    &actor,
                                    G2Node::SearchInput,
                                    "open_inline_prompt",
                                    G2Node::InlinePromptOverlay,
                                    vec![StoreOp::new(StoreAccess::Read, StoreId::S1Session)],
                                );
                            }
                        }
                    }
                } else if let Some((target_module, initial_query)) = outcome.switch_module {
                    match origin {
                        ActivationOrigin::ActionMenuOverlay => {
                            self.record_g2(
                                &actor,
                                G2Node::ActionMenuOverlay,
                                "menu_activate",
                                G2Node::SearchInput,
                                vec![StoreOp::new(
                                    StoreAccess::AsyncCommit,
                                    StoreId::S6HostSystem,
                                )],
                            );
                        }
                        ActivationOrigin::InlinePromptOverlay => {
                            self.record_g2(
                                &actor,
                                G2Node::InlinePromptOverlay,
                                "prompt_submit",
                                G2Node::SearchInput,
                                Vec::new(),
                            );
                        }
                        ActivationOrigin::SearchInput => {}
                    }
                    if self.registry.module(&target_module).is_some() {
                        self.apply_input(
                            initial_query.clone(),
                            target_module,
                            initial_query,
                            false,
                        );
                    }
                } else if outcome.session == SessionDisposition::Close {
                    if self.session.take().is_some() {
                        self.visible = false;
                        self.focused = false;
                        let g1_action = g1_activate_close_action(from_g1);
                        self.record_g1(
                            &actor,
                            from_g1,
                            g1_action,
                            G1Node::Hidden,
                            vec![
                                StoreOp::new(StoreAccess::Write, StoreId::S3Usage),
                                StoreOp::new(StoreAccess::AsyncCommit, StoreId::S6HostSystem),
                            ],
                        );
                        match origin {
                            ActivationOrigin::ActionMenuOverlay => {
                                self.record_g2(
                                    &actor,
                                    G2Node::ActionMenuOverlay,
                                    "menu_activate",
                                    G2Node::Inactive,
                                    vec![StoreOp::new(
                                        StoreAccess::AsyncCommit,
                                        StoreId::S6HostSystem,
                                    )],
                                );
                            }
                            ActivationOrigin::InlinePromptOverlay => {
                                self.record_g2(
                                    &actor,
                                    G2Node::InlinePromptOverlay,
                                    "prompt_submit",
                                    G2Node::Inactive,
                                    vec![StoreOp::new(
                                        StoreAccess::AsyncCommit,
                                        StoreId::S6HostSystem,
                                    )],
                                );
                            }
                            ActivationOrigin::SearchInput => {
                                self.record_g2(
                                    &actor,
                                    G2Node::SearchInput,
                                    "deactivate",
                                    G2Node::Inactive,
                                    Vec::new(),
                                );
                            }
                        }
                        self.effects.push(CoreEffect::HideLauncher);
                    }
                    if outcome.post_close == PostCloseAction::Paste {
                        self.effects.push(CoreEffect::PasteToPreviousApp);
                    }
                } else {
                    if let Some(action) = outcome.trace_action {
                        self.record_g1(&actor, from_g1, action, from_g1, Vec::new());
                    }
                    match origin {
                        ActivationOrigin::ActionMenuOverlay => {
                            self.record_g2(
                                &actor,
                                G2Node::ActionMenuOverlay,
                                "menu_activate",
                                G2Node::SearchInput,
                                vec![StoreOp::new(
                                    StoreAccess::AsyncCommit,
                                    StoreId::S6HostSystem,
                                )],
                            );
                        }
                        ActivationOrigin::InlinePromptOverlay => {
                            self.record_g2(
                                &actor,
                                G2Node::InlinePromptOverlay,
                                "prompt_submit",
                                G2Node::SearchInput,
                                vec![
                                    StoreOp::new(StoreAccess::Write, StoreId::S4Clipboard),
                                    StoreOp::new(StoreAccess::Write, StoreId::S5Favorites),
                                ],
                            );
                        }
                        ActivationOrigin::SearchInput => {}
                    }
                    if outcome.refresh_query {
                        if let Some(s) = self.session.as_mut() {
                            s.generation += 1;
                        }
                        self.run_query();
                    }
                }
            }
            OutcomeStatus::Failed(e) => {
                let err_text = e.to_string();
                let is_timeout =
                    err_text.contains("超时") || err_text.to_ascii_lowercase().contains("timeout");
                if is_timeout {
                    self.record_g5(
                        &actor,
                        G5Node::Activating,
                        "script_timeout",
                        G5Node::ScriptTimedOut,
                        vec![StoreOp::new(
                            StoreAccess::AsyncCommit,
                            StoreId::S6HostSystem,
                        )],
                    );
                    self.record_g5(
                        &actor,
                        G5Node::ScriptTimedOut,
                        "return_dormant",
                        G5Node::Dormant,
                        Vec::new(),
                    );
                } else {
                    self.record_g5(
                        &actor,
                        G5Node::Activating,
                        "activation_ok",
                        G5Node::Dormant,
                        vec![StoreOp::new(
                            StoreAccess::AsyncCommit,
                            StoreId::S6HostSystem,
                        )],
                    );
                }
                match origin {
                    ActivationOrigin::ActionMenuOverlay => {
                        self.record_g2(
                            &actor,
                            G2Node::ActionMenuOverlay,
                            "menu_activate",
                            G2Node::SearchInput,
                            vec![StoreOp::new(
                                StoreAccess::AsyncCommit,
                                StoreId::S6HostSystem,
                            )],
                        );
                    }
                    ActivationOrigin::InlinePromptOverlay => {
                        self.record_g2(
                            &actor,
                            G2Node::InlinePromptOverlay,
                            "prompt_submit",
                            G2Node::SearchInput,
                            Vec::new(),
                        );
                    }
                    ActivationOrigin::SearchInput => {}
                }
                // 失败默认 KeepOpen + 错误展示。
                if let Some(s) = self.session.as_mut() {
                    s.error = Some(e.clone());
                }
            }
        }
        true
    }

    fn on_module_event(
        &mut self,
        module_id: &ModuleId,
        module_epoch: u64,
        event: ModuleEvent,
    ) -> bool {
        let Some(s) = self.session.as_ref() else {
            return false;
        };
        // epoch 与 registry 当前值比较,旧实例事件一律丢弃;
        // 非 active module 同样丢弃。
        let current_epoch = self.registry.epoch(module_id).unwrap_or(u64::MAX);
        let active_or_participant =
            *module_id == s.active_module || s.query_participants.contains(module_id);
        if !active_or_participant || module_epoch != current_epoch {
            return false;
        }
        match event {
            ModuleEvent::PresentationInvalidated { items } => {
                // 只关心当前可见的 item;命中则 UI 需要重跑 present()。
                items.iter().any(|id| s.contains_item(*id))
            }
        }
    }

    fn on_host_event(&mut self, host: HostEvent) {
        match host {
            HostEvent::HotkeyPressed => self.hotkey_pressed(),
            HostEvent::ShowRequested => self.show_requested(),
            HostEvent::OpenWithInput(prefix) => self.open_with_input(prefix),
            HostEvent::FocusLost => self.focus_lost(),
            HostEvent::FocusGained => self.focus_gained(),
            HostEvent::OpenSettings => self.open_settings(),
            HostEvent::QuitRequested => {
                let from = self.g1_node();
                self.session = None;
                self.settings_view = None;
                self.visible = false;
                self.focused = false;
                self.record_g1("host", from, "quit", G1Node::Hidden, Vec::new());
                for id in self.registry.ids() {
                    if let Some(module) = self.registry.module_mut(&id) {
                        module.unload();
                    }
                }
                self.usage.flush();
                self.effects.push(CoreEffect::QuitApplication);
            }
        }
    }

    // ------------------------------------------------------------------
    // 供 UI 读取
    // ------------------------------------------------------------------

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    /// 当前 `G1` 表面与模态状态节点（单一真相）。
    pub fn g1_node(&self) -> G1Node {
        G1Node::from_core_state(
            self.visible,
            self.settings_view.is_some(),
            self.session.as_ref().map(|s| s.active_module.as_str()),
        )
    }

    /// Core 视角的 `G2` 焦点浮层节点（UI 会进一步细化 `SettingsTextEdit` / `HotkeyCapture`）。
    pub fn g2_core_node(&self) -> G2Node {
        if !self.visible {
            G2Node::Inactive
        } else if self.settings_view.is_some() {
            G2Node::SettingsNav
        } else if self.in_inline_prompt() {
            G2Node::InlinePromptOverlay
        } else if self.in_action_menu() {
            G2Node::ActionMenuOverlay
        } else if self.session.is_some() {
            G2Node::SearchInput
        } else {
            G2Node::Inactive
        }
    }

    /// 当前 `G5` 零常驻扩展与异步票据状态投影（真实运行时单源）。
    pub fn g5_node(&self) -> G5Node {
        match self.session.as_ref() {
            Some(s) if s.activation_in_flight => G5Node::Activating,
            Some(s) if s.results_pending => G5Node::QueryPending,
            _ => G5Node::Dormant,
        }
    }

    /// 有界状态图跃迁轨迹只读视图。
    pub fn graph_trace(&self) -> &TransitionTrace {
        &self.graph_trace
    }

    /// 供 UI 层记录 `G2` 瞬态浮层与 `G3` IME 生命周期的真实跃迁（共享 128 槽有界轨迹环）。
    pub fn record_transition(&mut self, entry: TransitionEntry) {
        self.graph_trace.record(entry);
    }

    fn core_scope_ctx(&self) -> AccessScopeContext {
        let g1 = self.g1_node();
        AccessScopeContext {
            g1,
            g2: self.g2_core_node(),
            g3: if g1 == G1Node::Hidden {
                G3Node::Restored
            } else if self.force_english() {
                G3Node::ForcedEnglish
            } else {
                G3Node::UserSwitchedIme
            },
        }
    }

    fn record_g1(
        &mut self,
        actor: &str,
        from: G1Node,
        action: &str,
        to: G1Node,
        effects: Vec<StoreOp>,
    ) {
        self.graph_trace.record(TransitionEntry {
            subgraph: SubgraphId::G1SurfaceModal,
            actor: actor.to_owned(),
            from_node: from.node_id().to_owned(),
            action: action.to_owned(),
            to_node: to.node_id().to_owned(),
            outcome: TransitionOutcome::Allowed,
            effects,
        });
    }

    fn record_g2(
        &mut self,
        actor: &str,
        from: G2Node,
        action: &str,
        to: G2Node,
        effects: Vec<StoreOp>,
    ) {
        self.graph_trace.record(TransitionEntry {
            subgraph: SubgraphId::G2FocusOverlay,
            actor: actor.to_owned(),
            from_node: from.node_id().to_owned(),
            action: action.to_owned(),
            to_node: to.node_id().to_owned(),
            outcome: TransitionOutcome::Allowed,
            effects,
        });
    }

    fn record_g5(
        &mut self,
        actor: &str,
        from: G5Node,
        action: &str,
        to: G5Node,
        effects: Vec<StoreOp>,
    ) {
        self.graph_trace.record(TransitionEntry {
            subgraph: SubgraphId::G5ExtAsyncTickets,
            actor: actor.to_owned(),
            from_node: from.node_id().to_owned(),
            action: action.to_owned(),
            to_node: to.node_id().to_owned(),
            outcome: TransitionOutcome::Allowed,
            effects,
        });
    }

    pub fn session(&self) -> Option<&SessionState> {
        self.session.as_ref()
    }

    /// 对条目归属模块（全局混搜时取 `item.owner()`，否则取 `active_module`）执行 present()。
    pub fn present(&self, item: &ModuleItem) -> Option<ResultPresentation> {
        let s = self.session.as_ref()?;
        let owner = item.owner().unwrap_or(&s.active_module);
        self.registry.module(owner).map(|m| m.present(item))
    }

    /// 取走待执行的 CoreEffect,由编排层执行。
    pub fn take_effects(&mut self) -> Vec<CoreEffect> {
        std::mem::take(&mut self.effects)
    }

    /// usage 查询(主要供测试与 Settings UI)。
    pub fn usage_stat(
        &self,
        module: &ModuleId,
        item_key: &str,
        action: ActionId,
    ) -> Option<UsageStat> {
        self.usage.stat(module, item_key, action)
    }

    /// 测试与 ReloadModule 策略用:替换模块实例并递增 epoch。
    /// 旧实例的在途 query / 事件随 epoch 失效;
    /// Core 不自动重查——session 中的旧结果保留到下一次输入变化。
    pub fn reload_module(&mut self, module: Box<dyn LauncherModule>) -> Result<(), ModuleError> {
        let id = module.descriptor().id.clone();
        if let Some(old) = self.registry.module_mut(&id) {
            old.unload();
        }
        self.registry.replace(module)?;
        let epoch = self.registry.epoch(&id).unwrap_or(0);
        let ctx = self.build_context(&id, epoch);
        self.registry
            .module_mut(&id)
            .ok_or_else(|| ModuleError::InvalidState(format!("module {id} vanished")))?
            .load(ctx)
    }
}

fn g1_transition_action(from: G1Node, to: G1Node) -> &'static str {
    match (from, to) {
        (G1Node::Hidden | G1Node::Settings, G1Node::SearchApp) => "open_session",
        (G1Node::Hidden | G1Node::Settings, G1Node::SearchClipboard) => "open_with_clipboard",
        (G1Node::Hidden | G1Node::Settings, G1Node::SearchFavorites) => "open_with_favorites",
        (G1Node::Hidden | G1Node::Settings, G1Node::SearchExt) => "open_with_ext",
        (_, G1Node::Settings) => "open_settings",
        (a, b) if a.is_search() && a == b => "edit_query",
        (_, G1Node::SearchApp) => "switch_app",
        (_, G1Node::SearchClipboard) => "switch_clipboard",
        (_, G1Node::SearchFavorites) => "switch_favorites",
        (_, G1Node::SearchExt) => "switch_ext",
        (G1Node::Settings, G1Node::Hidden) => "dismiss_settings",
        (_, G1Node::Hidden) => "close_or_blur",
    }
}

fn g1_activate_close_action(from: G1Node) -> &'static str {
    match from {
        G1Node::SearchApp => "activate_app",
        G1Node::SearchClipboard => "paste_or_copy",
        G1Node::SearchFavorites => "activate_favorite",
        G1Node::SearchExt => "invoke_ext",
        G1Node::Settings => "dismiss_settings",
        G1Node::Hidden => "close_or_blur",
    }
}

/// 触发词匹配规则:以字母/数字结尾的触发词(`b`、`ext`)必须由
/// 空白边界显式确认,否则 `baidu` 或裸 `b` 会被误当成模态切换;
/// 边界与其后的前导空白不进查询(`b  github` 的查询是 `github`)。
/// 以标点结尾的触发词(`/`)逐字前缀匹配,查询原样传递。
fn match_trigger(input: &str, trigger: &str) -> Option<String> {
    let rest = input.strip_prefix(trigger)?;
    let wordy = trigger.chars().last().is_some_and(char::is_alphanumeric);
    if wordy {
        return rest
            .chars()
            .next()
            .is_some_and(char::is_whitespace)
            .then(|| rest.trim_start().to_string());
    }
    Some(rest.to_string())
}

/// 动作菜单的 UI 行模型(Core 出模型,UI 只渲染,同设置页)。
pub struct ActionMenuModel {
    /// 菜单归属的选中项标题(UI 头部展示)。
    pub item_title: Arc<str>,
    pub rows: Vec<ActionMenuRow>,
    pub selected: usize,
}

pub struct ActionMenuRow {
    pub label: Arc<str>,
    /// 预格式化的快捷键提示(如 "Ctrl+Enter");模块未给则为 None。
    pub shortcut: Option<String>,
}

/// 协议级单行行内输入浮层的 UI 模型（Core 出模型，UI 只渲染）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InlinePromptModel {
    pub item_title: Arc<str>,
    pub title: Arc<str>,
    pub placeholder: Arc<str>,
    pub initial_value: String,
}

/// `module.<id>.<rest>` → ModuleId。
fn module_id_of(key: &str) -> Option<ModuleId> {
    let rest = key.strip_prefix("module.")?;
    let (id, _) = rest.split_once('.')?;
    Some(ModuleId::new(id))
}

/// sink 在 load 时绑定 (ModuleId, ModuleEpoch)。
struct CoreEventSink {
    tx: CoreEventSender,
    module_id: ModuleId,
    module_epoch: u64,
}

impl ModuleEventSend for CoreEventSink {
    fn send(&self, event: ModuleEvent) {
        let _ = self.tx.unbounded_send(CoreEvent::ModuleEvent {
            module_id: self.module_id.clone(),
            module_epoch: self.module_epoch,
            event,
        });
    }
}

/// 统一 logger 的最小实现(写 stderr;日志文件随后续迭代落地)。
struct StderrLogger {
    module: String,
}

impl ModuleLog for StderrLogger {
    fn log(&self, level: LogLevel, message: &str) {
        logln!("[{level:?}] [{}] {message}", self.module);
    }
}

#[cfg(test)]
mod tests {
    use super::match_trigger;

    #[test]
    fn wordy_trigger_requires_whitespace_confirmation() {
        // 裸触发词仍是普通查询,空白才确认模态
        assert_eq!(match_trigger("b", "b"), None);
        assert_eq!(match_trigger("b github", "b"), Some("github".to_string()));
        // 边界空白 trim,不进查询
        assert_eq!(match_trigger("b   github", "b"), Some("github".to_string()));
        // 无边界不命中:baidu 不能被 b 吞掉
        assert_eq!(match_trigger("baidu", "b"), None);
        assert_eq!(match_trigger("ext:pdf", "ext"), None);
        // 多字符词触发词同规则
        assert_eq!(match_trigger("ext pdf", "ext"), Some("pdf".to_string()));
    }

    #[test]
    fn punctuation_trigger_matches_verbatim() {
        assert_eq!(match_trigger("/", "/"), Some(String::new()));
        assert_eq!(
            match_trigger("/etc/hosts", "/"),
            Some("etc/hosts".to_string())
        );
        // 标点触发词不要求边界,也不 trim
        assert_eq!(match_trigger("/  x", "/"), Some("  x".to_string()));
    }
}
