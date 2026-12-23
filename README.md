<div align="center">
  <img src="assets/sakana.svg" alt="sakana" width="88" height="88">
  <h1>sakana</h1>
  <p><b>macOS 优先的轻量原生启动器</b> —— 克制、低内存、可扩展</p>
  <p>Rust + <a href="https://github.com/anomalyco/rune">Rune</a> + SQLite · 原生 <code>NSPanel</code> · 零 Electron / 零 WebView</p>
</div>

> 旧版 Windows + GPUI 实现（v0.7.3）已完整归档至 [`archive/main-gpui`](https://github.com/cyber-fishing/sakana/tree/archive/main-gpui) 分支。`main` 分支从 `v0.8.0` 起全面转向 **Rune GPU UI + macOS 优先架构**。

## 核心功能（只保留必要项）

- **打开应用（默认无前缀）**：扫描 macOS `.app` bundle（解析 `Info.plist`、`InfoPlist.loctable` 与简中本地化名），支持英文 / 拼音全拼 / 音节首字母缩写模糊搜索（如 `wx` → 微信、`zd` → 终端）与汉字命中高亮、`usage` 频次近因排序；64px 磁盘缓存 + 96 槽有界内存 LRU 异步图标；输入或粘贴 URL 自动置顶「打开链接」行。
- **长时间多模态剪贴板（`c` / `cb` / `jtb`）**：参考 Wox 剪贴板持久化思路并去除重型膨胀项——SQLite 单文件存储（`cache_size=-512`、`mmap_size=0`），支持文本 / 链接（`@link`） / 图片（`@img`，大图捕获直落盘 + 短命子进程缩略图） / 文件（`@file`），收藏项永久免疫过期；支持直接粘贴到前一个前台应用、右侧多模态预览与隐私标记过滤（`org.nspasteboard.ConcealedType` / `TransientType`）。
- **统一收藏夹（`f` / `b` / `sc` / `scj`）**：一个入口聚合三类常用物——① 剪贴板置顶项与常用片段（`favorites/pinned.toml`）、② 用户自定义快捷收藏（`favorites/custom.toml`，支持 URL / 本地路径 / 文本片段）、③ macOS 浏览器书签（Chrome / Arc / Edge / Brave / Safari，mtime 按需增量刷新，零常驻 watcher）。
- **克制且可扩展**：
  - **唤起强切英文输入法**：macOS 下通过 Carbon `TISSelectInputSource` 唤起切至英文输入源、隐藏恢复，同时允许唤起后手动切回中文；
  - **L0 零常驻扩展（`x` / `kz`）**：扫描 `extensions/*.toml`（URL 模板 / 文本片段 / 无 shell 参数数组短命脚本），休眠期 **0 线程、0 VM、0 内存**；
  - **Wake Info 槽位（预留）**：`sakana-protocol` 已预留空输入态 `WakeWidgetProvider` 接口，后续可零侵入挂接 To Do / 日程卡片。

## 快捷键与使用

| 操作 | 按键 / 输入 |
| :--- | :--- |
| 唤起 / 隐藏 | `Option + Space`（可在设置中修改，支持 `SAKANA_HOTKEY` 环境变量覆盖） |
| 主搜索 | 输入应用名、英文拼音缩写（如 `wx` 搜索微信、`zd` 搜索终端、`jtb` 打开剪贴板）、书签名、网址或算式 |
| 剪贴板历史 | `⌥⇧V`（再按一次隐藏）或输入 `c` / `cb` / `jtb` / `剪贴板` 再按空格。点类型筛选，或输入 `@text`、`@link`、`@img`、`@file` |
| 收藏夹 | `⌥⇧F`（再按一次隐藏）或输入 `f` / `b` / `sc` / `scj` / `收藏` 再按空格，支持搜索别名 |
| 浏览器书签 | 启动器首页或菜单栏点「浏览器书签」，或在主搜索输入 `sq` 回车；也可输入 `f @bm` 后按空格搜索标题、浏览器名、文件夹或网址 |
| 扩展命令 | 输入 `x` / `kz` / `扩展` 再按空格。命令名后按空格输入参数 |
| 移动选择 | `↑` / `↓` 首尾循环，也可用 `Ctrl+P` / `Ctrl+N`。按 `Page Up` / `Page Down` 翻页 |
| 执行 | 回车执行底栏显示的动作。`⌘1` 至 `⌘6` 或 `⌥` 加数字直接执行当前可见行，滚动后重新编号 |
| 更多动作 | `Tab` 或 `⌘K` 打开和关闭菜单。也可直接按菜单标注的快捷键 |
| 剪贴板动作 | `⌘P` 收藏或取消收藏，`⇧⌘↵` 在粘贴和仅复制之间临时切换 |
| 设置 | `⌘,` 或菜单栏 → 设置。未编辑时用 `⌘1` 至 `⌘5` 切换页面 |
| 清空与返回 | 点 × 清空文字并保留当前范围。`Esc` 依次退出浮层或模块，在主搜索中清空文字，再按一次隐藏 |

主搜索留空时可以点击右上角的剪贴板、浏览器书签、收藏夹和扩展入口，也可从菜单栏直达。各模块的触发词可在设置中修改。字母、汉字或数字结尾的触发词需要空格确认，标点结尾的触发词可直接接查询。

没有本地结果时，选中网页搜索并按回车才会将搜索词发送给 Google。清空剪贴板历史需在设置中确认，已收藏记录会保留。

### 在 Mac 上查看浏览器书签

按 ⌥ 空格唤起 sakana，清空搜索框后点击「浏览器书签」。没有结果时，点「查看书签来源」直达「设置 → 收藏夹」并重扫。即使未发现书签文件，安装在系统或个人「应用程序」目录的 Chrome 也会列出。浏览器书签和置顶内容共用搜索上限。选择「浏览器书签」会先按来源筛选，再限制结果条数。

- **没有列出浏览器**时，点「添加来源…」选择浏览器配置目录或书签文件。例如在 Chrome 的 `chrome://version` 查看「个人资料路径」，选择这个目录。
- **没有读取权限**时，可以选择由浏览器导出的书签 HTML。若要直接读取 Safari 书签，可按页面提示授权后重新启动 sakana。
- **已加密或解析失败**时，在浏览器中将书签导出为 HTML，再点「添加来源…」选择该文件。sakana 只读本地网页链接，不修改浏览器数据。HTML 是导出时的快照，书签有变化时需重新导出到同一路径。
- 「额外书签来源」记录手动添加的路径。删除某条路径可停止读取该来源，自动识别的浏览器仍会保留。

### 在 Mac 上设置可选权限

普通 Chrome 书签和应用搜索可直接使用。只有遇到下列需求时才考虑授权。

- **自动粘贴**需要「系统设置 → 隐私与安全性 → 辅助功能」里的 sakana 开关。跳过时仍可复制并按 ⌘V 粘贴。
- **直接读取受保护的 Safari 书签**可能需要「系统设置 → 隐私与安全性 → 完全磁盘访问权限」。这个权限范围较大，也可只添加导出的 HTML 文件。
- 找不到 sakana 时，点对应页面的「＋」，在「应用程序」中选择 sakana。返回设置页会重新检测。系统提示重新启动时，请退出并重新打开 sakana。
- Chrome 提示读取受限时，点「选择书签文件…」选择个人资料文件夹或导出的 HTML。辅助功能和完全磁盘访问权限均不能解密书签。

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
cargo run --locked -p sakana -- --verify-state-graph
python3 scripts/smoke-cli.py target/debug/sakana

# 使用示例数据渲染启动器、设置和引导，方便检查深浅色和弹窗
SAKANA_SHOT_DIR="$PWD/target/ui-audit" cargo test --locked -p sakana-ui visual_audit_render_all_pages -- --ignored

# macOS 打包为菜单栏常驻 .app（dist/sakana.app，内置 LSUIElement 与 MallocLargeCache=0）
./scripts/build-macos.sh
```

架构演进记录见 [architecture.md](architecture.md) 与 [§154 Rune + macOS 架构转型记录](architecture/records/154-rune-macos-pivot.md)。
