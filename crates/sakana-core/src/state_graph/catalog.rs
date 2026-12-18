//! `G1`–`G5` 权威强连通状态节点图目录（代码即真相，文档 Mermaid 由本目录直接导出）。

use super::{EdgeSpec, GraphSpec, NodeSpec, StoreAccess, StoreId, StoreOp, SubgraphId};

fn op(access: StoreAccess, store: StoreId) -> StoreOp {
    StoreOp::new(access, store)
}

fn edge(from: &str, action: &str, guard: &str, to: &str, store_effects: Vec<StoreOp>) -> EdgeSpec {
    EdgeSpec {
        from: from.to_owned(),
        action: action.to_owned(),
        guard: guard.to_owned(),
        to: to.to_owned(),
        store_effects,
    }
}

/// 全部 5 张权威子图规范。
#[must_use]
pub fn all_specs() -> [GraphSpec; 5] {
    [
        g1_surface_modal_spec(),
        g2_focus_overlay_spec(),
        g3_ime_lifecycle_spec(),
        g4_clipboard_memory_spec(),
        g5_ext_async_tickets_spec(),
    ]
}

/// `G1`：启动器表面与模态数据域边界图。
///
/// 强制模态数据隔离：
/// - `Hidden` 禁止修改 `S1`/`S2`/`S3`；
/// - `SearchApp` 禁止修改 `S2`/`S4`/`S5`；
/// - `SearchClipboard` 独占 `S4` 写/删权限并允许向 `S5` 同步置顶收藏；
/// - `SearchFavorites` 独占 `S5` 管理权限，禁止修改 `S4`；
/// - `SearchExt` 仅允许 `S1`/`S3`/`async:S6`；
/// - `Settings` 独占 UI 侧 `Write(S2)`，禁止修改 `S1`/`S3`/`S4`/`S5`。
#[must_use]
pub fn g1_surface_modal_spec() -> GraphSpec {
    use StoreAccess as A;
    use StoreId as S;

    let nodes = vec![
        NodeSpec {
            id: "Hidden".into(),
            label: "隐藏休眠态".into(),
            user_visible_state: "无可见窗口，0 活跃会话，已清理纹理与缩略图缓存".into(),
            allowed_actions: vec![
                "open_session".into(),
                "open_with_clipboard".into(),
                "open_with_favorites".into(),
                "open_with_ext".into(),
                "open_settings".into(),
            ],
            allowed_stores: vec![op(A::Read, S::S2Settings)],
            forbidden_stores: vec![
                op(A::Write, S::S1Session),
                op(A::Write, S::S2Settings),
                op(A::Write, S::S3Usage),
                op(A::Write, S::S4Clipboard),
                op(A::Write, S::S5Favorites),
            ],
            on_exit: "force_english_if_enabled_and_focus_input".into(),
            blocks_search_input: true,
            blocks_settings_write: true,
        },
        NodeSpec {
            id: "SearchApp".into(),
            label: "应用搜索模态".into(),
            user_visible_state: "默认应用搜索，空输入时可展示 WakeWidget 槽位".into(),
            allowed_actions: vec![
                "edit_query".into(),
                "activate_app".into(),
                "switch_clipboard".into(),
                "switch_favorites".into(),
                "switch_ext".into(),
                "open_settings".into(),
                "close_or_blur".into(),
            ],
            allowed_stores: vec![
                op(A::Read, S::S1Session),
                op(A::Write, S::S1Session),
                op(A::Read, S::S2Settings),
                op(A::Read, S::S3Usage),
                op(A::Write, S::S3Usage),
                op(A::AsyncCommit, S::S6HostSystem),
            ],
            forbidden_stores: vec![
                op(A::Write, S::S2Settings),
                op(A::Write, S::S4Clipboard),
                op(A::Delete, S::S4Clipboard),
                op(A::Write, S::S5Favorites),
                op(A::Delete, S::S5Favorites),
            ],
            on_exit: "bump_generation_and_close_action_menu".into(),
            blocks_search_input: false,
            blocks_settings_write: true,
        },
        NodeSpec {
            id: "SearchClipboard".into(),
            label: "剪贴板模态 (c/cb)".into(),
            user_visible_state: "多模态剪贴板列表 + 右侧文本/图片/文件分栏预览".into(),
            allowed_actions: vec![
                "edit_query".into(),
                "paste_or_copy".into(),
                "toggle_pin_favorite".into(),
                "delete_clip_item".into(),
                "switch_app".into(),
                "switch_favorites".into(),
                "switch_ext".into(),
                "open_settings".into(),
                "close_or_blur".into(),
            ],
            allowed_stores: vec![
                op(A::Read, S::S1Session),
                op(A::Write, S::S1Session),
                op(A::Read, S::S2Settings),
                op(A::Read, S::S3Usage),
                op(A::Write, S::S3Usage),
                op(A::Read, S::S4Clipboard),
                op(A::Write, S::S4Clipboard),
                op(A::Delete, S::S4Clipboard),
                op(A::Write, S::S5Favorites),
                op(A::Delete, S::S5Favorites),
                op(A::AsyncCommit, S::S6HostSystem),
            ],
            forbidden_stores: vec![op(A::Write, S::S2Settings)],
            on_exit: "bump_generation_and_close_action_menu".into(),
            blocks_search_input: false,
            blocks_settings_write: true,
        },
        NodeSpec {
            id: "SearchFavorites".into(),
            label: "统一收藏夹模态 (f/b)".into(),
            user_visible_state: "置顶剪贴板 + 自定义收藏 + 浏览器书签统一视图".into(),
            allowed_actions: vec![
                "edit_query".into(),
                "activate_favorite".into(),
                "remove_pinned".into(),
                "switch_app".into(),
                "switch_clipboard".into(),
                "switch_ext".into(),
                "open_settings".into(),
                "close_or_blur".into(),
            ],
            allowed_stores: vec![
                op(A::Read, S::S1Session),
                op(A::Write, S::S1Session),
                op(A::Read, S::S2Settings),
                op(A::Read, S::S3Usage),
                op(A::Write, S::S3Usage),
                op(A::Read, S::S5Favorites),
                op(A::Write, S::S5Favorites),
                op(A::Delete, S::S5Favorites),
                op(A::AsyncCommit, S::S6HostSystem),
            ],
            forbidden_stores: vec![
                op(A::Write, S::S2Settings),
                op(A::Write, S::S4Clipboard),
                op(A::Delete, S::S4Clipboard),
            ],
            on_exit: "bump_generation_and_close_action_menu".into(),
            blocks_search_input: false,
            blocks_settings_write: true,
        },
        NodeSpec {
            id: "SearchExt".into(),
            label: "L0 扩展模态 (x)".into(),
            user_visible_state: "零常驻 TOML 扩展命令（URL/Snippet/受限脚本）".into(),
            allowed_actions: vec![
                "edit_query".into(),
                "invoke_ext".into(),
                "switch_app".into(),
                "switch_clipboard".into(),
                "switch_favorites".into(),
                "open_settings".into(),
                "close_or_blur".into(),
            ],
            allowed_stores: vec![
                op(A::Read, S::S1Session),
                op(A::Write, S::S1Session),
                op(A::Read, S::S2Settings),
                op(A::Read, S::S3Usage),
                op(A::Write, S::S3Usage),
                op(A::AsyncCommit, S::S6HostSystem),
            ],
            forbidden_stores: vec![
                op(A::Write, S::S2Settings),
                op(A::Write, S::S4Clipboard),
                op(A::Delete, S::S4Clipboard),
                op(A::Write, S::S5Favorites),
                op(A::Delete, S::S5Favorites),
            ],
            on_exit: "bump_generation_and_close_action_menu".into(),
            blocks_search_input: false,
            blocks_settings_write: true,
        },
        NodeSpec {
            id: "Settings".into(),
            label: "设置表面".into(),
            user_visible_state: "独立设置页，已退出搜索会话，仅允许修改设置真源".into(),
            allowed_actions: vec![
                "apply_setting".into(),
                "open_setting_path".into(),
                "open_with_clipboard".into(),
                "open_with_favorites".into(),
                "dismiss_settings".into(),
            ],
            allowed_stores: vec![
                op(A::Read, S::S2Settings),
                op(A::Write, S::S2Settings),
                op(A::AsyncCommit, S::S6HostSystem),
            ],
            forbidden_stores: vec![
                op(A::Write, S::S1Session),
                op(A::Write, S::S3Usage),
                op(A::Write, S::S4Clipboard),
                op(A::Write, S::S5Favorites),
            ],
            on_exit: "clear_hotkey_capture_and_inline_edit".into(),
            blocks_search_input: true,
            blocks_settings_write: false,
        },
    ];

    let edges = vec![
        // Hidden -> Visible
        edge(
            "Hidden",
            "open_session",
            "!dnd_fullscreen",
            "SearchApp",
            vec![op(A::Read, S::S2Settings)],
        ),
        edge(
            "Hidden",
            "open_with_clipboard",
            "tray_or_prefix",
            "SearchClipboard",
            vec![op(A::Read, S::S2Settings)],
        ),
        edge(
            "Hidden",
            "open_with_favorites",
            "tray_or_prefix",
            "SearchFavorites",
            vec![op(A::Read, S::S2Settings)],
        ),
        edge(
            "Hidden",
            "open_with_ext",
            "prefix_x",
            "SearchExt",
            vec![op(A::Read, S::S2Settings)],
        ),
        edge(
            "Hidden",
            "open_settings",
            "tray_or_cmd_comma",
            "Settings",
            vec![op(A::Read, S::S2Settings)],
        ),
        // SearchApp
        edge(
            "SearchApp",
            "edit_query",
            "G2==SearchInput",
            "SearchApp",
            vec![op(A::Write, S::S1Session)],
        ),
        edge(
            "SearchApp",
            "activate_app",
            "has_selection",
            "Hidden",
            vec![
                op(A::Write, S::S3Usage),
                op(A::AsyncCommit, S::S6HostSystem),
            ],
        ),
        edge(
            "SearchApp",
            "switch_clipboard",
            "prefix_c_or_cb",
            "SearchClipboard",
            vec![op(A::Write, S::S1Session)],
        ),
        edge(
            "SearchApp",
            "switch_favorites",
            "prefix_f_or_b",
            "SearchFavorites",
            vec![op(A::Write, S::S1Session)],
        ),
        edge(
            "SearchApp",
            "switch_ext",
            "prefix_x",
            "SearchExt",
            vec![op(A::Write, S::S1Session)],
        ),
        edge(
            "SearchApp",
            "open_settings",
            "cmd_comma",
            "Settings",
            vec![op(A::Read, S::S2Settings)],
        ),
        edge(
            "SearchApp",
            "close_or_blur",
            "esc_or_focus_lost",
            "Hidden",
            vec![],
        ),
        // SearchClipboard
        edge(
            "SearchClipboard",
            "edit_query",
            "G2==SearchInput",
            "SearchClipboard",
            vec![op(A::Write, S::S1Session), op(A::Read, S::S4Clipboard)],
        ),
        edge(
            "SearchClipboard",
            "paste_or_copy",
            "HideBeforePaste",
            "Hidden",
            vec![
                op(A::Write, S::S3Usage),
                op(A::AsyncCommit, S::S6HostSystem),
            ],
        ),
        edge(
            "SearchClipboard",
            "toggle_pin_favorite",
            "keep_open_refresh",
            "SearchClipboard",
            vec![op(A::Write, S::S4Clipboard), op(A::Write, S::S5Favorites)],
        ),
        edge(
            "SearchClipboard",
            "delete_clip_item",
            "keep_open_refresh",
            "SearchClipboard",
            vec![op(A::Delete, S::S4Clipboard), op(A::Delete, S::S5Favorites)],
        ),
        edge(
            "SearchClipboard",
            "switch_app",
            "clear_prefix",
            "SearchApp",
            vec![op(A::Write, S::S1Session)],
        ),
        edge(
            "SearchClipboard",
            "switch_favorites",
            "prefix_f_or_b",
            "SearchFavorites",
            vec![op(A::Write, S::S1Session)],
        ),
        edge(
            "SearchClipboard",
            "switch_ext",
            "prefix_x",
            "SearchExt",
            vec![op(A::Write, S::S1Session)],
        ),
        edge(
            "SearchClipboard",
            "open_settings",
            "cmd_comma",
            "Settings",
            vec![op(A::Read, S::S2Settings)],
        ),
        edge(
            "SearchClipboard",
            "close_or_blur",
            "esc_or_focus_lost",
            "Hidden",
            vec![],
        ),
        // SearchFavorites
        edge(
            "SearchFavorites",
            "edit_query",
            "G2==SearchInput",
            "SearchFavorites",
            vec![op(A::Write, S::S1Session), op(A::Read, S::S5Favorites)],
        ),
        edge(
            "SearchFavorites",
            "activate_favorite",
            "has_selection",
            "Hidden",
            vec![
                op(A::Write, S::S3Usage),
                op(A::AsyncCommit, S::S6HostSystem),
            ],
        ),
        edge(
            "SearchFavorites",
            "remove_pinned",
            "keep_open_refresh",
            "SearchFavorites",
            vec![op(A::Delete, S::S5Favorites)],
        ),
        edge(
            "SearchFavorites",
            "switch_app",
            "clear_prefix",
            "SearchApp",
            vec![op(A::Write, S::S1Session)],
        ),
        edge(
            "SearchFavorites",
            "switch_clipboard",
            "prefix_c_or_cb",
            "SearchClipboard",
            vec![op(A::Write, S::S1Session)],
        ),
        edge(
            "SearchFavorites",
            "switch_ext",
            "prefix_x",
            "SearchExt",
            vec![op(A::Write, S::S1Session)],
        ),
        edge(
            "SearchFavorites",
            "open_settings",
            "cmd_comma",
            "Settings",
            vec![op(A::Read, S::S2Settings)],
        ),
        edge(
            "SearchFavorites",
            "close_or_blur",
            "esc_or_focus_lost",
            "Hidden",
            vec![],
        ),
        // SearchExt
        edge(
            "SearchExt",
            "edit_query",
            "G2==SearchInput",
            "SearchExt",
            vec![op(A::Write, S::S1Session)],
        ),
        edge(
            "SearchExt",
            "invoke_ext",
            "argv_only_bounded",
            "Hidden",
            vec![
                op(A::Write, S::S3Usage),
                op(A::AsyncCommit, S::S6HostSystem),
            ],
        ),
        edge(
            "SearchExt",
            "switch_app",
            "clear_prefix",
            "SearchApp",
            vec![op(A::Write, S::S1Session)],
        ),
        edge(
            "SearchExt",
            "switch_clipboard",
            "prefix_c_or_cb",
            "SearchClipboard",
            vec![op(A::Write, S::S1Session)],
        ),
        edge(
            "SearchExt",
            "switch_favorites",
            "prefix_f_or_b",
            "SearchFavorites",
            vec![op(A::Write, S::S1Session)],
        ),
        edge(
            "SearchExt",
            "open_settings",
            "cmd_comma",
            "Settings",
            vec![op(A::Read, S::S2Settings)],
        ),
        edge(
            "SearchExt",
            "close_or_blur",
            "esc_or_focus_lost",
            "Hidden",
            vec![],
        ),
        // Settings
        edge(
            "Settings",
            "apply_setting",
            "G2!=HotkeyCapture_or_valid",
            "Settings",
            vec![op(A::Write, S::S2Settings)],
        ),
        edge(
            "Settings",
            "open_setting_path",
            "path_row",
            "Settings",
            vec![op(A::AsyncCommit, S::S6HostSystem)],
        ),
        edge(
            "Settings",
            "open_with_clipboard",
            "tray_shortcut",
            "SearchClipboard",
            vec![op(A::Read, S::S2Settings)],
        ),
        edge(
            "Settings",
            "open_with_favorites",
            "tray_shortcut",
            "SearchFavorites",
            vec![op(A::Read, S::S2Settings)],
        ),
        edge(
            "Settings",
            "dismiss_settings",
            "esc_or_hotkey_or_blur",
            "Hidden",
            vec![],
        ),
    ];

    GraphSpec {
        subgraph: SubgraphId::G1SurfaceModal,
        title: "G1：启动器表面与模态数据域边界图".into(),
        initial_node: "Hidden".into(),
        nodes,
        edges,
    }
}

/// `G2`：浮层、焦点与键盘路由仲裁图。
///
/// `ActionMenuOverlay`、`SettingsNav`、`SettingsTextEdit`、`HotkeyCapture` 均阻断
/// 主搜索输入与背景行点击，杜绝越权操作穿透浮层。
#[must_use]
pub fn g2_focus_overlay_spec() -> GraphSpec {
    use StoreAccess as A;
    use StoreId as S;

    let nodes = vec![
        NodeSpec {
            id: "Inactive".into(),
            label: "窗口未聚焦".into(),
            user_visible_state: "面板隐藏，不接收窗口内键盘与指针事件".into(),
            allowed_actions: vec!["focus_search".into(), "focus_settings".into()],
            allowed_stores: vec![],
            forbidden_stores: vec![op(A::Write, S::S1Session), op(A::Write, S::S2Settings)],
            on_exit: "none".into(),
            blocks_search_input: true,
            blocks_settings_write: true,
        },
        NodeSpec {
            id: "SearchInput".into(),
            label: "搜索输入聚焦".into(),
            user_visible_state: "搜索框聚焦，允许打字/上下选行/Enter/Tab/Esc/Cmd+,".into(),
            allowed_actions: vec![
                "type_or_nav".into(),
                "open_action_menu".into(),
                "open_inline_prompt".into(),
                "open_settings".into(),
                "deactivate".into(),
            ],
            allowed_stores: vec![op(A::Read, S::S1Session), op(A::Write, S::S1Session)],
            forbidden_stores: vec![op(A::Write, S::S2Settings)],
            on_exit: "cancel_pending_ime_if_leaving_search".into(),
            blocks_search_input: false,
            blocks_settings_write: true,
        },
        NodeSpec {
            id: "ActionMenuOverlay".into(),
            label: "动作菜单模态浮层".into(),
            user_visible_state: "阻断搜索输入与背景列表点击，仅允许菜单上下/Enter/Esc/Tab".into(),
            allowed_actions: vec![
                "menu_nav".into(),
                "menu_activate".into(),
                "menu_close".into(),
                "open_settings".into(),
                "deactivate".into(),
            ],
            allowed_stores: vec![
                op(A::Read, S::S1Session),
                op(A::AsyncCommit, S::S6HostSystem),
            ],
            forbidden_stores: vec![op(A::Write, S::S1Session), op(A::Write, S::S2Settings)],
            on_exit: "clear_session_action_menu".into(),
            blocks_search_input: true,
            blocks_settings_write: true,
        },
        NodeSpec {
            id: "InlinePromptOverlay".into(),
            label: "行内单行输入浮层".into(),
            user_visible_state:
                "阻断搜索输入与背景列表点击，聚焦协议级单行输入框，仅允许编辑/Enter提交/Esc取消"
                    .into(),
            allowed_actions: vec![
                "prompt_edit".into(),
                "prompt_submit".into(),
                "prompt_cancel".into(),
                "open_settings".into(),
                "deactivate".into(),
            ],
            allowed_stores: vec![
                op(A::Read, S::S1Session),
                op(A::Write, S::S4Clipboard),
                op(A::Write, S::S5Favorites),
                op(A::AsyncCommit, S::S6HostSystem),
            ],
            forbidden_stores: vec![op(A::Write, S::S1Session), op(A::Write, S::S2Settings)],
            on_exit: "clear_session_inline_prompt".into(),
            blocks_search_input: true,
            blocks_settings_write: true,
        },
        NodeSpec {
            id: "SettingsNav".into(),
            label: "设置列表导航".into(),
            user_visible_state: "设置页列表聚焦，允许 Up/Down/Enter/Left/Right/Esc".into(),
            allowed_actions: vec![
                "settings_nav_or_toggle".into(),
                "begin_inline_edit".into(),
                "begin_hotkey_capture".into(),
                "switch_to_search".into(),
                "deactivate".into(),
            ],
            allowed_stores: vec![op(A::Read, S::S2Settings), op(A::Write, S::S2Settings)],
            forbidden_stores: vec![op(A::Write, S::S1Session)],
            on_exit: "none".into(),
            blocks_search_input: true,
            blocks_settings_write: false,
        },
        NodeSpec {
            id: "SettingsTextEdit".into(),
            label: "设置行内文本编辑".into(),
            user_visible_state: "行内输入框聚焦，阻断列表上下导航，仅允许输入/Enter提交/Esc取消"
                .into(),
            allowed_actions: vec![
                "edit_chars".into(),
                "commit_inline_edit".into(),
                "cancel_inline_edit".into(),
                "deactivate".into(),
            ],
            allowed_stores: vec![op(A::Read, S::S2Settings), op(A::Write, S::S2Settings)],
            forbidden_stores: vec![op(A::Write, S::S1Session)],
            on_exit: "drop_editing_setting_buffer".into(),
            blocks_search_input: true,
            blocks_settings_write: false,
        },
        NodeSpec {
            id: "HotkeyCapture".into(),
            label: "全局热键录制态".into(),
            user_visible_state: "捕获下一组带修饰键热键，阻断所有常规输入与导航".into(),
            allowed_actions: vec![
                "commit_hotkey".into(),
                "cancel_hotkey_capture".into(),
                "deactivate".into(),
            ],
            allowed_stores: vec![op(A::Read, S::S2Settings), op(A::Write, S::S2Settings)],
            forbidden_stores: vec![op(A::Write, S::S1Session)],
            on_exit: "reset_capturing_hotkey_flag".into(),
            blocks_search_input: true,
            blocks_settings_write: false,
        },
    ];

    let edges = vec![
        edge(
            "Inactive",
            "focus_search",
            "G1 in Search*",
            "SearchInput",
            vec![],
        ),
        edge(
            "Inactive",
            "focus_settings",
            "G1==Settings",
            "SettingsNav",
            vec![],
        ),
        edge(
            "SearchInput",
            "type_or_nav",
            "",
            "SearchInput",
            vec![op(A::Write, S::S1Session)],
        ),
        edge(
            "SearchInput",
            "open_action_menu",
            "has_actions",
            "ActionMenuOverlay",
            vec![op(A::Read, S::S1Session)],
        ),
        edge(
            "SearchInput",
            "open_inline_prompt",
            "prompt_outcome",
            "InlinePromptOverlay",
            vec![op(A::Read, S::S1Session)],
        ),
        edge(
            "SearchInput",
            "open_settings",
            "cmd_comma",
            "SettingsNav",
            vec![],
        ),
        edge(
            "SearchInput",
            "deactivate",
            "hide_or_blur",
            "Inactive",
            vec![],
        ),
        edge(
            "ActionMenuOverlay",
            "menu_nav",
            "",
            "ActionMenuOverlay",
            vec![op(A::Read, S::S1Session)],
        ),
        edge(
            "ActionMenuOverlay",
            "menu_activate",
            "keep_open",
            "SearchInput",
            vec![op(A::AsyncCommit, S::S6HostSystem)],
        ),
        edge(
            "ActionMenuOverlay",
            "menu_activate",
            "close_session",
            "Inactive",
            vec![op(A::AsyncCommit, S::S6HostSystem)],
        ),
        edge(
            "ActionMenuOverlay",
            "menu_activate",
            "open_prompt",
            "InlinePromptOverlay",
            vec![op(A::Read, S::S1Session)],
        ),
        edge(
            "ActionMenuOverlay",
            "menu_close",
            "esc_or_tab",
            "SearchInput",
            vec![],
        ),
        edge(
            "ActionMenuOverlay",
            "open_settings",
            "cmd_comma",
            "SettingsNav",
            vec![],
        ),
        edge(
            "ActionMenuOverlay",
            "deactivate",
            "hide_or_blur",
            "Inactive",
            vec![],
        ),
        edge(
            "InlinePromptOverlay",
            "prompt_edit",
            "",
            "InlinePromptOverlay",
            vec![],
        ),
        edge(
            "InlinePromptOverlay",
            "prompt_submit",
            "keep_open_refresh",
            "SearchInput",
            vec![op(A::Write, S::S4Clipboard), op(A::Write, S::S5Favorites)],
        ),
        edge(
            "InlinePromptOverlay",
            "prompt_submit",
            "close_session",
            "Inactive",
            vec![op(A::AsyncCommit, S::S6HostSystem)],
        ),
        edge(
            "InlinePromptOverlay",
            "prompt_cancel",
            "esc",
            "SearchInput",
            vec![],
        ),
        edge(
            "InlinePromptOverlay",
            "open_settings",
            "cmd_comma",
            "SettingsNav",
            vec![],
        ),
        edge(
            "InlinePromptOverlay",
            "deactivate",
            "hide_or_blur",
            "Inactive",
            vec![],
        ),
        edge(
            "SettingsNav",
            "settings_nav_or_toggle",
            "",
            "SettingsNav",
            vec![op(A::Write, S::S2Settings)],
        ),
        edge(
            "SettingsNav",
            "begin_inline_edit",
            "string_or_int_row",
            "SettingsTextEdit",
            vec![op(A::Read, S::S2Settings)],
        ),
        edge(
            "SettingsNav",
            "begin_hotkey_capture",
            "hotkey_row",
            "HotkeyCapture",
            vec![op(A::Read, S::S2Settings)],
        ),
        edge(
            "SettingsNav",
            "switch_to_search",
            "tray_open_with_input",
            "SearchInput",
            vec![],
        ),
        edge(
            "SettingsNav",
            "deactivate",
            "esc_or_blur",
            "Inactive",
            vec![],
        ),
        edge(
            "SettingsTextEdit",
            "edit_chars",
            "",
            "SettingsTextEdit",
            vec![],
        ),
        edge(
            "SettingsTextEdit",
            "commit_inline_edit",
            "enter",
            "SettingsNav",
            vec![op(A::Write, S::S2Settings)],
        ),
        edge(
            "SettingsTextEdit",
            "cancel_inline_edit",
            "esc",
            "SettingsNav",
            vec![],
        ),
        edge(
            "SettingsTextEdit",
            "deactivate",
            "blur_or_hotkey",
            "Inactive",
            vec![],
        ),
        edge(
            "HotkeyCapture",
            "commit_hotkey",
            "has_modifier",
            "SettingsNav",
            vec![op(A::Write, S::S2Settings)],
        ),
        edge(
            "HotkeyCapture",
            "cancel_hotkey_capture",
            "esc",
            "SettingsNav",
            vec![],
        ),
        edge("HotkeyCapture", "deactivate", "blur", "Inactive", vec![]),
    ];

    GraphSpec {
        subgraph: SubgraphId::G2FocusOverlay,
        title: "G2：浮层、焦点与键盘路由仲裁图".into(),
        initial_node: "Inactive".into(),
        nodes,
        edges,
    }
}

/// `G3`：IME 强切英文与预编辑/僵尸提交防线图。
#[must_use]
pub fn g3_ime_lifecycle_spec() -> GraphSpec {
    use StoreAccess as A;
    use StoreId as S;

    let nodes = vec![
        NodeSpec {
            id: "Restored".into(),
            label: "原输入法态".into(),
            user_visible_state: "面板隐藏，用户原系统输入源完整恢复".into(),
            allowed_actions: vec!["wake_force_english".into(), "wake_keep_ime".into()],
            allowed_stores: vec![
                op(A::Read, S::S2Settings),
                op(A::AsyncCommit, S::S6HostSystem),
            ],
            forbidden_stores: vec![op(A::Write, S::S1Session)],
            on_exit: "save_previous_input_source_if_forced".into(),
            blocks_search_input: true,
            blocks_settings_write: true,
        },
        NodeSpec {
            id: "ForcedEnglish".into(),
            label: "强切英文态".into(),
            user_visible_state: "唤起时切至 ASCII 英文源，保留恢复句柄，不抢回用户手动切换".into(),
            allowed_actions: vec![
                "user_switch_ime".into(),
                "ime_preedit".into(),
                "hide_restore".into(),
            ],
            allowed_stores: vec![
                op(A::Read, S::S1Session),
                op(A::AsyncCommit, S::S6HostSystem),
            ],
            forbidden_stores: vec![op(A::Write, S::S2Settings)],
            on_exit: "restore_saved_ime_on_hide".into(),
            blocks_search_input: false,
            blocks_settings_write: true,
        },
        NodeSpec {
            id: "UserSwitchedIme".into(),
            label: "用户手动切回中文态".into(),
            user_visible_state: "本次会话尊重用户手动切换，不再强切回英文".into(),
            allowed_actions: vec!["ime_preedit".into(), "hide_restore".into()],
            allowed_stores: vec![
                op(A::Read, S::S1Session),
                op(A::AsyncCommit, S::S6HostSystem),
            ],
            forbidden_stores: vec![op(A::Write, S::S2Settings)],
            on_exit: "restore_saved_ime_on_hide".into(),
            blocks_search_input: false,
            blocks_settings_write: true,
        },
        NodeSpec {
            id: "ImeComposing".into(),
            label: "IME 组合输入态".into(),
            user_visible_state: "存在未提交预编辑串，Esc 优先取消组合而不直接隐藏窗口".into(),
            allowed_actions: vec![
                "ime_preedit_update".into(),
                "ime_commit".into(),
                "ime_cancel_or_blur".into(),
            ],
            allowed_stores: vec![op(A::Read, S::S1Session), op(A::Write, S::S1Session)],
            forbidden_stores: vec![op(A::Write, S::S2Settings)],
            on_exit: "clear_preedit_buffer".into(),
            blocks_search_input: false,
            blocks_settings_write: true,
        },
        NodeSpec {
            id: "ImeCancelledDrain".into(),
            label: "僵尸提交吞噬态".into(),
            user_visible_state: "内部已取消组合，丢弃平台滞后 Ime::Commit 防止污染输入框".into(),
            allowed_actions: vec![
                "consume_stale_commit".into(),
                "next_clean_input".into(),
                "hide_restore".into(),
            ],
            allowed_stores: vec![op(A::AsyncCommit, S::S6HostSystem)],
            forbidden_stores: vec![op(A::Write, S::S1Session), op(A::Write, S::S2Settings)],
            on_exit: "clear_drain_flag".into(),
            blocks_search_input: true,
            blocks_settings_write: true,
        },
    ];

    let edges = vec![
        edge(
            "Restored",
            "wake_force_english",
            "force_english==true",
            "ForcedEnglish",
            vec![
                op(A::Read, S::S2Settings),
                op(A::AsyncCommit, S::S6HostSystem),
            ],
        ),
        edge(
            "Restored",
            "wake_keep_ime",
            "force_english==false",
            "UserSwitchedIme",
            vec![op(A::Read, S::S2Settings)],
        ),
        edge(
            "ForcedEnglish",
            "user_switch_ime",
            "manual_ime_toggle",
            "UserSwitchedIme",
            vec![],
        ),
        edge(
            "ForcedEnglish",
            "ime_preedit",
            "non_empty",
            "ImeComposing",
            vec![],
        ),
        edge(
            "ForcedEnglish",
            "hide_restore",
            "HideLauncher",
            "Restored",
            vec![op(A::AsyncCommit, S::S6HostSystem)],
        ),
        edge(
            "UserSwitchedIme",
            "ime_preedit",
            "non_empty",
            "ImeComposing",
            vec![],
        ),
        edge(
            "UserSwitchedIme",
            "hide_restore",
            "HideLauncher",
            "Restored",
            vec![op(A::AsyncCommit, S::S6HostSystem)],
        ),
        edge(
            "ImeComposing",
            "ime_preedit_update",
            "non_empty",
            "ImeComposing",
            vec![],
        ),
        edge(
            "ImeComposing",
            "ime_commit",
            "normal_commit",
            "UserSwitchedIme",
            vec![op(A::Write, S::S1Session)],
        ),
        edge(
            "ImeComposing",
            "ime_cancel_or_blur",
            "esc_or_switch_or_blur",
            "ImeCancelledDrain",
            vec![],
        ),
        edge(
            "ImeCancelledDrain",
            "consume_stale_commit",
            "drop_zombie_commit",
            "UserSwitchedIme",
            vec![],
        ),
        edge(
            "ImeCancelledDrain",
            "next_clean_input",
            "clean_key_or_preedit",
            "UserSwitchedIme",
            vec![],
        ),
        edge(
            "ImeCancelledDrain",
            "hide_restore",
            "HideLauncher",
            "Restored",
            vec![op(A::AsyncCommit, S::S6HostSystem)],
        ),
    ];

    GraphSpec {
        subgraph: SubgraphId::G3ImeLifecycle,
        title: "G3：IME 强切英文与僵尸提交防线图".into(),
        initial_node: "Restored".into(),
        nodes,
        edges,
    }
}

/// `G4`：剪贴板捕获、去重、落盘与内存回收图。
#[must_use]
pub fn g4_clipboard_memory_spec() -> GraphSpec {
    use StoreAccess as A;
    use StoreId as S;

    let nodes = vec![
        NodeSpec {
            id: "Idle".into(),
            label: "剪贴板待命态".into(),
            user_visible_state: "零轮询，等待系统 changeCount 通知".into(),
            allowed_actions: vec!["clipboard_changed".into(), "trim_memory".into()],
            allowed_stores: vec![op(A::Read, S::S4Clipboard)],
            forbidden_stores: vec![op(A::Write, S::S1Session), op(A::Write, S::S2Settings)],
            on_exit: "none".into(),
            blocks_search_input: true,
            blocks_settings_write: true,
        },
        NodeSpec {
            id: "ChangeDetected".into(),
            label: "变更检测与隐私门控".into(),
            user_visible_state: "检查 changeCount 与 ConcealedType/TransientType 隐私标记".into(),
            allowed_actions: vec!["skip_private_or_same".into(), "begin_capture".into()],
            allowed_stores: vec![op(A::Read, S::S4Clipboard)],
            forbidden_stores: vec![op(A::Write, S::S1Session), op(A::Write, S::S2Settings)],
            on_exit: "none".into(),
            blocks_search_input: true,
            blocks_settings_write: true,
        },
        NodeSpec {
            id: "Capturing".into(),
            label: "单工捕获与去重落库".into(),
            user_visible_state: "单工后台线程执行 SHA-256 去重、过期清理与 >=256KiB 落盘".into(),
            allowed_actions: vec![
                "commit_small_or_text".into(),
                "spawn_thumb_helper".into(),
                "capture_failed".into(),
            ],
            allowed_stores: vec![
                op(A::Read, S::S4Clipboard),
                op(A::Write, S::S4Clipboard),
                op(A::Delete, S::S4Clipboard),
            ],
            forbidden_stores: vec![op(A::Write, S::S1Session), op(A::Write, S::S2Settings)],
            on_exit: "cleanup_orphan_temp_files".into(),
            blocks_search_input: true,
            blocks_settings_write: true,
        },
        NodeSpec {
            id: "ThumbSubprocess".into(),
            label: "短命缩略图子进程".into(),
            user_visible_state: ">1M px 大图在独立子进程解码缩略图后立即退出归还内存".into(),
            allowed_actions: vec!["thumb_done".into(), "thumb_timeout_or_error".into()],
            allowed_stores: vec![
                op(A::Write, S::S4Clipboard),
                op(A::AsyncCommit, S::S6HostSystem),
            ],
            forbidden_stores: vec![op(A::Write, S::S1Session), op(A::Write, S::S2Settings)],
            on_exit: "reap_helper_child_process".into(),
            blocks_search_input: true,
            blocks_settings_write: true,
        },
        NodeSpec {
            id: "Trimmed".into(),
            label: "内存已回收态".into(),
            user_visible_state: "已清空 32 槽位缩略图 LRU 与 SQLite 页缓存".into(),
            allowed_actions: vec!["resume_idle".into(), "clipboard_changed".into()],
            allowed_stores: vec![op(A::Read, S::S4Clipboard)],
            forbidden_stores: vec![op(A::Write, S::S1Session), op(A::Write, S::S2Settings)],
            on_exit: "none".into(),
            blocks_search_input: true,
            blocks_settings_write: true,
        },
    ];

    let edges = vec![
        edge(
            "Idle",
            "clipboard_changed",
            "on_clipboard_change",
            "ChangeDetected",
            vec![],
        ),
        edge(
            "Idle",
            "trim_memory",
            "hide_or_rest_or_mem_warn",
            "Trimmed",
            vec![],
        ),
        edge(
            "ChangeDetected",
            "skip_private_or_same",
            "concealed_or_unchanged",
            "Idle",
            vec![],
        ),
        edge(
            "ChangeDetected",
            "begin_capture",
            "public_payload",
            "Capturing",
            vec![],
        ),
        edge(
            "Capturing",
            "commit_small_or_text",
            "dedup_and_prune",
            "Idle",
            vec![op(A::Write, S::S4Clipboard), op(A::Delete, S::S4Clipboard)],
        ),
        edge(
            "Capturing",
            "spawn_thumb_helper",
            "image_gt_1m_px",
            "ThumbSubprocess",
            vec![op(A::Write, S::S4Clipboard)],
        ),
        edge(
            "Capturing",
            "capture_failed",
            "io_or_decode_err",
            "Idle",
            vec![],
        ),
        edge(
            "ThumbSubprocess",
            "thumb_done",
            "exit_0",
            "Idle",
            vec![
                op(A::Write, S::S4Clipboard),
                op(A::AsyncCommit, S::S6HostSystem),
            ],
        ),
        edge(
            "ThumbSubprocess",
            "thumb_timeout_or_error",
            "fallback_dims_only",
            "Idle",
            vec![op(A::AsyncCommit, S::S6HostSystem)],
        ),
        edge(
            "Trimmed",
            "resume_idle",
            "next_query_demand",
            "Idle",
            vec![op(A::Read, S::S4Clipboard)],
        ),
        edge(
            "Trimmed",
            "clipboard_changed",
            "on_clipboard_change",
            "ChangeDetected",
            vec![],
        ),
    ];

    GraphSpec {
        subgraph: SubgraphId::G4ClipboardMemory,
        title: "G4：剪贴板捕获、去重、落盘与内存回收图".into(),
        initial_node: "Idle".into(),
        nodes,
        edges,
    }
}

/// `G5`：零常驻 L0 扩展与异步票据防陈旧图。
#[must_use]
pub fn g5_ext_async_tickets_spec() -> GraphSpec {
    use StoreAccess as A;
    use StoreId as S;

    let nodes = vec![
        NodeSpec {
            id: "Dormant".into(),
            label: "零常驻休眠态".into(),
            user_visible_state: "0 后台线程 / 0 常驻进程；仅在查询时比对 TOML mtime".into(),
            allowed_actions: vec!["dispatch_query".into(), "dispatch_activate".into()],
            allowed_stores: vec![op(A::Read, S::S1Session)],
            forbidden_stores: vec![op(A::Write, S::S2Settings)],
            on_exit: "none".into(),
            blocks_search_input: true,
            blocks_settings_write: true,
        },
        NodeSpec {
            id: "QueryPending".into(),
            label: "票据在途查询态".into(),
            user_visible_state: "携带 (SessionId, Epoch, Generation) 票据异步检索，防频闪".into(),
            allowed_actions: vec!["commit_fresh_query".into(), "discard_stale_ticket".into()],
            allowed_stores: vec![op(A::Read, S::S1Session), op(A::Write, S::S1Session)],
            forbidden_stores: vec![op(A::Write, S::S2Settings)],
            on_exit: "clear_results_pending".into(),
            blocks_search_input: false,
            blocks_settings_write: true,
        },
        NodeSpec {
            id: "Activating".into(),
            label: "受限动作执行态".into(),
            user_visible_state:
                "执行 URL / Snippet / argv-only 有界超时脚本（activation_in_flight=true）".into(),
            allowed_actions: vec![
                "activation_ok".into(),
                "activation_stale".into(),
                "script_timeout".into(),
            ],
            allowed_stores: vec![
                op(A::Read, S::S1Session),
                op(A::Write, S::S3Usage),
                op(A::AsyncCommit, S::S6HostSystem),
            ],
            forbidden_stores: vec![op(A::Write, S::S2Settings)],
            on_exit: "reset_activation_in_flight".into(),
            blocks_search_input: true,
            blocks_settings_write: true,
        },
        NodeSpec {
            id: "StaleDiscarded".into(),
            label: "陈旧票据丢弃态".into(),
            user_visible_state: "旧 SessionId/Epoch/Generation 结果被静默丢弃，不污染当前视图"
                .into(),
            allowed_actions: vec!["return_dormant".into()],
            allowed_stores: vec![],
            forbidden_stores: vec![op(A::Write, S::S1Session), op(A::Write, S::S2Settings)],
            on_exit: "none".into(),
            blocks_search_input: true,
            blocks_settings_write: true,
        },
        NodeSpec {
            id: "ScriptTimedOut".into(),
            label: "脚本超时回收态".into(),
            user_visible_state: "超限 L0 脚本已 kill 回收，返回可读错误并保持窗口可用".into(),
            allowed_actions: vec!["return_dormant".into()],
            allowed_stores: vec![op(A::AsyncCommit, S::S6HostSystem)],
            forbidden_stores: vec![op(A::Write, S::S2Settings)],
            on_exit: "reap_script_process".into(),
            blocks_search_input: true,
            blocks_settings_write: true,
        },
    ];

    let edges = vec![
        edge(
            "Dormant",
            "dispatch_query",
            "active_session",
            "QueryPending",
            vec![op(A::Read, S::S1Session)],
        ),
        edge(
            "Dormant",
            "dispatch_activate",
            "!activation_in_flight",
            "Activating",
            vec![op(A::Read, S::S1Session)],
        ),
        edge(
            "QueryPending",
            "commit_fresh_query",
            "ticket_matches_4tuple",
            "Dormant",
            vec![op(A::Write, S::S1Session)],
        ),
        edge(
            "QueryPending",
            "discard_stale_ticket",
            "ticket_mismatch",
            "StaleDiscarded",
            vec![],
        ),
        edge(
            "Activating",
            "activation_ok",
            "completed",
            "Dormant",
            vec![
                op(A::Write, S::S3Usage),
                op(A::AsyncCommit, S::S6HostSystem),
            ],
        ),
        edge(
            "Activating",
            "activation_stale",
            "session_or_epoch_changed",
            "StaleDiscarded",
            vec![op(A::Write, S::S3Usage)],
        ),
        edge(
            "Activating",
            "script_timeout",
            "elapsed>timeout_ms",
            "ScriptTimedOut",
            vec![op(A::AsyncCommit, S::S6HostSystem)],
        ),
        edge(
            "StaleDiscarded",
            "return_dormant",
            "immediate",
            "Dormant",
            vec![],
        ),
        edge(
            "ScriptTimedOut",
            "return_dormant",
            "error_surfaced",
            "Dormant",
            vec![],
        ),
    ];

    GraphSpec {
        subgraph: SubgraphId::G5ExtAsyncTickets,
        title: "G5：零常驻 L0 扩展与异步票据防陈旧图".into(),
        initial_node: "Dormant".into(),
        nodes,
        edges,
    }
}
