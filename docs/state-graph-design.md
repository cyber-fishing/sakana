# Sakana 强连通状态节点图与五层测试体系规范（G1–G5 & S1–S6）

> 权威实现：`crates/sakana-core/src/state_graph/`（零 UI 依赖，Tarjan SCC 校验器 + 运行时访问范围门控 + 有界 `TransitionTrace` 轨迹环 + `G1 × G2 × G3 × G4 × G5` 耦合积图预言机 + `CoverageGuidedScheduler` + `ddmin` 收缩器）  
> 诊断命令：`sakana --verify-state-graph` / `sakana --state-graph-mermaid`

本文把 Sakana 的可见界面、模态边界、键盘浮层仲裁、IME 强切英文与僵尸提交防线、剪贴板内存回收、零常驻 L0 扩展及数据真源访问范围（`S1`–`S6`）收敛为**可编译验证、运行时强制放行并留痕、与文档零漂移同步**的单一真相。

---

## 1. 核心契约：节点四要素、强连通红线与访问范围限制

### 1.1 节点四要素（`NodeSpec`）

1. **呈现状态（User-Visible State）**：当前展示给用户的精确界面与模态（如 `Hidden`、`SearchClipboard`、`ActionMenuOverlay`、`HotkeyCapture`、`ImeCancelledDrain`）。
2. **白名单操作（Allowed Actions）**：默认全拒；边上未列入 `from.allowed_actions` 的动作在静态校验期直接报错，在运行期由状态机门控拒绝并记录 `DENIED`。
3. **有向边与退出清理（Edges & On-Exit）**：离开任何节点必须执行 `on_exit` 清理不变量（如离开 `ActionMenuOverlay` 清空动作菜单、离开 `Settings` 清空热键录制与行内编辑缓冲、进入 `Hidden` 立即恢复原输入法并清空纹理与缩略图缓存）。
4. **状态机限制的数据访问范围（`allowed_stores` / `forbidden_stores`）**：每条边必须声明对 `S1`–`S6` 的操作集合，不允许跨模态、跨浮层旁路写入。

### 1.2 强连通分量红线（Tarjan `SCC == 1`）

全部 5 张子图（`G1`–`G5`）必须满足 `compute_sccs(spec).len() == 1` 且 BFS 有界回源（所有节点均可在 ≤ 4 步内回到静止初始态），在数学结构上消灭死锁模态、卡死的 `HotkeyCapture`、无法恢复的原输入法与孤儿在途票据。

### 1.3 6 个数据真源（`S1`–`S6`）状态机访问范围矩阵

| 代号 | 数据真源 | 唯一所有者 | 允许写入的活跃节点 | 明确禁止写入的节点 |
| --- | --- | --- | --- | --- |
| `S1` | 搜索会话内存态（`SessionState`） | `sakana-core` | `SearchApp` / `SearchClipboard` / `SearchFavorites` / `SearchExt` 且 `G2 == SearchInput` | `Hidden`、`Settings`、`ActionMenuOverlay`、`InlinePromptOverlay`、`ImeCancelledDrain` |
| `S2` | 设置真源（`settings.tsv`、热键、触发词） | `sakana-core::SettingsHost` | UI 侧仅限 `G1 == Settings`（`SettingsNav` / `SettingsTextEdit` / `HotkeyCapture`） | `Hidden`、全部 `Search*`、`ActionMenuOverlay`、`InlinePromptOverlay` |
| `S3` | 使用频率与近期排序（`usage.tsv`） | `sakana-core::UsageStore` | 仅限确认激活结果边 | `Hidden`、`Settings` |
| `S4` | 长时间多模态剪贴板库（`clipboard.sqlite` + 媒体文件） | `sakana-module-clipboard` | 后台 `G4::Capturing` / `ThumbSubprocess`；用户侧仅限 `G1 == SearchClipboard` | `SearchApp`、`SearchFavorites`、`SearchExt`、`Settings` |
| `S5` | 统一收藏夹（`favorites/*.toml` + 浏览器书签） | `sakana-util-common` / `sakana-module-favorites` | 仅限 `SearchClipboard`（置顶同步）与 `SearchFavorites`（管理）；浏览器书签严格只读 | `SearchApp`、`SearchExt`、`Settings` |
| `S6` | 外部宿主边界（IME、Pasteboard、Cmd+V、`open`、L0 脚本） | `sakana-macos` / `sakana-module-ext` | 仅在对应授权边触发；Cmd+V 必在 `HideLauncher` 后；L0 脚本严格 argv-only + 超时回收 | 无门控直调、Shell 拼接 |

---

## 2. 五张正交强连通子图（自动生成，零漂移门禁）

> 下方 `G1`–`G5` 图谱由 `crates/sakana-core/src/state_graph/catalog.rs` 直接渲染，受 `l1_design_doc_mermaid_diagrams_have_zero_drift` 逐字节门禁保护。

### 2.1 G1：启动器表面与模态数据域边界图

<!-- BEGIN GENERATED: G1 -->
```mermaid
flowchart TD
    Hidden["Hidden (隐藏休眠态)\n状态: 无可见窗口，0 活跃会话，已清理纹理与缩略图缓存\n数据: read:S2"]
    SearchApp["SearchApp (应用搜索模态)\n状态: 默认应用搜索，空输入时可展示 WakeWidget 槽位\n数据: read:S1, write:S1, read:S2, read:S3, write:S3, async:S6"]
    SearchClipboard["SearchClipboard (剪贴板模态 (c/cb))\n状态: 多模态剪贴板列表 + 右侧文本/图片/文件分栏预览\n数据: read:S1, write:S1, read:S2, read:S3, write:S3, read:S4, write:S4, delete:S4, write:S5, delete:S5, async:S6"]
    SearchFavorites["SearchFavorites (统一收藏夹模态 (f/b))\n状态: 置顶剪贴板 + 自定义收藏 + 浏览器书签统一视图\n数据: read:S1, write:S1, read:S2, read:S3, write:S3, read:S5, write:S5, delete:S5, async:S6"]
    SearchExt["SearchExt (L0 扩展模态 (x))\n状态: 零常驻 TOML 扩展命令（URL/Snippet/受限脚本）\n数据: read:S1, write:S1, read:S2, read:S3, write:S3, async:S6"]
    Settings["Settings (设置表面)\n状态: 独立设置页，已退出搜索会话，仅允许修改设置真源\n数据: read:S2, write:S2, async:S6"]
    Hidden -->|"open_session [!dnd_fullscreen] / read:S2"| SearchApp
    Hidden -->|"open_with_clipboard [tray_or_prefix] / read:S2"| SearchClipboard
    Hidden -->|"open_with_favorites [tray_or_prefix] / read:S2"| SearchFavorites
    Hidden -->|"open_with_ext [prefix_x] / read:S2"| SearchExt
    Hidden -->|"open_settings [tray_or_cmd_comma] / read:S2"| Settings
    SearchApp -->|"edit_query [G2==SearchInput] / write:S1"| SearchApp
    SearchApp -->|"activate_app [has_selection] / write:S3, async:S6"| Hidden
    SearchApp -->|"switch_clipboard [prefix_c_or_cb] / write:S1"| SearchClipboard
    SearchApp -->|"switch_favorites [prefix_f_or_b] / write:S1"| SearchFavorites
    SearchApp -->|"switch_ext [prefix_x] / write:S1"| SearchExt
    SearchApp -->|"open_settings [cmd_comma] / read:S2"| Settings
    SearchApp -->|"close_or_blur [esc_or_focus_lost]"| Hidden
    SearchClipboard -->|"edit_query [G2==SearchInput] / write:S1, read:S4"| SearchClipboard
    SearchClipboard -->|"paste_or_copy [HideBeforePaste] / write:S3, async:S6"| Hidden
    SearchClipboard -->|"toggle_pin_favorite [keep_open_refresh] / write:S4, write:S5"| SearchClipboard
    SearchClipboard -->|"delete_clip_item [keep_open_refresh] / delete:S4, delete:S5"| SearchClipboard
    SearchClipboard -->|"switch_app [clear_prefix] / write:S1"| SearchApp
    SearchClipboard -->|"switch_favorites [prefix_f_or_b] / write:S1"| SearchFavorites
    SearchClipboard -->|"switch_ext [prefix_x] / write:S1"| SearchExt
    SearchClipboard -->|"open_settings [cmd_comma] / read:S2"| Settings
    SearchClipboard -->|"close_or_blur [esc_or_focus_lost]"| Hidden
    SearchFavorites -->|"edit_query [G2==SearchInput] / write:S1, read:S5"| SearchFavorites
    SearchFavorites -->|"activate_favorite [has_selection] / write:S3, async:S6"| Hidden
    SearchFavorites -->|"remove_pinned [keep_open_refresh] / delete:S5"| SearchFavorites
    SearchFavorites -->|"switch_app [clear_prefix] / write:S1"| SearchApp
    SearchFavorites -->|"switch_clipboard [prefix_c_or_cb] / write:S1"| SearchClipboard
    SearchFavorites -->|"switch_ext [prefix_x] / write:S1"| SearchExt
    SearchFavorites -->|"open_settings [cmd_comma] / read:S2"| Settings
    SearchFavorites -->|"close_or_blur [esc_or_focus_lost]"| Hidden
    SearchExt -->|"edit_query [G2==SearchInput] / write:S1"| SearchExt
    SearchExt -->|"invoke_ext [argv_only_bounded] / write:S3, async:S6"| Hidden
    SearchExt -->|"switch_app [clear_prefix] / write:S1"| SearchApp
    SearchExt -->|"switch_clipboard [prefix_c_or_cb] / write:S1"| SearchClipboard
    SearchExt -->|"switch_favorites [prefix_f_or_b] / write:S1"| SearchFavorites
    SearchExt -->|"open_settings [cmd_comma] / read:S2"| Settings
    SearchExt -->|"close_or_blur [esc_or_focus_lost]"| Hidden
    Settings -->|"apply_setting [G2!=HotkeyCapture_or_valid] / write:S2"| Settings
    Settings -->|"open_setting_path [path_row] / async:S6"| Settings
    Settings -->|"open_with_clipboard [tray_shortcut] / read:S2"| SearchClipboard
    Settings -->|"open_with_favorites [tray_shortcut] / read:S2"| SearchFavorites
    Settings -->|"dismiss_settings [esc_or_hotkey_or_blur]"| Hidden
```
<!-- END GENERATED: G1 -->

### 2.2 G2：浮层、焦点与键盘路由仲裁图

<!-- BEGIN GENERATED: G2 -->
```mermaid
flowchart TD
    Inactive["Inactive (窗口未聚焦)\n状态: 面板隐藏，不接收窗口内键盘与指针事件\n数据: none"]
    SearchInput["SearchInput (搜索输入聚焦)\n状态: 搜索框聚焦，允许打字/上下选行/Enter/Tab/Esc/Cmd+,\n数据: read:S1, write:S1"]
    ActionMenuOverlay["ActionMenuOverlay (动作菜单模态浮层)\n状态: 阻断搜索输入与背景列表点击，仅允许菜单上下/Enter/Esc/Tab\n数据: read:S1, async:S6"]
    InlinePromptOverlay["InlinePromptOverlay (行内单行输入浮层)\n状态: 阻断搜索输入与背景列表点击，聚焦协议级单行输入框，仅允许编辑/Enter提交/Esc取消\n数据: read:S1, write:S4, write:S5, async:S6"]
    SettingsNav["SettingsNav (设置列表导航)\n状态: 设置页列表聚焦，允许 Up/Down/Enter/Left/Right/Esc\n数据: read:S2, write:S2"]
    SettingsTextEdit["SettingsTextEdit (设置行内文本编辑)\n状态: 行内输入框聚焦，阻断列表上下导航，仅允许输入/Enter提交/Esc取消\n数据: read:S2, write:S2"]
    HotkeyCapture["HotkeyCapture (全局热键录制态)\n状态: 捕获下一组带修饰键热键，阻断所有常规输入与导航\n数据: read:S2, write:S2"]
    Inactive -->|"focus_search [G1 in Search*]"| SearchInput
    Inactive -->|"focus_settings [G1==Settings]"| SettingsNav
    SearchInput -->|"type_or_nav / write:S1"| SearchInput
    SearchInput -->|"open_action_menu [has_actions] / read:S1"| ActionMenuOverlay
    SearchInput -->|"open_inline_prompt [prompt_outcome] / read:S1"| InlinePromptOverlay
    SearchInput -->|"open_settings [cmd_comma]"| SettingsNav
    SearchInput -->|"deactivate [hide_or_blur]"| Inactive
    ActionMenuOverlay -->|"menu_nav / read:S1"| ActionMenuOverlay
    ActionMenuOverlay -->|"menu_activate [keep_open] / async:S6"| SearchInput
    ActionMenuOverlay -->|"menu_activate [close_session] / async:S6"| Inactive
    ActionMenuOverlay -->|"menu_activate [open_prompt] / read:S1"| InlinePromptOverlay
    ActionMenuOverlay -->|"menu_close [esc_or_tab]"| SearchInput
    ActionMenuOverlay -->|"open_settings [cmd_comma]"| SettingsNav
    ActionMenuOverlay -->|"deactivate [hide_or_blur]"| Inactive
    InlinePromptOverlay -->|"prompt_edit"| InlinePromptOverlay
    InlinePromptOverlay -->|"prompt_submit [keep_open_refresh] / write:S4, write:S5"| SearchInput
    InlinePromptOverlay -->|"prompt_submit [close_session] / async:S6"| Inactive
    InlinePromptOverlay -->|"prompt_cancel [esc]"| SearchInput
    InlinePromptOverlay -->|"open_settings [cmd_comma]"| SettingsNav
    InlinePromptOverlay -->|"deactivate [hide_or_blur]"| Inactive
    SettingsNav -->|"settings_nav_or_toggle / write:S2"| SettingsNav
    SettingsNav -->|"begin_inline_edit [string_or_int_row] / read:S2"| SettingsTextEdit
    SettingsNav -->|"begin_hotkey_capture [hotkey_row] / read:S2"| HotkeyCapture
    SettingsNav -->|"switch_to_search [tray_open_with_input]"| SearchInput
    SettingsNav -->|"deactivate [esc_or_blur]"| Inactive
    SettingsTextEdit -->|"edit_chars"| SettingsTextEdit
    SettingsTextEdit -->|"commit_inline_edit [enter] / write:S2"| SettingsNav
    SettingsTextEdit -->|"cancel_inline_edit [esc]"| SettingsNav
    SettingsTextEdit -->|"deactivate [blur_or_hotkey]"| Inactive
    HotkeyCapture -->|"commit_hotkey [has_modifier] / write:S2"| SettingsNav
    HotkeyCapture -->|"cancel_hotkey_capture [esc]"| SettingsNav
    HotkeyCapture -->|"deactivate [blur]"| Inactive
```
<!-- END GENERATED: G2 -->

### 2.3 G3：IME 强切英文与僵尸提交防线图

<!-- BEGIN GENERATED: G3 -->
```mermaid
flowchart TD
    Restored["Restored (原输入法态)\n状态: 面板隐藏，用户原系统输入源完整恢复\n数据: read:S2, async:S6"]
    ForcedEnglish["ForcedEnglish (强切英文态)\n状态: 唤起时切至 ASCII 英文源，保留恢复句柄，不抢回用户手动切换\n数据: read:S1, async:S6"]
    UserSwitchedIme["UserSwitchedIme (用户手动切回中文态)\n状态: 本次会话尊重用户手动切换，不再强切回英文\n数据: read:S1, async:S6"]
    ImeComposing["ImeComposing (IME 组合输入态)\n状态: 存在未提交预编辑串，Esc 优先取消组合而不直接隐藏窗口\n数据: read:S1, write:S1"]
    ImeCancelledDrain["ImeCancelledDrain (僵尸提交吞噬态)\n状态: 内部已取消组合，丢弃平台滞后 Ime::Commit 防止污染输入框\n数据: async:S6"]
    Restored -->|"wake_force_english [force_english==true] / read:S2, async:S6"| ForcedEnglish
    Restored -->|"wake_keep_ime [force_english==false] / read:S2"| UserSwitchedIme
    ForcedEnglish -->|"user_switch_ime [manual_ime_toggle]"| UserSwitchedIme
    ForcedEnglish -->|"ime_preedit [non_empty]"| ImeComposing
    ForcedEnglish -->|"hide_restore [HideLauncher] / async:S6"| Restored
    UserSwitchedIme -->|"ime_preedit [non_empty]"| ImeComposing
    UserSwitchedIme -->|"hide_restore [HideLauncher] / async:S6"| Restored
    ImeComposing -->|"ime_preedit_update [non_empty]"| ImeComposing
    ImeComposing -->|"ime_commit [normal_commit] / write:S1"| UserSwitchedIme
    ImeComposing -->|"ime_cancel_or_blur [esc_or_switch_or_blur]"| ImeCancelledDrain
    ImeCancelledDrain -->|"consume_stale_commit [drop_zombie_commit]"| UserSwitchedIme
    ImeCancelledDrain -->|"next_clean_input [clean_key_or_preedit]"| UserSwitchedIme
    ImeCancelledDrain -->|"hide_restore [HideLauncher] / async:S6"| Restored
```
<!-- END GENERATED: G3 -->

### 2.4 G4：剪贴板捕获、去重、落盘与内存回收图

<!-- BEGIN GENERATED: G4 -->
```mermaid
flowchart TD
    Idle["Idle (剪贴板待命态)\n状态: 零轮询，等待系统 changeCount 通知\n数据: read:S4"]
    ChangeDetected["ChangeDetected (变更检测与隐私门控)\n状态: 检查 changeCount 与 ConcealedType/TransientType 隐私标记\n数据: read:S4"]
    Capturing["Capturing (单工捕获与去重落库)\n状态: 单工后台线程执行 SHA-256 去重、过期清理与 >=256KiB 落盘\n数据: read:S4, write:S4, delete:S4"]
    ThumbSubprocess["ThumbSubprocess (短命缩略图子进程)\n状态: >1M px 大图在独立子进程解码缩略图后立即退出归还内存\n数据: write:S4, async:S6"]
    Trimmed["Trimmed (内存已回收态)\n状态: 已清空 32 槽位缩略图 LRU 与 SQLite 页缓存\n数据: read:S4"]
    Idle -->|"clipboard_changed [on_clipboard_change]"| ChangeDetected
    Idle -->|"trim_memory [hide_or_rest_or_mem_warn]"| Trimmed
    ChangeDetected -->|"skip_private_or_same [concealed_or_unchanged]"| Idle
    ChangeDetected -->|"begin_capture [public_payload]"| Capturing
    Capturing -->|"commit_small_or_text [dedup_and_prune] / write:S4, delete:S4"| Idle
    Capturing -->|"spawn_thumb_helper [image_gt_1m_px] / write:S4"| ThumbSubprocess
    Capturing -->|"capture_failed [io_or_decode_err]"| Idle
    ThumbSubprocess -->|"thumb_done [exit_0] / write:S4, async:S6"| Idle
    ThumbSubprocess -->|"thumb_timeout_or_error [fallback_dims_only] / async:S6"| Idle
    Trimmed -->|"resume_idle [next_query_demand] / read:S4"| Idle
    Trimmed -->|"clipboard_changed [on_clipboard_change]"| ChangeDetected
```
<!-- END GENERATED: G4 -->

### 2.5 G5：零常驻 L0 扩展与异步票据防陈旧图

<!-- BEGIN GENERATED: G5 -->
```mermaid
flowchart TD
    Dormant["Dormant (零常驻休眠态)\n状态: 0 后台线程 / 0 常驻进程；仅在查询时比对 TOML mtime\n数据: read:S1"]
    QueryPending["QueryPending (票据在途查询态)\n状态: 携带 (SessionId, Epoch, Generation) 票据异步检索，防频闪\n数据: read:S1, write:S1"]
    Activating["Activating (受限动作执行态)\n状态: 执行 URL / Snippet / argv-only 有界超时脚本（activation_in_flight=true）\n数据: read:S1, write:S3, async:S6"]
    StaleDiscarded["StaleDiscarded (陈旧票据丢弃态)\n状态: 旧 SessionId/Epoch/Generation 结果被静默丢弃，不污染当前视图\n数据: none"]
    ScriptTimedOut["ScriptTimedOut (脚本超时回收态)\n状态: 超限 L0 脚本已 kill 回收，返回可读错误并保持窗口可用\n数据: async:S6"]
    Dormant -->|"dispatch_query [active_session] / read:S1"| QueryPending
    Dormant -->|"dispatch_activate [!activation_in_flight] / read:S1"| Activating
    QueryPending -->|"commit_fresh_query [ticket_matches_4tuple] / write:S1"| Dormant
    QueryPending -->|"discard_stale_ticket [ticket_mismatch]"| StaleDiscarded
    Activating -->|"activation_ok [completed] / write:S3, async:S6"| Dormant
    Activating -->|"activation_stale [session_or_epoch_changed] / write:S3"| StaleDiscarded
    Activating -->|"script_timeout [elapsed>timeout_ms] / async:S6"| ScriptTimedOut
    StaleDiscarded -->|"return_dormant [immediate]"| Dormant
    ScriptTimedOut -->|"return_dormant [error_surfaced]"| Dormant
```
<!-- END GENERATED: G5 -->

---

## 3. 五层状态图与聪明猴子测试体系（L1–L5）

| 层级 | 位置 | 核心机制 |
| --- | --- | --- |
| **L1 静态图代数与访问范围门禁** | `sakana-core::state_graph::tests`、`sakana --verify-state-graph` | Tarjan `SCC == 1`、BFS 有界回源、`S1`–`S6` 存储访问矩阵、Mermaid 文档零漂移 |
| **L2 纯 Sans-IO 耦合积图模型检验** | `sakana-core::state_graph::product_tests` | `G1 × G2 × G3 × G4 × G5` 4 种子 × 5,000 步（20,000 步）覆盖率引导漫步 + 6 条跨图守恒律 + 有界全局回源证明 + `ddmin` 最小复现收缩 |
| **L3 全栈锁步预言机 (`ShadowModel`)** | `crates/sakana-ui/tests/smart_monkey.rs` | 驱动真实 `Core` + 真实 `AppModule`/`ClipboardModule`(SQLite+PNG)/`FavoritesModule`(TOML+书签)/`ExtModule` + 真实 Rune 无头 `Runtime<LauncherState>`，每步与 `ShadowModel` 逐字段对齐 |
| **L4 覆盖率引导聪明猴子 + 故障/损坏/乱序注入** | `crates/sakana-ui/tests/smart_monkey.rs`、`sakana-macos`/`sakana-module-*` 对抗单测 | 用 `CoverageGuidedScheduler` 主动压入深层复合态；注入越权操作探针、乱序异步票据、僵尸 IME 提交、损坏 TOML/JSON/plist/icns、重复剪贴板风暴、内存告警与全量冷重启恢复；任意失败自动 `ddmin` 收缩输出最小复现序列 |
| **L5 Rune 渲染、无障碍与缓存健康审计** | `assert_live_invariants` | 漫步期间持续检查：零 panic、所有元素可见矩形有限非负、元素 `key` 全局唯一、无障碍 `Dialog` 角色与 `ActionMenuOverlay` 严格等价、`PixelCache <= 96` 且隐藏后归零、`preedit` 无残留 |
