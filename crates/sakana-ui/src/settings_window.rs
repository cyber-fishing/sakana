//! 独立常规窗口形态的「sakana 设置中心」与「首次安装 4 步引导向导」（方案 A）。
//!
//! 设计原则：
//! - 对标 Wox 独立设置窗口的清晰分栏与即改即生效体验，同时坚守 sakana 的克制美学；
//! - 零平台 FFI / 零具体模块依赖：通过纯数据快照（`SettingsDiagnostics`）与动作桥接回调
//!   （`SettingsActionHandler`）与宿主通信；
//! - 全界面 100% 支持鼠标点击与键盘操作，并可完全在 Rune 无头 `Runtime` 中进行几何与交互审计。

use crate::state::key_event_to_hotkey;
use crate::theme::Palette;
use rune::tok::TextStyle;
use rune::{
    Color, Cx, El, Key, KeyEvent, ScrollSpec, TextEdit, Tx, col, el, row, spacer, text, text_input,
};
use sakana_core::{
    KEY_DND_MODE, KEY_FORCE_ENGLISH, KEY_HIDE_ON_FOCUS_LOSS, KEY_HOTKEY, KEY_LOG_FILE,
    KEY_START_ON_BOOT, SettingsModel, SettingsRow,
};
use sakana_protocol::{SettingKind, SettingValue};
use std::rc::Rc;

pub const SETTINGS_WINDOW_WIDTH: f32 = 820.0;
pub const SETTINGS_WINDOW_HEIGHT: f32 = 560.0;

const FONT_HERO: TextStyle = TextStyle::new(19.0, 600.0);
const FONT_SECTION: TextStyle = TextStyle::new(14.0, 600.0);
const FONT_BODY: TextStyle = TextStyle::new(13.0, 400.0);
const FONT_LABEL: TextStyle = TextStyle::new(12.5, 500.0);
const FONT_SUB: TextStyle = TextStyle::new(11.5, 400.0).lh(16.0);
const FONT_META: TextStyle = TextStyle::new(11.0, 500.0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsTab {
    General,
    Apps,
    Clipboard,
    Favorites,
    Extensions,
}

impl SettingsTab {
    pub const ALL: [Self; 5] = [
        Self::General,
        Self::Apps,
        Self::Clipboard,
        Self::Favorites,
        Self::Extensions,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::General => "general",
            Self::Apps => "apps",
            Self::Clipboard => "clipboard",
            Self::Favorites => "favorites",
            Self::Extensions => "extensions",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::General => "常规与权限",
            Self::Apps => "应用启动",
            Self::Clipboard => "剪贴板",
            Self::Favorites => "收藏夹",
            Self::Extensions => "扩展",
        }
    }

    pub fn glyph(self) -> &'static str {
        match self {
            Self::General => "⚙",
            Self::Apps => "⌘",
            Self::Clipboard => "⎘",
            Self::Favorites => "★",
            Self::Extensions => "▸",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnboardingStep {
    WelcomePermissions,
    HotkeyAndInput,
    SourcesVerify,
    Ready,
}

impl OnboardingStep {
    pub const ALL: [Self; 4] = [
        Self::WelcomePermissions,
        Self::HotkeyAndInput,
        Self::SourcesVerify,
        Self::Ready,
    ];

    pub fn index(self) -> usize {
        match self {
            Self::WelcomePermissions => 0,
            Self::HotkeyAndInput => 1,
            Self::SourcesVerify => 2,
            Self::Ready => 3,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::WelcomePermissions => "1 权限",
            Self::HotkeyAndInput => "2 快捷键",
            Self::SourcesVerify => "3 数据源",
            Self::Ready => "4 开始使用",
        }
    }

    pub fn prev(self) -> Option<Self> {
        match self {
            Self::WelcomePermissions => None,
            Self::HotkeyAndInput => Some(Self::WelcomePermissions),
            Self::SourcesVerify => Some(Self::HotkeyAndInput),
            Self::Ready => Some(Self::SourcesVerify),
        }
    }

    pub fn next(self) -> Option<Self> {
        match self {
            Self::WelcomePermissions => Some(Self::HotkeyAndInput),
            Self::HotkeyAndInput => Some(Self::SourcesVerify),
            Self::SourcesVerify => Some(Self::Ready),
            Self::Ready => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsWindowMode {
    Settings,
    Onboarding(OnboardingStep),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CustomFavKind {
    Url,
    Path,
    Snippet,
}

impl CustomFavKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Url => "链接",
            Self::Path => "路径",
            Self::Snippet => "片段",
        }
    }

    pub fn placeholder(self) -> &'static str {
        match self {
            Self::Url => "https://github.com/...",
            Self::Path => "~/Documents 或 /Applications",
            Self::Snippet => "要一键粘贴的常用文本内容",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CustomFavoriteItemView {
    pub title: String,
    pub kind: CustomFavKind,
    pub target: String,
    pub alias: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CustomFavoriteDraft {
    pub title: String,
    pub kind: CustomFavKind,
    pub target: String,
    pub alias: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrowserSourceInfo {
    pub browser_name: String,
    pub profile: String,
    pub count: usize,
    pub permission_denied: bool,
    pub parse_error: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SettingsDiagnostics {
    pub is_macos: bool,
    pub ax_trusted: bool,
    pub fda_granted: bool,
    pub app_count: usize,
    pub clipboard_total: usize,
    pub clipboard_favorites: usize,
    pub clipboard_bytes: u64,
    pub pinned_count: usize,
    pub custom_favorites: Vec<CustomFavoriteItemView>,
    pub browser_bookmark_count: usize,
    pub browser_sources: Vec<BrowserSourceInfo>,
    pub ext_count: usize,
    pub ext_dir: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum SettingsAction {
    ApplySetting {
        key: String,
        value: SettingValue,
    },
    ApplySettingText {
        key: String,
        text: String,
    },
    OpenSettingPath {
        key: String,
    },
    OpenAccessibilitySettings,
    OpenFullDiskAccessSettings,
    RefreshDiagnostics,
    RescanApps,
    RescanFavorites,
    ClearClipboardNonFavorites,
    AddCustomFavorite(CustomFavoriteDraft),
    UpdateCustomFavorite {
        old_title: String,
        old_target: String,
        draft: CustomFavoriteDraft,
    },
    RemoveCustomFavorite {
        title: String,
        target: String,
    },
    CompleteOnboarding {
        open_launcher: bool,
    },
}

/// 宿主动作执行结果：返回最新设置模型、实时诊断快照与可选状态提示。
#[derive(Clone, Debug)]
pub struct SettingsRefreshPayload {
    pub model: SettingsModel,
    pub diagnostics: SettingsDiagnostics,
    pub notice: Option<String>,
}

/// 宿主动作执行结果：支持同步立即刷新（测试/无 Core 动作）或跨窗异步回推（双窗宿主）。
#[derive(Clone, Debug)]
pub enum SettingsActionOutcome {
    Applied(Box<SettingsRefreshPayload>),
    Pending,
}

pub type SettingsActionHandler =
    Box<dyn FnMut(SettingsAction) -> Result<SettingsActionOutcome, String>>;

pub struct SettingsWindowState {
    pub mode: SettingsWindowMode,
    pub active_tab: SettingsTab,
    pub model: SettingsModel,
    pub diagnostics: SettingsDiagnostics,
    pub capturing_hotkey_key: Option<String>,
    pub editing_setting: Option<(String, TextEdit)>,
    edit_fallback: TextEdit,
    pub editing_custom_favorite: Option<(String, String)>,
    pub fav_kind: CustomFavKind,
    pub fav_title: TextEdit,
    pub fav_target: TextEdit,
    pub fav_alias: TextEdit,
    pub notice: Option<String>,
    pub error: Option<String>,
    handler: Option<SettingsActionHandler>,
}

impl SettingsWindowState {
    pub fn new(
        mode: SettingsWindowMode,
        model: SettingsModel,
        diagnostics: SettingsDiagnostics,
    ) -> Self {
        Self {
            mode,
            active_tab: SettingsTab::General,
            model,
            diagnostics,
            capturing_hotkey_key: None,
            editing_setting: None,
            edit_fallback: TextEdit::new(""),
            editing_custom_favorite: None,
            fav_kind: CustomFavKind::Url,
            fav_title: TextEdit::new(""),
            fav_target: TextEdit::new(""),
            fav_alias: TextEdit::new(""),
            notice: None,
            error: None,
            handler: None,
        }
    }

    pub fn set_action_handler(&mut self, handler: SettingsActionHandler) {
        self.handler = Some(handler);
    }

    pub fn sync_snapshot(
        &mut self,
        model: SettingsModel,
        diagnostics: SettingsDiagnostics,
        mode: Option<SettingsWindowMode>,
    ) {
        self.model = model;
        self.diagnostics = diagnostics;
        if let Some(m) = mode {
            self.mode = m;
        }
        self.capturing_hotkey_key = None;
        self.editing_setting = None;
        self.error = None;
    }

    pub fn select_tab(&mut self, tab: SettingsTab) {
        self.active_tab = tab;
        self.capturing_hotkey_key = None;
        self.editing_setting = None;
        self.error = None;
    }

    pub fn set_step(&mut self, step: OnboardingStep) {
        self.mode = SettingsWindowMode::Onboarding(step);
        self.capturing_hotkey_key = None;
        self.editing_setting = None;
        self.error = None;
    }

    pub fn start_onboarding(&mut self) {
        self.mode = SettingsWindowMode::Onboarding(OnboardingStep::WelcomePermissions);
        self.capturing_hotkey_key = None;
        self.editing_setting = None;
        self.notice = None;
        self.error = None;
    }

    pub fn toggle_hotkey_capture(&mut self, key: &str, tx: &mut Tx) {
        self.editing_setting = None;
        self.error = None;
        if self.capturing_hotkey_key.as_deref() == Some(key) {
            self.capturing_hotkey_key = None;
            self.notice = None;
        } else {
            self.capturing_hotkey_key = Some(key.to_string());
            self.notice = Some("请按下新的全局组合键（需含 ⌘ / ⌃ / ⌥），按 Esc 取消".into());
            tx.blur();
        }
    }

    pub fn begin_inline_edit(&mut self, key: &str, current: &str, tx: &mut Tx) {
        self.capturing_hotkey_key = None;
        self.error = None;
        let mut edit = TextEdit::new(current);
        edit.focused = true;
        self.editing_setting = Some((key.to_string(), edit));
        tx.focus_when_shown("sw-edit-input", false);
    }

    pub fn cancel_inline_edit(&mut self, tx: &mut Tx) {
        self.editing_setting = None;
        tx.blur();
    }

    pub fn commit_inline_edit(&mut self, tx: &mut Tx) {
        let Some((key, edit)) = self.editing_setting.take() else {
            return;
        };
        let text_val = edit.text.clone();
        tx.blur();
        if self
            .dispatch(SettingsAction::ApplySettingText {
                key: key.clone(),
                text: text_val,
            })
            .is_err()
        {
            // 校验失败保留编辑框让用户修正
            let mut restored = edit;
            restored.focused = true;
            self.editing_setting = Some((key, restored));
            tx.focus_when_shown("sw-edit-input", false);
        }
    }

    pub fn inline_edit_mut(&mut self) -> &mut TextEdit {
        if let Some((_, ref mut edit)) = self.editing_setting {
            edit
        } else {
            &mut self.edit_fallback
        }
    }

    pub fn begin_edit_custom_favorite(&mut self, item: &CustomFavoriteItemView, tx: &mut Tx) {
        self.capturing_hotkey_key = None;
        self.editing_setting = None;
        self.error = None;
        self.editing_custom_favorite = Some((item.title.clone(), item.target.clone()));
        self.fav_kind = item.kind;
        self.fav_title = TextEdit::new(&item.title);
        self.fav_title.focused = true;
        self.fav_target = TextEdit::new(&item.target);
        self.fav_alias = TextEdit::new(item.alias.as_deref().unwrap_or(""));
        tx.focus_when_shown("sw-fav-title", false);
    }

    pub fn cancel_edit_custom_favorite(&mut self) {
        self.editing_custom_favorite = None;
        self.fav_title.clear();
        self.fav_target.clear();
        self.fav_alias.clear();
        self.error = None;
    }

    pub fn submit_custom_favorite(&mut self) {
        let title = self.fav_title.text.trim().to_string();
        let target = self.fav_target.text.trim().to_string();
        let alias = self.fav_alias.text.trim().to_string();
        if title.is_empty() || target.is_empty() {
            self.error = Some("请填写收藏标题与目标内容".into());
            return;
        }
        let draft = CustomFavoriteDraft {
            title,
            kind: self.fav_kind,
            target,
            alias,
        };
        let action = if let Some((old_title, old_target)) = self.editing_custom_favorite.clone() {
            SettingsAction::UpdateCustomFavorite {
                old_title,
                old_target,
                draft,
            }
        } else {
            SettingsAction::AddCustomFavorite(draft)
        };
        if self.dispatch(action).is_ok() {
            self.editing_custom_favorite = None;
            self.fav_title.clear();
            self.fav_target.clear();
            self.fav_alias.clear();
        }
    }

    pub fn complete_onboarding(&mut self, open_launcher: bool, tx: &mut Tx) {
        let _ = self.dispatch(SettingsAction::CompleteOnboarding { open_launcher });
        self.mode = SettingsWindowMode::Settings;
        self.capturing_hotkey_key = None;
        self.editing_setting = None;
        tx.close_window();
    }

    pub fn apply_refresh_result(&mut self, res: Result<SettingsRefreshPayload, String>) {
        match res {
            Ok(payload) => {
                self.model = payload.model;
                self.diagnostics = payload.diagnostics;
                self.notice = payload.notice;
                self.error = None;
            }
            Err(err) => {
                self.error = Some(err);
            }
        }
    }

    pub fn dispatch(&mut self, action: SettingsAction) -> Result<(), String> {
        let Some(mut handler) = self.handler.take() else {
            return Ok(());
        };
        let res = handler(action);
        self.handler = Some(handler);
        match res {
            Ok(SettingsActionOutcome::Applied(payload)) => {
                let payload = *payload;
                self.model = payload.model;
                self.diagnostics = payload.diagnostics;
                self.notice = payload.notice;
                self.error = None;
                Ok(())
            }
            Ok(SettingsActionOutcome::Pending) => {
                self.error = None;
                Ok(())
            }
            Err(err) => {
                self.error = Some(err.clone());
                Err(err)
            }
        }
    }

    pub fn handle_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        if let Some(target_key) = self.capturing_hotkey_key.clone() {
            if ev.key == Key::Escape {
                self.capturing_hotkey_key = None;
                self.notice = None;
                return true;
            }
            if let Some(hk) = key_event_to_hotkey(ev) {
                self.capturing_hotkey_key = None;
                let _ = self.dispatch(SettingsAction::ApplySetting {
                    key: target_key,
                    value: SettingValue::Hotkey(hk),
                });
            }
            return true;
        }

        if self.editing_setting.is_some() {
            match ev.key {
                Key::Escape => {
                    self.cancel_inline_edit(tx);
                    return true;
                }
                Key::Enter => {
                    self.commit_inline_edit(tx);
                    return true;
                }
                _ => return false,
            }
        }

        if ev.key == Key::Escape {
            if matches!(self.mode, SettingsWindowMode::Settings) {
                tx.close_window();
                return true;
            }
            return false;
        }

        // Cmd+W 关闭设置窗口（不退出后台驻留的 sakana）
        if ev.is_command('w')
            || ((ev.mods.cmd || ev.mods.ctrl)
                && matches!(ev.key, Key::Text(ref t) if t.eq_ignore_ascii_case("w")))
        {
            tx.close_window();
            return true;
        }

        false
    }

    fn find_row(&self, key: &str) -> Option<&SettingsRow> {
        self.model.rows.iter().find(|r| r.key.as_ref() == key)
    }

    fn rows_for_prefix(&self, prefix: &str) -> Vec<&SettingsRow> {
        self.model
            .rows
            .iter()
            .filter(|r| r.key.starts_with(prefix))
            .collect()
    }
}

pub fn settings_window_view(s: &SettingsWindowState, cx: &mut Cx<SettingsWindowState>) -> El {
    let p = Palette::for_mode(cx.system_dark());
    let body = match s.mode {
        SettingsWindowMode::Settings => dual_pane_settings_view(s, &p),
        SettingsWindowMode::Onboarding(step) => onboarding_wizard_view(s, step, &p),
    };
    el().key("sw-root")
        .w_full()
        .h_full()
        .fill(p.window_bg)
        .child(body)
}

// =========================================================================
// 1. Wox 风格分栏设置中心
// =========================================================================

fn dual_pane_settings_view(s: &SettingsWindowState, p: &Palette) -> El {
    let fav_total = s.diagnostics.browser_bookmark_count
        + s.diagnostics.custom_favorites.len()
        + s.diagnostics.pinned_count;

    let mut nav = col().key("sw-sidebar-nav").gap(4.0);
    for tab in SettingsTab::ALL {
        let active = s.active_tab == tab;
        let badge = match tab {
            SettingsTab::Apps => Some(s.diagnostics.app_count.to_string()),
            SettingsTab::Favorites => Some(fav_total.to_string()),
            SettingsTab::Extensions => Some(s.diagnostics.ext_count.to_string()),
            _ => None,
        };
        let mut item = row()
            .key(format!("sw-tab-{}", tab.id()))
            .h(34.0)
            .px(10.0)
            .gap(8.0)
            .radius(7.0)
            .center_y()
            .fill(if active {
                p.accent_soft
            } else {
                Color::TRANSPARENT
            })
            .on_press(move |st: &mut SettingsWindowState, _tx: &mut Tx| {
                st.select_tab(tab);
            })
            .child(text(tab.glyph()).font(FONT_LABEL).color(if active {
                p.accent
            } else {
                p.text_secondary
            }))
            .child(text(tab.label()).font(FONT_LABEL).color(if active {
                p.text
            } else {
                p.text_secondary
            }))
            .child(spacer());
        if let Some(count) = badge {
            item = item.child(badge_pill(&count, p.badge_bg, p.text_secondary));
        }
        nav = nav.child(item);
    }

    let sidebar = col()
        .key("sw-sidebar")
        .w(196.0)
        .h_full()
        .padding(14.0)
        .gap(12.0)
        .fill(p.sidebar_bg)
        .child(
            row()
                .gap(8.0)
                .center_y()
                .px(6.0)
                .child(text("sakana").font(FONT_HERO).color(p.text))
                .child(badge_pill("设置", p.badge_bg, p.text_secondary)),
        )
        .child(nav)
        .child(spacer())
        .child(subtle_button(
            "sw-reopen-onboarding",
            "重新运行引导向导",
            p,
            |st, _tx| st.start_onboarding(),
        ));

    let content = match s.active_tab {
        SettingsTab::General => tab_general_view(s, p),
        SettingsTab::Apps => tab_apps_view(s, p),
        SettingsTab::Clipboard => tab_clipboard_view(s, p),
        SettingsTab::Favorites => tab_favorites_view(s, p),
        SettingsTab::Extensions => tab_extensions_view(s, p),
    };

    let mut right = col()
        .key("sw-right-pane")
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .h_full();
    if let Some(banner) = status_banner(s, p) {
        right = right.child(banner);
    }
    right = right.child(
        col()
            .key("sw-scroll-body")
            .grow(1.0)
            .min_h(0.0)
            .padding(20.0)
            .gap(14.0)
            .scroll(ScrollSpec::default())
            .child(content),
    );

    row()
        .key("sw-dual-pane")
        .w_full()
        .h_full()
        .child(sidebar)
        .child(el().w(1.0).h_full().fill(p.divider))
        .child(right)
}

fn tab_general_view(s: &SettingsWindowState, p: &Palette) -> El {
    let mut core_cards = col().gap(8.0);
    for key in [
        KEY_HOTKEY,
        KEY_FORCE_ENGLISH,
        KEY_HIDE_ON_FOCUS_LOSS,
        KEY_START_ON_BOOT,
        KEY_DND_MODE,
    ] {
        if let Some(r) = s.find_row(key) {
            core_cards = core_cards.child(setting_control_row(s, r, p));
        }
    }

    let mut diag_cards = col().gap(8.0);
    if let Some(r) = s.find_row(KEY_LOG_FILE) {
        diag_cards = diag_cards.child(setting_control_row(s, r, p));
    }

    col()
        .key("sw-pane-general")
        .gap(14.0)
        .child(section_title(
            "常规与权限",
            "管理全局唤起热键、输入法行为与 macOS 隐私授权",
            p,
        ))
        .child(permissions_card(s, p))
        .child(section_card("快捷键与启动器行为", core_cards, p))
        .child(section_card("诊断与日志", diag_cards, p))
}

fn tab_apps_view(s: &SettingsWindowState, p: &Palette) -> El {
    let summary = row()
        .w_full()
        .center_y()
        .gap(10.0)
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(3.0)
                .child(
                    text(format!("已索引 {} 个应用", s.diagnostics.app_count))
                        .font(FONT_SECTION)
                        .color(p.text),
                )
                .child(
                    text("自动扫描 /Applications、/System/Applications、~/Applications，支持中文拼音与首字母检索")
                        .font(FONT_SUB)
                        .color(p.text_secondary),
                ),
        )
        .child(accent_button(
            "sw-rescan-apps",
            "立即重扫",
            p,
            |st, _tx| {
                let _ = st.dispatch(SettingsAction::RescanApps);
            },
        ));

    let mut rows = col().gap(8.0);
    for r in s.rows_for_prefix("module.app.") {
        rows = rows.child(setting_control_row(s, r, p));
    }

    col()
        .key("sw-pane-apps")
        .gap(14.0)
        .child(section_title("应用启动", "配置应用扫描目录与索引刷新", p))
        .child(card_shell(summary, p))
        .child(section_card("应用模块设置", rows, p))
}

fn tab_clipboard_view(s: &SettingsWindowState, p: &Palette) -> El {
    let storage_label = format_storage_bytes(s.diagnostics.clipboard_bytes);
    let summary = row()
        .w_full()
        .center_y()
        .gap(10.0)
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(3.0)
                .child(
                    text(format!(
                        "当前共存储 {} 条历史（含 {} 条永久收藏）",
                        s.diagnostics.clipboard_total, s.diagnostics.clipboard_favorites
                    ))
                    .font(FONT_SECTION)
                    .color(p.text),
                )
                .child(
                    text(format!(
                        "数据库与图片缩略图共占用 {storage_label} · 清理操作绝不删除已收藏条目"
                    ))
                    .font(FONT_SUB)
                    .color(p.text_secondary),
                ),
        )
        .child(subtle_button(
            "sw-clip-clear",
            "清空非收藏历史",
            p,
            |st, _tx| {
                let _ = st.dispatch(SettingsAction::ClearClipboardNonFavorites);
            },
        ));

    let mut rows = col().gap(8.0);
    for r in s.rows_for_prefix("module.clipboard.") {
        rows = rows.child(setting_control_row(s, r, p));
    }

    col()
        .key("sw-pane-clipboard")
        .gap(14.0)
        .child(section_title(
            "长时间剪贴板",
            "全文本 / 链接 / 图片 / 文件历史持久化、来源应用记录与自动粘贴策略",
            p,
        ))
        .child(card_shell(summary, p))
        .child(section_card("剪贴板设置", rows, p))
}

fn format_storage_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn tab_favorites_view(s: &SettingsWindowState, p: &Palette) -> El {
    let mut adv_rows = col().gap(8.0);
    for r in s.rows_for_prefix("module.favorites.") {
        adv_rows = adv_rows.child(setting_control_row(s, r, p));
    }

    col()
        .key("sw-pane-favorites")
        .gap(14.0)
        .child(section_title(
            "统一收藏夹与浏览器书签",
            "自动聚合 Chrome 全渠道与主流浏览器书签、自定义快捷项和剪贴板置顶片段",
            p,
        ))
        .child(browser_scan_card(s, p))
        .child(custom_favorites_card(s, p))
        .child(section_card("高级配置与触发词", adv_rows, p))
}

fn tab_extensions_view(s: &SettingsWindowState, p: &Palette) -> El {
    let summary = col()
        .gap(6.0)
        .child(
            row()
                .center_y()
                .gap(8.0)
                .child(
                    text(format!("已加载 {} 条 L0 扩展命令", s.diagnostics.ext_count))
                        .font(FONT_SECTION)
                        .color(p.text),
                )
                .child(badge_pill("休眠期 0 线程", p.ok_bg, p.ok_text)),
        )
        .child(
            text(if s.diagnostics.ext_dir.is_empty() {
                "将声明式 *.toml 放入 extensions 目录即可按需加载（支持 URL 模板、片段、短命脚本）"
                    .to_string()
            } else {
                format!("扩展目录：{}", s.diagnostics.ext_dir)
            })
            .font(FONT_SUB)
            .color(p.text_secondary),
        );

    let mut rows = col().gap(8.0);
    for r in s.rows_for_prefix("module.ext.") {
        rows = rows.child(setting_control_row(s, r, p));
    }

    col()
        .key("sw-pane-extensions")
        .gap(14.0)
        .child(section_title(
            "扩展（触发词 x）",
            "克制的零常驻 TOML 声明式扩展",
            p,
        ))
        .child(card_shell(summary, p))
        .child(section_card("扩展设置", rows, p))
}

// =========================================================================
// 2. 首次安装 4 步引导向导
// =========================================================================

fn onboarding_wizard_view(s: &SettingsWindowState, step: OnboardingStep, p: &Palette) -> El {
    let mut step_bar = row().key("sw-ob-steps").gap(6.0).center_y();
    for st in OnboardingStep::ALL {
        let active = st == step;
        let passed = st.index() < step.index();
        let bg = if active {
            p.accent
        } else if passed {
            p.accent_soft
        } else {
            p.badge_bg
        };
        let fg = if active {
            Color::WHITE
        } else if passed {
            p.accent
        } else {
            p.text_secondary
        };
        step_bar = step_bar.child(
            row()
                .key(format!("sw-step-{}", st.index()))
                .h(26.0)
                .px(10.0)
                .radius(13.0)
                .center_y()
                .fill(bg)
                .on_press(move |state: &mut SettingsWindowState, _tx: &mut Tx| {
                    state.set_step(st);
                })
                .child(text(st.label()).font(FONT_META).color(fg).single_line()),
        );
    }

    let header = row()
        .key("sw-ob-header")
        .h(58.0)
        .px(24.0)
        .center_y()
        .fill(p.sidebar_bg)
        .child(
            col()
                .gap(2.0)
                .child(text("欢迎使用 sakana").font(FONT_HERO).color(p.text))
                .child(
                    text("只需 1 分钟完成权限、快捷键与 Chrome 书签确认")
                        .font(FONT_SUB)
                        .color(p.text_secondary),
                ),
        )
        .child(spacer())
        .child(step_bar);

    let step_body = match step {
        OnboardingStep::WelcomePermissions => onboarding_step_permissions(s, p),
        OnboardingStep::HotkeyAndInput => onboarding_step_hotkey(s, p),
        OnboardingStep::SourcesVerify => onboarding_step_sources(s, p),
        OnboardingStep::Ready => onboarding_step_ready(s, p),
    };

    let mut footer = row()
        .key("sw-ob-footer")
        .h(58.0)
        .px(24.0)
        .gap(10.0)
        .center_y()
        .fill(p.sidebar_bg)
        .child(subtle_button("sw-ob-skip", "跳过引导", p, |st, tx| {
            st.complete_onboarding(false, tx);
        }))
        .child(spacer());

    if let Some(prev) = step.prev() {
        footer = footer.child(subtle_button(
            "sw-ob-prev",
            "上一步",
            p,
            move |st, _tx| {
                st.set_step(prev);
            },
        ));
    }
    if let Some(next) = step.next() {
        footer = footer.child(accent_button(
            "sw-ob-next",
            "下一步",
            p,
            move |st, _tx| {
                st.set_step(next);
            },
        ));
    } else {
        footer = footer.child(accent_button(
            "sw-ob-finish",
            "完成并打开 sakana",
            p,
            |st, tx| st.complete_onboarding(true, tx),
        ));
    }

    let mut root = col().key("sw-ob-shell").w_full().h_full().child(header);
    root = root.child(el().h(1.0).w_full().fill(p.divider));
    if let Some(banner) = status_banner(s, p) {
        root = root.child(banner);
    }
    root.child(
        col()
            .key("sw-ob-scroll")
            .grow(1.0)
            .min_h(0.0)
            .padding(24.0)
            .gap(14.0)
            .scroll(ScrollSpec::default())
            .child(step_body),
    )
    .child(el().h(1.0).w_full().fill(p.divider))
    .child(footer)
}

fn onboarding_step_permissions(s: &SettingsWindowState, p: &Palette) -> El {
    let intro = card_shell(
        col()
            .gap(6.0)
            .child(
                text("三项核心能力，保持极简与低内存")
                    .font(FONT_SECTION)
                    .color(p.text),
            )
            .child(
                text("应用启动 · 长时间多模态剪贴板 · 统一收藏夹（Chrome 书签 + 自定义收藏 + 置顶片段）。下面两项权限均为可选，授予后体验最完整。")
                    .font(FONT_SUB)
                    .color(p.text_secondary),
            ),
        p,
    );

    col()
        .key("sw-ob-step-0")
        .gap(14.0)
        .child(intro)
        .child(permissions_card(s, p))
}

fn onboarding_step_hotkey(s: &SettingsWindowState, p: &Palette) -> El {
    let mut controls = col().gap(8.0);
    for key in [
        KEY_HOTKEY,
        "module.clipboard.hotkey",
        KEY_FORCE_ENGLISH,
        KEY_HIDE_ON_FOCUS_LOSS,
        KEY_START_ON_BOOT,
        KEY_DND_MODE,
    ] {
        if let Some(r) = s.find_row(key) {
            controls = controls.child(setting_control_row(s, r, p));
        }
    }

    col()
        .key("sw-ob-step-1")
        .gap(14.0)
        .child(section_title(
            "配置全局热键与输入习惯",
            "点击热键胶囊即可即时录制新组合键；默认唤起自动切英文，隐藏后恢复原输入法",
            p,
        ))
        .child(section_card("快捷唤醒与行为", controls, p))
}

fn onboarding_step_sources(s: &SettingsWindowState, p: &Palette) -> El {
    let app_bar = card_shell(
        row()
            .w_full()
            .center_y()
            .gap(10.0)
            .child(
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(3.0)
                    .child(
                        text(format!(
                            "应用扫描：已发现 {} 个应用",
                            s.diagnostics.app_count
                        ))
                        .font(FONT_SECTION)
                        .color(p.text),
                    )
                    .child(
                        text("支持中英文名称、拼音全拼/首字母快速模糊检索")
                            .font(FONT_SUB)
                            .color(p.text_secondary),
                    ),
            )
            .child(subtle_button(
                "sw-rescan-apps",
                "立即重扫",
                p,
                |st, _tx| {
                    let _ = st.dispatch(SettingsAction::RescanApps);
                },
            )),
        p,
    );

    let mut clip_rows = col().gap(8.0);
    if let Some(r) = s.find_row("module.clipboard.primary_action") {
        clip_rows = clip_rows.child(setting_control_row(s, r, p));
    }

    col()
        .key("sw-ob-step-2")
        .gap(14.0)
        .child(section_title(
            "验证数据源扫描结果",
            "确认本地应用与 Chrome / 主流浏览器书签已就绪，并选择剪贴板回车默认动作",
            p,
        ))
        .child(app_bar)
        .child(browser_scan_card(s, p))
        .child(section_card("剪贴板默认行为", clip_rows, p))
}

fn onboarding_step_ready(s: &SettingsWindowState, p: &Palette) -> El {
    let hk_label = s
        .find_row(KEY_HOTKEY)
        .map(|r| match &r.value {
            SettingValue::Hotkey(hk) => hk.to_string(),
            _ => "alt+space".into(),
        })
        .unwrap_or_else(|| "alt+space".into());

    let cheat_row_1 = row()
        .w_full()
        .gap(12.0)
        .child(shortcut_tile(
            &hk_label,
            "唤起 / 隐藏 sakana",
            "随时随地呼出搜索框，直接键入应用名或拼音",
            p,
        ))
        .child(shortcut_tile(
            "c 关键词",
            "长时间剪贴板",
            "检索文本 / 链接 / 图片 / 文件，Tab 置顶到收藏",
            p,
        ));

    let cheat_row_2 = row()
        .w_full()
        .gap(12.0)
        .child(shortcut_tile(
            "f 关键词",
            "统一收藏夹",
            "检索 Chrome 书签、自定义快捷项与置顶片段",
            p,
        ))
        .child(shortcut_tile(
            "⌘, / 菜单栏",
            "随时打开设置中心",
            "独立窗口管理权限、书签目录、自定义收藏与扩展",
            p,
        ));

    col()
        .key("sw-ob-step-3")
        .gap(14.0)
        .child(section_title(
            "一切就绪",
            "随时可从启动器按 ⌘, 或点击顶部菜单栏鱼形图标重新打开设置中心",
            p,
        ))
        .child(cheat_row_1)
        .child(cheat_row_2)
}

fn shortcut_tile(keycap: &str, title: &str, desc: &str, p: &Palette) -> El {
    col()
        .grow(1.0)
        .min_w(0.0)
        .padding(14.0)
        .gap(6.0)
        .radius(10.0)
        .fill(p.card_bg)
        .border(1.0, p.border)
        .child(badge_pill(keycap, p.accent_soft, p.accent))
        .child(text(title).font(FONT_SECTION).color(p.text))
        .child(text(desc).font(FONT_SUB).color(p.text_secondary))
}

// =========================================================================
// 3. 共享高复用卡片与控件
// =========================================================================

fn permissions_card(s: &SettingsWindowState, p: &Palette) -> El {
    let ax_badge = if !s.diagnostics.is_macos {
        badge_pill("非 macOS 环境", p.badge_bg, p.text_secondary)
    } else if s.diagnostics.ax_trusted {
        badge_pill("已授权", p.ok_bg, p.ok_text)
    } else {
        badge_pill("待授权", p.warn_bg, p.warn_text)
    };

    let fda_badge = if !s.diagnostics.is_macos {
        badge_pill("非 macOS 环境", p.badge_bg, p.text_secondary)
    } else if s.diagnostics.fda_granted {
        badge_pill("已授权", p.ok_bg, p.ok_text)
    } else {
        badge_pill("可选 · 未授权", p.badge_bg, p.text_secondary)
    };

    let ax_row = row()
        .w_full()
        .center_y()
        .gap(10.0)
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(3.0)
                .child(
                    row()
                        .gap(8.0)
                        .center_y()
                        .child(
                            text("辅助功能（Accessibility）")
                                .font(FONT_LABEL)
                                .color(p.text),
                        )
                        .child(ax_badge),
                )
                .child(
                    text(
                        "剪贴板与常用片段回车后自动 Cmd+V 粘贴到当前应用；未授权时自动退化为仅复制",
                    )
                    .font(FONT_SUB)
                    .color(p.text_secondary),
                ),
        )
        .child(subtle_button(
            "sw-ax-open",
            "前往系统设置",
            p,
            |st, _tx| {
                let _ = st.dispatch(SettingsAction::OpenAccessibilitySettings);
            },
        ));

    let fda_row = row()
        .w_full()
        .center_y()
        .gap(10.0)
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(3.0)
                .child(
                    row()
                        .gap(8.0)
                        .center_y()
                        .child(
                            text("完全磁盘访问（Full Disk Access）")
                                .font(FONT_LABEL)
                                .color(p.text),
                        )
                        .child(fda_badge),
                )
                .child(
                    text("仅读取 Safari 书签时需要；Chrome / Arc / Edge / Brave / Firefox 无需此权限")
                        .font(FONT_SUB)
                        .color(p.text_secondary),
                ),
        )
        .child(subtle_button("sw-fda-open", "前往系统设置", p, |st, _tx| {
            let _ = st.dispatch(SettingsAction::OpenFullDiskAccessSettings);
        }));

    let header = row()
        .w_full()
        .center_y()
        .child(text("macOS 权限健康检查").font(FONT_SECTION).color(p.text))
        .child(spacer())
        .child(subtle_button(
            "sw-perm-refresh",
            "重新检测",
            p,
            |st, _tx| {
                let _ = st.dispatch(SettingsAction::RefreshDiagnostics);
            },
        ));

    card_shell(
        col()
            .gap(12.0)
            .child(header)
            .child(el().h(1.0).w_full().fill(p.divider))
            .child(ax_row)
            .child(el().h(1.0).w_full().fill(p.divider))
            .child(fda_row),
        p,
    )
}

fn browser_scan_card(s: &SettingsWindowState, p: &Palette) -> El {
    let header = row()
        .w_full()
        .center_y()
        .gap(8.0)
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text(format!(
                        "浏览器书签扫描：共 {} 条（来源 {} 个）",
                        s.diagnostics.browser_bookmark_count,
                        s.diagnostics.browser_sources.len()
                    ))
                    .font(FONT_SECTION)
                    .color(p.text),
                )
                .child(
                    text("主攻 Chrome 全渠道与多 Profile，同时兼容 Arc / Edge / Brave / Firefox / Zen / Safari")
                        .font(FONT_SUB)
                        .color(p.text_secondary),
                ),
        )
        .child(accent_button("sw-rescan-favs", "立即重扫", p, |st, _tx| {
            let _ = st.dispatch(SettingsAction::RescanFavorites);
        }));

    let mut list = col().gap(6.0);
    if s.diagnostics.browser_sources.is_empty() {
        list = list.child(
            text("暂未探测到默认路径下的浏览器书签文件。若 Chrome 数据目录被自定义，可在下方「额外浏览器书签目录」填入路径。")
                .font(FONT_SUB)
                .color(p.text_secondary),
        );
    } else {
        for (idx, src) in s.diagnostics.browser_sources.iter().enumerate() {
            let status_badge = if src.permission_denied {
                badge_pill("缺少完全磁盘访问权限", p.warn_bg, p.warn_text)
            } else if src.parse_error {
                badge_pill("解析失败", p.error_bg, p.error_text)
            } else if src.count == 0 {
                badge_pill("0 条", p.badge_bg, p.text_muted)
            } else {
                badge_pill(&format!("{} 条", src.count), p.ok_bg, p.ok_text)
            };

            let mut src_row = row()
                .key(format!("sw-bsrc-{idx}"))
                .w_full()
                .px(10.0)
                .py(7.0)
                .radius(7.0)
                .center_y()
                .gap(8.0)
                .fill(p.window_bg)
                .child(
                    text(format!("{} · {}", src.browser_name, src.profile))
                        .font(FONT_LABEL)
                        .color(p.text)
                        .single_line(),
                )
                .child(spacer())
                .child(status_badge);

            if src.permission_denied {
                src_row = src_row.child(subtle_button(
                    format!("sw-bsrc-perm-{idx}"),
                    "去授权",
                    p,
                    |st, _tx| {
                        let _ = st.dispatch(SettingsAction::OpenFullDiskAccessSettings);
                    },
                ));
            }
            list = list.child(src_row);
        }
    }

    card_shell(
        col()
            .gap(10.0)
            .child(header)
            .child(el().h(1.0).w_full().fill(p.divider))
            .child(list),
        p,
    )
}

fn custom_favorites_card(s: &SettingsWindowState, p: &Palette) -> El {
    let mut items_col = col().gap(6.0);
    if s.diagnostics.custom_favorites.is_empty() {
        items_col = items_col.child(
            text("还没有自定义快捷收藏，可在下方直接添加常用网址、本地目录或文本片段。")
                .font(FONT_SUB)
                .color(p.text_muted),
        );
    } else {
        for (idx, item) in s.diagnostics.custom_favorites.iter().enumerate() {
            let item_for_edit = item.clone();
            let title_del = item.title.clone();
            let target_del = item.target.clone();
            let mut meta_row = row()
                .gap(6.0)
                .center_y()
                .child(text(item.title.as_str()).font(FONT_LABEL).color(p.text))
                .child(badge_pill(item.kind.label(), p.badge_bg, p.text_secondary));
            if let Some(alias) = item.alias.as_deref().filter(|a| !a.is_empty()) {
                meta_row =
                    meta_row.child(badge_pill(&format!("#{alias}"), p.accent_soft, p.accent));
            }
            items_col = items_col.child(
                row()
                    .key(format!("sw-fav-item-{idx}"))
                    .w_full()
                    .px(10.0)
                    .py(7.0)
                    .radius(7.0)
                    .center_y()
                    .gap(8.0)
                    .fill(p.window_bg)
                    .child(
                        col().grow(1.0).min_w(0.0).gap(2.0).child(meta_row).child(
                            text(item.target.as_str())
                                .font(FONT_SUB)
                                .color(p.text_secondary)
                                .single_line()
                                .elide_middle(),
                        ),
                    )
                    .child(subtle_button(
                        format!("sw-fav-edit-{idx}"),
                        "编辑",
                        p,
                        move |st, tx| {
                            st.begin_edit_custom_favorite(&item_for_edit, tx);
                        },
                    ))
                    .child(subtle_button(
                        format!("sw-fav-del-{idx}"),
                        "删除",
                        p,
                        move |st, _tx| {
                            let _ = st.dispatch(SettingsAction::RemoveCustomFavorite {
                                title: title_del.clone(),
                                target: target_del.clone(),
                            });
                        },
                    )),
            );
        }
    }

    // 快捷新增表单
    let mut kind_row = row().gap(6.0).center_y();
    for kind in [
        CustomFavKind::Url,
        CustomFavKind::Path,
        CustomFavKind::Snippet,
    ] {
        let active = s.fav_kind == kind;
        let k_id = match kind {
            CustomFavKind::Url => "url",
            CustomFavKind::Path => "path",
            CustomFavKind::Snippet => "snippet",
        };
        kind_row = kind_row.child(
            row()
                .key(format!("sw-fav-kind-{k_id}"))
                .h(26.0)
                .px(10.0)
                .radius(6.0)
                .center_y()
                .fill(if active { p.accent } else { p.badge_bg })
                .on_press(move |st: &mut SettingsWindowState, _tx: &mut Tx| {
                    st.fav_kind = kind;
                })
                .child(
                    text(kind.label())
                        .font(FONT_META)
                        .color(if active {
                            Color::WHITE
                        } else {
                            p.text_secondary
                        })
                        .single_line(),
                ),
        );
    }

    let is_editing_fav = s.editing_custom_favorite.is_some();
    let mut submit_row = row().w_full().gap(8.0).center_y().child(form_input(
        "sw-fav-target",
        &s.fav_target,
        s.fav_kind.placeholder(),
        p,
        |st| &mut st.fav_target,
    ));
    if is_editing_fav {
        submit_row = submit_row.child(subtle_button(
            "sw-fav-cancel-edit",
            "取消",
            p,
            |st, _tx| {
                st.cancel_edit_custom_favorite();
            },
        ));
    }
    submit_row = submit_row.child(accent_button(
        "sw-fav-add",
        if is_editing_fav {
            "保存修改"
        } else {
            "添加收藏"
        },
        p,
        |st, _tx| {
            st.submit_custom_favorite();
        },
    ));

    let add_form = col()
        .gap(8.0)
        .padding(12.0)
        .radius(8.0)
        .fill(p.window_bg)
        .border(1.0, if is_editing_fav { p.accent } else { p.border })
        .child(
            row()
                .w_full()
                .center_y()
                .gap(8.0)
                .child(
                    text(if is_editing_fav {
                        "编辑自定义收藏"
                    } else {
                        "添加自定义收藏"
                    })
                    .font(FONT_LABEL)
                    .color(p.text),
                )
                .child(spacer())
                .child(kind_row),
        )
        .child(
            row()
                .w_full()
                .gap(8.0)
                .child(form_input(
                    "sw-fav-title",
                    &s.fav_title,
                    "标题（如：公司内网）",
                    p,
                    |st| &mut st.fav_title,
                ))
                .child(form_input(
                    "sw-fav-alias",
                    &s.fav_alias,
                    "检索别名（可选，如 oa）",
                    p,
                    |st| &mut st.fav_alias,
                )),
        )
        .child(submit_row);

    card_shell(
        col()
            .gap(10.0)
            .child(
                row().w_full().center_y().child(
                    text(format!(
                        "自定义快捷收藏（{} 项，置顶剪贴板 {} 项）",
                        s.diagnostics.custom_favorites.len(),
                        s.diagnostics.pinned_count
                    ))
                    .font(FONT_SECTION)
                    .color(p.text),
                ),
            )
            .child(el().h(1.0).w_full().fill(p.divider))
            .child(items_col)
            .child(add_form),
        p,
    )
}

fn form_input(
    key: &'static str,
    edit: &TextEdit,
    placeholder: &str,
    p: &Palette,
    accessor: fn(&mut SettingsWindowState) -> &mut TextEdit,
) -> El {
    let inner = text_input(edit, FONT_BODY)
        .key(key)
        .label(placeholder)
        .single_line()
        .placeholder(placeholder, p.text_muted)
        .color(p.text)
        .grow(1.0)
        .min_w(0.0)
        .on_edit(accessor);
    row()
        .grow(1.0)
        .min_w(0.0)
        .h(32.0)
        .px(10.0)
        .radius(6.0)
        .center_y()
        .fill(p.card_bg)
        .border(1.0, p.border)
        .on_press(move |st: &mut SettingsWindowState, tx: &mut Tx| {
            accessor(st).focused = true;
            tx.focus(key, false);
        })
        .child(inner)
}

fn setting_control_row(s: &SettingsWindowState, r: &SettingsRow, p: &Palette) -> El {
    let key_str = r.key.to_string();
    let is_editing = s
        .editing_setting
        .as_ref()
        .is_some_and(|(k, _)| k == r.key.as_ref());

    let is_capturing_hk = s.capturing_hotkey_key.as_deref() == Some(r.key.as_ref());
    let control = if is_capturing_hk {
        let k_cap = key_str.clone();
        accent_button(
            format!("sw-hotkey-{key_str}"),
            "按下组合键… (Esc 取消)",
            p,
            move |st, tx| {
                st.toggle_hotkey_capture(&k_cap, tx);
            },
        )
    } else if is_editing {
        let edit_buf = &s.editing_setting.as_ref().expect("checked is_editing").1;
        row()
            .gap(6.0)
            .center_y()
            .child(
                row()
                    .w(210.0)
                    .h(30.0)
                    .px(8.0)
                    .radius(6.0)
                    .center_y()
                    .fill(p.window_bg)
                    .border(1.0, p.accent)
                    .child(
                        text_input(edit_buf, FONT_BODY)
                            .key("sw-edit-input")
                            .label(r.label.as_ref())
                            .single_line()
                            .color(p.text)
                            .grow(1.0)
                            .min_w(0.0)
                            .on_edit(|st: &mut SettingsWindowState| st.inline_edit_mut())
                            .on_input_key(
                                |st: &mut SettingsWindowState, ev: &KeyEvent, tx: &mut Tx| {
                                    st.handle_key(ev, tx)
                                },
                            ),
                    ),
            )
            .child(accent_button("sw-edit-save", "保存", p, |st, tx| {
                st.commit_inline_edit(tx);
            }))
            .child(subtle_button("sw-edit-cancel", "取消", p, |st, tx| {
                st.cancel_inline_edit(tx);
            }))
    } else {
        match (&r.kind, &r.value) {
            (SettingKind::Bool, SettingValue::Bool(on)) => {
                let on_val = *on;
                let k = key_str.clone();
                clickable_switch(
                    format!("sw-setting-{key_str}"),
                    on_val,
                    p,
                    move |st, _tx| {
                        let _ = st.dispatch(SettingsAction::ApplySetting {
                            key: k.clone(),
                            value: SettingValue::Bool(!on_val),
                        });
                    },
                )
            }
            (SettingKind::Hotkey, SettingValue::Hotkey(hk)) => {
                let label = format!("{}（点击修改）", hk);
                let k_hk = key_str.clone();
                subtle_button(format!("sw-hotkey-{key_str}"), &label, p, move |st, tx| {
                    st.toggle_hotkey_capture(&k_hk, tx);
                })
            }
            (SettingKind::Enum(options), SettingValue::Enum(current)) => {
                let mut seg = row().gap(4.0).center_y();
                for opt in *options {
                    let selected = opt.value == current.as_str();
                    let k = key_str.clone();
                    let val = opt.value.to_string();
                    seg = seg.child(
                        row()
                            .key(format!("sw-enum-{key_str}-{}", opt.value))
                            .h(28.0)
                            .px(10.0)
                            .radius(6.0)
                            .center_y()
                            .fill(if selected { p.accent } else { p.badge_bg })
                            .on_press(move |st: &mut SettingsWindowState, _tx: &mut Tx| {
                                let _ = st.dispatch(SettingsAction::ApplySetting {
                                    key: k.clone(),
                                    value: SettingValue::Enum(val.clone()),
                                });
                            })
                            .child(
                                text(opt.label)
                                    .font(FONT_META)
                                    .color(if selected {
                                        Color::WHITE
                                    } else {
                                        p.text_secondary
                                    })
                                    .single_line(),
                            ),
                    );
                }
                seg
            }
            (SettingKind::Path, SettingValue::Path(path)) => {
                let k = key_str.clone();
                row()
                    .gap(8.0)
                    .center_y()
                    .child(
                        text(path.to_string_lossy().into_owned())
                            .font(FONT_SUB)
                            .color(p.text_muted)
                            .single_line()
                            .elide_middle()
                            .w(210.0),
                    )
                    .child(subtle_button(
                        format!("sw-setting-{key_str}"),
                        "打开",
                        p,
                        move |st, _tx| {
                            let _ = st.dispatch(SettingsAction::OpenSettingPath { key: k.clone() });
                        },
                    ))
            }
            (SettingKind::Integer { .. }, SettingValue::Integer(n)) => {
                let k = key_str.clone();
                let cur = n.to_string();
                row()
                    .gap(8.0)
                    .center_y()
                    .child(badge_pill(&cur, p.badge_bg, p.text))
                    .child(subtle_button(
                        format!("sw-setting-{key_str}"),
                        "修改",
                        p,
                        move |st, tx| st.begin_inline_edit(&k, &cur, tx),
                    ))
            }
            (SettingKind::String, SettingValue::String(v)) => {
                let k = key_str.clone();
                let cur = v.clone();
                let display = if v.is_empty() {
                    "(未设置)".to_string()
                } else {
                    v.clone()
                };
                row()
                    .gap(8.0)
                    .center_y()
                    .child(
                        text(display)
                            .font(FONT_SUB)
                            .color(if v.is_empty() { p.text_muted } else { p.accent })
                            .single_line()
                            .elide_middle()
                            .w(180.0),
                    )
                    .child(subtle_button(
                        format!("sw-setting-{key_str}"),
                        "编辑",
                        p,
                        move |st, tx| st.begin_inline_edit(&k, &cur, tx),
                    ))
            }
            _ => el(),
        }
    };

    let mut label_col = col()
        .grow(1.0)
        .min_w(0.0)
        .gap(2.0)
        .child(text(r.label.as_ref()).font(FONT_LABEL).color(p.text));
    if let Some(desc) = r.description.as_deref() {
        label_col = label_col.child(text(desc).font(FONT_SUB).color(p.text_secondary));
    }

    row()
        .key(format!("sw-row-{}", r.key.as_ref()))
        .w_full()
        .py(8.0)
        .px(10.0)
        .gap(12.0)
        .radius(8.0)
        .center_y()
        .fill(p.window_bg)
        .child(label_col)
        .child(control)
}

fn status_banner(s: &SettingsWindowState, p: &Palette) -> Option<El> {
    if let Some(err) = s.error.as_deref().or(s.model.error.as_deref()) {
        return Some(
            row()
                .key("sw-banner-error")
                .w_full()
                .px(16.0)
                .py(8.0)
                .fill(p.error_bg)
                .child(text(err).font(FONT_SUB).color(p.error_text)),
        );
    }
    if let Some(notice) = s.notice.as_deref() {
        return Some(
            row()
                .key("sw-banner-notice")
                .w_full()
                .px(16.0)
                .py(8.0)
                .fill(p.accent_soft)
                .child(text(notice).font(FONT_SUB).color(p.accent)),
        );
    }
    if s.model.restart_required {
        return Some(
            row()
                .key("sw-banner-restart")
                .w_full()
                .px(16.0)
                .py(8.0)
                .fill(p.warn_bg)
                .child(
                    text("部分设置改动需要重启 sakana 后生效")
                        .font(FONT_SUB)
                        .color(p.warn_text),
                ),
        );
    }
    None
}

fn section_title(title: &str, subtitle: &str, p: &Palette) -> El {
    col()
        .gap(3.0)
        .child(text(title).font(FONT_HERO).color(p.text))
        .child(text(subtitle).font(FONT_SUB).color(p.text_secondary))
}

fn section_card(title: &str, content: El, p: &Palette) -> El {
    card_shell(
        col()
            .gap(10.0)
            .child(text(title).font(FONT_SECTION).color(p.text))
            .child(content),
        p,
    )
}

fn card_shell(content: El, p: &Palette) -> El {
    col()
        .w_full()
        .padding(14.0)
        .radius(10.0)
        .fill(p.card_bg)
        .border(1.0, p.border)
        .child(content)
}

fn badge_pill(label: &str, bg: Color, fg: Color) -> El {
    row()
        .h(20.0)
        .px(7.0)
        .radius(5.0)
        .center_y()
        .fill(bg)
        .child(text(label).font(FONT_META).color(fg).single_line())
}

fn accent_button(
    key: impl Into<String>,
    label: &str,
    p: &Palette,
    on_press: impl Fn(&mut SettingsWindowState, &mut Tx) + 'static,
) -> El {
    let cb = Rc::new(on_press);
    row()
        .key(key.into())
        .h(30.0)
        .px(12.0)
        .radius(7.0)
        .center_y()
        .fill(p.accent)
        .on_press(move |st: &mut SettingsWindowState, tx: &mut Tx| cb(st, tx))
        .child(
            text(label)
                .font(FONT_LABEL)
                .color(Color::WHITE)
                .single_line(),
        )
}

fn subtle_button(
    key: impl Into<String>,
    label: &str,
    p: &Palette,
    on_press: impl Fn(&mut SettingsWindowState, &mut Tx) + 'static,
) -> El {
    let cb = Rc::new(on_press);
    row()
        .key(key.into())
        .h(28.0)
        .px(10.0)
        .radius(6.0)
        .center_y()
        .fill(p.badge_bg)
        .border(1.0, p.border)
        .on_press(move |st: &mut SettingsWindowState, tx: &mut Tx| cb(st, tx))
        .child(text(label).font(FONT_META).color(p.text).single_line())
}

fn clickable_switch(
    key: String,
    on: bool,
    p: &Palette,
    on_press: impl Fn(&mut SettingsWindowState, &mut Tx) + 'static,
) -> El {
    let cb = Rc::new(on_press);
    let knob = el().size(14.0, 14.0).radius(7.0).fill(Color::WHITE).pin(
        Some(if on { 18.0 } else { 2.0 }),
        Some(2.0),
        None,
        None,
    );
    el().key(key)
        .size(34.0, 18.0)
        .radius(9.0)
        .fill(if on { p.accent } else { p.switch_off })
        .on_press(move |st: &mut SettingsWindowState, tx: &mut Tx| cb(st, tx))
        .child(knob)
}
