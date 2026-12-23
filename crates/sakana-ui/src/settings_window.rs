//! 独立常规窗口形态的「sakana 设置中心」与「首次安装 4 步引导向导」（方案 A）。
//!
//! 设计原则：
//! - 对标 Wox 独立设置窗口的清晰分栏与即改即生效体验，同时坚守 sakana 的克制美学；
//! - 零平台 FFI / 零具体模块依赖：通过纯数据快照（`SettingsDiagnostics`）与动作桥接回调
//!   （`SettingsActionHandler`）与宿主通信；
//! - 全界面 100% 支持鼠标点击与键盘操作，并可完全在 Rune 无头 `Runtime` 中进行几何与交互审计。

use crate::icons;
use crate::state::{is_modifier_physical_key, key_event_to_hotkey, physical_key_to_hotkey};
use crate::theme::{Palette, format_hotkey_display};
use rune::tok::TextStyle;
use rune::{
    Color, Cx, El, Key, KeyEvent, PhysicalInput, PhysicalKeyCode, ScrollSpec, TextEdit, Tx, col,
    el, icon, row, spacer, text, text_input,
};
use sakana_core::{
    KEY_AUTO_UPDATE_CHECK, KEY_DND_MODE, KEY_FORCE_ENGLISH, KEY_HIDE_ON_FOCUS_LOSS, KEY_HOTKEY,
    KEY_LOG_FILE, KEY_QUERY_DEBOUNCE_MS, KEY_RESULT_LIMIT, KEY_START_ON_BOOT, SettingsModel,
    SettingsRow,
};
use sakana_protocol::{Hotkey, SettingKind, SettingValue};
use std::rc::Rc;

pub const SETTINGS_WINDOW_WIDTH: f32 = 860.0;
pub const SETTINGS_WINDOW_HEIGHT: f32 = 600.0;
pub const SETTINGS_TITLEBAR_HEIGHT: f32 = 48.0;

const BOOKMARK_PATHS_KEY: &str = "module.favorites.extra_dirs";

const FONT_HERO: TextStyle = TextStyle::new(18.0, 600.0).lh(24.0);
const FONT_HEADER_TITLE: TextStyle = TextStyle::new(15.0, 600.0).lh(20.0);
const FONT_SECTION: TextStyle = TextStyle::new(13.5, 600.0).lh(18.0);
const FONT_GROUP_LABEL: TextStyle = TextStyle::new(12.0, 600.0).lh(16.0);
const FONT_BODY: TextStyle = TextStyle::new(13.0, 400.0).lh(18.0);
const FONT_LABEL: TextStyle = TextStyle::new(12.5, 500.0).lh(17.0);
const FONT_SUB: TextStyle = TextStyle::new(11.5, 400.0).lh(16.0);
const FONT_META: TextStyle = TextStyle::new(11.0, 500.0).lh(14.0);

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

    /// 纯文本环境下的简写图标。
    pub fn glyph(self) -> &'static str {
        match self {
            Self::General => "⚙",
            Self::Apps => "⌘",
            Self::Clipboard => "≡",
            Self::Favorites => "★",
            Self::Extensions => "▸",
        }
    }

    fn icon(self) -> &'static rune::Icon {
        match self {
            Self::General => &icons::SLIDERS,
            Self::Apps => &icons::APPS,
            Self::Clipboard => &icons::CLIP,
            Self::Favorites => &icons::STAR,
            Self::Extensions => &icons::COMMAND,
        }
    }

    pub fn subtitle(self) -> &'static str {
        match self {
            Self::General => "快捷键、输入法、权限与更新",
            Self::Apps => "应用目录与搜索索引",
            Self::Clipboard => "粘贴方式、隐私与保留时间",
            Self::Favorites => "常用链接、路径、片段与浏览器书签",
            Self::Extensions => "链接模板、文本片段与脚本",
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
    /// 兼容原有字段名。只表示 Safari 书签可读取，不代表已获得系统级磁盘权限。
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
    CheckForUpdates,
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
    /// 进入/退出热键录制时挂起或恢复本应用已注册的全局热键，消除 Carbon 截获竞争。
    SetHotkeyCapture(bool),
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

/// 带单调版本票据的双窗动作处理器：用于丢弃乱序/陈旧的异步回推快照。
pub type SettingsTicketedActionHandler =
    Box<dyn FnMut(u64, SettingsAction) -> Result<SettingsActionOutcome, String>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PendingFormSubmission {
    InlineEdit { ticket: u64 },
    CustomFavorite { ticket: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FavInputField {
    Title,
    Target,
    Alias,
}

enum PendingDelete {
    History,
    Favorite { title: String, target: String },
}

pub struct SettingsWindowState {
    pending_delete: Option<PendingDelete>,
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
    action_seq: u64,
    refresh_permissions_on_return: bool,
    pending_submission: Option<PendingFormSubmission>,
    hotkey_capture_suspended: bool,
    hotkey_swallow_key: Option<PhysicalKeyCode>,
    handler: Option<SettingsTicketedActionHandler>,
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
            pending_delete: None,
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
            action_seq: 0,
            refresh_permissions_on_return: false,
            pending_submission: None,
            hotkey_capture_suspended: false,
            hotkey_swallow_key: None,
            handler: None,
        }
    }

    pub fn set_action_handler(&mut self, mut handler: SettingsActionHandler) {
        self.handler = Some(Box::new(move |_ticket, action| handler(action)));
    }

    pub fn set_ticketed_action_handler(&mut self, handler: SettingsTicketedActionHandler) {
        self.handler = Some(handler);
    }

    pub fn current_action_seq(&self) -> u64 {
        self.action_seq
    }

    fn sync_hotkey_capture_suspension(&mut self) {
        let want = self.capturing_hotkey_key.is_some();
        if want == self.hotkey_capture_suspended {
            return;
        }
        self.hotkey_capture_suspended = want;
        let Some(mut handler) = self.handler.take() else {
            return;
        };
        let _ = handler(self.action_seq, SettingsAction::SetHotkeyCapture(want));
        self.handler = Some(handler);
    }

    fn exit_hotkey_capture(&mut self, clear_notice: bool) {
        self.capturing_hotkey_key = None;
        if clear_notice {
            self.notice = None;
        }
        self.sync_hotkey_capture_suspension();
    }

    pub fn clear_fav_input_focus(&mut self) {
        self.fav_title.focused = false;
        self.fav_target.focused = false;
        self.fav_alias.focused = false;
    }

    pub fn has_fav_input_focus(&self) -> bool {
        self.fav_title.focused || self.fav_target.focused || self.fav_alias.focused
    }

    fn focus_fav_field(&mut self, field: FavInputField, tx: &mut Tx) {
        self.exit_hotkey_capture(false);
        if self.editing_setting.is_some() {
            self.editing_setting = None;
            self.pending_submission = None;
        }
        self.clear_fav_input_focus();
        let key = match field {
            FavInputField::Title => {
                self.fav_title.focused = true;
                "sw-fav-title"
            }
            FavInputField::Target => {
                self.fav_target.focused = true;
                "sw-fav-target"
            }
            FavInputField::Alias => {
                self.fav_alias.focused = true;
                "sw-fav-alias"
            }
        };
        tx.focus(key, false);
    }

    fn complete_pending_submission(&mut self, ticket: u64) {
        let Some(pending) = self.pending_submission else {
            return;
        };
        match pending {
            PendingFormSubmission::InlineEdit { ticket: t } if t == ticket => {
                self.editing_setting = None;
                self.pending_submission = None;
            }
            PendingFormSubmission::CustomFavorite { ticket: t } if t == ticket => {
                self.editing_custom_favorite = None;
                self.fav_title.clear();
                self.fav_target.clear();
                self.fav_alias.clear();
                self.clear_fav_input_focus();
                self.pending_submission = None;
            }
            _ => {
                self.pending_submission = None;
            }
        }
    }

    pub fn sync_snapshot(
        &mut self,
        model: SettingsModel,
        diagnostics: SettingsDiagnostics,
        mode: Option<SettingsWindowMode>,
    ) {
        self.action_seq = self.action_seq.saturating_add(1);
        self.pending_delete = None;
        self.exit_hotkey_capture(true);
        self.clear_fav_input_focus();
        self.pending_submission = None;
        self.model = model;
        self.diagnostics = diagnostics;
        if let Some(m) = mode {
            self.mode = m;
        }
        self.editing_setting = None;
        self.error = None;
    }

    /// 冷启动引导同步：若用户已开始切步骤、改动设置或正在录制热键，绝不回滚其步骤或打断录制；
    /// 若冷启动有初始热键冲突告警，在引导页顶部温和提示用户前往「2 快捷键」重新录制。
    pub fn sync_snapshot_initial(
        &mut self,
        model: SettingsModel,
        diagnostics: SettingsDiagnostics,
        boot_warning: Option<String>,
    ) {
        if self.action_seq > 0 || self.capturing_hotkey_key.is_some() {
            return;
        }
        self.model = model;
        self.diagnostics = diagnostics;
        if let Some(warn) = boot_warning
            && self.error.is_none()
        {
            self.error = Some(warn);
        }
    }

    pub fn select_tab(&mut self, tab: SettingsTab) {
        self.active_tab = tab;
        self.pending_delete = None;
        self.exit_hotkey_capture(true);
        self.clear_fav_input_focus();
        self.editing_setting = None;
        self.pending_submission = None;
        self.error = None;
    }

    pub fn set_step(&mut self, step: OnboardingStep) {
        self.mode = SettingsWindowMode::Onboarding(step);
        self.pending_delete = None;
        self.exit_hotkey_capture(true);
        self.clear_fav_input_focus();
        self.editing_setting = None;
        self.pending_submission = None;
        self.error = None;
    }

    pub fn start_onboarding(&mut self) {
        self.mode = SettingsWindowMode::Onboarding(OnboardingStep::WelcomePermissions);
        self.exit_hotkey_capture(true);
        self.clear_fav_input_focus();
        self.editing_setting = None;
        self.pending_submission = None;
        self.error = None;
    }

    pub fn on_window_closed(&mut self, tx: &mut Tx) {
        self.refresh_permissions_on_return = false;
        self.pending_delete = None;
        self.exit_hotkey_capture(true);
        self.clear_fav_input_focus();
        self.hotkey_swallow_key = None;
        self.editing_setting = None;
        self.pending_submission = None;
        tx.blur();
    }

    pub fn on_window_focus_gained(&mut self) {
        // 只在刚从授权面板返回时重读，避免普通切窗、文件选择器和编辑提交互相覆盖。
        if std::mem::take(&mut self.refresh_permissions_on_return)
            && self.pending_submission.is_none()
            && self.capturing_hotkey_key.is_none()
        {
            let _ = self.dispatch(SettingsAction::RefreshDiagnostics);
        }
    }

    pub fn on_window_focus_lost(&mut self, tx: &mut Tx) {
        self.pending_delete = None;
        if self.capturing_hotkey_key.is_some() {
            self.exit_hotkey_capture(true);
            self.hotkey_swallow_key = None;
            tx.blur();
        }
    }

    pub fn toggle_hotkey_capture(&mut self, key: &str, tx: &mut Tx) {
        self.clear_fav_input_focus();
        self.editing_setting = None;
        self.pending_submission = None;
        self.error = None;
        if self.capturing_hotkey_key.as_deref() == Some(key) {
            self.exit_hotkey_capture(true);
            tx.blur();
        } else {
            self.capturing_hotkey_key = Some(key.to_string());
            self.hotkey_swallow_key = None;
            self.notice = Some("请按下新的全局组合键（需含 ⌘ / ⌃ / ⌥），按 Esc 取消".into());
            self.sync_hotkey_capture_suspension();
            tx.focus("sw-root", false);
        }
    }

    pub fn begin_inline_edit(&mut self, key: &str, current: &str, tx: &mut Tx) {
        self.exit_hotkey_capture(false);
        self.clear_fav_input_focus();
        self.pending_submission = None;
        self.error = None;
        let mut edit = TextEdit::new(current);
        edit.focused = true;
        self.editing_setting = Some((key.to_string(), edit));
        tx.focus_when_shown("sw-edit-input", false);
    }

    pub fn cancel_inline_edit(&mut self, tx: &mut Tx) {
        self.editing_setting = None;
        self.pending_submission = None;
        tx.blur();
    }

    fn choose_bookmark_source(&mut self, tx: &mut Tx) {
        if self.editing_setting.is_some() || self.pending_submission.is_some() {
            self.error = Some("请先完成正在编辑的设置".into());
            return;
        }
        self.exit_hotkey_capture(true);
        let ticket = self.action_seq;
        let options = rune::FileDialogOptions {
            title: "添加浏览器书签来源".into(),
            ..Default::default()
        }
        .allow_directories(true)
        .add_to_recent(false)
        .message("选择浏览器的用户配置目录、书签文件或导出的书签 HTML。")
        .confirm_label("添加来源");
        tx.open_file(options, move |s: &mut Self, result, _| {
            if s.action_seq != ticket {
                return;
            }
            let path = match result {
                Ok(Some(path)) => path,
                Ok(None) => return,
                Err(_) => {
                    s.error =
                        Some("无法打开文件选择器，请在下方的「额外书签来源」中填写路径".into());
                    return;
                }
            };
            let Some(path) = path.to_str().filter(|p| !p.contains(':') && p.trim() == *p) else {
                s.error = Some("请选择不含冒号或首尾空格的路径".into());
                return;
            };
            let Some(SettingValue::String(current)) =
                s.find_row(BOOKMARK_PATHS_KEY).map(|r| &r.value)
            else {
                return;
            };
            if current.split(':').any(|p| p.trim() == path) {
                let _ = s.dispatch(SettingsAction::RescanFavorites);
                return;
            }
            let text = if current.trim().is_empty() {
                path.to_owned()
            } else {
                format!("{current}:{path}")
            };
            let _ = s.dispatch(SettingsAction::ApplySettingText {
                key: BOOKMARK_PATHS_KEY.into(),
                text,
            });
        });
    }

    pub fn commit_inline_edit(&mut self, tx: &mut Tx) {
        let Some((key, edit)) = self.editing_setting.as_ref() else {
            return;
        };
        let key = key.clone();
        let text_val = edit.text.clone();
        let next_ticket = self.action_seq.saturating_add(1);
        self.pending_submission = Some(PendingFormSubmission::InlineEdit {
            ticket: next_ticket,
        });
        if self
            .dispatch(SettingsAction::ApplySettingText {
                key,
                text: text_val,
            })
            .is_err()
        {
            // 同步校验失败保留编辑框让用户修正
            self.pending_submission = None;
            if let Some((_, ref mut edit)) = self.editing_setting {
                edit.focused = true;
            }
            tx.focus_when_shown("sw-edit-input", false);
        } else if self.editing_setting.is_none() {
            // 同步 Applied 已关闭编辑框；双窗 Pending 模式保留编辑框至异步回执确认。
            tx.blur();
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
        self.exit_hotkey_capture(false);
        self.clear_fav_input_focus();
        self.editing_setting = None;
        self.pending_submission = None;
        self.error = None;
        self.editing_custom_favorite = Some((item.title.clone(), item.target.clone()));
        self.fav_kind = item.kind;
        self.fav_title = TextEdit::new(&item.title);
        self.fav_title.focused = true;
        self.fav_target = TextEdit::new(&item.target);
        self.fav_alias = TextEdit::new(item.alias.as_deref().unwrap_or(""));
        tx.scroll_into_view("sw-fav-form");
        tx.focus_when_shown("sw-fav-title", false);
    }

    pub fn cancel_edit_custom_favorite(&mut self) {
        self.editing_custom_favorite = None;
        self.pending_submission = None;
        self.fav_title.clear();
        self.fav_target.clear();
        self.fav_alias.clear();
        self.clear_fav_input_focus();
        self.error = None;
    }

    pub fn submit_custom_favorite(&mut self) {
        let title = self.fav_title.text.trim().to_string();
        let target = self.fav_target.text.trim().to_string();
        let alias = self.fav_alias.text.trim().to_string();
        if title.is_empty() || target.is_empty() {
            self.error = Some("请填写标题和收藏内容".into());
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
        let next_ticket = self.action_seq.saturating_add(1);
        self.pending_submission = Some(PendingFormSubmission::CustomFavorite {
            ticket: next_ticket,
        });
        if self.dispatch(action).is_err() {
            self.pending_submission = None;
        }
    }

    pub fn complete_onboarding(&mut self, open_launcher: bool, tx: &mut Tx) {
        self.exit_hotkey_capture(true);
        self.clear_fav_input_focus();
        self.pending_submission = None;
        let _ = self.dispatch(SettingsAction::CompleteOnboarding { open_launcher });
        self.mode = SettingsWindowMode::Settings;
        self.editing_setting = None;
        tx.close_window();
    }

    pub fn apply_refresh_result(&mut self, res: Result<SettingsRefreshPayload, String>) {
        let _ = self.apply_refresh_result_for_ticket(self.action_seq, res);
    }

    /// 带单调票据栅栏的异步刷新回执：过期票据直接丢弃，防止旧快照覆盖新热键或新设置；
    /// 表单提交在收到 `Ok` 后才关闭/清空，`Err` 时保留用户输入供原地修正。
    pub fn apply_refresh_result_for_ticket(
        &mut self,
        ticket: u64,
        res: Result<SettingsRefreshPayload, String>,
    ) -> bool {
        if ticket < self.action_seq {
            return false;
        }
        match res {
            Ok(payload) => {
                self.model = payload.model;
                self.diagnostics = payload.diagnostics;
                self.notice = payload.notice;
                self.error = None;
                self.complete_pending_submission(ticket);
            }
            Err(err) => {
                self.refresh_permissions_on_return = false;
                self.error = Some(err);
                if let Some(PendingFormSubmission::InlineEdit { ticket: t }) =
                    self.pending_submission
                    && t == ticket
                    && let Some((_, ref mut edit)) = self.editing_setting
                {
                    edit.focused = true;
                }
                self.pending_submission = None;
            }
        }
        true
    }

    pub fn dispatch(&mut self, action: SettingsAction) -> Result<(), String> {
        if matches!(action, SettingsAction::SetHotkeyCapture(_)) {
            let Some(mut handler) = self.handler.take() else {
                return Ok(());
            };
            let res = handler(self.action_seq, action);
            self.handler = Some(handler);
            return res.map(|_| ());
        }
        self.action_seq = self.action_seq.saturating_add(1);
        let ticket = self.action_seq;
        let Some(mut handler) = self.handler.take() else {
            self.complete_pending_submission(ticket);
            return Ok(());
        };
        let opens_privacy = matches!(
            action,
            SettingsAction::OpenAccessibilitySettings | SettingsAction::OpenFullDiskAccessSettings
        );
        let res = handler(ticket, action);
        self.refresh_permissions_on_return = opens_privacy && res.is_ok();
        self.handler = Some(handler);
        match res {
            Ok(SettingsActionOutcome::Applied(payload)) => {
                let _ = self.apply_refresh_result_for_ticket(ticket, Ok(*payload));
                Ok(())
            }
            Ok(SettingsActionOutcome::Pending) => {
                self.error = None;
                Ok(())
            }
            Err(err) => {
                self.pending_submission = None;
                self.error = Some(err.clone());
                Err(err)
            }
        }
    }

    fn commit_captured_hotkey(&mut self, target_key: String, hk: Hotkey, tx: &mut Tx) {
        // 先派发 ApplySetting（此时仍处于录制挂起态，便于宿主在 FIFO 队列中先改期望热键再恢复），
        // 再统一退出录制并恢复全部全局热键。
        let _ = self.dispatch(SettingsAction::ApplySetting {
            key: target_key,
            value: SettingValue::Hotkey(hk),
        });
        self.exit_hotkey_capture(false);
        tx.blur();
    }

    /// 物理键捕获路径：在 macOS `Option+键` 转成死键/特殊字符前直接提取物理键码（如 `⌥ Space`、`⌥⇧V`），
    /// 并吞掉触发键的重复与松键事件。
    pub fn handle_physical_input(&mut self, ev: &PhysicalInput, tx: &mut Tx) -> bool {
        match *ev {
            PhysicalInput::FocusLost => {
                if self.capturing_hotkey_key.is_some() {
                    self.exit_hotkey_capture(true);
                    self.hotkey_swallow_key = None;
                    return true;
                }
                false
            }
            PhysicalInput::Modifiers(_) => self.capturing_hotkey_key.is_some(),
            PhysicalInput::Key {
                key,
                mods,
                pressed,
                repeat,
                ..
            } => {
                if self.hotkey_swallow_key == Some(key) {
                    if !pressed {
                        self.hotkey_swallow_key = None;
                    }
                    return true;
                }
                let Some(target_key) = self.capturing_hotkey_key.clone() else {
                    return false;
                };
                if !pressed || repeat || is_modifier_physical_key(key) {
                    return true;
                }
                self.hotkey_swallow_key = Some(key);
                if key == PhysicalKeyCode::Escape
                    && !mods.ctrl
                    && !mods.alt
                    && !mods.cmd
                    && !mods.logo
                {
                    self.exit_hotkey_capture(true);
                    tx.blur();
                    return true;
                }
                if let Some(hk) = physical_key_to_hotkey(key, mods) {
                    self.commit_captured_hotkey(target_key, hk, tx);
                } else {
                    self.error = Some("全局热键至少需要包含 ⌘ / ⌃ / ⌥ 修饰键".into());
                }
                true
            }
        }
    }

    fn request_delete(&mut self, target: PendingDelete, tx: &mut Tx) {
        self.exit_hotkey_capture(true);
        self.clear_fav_input_focus();
        self.pending_delete = Some(target);
        tx.blur();
    }

    fn confirm_delete(&mut self) {
        let action = match self.pending_delete.take() {
            Some(PendingDelete::History) => SettingsAction::ClearClipboardNonFavorites,
            Some(PendingDelete::Favorite { title, target }) => {
                SettingsAction::RemoveCustomFavorite { title, target }
            }
            None => return,
        };
        let _ = self.dispatch(action);
    }

    fn submit_fav_from_input(&mut self, tx: &mut Tx) {
        self.submit_custom_favorite();
        if self.error.is_none() && self.pending_submission.is_none() {
            tx.blur();
        }
    }

    fn handle_fav_input_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        match ev.key {
            Key::Tab => {
                let next = match (
                    self.fav_title.focused,
                    self.fav_alias.focused,
                    ev.mods.shift,
                ) {
                    (true, _, false) | (false, false, true) => FavInputField::Alias,
                    (true, _, true) | (_, true, false) => FavInputField::Target,
                    _ => FavInputField::Title,
                };
                self.focus_fav_field(next, tx);
                true
            }
            Key::Escape => {
                if self.editing_custom_favorite.is_some() {
                    self.cancel_edit_custom_favorite();
                } else {
                    self.clear_fav_input_focus();
                }
                tx.blur();
                true
            }
            Key::Enter => {
                self.submit_fav_from_input(tx);
                true
            }
            _ => false,
        }
    }

    pub fn handle_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        if self.pending_delete.is_some() {
            if ev.key == Key::Escape {
                self.pending_delete = None;
                return true;
            }
            // 回车不能误确认不可撤销的删除，保留标准按钮的 Tab / 空格操作。
            return ev.key == Key::Enter;
        }
        if self.has_fav_input_focus() && ev.key == Key::Tab {
            return self.handle_fav_input_key(ev, tx);
        }
        if let Some(target_key) = self.capturing_hotkey_key.clone() {
            if ev.key == Key::Escape {
                self.exit_hotkey_capture(true);
                tx.blur();
                return true;
            }
            if let Some(hk) = key_event_to_hotkey(ev) {
                self.commit_captured_hotkey(target_key, hk, tx);
            } else {
                self.error = Some("全局热键至少需要包含 ⌘ / ⌃ / ⌥ 修饰键".into());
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
            if self.editing_custom_favorite.is_some() {
                self.cancel_edit_custom_favorite();
                tx.blur();
                return true;
            }
            if self.has_fav_input_focus() {
                self.clear_fav_input_focus();
                tx.blur();
                return true;
            }
            if matches!(self.mode, SettingsWindowMode::Settings) {
                self.exit_hotkey_capture(true);
                tx.close_window();
                return true;
            }
            return false;
        }

        if matches!(self.mode, SettingsWindowMode::Settings)
            && !self.has_fav_input_focus()
            && (ev.mods.cmd || ev.mods.logo)
            && !ev.mods.alt
            && !ev.mods.shift
            && !ev.mods.ctrl
        {
            let digit = match &ev.key {
                Key::Command(ch) => Some(*ch),
                Key::Text(t) if t.len() == 1 => t.chars().next(),
                _ => None,
            };
            if let Some(ch @ '1'..='5') = digit {
                self.select_tab(SettingsTab::ALL[ch as usize - '1' as usize]);
                tx.blur();
                return true;
            }
        }

        // Cmd+W 关闭设置窗口（不退出后台驻留的 sakana）
        if ev.is_command('w')
            || ((ev.mods.cmd || ev.mods.ctrl)
                && matches!(ev.key, Key::Text(ref t) if t.eq_ignore_ascii_case("w")))
        {
            self.exit_hotkey_capture(true);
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

struct WindowChromeMetrics {
    leading: f32,
    trailing: f32,
    top: f32,
    titlebar_h: f32,
}

fn chrome_metrics(s: &SettingsWindowState, cx: &Cx<SettingsWindowState>) -> WindowChromeMetrics {
    let insets = cx.chrome_insets();
    let leading_raw = insets.leading.max(cx.titlebar_inset());
    let leading = if leading_raw > 0.0 {
        leading_raw
    } else if insets.height == 0.0 && s.diagnostics.is_macos {
        // macOS 无头渲染未显式注入 chrome_insets 时的安全兜底（对应 traffic_lights(16, 17)）
        76.0
    } else {
        0.0
    };
    let titlebar_h = insets.height.max(SETTINGS_TITLEBAR_HEIGHT);
    WindowChromeMetrics {
        leading,
        trailing: insets.trailing,
        top: insets.top,
        titlebar_h,
    }
}

pub fn settings_window_view(s: &SettingsWindowState, cx: &mut Cx<SettingsWindowState>) -> El {
    cx.press_cursor(rune::Cursor::Pointer);
    let p = Palette::for_mode(cx.system_dark());
    let chrome = chrome_metrics(s, cx);
    let body = match s.mode {
        SettingsWindowMode::Settings => dual_pane_settings_view(s, &p, &chrome),
        SettingsWindowMode::Onboarding(step) => onboarding_wizard_view(s, step, &p, &chrome),
    };
    let mut root = el()
        .key("sw-root")
        .w_full()
        .h_full()
        .fill(p.window_bg)
        .focusable(true)
        .on_physical_input(
            |st: &mut SettingsWindowState, ev: &PhysicalInput, tx: &mut Tx| {
                st.handle_physical_input(ev, tx)
            },
        )
        .child(if s.pending_delete.is_some() {
            body.inert()
        } else {
            body
        });
    if let Some(target) = &s.pending_delete {
        root = root.child(delete_confirmation(s, target, &p));
    }
    root
}

fn delete_confirmation(s: &SettingsWindowState, target: &PendingDelete, p: &Palette) -> El {
    let (title, detail, verb) = match target {
        PendingDelete::History => (
            "清空未收藏的剪贴板记录？",
            format!(
                "当前有 {} 条未收藏记录。清空后无法恢复，已收藏的记录会保留。",
                s.diagnostics
                    .clipboard_total
                    .saturating_sub(s.diagnostics.clipboard_favorites)
            ),
            "确认清空",
        ),
        PendingDelete::Favorite { title, .. } => (
            "删除这条收藏？",
            format!("「{title}」将从自定义收藏中移除。此操作无法撤销。"),
            "确认删除",
        ),
    };
    let card = col()
        .key("sw-confirm-dialog")
        .a11y_modal()
        .role("dialog")
        .label(title)
        .w(360.0)
        .padding(20.0)
        .gap(12.0)
        .radius(14.0)
        .fill(p.card_bg)
        .border(1.0, p.border_strong)
        .shadow(10.0, 30.0, Color::BLACK.alpha(0.20))
        .on_press(|_: &mut SettingsWindowState| {})
        .child(text(title).font(FONT_HEADER_TITLE).color(p.text))
        .child(
            text(detail)
                .font(FONT_BODY)
                .color(p.text_secondary)
                .wrap()
                .max_lines(4),
        )
        .child(
            row()
                .center_y()
                .gap(10.0)
                .child(spacer())
                .child(subtle_button(
                    "sw-confirm-cancel",
                    "取消  Esc",
                    p,
                    |st, _| st.pending_delete = None,
                ))
                .child(
                    row()
                        .key("sw-confirm-delete")
                        .role("button")
                        .label(verb)
                        .h(30.0)
                        .px(13.0)
                        .center()
                        .radius(7.0)
                        .fill(p.error_bg)
                        .border(1.0, p.error_bg)
                        .hover_border(p.error_text)
                        .child(text(verb).font(FONT_LABEL).color(p.error_text))
                        .on_press(|st: &mut SettingsWindowState| st.confirm_delete()),
                ),
        );
    el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .center()
        .fill(Color::BLACK.alpha(if p.dark { 0.46 } else { 0.20 }))
        .on_press(|st: &mut SettingsWindowState| st.pending_delete = None)
        .child(card)
}

// =========================================================================
// 1. Wox 风格分栏设置中心（macOS 原生侧栏 + 统一标题栏 + 发丝分隔卡片）
// =========================================================================

fn dual_pane_settings_view(
    s: &SettingsWindowState,
    p: &Palette,
    chrome: &WindowChromeMetrics,
) -> El {
    let fav_total = s.diagnostics.browser_bookmark_count
        + s.diagnostics.custom_favorites.len()
        + s.diagnostics.pinned_count;

    let mut nav = col().key("sw-sidebar-nav").gap(3.0);
    for (idx, tab) in SettingsTab::ALL.into_iter().enumerate() {
        let active = s.active_tab == tab;
        let badge = match tab {
            SettingsTab::Apps => Some(s.diagnostics.app_count.to_string()),
            SettingsTab::Favorites => Some(fav_total.to_string()),
            SettingsTab::Extensions => Some(s.diagnostics.ext_count.to_string()),
            _ => None,
        };
        let mut item = row()
            .key(format!("sw-tab-{}", tab.id()))
            .a11y_selected(active)
            .role("button")
            .label(format!("{} ⌘{}", tab.label(), idx + 1))
            .h(34.0)
            .px(10.0)
            .gap(8.0)
            .radius(8.0)
            .continuous_corners()
            .center_y()
            .fill(if active {
                p.accent_soft
            } else {
                Color::TRANSPARENT
            });
        if !active {
            item = item.hover_fill(p.hover_bg);
        }
        item = item
            .on_press(move |st: &mut SettingsWindowState, _tx: &mut Tx| {
                st.select_tab(tab);
            })
            .child(icon(tab.icon(), 17.0).shrink_by(0.0).color(if active {
                p.accent_ink
            } else {
                p.text_secondary
            }))
            .child(
                text(tab.label())
                    .font(FONT_LABEL)
                    .color(if active { p.text } else { p.text_secondary })
                    .single_line(),
            )
            .child(spacer());
        if let Some(count) = badge {
            item = item.child(badge_pill(
                &count,
                if active { p.accent_soft } else { p.badge_bg },
                if active {
                    p.accent_ink
                } else {
                    p.text_secondary
                },
            ));
        }
        nav = nav.child(item);
    }

    let footer = col()
        .gap(10.0)
        .child(
            row()
                .center()
                .child(text("⌘1 – ⌘5 切换页面").font(FONT_META).color(p.text_muted)),
        )
        .child(
            subtle_button(
                "sw-reopen-onboarding",
                "查看使用引导",
                p,
                |st, _tx| st.start_onboarding(),
            )
            .w_full(),
        );
    let brand = row()
        .key("sw-sidebar-brand")
        .gap(8.0)
        .center_y()
        .child(text("sakana").font(FONT_HERO).color(p.text).single_line())
        .child(badge_pill("设置", p.badge_bg, p.text_secondary));

    let mut sidebar = col()
        .key("sw-sidebar")
        .w(208.0)
        .h_full()
        .shrink_by(0.0)
        .fill(p.sidebar_bg);

    if chrome.leading > 0.0 {
        // macOS 窗口态：顶部 48pt 专供交通灯与拖拽，品牌标题落于交通灯正下方
        sidebar = sidebar
            .child(
                el().key("sw-sidebar-drag")
                    .w_full()
                    .h(chrome.titlebar_h + chrome.top)
                    .window_drag(),
            )
            .child(
                col()
                    .grow(1.0)
                    .min_h(0.0)
                    .px(12.0)
                    .pb(14.0)
                    .gap(12.0)
                    .child(brand.px(6.0))
                    .child(nav)
                    .child(spacer())
                    .child(footer),
            );
    } else {
        // 全屏或无左侧交通灯平台：品牌与右侧标题栏同高对齐
        sidebar = sidebar
            .child(
                row()
                    .key("sw-sidebar-drag")
                    .w_full()
                    .h(chrome.titlebar_h + chrome.top)
                    .pt(chrome.top)
                    .px(18.0)
                    .center_y()
                    .window_drag()
                    .child(brand),
            )
            .child(
                col()
                    .grow(1.0)
                    .min_h(0.0)
                    .px(12.0)
                    .pt(6.0)
                    .pb(14.0)
                    .gap(12.0)
                    .child(nav)
                    .child(spacer())
                    .child(footer),
            );
    }

    let content = match s.active_tab {
        SettingsTab::General => tab_general_view(s, p),
        SettingsTab::Apps => tab_apps_view(s, p),
        SettingsTab::Clipboard => tab_clipboard_view(s, p),
        SettingsTab::Favorites => tab_favorites_view(s, p),
        SettingsTab::Extensions => tab_extensions_view(s, p),
    };

    let right_header = row()
        .key("sw-right-header")
        .w_full()
        .h(chrome.titlebar_h + chrome.top)
        .pt(chrome.top)
        .pl(24.0)
        .pr(24.0 + chrome.trailing)
        .gap(10.0)
        .center_y()
        .window_drag()
        .fill(p.window_bg)
        .child(
            text(s.active_tab.label())
                .font(FONT_HEADER_TITLE)
                .color(p.text)
                .single_line()
                .shrink_by(0.0),
        )
        .child(
            text("·")
                .font(FONT_SUB)
                .color(p.text_muted)
                .single_line()
                .shrink_by(0.0),
        )
        .child(
            text(s.active_tab.subtitle())
                .font(FONT_SUB)
                .color(p.text_muted)
                .single_line()
                .truncate_fade()
                .grow(1.0)
                .min_w(0.0),
        );

    let mut right = col()
        .key("sw-right-pane")
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .h_full()
        .child(right_header)
        .child(el().h(1.0).w_full().fill(p.divider));

    if let Some(banner) = status_banner(s, p) {
        right = right.child(banner);
    }
    right = right.child(
        col()
            .key(format!("sw-scroll-{}", s.active_tab.id()))
            .grow(1.0)
            .min_h(0.0)
            .px(24.0)
            .py(14.0)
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
    let core_rows: Vec<El> = [
        KEY_HOTKEY,
        KEY_FORCE_ENGLISH,
        KEY_HIDE_ON_FOCUS_LOSS,
        KEY_START_ON_BOOT,
        KEY_DND_MODE,
    ]
    .into_iter()
    .filter_map(|key| s.find_row(key))
    .map(|r| setting_control_row(s, r, p))
    .collect();

    let search_rows: Vec<El> = [KEY_QUERY_DEBOUNCE_MS, KEY_RESULT_LIMIT]
        .into_iter()
        .filter_map(|key| s.find_row(key))
        .map(|r| setting_control_row(s, r, p))
        .collect();

    let diag_rows: Vec<El> = s
        .find_row(KEY_LOG_FILE)
        .into_iter()
        .map(|r| setting_control_row(s, r, p))
        .collect();

    let update_rows: Vec<El> = std::iter::once(update_action_row(p))
        .chain(
            s.find_row(KEY_AUTO_UPDATE_CHECK)
                .into_iter()
                .map(|r| setting_control_row(s, r, p)),
        )
        .collect();

    col()
        .key("sw-pane-general")
        .gap(12.0)
        .child(grouped_section_card("启动与快捷键", core_rows, p))
        .child(permissions_card(s, p))
        .child(grouped_section_card("搜索与结果", search_rows, p))
        .child(grouped_section_card("软件更新", update_rows, p))
        .child(grouped_section_card("诊断与日志", diag_rows, p))
}

fn update_action_row(p: &Palette) -> El {
    row()
        .key("sw-update-row")
        .w_full()
        .min_h(64.0)
        .center_y()
        .gap(12.0)
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(4.0)
                .child(
                    text(format!("当前版本 v{}", env!("CARGO_PKG_VERSION")))
                        .font(FONT_BODY)
                        .color(p.text)
                        .single_line()
                        .truncate_middle(),
                )
                .child(
                    text("安装更新前会先征求你的确认。")
                        .font(FONT_SUB)
                        .color(p.text_secondary)
                        .wrap(),
                ),
        )
        .child(subtle_button(
            "sw-check-updates",
            "立即检查更新",
            p,
            |st, _tx| {
                let _ = st.dispatch(SettingsAction::CheckForUpdates);
            },
        ))
}

fn tab_apps_view(s: &SettingsWindowState, p: &Palette) -> El {
    let summary = row()
        .w_full()
        .center_y()
        .gap(16.0)
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(4.0)
                .child(
                    text(format!("可搜索 {} 个应用", s.diagnostics.app_count))
                        .font(FONT_SECTION)
                        .color(p.text),
                )
                .child(
                    text("默认扫描系统和个人的「应用程序」目录。试试输入 bwl 查找备忘录。")
                        .font(FONT_SUB)
                        .color(p.text_secondary)
                        .wrap(),
                ),
        )
        .child(accent_button(
            "sw-rescan-apps",
            "重新扫描",
            p,
            |st, _tx| {
                let _ = st.dispatch(SettingsAction::RescanApps);
            },
        ));

    let rows: Vec<El> = s
        .rows_for_prefix("module.app.")
        .into_iter()
        .map(|r| setting_control_row(s, r, p))
        .collect();

    col()
        .key("sw-pane-apps")
        .gap(16.0)
        .child(card_shell(summary, p))
        .child(grouped_section_card("扫描范围", rows, p))
}

fn tab_clipboard_view(s: &SettingsWindowState, p: &Palette) -> El {
    let storage_label = format_storage_bytes(s.diagnostics.clipboard_bytes);
    let summary = row()
        .w_full()
        .center_y()
        .gap(16.0)
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(4.0)
                .child(
                    text(format!(
                        "{} 条历史记录 · 已收藏 {} 条",
                        s.diagnostics.clipboard_total, s.diagnostics.clipboard_favorites
                    ))
                    .font(FONT_SECTION)
                    .color(p.text),
                )
                .child(
                    text(format!("占用 {storage_label}，清理时会保留收藏。"))
                        .font(FONT_SUB)
                        .color(p.text_secondary)
                        .wrap(),
                ),
        )
        .child(
            subtle_button("sw-clip-clear", "清空未收藏记录…", p, |st, tx| {
                st.request_delete(PendingDelete::History, tx);
            })
            .disabled(s.diagnostics.clipboard_total <= s.diagnostics.clipboard_favorites),
        );

    let rows: Vec<El> = s
        .rows_for_prefix("module.clipboard.")
        .into_iter()
        .map(|r| setting_control_row(s, r, p))
        .collect();

    let mut pane = col()
        .key("sw-pane-clipboard")
        .gap(16.0)
        .child(card_shell(summary, p));
    if s.diagnostics.is_macos && !s.diagnostics.ax_trusted {
        pane = pane.child(card_shell(accessibility_row(s, p), p));
    }
    pane.child(grouped_section_card("快捷键与历史记录", rows, p))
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
    let adv_rows: Vec<El> = s
        .rows_for_prefix("module.favorites.")
        .into_iter()
        .map(|r| setting_control_row(s, r, p))
        .collect();

    col()
        .key("sw-pane-favorites")
        .gap(16.0)
        .child(browser_scan_card(s, p))
        .child(custom_favorites_card(s, p))
        .child(grouped_section_card("快捷键与文件位置", adv_rows, p))
}

fn tab_extensions_view(s: &SettingsWindowState, p: &Palette) -> El {
    let summary = col().gap(7.0)
        .child(text(format!("已加载 {} 条命令", s.diagnostics.ext_count))
            .font(FONT_SECTION).color(p.text))
        .child(text(format!("在启动器输入 {}，选择命令。需要参数时，在命令名后按空格继续输入。", trigger_hint(s, "ext", "x")))
            .font(FONT_SUB).color(p.text_secondary).wrap())
        .child(text("打开下方扩展目录，复制 example.toml.disabled 并改为 .toml 后缀。取消需要的命令段落前的 #，保存后重新搜索。")
            .font(FONT_SUB).color(p.text_secondary).wrap());

    let rows: Vec<El> = s
        .rows_for_prefix("module.ext.")
        .into_iter()
        .map(|r| setting_control_row(s, r, p))
        .collect();

    col()
        .key("sw-pane-extensions")
        .gap(16.0)
        .child(card_shell(summary, p))
        .child(grouped_section_card("触发词与文件位置", rows, p))
}

// =========================================================================
// 2. 首次安装 4 步引导向导（统一 48pt 标题栏，严格避让 macOS 交通灯）
// =========================================================================

fn onboarding_wizard_view(
    s: &SettingsWindowState,
    step: OnboardingStep,
    p: &Palette,
    chrome: &WindowChromeMetrics,
) -> El {
    let mut step_bar = row()
        .key("sw-ob-steps")
        .gap(6.0)
        .center_y()
        .shrink_by(0.0)
        .no_window_drag();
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
            p.accent_ink
        } else {
            p.text_secondary
        };
        let mut pill = row()
            .key(format!("sw-step-{}", st.index()))
            .a11y_selected(active)
            .role("button")
            .label(st.label())
            .h(26.0)
            .px(11.0)
            .radius(13.0)
            .center()
            .shrink_by(0.0)
            .no_window_drag()
            .fill(bg)
            .on_press(move |state: &mut SettingsWindowState, _tx: &mut Tx| {
                state.set_step(st);
            })
            .child(text(st.label()).font(FONT_META).color(fg).single_line());
        if !active {
            pill = pill.hover_fill(p.hover_bg);
        }
        step_bar = step_bar.child(pill);
    }

    let leading_pad = if chrome.leading > 0.0 {
        chrome.leading + 16.0
    } else {
        22.0
    };
    let trailing_pad = chrome.trailing.max(22.0);

    let header = row()
        .key("sw-ob-header")
        .w_full()
        .h(chrome.titlebar_h + chrome.top)
        .pt(chrome.top)
        .pl(leading_pad)
        .pr(trailing_pad)
        .gap(12.0)
        .center_y()
        .window_drag()
        .fill(p.sidebar_bg)
        .child(
            text("设置 sakana")
                .key("sw-ob-title")
                .font(FONT_LABEL)
                .color(p.text_secondary)
                .single_line()
                .shrink_by(0.0),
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
        .h(54.0)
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

    let mut root = col()
        .key("sw-ob-shell")
        .w_full()
        .h_full()
        .child(header)
        .child(el().h(1.0).w_full().fill(p.divider));
    if let Some(banner) = status_banner(s, p) {
        root = root.child(banner);
    }
    root.child(
        col()
            .key(format!("sw-ob-scroll-{}", step.index()))
            .grow(1.0)
            .min_h(0.0)
            .px(28.0)
            .py(20.0)
            .gap(16.0)
            .scroll(ScrollSpec::default())
            .child(step_body),
    )
    .child(el().h(1.0).w_full().fill(p.divider))
    .child(footer)
}

fn capability_pillar(glyph: &'static rune::Icon, title: &str, desc: &str, p: &Palette) -> El {
    col()
        .grow(1.0)
        .min_w(0.0)
        .padding(12.0)
        .gap(6.0)
        .radius(10.0)
        .continuous_corners()
        .fill(p.card_bg)
        .border(1.0, p.border)
        .child(
            row()
                .gap(7.0)
                .center_y()
                .child(
                    el().size(22.0, 22.0)
                        .radius(6.0)
                        .center()
                        .shrink_by(0.0)
                        .fill(p.accent_soft)
                        .child(icon(glyph, 15.0).color(p.accent_ink)),
                )
                .child(text(title).font(FONT_LABEL).color(p.text).single_line()),
        )
        .child(text(desc).font(FONT_SUB).color(p.text_secondary).wrap())
}

fn onboarding_step_permissions(s: &SettingsWindowState, p: &Palette) -> El {
    let pillars = row()
        .w_full()
        .gap(10.0)
        .child(capability_pillar(
            &icons::APPS,
            "应用启动",
            "输入应用名、拼音或首字母，按回车打开。",
            p,
        ))
        .child(capability_pillar(
            &icons::CLIP,
            "剪贴板历史",
            "在本机保存复制记录。可在设置中排除敏感应用。",
            p,
        ))
        .child(capability_pillar(
            &icons::STAR,
            "统一收藏夹",
            "搜索浏览器书签，也能保存常用链接和文字片段。",
            p,
        ));

    col()
        .key("sw-ob-step-0")
        .gap(16.0)
        .child(section_title(
            "欢迎使用 sakana",
            "可以跳过授权。搜索应用和普通 Chrome 书签无需先开启这两项权限。",
            p,
        ))
        .child(pillars)
        .child(permissions_card(s, p))
}

fn onboarding_step_hotkey(s: &SettingsWindowState, p: &Palette) -> El {
    let controls: Vec<El> = [
        KEY_HOTKEY,
        "module.clipboard.hotkey",
        "module.favorites.hotkey",
        KEY_FORCE_ENGLISH,
        KEY_HIDE_ON_FOCUS_LOSS,
        KEY_START_ON_BOOT,
        KEY_DND_MODE,
    ]
    .into_iter()
    .filter_map(|key| s.find_row(key))
    .map(|r| setting_control_row(s, r, p))
    .collect();

    col()
        .key("sw-ob-step-1")
        .gap(16.0)
        .child(section_title(
            "选择唤起方式",
            "点快捷键开始录制，按 Esc 取消。也可以直接使用默认组合。",
            p,
        ))
        .child(grouped_section_card("快捷键与启动方式", controls, p))
}

fn onboarding_step_sources(s: &SettingsWindowState, p: &Palette) -> El {
    let app_bar = card_shell(
        row()
            .w_full()
            .center_y()
            .gap(14.0)
            .child(
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(3.0)
                    .child(
                        text(format!("找到 {} 个应用", s.diagnostics.app_count))
                            .font(FONT_SECTION)
                            .color(p.text),
                    )
                    .child(
                        text("刚安装的应用还没出现时，可以重新扫描。")
                            .font(FONT_SUB)
                            .color(p.text_secondary)
                            .wrap(),
                    ),
            )
            .child(subtle_button(
                "sw-rescan-apps",
                "重新扫描",
                p,
                |st, _tx| {
                    let _ = st.dispatch(SettingsAction::RescanApps);
                },
            )),
        p,
    );

    let clip_rows: Vec<El> = s
        .find_row("module.clipboard.primary_action")
        .into_iter()
        .map(|r| setting_control_row(s, r, p))
        .collect();

    col()
        .key("sw-ob-step-2")
        .gap(12.0)
        .child(section_title(
            "检查应用和书签",
            "检查要搜索的内容，再选择从剪贴板按回车时执行的动作。",
            p,
        ))
        .child(app_bar)
        .child(browser_scan_card(s, p))
        .child(grouped_section_card("剪贴板默认行为", clip_rows, p))
}

fn trigger_hint(s: &SettingsWindowState, module: &str, fallback: &str) -> String {
    let trigger = s
        .find_row(&format!("module.{module}.trigger"))
        .and_then(|r| match &r.value {
            SettingValue::String(value) if !value.is_empty() => Some(value.as_str()),
            _ => None,
        })
        .unwrap_or(fallback);
    if trigger.chars().last().is_some_and(char::is_alphanumeric) {
        format!("{trigger} + 空格")
    } else {
        trigger.to_owned()
    }
}

fn onboarding_step_ready(s: &SettingsWindowState, p: &Palette) -> El {
    let hk_label = s
        .find_row(KEY_HOTKEY)
        .and_then(|r| match &r.value {
            SettingValue::Hotkey(hk) => Some(format_hotkey_display(hk)),
            _ => None,
        })
        .unwrap_or_else(|| format_hotkey_display(&Hotkey::default()));
    let clip_hint = s
        .find_row("module.clipboard.hotkey")
        .and_then(|r| match &r.value {
            SettingValue::Hotkey(hk) => Some(format_hotkey_display(hk)),
            _ => None,
        })
        .unwrap_or_else(|| trigger_hint(s, "clipboard", "c"));
    let fav_hint = s
        .find_row("module.favorites.hotkey")
        .and_then(|r| match &r.value {
            SettingValue::Hotkey(hk) => Some(format_hotkey_display(hk)),
            _ => None,
        })
        .unwrap_or_else(|| trigger_hint(s, "favorites", "f"));

    let cheat_row_1 = row()
        .w_full()
        .gap(12.0)
        .child(shortcut_tile(
            &hk_label,
            "唤起 / 隐藏 sakana",
            "英文下直接输拼音缩写：如 wx 搜微信、zd 搜终端，或输入 18*6 计算。",
            p,
        ))
        .child(shortcut_tile(
            &clip_hint,
            "剪贴板历史",
            "按热键开关，或在主搜索输 jtb 进入；按 ⌘P 收藏常用内容。",
            p,
        ));

    let cheat_row_2 = row()
        .w_full()
        .gap(12.0)
        .child(shortcut_tile(
            &fav_hint,
            "统一收藏夹",
            "主搜索输 scj / sq 进入收藏或书签，按标题、域名或文件夹查找。",
            p,
        ))
        .child(shortcut_tile(
            &trigger_hint(s, "ext", "x"),
            "运行扩展命令",
            "主搜索输 kz 或前缀进入，命令名后按空格输入参数。",
            p,
        ));

    let tip = card_shell(
        row()
            .w_full()
            .center_y()
            .gap(10.0)
            .child(badge_pill("提示", p.ok_bg, p.ok_text))
            .child(
                text("按 ↑ ↓ 选择，回车执行。按 Tab 或 ⌘K 查看更多动作，⌘1 至 ⌘6 直接执行当前可见行。")
                    .font(FONT_SUB)
                    .color(p.text_secondary)
                    .wrap()
                    .grow(1.0)
                    .min_w(0.0),
            ),
        p,
    );

    col()
        .key("sw-ob-step-3")
        .gap(14.0)
        .child(section_title(
            "从搜索框开始",
            "在启动器中按 ⌘, 打开设置。按 Esc 退出当前搜索范围，再按一次关闭窗口。",
            p,
        ))
        .child(cheat_row_1)
        .child(cheat_row_2)
        .child(tip)
}

fn shortcut_tile(keycap: &str, title: &str, desc: &str, p: &Palette) -> El {
    col()
        .grow(1.0)
        .min_w(0.0)
        .padding(14.0)
        .gap(7.0)
        .radius(10.0)
        .continuous_corners()
        .fill(p.card_bg)
        .border(1.0, p.border)
        .child(
            row().center_y().child(
                row()
                    .h(24.0)
                    .px(9.0)
                    .radius(6.0)
                    .center()
                    .shrink_by(0.0)
                    .fill(p.accent_soft)
                    .border(1.0, p.accent.alpha(0.28))
                    .child(
                        text(keycap)
                            .font(FONT_META)
                            .color(p.accent_ink)
                            .single_line(),
                    ),
            ),
        )
        .child(text(title).font(FONT_SECTION).color(p.text))
        .child(text(desc).font(FONT_SUB).color(p.text_secondary).wrap())
}

// =========================================================================
// 3. 共享高复用卡片与控件
// =========================================================================

fn accessibility_row(s: &SettingsWindowState, p: &Palette) -> El {
    let ax_badge = if !s.diagnostics.is_macos {
        badge_pill("非 macOS 环境", p.badge_bg, p.text_secondary)
    } else if s.diagnostics.ax_trusted {
        badge_pill("已授权", p.ok_bg, p.ok_text)
    } else {
        badge_pill("未授权", p.warn_bg, p.warn_text)
    };

    row()
        .w_full()
        .py(8.5)
        .center_y()
        .gap(14.0)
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
                            text("自动粘贴")
                                .font(FONT_LABEL)
                                .color(p.text)
                                .single_line(),
                        )
                        .child(ax_badge),
                )
                .child(
                    text(if s.diagnostics.ax_trusted {
                        "可将内容直接粘贴到上一个应用。"
                    } else {
                        "在「隐私与安全性 → 辅助功能」启用 sakana。跳过时只复制，按 ⌘V 粘贴。"
                    })
                    .font(FONT_SUB)
                    .color(p.text_secondary)
                    .wrap(),
                ),
        )
        .child(subtle_button(
            "sw-ax-open",
            "打开辅助功能",
            p,
            |st, _tx| {
                let _ = st.dispatch(SettingsAction::OpenAccessibilitySettings);
            },
        ))
}

fn permissions_card(s: &SettingsWindowState, p: &Palette) -> El {
    let ax_row = accessibility_row(s, p);
    let safari_denied = s
        .diagnostics
        .browser_sources
        .iter()
        .any(|src| src.browser_name == "Safari" && src.permission_denied);
    let fda_badge = if !s.diagnostics.is_macos {
        badge_pill("非 macOS 环境", p.badge_bg, p.text_secondary)
    } else if s.diagnostics.fda_granted {
        badge_pill("可读取", p.ok_bg, p.ok_text)
    } else if safari_denied {
        badge_pill("读取受限", p.warn_bg, p.warn_text)
    } else {
        badge_pill("未读取", p.badge_bg, p.text_secondary)
    };
    let fda_row = row()
        .w_full()
        .py(8.5)
        .center_y()
        .gap(14.0)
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
                            text("Safari 书签")
                                .font(FONT_LABEL)
                                .color(p.text)
                                .single_line(),
                        )
                        .child(fda_badge),
                )
                .child(
                    text("直接读取受保护的书签可能需要完全磁盘访问权限。此权限范围较大，也可只添加导出的 HTML。")
                        .font(FONT_SUB)
                        .color(p.text_secondary)
                        .wrap(),
                ),
        )
        .child(subtle_button(
            "sw-fda-open",
            "打开完全磁盘访问权限",
            p,
            |st, _tx| {
                let _ = st.dispatch(SettingsAction::OpenFullDiskAccessSettings);
            },
        ));

    let header = row()
        .w_full()
        .pb(8.0)
        .center_y()
        .child(
            text("可选权限 · 隐私与安全性")
                .font(FONT_SECTION)
                .color(p.text),
        )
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
            .child(header)
            .child(text("在「系统设置 → 隐私与安全性」中打开 sakana 旁的开关。找不到时，点「＋」从「应用程序」添加 sakana。")
                .font(FONT_SUB).color(p.text_secondary).wrap().pb(8.0))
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
        .pb(10.0)
        .center_y()
        .gap(14.0)
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text(format!(
                        "浏览器书签 · 已收录 {} 条",
                        s.diagnostics.browser_bookmark_count
                    ))
                    .font(FONT_SECTION)
                    .color(p.text),
                )
                .child(
                    text("在启动器点「浏览器书签」，或直接搜索书签名。")
                        .font(FONT_SUB)
                        .color(p.text_secondary)
                        .wrap(),
                ),
        )
        .child(subtle_button(
            "sw-add-bm-source",
            "添加来源…",
            p,
            |st, tx| st.choose_bookmark_source(tx),
        ))
        .child(accent_button(
            "sw-rescan-favs",
            "重新扫描",
            p,
            |st, _tx| {
                let _ = st.dispatch(SettingsAction::RescanFavorites);
            },
        ));

    let mut list = col().w_full();
    if s.diagnostics.browser_sources.is_empty() {
        list = list.child(
            text("没有找到书签文件。点「添加来源」选择浏览器配置目录或导出的书签 HTML。")
                .font(FONT_SUB)
                .color(p.text_secondary)
                .wrap()
                .pt(8.0),
        );
    } else {
        for (idx, src) in s.diagnostics.browser_sources.iter().enumerate() {
            if idx > 0 {
                list = list.child(el().h(1.0).w_full().fill(p.divider));
            }
            let status_badge = if src.permission_denied {
                badge_pill("没有读取权限", p.warn_bg, p.warn_text)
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
                .py(8.0)
                .center_y()
                .gap(8.0)
                .child(
                    text(format!("{} · {}", src.browser_name, src.profile))
                        .font(FONT_LABEL)
                        .color(p.text)
                        .single_line()
                        .truncate_fade()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(status_badge);

            if src.permission_denied {
                if src.browser_name == "Safari" {
                    src_row = src_row.child(subtle_button(
                        format!("sw-bsrc-perm-{idx}"),
                        "打开完全磁盘访问权限",
                        p,
                        |st, _tx| {
                            let _ = st.dispatch(SettingsAction::OpenFullDiskAccessSettings);
                        },
                    ));
                } else {
                    src_row = src_row.child(subtle_button(
                        format!("sw-bsrc-select-{idx}"),
                        "选择书签文件…",
                        p,
                        |st, tx| {
                            st.choose_bookmark_source(tx);
                        },
                    ));
                }
            }
            list = list.child(src_row);
            if src.permission_denied && src.browser_name == "Safari" {
                list = list.child(text("如需直接读取 Safari，请在「隐私与安全性 → 完全磁盘访问权限」中启用 sakana。也可以只添加导出的 HTML。")
                    .font(FONT_SUB).color(p.text_secondary).wrap().pb(8.0));
            }
        }
    }

    if s.diagnostics.is_macos
        && !s
            .diagnostics
            .browser_sources
            .iter()
            .any(|src| src.browser_name == "Chrome" && src.count > 0)
    {
        list = list.child(
            col().key("sw-chrome-help").w_full().mt(8.0).padding(10.0).gap(4.0).radius(7.0).fill(p.accent_soft)
            .child(text("Chrome 书签 · 可直接选择个人资料文件夹").font(FONT_LABEL).color(p.text))
            .child(text("在 Chrome 打开 chrome://version，复制「个人资料路径」。点「添加来源…」，按 ⇧⌘G，粘贴路径并选择该文件夹。")
                .font(FONT_SUB).color(p.text_secondary).wrap())
            .child(text("加密书签无法通过授权解密。可从 chrome://bookmarks 右上角菜单导出书签，添加导出的 HTML 文件。")
                .font(FONT_SUB).color(p.text_secondary).wrap()),
        );
    }

    card_shell(
        col()
            .child(header)
            .child(el().h(1.0).w_full().fill(p.divider))
            .child(list),
        p,
    )
}

fn custom_favorites_card(s: &SettingsWindowState, p: &Palette) -> El {
    let mut items_col = col().w_full();
    if s.diagnostics.custom_favorites.is_empty() {
        items_col = items_col.child(
            text("还没有自定义收藏。在上方添加常用网址、路径或文字片段。")
                .font(FONT_SUB)
                .color(p.text_muted)
                .wrap()
                .py(8.0),
        );
    } else {
        for (idx, item) in s.diagnostics.custom_favorites.iter().enumerate() {
            if idx > 0 {
                items_col = items_col.child(el().h(1.0).w_full().fill(p.divider));
            }
            let item_for_edit = item.clone();
            let title_del = item.title.clone();
            let target_del = item.target.clone();
            let mut meta_row = row()
                .gap(6.0)
                .center_y()
                .child(
                    text(item.title.as_str())
                        .font(FONT_LABEL)
                        .color(p.text)
                        .min_w(0.0)
                        .single_line()
                        .truncate(),
                )
                .child(badge_pill(item.kind.label(), p.badge_bg, p.text_secondary));
            if let Some(alias) = item.alias.as_deref().filter(|a| !a.is_empty()) {
                meta_row = meta_row.child(
                    badge_pill(&format!("#{alias}"), p.accent_soft, p.accent_ink).max_w(94.0),
                );
            }
            items_col = items_col.child(
                row()
                    .key(format!("sw-fav-item-{idx}"))
                    .w_full()
                    .py(8.0)
                    .center_y()
                    .gap(8.0)
                    .child(
                        col().grow(1.0).min_w(0.0).gap(2.0).child(meta_row).child(
                            text(item.target.as_str())
                                .font(FONT_SUB)
                                .color(p.text_secondary)
                                .single_line()
                                .truncate_middle(),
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
                        move |st, tx| {
                            st.request_delete(
                                PendingDelete::Favorite {
                                    title: title_del.clone(),
                                    target: target_del.clone(),
                                },
                                tx,
                            );
                        },
                    )),
            );
        }
    }

    // 快捷新增表单
    let mut kind_row = row()
        .gap(2.0)
        .padding(2.0)
        .radius(7.0)
        .center_y()
        .shrink_by(0.0)
        .fill(p.window_bg)
        .border(1.0, p.divider);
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
        let mut seg = row()
            .key(format!("sw-fav-kind-{k_id}"))
            .h(24.0)
            .px(10.0)
            .radius(5.0)
            .center()
            .shrink_by(0.0)
            .fill(if active { p.accent } else { Color::TRANSPARENT })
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
            );
        if !active {
            seg = seg.hover_fill(p.hover_bg);
        }
        kind_row = kind_row.child(seg);
    }

    let is_editing_fav = s.editing_custom_favorite.is_some();
    let mut submit_row = row().w_full().gap(8.0).center_y().child(form_input(
        "sw-fav-target",
        FavInputField::Target,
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
        .key("sw-fav-form")
        .gap(8.0)
        .pb(12.0)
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
                    .color(if is_editing_fav { p.accent } else { p.text }),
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
                    FavInputField::Title,
                    &s.fav_title,
                    "标题（如：公司内网）",
                    p,
                    |st| &mut st.fav_title,
                ))
                .child(form_input(
                    "sw-fav-alias",
                    FavInputField::Alias,
                    &s.fav_alias,
                    "检索别名（可选，如 oa）",
                    p,
                    |st| &mut st.fav_alias,
                )),
        )
        .child(submit_row);

    card_shell(
        col()
            .child(
                row().w_full().pb(10.0).center_y().child(
                    text(format!(
                        "自定义收藏 · {} 项    剪贴板收藏 · {} 项",
                        s.diagnostics.custom_favorites.len(),
                        s.diagnostics.pinned_count
                    ))
                    .font(FONT_SECTION)
                    .color(p.text),
                ),
            )
            .child(el().h(1.0).w_full().fill(p.divider))
            .child(add_form.pt(10.0))
            .child(el().h(1.0).w_full().fill(p.divider))
            .child(items_col),
        p,
    )
}

fn form_input(
    key: &'static str,
    field: FavInputField,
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
        .on_edit(accessor)
        .on_input_key(|st: &mut SettingsWindowState, ev: &KeyEvent, tx: &mut Tx| {
            st.handle_fav_input_key(ev, tx)
        })
        .on_submit(|st: &mut SettingsWindowState, tx: &mut Tx| {
            st.submit_fav_from_input(tx);
        });
    row()
        .grow(1.0)
        .min_w(0.0)
        .h(32.0)
        .px(10.0)
        .radius(7.0)
        .center_y()
        .fill(p.window_bg)
        .border(1.0, if edit.focused { p.accent } else { p.border })
        .on_press(move |st: &mut SettingsWindowState, tx: &mut Tx| {
            st.focus_fav_field(field, tx);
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
            .shrink_by(0.0)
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
                            )
                            .on_submit(|st: &mut SettingsWindowState, tx: &mut Tx| {
                                st.commit_inline_edit(tx);
                            }),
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
                    &r.label,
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
                let label = format_hotkey_display(hk);
                let k_hk = key_str.clone();
                hotkey_button(format!("sw-hotkey-{key_str}"), &label, p, move |st, tx| {
                    st.toggle_hotkey_capture(&k_hk, tx);
                })
            }
            (SettingKind::Enum(options), SettingValue::Enum(current)) => {
                let mut seg = row()
                    .gap(2.0)
                    .padding(2.0)
                    .radius(7.0)
                    .center_y()
                    .shrink_by(0.0)
                    .fill(p.window_bg)
                    .border(1.0, p.divider);
                for opt in *options {
                    let selected = opt.value == current.as_str();
                    let k = key_str.clone();
                    let val = opt.value.to_string();
                    let mut btn = row()
                        .key(format!("sw-enum-{key_str}-{}", opt.value))
                        .h(24.0)
                        .px(10.0)
                        .radius(5.0)
                        .center()
                        .shrink_by(0.0)
                        .fill(if selected {
                            p.accent
                        } else {
                            Color::TRANSPARENT
                        })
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
                        );
                    if !selected {
                        btn = btn.hover_fill(p.hover_bg);
                    }
                    seg = seg.child(btn);
                }
                seg
            }
            (SettingKind::Path, SettingValue::Path(path)) => {
                let k = key_str.clone();
                row()
                    .gap(8.0)
                    .center_y()
                    .shrink_by(0.0)
                    .child(
                        text(path.to_string_lossy().into_owned())
                            .font(FONT_SUB)
                            .color(p.text_muted)
                            .single_line()
                            .truncate_middle()
                            .max_w(220.0),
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
            (
                SettingKind::Integer {
                    min,
                    max,
                    step,
                    unit,
                },
                SettingValue::Integer(n),
            ) => {
                let current = *n;
                let down = current.saturating_sub((*step).max(1)).clamp(*min, *max);
                let up = current.saturating_add((*step).max(1)).clamp(*min, *max);
                let down_key = key_str.clone();
                let up_key = key_str.clone();
                let edit_key = key_str.clone();
                let cur = current.to_string();
                let shown = if unit.is_empty() {
                    cur.clone()
                } else {
                    format!("{cur} {unit}")
                };
                row()
                    .gap(5.0)
                    .center_y()
                    .shrink_by(0.0)
                    .child(subtle_button(
                        format!("sw-step-down-{key_str}"),
                        "−",
                        p,
                        move |st, _tx| {
                            let _ = st.dispatch(SettingsAction::ApplySetting {
                                key: down_key.clone(),
                                value: SettingValue::Integer(down),
                            });
                        },
                    ))
                    .child(badge_pill(&shown, p.badge_bg, p.text))
                    .child(subtle_button(
                        format!("sw-step-up-{key_str}"),
                        "+",
                        p,
                        move |st, _tx| {
                            let _ = st.dispatch(SettingsAction::ApplySetting {
                                key: up_key.clone(),
                                value: SettingValue::Integer(up),
                            });
                        },
                    ))
                    .child(subtle_button(
                        format!("sw-setting-{key_str}"),
                        "输入",
                        p,
                        move |st, tx| st.begin_inline_edit(&edit_key, &cur, tx),
                    ))
            }
            (SettingKind::String, SettingValue::String(v)) => {
                let k = key_str.clone();
                let cur = v.clone();
                let value_chip = if v.is_empty() {
                    text("(未设置)")
                        .font(FONT_SUB)
                        .color(p.text_muted)
                        .single_line()
                } else {
                    row()
                        .h(22.0)
                        .px(8.0)
                        .radius(5.0)
                        .center_y()
                        .max_w(200.0)
                        .fill(p.accent_soft)
                        .child(
                            text(v.as_str())
                                .font(FONT_META)
                                .color(p.accent_ink)
                                .single_line()
                                .truncate_middle(),
                        )
                };
                row()
                    .gap(8.0)
                    .center_y()
                    .shrink_by(0.0)
                    .child(value_chip)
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
        .child(text(r.label.as_ref()).font(FONT_LABEL).color(p.text).wrap());
    if let Some(desc) = r.description.as_deref() {
        label_col = label_col.child(text(desc).font(FONT_SUB).color(p.text_secondary).wrap());
    }
    if let SettingKind::Integer {
        min,
        max,
        step,
        unit,
    } = r.kind
    {
        let suffix = if unit.is_empty() {
            String::new()
        } else {
            format!(" {unit}")
        };
        label_col = label_col.child(
            text(format!("范围 {min}–{max}{suffix} · 步进 {step}{suffix}"))
                .font(FONT_META)
                .color(p.text_muted)
                .single_line()
                .truncate_fade(),
        );
    }

    row()
        .key(format!("sw-row-{}", r.key.as_ref()))
        .w_full()
        .py(8.5)
        .gap(14.0)
        .center_y()
        .child(label_col)
        .child(control)
}

fn status_banner(s: &SettingsWindowState, p: &Palette) -> Option<El> {
    if let Some(err) = s.error.as_deref().or(s.model.error.as_deref()) {
        return Some(
            row()
                .key("sw-banner-error")
                .w_full()
                .px(20.0)
                .py(8.0)
                .fill(p.error_bg)
                .child(text(err).font(FONT_SUB).color(p.error_text).wrap()),
        );
    }
    if let Some(notice) = s.notice.as_deref() {
        return Some(
            row()
                .key("sw-banner-notice")
                .w_full()
                .px(20.0)
                .py(8.0)
                .fill(p.accent_soft)
                .child(text(notice).font(FONT_SUB).color(p.accent_ink).wrap()),
        );
    }
    if s.model.restart_required {
        return Some(
            row()
                .key("sw-banner-restart")
                .w_full()
                .px(20.0)
                .py(8.0)
                .fill(p.warn_bg)
                .child(
                    text("部分设置改动需要重启 sakana 后生效")
                        .font(FONT_SUB)
                        .color(p.warn_text)
                        .wrap(),
                ),
        );
    }
    None
}

fn section_title(title: &str, subtitle: &str, p: &Palette) -> El {
    col()
        .gap(3.0)
        .child(text(title).font(FONT_HERO).color(p.text))
        .child(text(subtitle).font(FONT_SUB).color(p.text_secondary).wrap())
}

fn grouped_section_card(title: &str, rows: Vec<El>, p: &Palette) -> El {
    let mut stack = col().w_full();
    for (idx, row_el) in rows.into_iter().enumerate() {
        if idx > 0 {
            stack = stack.child(el().h(1.0).w_full().fill(p.divider));
        }
        stack = stack.child(row_el);
    }
    col()
        .w_full()
        .gap(7.0)
        .child(
            text(title)
                .font(FONT_GROUP_LABEL)
                .color(p.text_secondary)
                .pl(4.0),
        )
        .child(
            col()
                .w_full()
                .px(14.0)
                .py(2.0)
                .radius(10.0)
                .continuous_corners()
                .fill(p.card_bg)
                .border(1.0, p.border)
                .child(stack),
        )
}

fn card_shell(content: El, p: &Palette) -> El {
    col()
        .w_full()
        .padding(14.0)
        .radius(10.0)
        .continuous_corners()
        .fill(p.card_bg)
        .border(1.0, p.border)
        .child(content)
}

fn badge_pill(label: &str, bg: Color, fg: Color) -> El {
    row()
        .h(20.0)
        .px(7.0)
        .radius(5.0)
        .center()
        .shrink_by(0.0)
        .fill(bg)
        .child(
            text(label)
                .font(FONT_META)
                .color(fg)
                .single_line()
                .truncate(),
        )
}

fn hotkey_button(
    key: impl Into<String>,
    keycap_label: &str,
    p: &Palette,
    on_press: impl Fn(&mut SettingsWindowState, &mut Tx) + 'static,
) -> El {
    let cb = Rc::new(on_press);
    row()
        .key(key.into())
        .role("button")
        .label(format!("录制快捷键 {keycap_label}"))
        .h(28.0)
        .px(11.0)
        .gap(6.0)
        .radius(6.0)
        .center()
        .shrink_by(0.0)
        .fill(p.keycap_bg)
        .border(1.0, p.keycap_border)
        .hover_fill(p.hover_bg)
        .hover_border(p.accent)
        .on_press(move |st: &mut SettingsWindowState, tx: &mut Tx| cb(st, tx))
        .child(
            text(keycap_label)
                .font(FONT_LABEL)
                .color(p.text)
                .single_line(),
        )
        .child(
            text("录制")
                .font(FONT_META)
                .color(p.text_muted)
                .single_line(),
        )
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
        .role("button")
        .label(label)
        .h(30.0)
        .px(13.0)
        .radius(7.0)
        .continuous_corners()
        .center()
        .shrink_by(0.0)
        .fill(p.accent)
        .hover_fill(p.accent_hover)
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
        .role("button")
        .label(label)
        .h(28.0)
        .px(11.0)
        .radius(6.0)
        .continuous_corners()
        .center()
        .shrink_by(0.0)
        .fill(p.badge_bg)
        .border(1.0, p.border)
        .hover_fill(p.hover_bg)
        .on_press(move |st: &mut SettingsWindowState, tx: &mut Tx| cb(st, tx))
        .child(text(label).font(FONT_LABEL).color(p.text).single_line())
}

fn clickable_switch(
    key: String,
    label: &str,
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
        .role("switch")
        .label(format!("{label}，{}", if on { "已开启" } else { "已关闭" }))
        .size(34.0, 18.0)
        .radius(9.0)
        .shrink_by(0.0)
        .fill(if on { p.accent } else { p.switch_off })
        .on_press(move |st: &mut SettingsWindowState, tx: &mut Tx| cb(st, tx))
        .child(knob)
}
