//! `LauncherState` —— 持有 Core 状态机与 Rune 视图渲染快照。
//!
//! 严格遵循「绝不在 `poll()` 内同步唤醒 Waker」原则：后台转发线程把
//! `CoreEvent` 推入有界同步队列后仅从后台唤醒 UI 线程，`drain_events()` 非阻塞消费。

use crate::icon_cache::PixelCache;
use futures::StreamExt;
use rune::{Ime, Key, KeyEvent, Mods, PhysicalKeyCode, Pixels, TextEdit, Tx, WakeKey, Waker};
use sakana_core::{
    ActionMenuModel, Core, CoreEffect, CoreEvent, G1Node, G2Node, G3Node, InlinePromptModel,
    KEY_HOTKEY, SettingsModel, StoreAccess, StoreId, StoreOp, SubgraphId, TransitionEntry,
    TransitionOutcome,
};
use sakana_protocol::{
    Hotkey, IconImage, Key as ProtoKey, Modifiers as ProtoModifiers, ModuleId, ResultPresentation,
    SettingKind, SettingValue, Shortcut as ProtoShortcut, WakeWidget,
};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const VISIBLE_ROWS: usize = 6;
pub const WINDOW_WIDTH: f32 = 680.0;
pub const WINDOW_HEIGHT: f32 = 440.0;
pub(crate) const HEADER_H: f32 = 56.0;
pub(crate) const FOOTER_H: f32 = 39.0;
pub(crate) const ROW_H: f32 = 52.0;
pub(crate) const ROW_GAP: f32 = 3.0;
pub(crate) const LIST_PAD: f32 = 8.0;
const WIDGET_H: f32 = 76.0;
/// 默认查询防抖；实际窗口由 `core.query_debounce_ms` 设置决定。
pub const QUERY_DEBOUNCE: Duration = Duration::from_millis(sakana_core::DEFAULT_QUERY_DEBOUNCE_MS);
const QUERY_WAKE_KEY: WakeKey = WakeKey::new(0x5341_4b41_4e41_5155);

#[derive(Clone, Copy, Debug)]
pub struct EffectContext {
    pub force_english: bool,
}

pub type EffectHandler = Box<dyn FnMut(CoreEffect, EffectContext, &mut Tx)>;

pub struct LauncherState {
    pub core: Core,
    pub query: TextEdit,
    pub rows: Vec<ResultPresentation>,
    rows_module: Option<ModuleId>,
    pub selected: Option<usize>,
    pub scroll_offset: usize,
    pub modal_badge: Option<Arc<str>>,
    pub wake_widgets: Vec<WakeWidget>,
    pub error: Option<String>,
    pub capturing_hotkey: bool,
    pub editing_setting: Option<(String, TextEdit)>,
    inline_edit_fallback: TextEdit,
    pub prompt_edit: TextEdit,
    prompt_signature: Option<(Arc<str>, Arc<str>, String)>,
    pub g3_ime: G3Node,
    pub preedit: String,
    pub icon_cache: PixelCache,
    pending_events: Arc<Mutex<VecDeque<CoreEvent>>>,
    waker_slot: Arc<Mutex<Option<Waker>>>,
    effect_handler: Option<EffectHandler>,
    clipboard_hook: Option<Box<dyn Fn()>>,
    trim_hook: Option<Box<dyn Fn()>>,
    open_settings_window_hook: Option<Box<dyn Fn(Option<crate::SettingsTab>)>>,
    hotkey_capture_hook: Option<Box<dyn Fn(bool)>>,
    hotkey_capture_suspended: bool,
    dynamic_resize: bool,
    last_window_height: f32,
    wheel_accum: f32,
    query_debounce_deadline: Option<f64>,
    pump_started: bool,
}

impl LauncherState {
    pub fn new(core: Core) -> Self {
        let mut query = TextEdit::new("");
        query.focused = core.is_visible()
            && !core.in_settings()
            && !core.in_action_menu()
            && !core.in_inline_prompt();
        let g3_ime = if !core.is_visible() {
            G3Node::Restored
        } else if core.force_english() {
            G3Node::ForcedEnglish
        } else {
            G3Node::UserSwitchedIme
        };
        Self {
            core,
            query,
            rows: Vec::new(),
            rows_module: None,
            selected: None,
            scroll_offset: 0,
            modal_badge: None,
            wake_widgets: Vec::new(),
            error: None,
            capturing_hotkey: false,
            editing_setting: None,
            inline_edit_fallback: TextEdit::new(""),
            prompt_edit: TextEdit::new(""),
            prompt_signature: None,
            g3_ime,
            preedit: String::new(),
            icon_cache: PixelCache::default(),
            pending_events: Arc::new(Mutex::new(VecDeque::new())),
            waker_slot: Arc::new(Mutex::new(None)),
            effect_handler: None,
            clipboard_hook: None,
            trim_hook: None,
            open_settings_window_hook: None,
            hotkey_capture_hook: None,
            hotkey_capture_suspended: false,
            dynamic_resize: false,
            last_window_height: WINDOW_HEIGHT,
            wheel_accum: 0.0,
            query_debounce_deadline: None,
            pump_started: false,
        }
    }

    /// 桌面宿主启用：按结果条数与预览形态动态伸缩启动器窗口高度。
    pub fn set_dynamic_resize(&mut self, enabled: bool) {
        self.dynamic_resize = enabled;
    }

    pub(crate) fn show_widgets(&self) -> bool {
        self.modal_badge.is_none() && self.query.text.is_empty() && !self.wake_widgets.is_empty()
    }

    pub(crate) fn visible_rows(&self) -> usize {
        if self.show_widgets() {
            VISIBLE_ROWS - 2
        } else {
            VISIBLE_ROWS
        }
    }

    pub(crate) fn list_height(&self) -> f32 {
        let n = self.rows.len().min(self.visible_rows()) as f32;
        if n == 0.0 {
            94.0
        } else {
            n * (ROW_H + ROW_GAP) - ROW_GAP + LIST_PAD * 2.0
        }
    }

    pub fn desired_window_height(&self) -> f32 {
        if self.core.in_settings()
            || self.core.in_action_menu()
            || self.core.in_inline_prompt()
            || self
                .selected
                .and_then(|i| self.rows.get(i))
                .is_some_and(|r| r.preview.is_some())
        {
            return WINDOW_HEIGHT;
        }
        let wake_h = if self.show_widgets() { WIDGET_H } else { 0.0 };
        (HEADER_H + FOOTER_H + 2.0 + wake_h + self.list_height()).min(WINDOW_HEIGHT)
    }

    pub fn open_module(&mut self, id: ModuleId, tx: &mut Tx) {
        self.open_module_with_query(id, String::new(), tx);
    }

    pub fn open_module_with_query(&mut self, id: ModuleId, query: String, tx: &mut Tx) {
        self.cancel_ime_for_transition();
        if id.as_str() == "clipboard" {
            self.notify_clipboard_changed();
        }
        self.core.open_module_with_query(id, query);
        self.after_core_change(true, tx);
    }

    /// 全局直达热键（`⌥⇧V` / `⌥⇧F`）触发：支持 Toggle 开关、全屏免打扰与剪贴板即时补采。
    pub fn trigger_module_hotkey(&mut self, id: ModuleId, tx: &mut Tx) {
        self.cancel_ime_for_transition();
        if id.as_str() == "clipboard" {
            self.notify_clipboard_changed();
        }
        self.core.module_hotkey_pressed(id);
        self.after_core_change(true, tx);
    }

    pub(crate) fn replace_query(&mut self, input: String, tx: &mut Tx) {
        if self.g2_node() == G2Node::SearchInput {
            self.cancel_ime_for_transition();
            self.core.input_changed(input);
            self.after_core_change(true, tx);
        }
    }

    pub(crate) fn toggle_actions(&mut self, tx: &mut Tx) {
        match self.g2_node() {
            G2Node::ActionMenuOverlay => self.core.close_action_menu(),
            G2Node::SearchInput => {
                self.flush_query_now(tx);
                self.core.open_action_menu();
            }
            _ => return,
        }
        self.after_core_change(true, tx);
    }

    pub fn set_effect_handler(&mut self, handler: EffectHandler) {
        self.effect_handler = Some(handler);
    }

    pub fn set_clipboard_hook(&mut self, hook: Box<dyn Fn()>) {
        self.clipboard_hook = Some(hook);
    }

    pub fn set_trim_hook(&mut self, hook: Box<dyn Fn()>) {
        self.trim_hook = Some(hook);
    }

    /// 宿主双窗模式注入：按下 `⌘,` 或点击底栏「设置」时隐藏启动器并唤起独立设置窗口。
    pub fn set_open_settings_window_hook(&mut self, hook: Box<dyn Fn()>) {
        self.set_open_settings_tab_hook(Box::new(move |_| hook()));
    }

    pub fn set_open_settings_tab_hook(&mut self, hook: Box<dyn Fn(Option<crate::SettingsTab>)>) {
        self.open_settings_window_hook = Some(hook);
    }

    /// 宿主热键录制挂起回调：进入/退出紧凑设置热键录制时暂停/恢复全局热键，防止 Carbon 截获。
    pub fn set_hotkey_capture_hook(&mut self, hook: Box<dyn Fn(bool)>) {
        self.hotkey_capture_hook = Some(hook);
    }

    fn sync_hotkey_capture_hook(&mut self) {
        let want = self.capturing_hotkey && self.core.is_visible() && self.core.in_settings();
        if want != self.hotkey_capture_suspended {
            self.hotkey_capture_suspended = want;
            if let Some(cb) = self.hotkey_capture_hook.as_ref() {
                cb(want);
            }
        }
    }

    pub fn request_open_settings(&mut self, tx: &mut Tx) {
        self.request_settings_tab(None, tx);
    }

    pub(crate) fn request_settings_tab(&mut self, tab: Option<crate::SettingsTab>, tx: &mut Tx) {
        if self.open_settings_window_hook.is_some() {
            self.core.close_session();
            self.after_core_change(true, tx);
            if let Some(cb) = self.open_settings_window_hook.as_ref() {
                cb(tab);
            }
        } else {
            tx.motion(rune::tok::motion::SNAPPY);
            self.core.open_settings();
            self.after_core_change(true, tx);
        }
    }

    pub fn click_settings_row(&mut self, index: usize, tx: &mut Tx) {
        let Some(model) = self.core.settings_model() else {
            return;
        };
        if index >= model.rows.len() {
            return;
        }
        let cur = model.selected;
        if index > cur {
            for _ in 0..(index - cur) {
                self.core.settings_select_next();
            }
        } else {
            for _ in 0..(cur - index) {
                self.core.settings_select_prev();
            }
        }
        self.activate_selected_setting(tx);
    }

    pub fn notify_clipboard_changed(&self) {
        if let Some(cb) = self.clipboard_hook.as_ref() {
            cb();
        }
    }

    pub fn force_english(&self) -> bool {
        self.core.force_english()
    }

    fn record_ui_g2(&mut self, from: G2Node, action: &str, to: G2Node, effects: Vec<StoreOp>) {
        self.core.record_transition(TransitionEntry {
            subgraph: SubgraphId::G2FocusOverlay,
            actor: "ui".to_owned(),
            from_node: from.node_id().to_owned(),
            action: action.to_owned(),
            to_node: to.node_id().to_owned(),
            outcome: TransitionOutcome::Allowed,
            effects,
        });
    }

    fn set_g3_ime(&mut self, action: &str, to: G3Node, effects: Vec<StoreOp>) {
        let from = self.g3_ime;
        if from == to && action != "ime_preedit_update" {
            return;
        }
        self.g3_ime = to;
        self.core.record_transition(TransitionEntry {
            subgraph: SubgraphId::G3ImeLifecycle,
            actor: "ui".to_owned(),
            from_node: from.node_id().to_owned(),
            action: action.to_owned(),
            to_node: to.node_id().to_owned(),
            outcome: TransitionOutcome::Allowed,
            effects,
        });
    }

    /// 供设置页行内输入框 `on_edit` 使用的无 panic 访问器：
    /// 若在同帧失焦/提交已清掉 `editing_setting`，安全回退到空缓冲，永不 panic。
    pub fn inline_edit_mut(&mut self) -> &mut TextEdit {
        if self.editing_setting.is_some() {
            self.record_ui_g2(
                G2Node::SettingsTextEdit,
                "edit_chars",
                G2Node::SettingsTextEdit,
                Vec::new(),
            );
        }
        if let Some((_, edit)) = self.editing_setting.as_mut() {
            edit
        } else {
            self.inline_edit_fallback.clear();
            &mut self.inline_edit_fallback
        }
    }

    /// 供协议级单行行内输入浮层 `on_edit` 使用的访问器，同步记录 `G2::prompt_edit` 跃迁。
    pub fn prompt_edit_mut(&mut self) -> &mut TextEdit {
        if self.core.in_inline_prompt() {
            self.record_ui_g2(
                G2Node::InlinePromptOverlay,
                "prompt_edit",
                G2Node::InlinePromptOverlay,
                Vec::new(),
            );
        }
        &mut self.prompt_edit
    }

    /// 当前 `G1` 表面与模态节点（委托给 Core 单一真相）。
    pub fn g1_node(&self) -> G1Node {
        self.core.g1_node()
    }

    /// 当前 `G2` 浮层与焦点仲裁节点（唯一真相，覆盖 Core 与 UI 瞬态浮层）。
    pub fn g2_node(&self) -> G2Node {
        if !self.core.is_visible() {
            G2Node::Inactive
        } else if self.core.in_settings() {
            if self.capturing_hotkey {
                G2Node::HotkeyCapture
            } else if self.editing_setting.is_some() {
                G2Node::SettingsTextEdit
            } else {
                G2Node::SettingsNav
            }
        } else if self.core.in_inline_prompt() {
            G2Node::InlinePromptOverlay
        } else if self.core.in_action_menu() {
            G2Node::ActionMenuOverlay
        } else if self.core.session().is_some() {
            G2Node::SearchInput
        } else {
            G2Node::Inactive
        }
    }

    /// 当前 `G3` IME 强切英文与僵尸提交状态节点（与 Rune `TextEdit::is_composing()` 统一）。
    pub fn g3_node(&self) -> G3Node {
        if !self.core.is_visible() {
            G3Node::Restored
        } else if self.query.is_composing() || !self.preedit.is_empty() {
            G3Node::ImeComposing
        } else {
            self.g3_ime
        }
    }

    /// 实时预编辑文本（优先读取 Rune 聚焦 `TextEdit` 的组合串）。
    pub fn active_preedit(&self) -> &str {
        if let Some((text, _)) = self.query.preedit() {
            text
        } else {
            &self.preedit
        }
    }

    /// 内部主动取消进行中的 IME 组合并进入 `ImeCancelledDrain` 吞噬滞后僵尸提交。
    pub fn cancel_ime_for_transition(&mut self) {
        if self.query.is_composing() || !self.preedit.is_empty() {
            self.query.cancel_composition();
            self.preedit.clear();
            if self.core.is_visible() {
                self.set_g3_ime("ime_cancel_or_blur", G3Node::ImeCancelledDrain, Vec::new());
            }
        }
    }

    /// 按当前 `G1` / `G2` 节点同步 `TextEdit` 焦点与 IME OnExit 清理不变量。
    fn sync_focus_and_ime(&mut self) {
        let g2 = self.g2_node();
        let search_focused = self.g1_node().is_search() && g2 == G2Node::SearchInput;
        if !search_focused {
            if self.query.is_composing() || !self.preedit.is_empty() {
                self.query.cancel_composition();
                self.preedit.clear();
                if self.core.is_visible() {
                    self.set_g3_ime("ime_cancel_or_blur", G3Node::ImeCancelledDrain, Vec::new());
                }
            }
            self.query.focused = false;
        } else {
            self.query.focused = true;
        }
        if g2 == G2Node::InlinePromptOverlay {
            self.prompt_edit.focused = true;
        } else {
            self.prompt_edit.cancel_composition();
            self.prompt_edit.focused = false;
        }
        if !self.core.is_visible() {
            if self.capturing_hotkey {
                self.record_ui_g2(
                    G2Node::HotkeyCapture,
                    "deactivate",
                    G2Node::Inactive,
                    Vec::new(),
                );
            } else if self.editing_setting.is_some() {
                self.record_ui_g2(
                    G2Node::SettingsTextEdit,
                    "deactivate",
                    G2Node::Inactive,
                    Vec::new(),
                );
            }
            self.query.cancel_composition();
            self.query.focused = false;
            self.prompt_edit.cancel_composition();
            self.prompt_edit.clear();
            self.prompt_edit.focused = false;
            self.prompt_signature = None;
            self.preedit.clear();
            if self.g3_ime == G3Node::ImeComposing {
                self.set_g3_ime("ime_cancel_or_blur", G3Node::ImeCancelledDrain, Vec::new());
            }
            self.set_g3_ime(
                "hide_restore",
                G3Node::Restored,
                vec![StoreOp::new(
                    StoreAccess::AsyncCommit,
                    StoreId::S6HostSystem,
                )],
            );
            self.capturing_hotkey = false;
            self.editing_setting = None;
        } else if self.g3_ime == G3Node::Restored {
            if self.core.force_english() {
                self.set_g3_ime(
                    "wake_force_english",
                    G3Node::ForcedEnglish,
                    vec![
                        StoreOp::new(StoreAccess::Read, StoreId::S2Settings),
                        StoreOp::new(StoreAccess::AsyncCommit, StoreId::S6HostSystem),
                    ],
                );
            } else {
                self.set_g3_ime(
                    "wake_keep_ime",
                    G3Node::UserSwitchedIme,
                    vec![StoreOp::new(StoreAccess::Read, StoreId::S2Settings)],
                );
            }
        }
    }

    /// 处理系统 IME 事件（受 `G2` 焦点范围与 `G3` 僵尸提交防线门控）。
    pub fn handle_ime(&mut self, ime: &Ime, tx: &mut Tx) -> bool {
        match ime {
            Ime::Enabled => false,
            Ime::Select(_) => {
                if self.g3_ime == G3Node::ForcedEnglish && self.core.is_visible() {
                    self.set_g3_ime("user_switch_ime", G3Node::UserSwitchedIme, Vec::new());
                }
                false
            }
            Ime::Disabled => {
                if self.g3_node() == G3Node::ImeComposing {
                    self.query.cancel_composition();
                    self.preedit.clear();
                    self.set_g3_ime("ime_cancel_or_blur", G3Node::ImeCancelledDrain, Vec::new());
                    if !self.core.is_visible() {
                        self.set_g3_ime(
                            "hide_restore",
                            G3Node::Restored,
                            vec![StoreOp::new(
                                StoreAccess::AsyncCommit,
                                StoreId::S6HostSystem,
                            )],
                        );
                    }
                    true
                } else {
                    false
                }
            }
            Ime::Preedit(text, _, _) => {
                if !self.g1_node().is_search() || self.g2_node() != G2Node::SearchInput {
                    // 阻断非搜索态的预编辑穿透
                    self.query.cancel_composition();
                    self.preedit.clear();
                    return true;
                }
                if self.g3_ime == G3Node::ImeCancelledDrain {
                    self.set_g3_ime("next_clean_input", G3Node::UserSwitchedIme, Vec::new());
                }
                if text.is_empty() {
                    self.preedit.clear();
                    if self.g3_ime == G3Node::ImeComposing {
                        self.set_g3_ime(
                            "ime_commit",
                            G3Node::UserSwitchedIme,
                            vec![StoreOp::new(StoreAccess::Write, StoreId::S1Session)],
                        );
                    } else if self.g3_ime == G3Node::ForcedEnglish {
                        self.set_g3_ime("user_switch_ime", G3Node::UserSwitchedIme, Vec::new());
                    }
                } else {
                    self.preedit = text.clone();
                    let action = if self.g3_ime == G3Node::ImeComposing {
                        "ime_preedit_update"
                    } else {
                        "ime_preedit"
                    };
                    self.set_g3_ime(action, G3Node::ImeComposing, Vec::new());
                }
                true
            }
            Ime::Commit(text) => {
                if self.g3_ime == G3Node::ImeCancelledDrain {
                    // 吞噬取消/失焦后的平台滞后僵尸提交，不污染搜索输入
                    self.preedit.clear();
                    if self.core.is_visible() {
                        self.set_g3_ime(
                            "consume_stale_commit",
                            G3Node::UserSwitchedIme,
                            Vec::new(),
                        );
                    } else {
                        self.set_g3_ime(
                            "hide_restore",
                            G3Node::Restored,
                            vec![StoreOp::new(
                                StoreAccess::AsyncCommit,
                                StoreId::S6HostSystem,
                            )],
                        );
                    }
                    return true;
                }
                if !self.g1_node().is_search() || self.g2_node() != G2Node::SearchInput {
                    self.query.cancel_composition();
                    self.preedit.clear();
                    return true;
                }
                self.preedit.clear();
                match self.g3_ime {
                    G3Node::ImeComposing => self.set_g3_ime(
                        "ime_commit",
                        G3Node::UserSwitchedIme,
                        vec![StoreOp::new(StoreAccess::Write, StoreId::S1Session)],
                    ),
                    G3Node::ForcedEnglish => {
                        self.set_g3_ime("user_switch_ime", G3Node::UserSwitchedIme, Vec::new())
                    }
                    _ => {}
                }
                // 自定义输入回调也要按插入点和选区提交，避免把中文一律追加到末尾。
                if !text.is_empty() {
                    self.query.insert(text);
                    self.on_query_text_changed(tx);
                }
                true
            }
        }
    }

    /// 启动后台事件转发线程（将 Core 异步事件泵入队列并唤醒 Rune UI 线程）。
    pub fn attach_waker(&mut self, waker: Waker) {
        *self.waker_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(waker);
        if self.pump_started {
            return;
        }
        self.pump_started = true;
        let mut rx = self.core.take_event_receiver();
        let queue = Arc::clone(&self.pending_events);
        let waker_slot = Arc::clone(&self.waker_slot);
        let _ = std::thread::Builder::new()
            .name("sakana-core-pump".into())
            .spawn(move || {
                futures::executor::block_on(async move {
                    while let Some(ev) = rx.next().await {
                        queue
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push_back(ev);
                        if let Some(w) = waker_slot
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .as_ref()
                        {
                            w();
                        }
                    }
                });
            });
    }

    /// Rune poll：先到期的防抖查询只发射最后一次，再非阻塞消费异步回执。
    pub fn poll_ui(&mut self, tx: &mut Tx) -> bool {
        let flushed = if self
            .query_debounce_deadline
            .is_some_and(|deadline| tx.clock() + f64::EPSILON >= deadline)
        {
            self.flush_query_now(tx)
        } else {
            false
        };
        let drained = self.drain_core_events(tx);
        flushed || drained
    }

    /// Enter、点击激活等不能等待防抖窗口的路径立即发射最新查询。
    pub fn flush_query_now(&mut self, tx: &mut Tx) -> bool {
        self.query_debounce_deadline = None;
        tx.cancel_wake(QUERY_WAKE_KEY);
        let flushed = self.core.flush_deferred_query();
        if flushed {
            self.after_core_change(true, tx);
        }
        flushed
    }

    /// 供 `AppSpec::poll` 与无头测试非阻塞消费队列中的 CoreEvent。
    pub fn drain_core_events(&mut self, tx: &mut Tx) -> bool {
        let drained: Vec<CoreEvent> = {
            let mut q = self
                .pending_events
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            q.drain(..).collect()
        };
        if drained.is_empty() {
            return false;
        }
        let mut any_changed = false;
        for ev in drained {
            if self.core.handle_event(ev) {
                any_changed = true;
            }
        }
        self.after_core_change(any_changed, tx);
        any_changed
    }

    /// 直接把单个 CoreEvent 送入 Core（供宿主回调或无头测试同步驱动）。
    pub fn dispatch_core_event(&mut self, ev: CoreEvent, tx: &mut Tx) {
        let changed = self.core.handle_event(ev);
        self.after_core_change(changed, tx);
    }

    pub fn after_core_change(&mut self, changed: bool, tx: &mut Tx) {
        if !self.core.has_deferred_query() {
            self.query_debounce_deadline = None;
            tx.cancel_wake(QUERY_WAKE_KEY);
        }
        let prev_scroll = self.scroll_offset;
        let prev_selection = self.selected;
        let entering_clipboard = changed
            && self.g1_node() == G1Node::SearchClipboard
            && self.rows_module.as_ref().map(ModuleId::as_str) != Some("clipboard");
        if changed {
            self.refresh_snapshot();
        }
        if entering_clipboard {
            self.notify_clipboard_changed();
        }
        if self.selected != prev_selection {
            tx.scroll_to("preview-scroll", 0.0, 0.0);
        }
        if self.scroll_offset != prev_scroll {
            tx.settle();
        }
        let effects = self.core.take_effects();
        let eff_ctx = EffectContext {
            force_english: self.core.force_english(),
        };
        for effect in effects {
            if effect == CoreEffect::ShowLauncher {
                self.preedit.clear();
                if eff_ctx.force_english {
                    self.set_g3_ime(
                        "wake_force_english",
                        G3Node::ForcedEnglish,
                        vec![
                            StoreOp::new(StoreAccess::Read, StoreId::S2Settings),
                            StoreOp::new(StoreAccess::AsyncCommit, StoreId::S6HostSystem),
                        ],
                    );
                } else {
                    self.set_g3_ime(
                        "wake_keep_ime",
                        G3Node::UserSwitchedIme,
                        vec![StoreOp::new(StoreAccess::Read, StoreId::S2Settings)],
                    );
                }
            }
            if effect == CoreEffect::FocusInput {
                self.query.focused = true;
            }
            if effect == CoreEffect::HideLauncher {
                if self.capturing_hotkey {
                    self.record_ui_g2(
                        G2Node::HotkeyCapture,
                        "deactivate",
                        G2Node::Inactive,
                        Vec::new(),
                    );
                } else if self.editing_setting.is_some() {
                    self.record_ui_g2(
                        G2Node::SettingsTextEdit,
                        "deactivate",
                        G2Node::Inactive,
                        Vec::new(),
                    );
                }
                if self.g3_ime == G3Node::ImeComposing {
                    self.set_g3_ime("ime_cancel_or_blur", G3Node::ImeCancelledDrain, Vec::new());
                }
                self.set_g3_ime(
                    "hide_restore",
                    G3Node::Restored,
                    vec![StoreOp::new(
                        StoreAccess::AsyncCommit,
                        StoreId::S6HostSystem,
                    )],
                );
                self.preedit.clear();
                self.capturing_hotkey = false;
                self.editing_setting = None;
                self.trim_memory();
            }
            if let Some(handler) = self.effect_handler.as_mut() {
                handler(effect, eff_ctx, tx);
            }
        }
        // OnExit 清理不变量：任何时候脱离对应状态节点，瞬态状态与焦点必须严格对齐。
        if !self.core.in_settings() {
            self.capturing_hotkey = false;
            self.editing_setting = None;
        }
        self.sync_focus_and_ime();
        self.sync_hotkey_capture_hook();
        if self.dynamic_resize && self.core.is_visible() {
            let target_h = self.desired_window_height();
            if (target_h - self.last_window_height).abs() > 1.0 {
                self.last_window_height = target_h;
                tx.resize_window((WINDOW_WIDTH, target_h));
            }
        }
        match self.g2_node() {
            G2Node::InlinePromptOverlay => tx.focus_when_shown("inline-prompt-input", false),
            G2Node::SearchInput => tx.focus_when_shown("search-input", false),
            G2Node::SettingsTextEdit => tx.focus_when_shown("settings-inline-input", false),
            G2Node::ActionMenuOverlay | G2Node::Inactive | G2Node::HotkeyCapture => tx.blur(),
            G2Node::SettingsNav => tx.blur(),
        }
    }

    /// 同步 Core 状态到 UI 渲染快照（含防频闪保护与滚动视窗计算）。
    pub fn refresh_snapshot(&mut self) {
        let Some(session) = self.core.session() else {
            self.query.clear();
            self.prompt_edit.clear();
            self.prompt_edit.focused = false;
            self.prompt_signature = None;
            self.rows.clear();
            self.rows_module = None;
            self.selected = None;
            self.scroll_offset = 0;
            self.wheel_accum = 0.0;
            self.modal_badge = None;
            self.wake_widgets.clear();
            self.error = None;
            self.sync_focus_and_ime();
            return;
        };

        if self.query.text != session.raw_input {
            self.query = TextEdit::new(&session.raw_input);
        }
        if let Some(prompt) = self.core.inline_prompt_model() {
            let sig = (
                prompt.item_title.clone(),
                prompt.title.clone(),
                prompt.initial_value.clone(),
            );
            if self.prompt_signature.as_ref() != Some(&sig) {
                self.prompt_edit = TextEdit::new(&prompt.initial_value);
                self.prompt_edit.focused = true;
                self.prompt_signature = Some(sig);
            }
        } else {
            self.prompt_edit.clear();
            self.prompt_edit.focused = false;
            self.prompt_signature = None;
        }
        let badge = self.core.active_modal_badge();
        if self.modal_badge != badge || self.core.has_deferred_query() {
            self.wheel_accum = 0.0;
        }
        self.modal_badge = badge;
        self.wake_widgets = self.core.wake_widgets();
        self.error = session.error.as_ref().map(ToString::to_string);

        // 跨模态切换立即清空上一模态的旧行，避免剪贴板徽章下短闪应用列表；
        // 仅在同一模态内部键入时保留上一批渲染行做防频闪保护。
        let same_module = self.rows_module.as_ref() == Some(&session.active_module);
        if session.results.is_empty() && session.results_pending && !self.rows.is_empty() {
            if same_module {
                self.sync_focus_and_ime();
                return;
            }
            self.rows.clear();
            self.rows_module = Some(session.active_module.clone());
            self.selected = None;
            self.scroll_offset = 0;
            self.sync_focus_and_ime();
            return;
        }

        let selected = session.selected;
        let active_module = session.active_module.clone();
        self.rows = session
            .results
            .iter()
            .filter_map(|item| self.core.present(item))
            .collect();
        self.rows_module = Some(active_module);
        self.selected = selected.filter(|&i| i < self.rows.len());

        self.sync_viewport();
    }

    fn sync_viewport(&mut self) {
        let visible = self.visible_rows();
        self.scroll_offset = self
            .scroll_offset
            .min(self.rows.len().saturating_sub(visible));
        match self.selected {
            None => self.scroll_offset = 0,
            Some(sel) => {
                if sel < self.scroll_offset {
                    self.scroll_offset = sel;
                } else if sel >= self.scroll_offset + visible {
                    self.scroll_offset = sel + 1 - visible;
                }
            }
        }
        let end = (self.scroll_offset + visible).min(self.rows.len());
        for row in &self.rows[self.scroll_offset..end] {
            if let Some(sakana_protocol::ResultIcon::Raster(icon)) = &row.icon {
                let _ = self.icon_cache.get_or_upload(icon);
            }
        }
        if let Some(sel) = self.selected
            && let Some(sakana_protocol::ResultPreview::Image {
                thumbnail: Some(thumb),
                ..
            }) = self.rows.get(sel).and_then(|r| r.preview.as_ref())
        {
            let _ = self.icon_cache.get_or_upload(thumb);
        }
    }

    pub fn lookup_pixels(&self, icon: &IconImage) -> Option<Pixels> {
        self.icon_cache.get(icon)
    }

    pub fn on_query_text_changed(&mut self, tx: &mut Tx) {
        if !self.g1_node().is_search() || self.g2_node() != G2Node::SearchInput {
            if let Some(sess) = self.core.session() {
                self.query = TextEdit::new(&sess.raw_input);
            } else {
                self.query.clear();
            }
            self.sync_focus_and_ime();
            return;
        }
        // G3::ImeCancelledDrain：平台滞后 Ime::Commit 绕过 KeyEvent 直接改动 TextEdit，
        // 在此立即回滚并吞噬僵尸文本，绝不写入 S1Session。
        if self.g3_ime == G3Node::ImeCancelledDrain {
            let clean = self
                .core
                .session()
                .map(|s| s.raw_input.clone())
                .unwrap_or_default();
            self.query = TextEdit::new(&clean);
            self.query.focused = true;
            self.set_g3_ime("consume_stale_commit", G3Node::UserSwitchedIme, Vec::new());
            return;
        }
        let text = self.query.text.clone();
        let debounce_ms = self.core.query_debounce_ms();
        if debounce_ms == 0 {
            self.query_debounce_deadline = None;
            self.core.input_changed(text);
            self.after_core_change(true, tx);
            return;
        }
        self.core.input_changed_debounced(text);
        let deadline = tx.clock() + Duration::from_millis(debounce_ms).as_secs_f64();
        self.query_debounce_deadline = Some(deadline);
        tx.wake_at_key(QUERY_WAKE_KEY, deadline);
        self.after_core_change(true, tx);
    }

    pub fn handle_input_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        // HotkeyCapture 最高优先级：允许录制 Cmd+, 等快捷键而不被设置快捷键劫持
        if self.g2_node() == G2Node::HotkeyCapture {
            return self.handle_settings_key(ev, tx);
        }

        // Cmd+, / Ctrl+, 直达设置页（隐藏态不消费；双窗宿主下自动打开独立设置窗）
        if self.core.is_visible()
            && (ev.is_command(',')
                || ((ev.mods.cmd || ev.mods.ctrl)
                    && matches!(ev.key, Key::Text(ref t) if t == ",")))
        {
            self.request_open_settings(tx);
            return true;
        }

        if self.core.in_settings() {
            return self.handle_settings_key(ev, tx);
        }

        if self.core.in_inline_prompt() {
            return match &ev.key {
                Key::Escape => {
                    tx.motion(rune::tok::motion::SNAPPY);
                    self.core.cancel_inline_prompt();
                    self.after_core_change(true, tx);
                    true
                }
                Key::Enter => {
                    let text = self.prompt_edit.text.clone();
                    self.core.submit_inline_prompt(text);
                    self.after_core_change(true, tx);
                    true
                }
                Key::Tab | Key::Up | Key::Down => true,
                Key::Text(t)
                    if !self.prompt_edit.focused
                        && !ev.mods.cmd
                        && !ev.mods.ctrl
                        && !ev.mods.alt =>
                {
                    self.prompt_edit.focused = true;
                    self.prompt_edit.insert(t);
                    self.record_ui_g2(
                        G2Node::InlinePromptOverlay,
                        "prompt_edit",
                        G2Node::InlinePromptOverlay,
                        Vec::new(),
                    );
                    true
                }
                Key::Backspace if !self.prompt_edit.focused => {
                    self.prompt_edit.focused = true;
                    let _ = self.prompt_edit.key(ev, None);
                    self.record_ui_g2(
                        G2Node::InlinePromptOverlay,
                        "prompt_edit",
                        G2Node::InlinePromptOverlay,
                        Vec::new(),
                    );
                    true
                }
                _ => false,
            };
        }

        let shortcut = key_event_to_action_shortcut(ev);
        let action_key = shortcut == Some(ProtoShortcut::cmd(ProtoKey::Char('k')));
        if self.core.in_action_menu() {
            if let Some(sc) = shortcut
                && let Some(index) = self
                    .core
                    .session()
                    .and_then(|s| s.action_menu.as_ref())
                    .and_then(|menu| menu.actions.iter().position(|a| a.shortcut == Some(sc)))
            {
                self.select_and_activate_action_menu(index, tx);
                return true;
            }
            if action_key || matches!(ev.key, Key::Escape | Key::Tab) {
                self.toggle_actions(tx);
                return true;
            }
            let ctrl_next = ev.mods.ctrl
                && matches!(&ev.key, Key::Text(t) if t.eq_ignore_ascii_case("n") || t.eq_ignore_ascii_case("j"));
            let ctrl_prev = ev.mods.ctrl
                && matches!(&ev.key, Key::Text(t) if t.eq_ignore_ascii_case("p") || t.eq_ignore_ascii_case("k"));
            if ctrl_next || ev.key == Key::Down {
                tx.motion(rune::tok::motion::SNAPPY);
                self.core.action_menu_select_next();
                self.after_core_change(true, tx);
                return true;
            }
            if ctrl_prev || ev.key == Key::Up {
                tx.motion(rune::tok::motion::SNAPPY);
                self.core.action_menu_select_prev();
                self.after_core_change(true, tx);
                return true;
            }
            return match ev.key {
                Key::Enter => {
                    self.core.activate_action_menu_selection();
                    self.after_core_change(true, tx);
                    true
                }
                _ => true,
            };
        }

        if !self.g1_node().is_search() {
            return false;
        }

        // IME 组合输入态：Esc 优先取消预编辑并进入僵尸提交吞噬态，不误关窗口
        if (self.query.is_composing() || self.g3_ime == G3Node::ImeComposing)
            && ev.key == Key::Escape
        {
            self.query.cancel_composition();
            self.preedit.clear();
            self.set_g3_ime("ime_cancel_or_blur", G3Node::ImeCancelledDrain, Vec::new());
            return true;
        }
        if self.g3_ime == G3Node::ImeCancelledDrain {
            self.set_g3_ime("next_clean_input", G3Node::UserSwitchedIme, Vec::new());
        }

        if action_key {
            self.toggle_actions(tx);
            return true;
        }
        // 数字键仅作用于能看见的结果，不能激活屏外项目。
        if let Some(slot) = quick_digit_slot(ev) {
            self.flush_query_now(tx);
            let target = self.scroll_offset + slot;
            if slot < self.visible_rows() && target < self.rows.len() {
                self.core.select_index(target);
                self.core.activate_selected();
                self.after_core_change(true, tx);
                return true;
            }
        }

        // Ctrl+N/J 向下循环翻页，Ctrl+P/K 向上循环翻页
        if ev.mods.ctrl
            && !ev.mods.cmd
            && !ev.mods.alt
            && let Key::Text(t) = &ev.key
        {
            if t.eq_ignore_ascii_case("n") || t.eq_ignore_ascii_case("j") {
                self.step_selection_wrap(true, tx);
                return true;
            }
            if t.eq_ignore_ascii_case("p") || t.eq_ignore_ascii_case("k") {
                self.step_selection_wrap(false, tx);
                return true;
            }
        }

        // 模块直接动作快捷键（⌘P 置顶 / ⌘⌫ 删除 / ⌘R 显示 / ⌘C 复制 / ⌘E 改别名 / ⌘⇧↵ 次级粘贴）
        if let Some(sc) = shortcut {
            let is_copy_with_text_sel = sc == ProtoShortcut::cmd(ProtoKey::Char('c'))
                && self.query.anchor != self.query.focus;
            if !is_copy_with_text_sel {
                self.flush_query_now(tx);
                if self.core.activate_selected_shortcut(sc) {
                    self.after_core_change(true, tx);
                    return true;
                }
            }
        }

        match &ev.key {
            Key::Down => {
                self.step_selection_wrap(true, tx);
                true
            }
            Key::Up => {
                self.step_selection_wrap(false, tx);
                true
            }
            Key::PageUp | Key::PageDown => {
                if let Some(sel) = self.selected {
                    let page = self.visible_rows();
                    let index = if ev.key == Key::PageUp {
                        sel.saturating_sub(page)
                    } else {
                        sel + page
                    };
                    self.core.select_index(index);
                    self.after_selection_change(tx);
                }
                true
            }
            Key::Tab => {
                self.toggle_actions(tx);
                true
            }
            Key::Escape => {
                if self.core.exit_modality() {
                    // 非默认模态由 Esc 显式退出；删除查询文本不会隐式退出。
                    self.after_core_change(true, tx);
                } else if !self.query.text.is_empty() {
                    self.query.clear();
                    self.core.input_changed(String::new());
                    self.after_core_change(true, tx);
                } else {
                    self.core.close_session();
                    self.after_core_change(true, tx);
                }
                true
            }
            // 若用户拖动标题栏或点击空白处导致 Rune text_input 临时失焦，
            // 任何文本输入立即自动恢复搜索框聚焦并录入，保证键盘流绝不断档。
            Key::Text(t)
                if !self.query.focused && !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt =>
            {
                self.query.focused = true;
                self.query.insert(t);
                self.on_query_text_changed(tx);
                true
            }
            Key::Backspace if !self.query.focused => {
                self.query.focused = true;
                let _ = self.query.key(ev, None);
                self.on_query_text_changed(tx);
                true
            }
            _ => false,
        }
    }

    // 选中行变化时复用展示快照。尤其避免每次方向键都重新读取并解码收藏图片。
    fn after_selection_change(&mut self, tx: &mut Tx) {
        let Some(index) = self.core.session().and_then(|s| s.selected) else {
            return;
        };
        if self.selected != Some(index) {
            tx.scroll_to("preview-scroll", 0.0, 0.0);
        }
        self.selected = Some(index);
        self.sync_viewport();
        self.after_core_change(false, tx);
        tx.settle();
    }

    fn step_selection_wrap(&mut self, forward: bool, tx: &mut Tx) {
        let len = self.rows.len();
        if len == 0 {
            return;
        }
        match (forward, self.selected) {
            (true, Some(cur)) if cur + 1 >= len => self.core.select_index(0),
            (true, _) => self.core.select_next(),
            (false, Some(0)) => self.core.select_index(len - 1),
            (false, _) => self.core.select_prev(),
        }
        self.after_selection_change(tx);
    }

    /// 触控板滚动保持选中行在窗口内的相对位置，保证回车、预览与快捷键一致。
    pub fn handle_list_wheel(&mut self, dy: f32, tx: &mut Tx) -> bool {
        let visible = self.visible_rows();
        if self.g2_node() != G2Node::SearchInput
            || self.rows.len() <= visible
            || !dy.is_finite()
            || dy == 0.0
        {
            return false;
        }
        let Some(sel) = self.core.session().and_then(|s| s.selected) else {
            return false;
        };
        self.wheel_accum += dy;
        let steps = (self.wheel_accum / 24.0).trunc() as isize;
        self.wheel_accum %= 24.0;
        let offset = self
            .scroll_offset
            .saturating_add_signed(steps.saturating_neg())
            .min(self.rows.len() - visible);
        if offset == self.scroll_offset {
            return false;
        }
        self.core
            .select_index(offset + sel.saturating_sub(self.scroll_offset));
        self.scroll_offset = offset;
        self.after_selection_change(tx);
        true
    }

    /// 单击结果行：未选中行先切换选中以便预览（避免误关窗粘贴）；再次点击已选中行立即执行。
    pub fn click_result_row(&mut self, index: usize, tx: &mut Tx) {
        if !self.g2_node().allows_result_row_press() {
            return;
        }
        if index >= self.rows.len() {
            return;
        }
        self.flush_query_now(tx);
        if self.selected == Some(index) {
            self.core.activate_selected();
            self.after_core_change(true, tx);
        } else {
            self.core.select_index(index);
            self.after_selection_change(tx);
        }
    }

    pub fn on_submit(&mut self, tx: &mut Tx) {
        if self.core.in_settings() {
            self.activate_selected_setting(tx);
        } else if self.core.in_inline_prompt() {
            let text = self.prompt_edit.text.clone();
            self.core.submit_inline_prompt(text);
            self.after_core_change(true, tx);
        } else if self.core.in_action_menu() {
            self.core.activate_action_menu_selection();
            self.after_core_change(true, tx);
        } else {
            self.flush_query_now(tx);
            self.core.activate_selected();
            self.after_core_change(true, tx);
        }
    }

    pub fn select_and_activate_row(&mut self, index: usize, tx: &mut Tx) {
        if !self.g2_node().allows_result_row_press() {
            return;
        }
        self.flush_query_now(tx);
        if let Some(s) = self.core.session()
            && index < s.results.len()
        {
            self.core.select_index(index);
            self.core.activate_selected();
            self.after_core_change(true, tx);
        }
    }

    pub fn select_and_activate_action_menu(&mut self, index: usize, tx: &mut Tx) {
        if let Some(model) = self.core.action_menu_model()
            && index < model.rows.len()
        {
            let cur = model.selected;
            if index > cur {
                for _ in 0..(index - cur) {
                    self.core.action_menu_select_next();
                }
            } else {
                for _ in 0..(cur - index) {
                    self.core.action_menu_select_prev();
                }
            }
            self.core.activate_action_menu_selection();
            self.after_core_change(true, tx);
        }
    }

    fn handle_settings_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        if self.capturing_hotkey {
            if ev.key == Key::Escape {
                self.capturing_hotkey = false;
                self.sync_hotkey_capture_hook();
                self.record_ui_g2(
                    G2Node::HotkeyCapture,
                    "cancel_hotkey_capture",
                    G2Node::SettingsNav,
                    Vec::new(),
                );
                return true;
            }
            if let Some(hk) = key_event_to_hotkey(ev) {
                let target_key = self
                    .core
                    .settings_model()
                    .and_then(|m| {
                        m.rows
                            .get(m.selected)
                            .filter(|r| matches!(r.kind, SettingKind::Hotkey))
                            .map(|r| r.key.to_string())
                    })
                    .unwrap_or_else(|| KEY_HOTKEY.to_owned());
                self.record_ui_g2(
                    G2Node::HotkeyCapture,
                    "commit_hotkey",
                    G2Node::SettingsNav,
                    vec![StoreOp::new(StoreAccess::Write, StoreId::S2Settings)],
                );
                let _ = self
                    .core
                    .apply_setting_from_ui(&target_key, SettingValue::Hotkey(hk));
                self.capturing_hotkey = false;
                self.sync_hotkey_capture_hook();
                self.after_core_change(true, tx);
            }
            return true;
        }

        if let Some((key, edit)) = self.editing_setting.take() {
            match ev.key {
                Key::Escape => {
                    self.record_ui_g2(
                        G2Node::SettingsTextEdit,
                        "cancel_inline_edit",
                        G2Node::SettingsNav,
                        Vec::new(),
                    );
                    return true;
                }
                Key::Enter => {
                    self.record_ui_g2(
                        G2Node::SettingsTextEdit,
                        "commit_inline_edit",
                        G2Node::SettingsNav,
                        vec![StoreOp::new(StoreAccess::Write, StoreId::S2Settings)],
                    );
                    let _ = self.core.apply_setting_text_from_ui(&key, &edit.text);
                    self.after_core_change(true, tx);
                    return true;
                }
                _ => {
                    self.editing_setting = Some((key, edit));
                    return false;
                }
            }
        }

        match ev.key {
            Key::Escape => {
                self.core.dismiss_settings();
                self.after_core_change(true, tx);
                true
            }
            Key::Down => {
                self.core.settings_select_next();
                self.after_core_change(true, tx);
                if let Some(m) = self.settings_model() {
                    tx.scroll_into_view(format!("setting-row-{}", m.selected));
                }
                true
            }
            Key::Up => {
                self.core.settings_select_prev();
                self.after_core_change(true, tx);
                if let Some(m) = self.settings_model() {
                    tx.scroll_into_view(format!("setting-row-{}", m.selected));
                }
                true
            }
            Key::Enter => {
                self.activate_selected_setting(tx);
                true
            }
            Key::Left | Key::Right => {
                self.cycle_enum_setting(ev.key == Key::Right, tx);
                true
            }
            _ => true,
        }
    }

    pub fn activate_selected_setting(&mut self, tx: &mut Tx) {
        let Some(model) = self.core.settings_model() else {
            return;
        };
        let Some(row) = model.rows.get(model.selected) else {
            return;
        };
        match row.kind {
            SettingKind::Bool => {
                if let SettingValue::Bool(cur) = row.value {
                    tx.motion(rune::tok::motion::SNAPPY);
                    let _ = self
                        .core
                        .apply_setting_from_ui(row.key.as_ref(), SettingValue::Bool(!cur));
                    self.after_core_change(true, tx);
                }
            }
            SettingKind::Hotkey => {
                self.capturing_hotkey = true;
                self.sync_hotkey_capture_hook();
                self.record_ui_g2(
                    G2Node::SettingsNav,
                    "begin_hotkey_capture",
                    G2Node::HotkeyCapture,
                    vec![StoreOp::new(StoreAccess::Read, StoreId::S2Settings)],
                );
            }
            SettingKind::Path => {
                let _ = self.core.open_setting_path_from_ui(row.key.as_ref());
                self.after_core_change(true, tx);
            }
            SettingKind::String => {
                let initial = match &row.value {
                    SettingValue::String(s) => s.as_str(),
                    _ => "",
                };
                let mut te = TextEdit::new(initial);
                te.focused = true;
                self.editing_setting = Some((row.key.to_string(), te));
                self.record_ui_g2(
                    G2Node::SettingsNav,
                    "begin_inline_edit",
                    G2Node::SettingsTextEdit,
                    vec![StoreOp::new(StoreAccess::Read, StoreId::S2Settings)],
                );
                tx.focus_when_shown("settings-inline-input", false);
            }
            SettingKind::Integer { .. } => {
                let initial = match row.value {
                    SettingValue::Integer(n) => n.to_string(),
                    _ => String::new(),
                };
                let mut te = TextEdit::new(&initial);
                te.focused = true;
                self.editing_setting = Some((row.key.to_string(), te));
                self.record_ui_g2(
                    G2Node::SettingsNav,
                    "begin_inline_edit",
                    G2Node::SettingsTextEdit,
                    vec![StoreOp::new(StoreAccess::Read, StoreId::S2Settings)],
                );
                tx.focus_when_shown("settings-inline-input", false);
            }
            SettingKind::Enum(_) => {
                self.cycle_enum_setting(true, tx);
            }
        }
    }

    fn cycle_enum_setting(&mut self, forward: bool, tx: &mut Tx) {
        let Some(model) = self.core.settings_model() else {
            return;
        };
        let Some(row) = model.rows.get(model.selected) else {
            return;
        };
        let SettingKind::Enum(options) = row.kind else {
            return;
        };
        if options.is_empty() {
            return;
        }
        let cur_idx = match &row.value {
            SettingValue::Enum(v) => options.iter().position(|o| o.value == v).unwrap_or(0),
            _ => 0,
        };
        let next_idx = if forward {
            (cur_idx + 1) % options.len()
        } else {
            (cur_idx + options.len() - 1) % options.len()
        };
        let _ = self.core.apply_setting_from_ui(
            row.key.as_ref(),
            SettingValue::Enum(options[next_idx].value.to_string()),
        );
        self.after_core_change(true, tx);
    }

    pub fn settings_model(&self) -> Option<SettingsModel> {
        self.core.settings_model()
    }

    pub fn action_menu_model(&self) -> Option<ActionMenuModel> {
        self.core.action_menu_model()
    }

    pub fn inline_prompt_model(&self) -> Option<InlinePromptModel> {
        self.core.inline_prompt_model()
    }

    pub fn trim_memory(&mut self) {
        self.icon_cache.clear();
        if let Some(cb) = self.trim_hook.as_ref() {
            cb();
        }
    }
}

pub(crate) fn is_modifier_physical_key(key: PhysicalKeyCode) -> bool {
    matches!(
        key,
        PhysicalKeyCode::ShiftLeft
            | PhysicalKeyCode::ShiftRight
            | PhysicalKeyCode::ControlLeft
            | PhysicalKeyCode::ControlRight
            | PhysicalKeyCode::AltLeft
            | PhysicalKeyCode::AltRight
            | PhysicalKeyCode::SuperLeft
            | PhysicalKeyCode::SuperRight
            | PhysicalKeyCode::CapsLock
    )
}

/// 将 Rune 物理按键事件直接映射为 `sakana_protocol::Hotkey`：
/// 彻底绕过 macOS `Option+键` 死键/符号映射（如 `⌥ Space` -> U+00A0、`⌥⇧V` -> `◊`）。
pub(crate) fn physical_key_to_hotkey(key: PhysicalKeyCode, mods: Mods) -> Option<Hotkey> {
    use PhysicalKeyCode as P;
    let proto_key = match key {
        P::Space => ProtoKey::Space,
        P::Tab => ProtoKey::Tab,
        P::Enter | P::NumpadEnter => ProtoKey::Enter,
        P::Backspace => ProtoKey::Backspace,
        P::Delete => ProtoKey::Delete,
        P::Insert => ProtoKey::Insert,
        P::ArrowUp => ProtoKey::Up,
        P::ArrowDown => ProtoKey::Down,
        P::ArrowLeft => ProtoKey::Left,
        P::ArrowRight => ProtoKey::Right,
        P::Home => ProtoKey::Home,
        P::End => ProtoKey::End,
        P::PageUp => ProtoKey::PageUp,
        P::PageDown => ProtoKey::PageDown,
        P::F1 => ProtoKey::F1,
        P::F2 => ProtoKey::F2,
        P::F3 => ProtoKey::F3,
        P::F4 => ProtoKey::F4,
        P::F5 => ProtoKey::F5,
        P::F6 => ProtoKey::F6,
        P::F7 => ProtoKey::F7,
        P::F8 => ProtoKey::F8,
        P::F9 => ProtoKey::F9,
        P::F10 => ProtoKey::F10,
        P::F11 => ProtoKey::F11,
        P::F12 => ProtoKey::F12,
        P::KeyA => ProtoKey::Char('a'),
        P::KeyB => ProtoKey::Char('b'),
        P::KeyC => ProtoKey::Char('c'),
        P::KeyD => ProtoKey::Char('d'),
        P::KeyE => ProtoKey::Char('e'),
        P::KeyF => ProtoKey::Char('f'),
        P::KeyG => ProtoKey::Char('g'),
        P::KeyH => ProtoKey::Char('h'),
        P::KeyI => ProtoKey::Char('i'),
        P::KeyJ => ProtoKey::Char('j'),
        P::KeyK => ProtoKey::Char('k'),
        P::KeyL => ProtoKey::Char('l'),
        P::KeyM => ProtoKey::Char('m'),
        P::KeyN => ProtoKey::Char('n'),
        P::KeyO => ProtoKey::Char('o'),
        P::KeyP => ProtoKey::Char('p'),
        P::KeyQ => ProtoKey::Char('q'),
        P::KeyR => ProtoKey::Char('r'),
        P::KeyS => ProtoKey::Char('s'),
        P::KeyT => ProtoKey::Char('t'),
        P::KeyU => ProtoKey::Char('u'),
        P::KeyV => ProtoKey::Char('v'),
        P::KeyW => ProtoKey::Char('w'),
        P::KeyX => ProtoKey::Char('x'),
        P::KeyY => ProtoKey::Char('y'),
        P::KeyZ => ProtoKey::Char('z'),
        P::Digit0 => ProtoKey::Char('0'),
        P::Digit1 => ProtoKey::Char('1'),
        P::Digit2 => ProtoKey::Char('2'),
        P::Digit3 => ProtoKey::Char('3'),
        P::Digit4 => ProtoKey::Char('4'),
        P::Digit5 => ProtoKey::Char('5'),
        P::Digit6 => ProtoKey::Char('6'),
        P::Digit7 => ProtoKey::Char('7'),
        P::Digit8 => ProtoKey::Char('8'),
        P::Digit9 => ProtoKey::Char('9'),
        P::Minus => ProtoKey::Char('-'),
        P::Equal => ProtoKey::Char('='),
        P::BracketLeft => ProtoKey::Char('['),
        P::BracketRight => ProtoKey::Char(']'),
        P::Backslash => ProtoKey::Char('\\'),
        P::Semicolon => ProtoKey::Char(';'),
        P::Quote => ProtoKey::Char('\''),
        P::Backquote => ProtoKey::Char('`'),
        P::Comma => ProtoKey::Char(','),
        P::Period => ProtoKey::Char('.'),
        P::Slash => ProtoKey::Char('/'),
        _ => return None,
    };
    let is_mac = cfg!(any(target_os = "macos", target_os = "ios"));
    let modifiers = ProtoModifiers {
        ctrl: mods.ctrl || (!is_mac && mods.cmd),
        alt: mods.alt,
        shift: mods.shift,
        super_key: mods.logo || (is_mac && mods.cmd),
    };
    if !(modifiers.ctrl || modifiers.alt || modifiers.super_key) {
        return None;
    }
    Some(Hotkey {
        modifiers,
        key: proto_key,
    })
}

pub(crate) fn key_event_to_hotkey(ev: &KeyEvent) -> Option<Hotkey> {
    let key = match &ev.key {
        Key::Text(t) if t == " " || t == "\u{00a0}" => ProtoKey::Space,
        Key::Command(' ') => ProtoKey::Space,
        Key::Command(ch) if ch.is_ascii_graphic() => ProtoKey::Char(ch.to_ascii_lowercase()),
        Key::Tab => ProtoKey::Tab,
        Key::Enter => ProtoKey::Enter,
        Key::Backspace => ProtoKey::Backspace,
        Key::Delete => ProtoKey::Delete,
        Key::Up => ProtoKey::Up,
        Key::Down => ProtoKey::Down,
        Key::Left => ProtoKey::Left,
        Key::Right => ProtoKey::Right,
        Key::Home => ProtoKey::Home,
        Key::End => ProtoKey::End,
        Key::PageUp => ProtoKey::PageUp,
        Key::PageDown => ProtoKey::PageDown,
        Key::Function(1) => ProtoKey::F1,
        Key::Function(2) => ProtoKey::F2,
        Key::Function(3) => ProtoKey::F3,
        Key::Function(4) => ProtoKey::F4,
        Key::Function(5) => ProtoKey::F5,
        Key::Function(6) => ProtoKey::F6,
        Key::Function(7) => ProtoKey::F7,
        Key::Function(8) => ProtoKey::F8,
        Key::Function(9) => ProtoKey::F9,
        Key::Function(10) => ProtoKey::F10,
        Key::Function(11) => ProtoKey::F11,
        Key::Function(12) => ProtoKey::F12,
        Key::Text(t) if t.chars().count() == 1 => {
            let ch = t.chars().next()?;
            if ch.is_ascii_graphic() {
                ProtoKey::Char(ch.to_ascii_lowercase())
            } else {
                return None;
            }
        }
        _ => return None,
    };
    let Mods {
        ctrl,
        alt,
        shift,
        cmd,
        logo,
    } = ev.mods;
    let modifiers = ProtoModifiers {
        ctrl,
        alt,
        shift,
        super_key: cmd || logo,
    };
    if modifiers.is_empty() {
        return None;
    }
    Some(Hotkey { modifiers, key })
}

fn quick_digit_slot(ev: &KeyEvent) -> Option<usize> {
    if !(ev.mods.cmd || ev.mods.logo || ev.mods.alt) || ev.mods.ctrl || ev.mods.shift {
        return None;
    }
    let ch = match &ev.key {
        Key::Command(c) => *c,
        Key::Text(t) if t.len() == 1 => t.chars().next()?,
        _ => return None,
    };
    let d = ch.to_digit(10)?;
    (1..=9).contains(&d).then(|| (d - 1) as usize)
}

fn key_event_to_action_shortcut(ev: &KeyEvent) -> Option<ProtoShortcut> {
    if !(ev.mods.cmd || ev.mods.logo) || ev.mods.ctrl || ev.mods.alt {
        return None;
    }
    let key = match &ev.key {
        Key::Enter => ProtoKey::Enter,
        Key::Backspace => ProtoKey::Backspace,
        Key::Delete => ProtoKey::Delete,
        Key::Command(c) if c.is_ascii_alphabetic() => ProtoKey::Char(c.to_ascii_lowercase()),
        Key::Text(t) if t.chars().count() == 1 => {
            let c = t.chars().next()?;
            if c.is_ascii_alphabetic() {
                ProtoKey::Char(c.to_ascii_lowercase())
            } else {
                return None;
            }
        }
        _ => return None,
    };
    Some(ProtoShortcut {
        modifiers: ProtoModifiers {
            ctrl: false,
            alt: false,
            shift: ev.mods.shift,
            super_key: true,
        },
        key,
    })
}
