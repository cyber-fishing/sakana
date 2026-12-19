> CUE 架构规格分卷。§ 编号全局唯一、跨文件稳定;文件地图与新增章节规则见根目录 architecture.md。

# 36. Core Settings

例如：

```text
hotkey
start_on_boot
appearance
window_position
hide_on_focus_loss
```

---

# 37. Module Settings

例如 App：

```text
include_packaged_apps
aliases
```

File：

```text
Everything connection
result limit
```

---

# 38. Settings Schema

Module 声明：

```rust
pub struct SettingSpec {
    pub key: SettingKey,
    pub label: Arc<str>,
    pub description: Option<Arc<str>>,
    pub kind: SettingKind,
    pub default: SettingValue,
    pub apply_policy: ApplyPolicy,
}
```

`apply_policy` 是每个设置的挂载点（§42），不可省略。

---

# 39. SettingKind

v0.8 修订（§157）：设置中心采用统一的声明式控件体系，普通配置不得要求用户手改
持久化文件。

```rust
pub enum SettingKind {
    Bool,                                                // 开关
    Integer { min: i64, max: i64, step: i64, unit: &'static str }, // 步进 + 填空
    String,                                              // 单行填空
    Enum,                                                // 单选
    Path,                                                // 只读资源 + 系统打开
    Hotkey,                                              // 热键录制
}
```

数值控件同时提供减/加步进与直接输入，展示范围、步进和单位；直接输入非法时
保留旧值和编辑态。Path 用于日志、扩展目录等资源入口，不冒充可编辑路径设置。
需要用户改变位置或列表时，使用 String 或后续统一的列表控件。

不是建立模块各自为政的表单 framework：Core 出模型，Rune UI 统一渲染；只有收藏
复合对象等普通控件无法表达的领域管理才使用专用卡片，并复用 SettingsAction、
事务、错误与异步票据机制。完整 item 结构与新增类型约束见 §157。

---

# 40. Settings Namespace

Core：

```text
core.*
```

Module：

```text
module.<module-id>.*
```

例如：

```text
core.hotkey
core.start_on_boot

module.app.include_packaged_apps

module.file.result_limit
```

---

# 41. Settings UI

Module：

```text
提供 schema
```

Core：

```text
统一渲染 GPUI settings
```

禁止：

```text
AppModule.render_settings_gpui(...)
```

除非未来确实出现无法表达的特殊设置。

v0.2 补充（V1 落地形态）：

```text
入口：托盘右键菜单"设置"（§116）。设置不是 module session——
打开时搜索会话静默退场（其未完成的 query 由 §96 ticket 自然失效），
关闭（Esc / 热键 / 失焦）后回到隐藏态，不恢复搜索输入。

视图：Core 出模型（行 = label + description + 当前值 + kind），
cue-ui 只渲染。键盘语义：↑↓ 选择，Enter/Space 修改
（Bool 直接切换；Hotkey 进入捕获态，下一次组合键为候选，
Esc 取消捕获），Esc 返回。try-apply 失败：错误显示在视图内，
旧值保留（§42）。

V1 的编辑 UI 只覆盖 Bool 与 Hotkey 两种 kind；Integer / String /
Enum / Path 出现时按 §39 再加，不提前建表单 framework。

编辑面的后续落地（仍无表单 framework）：String 行内编辑随
§128 的触发词设置落地（Enter 进编辑态、Enter 提交、Esc 放弃）；
Path 行随 §122 落地，其 Enter = 用系统默认程序打开路径值，
不是值变更、不走 §42 事务。
```

v0.8 修订（§157）：上述“只覆盖 Bool 与 Hotkey”“出现时再加”的历史限制废止。
独立 Rune 设置中心完整支持 Bool、Enum、Integer、String、Path、Hotkey，以及收藏
复合对象管理；所有常用项均在 GUI 内修改并持久化。每项采用标签、描述、控件、
约束和状态五段式结构，具体交互见 §157。

v0.9 新增 `core.auto_update_check` Bool 与“立即检查更新”SettingsAction；前者由 Core
持久化，后者属于宿主管理操作而不是伪造的设置值。Sparkle 配置、公钥与签名发布约束见 §158。

---

# 42. Apply Policy

每个 `SettingSpec` 声明自己的 `apply_policy`（§38）：

```rust
pub enum ApplyPolicy {
    Immediate,
    ReloadModule,
    RestartApplication,
}
```

v0.2 新增：Settings 变更的 **commit 顺序是事务性的**，所有设置走同一条路径，实现者不得自行选择别的顺序：

```text
Immediate：
  candidate value
  → 类型 / 取值校验
  → try-apply（Module.try_apply_settings，§7；core.* 由对应所有者执行，如 §53 的 apply_hotkey）
  → 成功：commit 内存值 → 持久化
  → 失败：不 commit，UI 恢复旧值并显示错误

ReloadModule：
  校验 → commit → 持久化 → reload 目标 Module（§65）

RestartApplication：
  校验 → commit → 持久化 → 标记 restart_required，UI 提示
```

try-apply 失败时 Core 保留的永远是旧值（§53 热键即一例）。

V1 可以只实现 `Immediate` 与 `RestartApplication`，但 commit 顺序从第一天起就按上文执行。

---

# 43. Module Storage

当前 Module 都是可信内置代码，因此不实现安全 sandbox。

但必须遵守统一目录规范。

建议：

```text
%LOCALAPPDATA%\CUE\
│
├── core\
│
├── modules\
│   ├── app\
│   │   ├── data\
│   │   ├── state\
│   │   └── cache\
│   │
│   └── file\
│       ├── data\
│       ├── state\
│       └── cache\
│
└── logs\
```

---

# 44. Storage Scope

```rust
pub enum StorageScope {
    Data,
    State,
    Cache,
}
```

Temp 可以走系统：

```text
%TEMP%\CUE\
```

---

# 45. Data

真正需要持久保存的 Module 数据：

```text
aliases
manual app entries
internal database
```

---

# 46. State

可恢复但不是用户核心数据：

```text
last index time
schema state
internal cursor
```

---

# 47. Cache

完全可以删除并重建：

```text
icons
favicons
metadata
```

---

# 48. Settings 不放 Module Storage

Settings 必须统一属于：

```text
Settings Host
```

禁止 Module：

```text
modules/app/config.json
```

另起自己的设置体系。

---

