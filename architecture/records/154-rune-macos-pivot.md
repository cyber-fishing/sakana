> sakana 架构规格 · 架构演进记录。§ 编号全局唯一、跨文件稳定；文件地图见根目录 architecture.md。

# 154. 转向 Rune UI 与 macOS 优先架构（剥离 GPUI、聚焦三大核心与低内存治理）

> 2026-12-18 · 关联议题：#8 / #9 / #10 / #11 / #12
> 旧版 Windows + GPUI（v0.7.3，§1–§153）已完整归档至 `archive/main-gpui` 分支。

## 1. 转型动机与核心原则

1. **聚焦真正高频的三项能力**：原 Windows 版陆续堆叠了 File 自建全盘索引/watcher、System 系统动作与 Web 搜索，增大了常驻内存与维护复杂度；从 v0.8.0 起主干严格聚焦 **打开应用（默认）**、**长时间多模态剪贴板（`c`/`cb`）**、**统一收藏夹（`f`/`b`）** 三大核心，其余能力绝不硬塞进核心。
2. **GPUI 整体替换为 Rune**：借鉴 Cyber-fishing 旗下 [Retty](https://github.com/cyber-fishing/retty) 与 [Pica](https://github.com/cyber-fishing/pica) 实践，全面迁移至原生 GPU UI 框架 **Rune**（`anomalyco/rune` pin `959f2f0f`）：
   - 直接复用 Rune 原生 `WindowOptions::launcher_panel()`（macOS 非抢焦 `NSPanel`）、`SystemMaterial::Popover`、`App::global_shortcut_named`、`App::on_clipboard_change`、`rune::Tray`、`rune::login_item`、`rune::single_instance` 与 `rune::Runtime` 无头自动化测试；
   - 在低内存前提下充分运用 Rune 的克制美学（通透磨砂材质、1px 发丝边线、`motion::SNAPPY` 弹簧、浅/深色自动跟随）。
3. **取长去重（借鉴但不照搬重复杂度）**：
   - 吸收 Retty 的 Sans-IO 纯状态机、单写者持久化与影响半径契约测试（`L0`–`L3`）；
   - 吸收 Pica 的 Rune 内存调优、休眠 `0 VM` 扩展理念与边界守卫，但不引入 20-crate 体量或 6 张重型状态图；
   - 吸收 Wox 剪贴板的 SQLite 长期存储、收藏免疫过期与大图捕获直落盘 + 短命子进程缩略图方案，但不引入 256MB `mmap_size`、常驻 OCR 模型或自动网页抓取。

## 2. 协议与 Core 演进（保持零平台依赖）

- `sakana-protocol` 新增：
  - `ResultPreview`（`Text` / `Image` / `FileList`）与 `glyph` 单色兜底字形（取代旧 Win32 Segoe 位图方案）；
  - `LauncherDescriptor.aliases`（支持 `c`/`cb`、`f`/`b` 无冲突别名路由）；
  - `ModuleOutcome.post_close: PostCloseAction`（`HideLauncher` → `PasteToPreviousApp` 严格有序）与 `refresh_query`（收藏/删除后保持窗口并即时刷新）；
  - `WakeWidget` / `WakeWidgetProvider` 空态唤醒信息槽位（默认零注册，供后续挂接 To Do / 日程）。
- `sakana-core` 新增 `core.force_english`（默认开启，macOS 唤起经 Carbon `TISSelectInputSource` 切英文、隐藏恢复，恢复 §107 的交互体验同时消除旧 Windows/GPUI 竞态）。

## 3. 统一收藏夹（方案 A）与单写者存储

为避免剪贴板与收藏夹模块横向耦合，`sakana-util-common::favorites_store` 作为唯一原子写者管理 `<storage_root>/favorites/`：
- `pinned.toml` + `media/`：剪贴板置顶条目（文本/链接/图片/文件），置顶时 SQLite 标记 `is_favorite = 1` 永久免过期，并复制图片至 `favorites/media/` 防清理失效；
- `custom.toml`：用户手编快捷收藏（URL / 本地路径 / 文本片段）；
- `sakana-module-favorites` 同时按 mtime 懒读取 macOS Chrome / Arc / Edge / Brave JSON 与 Safari `Bookmarks.plist`。

## 4. 内存治理清单

1. Rune `default-features = false`：剥离 `media`、`audio-decode`、`hunspell`、`spellcheck`、`devtools`、`pdf-preview`、`animated`；
2. 进程入口：`sakana_macos::malloc::ensure_malloc_large_cache_disabled()`（`MallocLargeCache=0`）+ `macos/Info.plist` `LSEnvironment` + `GpuMemoryPolicy::MemoryUsage` + `WideColorDepth::Compact`；
3. 隐藏与休眠回收：窗口隐藏、2 秒 `rest_after` 与 `on_memory_warning` 立即清空 UI `PixelCache`（上限 96 槽）、剪贴板 `ThumbLru`（上限 32 槽）与 SQLite `PRAGMA shrink_memory`；
4. 剪贴板 DB：`PRAGMA journal_mode=DELETE`、`cache_size=-512`、`mmap_size=0`；>256 KiB 图片捕获直落盘，>1M 像素经 `--helper-image-thumb` 短命子进程缩放后释放堆。

## 5. 验证与门禁

- `scripts/check-arch.py`（取代旧 PowerShell 脚本）：机检零 GPUI、仅 `{sakana-ui, sakana}` 链接 Rune、核心三 crate 平台纯净、单向 DAG 与 `unsafe_code` 仅限 `sakana-macos`；
- `.github/workflows/ci.yml`：双平台 `macos-latest` + `ubuntu-latest` 全量运行 `fmt` / `clippy -D warnings` / `cargo test --locked --workspace` / `check-arch.py`。
