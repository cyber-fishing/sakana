<div align="center">
  <img src="assets/sakana.svg" alt="sakana" width="88" height="88">
  <h1>sakana</h1>
  <p><b>macOS 优先的轻量原生启动器</b> —— 克制、低内存、可扩展</p>
  <p>Rust + <a href="https://github.com/anomalyco/rune">Rune</a> + SQLite · 原生 <code>NSPanel</code> · 零 Electron / 零 WebView</p>
</div>

> 旧版 Windows + GPUI 实现（v0.7.3）已完整归档至 [`archive/main-gpui`](https://github.com/cyber-fishing/sakana/tree/archive/main-gpui) 分支。`main` 分支从 `v0.8.0` 起全面转向 **Rune GPU UI + macOS 优先架构**。

## 核心功能（只保留必要项）

- **打开应用（默认无前缀）**：扫描 macOS `.app` bundle（解析 `Info.plist` 与简中本地化名），支持英文 / 拼音全拼 / 首字母模糊搜索与 `usage` 频次近因排序；64px 磁盘缓存 + 96 槽有界内存 LRU 异步图标；输入或粘贴 URL 自动置顶「打开链接」行。
- **长时间多模态剪贴板（`c` / `cb`）**：参考 Wox 剪贴板持久化思路并去除重型膨胀项——SQLite 单文件存储（`cache_size=-512`、`mmap_size=0`），支持文本 / 链接（`@link`） / 图片（`@img`，大图捕获直落盘 + 短命子进程缩略图） / 文件（`@file`），收藏项永久免疫过期；支持直接粘贴到前一个前台应用、右侧多模态预览与隐私标记过滤（`org.nspasteboard.ConcealedType` / `TransientType`）。
- **统一收藏夹（`f` / `b`）**：一个入口聚合三类常用物——① 剪贴板置顶项与常用片段（`favorites/pinned.toml`）、② 用户自定义快捷收藏（`favorites/custom.toml`，支持 URL / 本地路径 / 文本片段）、③ macOS 浏览器书签（Chrome / Arc / Edge / Brave / Safari，mtime 按需增量刷新，零常驻 watcher）。
- **克制且可扩展**：
  - **唤起强切英文输入法**：macOS 下通过 Carbon `TISSelectInputSource` 唤起切至英文输入源、隐藏恢复，同时允许唤起后手动切回中文；
  - **L0 零常驻扩展（`x`）**：扫描 `extensions/*.toml`（URL 模板 / 文本片段 / 无 shell 参数数组短命脚本），休眠期 **0 线程、0 VM、0 内存**；
  - **Wake Info 槽位（预留）**：`sakana-protocol` 已预留空输入态 `WakeWidgetProvider` 接口，后续可零侵入挂接 To Do / 日程卡片。

## 快捷键与使用

| 操作 | 按键 / 输入 |
| :--- | :--- |
| 唤起 / 隐藏 | `Option + Space`（可在设置中修改，支持 `SAKANA_HOTKEY` 环境变量覆盖） |
| 打开应用 | 直接输入英文、中文或拼音首字母（如 `bwl` → 备忘录） |
| 剪贴板历史 | `c` / `cb` + 空格（支持 `@text` / `@link` / `@img` / `@file` 过滤） |
| 统一收藏夹 | `f` / `b` + 空格 |
| L0 扩展命令 | `x` + 空格 |
| 次级动作菜单 | `Tab`（在 Finder 显示 / 仅复制 / 收藏到统一收藏夹 / 删除等） |
| 打开设置 | `⌘ ,` 或菜单栏图标 → 设置 |
| 清空 / 关闭 | `Esc` |

## 架构与内存设计

借鉴 [Retty](https://github.com/cyber-fishing/retty)（Sans-IO 纯状态机、单写者、影响半径契约）与 [Pica](https://github.com/cyber-fishing/pica)（Rune 内存治理、休眠零开销插件、机械架构守卫），同时拒绝过度拆分：

```text
crates/
├── sakana                   唯一 composition root（Rune 窗口 / 托盘 / 剪贴板与内存钩子）
├── sakana-protocol          平台中立协议（ModuleItem / 多模态 ResultPreview / WakeWidget）
├── sakana-core              纯同步零 I/O 状态机（Session / 模态路由 / Ticket / Settings / Usage）
├── sakana-ui                Rune GPU 界面（SystemMaterial::Popover / 浅深色 / 无头回归测试）
├── sakana-macos             极薄 macOS 桥接（Carbon TIS / NSPasteboard / CGEvent / .app / .icns）
├── sakana-util-common       平台中立共享助手（usage / 模糊匹配 / 拼音 / URL / 收藏夹单写者）
├── sakana-module-app        应用搜索与启动（默认模态）
├── sakana-module-clipboard  长时间多模态剪贴板历史（c / cb）
├── sakana-module-favorites  统一收藏夹（f / b）
└── sakana-module-ext        L0 零常驻扩展（x）
```

低内存红线：
- Rune 采用 `default-features = false`（零音视频 / 拼写 / WebView / 编辑器组件）+ `GpuMemoryPolicy::MemoryUsage` + `WideColorDepth::Compact` + macOS `MallocLargeCache=0`；
- 窗口隐藏、空闲休眠（2s `rest_after`）或系统内存告警时自动清空 GPU 图标缓存、剪贴板缩略图 LRU 与 SQLite 页缓存；
- 剪贴板大截图在捕获期直接落盘，超过 1M 像素通过短命子进程 `--helper-image-thumb` 生成缩略图后立即退出，堆内存实时归还系统。

## 构建与验证

```sh
# 完整检查（格式化 / Lint / 全工作区测试含 Rune 无头 UI 回归 / 架构边界守卫）
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
python3 scripts/check-arch.py

# macOS 打包为菜单栏常驻 .app（dist/sakana.app，内置 LSUIElement 与 MallocLargeCache=0）
./scripts/build-macos.sh
```

架构演进记录见 [architecture.md](architecture.md) 与 [§154 Rune + macOS 架构转型记录](architecture/records/154-rune-macos-pivot.md)。
