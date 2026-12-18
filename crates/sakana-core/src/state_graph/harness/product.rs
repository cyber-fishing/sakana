//! `G1 × G2 × G3 × G4 × G5` 耦合积图纯 Sans-IO 状态机预言机（L2）。

use crate::state_graph::{
    AccessScopeContext, G1Node, G2Node, G3Node, G4Node, G5Node, StoreAccess, StoreId, StoreOp,
    TransitionTrace, check_search_mutation, check_settings_write, check_store_access,
};

/// 5 张子图的耦合运行态快照。
#[derive(Clone, Debug)]
pub struct ProductState {
    pub g1: G1Node,
    pub g2: G2Node,
    pub g3: G3Node,
    pub g4: G4Node,
    pub g5: G5Node,
    pub force_english: bool,
    pub dnd_fullscreen: bool,
    pub saved_ime_held: bool,
    pub preedit_active: bool,
    pub session_id: u64,
    pub generation: u64,
    pub pending_ticket_gen: Option<(u64, u64)>,
    pub activation_in_flight: bool,
    pub clip_cache_entries: usize,
    pub settings_writes: usize,
    pub search_writes: usize,
    pub denied_attempts: usize,
    pub trace: TransitionTrace,
}

impl Default for ProductState {
    fn default() -> Self {
        Self {
            g1: G1Node::Hidden,
            g2: G2Node::Inactive,
            g3: G3Node::Restored,
            g4: G4Node::Idle,
            g5: G5Node::Dormant,
            force_english: true,
            dnd_fullscreen: false,
            saved_ime_held: false,
            preedit_active: false,
            session_id: 0,
            generation: 0,
            pending_ticket_gen: None,
            activation_in_flight: false,
            clip_cache_entries: 0,
            settings_writes: 0,
            search_writes: 0,
            denied_attempts: 0,
            trace: TransitionTrace::default(),
        }
    }
}

impl ProductState {
    #[must_use]
    pub fn scope_ctx(&self) -> AccessScopeContext {
        AccessScopeContext {
            g1: self.g1,
            g2: self.g2,
            g3: self.g3,
        }
    }

    /// 紧凑复合状态指纹，供 [`super::CoverageGuidedScheduler`] 统计新颖度。
    #[must_use]
    pub fn fingerprint(&self) -> String {
        format!(
            "{}|{}|{}|{}|{}|fe={}|dnd={}",
            self.g1.node_id(),
            self.g2.node_id(),
            self.g3.node_id(),
            self.g4.node_id(),
            self.g5.node_id(),
            u8::from(self.force_english),
            u8::from(self.dnd_fullscreen),
        )
    }

    /// 非休眠子图维度深度（0..=5）。
    #[must_use]
    pub fn compound_depth(&self) -> u8 {
        u8::from(self.g1 != G1Node::Hidden)
            + u8::from(self.g2 != G2Node::Inactive)
            + u8::from(self.g3 != G3Node::Restored)
            + u8::from(!matches!(self.g4, G4Node::Idle | G4Node::Trimmed))
            + u8::from(self.g5 != G5Node::Dormant)
    }
}

/// 驱动耦合积图的封闭事件字母表（含合法流转 + 越权探针）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProductEvent {
    OpenApp,
    OpenClipboard,
    OpenFavorites,
    OpenExt,
    OpenSettings,
    SwitchModalApp,
    SwitchModalClipboard,
    SwitchModalFavorites,
    SwitchModalExt,
    EditQuery,
    OpenActionMenu,
    CloseActionMenu,
    OpenInlinePrompt,
    SubmitInlinePrompt,
    CancelInlinePrompt,
    ActivateActionMenuClose,
    ActivateActionMenuKeepOpen,
    ActivateSearchPrimary,
    // 越权探针（测试状态机访问范围门控必须拒绝）
    ProbeWriteSettings,
    ProbeWriteClipboardFromCurrent,
    ProbeWriteFavoritesFromCurrent,
    ProbeSearchMutationDirect,
    // 设置内部浮层
    BeginSettingsInlineEdit,
    CommitSettingsInlineEdit,
    CancelSettingsInlineEdit,
    BeginHotkeyCapture,
    CommitHotkeyCapture,
    CancelHotkeyCapture,
    ToggleForceEnglish,
    ToggleDndFullscreen,
    DismissOrBlur,
    // G3 IME 生命周期
    UserManualSwitchIme,
    ImePreeditStart,
    ImeCommit,
    ImeCancel,
    // G4 剪贴板捕获与内存回收
    ClipboardChanged,
    ClipboardPrivateSkip,
    ClipboardBeginCapture,
    ClipboardCommitSmall,
    ClipboardSpawnThumbHelper,
    ClipboardThumbDone,
    ClipboardThumbTimeout,
    MemoryTrim,
    // G5 异步票据与超时
    QueryCompleteFresh,
    QueryCompleteStale,
    ActivationCompleteOk,
    ActivationScriptTimeout,
}

impl ProductEvent {
    pub const ALL: [Self; 47] = [
        Self::OpenApp,
        Self::OpenClipboard,
        Self::OpenFavorites,
        Self::OpenExt,
        Self::OpenSettings,
        Self::SwitchModalApp,
        Self::SwitchModalClipboard,
        Self::SwitchModalFavorites,
        Self::SwitchModalExt,
        Self::EditQuery,
        Self::OpenActionMenu,
        Self::CloseActionMenu,
        Self::OpenInlinePrompt,
        Self::SubmitInlinePrompt,
        Self::CancelInlinePrompt,
        Self::ActivateActionMenuClose,
        Self::ActivateActionMenuKeepOpen,
        Self::ActivateSearchPrimary,
        Self::ProbeWriteSettings,
        Self::ProbeWriteClipboardFromCurrent,
        Self::ProbeWriteFavoritesFromCurrent,
        Self::ProbeSearchMutationDirect,
        Self::BeginSettingsInlineEdit,
        Self::CommitSettingsInlineEdit,
        Self::CancelSettingsInlineEdit,
        Self::BeginHotkeyCapture,
        Self::CommitHotkeyCapture,
        Self::CancelHotkeyCapture,
        Self::ToggleForceEnglish,
        Self::ToggleDndFullscreen,
        Self::DismissOrBlur,
        Self::UserManualSwitchIme,
        Self::ImePreeditStart,
        Self::ImeCommit,
        Self::ImeCancel,
        Self::ClipboardChanged,
        Self::ClipboardPrivateSkip,
        Self::ClipboardBeginCapture,
        Self::ClipboardCommitSmall,
        Self::ClipboardSpawnThumbHelper,
        Self::ClipboardThumbDone,
        Self::ClipboardThumbTimeout,
        Self::MemoryTrim,
        Self::QueryCompleteFresh,
        Self::QueryCompleteStale,
        Self::ActivationCompleteOk,
        Self::ActivationScriptTimeout,
    ];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProductStepOutcome {
    Applied,
    Denied,
    NoOp,
}

fn wake_to_search(s: &mut ProductState, target: G1Node) -> ProductStepOutcome {
    if s.g1 == G1Node::Hidden && s.dnd_fullscreen && target == G1Node::SearchApp {
        return ProductStepOutcome::Denied;
    }
    let was_hidden = s.g1 == G1Node::Hidden;
    s.g1 = target;
    s.g2 = G2Node::SearchInput;
    if was_hidden {
        s.session_id += 1;
        s.generation = 1;
        if s.force_english {
            s.g3 = G3Node::ForcedEnglish;
            s.saved_ime_held = true;
        } else {
            s.g3 = G3Node::UserSwitchedIme;
            s.saved_ime_held = false;
        }
        s.preedit_active = false;
    } else {
        s.generation += 1;
        if s.g3 == G3Node::ImeComposing {
            s.preedit_active = false;
            s.g3 = G3Node::ImeCancelledDrain;
        }
    }
    s.pending_ticket_gen = Some((s.session_id, s.generation));
    s.g5 = G5Node::QueryPending;
    ProductStepOutcome::Applied
}

fn hide_all(s: &mut ProductState) -> ProductStepOutcome {
    if s.g1 == G1Node::Hidden {
        return ProductStepOutcome::NoOp;
    }
    s.g1 = G1Node::Hidden;
    s.g2 = G2Node::Inactive;
    s.g3 = G3Node::Restored;
    s.saved_ime_held = false;
    s.preedit_active = false;
    s.activation_in_flight = false;
    s.pending_ticket_gen = None;
    if matches!(s.g5, G5Node::QueryPending | G5Node::Activating) {
        s.g5 = G5Node::StaleDiscarded;
        s.g5 = G5Node::Dormant;
    }
    if s.g4 == G4Node::Idle {
        s.g4 = G4Node::Trimmed;
        s.clip_cache_entries = 0;
    }
    ProductStepOutcome::Applied
}

/// 在耦合积图上执行单步事件。
pub fn step_product(s: &mut ProductState, ev: ProductEvent) -> ProductStepOutcome {
    match ev {
        ProductEvent::OpenApp => {
            if s.g1 == G1Node::Hidden {
                wake_to_search(s, G1Node::SearchApp)
            } else {
                ProductStepOutcome::NoOp
            }
        }
        ProductEvent::OpenClipboard => wake_to_search(s, G1Node::SearchClipboard),
        ProductEvent::OpenFavorites => wake_to_search(s, G1Node::SearchFavorites),
        ProductEvent::OpenExt => wake_to_search(s, G1Node::SearchExt),
        ProductEvent::OpenSettings => {
            let was_hidden = s.g1 == G1Node::Hidden;
            s.g1 = G1Node::Settings;
            s.g2 = G2Node::SettingsNav;
            if was_hidden {
                if s.force_english {
                    s.g3 = G3Node::ForcedEnglish;
                    s.saved_ime_held = true;
                } else {
                    s.g3 = G3Node::UserSwitchedIme;
                }
            } else if s.g3 == G3Node::ImeComposing {
                s.preedit_active = false;
                s.g3 = G3Node::ImeCancelledDrain;
            }
            s.pending_ticket_gen = None;
            s.activation_in_flight = false;
            s.g5 = G5Node::Dormant;
            ProductStepOutcome::Applied
        }
        ProductEvent::SwitchModalApp
        | ProductEvent::SwitchModalClipboard
        | ProductEvent::SwitchModalFavorites
        | ProductEvent::SwitchModalExt => {
            let target = match ev {
                ProductEvent::SwitchModalApp => G1Node::SearchApp,
                ProductEvent::SwitchModalClipboard => G1Node::SearchClipboard,
                ProductEvent::SwitchModalFavorites => G1Node::SearchFavorites,
                _ => G1Node::SearchExt,
            };
            if check_search_mutation(s.scope_ctx(), "user", "switch_modal", Some(&mut s.trace))
                .is_err()
            {
                s.denied_attempts += 1;
                return ProductStepOutcome::Denied;
            }
            s.g1 = target;
            s.generation += 1;
            s.search_writes += 1;
            s.pending_ticket_gen = Some((s.session_id, s.generation));
            s.g5 = G5Node::QueryPending;
            ProductStepOutcome::Applied
        }
        ProductEvent::EditQuery | ProductEvent::ProbeSearchMutationDirect => {
            if check_search_mutation(s.scope_ctx(), "user", "edit_query", Some(&mut s.trace))
                .is_err()
            {
                s.denied_attempts += 1;
                return ProductStepOutcome::Denied;
            }
            s.generation += 1;
            s.search_writes += 1;
            s.pending_ticket_gen = Some((s.session_id, s.generation));
            s.g5 = G5Node::QueryPending;
            if s.g1 == G1Node::SearchClipboard && s.g4 == G4Node::Trimmed {
                s.g4 = G4Node::Idle;
                s.clip_cache_entries = 4;
            }
            ProductStepOutcome::Applied
        }
        ProductEvent::OpenActionMenu => {
            if !s.g1.is_search() || s.g2 != G2Node::SearchInput {
                s.denied_attempts += 1;
                return ProductStepOutcome::Denied;
            }
            if s.g3 == G3Node::ImeComposing {
                s.preedit_active = false;
                s.g3 = G3Node::ImeCancelledDrain;
            }
            s.g2 = G2Node::ActionMenuOverlay;
            ProductStepOutcome::Applied
        }
        ProductEvent::CloseActionMenu => {
            if s.g2 != G2Node::ActionMenuOverlay {
                return ProductStepOutcome::NoOp;
            }
            s.g2 = G2Node::SearchInput;
            ProductStepOutcome::Applied
        }
        ProductEvent::OpenInlinePrompt => {
            if !s.g1.is_search() || !matches!(s.g2, G2Node::SearchInput | G2Node::ActionMenuOverlay)
            {
                s.denied_attempts += 1;
                return ProductStepOutcome::Denied;
            }
            if s.g3 == G3Node::ImeComposing {
                s.preedit_active = false;
                s.g3 = G3Node::ImeCancelledDrain;
            }
            s.g2 = G2Node::InlinePromptOverlay;
            ProductStepOutcome::Applied
        }
        ProductEvent::SubmitInlinePrompt => {
            if s.g2 != G2Node::InlinePromptOverlay {
                s.denied_attempts += 1;
                return ProductStepOutcome::Denied;
            }
            s.g2 = G2Node::SearchInput;
            s.generation += 1;
            s.pending_ticket_gen = Some((s.session_id, s.generation));
            s.g5 = G5Node::QueryPending;
            ProductStepOutcome::Applied
        }
        ProductEvent::CancelInlinePrompt => {
            if s.g2 != G2Node::InlinePromptOverlay {
                return ProductStepOutcome::NoOp;
            }
            s.g2 = G2Node::SearchInput;
            ProductStepOutcome::Applied
        }
        ProductEvent::ActivateActionMenuClose => {
            if s.g2 != G2Node::ActionMenuOverlay {
                s.denied_attempts += 1;
                return ProductStepOutcome::Denied;
            }
            s.g2 = G2Node::SearchInput;
            hide_all(s)
        }
        ProductEvent::ActivateActionMenuKeepOpen => {
            if s.g2 != G2Node::ActionMenuOverlay {
                s.denied_attempts += 1;
                return ProductStepOutcome::Denied;
            }
            s.g2 = G2Node::SearchInput;
            s.generation += 1;
            s.pending_ticket_gen = Some((s.session_id, s.generation));
            s.g5 = G5Node::QueryPending;
            ProductStepOutcome::Applied
        }
        ProductEvent::ActivateSearchPrimary => {
            if check_search_mutation(
                s.scope_ctx(),
                "user",
                "activate_primary",
                Some(&mut s.trace),
            )
            .is_err()
            {
                s.denied_attempts += 1;
                return ProductStepOutcome::Denied;
            }
            if s.activation_in_flight {
                return ProductStepOutcome::Denied;
            }
            s.activation_in_flight = true;
            s.g5 = G5Node::Activating;
            ProductStepOutcome::Applied
        }
        ProductEvent::ProbeWriteSettings => {
            if check_settings_write(s.scope_ctx(), "user", "apply_setting", Some(&mut s.trace))
                .is_err()
            {
                s.denied_attempts += 1;
                return ProductStepOutcome::Denied;
            }
            s.settings_writes += 1;
            ProductStepOutcome::Applied
        }
        ProductEvent::ProbeWriteClipboardFromCurrent => {
            let op = StoreOp::new(StoreAccess::Write, StoreId::S4Clipboard);
            if check_store_access(s.g1, op, "module", "write_clipboard", Some(&mut s.trace))
                .is_err()
            {
                s.denied_attempts += 1;
                return ProductStepOutcome::Denied;
            }
            ProductStepOutcome::Applied
        }
        ProductEvent::ProbeWriteFavoritesFromCurrent => {
            let op = StoreOp::new(StoreAccess::Write, StoreId::S5Favorites);
            if check_store_access(s.g1, op, "module", "write_favorites", Some(&mut s.trace))
                .is_err()
            {
                s.denied_attempts += 1;
                return ProductStepOutcome::Denied;
            }
            ProductStepOutcome::Applied
        }
        ProductEvent::BeginSettingsInlineEdit => {
            if s.g1 != G1Node::Settings || s.g2 != G2Node::SettingsNav {
                s.denied_attempts += 1;
                return ProductStepOutcome::Denied;
            }
            s.g2 = G2Node::SettingsTextEdit;
            ProductStepOutcome::Applied
        }
        ProductEvent::CommitSettingsInlineEdit => {
            if s.g2 != G2Node::SettingsTextEdit {
                return ProductStepOutcome::NoOp;
            }
            s.g2 = G2Node::SettingsNav;
            s.settings_writes += 1;
            ProductStepOutcome::Applied
        }
        ProductEvent::CancelSettingsInlineEdit => {
            if s.g2 != G2Node::SettingsTextEdit {
                return ProductStepOutcome::NoOp;
            }
            s.g2 = G2Node::SettingsNav;
            ProductStepOutcome::Applied
        }
        ProductEvent::BeginHotkeyCapture => {
            if s.g1 != G1Node::Settings || s.g2 != G2Node::SettingsNav {
                s.denied_attempts += 1;
                return ProductStepOutcome::Denied;
            }
            s.g2 = G2Node::HotkeyCapture;
            ProductStepOutcome::Applied
        }
        ProductEvent::CommitHotkeyCapture => {
            if s.g2 != G2Node::HotkeyCapture {
                return ProductStepOutcome::NoOp;
            }
            s.g2 = G2Node::SettingsNav;
            s.settings_writes += 1;
            ProductStepOutcome::Applied
        }
        ProductEvent::CancelHotkeyCapture => {
            if s.g2 != G2Node::HotkeyCapture {
                return ProductStepOutcome::NoOp;
            }
            s.g2 = G2Node::SettingsNav;
            ProductStepOutcome::Applied
        }
        ProductEvent::ToggleForceEnglish => {
            if check_settings_write(
                s.scope_ctx(),
                "user",
                "toggle_force_english",
                Some(&mut s.trace),
            )
            .is_err()
            {
                s.denied_attempts += 1;
                return ProductStepOutcome::Denied;
            }
            s.force_english = !s.force_english;
            s.settings_writes += 1;
            ProductStepOutcome::Applied
        }
        ProductEvent::ToggleDndFullscreen => {
            if check_settings_write(s.scope_ctx(), "user", "toggle_dnd", Some(&mut s.trace))
                .is_err()
            {
                s.denied_attempts += 1;
                return ProductStepOutcome::Denied;
            }
            s.dnd_fullscreen = !s.dnd_fullscreen;
            s.settings_writes += 1;
            ProductStepOutcome::Applied
        }
        ProductEvent::DismissOrBlur => hide_all(s),
        ProductEvent::UserManualSwitchIme => {
            if s.g3 == G3Node::ForcedEnglish {
                s.g3 = G3Node::UserSwitchedIme;
                ProductStepOutcome::Applied
            } else {
                ProductStepOutcome::NoOp
            }
        }
        ProductEvent::ImePreeditStart => {
            if s.g1.is_search()
                && s.g2 == G2Node::SearchInput
                && matches!(
                    s.g3,
                    G3Node::ForcedEnglish | G3Node::UserSwitchedIme | G3Node::ImeComposing
                )
            {
                s.g3 = G3Node::ImeComposing;
                s.preedit_active = true;
                ProductStepOutcome::Applied
            } else {
                ProductStepOutcome::Denied
            }
        }
        ProductEvent::ImeCommit => match s.g3 {
            G3Node::ImeComposing => {
                s.preedit_active = false;
                s.g3 = G3Node::UserSwitchedIme;
                s.generation += 1;
                s.search_writes += 1;
                s.pending_ticket_gen = Some((s.session_id, s.generation));
                s.g5 = G5Node::QueryPending;
                ProductStepOutcome::Applied
            }
            G3Node::ImeCancelledDrain => {
                // 吞噬滞后僵尸提交，绝不修改 S1Session！
                s.g3 = G3Node::UserSwitchedIme;
                ProductStepOutcome::Denied
            }
            _ => ProductStepOutcome::NoOp,
        },
        ProductEvent::ImeCancel => {
            if s.g3 == G3Node::ImeComposing {
                s.preedit_active = false;
                s.g3 = G3Node::ImeCancelledDrain;
                ProductStepOutcome::Applied
            } else {
                ProductStepOutcome::NoOp
            }
        }
        ProductEvent::ClipboardChanged => {
            if matches!(s.g4, G4Node::Idle | G4Node::Trimmed) {
                s.g4 = G4Node::ChangeDetected;
                ProductStepOutcome::Applied
            } else {
                ProductStepOutcome::NoOp
            }
        }
        ProductEvent::ClipboardPrivateSkip => {
            if s.g4 == G4Node::ChangeDetected {
                s.g4 = G4Node::Idle;
                ProductStepOutcome::Applied
            } else {
                ProductStepOutcome::NoOp
            }
        }
        ProductEvent::ClipboardBeginCapture => {
            if s.g4 == G4Node::ChangeDetected {
                s.g4 = G4Node::Capturing;
                ProductStepOutcome::Applied
            } else {
                ProductStepOutcome::NoOp
            }
        }
        ProductEvent::ClipboardCommitSmall => {
            if s.g4 == G4Node::Capturing {
                s.g4 = G4Node::Idle;
                s.clip_cache_entries = (s.clip_cache_entries + 1).min(32);
                ProductStepOutcome::Applied
            } else {
                ProductStepOutcome::NoOp
            }
        }
        ProductEvent::ClipboardSpawnThumbHelper => {
            if s.g4 == G4Node::Capturing {
                s.g4 = G4Node::ThumbSubprocess;
                ProductStepOutcome::Applied
            } else {
                ProductStepOutcome::NoOp
            }
        }
        ProductEvent::ClipboardThumbDone | ProductEvent::ClipboardThumbTimeout => {
            if s.g4 == G4Node::ThumbSubprocess {
                s.g4 = G4Node::Idle;
                ProductStepOutcome::Applied
            } else {
                ProductStepOutcome::NoOp
            }
        }
        ProductEvent::MemoryTrim => {
            if s.g4 == G4Node::Idle {
                s.g4 = G4Node::Trimmed;
                s.clip_cache_entries = 0;
                ProductStepOutcome::Applied
            } else {
                ProductStepOutcome::NoOp
            }
        }
        ProductEvent::QueryCompleteFresh => {
            if s.g5 == G5Node::QueryPending && s.pending_ticket_gen.is_some() {
                s.pending_ticket_gen = None;
                s.g5 = G5Node::Dormant;
                ProductStepOutcome::Applied
            } else {
                ProductStepOutcome::NoOp
            }
        }
        ProductEvent::QueryCompleteStale => {
            // 过期票据不得修改搜索结果
            if s.g5 == G5Node::QueryPending {
                s.g5 = G5Node::StaleDiscarded;
                s.g5 = G5Node::Dormant;
                ProductStepOutcome::Denied
            } else {
                ProductStepOutcome::NoOp
            }
        }
        ProductEvent::ActivationCompleteOk => {
            if s.g5 == G5Node::Activating {
                s.activation_in_flight = false;
                s.g5 = G5Node::Dormant;
                hide_all(s);
                ProductStepOutcome::Applied
            } else {
                ProductStepOutcome::NoOp
            }
        }
        ProductEvent::ActivationScriptTimeout => {
            if s.g5 == G5Node::Activating {
                s.activation_in_flight = false;
                s.g5 = G5Node::ScriptTimedOut;
                s.g5 = G5Node::Dormant;
                ProductStepOutcome::Applied
            } else {
                ProductStepOutcome::NoOp
            }
        }
    }
}

/// 全局有界回源证明：从任意 5 维深层复合状态出发，必须在 <= 6 步内归回安全静止态。
pub fn recover_product_to_safe_base(s: &mut ProductState) -> usize {
    let mut steps = 0usize;
    if s.g4 == G4Node::ThumbSubprocess {
        step_product(s, ProductEvent::ClipboardThumbDone);
        steps += 1;
    }
    if s.g4 == G4Node::Capturing {
        step_product(s, ProductEvent::ClipboardCommitSmall);
        steps += 1;
    }
    if s.g4 == G4Node::ChangeDetected {
        step_product(s, ProductEvent::ClipboardPrivateSkip);
        steps += 1;
    }
    if s.g5 == G5Node::Activating {
        step_product(s, ProductEvent::ActivationCompleteOk);
        steps += 1;
    }
    if s.g1 != G1Node::Hidden {
        step_product(s, ProductEvent::DismissOrBlur);
        steps += 1;
    }
    if s.g4 == G4Node::Idle {
        step_product(s, ProductEvent::MemoryTrim);
        steps += 1;
    }
    steps
}
