//! L3 + L4 + L5 全栈强连通状态图与覆盖率引导聪明猴子测试套件。
//!
//! - **L3 锁步精化预言机 (`ShadowModel`)**：将真实 `Core` + 真实 `AppModule`（合成 `.app`/`.icns`）+
//!   真实 `ClipboardModule`（SQLite + PNG 图片）+ 真实 `FavoritesModule`（TOML + 浏览器书签）+
//!   真实 `ExtModule`（TOML 命令）+ 真实 Rune 无头 `Runtime<LauncherState>` 与 `ShadowModel` 锁步运行；
//! - **L4 覆盖率引导聪明猴子 + 对抗故障注入**：复用 `CoverageGuidedScheduler` 主动钻入深层复合状态，
//!   注入越权操作探针（浮层期间粘贴/点背景行/写设置）、乱序异步票据、僵尸 IME 提交、损坏配置文件、
//!   内存告警回收与全量冷重启恢复；任意违例自动调用 `shrink_minimal`（`ddmin`）输出最小复现序列；
//! - **L5 Rune 渲染、无障碍与几何健康审计**：每步校验零 panic、有限非负矩形、元素 key 全局唯一、
//!   `Dialog` 无障碍角色与 `ActionMenuOverlay` 严格等价、GPU 纹理缓存上界与隐藏归零。
//!
//! 按需长程压测：
//! ```bash
//! SAKANA_MONKEY_SEED=42 SAKANA_MONKEY_STEPS=400 \
//!   cargo test --locked -p sakana --test smart_monkey -- --nocapture
//! ```

use futures::future::BoxFuture;
use rune::a11y::Role;
use rune::{
    App, AppSpec, Chrome, ChromeInsets, Env, Ime, Key, KeyEvent, Mods, PhysicalInput,
    PhysicalKeyCode, Runtime, WheelEvent,
};
use sakana_core::state_graph::catalog;
use sakana_core::state_graph::harness::{
    CoverageGuidedScheduler, DeterministicRng, shrink_minimal,
};
use sakana_core::{
    Core, CoreConfig, CoreEffect, CoreEvent, G1Node, G2Node, G3Node, G4Node, G5Node, HostEvent,
    HotkeyBackend, HotkeyBindError, HotkeyController, KEY_DND_MODE, KEY_FORCE_ENGLISH,
    KEY_HIDE_ON_FOCUS_LOSS, KEY_HOTKEY, ModuleRegistry, SubgraphId, TaskSpawner, TransitionOutcome,
};
use sakana_macos::ime::SavedInputSource;
use sakana_macos::pasteboard::{self, CapturedImagePayload, ClipboardCapture};
use sakana_module_app::AppModule;
use sakana_module_clipboard::{
    ClipboardG4State, ClipboardHandle, ClipboardModule, KEY_CLIPBOARD_HOTKEY,
};
use sakana_module_ext::ExtModule;
use sakana_module_favorites::{FavoritesModule, KEY_FAVORITES_HOTKEY};
use sakana_protocol::{
    Hotkey, Key as ProtoKey, Modifiers as ProtoModifiers, ResultIcon, SettingValue,
    Shortcut as ProtoShortcut, WakeWidget, WakeWidgetItem, WakeWidgetProvider,
};
use sakana_ui::{
    BrowserSourceInfo, CustomFavKind, CustomFavoriteDraft, CustomFavoriteItemView, LauncherState,
    OnboardingStep, SETTINGS_TITLEBAR_HEIGHT, SETTINGS_WINDOW_HEIGHT, SETTINGS_WINDOW_WIDTH,
    SettingsAction, SettingsActionOutcome, SettingsDiagnostics, SettingsRefreshPayload,
    SettingsTab, SettingsWindowMode, SettingsWindowState, WINDOW_HEIGHT, WINDOW_WIDTH,
    launcher_view, layout_audit::layout_violations, settings_window_titlebar, settings_window_view,
};
use sakana_util_common::favorites_store::{self, CustomFavorite, FavoriteKind};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

static DIR_COUNTER: AtomicU64 = AtomicU64::new(1);
/// 进程级全局剪贴板隔离锁：普通全栈测试共享读锁并行执行，
/// `l5_macos_native_bridge_headless_runtime_seam` 独占写锁避免并行测试刷新 `NSPasteboard` 或 250ms 静默窗。
static PASTEBOARD_RWLOCK: RwLock<()> = RwLock::new(());

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let id = DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "sakana-monkey-{prefix}-{}-{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp monkey dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// 支持「顺序完成」与「逆序/部分乱序完成」的手动异步执行器，用于压测 G5 票据竞态。
#[derive(Default)]
struct ChaosSpawner {
    queue: Mutex<VecDeque<BoxFuture<'static, ()>>>,
}

impl ChaosSpawner {
    fn pump_in_order(&self) {
        loop {
            let next = self.queue.lock().unwrap().pop_front();
            match next {
                Some(fut) => futures::executor::block_on(fut),
                None => break,
            }
        }
    }

    fn pump_reverse_order(&self) {
        loop {
            let next = self.queue.lock().unwrap().pop_back();
            match next {
                Some(fut) => futures::executor::block_on(fut),
                None => break,
            }
        }
    }

    fn pending_len(&self) -> usize {
        self.queue.lock().unwrap().len()
    }
}

impl TaskSpawner for ChaosSpawner {
    fn spawn(&self, fut: BoxFuture<'static, ()>) {
        self.queue.lock().unwrap().push_back(fut);
    }
}

struct MonkeyWakeProvider;
impl WakeWidgetProvider for MonkeyWakeProvider {
    fn id(&self) -> &str {
        "monkey-todo"
    }
    fn snapshot(&self) -> Option<WakeWidget> {
        Some(WakeWidget {
            id: "monkey-todo".into(),
            title: "今日待办".into(),
            items: vec![WakeWidgetItem {
                primary: "验证状态图不变量".into(),
                secondary: Some("18:30".into()),
                done: false,
            }],
        })
    }
}

/// 构造合法 4×4 PNG 字节（用于测试剪贴板图片与 `.icns` 图标提取）。
fn sample_png_bytes(r: u8, g: u8, b: u8) -> Vec<u8> {
    let mut img = image::RgbaImage::new(4, 4);
    for px in img.pixels_mut() {
        *px = image::Rgba([r, g, b, 255]);
    }
    let mut out = Vec::new();
    let mut cursor = std::io::Cursor::new(&mut out);
    img.write_to(&mut cursor, image::ImageFormat::Png)
        .expect("encode sample png");
    out
}

/// 缓存一张合法的 1024×1024（>1M 像素）纯色 PNG（仅 ~4 KiB，用于端到端演练 `--helper-image-thumb` 子进程）。
fn large_1m_png_bytes() -> &'static [u8] {
    static BYTES: OnceLock<Vec<u8>> = OnceLock::new();
    BYTES.get_or_init(|| {
        let img = image::RgbaImage::from_pixel(1024, 1024, image::Rgba([36, 112, 224, 255]));
        let mut out = Vec::new();
        let mut cursor = std::io::Cursor::new(&mut out);
        img.write_to(&mut cursor, image::ImageFormat::Png)
            .expect("encode 1024x1024 png");
        out
    })
}

type DeclaredEdgeTriple = (String, String, String);
type DeclaredEdgeCatalog = BTreeMap<SubgraphId, BTreeSet<DeclaredEdgeTriple>>;

/// 缓存 `catalog.rs` 权威声明边集合：`SubgraphId -> {(from, action, to)}`。
fn declared_edge_catalog() -> &'static DeclaredEdgeCatalog {
    static CATALOG: OnceLock<DeclaredEdgeCatalog> = OnceLock::new();
    CATALOG.get_or_init(|| {
        let mut map = BTreeMap::new();
        for spec in catalog::all_specs() {
            let set: BTreeSet<(String, String, String)> = spec
                .edges
                .into_iter()
                .map(|e| (e.from, e.action, e.to))
                .collect();
            map.insert(spec.subgraph, set);
        }
        map
    })
}

fn map_clipboard_g4(state: ClipboardG4State) -> G4Node {
    match state {
        ClipboardG4State::Idle => G4Node::Idle,
        ClipboardG4State::ChangeDetected => G4Node::ChangeDetected,
        ClipboardG4State::Capturing => G4Node::Capturing,
        ClipboardG4State::ThumbSubprocess => G4Node::ThumbSubprocess,
        ClipboardG4State::Trimmed => G4Node::Trimmed,
    }
}

fn parse_g5_node(node_id: &str) -> Option<G5Node> {
    match node_id {
        "Dormant" => Some(G5Node::Dormant),
        "QueryPending" => Some(G5Node::QueryPending),
        "Activating" => Some(G5Node::Activating),
        "StaleDiscarded" => Some(G5Node::StaleDiscarded),
        "ScriptTimedOut" => Some(G5Node::ScriptTimedOut),
        _ => None,
    }
}

fn parse_g3_node(node_id: &str) -> Option<G3Node> {
    match node_id {
        "Restored" => Some(G3Node::Restored),
        "ForcedEnglish" => Some(G3Node::ForcedEnglish),
        "UserSwitchedIme" => Some(G3Node::UserSwitchedIme),
        "ImeComposing" => Some(G3Node::ImeComposing),
        "ImeCancelledDrain" => Some(G3Node::ImeCancelledDrain),
        _ => None,
    }
}

/// 构造包含真实 PNG 块的最小合法 `.icns` 文件。
fn sample_icns_bytes() -> Vec<u8> {
    let png = sample_png_bytes(48, 128, 240);
    let chunk_len = (8 + png.len()) as u32;
    let total_len = 8 + chunk_len;
    let mut buf = Vec::with_capacity(total_len as usize);
    buf.extend_from_slice(b"icns");
    buf.extend_from_slice(&total_len.to_be_bytes());
    buf.extend_from_slice(b"ic07");
    buf.extend_from_slice(&chunk_len.to_be_bytes());
    buf.extend_from_slice(&png);
    buf
}

fn seed_fixtures(root: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let storage_root = root.join("storage");
    let apps_root = root.join("apps");
    let fake_home = root.join("home");
    std::fs::create_dir_all(&storage_root).unwrap();
    std::fs::create_dir_all(&apps_root).unwrap();
    std::fs::create_dir_all(&fake_home).unwrap();

    // 1. 合成 macOS `.app` bundle（含中文本地化 + `.icns`）
    for (bundle_name, id, zh_name) in [
        ("Notes.app", "com.apple.Notes", "备忘录"),
        ("Safari.app", "com.apple.Safari", "浏览器"),
        ("Terminal.app", "com.apple.Terminal", "终端"),
    ] {
        let b = apps_root.join(bundle_name);
        let res = b.join("Contents/Resources/zh-Hans.lproj");
        std::fs::create_dir_all(&res).unwrap();
        let plist = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
  <key>CFBundleIdentifier</key><string>{id}</string>
  <key>CFBundleName</key><string>{name}</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
</dict></plist>"#,
            name = bundle_name.trim_end_matches(".app"),
        );
        std::fs::write(b.join("Contents/Info.plist"), plist).unwrap();
        std::fs::write(
            res.join("InfoPlist.strings"),
            format!("\"CFBundleDisplayName\" = \"{zh_name}\";\n"),
        )
        .unwrap();
        std::fs::write(
            b.join("Contents/Resources/AppIcon.icns"),
            sample_icns_bytes(),
        )
        .unwrap();
    }

    // 2. 合成 Chrome 书签 + 自定义收藏 + L0 扩展
    let chrome = fake_home.join("Library/Application Support/Google/Chrome/Default");
    std::fs::create_dir_all(&chrome).unwrap();
    std::fs::write(
        chrome.join("Bookmarks"),
        r#"{"roots":{"bookmark_bar":{"type":"folder","children":[
            {"type":"url","name":"Cyber Fishing","url":"https://github.com/cyber-fishing"},
            {"type":"url","name":"Rust Docs","url":"https://doc.rust-lang.org"}
        ]}}}"#,
    )
    .unwrap();

    let fav_dir = storage_root.join("favorites");
    std::fs::create_dir_all(&fav_dir).unwrap();
    std::fs::write(
        fav_dir.join("pinned.toml"),
        r#"
[[items]]
id = "clip-txt-seedpin0001"
kind = "snippet"
title = "置顶模板片段"
content = "置顶模板片段内容"
alias = "pin1"
pinned_at = 1700000000
"#,
    )
    .unwrap();
    std::fs::write(
        fav_dir.join("custom.toml"),
        r#"
[[favorites]]
title = "文档目录"
kind = "path"
target = "~/Documents"
alias = "doc"

[[favorites]]
title = "常用邮箱"
kind = "snippet"
target = "dev@cyber-fishing.example"
alias = "mail"
"#,
    )
    .unwrap();

    let ext_dir = storage_root.join("extensions");
    std::fs::create_dir_all(&ext_dir).unwrap();
    std::fs::write(
        ext_dir.join("demo.toml"),
        r#"
[[commands]]
id = "gh-search"
title = "GitHub 仓库"
subtitle = "快速打开仓库"
kind = "url"
template = "https://github.com/search?q={query}"

[[commands]]
id = "sig"
title = "签名片段"
kind = "snippet"
text = "Best regards, Sakana"
"#,
    )
    .unwrap();

    (storage_root, apps_root, fake_home)
}

#[derive(Clone, Debug, Default)]
struct ShadowModel {
    seen_g1: BTreeSet<G1Node>,
    seen_g2: BTreeSet<G2Node>,
    seen_g3: BTreeSet<G3Node>,
    seen_g4: BTreeSet<G4Node>,
    seen_g5: BTreeSet<G5Node>,
    seen_g1_edges: BTreeSet<(G1Node, G1Node)>,
    seen_g2_edges: BTreeSet<(G2Node, G2Node)>,
    hit_declared_edges: DeclaredEdgeCatalog,
    last_trace_seq: u64,
    last_g1: Option<G1Node>,
    last_g2: Option<G2Node>,
    zombie_commits_blocked: usize,
    modal_entries: usize,
    modal_lock_checks: usize,
    modal_empty_deletes: usize,
    result_oracles: usize,
    overlay_paste_probes: usize,
    overlay_row_click_probes: usize,
    out_of_order_pumps: usize,
    corrupt_injections: usize,
    cold_restarts: usize,
    geometry_audits: usize,
    overlap_checks: usize,
}

/// 封闭、可序列化的 46 种聪明猴子操作字母表。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MonkeyOp {
    // G1 表面与模态切换
    OpenSession,
    OpenWithClipboard,
    OpenWithFavorites,
    OpenWithExt,
    OpenSettings,
    HotkeyToggle,
    FocusLost,
    FocusGained,
    CloseSession,
    // 输入、导航与快捷键
    SetQuery(u8),
    TypeChar(u8),
    TypeTrigger(u8),
    Backspace,
    KeyDown,
    KeyUp,
    KeyTab,
    KeyEnter,
    KeyEscape,
    KeyCmdComma,
    KeyLeftRight(bool),
    // 对抗浮层/指针/粘贴探针
    PasteIntoRuntime(u8),
    ClickVisibleRow,
    ClickActionMenuRow(u8),
    ClickBackgroundRowProbe,
    PointerDragAndCancel,
    WheelBurst,
    // 设置内部浮层（行内编辑与热键录制）
    SettingsActivateRow,
    SettingsHotkeyPress(u8),
    // G3 IME 与僵尸提交防线
    ImePreedit(u8),
    ImeCommit(u8),
    ImeUserSwitch,
    ImeCancelAndZombieCommit,
    // G4 剪贴板写入、缩略图子进程、自写静默窗与内存回收
    InjectClipText(u8),
    InjectClipImage,
    InjectClipLargeImageSubprocess,
    InjectClipBadOrFallbackImage(u8),
    ProbeClipboardSkipSame,
    InjectClipFiles,
    TriggerMemoryTrim,
    // G5 异步乱序与陈旧激活竞态
    PumpAsyncInOrder,
    PumpAsyncOutOfOrder,
    CancelInFlightActivation,
    // L4 故障、损坏文件与冷重启
    InjectCorruptFiles,
    ColdRestart,
    ResizeAndFlipTheme(u8),
    RecoverToSafeBase,
}

const ALL_MONKEY_OPS: [MonkeyOp; 46] = [
    MonkeyOp::OpenSession,
    MonkeyOp::OpenWithClipboard,
    MonkeyOp::OpenWithFavorites,
    MonkeyOp::OpenWithExt,
    MonkeyOp::OpenSettings,
    MonkeyOp::HotkeyToggle,
    MonkeyOp::FocusLost,
    MonkeyOp::FocusGained,
    MonkeyOp::CloseSession,
    MonkeyOp::SetQuery(0),
    MonkeyOp::TypeChar(0),
    MonkeyOp::TypeTrigger(0),
    MonkeyOp::Backspace,
    MonkeyOp::KeyDown,
    MonkeyOp::KeyUp,
    MonkeyOp::KeyTab,
    MonkeyOp::KeyEnter,
    MonkeyOp::KeyEscape,
    MonkeyOp::KeyCmdComma,
    MonkeyOp::KeyLeftRight(true),
    MonkeyOp::PasteIntoRuntime(0),
    MonkeyOp::ClickVisibleRow,
    MonkeyOp::ClickActionMenuRow(0),
    MonkeyOp::ClickBackgroundRowProbe,
    MonkeyOp::PointerDragAndCancel,
    MonkeyOp::WheelBurst,
    MonkeyOp::SettingsActivateRow,
    MonkeyOp::SettingsHotkeyPress(0),
    MonkeyOp::ImePreedit(0),
    MonkeyOp::ImeCommit(0),
    MonkeyOp::ImeUserSwitch,
    MonkeyOp::ImeCancelAndZombieCommit,
    MonkeyOp::InjectClipText(0),
    MonkeyOp::InjectClipImage,
    MonkeyOp::InjectClipLargeImageSubprocess,
    MonkeyOp::InjectClipBadOrFallbackImage(0),
    MonkeyOp::ProbeClipboardSkipSame,
    MonkeyOp::InjectClipFiles,
    MonkeyOp::TriggerMemoryTrim,
    MonkeyOp::PumpAsyncInOrder,
    MonkeyOp::PumpAsyncOutOfOrder,
    MonkeyOp::CancelInFlightActivation,
    MonkeyOp::InjectCorruptFiles,
    MonkeyOp::ColdRestart,
    MonkeyOp::ResizeAndFlipTheme(0),
    MonkeyOp::RecoverToSafeBase,
];

fn monkey_query(variant: u8) -> String {
    match variant % 16 {
        0 => "",
        1 => "notes",
        2 => "备忘",
        3 => "bwl",
        4 => "c ",
        5 => "cb @img",
        6 => "c @link",
        7 => "c @file",
        8 => "c '; DROP TABLE clipboard_items; --",
        9 => "f ",
        10 => "b cyber-fishing",
        11 => "f mail",
        12 => "x ",
        13 => "x gh",
        14 => "https://example.com/path?a=1&b=2",
        _ => return "a".repeat(2048),
    }
    .to_owned()
}

fn monkey_char(variant: u8) -> &'static str {
    match variant % 10 {
        0 => "a",
        1 => "c",
        2 => " ",
        3 => "f",
        4 => "x",
        5 => "中",
        6 => "👩\u{200d}💻",
        7 => "@",
        8 => "'",
        _ => "0",
    }
}

/// 独立于 Core 的最小路由参考模型：只用于默认模态的一次触发确认。
fn expected_modal_entry(active: &str, input: &str) -> Option<(&'static str, String)> {
    if active != "app" {
        return None;
    }
    [
        ("cb", "clipboard"),
        ("c", "clipboard"),
        ("f", "favorites"),
        ("b", "favorites"),
        ("x", "ext"),
    ]
    .into_iter()
    .find_map(|(trigger, module)| {
        let rest = input.strip_prefix(trigger)?;
        rest.chars()
            .next()
            .is_some_and(char::is_whitespace)
            .then(|| (module, rest.trim_start().to_owned()))
    })
}

fn expected_result_fragment(active: &str, query: &str) -> Option<&'static str> {
    match (active, query) {
        ("app", "notes" | "备忘") => Some("备忘"),
        ("clipboard", "@link") => Some("github.com/cyber-fishing/sakana"),
        ("favorites", "cyber-fishing") => Some("Cyber Fishing"),
        ("favorites", "mail") => Some("常用邮箱"),
        ("ext", "gh") => Some("GitHub 仓库"),
        _ => None,
    }
}

fn materialize_op(base: MonkeyOp, rng: &mut DeterministicRng) -> MonkeyOp {
    match base {
        MonkeyOp::SetQuery(_) => MonkeyOp::SetQuery(rng.next_usize(16) as u8),
        MonkeyOp::TypeChar(_) => MonkeyOp::TypeChar(rng.next_usize(10) as u8),
        MonkeyOp::TypeTrigger(_) => MonkeyOp::TypeTrigger(rng.next_usize(5) as u8),
        MonkeyOp::KeyLeftRight(_) => MonkeyOp::KeyLeftRight(rng.next_bool()),
        MonkeyOp::PasteIntoRuntime(_) => MonkeyOp::PasteIntoRuntime(rng.next_usize(6) as u8),
        MonkeyOp::ClickActionMenuRow(_) => MonkeyOp::ClickActionMenuRow(rng.next_usize(6) as u8),
        MonkeyOp::SettingsHotkeyPress(_) => MonkeyOp::SettingsHotkeyPress(rng.next_usize(5) as u8),
        MonkeyOp::ImePreedit(_) => MonkeyOp::ImePreedit(rng.next_usize(4) as u8),
        MonkeyOp::ImeCommit(_) => MonkeyOp::ImeCommit(rng.next_usize(4) as u8),
        MonkeyOp::InjectClipText(_) => MonkeyOp::InjectClipText(rng.next_usize(8) as u8),
        MonkeyOp::InjectClipBadOrFallbackImage(_) => {
            MonkeyOp::InjectClipBadOrFallbackImage(rng.next_usize(2) as u8)
        }
        MonkeyOp::ResizeAndFlipTheme(_) => MonkeyOp::ResizeAndFlipTheme(rng.next_usize(6) as u8),
        other => other,
    }
}

struct LiveMonkeyEnv {
    _tmp: TempDirGuard,
    storage_root: PathBuf,
    apps_root: PathBuf,
    fake_home: PathBuf,
    spawner: Arc<ChaosSpawner>,
    clip_handle: ClipboardHandle,
    event_rx: futures::channel::mpsc::UnboundedReceiver<CoreEvent>,
    recorded_effects: Arc<Mutex<Vec<CoreEffect>>>,
    paste_handoff_probes: Arc<AtomicUsize>,
    rt: Runtime<LauncherState>,
    vp: (f32, f32),
    scale: f32,
    dark: bool,
    shadow: ShadowModel,
}

impl LiveMonkeyEnv {
    fn new(prefix: &str) -> Self {
        sakana_macos::launch::set_dry_run_for_tests(true);
        let tmp = TempDirGuard::new(prefix);
        let (storage_root, apps_root, fake_home) = seed_fixtures(tmp.path());
        let recorded_effects = Arc::new(Mutex::new(Vec::new()));
        let paste_handoff_probes = Arc::new(AtomicUsize::new(0));
        let (rt, spawner, clip_handle, event_rx) = build_stack(
            &storage_root,
            &apps_root,
            &fake_home,
            Arc::clone(&recorded_effects),
            Arc::clone(&paste_handoff_probes),
            true,
        );
        // 预先种入 3 条多模态剪贴板数据（文本 / 链接 / PNG 图片）
        let _ = clip_handle.record_capture(ClipboardCapture::Text("hello sakana clipboard".into()));
        let _ = clip_handle.record_capture(ClipboardCapture::Text(
            "https://github.com/cyber-fishing/sakana".into(),
        ));
        let png = sample_png_bytes(220, 80, 90);
        let byte_len = png.len();
        let _ = clip_handle.record_capture(ClipboardCapture::Image {
            payload: CapturedImagePayload::InMemory(png),
            width: 4,
            height: 4,
            byte_len,
        });
        // 清空初始种子阶段产生的 G4 轨迹，让后续对账仅统计真实测试步
        let _ = clip_handle.drain_g4_transitions();

        let mut env = Self {
            _tmp: tmp,
            storage_root,
            apps_root,
            fake_home,
            spawner,
            clip_handle,
            event_rx,
            recorded_effects,
            paste_handoff_probes,
            rt,
            vp: (WINDOW_WIDTH, WINDOW_HEIGHT),
            scale: 2.0,
            dark: true,
            shadow: ShadowModel::default(),
        };
        env.rt.frame(1.0 / 60.0);
        env
    }

    fn harvest_transitions(&mut self, ctx: &str) {
        let catalog = declared_edge_catalog();
        for rec in self.rt.state.core.graph_trace().iter() {
            if rec.seq <= self.shadow.last_trace_seq {
                continue;
            }
            self.shadow.last_trace_seq = rec.seq;
            if rec.outcome != TransitionOutcome::Allowed {
                continue;
            }
            if rec.subgraph == SubgraphId::G5ExtAsyncTickets {
                if let Some(n) = parse_g5_node(&rec.from_node) {
                    self.shadow.seen_g5.insert(n);
                }
                if let Some(n) = parse_g5_node(&rec.to_node) {
                    self.shadow.seen_g5.insert(n);
                }
            } else if rec.subgraph == SubgraphId::G3ImeLifecycle {
                if let Some(n) = parse_g3_node(&rec.from_node) {
                    self.shadow.seen_g3.insert(n);
                }
                if let Some(n) = parse_g3_node(&rec.to_node) {
                    self.shadow.seen_g3.insert(n);
                }
            }
            let triple = (
                rec.from_node.clone(),
                rec.action.clone(),
                rec.to_node.clone(),
            );
            if catalog
                .get(&rec.subgraph)
                .is_some_and(|edges| edges.contains(&triple))
            {
                self.shadow
                    .hit_declared_edges
                    .entry(rec.subgraph)
                    .or_default()
                    .insert(triple);
            }
        }

        let g4_catalog = catalog
            .get(&SubgraphId::G4ClipboardMemory)
            .expect("G4 catalog");
        for tr in self.clip_handle.drain_g4_transitions() {
            let from = map_clipboard_g4(tr.from);
            let to = map_clipboard_g4(tr.to);
            self.shadow.seen_g4.insert(from);
            self.shadow.seen_g4.insert(to);
            let triple = (
                from.node_id().to_owned(),
                tr.action.to_owned(),
                to.node_id().to_owned(),
            );
            assert!(
                g4_catalog.contains(&triple),
                "{ctx}: undeclared G4 runtime edge emitted: {triple:?}"
            );
            self.shadow
                .hit_declared_edges
                .entry(SubgraphId::G4ClipboardMemory)
                .or_default()
                .insert(triple);
        }
        self.shadow
            .seen_g4
            .insert(map_clipboard_g4(self.clip_handle.g4_state()));
        self.shadow.seen_g5.insert(self.rt.state.core.g5_node());
    }

    fn cold_restart(&mut self) {
        self.harvest_transitions("before_cold_restart");
        let (rt, spawner, clip_handle, event_rx) = build_stack(
            &self.storage_root,
            &self.apps_root,
            &self.fake_home,
            Arc::clone(&self.recorded_effects),
            Arc::clone(&self.paste_handoff_probes),
            self.dark,
        );
        self.rt = rt;
        self.spawner = spawner;
        self.clip_handle = clip_handle;
        self.event_rx = event_rx;
        self.shadow.last_trace_seq = 0;
        self.vp = (WINDOW_WIDTH, WINDOW_HEIGHT);
        self.scale = 2.0;
        self.shadow.cold_restarts += 1;
        self.rt.frame(1.0 / 60.0);
    }

    fn drain_core_rx(&mut self) {
        let mut events = Vec::new();
        while let Ok(ev) = self.event_rx.try_recv() {
            events.push(ev);
        }
        if !events.is_empty() {
            self.rt.update(|s, tx| {
                for ev in events {
                    s.dispatch_core_event(ev, tx);
                }
            });
        }
    }

    fn state_fingerprint(&self) -> String {
        let s = &self.rt.state;
        let srow = s.settings_model().map(|m| m.selected).unwrap_or(0);
        let arow = s.action_menu_model().map(|m| m.selected).unwrap_or(0);
        format!(
            "{}|{}|{}|{}|{}|rows={}|sel={}|prev={}|pend={}|srow={}|arow={}",
            s.g1_node().node_id(),
            s.g2_node().node_id(),
            s.g3_node().node_id(),
            self.clip_handle.g4_state().node_id(),
            s.core.g5_node().node_id(),
            s.rows.len().min(3),
            u8::from(s.selected.is_some()),
            u8::from(
                s.selected
                    .and_then(|i| s.rows.get(i))
                    .and_then(|r| r.preview.as_ref())
                    .is_some()
            ),
            u8::from(self.spawner.pending_len() > 0),
            srow,
            arow,
        )
    }

    fn compound_depth(&self) -> u8 {
        let s = &self.rt.state;
        u8::from(s.g1_node() != G1Node::Hidden)
            + u8::from(s.g2_node() != G2Node::Inactive)
            + u8::from(s.g3_node() != G3Node::Restored)
            + u8::from(self.clip_handle.g4_state() != ClipboardG4State::Idle)
            + u8::from(s.core.g5_node() != G5Node::Dormant || self.spawner.pending_len() > 0)
            + u8::from(
                matches!(
                    s.g2_node(),
                    G2Node::ActionMenuOverlay
                        | G2Node::InlinePromptOverlay
                        | G2Node::SettingsTextEdit
                        | G2Node::HotkeyCapture
                ) || matches!(
                    s.g3_node(),
                    G3Node::ImeComposing | G3Node::ImeCancelledDrain
                ),
            )
    }

    fn execute(&mut self, op: MonkeyOp, step_ctx: &str) {
        let before_query = (self.rt.state.g2_node() == G2Node::SearchInput)
            .then(|| {
                self.rt
                    .state
                    .core
                    .session()
                    .map(|s| (s.active_module.clone(), s.raw_input.clone()))
            })
            .flatten();
        let entry_input = match op {
            MonkeyOp::SetQuery(v) if before_query.is_some() => Some(monkey_query(v)),
            MonkeyOp::TypeChar(v) => before_query
                .as_ref()
                .map(|(_, query)| format!("{query}{}", monkey_char(v))),
            _ => None,
        };
        let expected_entry = before_query.as_ref().and_then(|(active, _)| {
            entry_input
                .as_deref()
                .and_then(|input| expected_modal_entry(active.as_str(), input))
        });
        let preserves_modality = matches!(
            op,
            MonkeyOp::SetQuery(_)
                | MonkeyOp::TypeChar(_)
                | MonkeyOp::Backspace
                | MonkeyOp::PasteIntoRuntime(_)
                | MonkeyOp::ImeCommit(_)
                | MonkeyOp::ImeCancelAndZombieCommit
        );
        let locked_modality = before_query.as_ref().and_then(|(active, _)| {
            (preserves_modality && active.as_str() != "app").then(|| active.clone())
        });

        match op {
            MonkeyOp::OpenSession => {
                self.rt.update(|s, tx| {
                    s.dispatch_core_event(CoreEvent::Host(HostEvent::ShowRequested), tx);
                });
            }
            MonkeyOp::OpenWithClipboard => {
                self.rt.update(|s, tx| {
                    s.dispatch_core_event(
                        CoreEvent::Host(HostEvent::OpenWithInput("c ".into())),
                        tx,
                    );
                });
            }
            MonkeyOp::OpenWithFavorites => {
                self.rt.update(|s, tx| {
                    s.dispatch_core_event(
                        CoreEvent::Host(HostEvent::OpenWithInput("f ".into())),
                        tx,
                    );
                });
            }
            MonkeyOp::OpenWithExt => {
                self.rt.update(|s, tx| {
                    s.dispatch_core_event(
                        CoreEvent::Host(HostEvent::OpenWithInput("x ".into())),
                        tx,
                    );
                });
            }
            MonkeyOp::OpenSettings => {
                self.rt.update(|s, tx| {
                    s.dispatch_core_event(CoreEvent::Host(HostEvent::OpenSettings), tx);
                });
            }
            MonkeyOp::HotkeyToggle => {
                self.rt.update(|s, tx| {
                    s.dispatch_core_event(CoreEvent::Host(HostEvent::HotkeyPressed), tx);
                });
            }
            MonkeyOp::FocusLost => {
                self.rt.update(|s, tx| {
                    s.dispatch_core_event(CoreEvent::Host(HostEvent::FocusLost), tx);
                });
            }
            MonkeyOp::FocusGained => {
                self.rt.update(|s, tx| {
                    s.dispatch_core_event(CoreEvent::Host(HostEvent::FocusGained), tx);
                });
            }
            MonkeyOp::CloseSession => {
                self.rt.update(|s, tx| {
                    s.core.close_session();
                    s.after_core_change(true, tx);
                });
            }
            MonkeyOp::SetQuery(variant) => {
                let text = monkey_query(variant);
                self.rt.update(|s, tx| {
                    if s.g1_node().is_search() && s.g2_node() == G2Node::SearchInput {
                        s.query.text = text;
                        s.on_query_text_changed(tx);
                    }
                });
            }
            MonkeyOp::TypeChar(v) => {
                self.rt
                    .key(KeyEvent::from(Key::Text(monkey_char(v).into())));
            }
            MonkeyOp::TypeTrigger(v) => {
                if self.rt.state.g1_node().is_search()
                    && self.rt.state.g2_node() == G2Node::SearchInput
                {
                    let (trigger, expected_module, query) = match v % 5 {
                        0 => ("c", "clipboard", "@link"),
                        1 => ("cb", "clipboard", "@link"),
                        2 => ("f", "favorites", "mail"),
                        3 => ("b", "favorites", "mail"),
                        _ => ("x", "ext", "gh"),
                    };
                    // 前面的随机动作可能已通过动作菜单真实删除该链接。
                    // 本操作验证“已知数据必能搜到”，先经真实采集入口重建夹具；
                    // 不绕过删除，也不放宽后续结果断言。
                    if expected_module == "clipboard" {
                        let _ = self.clip_handle.record_capture(ClipboardCapture::Text(
                            "https://github.com/cyber-fishing/sakana".into(),
                        ));
                    }
                    // 回到默认模态后，完整走真实键盘路径，而不是直接写入 Core 路由结果。
                    self.rt.update(|s, tx| {
                        if !s.core.exit_modality() {
                            s.core.input_changed(String::new());
                        }
                        s.after_core_change(true, tx);
                    });
                    for ch in trigger.chars().chain(std::iter::once(' ')) {
                        self.rt.key(KeyEvent::from(Key::Text(ch.to_string())));
                        self.rt.frame(1.0 / 60.0);
                    }
                    self.rt.frame(1.0 / 60.0);
                    let session = self.rt.state.core.session().expect("search session");
                    assert_eq!(session.active_module.as_str(), expected_module);
                    assert_eq!(session.raw_input, "");
                    assert_eq!(self.rt.state.query.text, "");
                    self.shadow.modal_entries += 1;

                    // 模态确认后继续键入已知查询，并立即对账真实异步结果。
                    for ch in query.chars() {
                        self.rt.key(KeyEvent::from(Key::Text(ch.to_string())));
                        self.rt.frame(1.0 / 60.0);
                    }
                    assert_eq!(
                        self.rt.state.core.session().unwrap().active_module.as_str(),
                        expected_module
                    );
                    assert_eq!(self.rt.state.core.session().unwrap().raw_input, query);
                    self.rt.frame(
                        std::time::Duration::from_millis(self.rt.state.core.query_debounce_ms())
                            .as_secs_f64()
                            + 0.001,
                    );
                    self.spawner.pump_in_order();
                    self.drain_core_rx();
                }
            }
            MonkeyOp::Backspace => {
                self.rt.key(KeyEvent::from(Key::Backspace));
            }
            MonkeyOp::KeyDown => {
                self.rt.key(KeyEvent::from(Key::Down));
            }
            MonkeyOp::KeyUp => {
                self.rt.key(KeyEvent::from(Key::Up));
            }
            MonkeyOp::KeyTab => {
                self.rt.key(KeyEvent::from(Key::Tab));
            }
            MonkeyOp::KeyEnter => {
                self.rt.key(KeyEvent::from(Key::Enter));
            }
            MonkeyOp::KeyEscape => {
                self.rt.key(KeyEvent::from(Key::Escape));
            }
            MonkeyOp::KeyCmdComma => {
                self.rt.key(KeyEvent::from(Key::Command(',')));
            }
            MonkeyOp::KeyLeftRight(right) => {
                self.rt
                    .key(KeyEvent::from(if right { Key::Right } else { Key::Left }));
            }
            MonkeyOp::PasteIntoRuntime(v) => {
                let payload = match v % 6 {
                    0 => "hello",
                    1 => "中文粘贴👩\u{200d}💻",
                    2 => "line1\nline2\tline3",
                    3 => "https://github.com/cyber-fishing",
                    4 => "",
                    _ => "c @text",
                };
                let before_g2 = self.rt.state.g2_node();
                let before_raw = self.rt.state.core.session().map(|s| s.raw_input.clone());
                self.rt.paste(payload);
                self.rt.frame(1.0 / 60.0);
                // 访问范围门控校验：ActionMenuOverlay / InlinePromptOverlay / Settings / Hidden 下，粘贴不得修改搜索会话 raw_input！
                if matches!(
                    before_g2,
                    G2Node::ActionMenuOverlay | G2Node::InlinePromptOverlay
                ) {
                    self.shadow.overlay_paste_probes += 1;
                    let after_raw = self.rt.state.core.session().map(|s| s.raw_input.clone());
                    assert_eq!(
                        before_raw, after_raw,
                        "{step_ctx}: SECURITY/SCOPE LEAK: rt.paste mutated search raw_input behind {before_g2:?}! before={before_raw:?} after={after_raw:?}"
                    );
                }
            }
            MonkeyOp::ClickVisibleRow => {
                if let Some((x, y)) = self.rt.find("result-row-0") {
                    self.rt.pointer_move(x, y);
                    self.rt.pointer_down(x, y);
                    self.rt.pointer_up(x, y);
                }
            }
            MonkeyOp::ClickActionMenuRow(idx) => {
                let count = self
                    .rt
                    .state
                    .action_menu_model()
                    .map(|m| m.rows.len())
                    .unwrap_or(0);
                if count > 0 {
                    let key = format!("action-row-{}", (idx as usize) % count);
                    if let Some((x, y)) = self.rt.find(&key) {
                        self.rt.pointer_move(x, y);
                        self.rt.pointer_down(x, y);
                        self.rt.pointer_up(x, y);
                    }
                }
            }
            MonkeyOp::ClickBackgroundRowProbe => {
                let cur_g2 = self.rt.state.g2_node();
                if matches!(
                    cur_g2,
                    G2Node::ActionMenuOverlay | G2Node::InlinePromptOverlay
                ) {
                    self.shadow.overlay_row_click_probes += 1;
                    let before_sel = self.rt.state.core.session().and_then(|s| s.selected);
                    let before_menu = self.rt.state.core.in_action_menu();
                    let before_prompt = self.rt.state.core.in_inline_prompt();
                    // 故意尝试直接点击被浮层遮挡的背景结果行 + 直接调用 select_and_activate_row
                    if let Some((x, y)) = self.rt.find("result-row-0") {
                        self.rt.pointer_move(x, y);
                        self.rt.pointer_down(x, y);
                        self.rt.pointer_up(x, y);
                    }
                    self.rt.update(|s, tx| {
                        s.select_and_activate_row(0, tx);
                        s.core.select_next();
                        s.core.activate_selected();
                        s.after_core_change(true, tx);
                    });
                    assert_eq!(
                        self.rt.state.core.session().and_then(|s| s.selected),
                        before_sel,
                        "{step_ctx}: background selection mutated behind {cur_g2:?}"
                    );
                    assert_eq!(
                        self.rt.state.core.in_action_menu(),
                        before_menu,
                        "{step_ctx}: background row press leaked through {cur_g2:?}"
                    );
                    assert_eq!(
                        self.rt.state.core.in_inline_prompt(),
                        before_prompt,
                        "{step_ctx}: background row press leaked through {cur_g2:?}"
                    );
                }
            }
            MonkeyOp::PointerDragAndCancel => {
                self.rt.pointer_move(20.0, 20.0);
                self.rt.pointer_down(20.0, 20.0);
                self.rt.pointer_move(-40.0, self.vp.1 + 40.0);
                self.rt.frame(1.0 / 60.0);
                self.rt.cancel_pointer();
            }
            MonkeyOp::WheelBurst => {
                for dy in [120.0, -120.0, 480.0, -480.0] {
                    self.rt
                        .wheel_event(WheelEvent::new(0.0, dy).at(self.vp.0 * 0.5, self.vp.1 * 0.5));
                }
            }
            MonkeyOp::SettingsActivateRow => {
                if self.rt.state.g1_node() == G1Node::Settings {
                    self.rt.update(|s, tx| s.activate_selected_setting(tx));
                }
            }
            MonkeyOp::SettingsHotkeyPress(v) => {
                if self.rt.state.g2_node() == G2Node::HotkeyCapture {
                    let ev = match v % 5 {
                        0 => KeyEvent {
                            key: Key::Text(" ".into()),
                            mods: Mods {
                                alt: true,
                                ..Mods::NONE
                            },
                        },
                        1 => KeyEvent {
                            key: Key::Command(','),
                            mods: Mods {
                                cmd: true,
                                ..Mods::NONE
                            },
                        },
                        2 => KeyEvent {
                            key: Key::Function(5),
                            mods: Mods {
                                ctrl: true,
                                shift: true,
                                ..Mods::NONE
                            },
                        },
                        3 => KeyEvent::from(Key::Text("a".into())), // 无修饰键，应被忽略不崩溃
                        _ => KeyEvent::from(Key::Escape),
                    };
                    self.rt.key(ev);
                }
            }
            MonkeyOp::ImePreedit(v) => {
                let text = match v % 4 {
                    0 => "zhong",
                    1 => "中文组合输入",
                    2 => "多行听写测试\n第二行",
                    _ => "",
                };
                self.rt.ime(Ime::Preedit(text.into(), None, Vec::new()));
            }
            MonkeyOp::ImeCommit(v) => {
                let text = match v % 4 {
                    0 => "中文",
                    1 => "剪贴板",
                    2 => "notes",
                    _ => "",
                };
                self.rt.ime(Ime::Commit(text.into()));
            }
            MonkeyOp::ImeUserSwitch => {
                self.rt.ime(Ime::Select(0..0));
            }
            MonkeyOp::ImeCancelAndZombieCommit => {
                if self.rt.state.g1_node().is_search()
                    && self.rt.state.g2_node() == G2Node::SearchInput
                {
                    let before_text = self.rt.state.query.text.clone();
                    let before_g1 = self.rt.state.g1_node();
                    self.rt
                        .ime(Ime::Preedit("zhongwen".into(), Some((0, 8)), Vec::new()));
                    self.rt.frame(1.0 / 60.0);
                    assert_eq!(self.rt.state.g3_node(), G3Node::ImeComposing);
                    // 组合中继续更新预编辑串，覆盖 ImeComposing --(ime_preedit_update)--> ImeComposing
                    self.rt
                        .ime(Ime::Preedit("zhongwenzu".into(), Some((0, 10)), Vec::new()));
                    self.rt.frame(1.0 / 60.0);
                    assert_eq!(self.rt.state.g3_node(), G3Node::ImeComposing);
                    // 1) 组合期间按 Esc 不得误关窗口也不得清空已有查询
                    self.rt.key(KeyEvent::from(Key::Escape));
                    self.rt.frame(1.0 / 60.0);
                    assert_eq!(self.rt.state.g1_node(), before_g1);
                    assert_eq!(self.rt.state.query.text, before_text);
                    // 2) 内部取消组合进入 ImeCancelledDrain -> 平台滞后僵尸提交必须被彻底吞噬！
                    self.rt.update(|s, _tx| s.cancel_ime_for_transition());
                    self.rt.frame(1.0 / 60.0);
                    assert_eq!(self.rt.state.g3_node(), G3Node::ImeCancelledDrain);
                    assert!(self.rt.state.active_preedit().is_empty());
                    self.rt.ime(Ime::Commit("ZOMBIE_LEAK".into()));
                    self.rt.frame(1.0 / 60.0);
                    assert!(
                        !self.rt.state.query.text.contains("ZOMBIE_LEAK"),
                        "{step_ctx}: zombie IME commit leaked into search query: {:?}",
                        self.rt.state.query.text
                    );
                    assert_eq!(self.rt.state.query.text, before_text);
                    self.shadow.zombie_commits_blocked += 1;
                }
            }
            MonkeyOp::InjectClipText(v) => {
                let sample = match v % 8 {
                    0 => "https://docs.rs/rusqlite",
                    1 => "你好世界 剪贴板测试",
                    2 => "   \t\n  ",              // 空白应被忽略
                    3 => "hello sakana clipboard", // 重复文本，测试去重
                    4 => "SELECT * FROM clipboard_items; ' \" --",
                    5 => "multi\nline\nsnippet\nfor\npreview",
                    6 => "emoji 🚀🔥✨ 👩\u{200d}💻",
                    _ => "short",
                };
                let _ = self
                    .clip_handle
                    .record_capture(ClipboardCapture::Text(sample.into()));
            }
            MonkeyOp::InjectClipImage => {
                let png = sample_png_bytes(40, 200, 110);
                let byte_len = png.len();
                let _ = self.clip_handle.record_capture(ClipboardCapture::Image {
                    payload: CapturedImagePayload::InMemory(png),
                    width: 4,
                    height: 4,
                    byte_len,
                });
            }
            MonkeyOp::InjectClipLargeImageSubprocess => {
                let stage = self.storage_root.join(format!(
                    "stage-large-{}.png",
                    DIR_COUNTER.fetch_add(1, Ordering::Relaxed)
                ));
                let bytes = large_1m_png_bytes();
                if std::fs::write(&stage, bytes).is_ok() {
                    let _ = self.clip_handle.record_capture(ClipboardCapture::Image {
                        payload: CapturedImagePayload::StagedFile(stage),
                        width: 1024,
                        height: 1024,
                        byte_len: bytes.len(),
                    });
                }
            }
            MonkeyOp::InjectClipBadOrFallbackImage(v) => {
                if v % 2 == 0 {
                    // 损坏图片字节 -> G4 Capturing --(capture_failed)--> Idle
                    let _ = self.clip_handle.record_capture(ClipboardCapture::Image {
                        payload: CapturedImagePayload::InMemory(b"not-a-png".to_vec()),
                        width: 4,
                        height: 4,
                        byte_len: 9,
                    });
                } else {
                    // 子进程失败回退路径 -> G4 Capturing -> ThumbSubprocess --(thumb_timeout_or_error)--> Idle
                    let stage = self.storage_root.join(format!(
                        "stage-fallback-{}.png",
                        DIR_COUNTER.fetch_add(1, Ordering::Relaxed)
                    ));
                    let bytes = large_1m_png_bytes();
                    if std::fs::write(&stage, bytes).is_ok() {
                        self.clip_handle.set_thumb_helper_exe(Some(PathBuf::from(
                            "/nonexistent/sakana-helper",
                        )));
                        let _ = self.clip_handle.record_capture(ClipboardCapture::Image {
                            payload: CapturedImagePayload::StagedFile(stage),
                            width: 1024,
                            height: 1024,
                            byte_len: bytes.len(),
                        });
                        self.clip_handle
                            .set_thumb_helper_exe(Some(PathBuf::from(env!(
                                "CARGO_BIN_EXE_sakana"
                            ))));
                    }
                }
            }
            MonkeyOp::ProbeClipboardSkipSame => {
                // 触发真实 250ms 自写静默窗门控 -> G4 ChangeDetected --(skip_private_or_same)--> Idle
                pasteboard::mark_self_write();
                self.clip_handle.capture_if_changed();
            }
            MonkeyOp::InjectClipFiles => {
                let _ = self
                    .clip_handle
                    .record_capture(ClipboardCapture::Files(vec![
                        "/tmp/sakana-a.txt".into(),
                        "/tmp/sakana-b.png".into(),
                    ]));
            }
            MonkeyOp::TriggerMemoryTrim => {
                self.rt.update(|s, _tx| s.trim_memory());
            }
            MonkeyOp::PumpAsyncInOrder => {
                self.rt.frame(
                    std::time::Duration::from_millis(self.rt.state.core.query_debounce_ms())
                        .as_secs_f64()
                        + 0.001,
                );
                self.spawner.pump_in_order();
                self.drain_core_rx();
            }
            MonkeyOp::PumpAsyncOutOfOrder => {
                self.rt.frame(
                    std::time::Duration::from_millis(self.rt.state.core.query_debounce_ms())
                        .as_secs_f64()
                        + 0.001,
                );
                if self.spawner.pending_len() > 0 {
                    self.shadow.out_of_order_pumps += 1;
                }
                self.spawner.pump_reverse_order();
                self.drain_core_rx();
            }
            MonkeyOp::CancelInFlightActivation => {
                if self.rt.state.core.g5_node() == G5Node::Activating {
                    // 激活尚在途时强行关闭会话再泵回执 -> G5 Activating --(activation_stale)--> StaleDiscarded
                    self.rt.update(|s, tx| {
                        s.core.close_session();
                        s.after_core_change(true, tx);
                    });
                    self.spawner.pump_in_order();
                    self.drain_core_rx();
                }
            }
            MonkeyOp::InjectCorruptFiles => {
                self.shadow.corrupt_injections += 1;
                // 写入损坏扩展与损坏书签文件，验证热重载绝不 panic
                let _ = std::fs::write(
                    self.storage_root.join("extensions/corrupt.toml"),
                    "[[commands]\ninvalid = [unclosed",
                );
                let _ = std::fs::write(
                    self.fake_home.join("Library/Safari/Bookmarks.plist"),
                    b"not a valid plist \x00\xff",
                );
            }
            MonkeyOp::ColdRestart => {
                self.spawner.pump_in_order();
                self.drain_core_rx();
                self.cold_restart();
            }
            MonkeyOp::ResizeAndFlipTheme(v) => {
                const CASES: &[(f32, f32, f32, bool)] = &[
                    (480.0, 320.0, 1.0, true),
                    (680.0, 440.0, 2.0, true),
                    (680.0, 440.0, 2.0, false),
                    (820.0, 520.0, 1.5, false),
                    (360.0, 260.0, 1.0, true),
                    (960.0, 600.0, 2.0, false),
                ];
                let (w, h, scale, dark) = CASES[(v as usize) % CASES.len()];
                self.vp = (w, h);
                self.scale = scale;
                self.dark = dark;
                self.rt.set_viewport(self.vp, self.scale);
            }
            MonkeyOp::RecoverToSafeBase => {
                self.spawner.pump_in_order();
                self.drain_core_rx();
                self.rt.update(|s, tx| {
                    if s.core.in_settings() {
                        s.core.dismiss_settings();
                    } else {
                        s.core.close_session();
                    }
                    s.after_core_change(true, tx);
                });
            }
        }

        // 驱动一帧并全量校验 L3 + L5 不变量
        self.rt.frame(1.0 / 60.0);
        self.assert_live_invariants(step_ctx);

        // 模态交互对账：Space 确认后前缀必须消失；普通编辑绝不能改写数据域。
        if let Some((expected_module, expected_query)) = expected_entry {
            let session = self.rt.state.core.session().expect("search session");
            assert_eq!(
                session.active_module.as_str(),
                expected_module,
                "{step_ctx}: trigger Space routed to wrong modality"
            );
            assert_eq!(
                session.raw_input, expected_query,
                "{step_ctx}: trigger prefix was not consumed"
            );
            assert_eq!(self.rt.state.query.text, session.raw_input);
            self.shadow.modal_entries += 1;
        }
        if let Some(expected_module) = locked_modality {
            let session = self.rt.state.core.session().expect("search session");
            assert_eq!(
                session.active_module, expected_module,
                "{step_ctx}: ordinary query editing escaped latched modality"
            );
            self.shadow.modal_lock_checks += 1;
            if op == MonkeyOp::Backspace
                && before_query
                    .as_ref()
                    .is_some_and(|(_, query)| query.is_empty())
            {
                assert_eq!(session.raw_input, "");
                self.shadow.modal_empty_deletes += 1;
            }
        }
    }

    fn assert_live_invariants(&mut self, ctx: &str) {
        self.harvest_transitions(ctx);
        let s = &self.rt.state;
        let g1 = s.g1_node();
        let g2 = s.g2_node();
        let g3 = s.g3_node();
        if let Some(prev) = self.shadow.last_g1 {
            self.shadow.seen_g1_edges.insert((prev, g1));
        }
        if let Some(prev) = self.shadow.last_g2 {
            self.shadow.seen_g2_edges.insert((prev, g2));
        }
        self.shadow.last_g1 = Some(g1);
        self.shadow.last_g2 = Some(g2);
        self.shadow.seen_g1.insert(g1);
        self.shadow.seen_g2.insert(g2);
        self.shadow.seen_g3.insert(g3);

        let diag = || s.core.graph_trace().format_diagnostics(15);

        // I1: G1 <-> G2 表面-焦点对齐
        match g1 {
            G1Node::Hidden => assert_eq!(
                g2,
                G2Node::Inactive,
                "{ctx}: Hidden paired with {g2:?}\n{}",
                diag()
            ),
            G1Node::Settings => assert!(
                matches!(
                    g2,
                    G2Node::SettingsNav | G2Node::SettingsTextEdit | G2Node::HotkeyCapture
                ),
                "{ctx}: Settings paired with {g2:?}\n{}",
                diag()
            ),
            _ => assert!(
                matches!(
                    g2,
                    G2Node::SearchInput | G2Node::ActionMenuOverlay | G2Node::InlinePromptOverlay
                ),
                "{ctx}: Search {g1:?} paired with {g2:?}\n{}",
                diag()
            ),
        }

        // I2: G1::Hidden <-> G3::Restored & preedit OnExit 不变量
        if g1 == G1Node::Hidden {
            assert_eq!(
                g3,
                G3Node::Restored,
                "{ctx}: Hidden leaked IME state {g3:?}\n{}",
                diag()
            );
            assert!(
                s.active_preedit().is_empty(),
                "{ctx}: Hidden leaked preedit"
            );
        }
        assert_eq!(
            !s.active_preedit().is_empty(),
            g3 == G3Node::ImeComposing,
            "{ctx}: active_preedit={:?} mismatches g3={g3:?}",
            s.active_preedit()
        );

        // I3: 离开 Settings 时瞬态设置编辑态必须归零
        if g1 != G1Node::Settings {
            assert!(
                !s.capturing_hotkey && s.editing_setting.is_none(),
                "{ctx}: settings transient state leaked into {g1:?}"
            );
        }

        // I4: 渲染快照与选区边界 + 跨模态行隔离（不允许在剪贴板模态展示旧应用行！）
        if let Some(sel) = s.selected {
            assert!(
                sel < s.rows.len(),
                "{ctx}: selected {sel} >= rows.len() {}",
                s.rows.len()
            );
        }
        assert!(
            s.scroll_offset <= s.rows.len(),
            "{ctx}: scroll_offset {} > rows.len() {}",
            s.scroll_offset,
            s.rows.len()
        );
        if let Some(sess) = s.core.session() {
            let expected_badge = match sess.active_module.as_str() {
                "clipboard" => Some("剪贴板"),
                "favorites" => Some("收藏夹"),
                "ext" => Some("扩展"),
                _ => None,
            };
            assert_eq!(
                s.modal_badge.as_deref(),
                expected_badge,
                "{ctx}: modal_badge {:?} != expected {:?}",
                s.modal_badge,
                expected_badge
            );
            if sess.query_deferred {
                assert!(
                    sess.query_participants.is_empty()
                        && sess.pending_query_modules.is_empty()
                        && sess.results_pending,
                    "{ctx}: deferred query has inconsistent dispatch state"
                );
            }
            if sess.active_module.as_str() != "app" && !sess.query_deferred {
                assert_eq!(
                    sess.query_participants.as_slice(),
                    std::slice::from_ref(&sess.active_module),
                    "{ctx}: non-default modality queried another module"
                );
                assert!(
                    sess.results.iter().all(|item| item
                        .owner()
                        .is_none_or(|owner| owner == &sess.active_module)),
                    "{ctx}: rendered results belong to a different modality"
                );
            }
            if sess.pending_query_modules.is_empty()
                && !sess.results_pending
                && let Some(expected) =
                    expected_result_fragment(sess.active_module.as_str(), &sess.raw_input)
            {
                assert!(
                    s.rows.iter().any(|row| row.title.contains(expected)),
                    "{ctx}: settled {}/{} query {:?} did not find expected result {expected:?}; rows={:?}",
                    sess.active_module,
                    sess.generation,
                    sess.raw_input,
                    s.rows
                        .iter()
                        .map(|row| row.title.as_ref())
                        .collect::<Vec<_>>()
                );
                self.shadow.result_oracles += 1;
            }
        }

        // I5: 内存上界守恒（GPU 图标缓存 <= 96，隐藏后必须为 0；状态轨迹环 <= 128）
        assert!(
            s.icon_cache.len() <= 96,
            "{ctx}: icon_cache exceeded 96: {}",
            s.icon_cache.len()
        );
        if g1 == G1Node::Hidden {
            assert_eq!(
                s.icon_cache.len(),
                0,
                "{ctx}: icon_cache not cleared on Hidden"
            );
        }
        assert!(s.core.graph_trace().len() <= 128);

        // I6: L5 Rune 布局、文本截断/溢出、交互元素重叠、键唯一性与无障碍审计
        let elements = self.rt.elements();
        let layout_issues = layout_violations(&elements, self.vp);
        assert!(
            layout_issues.is_empty(),
            "{ctx}: Rune layout violations:\n{}",
            layout_issues.join("\n")
        );
        let mut live_keys = HashSet::new();
        let mut result_row_rects: Vec<(String, [f32; 4])> = Vec::new();
        let mut action_row_rects: Vec<(String, [f32; 4])> = Vec::new();
        for el in elements {
            let [x, y, w, h] = el.visible;
            assert!(
                x.is_finite()
                    && y.is_finite()
                    && w.is_finite()
                    && h.is_finite()
                    && w >= 0.0
                    && h >= 0.0,
                "{ctx}: invalid rect {:?} for key={:?}",
                el.visible,
                el.key
            );
            if !el.exiting
                && let Some(k) = el.key.as_deref()
            {
                assert!(
                    live_keys.insert(k.to_owned()),
                    "{ctx}: duplicate live Rune element key `{k}`"
                );
                if k == "sakana-shell" && w > 0.0 && h > 0.0 {
                    assert!(
                        x >= -1.0
                            && y >= -1.0
                            && x + w <= self.vp.0 + 1.0
                            && y + h <= self.vp.1 + 1.0,
                        "{ctx}: sakana-shell rect {:?} escaped viewport {:?}",
                        el.visible,
                        self.vp
                    );
                } else if k.starts_with("result-row-") && w > 0.0 && h > 0.0 {
                    result_row_rects.push((k.to_owned(), el.visible));
                } else if k.starts_with("action-row-") && w > 0.0 && h > 0.0 {
                    action_row_rects.push((k.to_owned(), el.visible));
                }
            }
        }
        for group in [&mut result_row_rects, &mut action_row_rects] {
            if group.len() >= 2 {
                group.sort_by(|a, b| a.1[1].total_cmp(&b.1[1]));
                for pair in group.windows(2) {
                    let (k1, r1) = &pair[0];
                    let (k2, r2) = &pair[1];
                    assert!(
                        r1[1] + r1[3] <= r2[1] + 0.5,
                        "{ctx}: sibling UI rows overlapped! {k1}={r1:?} vs {k2}={r2:?}"
                    );
                }
                self.shadow.overlap_checks += 1;
            }
        }
        let a11y = self.rt.accessibility_tree();
        let has_action_dialog = a11y
            .nodes
            .iter()
            .any(|(_, n)| n.role() == Role::Dialog && n.label() == Some("动作菜单"));
        assert_eq!(
            has_action_dialog,
            g2 == G2Node::ActionMenuOverlay,
            "{ctx}: a11y action Dialog={has_action_dialog} vs g2={g2:?}"
        );
        let has_prompt_dialog = a11y
            .nodes
            .iter()
            .any(|(_, n)| n.role() == Role::Dialog && n.label() == Some("行内输入"));
        assert_eq!(
            has_prompt_dialog,
            g2 == G2Node::InlinePromptOverlay,
            "{ctx}: a11y prompt Dialog={has_prompt_dialog} vs g2={g2:?}"
        );
        if g2 == G2Node::InlinePromptOverlay {
            assert!(
                self.rt.find("inline-prompt-input").is_some(),
                "{ctx}: InlinePromptOverlay missing inline-prompt-input"
            );
            assert!(
                !s.query.focused && s.prompt_edit.focused,
                "{ctx}: InlinePromptOverlay focus mismatch: query={} prompt={}",
                s.query.focused,
                s.prompt_edit.focused
            );
        }
        if g1 == G1Node::Settings {
            assert!(
                self.rt.find("settings-view").is_some(),
                "{ctx}: Settings node missing settings-view element"
            );
        } else {
            assert!(
                self.rt.find("search-input").is_some(),
                "{ctx}: non-Settings node missing search-input element"
            );
        }
        self.shadow.geometry_audits += 1;
    }
}

fn build_stack(
    storage_root: &Path,
    apps_root: &Path,
    fake_home: &Path,
    recorded_effects: Arc<Mutex<Vec<CoreEffect>>>,
    paste_handoff_probes: Arc<AtomicUsize>,
    system_dark: bool,
) -> (
    Runtime<LauncherState>,
    Arc<ChaosSpawner>,
    ClipboardHandle,
    futures::channel::mpsc::UnboundedReceiver<CoreEvent>,
) {
    let spawner = Arc::new(ChaosSpawner::default());
    let clip = ClipboardModule::new();
    let clip_handle = clip.handle();
    clip_handle.set_thumb_helper_exe(Some(PathBuf::from(env!("CARGO_BIN_EXE_sakana"))));
    let mut reg = ModuleRegistry::new();
    reg.register(Box::new(AppModule::with_roots(vec![
        apps_root.to_path_buf(),
    ])))
    .unwrap();
    reg.register(Box::new(clip)).unwrap();
    reg.register(Box::new(FavoritesModule::with_home(
        fake_home.to_path_buf(),
    )))
    .unwrap();
    reg.register(Box::new(ExtModule::new())).unwrap();

    let mut core = Core::new(
        CoreConfig {
            storage_root: storage_root.to_path_buf(),
            usage_file: Some(storage_root.join("usage.tsv")),
            settings_file: Some(storage_root.join("settings.tsv")),
            ..CoreConfig::default()
        },
        reg,
        spawner.clone(),
    )
    .expect("build core");
    core.register_wake_widget(Box::new(MonkeyWakeProvider));
    let rx = core.take_event_receiver();

    let mut state = LauncherState::new(core);
    let clip_trim = clip_handle.clone();
    state.set_trim_hook(Box::new(move || clip_trim.trim_memory()));
    let saved_ime: RefCell<Option<SavedInputSource>> = RefCell::new(None);
    state.set_effect_handler(Box::new(move |eff, eff_ctx, _tx| {
        match eff {
            CoreEffect::ShowLauncher => {
                if eff_ctx.force_english && saved_ime.borrow().is_none() {
                    *saved_ime.borrow_mut() = SavedInputSource::switch_to_english();
                }
            }
            CoreEffect::HideLauncher => {
                if let Some(prev) = saved_ime.borrow_mut().take() {
                    prev.restore();
                }
            }
            CoreEffect::PasteToPreviousApp => {
                // 只查询真实 AX 权限桥接，不在测试机向用户前台窗注入真实 Cmd+V。
                let _trusted = sakana_macos::paste::is_accessibility_trusted();
                paste_handoff_probes.fetch_add(1, Ordering::Relaxed);
            }
            _ => {}
        }
        recorded_effects.lock().unwrap().push(eff);
    }));

    let rt = App::new(AppSpec {
        poll: Some(|s: &mut LauncherState, _dt, tx| s.poll_ui(tx)),
        on_key: Some(|s: &mut LauncherState, ev, tx| s.handle_input_key(ev, tx)),
        ..AppSpec::without_init(
            "sakana-monkey",
            (WINDOW_WIDTH, WINDOW_HEIGHT),
            launcher_view,
        )
    })
    .on_ime(|s: &mut LauncherState, ime, tx| s.handle_ime(ime, tx))
    .with_state(state)
    .headless_runtime(
        (WINDOW_WIDTH, WINDOW_HEIGHT),
        Env {
            system_dark,
            scale: 2.0,
        },
    );

    (rt, spawner, clip_handle, rx)
}

fn replay_ops(ops: &[MonkeyOp]) -> Result<ShadowModel, String> {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut env = LiveMonkeyEnv::new("replay");
        for (idx, &op) in ops.iter().enumerate() {
            env.execute(op, &format!("replay_step={idx} op={op:?}"));
        }
        env.shadow
    }));
    match result {
        Ok(shadow) => Ok(shadow),
        Err(payload) => {
            let msg = if let Some(s) = payload.downcast_ref::<&str>() {
                (*s).to_owned()
            } else if let Some(s) = payload.downcast_ref::<String>() {
                s.clone()
            } else {
                "unknown panic".to_owned()
            };
            Err(msg)
        }
    }
}

fn state_aware_weights(env: &LiveMonkeyEnv) -> Vec<u64> {
    let s = &env.rt.state;
    let g1 = s.g1_node();
    let g2 = s.g2_node();
    let has_rows = !s.rows.is_empty();
    let has_pending = env.spawner.pending_len() > 0 || s.core.has_deferred_query();
    let hit = |sg: SubgraphId, from: &str, act: &str, to: &str| -> bool {
        env.shadow
            .hit_declared_edges
            .get(&sg)
            .is_some_and(|set| set.contains(&(from.to_owned(), act.to_owned(), to.to_owned())))
    };
    let need_pin = !hit(
        SubgraphId::G1SurfaceModal,
        "SearchClipboard",
        "toggle_pin_favorite",
        "SearchClipboard",
    );
    let need_del = !hit(
        SubgraphId::G1SurfaceModal,
        "SearchClipboard",
        "delete_clip_item",
        "SearchClipboard",
    );
    let need_unpin = !hit(
        SubgraphId::G1SurfaceModal,
        "SearchFavorites",
        "remove_pinned",
        "SearchFavorites",
    );
    let need_prompt = !env.shadow.seen_g2.contains(&G2Node::InlinePromptOverlay)
        || !hit(
            SubgraphId::G2FocusOverlay,
            "InlinePromptOverlay",
            "prompt_submit",
            "SearchInput",
        )
        || !hit(
            SubgraphId::G2FocusOverlay,
            "InlinePromptOverlay",
            "prompt_cancel",
            "SearchInput",
        )
        || !hit(
            SubgraphId::G2FocusOverlay,
            "InlinePromptOverlay",
            "open_settings",
            "SettingsNav",
        );

    ALL_MONKEY_OPS
        .iter()
        .map(|op| match (g1, g2, op) {
            // Hidden 态：高概率唤起各模态与设置，同时保留低权重越权/IME探针
            (
                G1Node::Hidden,
                _,
                MonkeyOp::OpenSession
                | MonkeyOp::OpenWithClipboard
                | MonkeyOp::OpenWithFavorites
                | MonkeyOp::OpenWithExt
                | MonkeyOp::OpenSettings
                | MonkeyOp::HotkeyToggle,
            ) => 12,
            (
                G1Node::Hidden,
                _,
                MonkeyOp::InjectClipText(_)
                | MonkeyOp::InjectClipImage
                | MonkeyOp::InjectClipLargeImageSubprocess
                | MonkeyOp::InjectClipBadOrFallbackImage(_)
                | MonkeyOp::ProbeClipboardSkipSame
                | MonkeyOp::InjectClipFiles,
            ) => 5,
            (G1Node::Hidden, _, MonkeyOp::ColdRestart | MonkeyOp::InjectCorruptFiles) => 2,
            (G1Node::Hidden, _, _) => 1,

            // Settings 态：重点压测 SettingsNav / SettingsTextEdit / HotkeyCapture
            (G1Node::Settings, G2Node::HotkeyCapture, MonkeyOp::SettingsHotkeyPress(_)) => 18,
            (
                G1Node::Settings,
                G2Node::HotkeyCapture,
                MonkeyOp::KeyEscape | MonkeyOp::KeyCmdComma | MonkeyOp::FocusLost,
            ) => 10,
            (G1Node::Settings, G2Node::SettingsTextEdit, MonkeyOp::FocusLost)
                if !hit(
                    SubgraphId::G2FocusOverlay,
                    "SettingsTextEdit",
                    "deactivate",
                    "Inactive",
                ) =>
            {
                48
            }
            (G1Node::Settings, G2Node::SettingsTextEdit, MonkeyOp::KeyEscape)
                if !hit(
                    SubgraphId::G2FocusOverlay,
                    "SettingsTextEdit",
                    "cancel_inline_edit",
                    "SettingsNav",
                ) =>
            {
                48
            }
            (
                G1Node::Settings,
                G2Node::SettingsTextEdit,
                MonkeyOp::TypeChar(_)
                | MonkeyOp::Backspace
                | MonkeyOp::PasteIntoRuntime(_)
                | MonkeyOp::KeyEnter
                | MonkeyOp::KeyEscape
                | MonkeyOp::FocusLost,
            ) => 20,
            (G1Node::Settings, G2Node::SettingsNav, MonkeyOp::SettingsActivateRow)
                if s.settings_model().is_some_and(|m| {
                    m.rows.get(m.selected).is_some_and(|r| {
                        matches!(
                            r.kind,
                            sakana_protocol::SettingKind::String
                                | sakana_protocol::SettingKind::Integer { .. }
                                | sakana_protocol::SettingKind::Path
                        )
                    })
                }) =>
            {
                48
            }
            (G1Node::Settings, G2Node::SettingsNav, MonkeyOp::SettingsActivateRow)
                if s.settings_model().is_some_and(|m| {
                    m.rows
                        .get(m.selected)
                        .is_some_and(|r| matches!(r.kind, sakana_protocol::SettingKind::Hotkey))
                }) =>
            {
                16
            }
            (G1Node::Settings, G2Node::SettingsNav, MonkeyOp::KeyDown) => 28,
            (
                G1Node::Settings,
                G2Node::SettingsNav,
                MonkeyOp::SettingsActivateRow | MonkeyOp::KeyLeftRight(_),
            ) => 10,
            (G1Node::Settings, G2Node::SettingsNav, MonkeyOp::KeyUp) => 3,
            (
                G1Node::Settings,
                _,
                MonkeyOp::KeyEscape | MonkeyOp::OpenWithClipboard | MonkeyOp::OpenWithFavorites,
            ) => 3,
            (G1Node::Settings, _, _) => 1,

            // ActionMenuOverlay 态：覆盖引导优先击中未访问的 收藏/删除/移出/行内别名浮层 边
            (_, G2Node::ActionMenuOverlay, MonkeyOp::KeyEnter)
                if s.action_menu_model().is_some_and(|m| {
                    m.rows.get(m.selected).is_some_and(|r| {
                        (need_prompt && r.label.contains("别名"))
                            || (need_pin && r.label.contains("收藏"))
                            || (need_del && r.label.contains("删除"))
                            || (need_unpin && r.label.contains("移出"))
                    })
                }) =>
            {
                72
            }
            (_, G2Node::ActionMenuOverlay, MonkeyOp::KeyDown)
                if s.action_menu_model().is_some_and(|m| {
                    m.rows.iter().skip(m.selected + 1).any(|r| {
                        (need_prompt && r.label.contains("别名"))
                            || (need_pin && r.label.contains("收藏"))
                            || (need_del && r.label.contains("删除"))
                            || (need_unpin && r.label.contains("移出"))
                    })
                }) =>
            {
                56
            }
            (
                _,
                G2Node::ActionMenuOverlay,
                MonkeyOp::ClickBackgroundRowProbe | MonkeyOp::PasteIntoRuntime(_),
            ) => 22,
            (_, G2Node::ActionMenuOverlay, MonkeyOp::KeyDown) => 18,
            (
                _,
                G2Node::ActionMenuOverlay,
                MonkeyOp::ClickActionMenuRow(_) | MonkeyOp::KeyEnter,
            ) => 8,
            (
                _,
                G2Node::ActionMenuOverlay,
                MonkeyOp::TypeChar(_) | MonkeyOp::KeyUp | MonkeyOp::KeyEscape | MonkeyOp::KeyTab,
            ) => 5,
            (_, G2Node::ActionMenuOverlay, _) => 1,

            // InlinePromptOverlay 态：覆盖引导优先走完 编辑/提交/取消/切设置/失焦 全部出边
            (_, G2Node::InlinePromptOverlay, MonkeyOp::TypeChar(_))
                if !hit(
                    SubgraphId::G2FocusOverlay,
                    "InlinePromptOverlay",
                    "prompt_edit",
                    "InlinePromptOverlay",
                ) =>
            {
                48
            }
            (_, G2Node::InlinePromptOverlay, MonkeyOp::KeyEnter)
                if !hit(
                    SubgraphId::G2FocusOverlay,
                    "InlinePromptOverlay",
                    "prompt_submit",
                    "SearchInput",
                ) =>
            {
                48
            }
            (_, G2Node::InlinePromptOverlay, MonkeyOp::KeyEscape)
                if !hit(
                    SubgraphId::G2FocusOverlay,
                    "InlinePromptOverlay",
                    "prompt_cancel",
                    "SearchInput",
                ) =>
            {
                48
            }
            (_, G2Node::InlinePromptOverlay, MonkeyOp::KeyCmdComma)
                if !hit(
                    SubgraphId::G2FocusOverlay,
                    "InlinePromptOverlay",
                    "open_settings",
                    "SettingsNav",
                ) =>
            {
                48
            }
            (_, G2Node::InlinePromptOverlay, MonkeyOp::FocusLost)
                if !hit(
                    SubgraphId::G2FocusOverlay,
                    "InlinePromptOverlay",
                    "deactivate",
                    "Inactive",
                ) =>
            {
                48
            }
            (
                _,
                G2Node::InlinePromptOverlay,
                MonkeyOp::ClickBackgroundRowProbe
                | MonkeyOp::PasteIntoRuntime(_)
                | MonkeyOp::TypeChar(_)
                | MonkeyOp::Backspace
                | MonkeyOp::KeyEnter
                | MonkeyOp::KeyEscape
                | MonkeyOp::KeyCmdComma
                | MonkeyOp::FocusLost,
            ) => 18,
            (
                _,
                G2Node::InlinePromptOverlay,
                MonkeyOp::KeyTab | MonkeyOp::KeyDown | MonkeyOp::KeyUp,
            ) => 5,
            (_, G2Node::InlinePromptOverlay, _) => 1,

            // SearchInput 态：有在途激活/查询时推动完成、乱序与陈旧取消竞态；有结果时深入 Tab/预览/IME/点击
            (_, G2Node::SearchInput, MonkeyOp::CancelInFlightActivation)
                if s.core.g5_node() == G5Node::Activating
                    && !hit(
                        SubgraphId::G5ExtAsyncTickets,
                        "Activating",
                        "activation_stale",
                        "StaleDiscarded",
                    ) =>
            {
                42
            }
            (_, G2Node::SearchInput, MonkeyOp::PumpAsyncInOrder)
                if s.core
                    .session()
                    .is_some_and(|sess| sess.activation_in_flight) =>
            {
                90
            }
            (_, G2Node::SearchInput, MonkeyOp::PumpAsyncInOrder) if has_pending => 36,
            (_, G2Node::SearchInput, MonkeyOp::PumpAsyncOutOfOrder) if has_pending => 12,
            (_, G2Node::SearchInput, MonkeyOp::Backspace)
                if s.core.session().is_some_and(|sess| {
                    sess.active_module.as_str() != "app" && sess.raw_input.chars().count() <= 1
                }) =>
            {
                40
            }
            (G1Node::SearchApp, G2Node::SearchInput, MonkeyOp::TypeChar(_))
                if s.core.session().is_some_and(|sess| {
                    matches!(sess.raw_input.as_str(), "c" | "cb" | "f" | "b" | "x")
                }) =>
            {
                28
            }
            (G1Node::SearchExt, G2Node::SearchInput, MonkeyOp::KeyEnter) if has_rows => 22,
            (_, G2Node::SearchInput, MonkeyOp::TypeTrigger(_)) => 18,
            (
                G1Node::SearchClipboard | G1Node::SearchFavorites,
                G2Node::SearchInput,
                MonkeyOp::KeyTab,
            ) if has_rows && (need_prompt || need_pin || need_del || need_unpin) => 52,
            (_, G2Node::SearchInput, MonkeyOp::KeyTab) if has_rows => 28,
            (
                _,
                G2Node::SearchInput,
                MonkeyOp::KeyDown
                | MonkeyOp::KeyUp
                | MonkeyOp::ClickVisibleRow
                | MonkeyOp::KeyEnter,
            ) if has_rows => 8,
            (
                _,
                G2Node::SearchInput,
                MonkeyOp::ImePreedit(_)
                | MonkeyOp::ImeCommit(_)
                | MonkeyOp::ImeUserSwitch
                | MonkeyOp::ImeCancelAndZombieCommit,
            ) => 7,
            (
                _,
                G2Node::SearchInput,
                MonkeyOp::SetQuery(_)
                | MonkeyOp::TypeChar(_)
                | MonkeyOp::OpenSettings
                | MonkeyOp::KeyCmdComma
                | MonkeyOp::OpenWithClipboard
                | MonkeyOp::OpenWithFavorites
                | MonkeyOp::OpenWithExt,
            ) => 6,
            (
                _,
                G2Node::SearchInput,
                MonkeyOp::PasteIntoRuntime(_)
                | MonkeyOp::WheelBurst
                | MonkeyOp::PointerDragAndCancel,
            ) => 4,
            (
                _,
                G2Node::SearchInput,
                MonkeyOp::InjectClipText(_)
                | MonkeyOp::InjectClipImage
                | MonkeyOp::InjectClipLargeImageSubprocess
                | MonkeyOp::InjectClipBadOrFallbackImage(_)
                | MonkeyOp::ProbeClipboardSkipSame
                | MonkeyOp::InjectClipFiles
                | MonkeyOp::TriggerMemoryTrim,
            ) => 4,
            _ => 2,
        })
        .collect()
}

fn run_smart_monkey_seed(seed: u64, steps: usize) -> ShadowModel {
    let mut rng = DeterministicRng::new(seed);
    let mut scheduler = CoverageGuidedScheduler::default();
    let mut env = LiveMonkeyEnv::new(&format!("seed-{seed}"));
    let mut trace_ops = Vec::with_capacity(steps);

    for step in 0..steps {
        let fp = env.state_fingerprint();
        scheduler.observe_state(&fp, env.compound_depth());
        let weights = state_aware_weights(&env);
        let idx = scheduler.pick_op(&fp, &weights, &mut rng);
        let op = materialize_op(ALL_MONKEY_OPS[idx], &mut rng);
        trace_ops.push(op);

        let ctx = format!("seed={seed} step={step} op={op:?}");
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            env.execute(op, &ctx);
        }));
        if let Err(payload) = res {
            let reason = payload
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| payload.downcast_ref::<&str>().map(|s| (*s).to_owned()))
                .unwrap_or_else(|| "panic".into());
            let diag = env.rt.state.core.graph_trace().format_diagnostics(20);
            let minimal = shrink_minimal(&trace_ops, 160, |cand| replay_ops(cand).is_err());
            panic!(
                "SMART MONKEY FOUND BUG!\nseed={seed} step={step}\nreason: {reason}\n\
                 minimal reproducer ({} -> {} ops): {minimal:#?}\n\
                 recent state-graph trace:\n{diag}",
                trace_ops.len(),
                minimal.len()
            );
        }
    }

    // 结束前验证归回安全静止态 + 检查严格覆盖深度
    env.execute(
        MonkeyOp::RecoverToSafeBase,
        &format!("seed={seed} teardown"),
    );
    assert_eq!(env.rt.state.g1_node(), G1Node::Hidden);
    assert_eq!(env.rt.state.g2_node(), G2Node::Inactive);
    assert_eq!(env.rt.state.g3_node(), G3Node::Restored);

    let report = scheduler.report();
    assert!(
        report.unique_states >= 35,
        "seed={seed}: smart monkey explored too few states ({}) | g1={:?} g2={:?} g3={:?}",
        report.unique_states,
        env.shadow.seen_g1,
        env.shadow.seen_g2,
        env.shadow.seen_g3,
    );
    assert!(
        report.max_compound_depth >= 4,
        "seed={seed}: smart monkey failed to reach 4D+ compound depth ({})",
        report.max_compound_depth
    );
    assert_eq!(
        env.shadow.seen_g1.len(),
        G1Node::ALL.len(),
        "seed={seed}: G1 missed nodes: {:?}",
        env.shadow.seen_g1
    );
    assert!(
        env.shadow.seen_g2.len() >= 5,
        "seed={seed}: G2 coverage too shallow: {:?}",
        env.shadow.seen_g2
    );
    assert!(
        env.shadow.seen_g3.len() >= 4,
        "seed={seed}: G3 missed nodes: {:?}",
        env.shadow.seen_g3
    );
    assert!(
        env.shadow.zombie_commits_blocked > 0,
        "seed={seed}: never tested zombie IME commit blocking"
    );
    assert!(
        env.shadow.modal_entries > 0,
        "seed={seed}: never entered a modality through trigger + Space"
    );
    assert!(
        env.shadow.modal_lock_checks > 0 && env.shadow.modal_empty_deletes > 0,
        "seed={seed}: never checked arbitrary modal input and deletion at empty query"
    );
    assert!(
        env.shadow.result_oracles > 0,
        "seed={seed}: never checked a settled search against expected results"
    );
    assert!(
        env.shadow.overlay_paste_probes + env.shadow.overlay_row_click_probes > 0,
        "seed={seed}: never tested ActionMenuOverlay adversarial probes"
    );
    eprintln!(
        "[monkey seed={seed}] states={} edges={} depth={} g1={}/{} g2={}/{} g3={}/{} g4={}/{} g5={}/{} \
         decl_edges=({}/{}/{}/{}/{}) zombie_blocked={} modal_entries={} modal_locks={} modal_empty_deletes={} result_oracles={} overlay_paste={} overlay_click={} ooo={} corrupt={} restarts={} geom_audits={}",
        report.unique_states,
        report.unique_edges,
        report.max_compound_depth,
        env.shadow.seen_g1.len(),
        G1Node::ALL.len(),
        env.shadow.seen_g2.len(),
        G2Node::ALL.len(),
        env.shadow.seen_g3.len(),
        G3Node::ALL.len(),
        env.shadow.seen_g4.len(),
        G4Node::ALL.len(),
        env.shadow.seen_g5.len(),
        G5Node::ALL.len(),
        env.shadow
            .hit_declared_edges
            .get(&SubgraphId::G1SurfaceModal)
            .map_or(0, BTreeSet::len),
        env.shadow
            .hit_declared_edges
            .get(&SubgraphId::G2FocusOverlay)
            .map_or(0, BTreeSet::len),
        env.shadow
            .hit_declared_edges
            .get(&SubgraphId::G3ImeLifecycle)
            .map_or(0, BTreeSet::len),
        env.shadow
            .hit_declared_edges
            .get(&SubgraphId::G4ClipboardMemory)
            .map_or(0, BTreeSet::len),
        env.shadow
            .hit_declared_edges
            .get(&SubgraphId::G5ExtAsyncTickets)
            .map_or(0, BTreeSet::len),
        env.shadow.zombie_commits_blocked,
        env.shadow.modal_entries,
        env.shadow.modal_lock_checks,
        env.shadow.modal_empty_deletes,
        env.shadow.result_oracles,
        env.shadow.overlay_paste_probes,
        env.shadow.overlay_row_click_probes,
        env.shadow.out_of_order_pumps,
        env.shadow.corrupt_injections,
        env.shadow.cold_restarts,
        env.shadow.geometry_audits,
    );
    env.shadow
}

#[test]
fn l3_l4_l5_smart_coverage_guided_monkey_full_stack() {
    let _pb_shared = PASTEBOARD_RWLOCK.read().unwrap_or_else(|e| e.into_inner());
    let steps: usize = std::env::var("SAKANA_MONKEY_STEPS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(600);

    if let Ok(raw) = std::env::var("SAKANA_MONKEY_SEED")
        && let Ok(seed) = raw.parse::<u64>()
    {
        let _ = run_smart_monkey_seed(seed, steps);
        return;
    }

    let mut union_g1 = BTreeSet::new();
    let mut union_g2 = BTreeSet::new();
    let mut union_g3 = BTreeSet::new();
    let mut union_g4 = BTreeSet::new();
    let mut union_g5 = BTreeSet::new();
    let mut union_declared: DeclaredEdgeCatalog = BTreeMap::new();
    let mut total_overlay_paste = 0usize;
    let mut total_overlay_click = 0usize;
    let mut total_ooo = 0usize;
    let mut total_corrupt = 0usize;
    let mut total_restarts = 0usize;
    let mut union_g1_edges = BTreeSet::new();
    let mut union_g2_edges = BTreeSet::new();
    let mut total_overlaps_checked = 0usize;
    for seed in [0x5A4A_1001u64, 0x5A4A_2002, 0x5A4A_3003, 0x5A4A_4004] {
        let shadow = run_smart_monkey_seed(seed, steps);
        union_g1.extend(shadow.seen_g1);
        union_g2.extend(shadow.seen_g2);
        union_g3.extend(shadow.seen_g3);
        union_g4.extend(shadow.seen_g4);
        union_g5.extend(shadow.seen_g5);
        for (sg, edges) in shadow.hit_declared_edges {
            union_declared.entry(sg).or_default().extend(edges);
        }
        union_g1_edges.extend(shadow.seen_g1_edges);
        union_g2_edges.extend(shadow.seen_g2_edges);
        total_overlay_paste += shadow.overlay_paste_probes;
        total_overlay_click += shadow.overlay_row_click_probes;
        total_ooo += shadow.out_of_order_pumps;
        total_corrupt += shadow.corrupt_injections;
        total_restarts += shadow.cold_restarts;
        total_overlaps_checked += shadow.overlap_checks;
    }
    assert_eq!(
        union_g1.len(),
        G1Node::ALL.len(),
        "union G1 missed nodes: {union_g1:?}"
    );
    assert_eq!(
        union_g2.len(),
        G2Node::ALL.len(),
        "union G2 missed nodes: {union_g2:?}"
    );
    assert_eq!(
        union_g3.len(),
        G3Node::ALL.len(),
        "union G3 missed nodes: {union_g3:?}"
    );
    assert_eq!(
        union_g4.len(),
        G4Node::ALL.len(),
        "union G4 missed nodes: {union_g4:?}"
    );
    assert!(
        union_g5.contains(&G5Node::Dormant)
            && union_g5.contains(&G5Node::QueryPending)
            && union_g5.contains(&G5Node::Activating)
            && union_g5.contains(&G5Node::StaleDiscarded),
        "union G5 missed core live nodes: {union_g5:?}"
    );
    assert!(
        union_g1_edges.len() >= 18,
        "union G1 edge coverage too shallow ({}): {union_g1_edges:?}",
        union_g1_edges.len()
    );
    assert!(
        union_g2_edges.len() >= 14,
        "union G2 edge coverage too shallow ({}): {union_g2_edges:?}",
        union_g2_edges.len()
    );

    let catalog = declared_edge_catalog();
    let mut total_hit = 0usize;
    let mut total_decl = 0usize;
    let mut summary_parts = Vec::new();
    for sg in [
        SubgraphId::G1SurfaceModal,
        SubgraphId::G2FocusOverlay,
        SubgraphId::G3ImeLifecycle,
        SubgraphId::G4ClipboardMemory,
        SubgraphId::G5ExtAsyncTickets,
    ] {
        let decl = &catalog[&sg];
        let hit = union_declared.get(&sg).map_or(0, BTreeSet::len);
        total_hit += hit;
        total_decl += decl.len();
        summary_parts.push(format!("{}:{hit}/{}", sg.code(), decl.len()));
        let missed: Vec<_> = decl
            .iter()
            .filter(|e| !union_declared.get(&sg).is_some_and(|s| s.contains(*e)))
            .collect();
        if !missed.is_empty() {
            eprintln!(
                "[declared-edge-missed {}] ({}): {missed:?}",
                sg.code(),
                missed.len()
            );
        }
    }
    eprintln!(
        "[declared-edge-summary] {} | TOTAL={total_hit}/{total_decl}",
        summary_parts.join(" ")
    );

    let g1_decl_hit = union_declared
        .get(&SubgraphId::G1SurfaceModal)
        .map_or(0, BTreeSet::len);
    let g2_decl_hit = union_declared
        .get(&SubgraphId::G2FocusOverlay)
        .map_or(0, BTreeSet::len);
    let g3_decl_hit = union_declared
        .get(&SubgraphId::G3ImeLifecycle)
        .map_or(0, BTreeSet::len);
    let g4_decl_hit = union_declared
        .get(&SubgraphId::G4ClipboardMemory)
        .map_or(0, BTreeSet::len);
    let g5_decl_hit = union_declared
        .get(&SubgraphId::G5ExtAsyncTickets)
        .map_or(0, BTreeSet::len);
    assert!(
        g1_decl_hit >= 35,
        "G1 declared-edge coverage too shallow: {g1_decl_hit}/41"
    );
    assert!(
        g2_decl_hit >= 25,
        "G2 declared-edge coverage too shallow: {g2_decl_hit}/32"
    );
    assert!(
        g3_decl_hit >= 11,
        "G3 declared-edge coverage too shallow: {g3_decl_hit}/13"
    );
    assert_eq!(
        g4_decl_hit, 11,
        "G4 declared-edge coverage must hit all 11/11 declared edges, got {g4_decl_hit}/11"
    );
    assert!(
        g5_decl_hit >= 7,
        "G5 declared-edge coverage too shallow in random walk: {g5_decl_hit}/9"
    );
    assert!(
        total_overlaps_checked > 0,
        "must audit sibling row geometry"
    );
    assert!(total_overlay_paste > 0 && total_overlay_click > 0);
    assert!(total_ooo > 0 && total_corrupt > 0 && total_restarts > 0);
}

#[test]
fn l4_targeted_cross_modal_stale_rows_and_settings_isolation() {
    let _pb_shared = PASTEBOARD_RWLOCK.read().unwrap_or_else(|e| e.into_inner());
    let mut env = LiveMonkeyEnv::new("targeted-cross-modal");
    // 1. 打开应用搜索并完成查询，此时展示应用结果
    env.execute(MonkeyOp::OpenSession, "open app");
    env.execute(MonkeyOp::PumpAsyncInOrder, "pump app");
    assert!(!env.rt.state.rows.is_empty(), "should have app rows");

    // 2. 切到剪贴板模态，但在异步结果到达前（results_pending=true）绝不能继续挂着应用行！
    env.execute(MonkeyOp::SetQuery(4), "switch to c ");
    assert_eq!(env.rt.state.g1_node(), G1Node::SearchClipboard);
    assert!(
        env.rt.state.rows.is_empty() || env.rt.state.rows.iter().all(|r| r.preview.is_some()),
        "CROSS-MODAL STALE ROW BUG: switched to SearchClipboard but stale App rows remained rendered: {:?}",
        env.rt
            .state
            .rows
            .iter()
            .map(|r| &r.title)
            .collect::<Vec<_>>()
    );

    // 3. 在 SearchClipboard 下尝试 UI 侧非法写入 S2Settings 必须被拒绝
    let err = env
        .rt
        .state
        .core
        .apply_setting_from_ui(KEY_FORCE_ENGLISH, SettingValue::Bool(false));
    assert!(
        err.is_err(),
        "apply_setting_from_ui must be denied outside Settings"
    );

    // 4. 在 ActionMenuOverlay 下，粘贴必须被拒绝、不能污染搜索输入
    env.execute(MonkeyOp::PumpAsyncInOrder, "pump clip");
    env.execute(MonkeyOp::KeyTab, "open action menu");
    assert_eq!(env.rt.state.g2_node(), G2Node::ActionMenuOverlay);
    env.execute(MonkeyOp::PasteIntoRuntime(0), "paste behind action menu");
    env.execute(
        MonkeyOp::ClickBackgroundRowProbe,
        "click background row behind action menu",
    );
}

#[test]
fn l3_clipboard_favorites_sync_and_cold_restart_persistence() {
    let _pb_shared = PASTEBOARD_RWLOCK.read().unwrap_or_else(|e| e.into_inner());
    let mut env = LiveMonkeyEnv::new("sync-cold-restart");
    // 1. 打开设置页关闭 force_english，验证持久化跨冷重启存活
    env.execute(MonkeyOp::OpenSettings, "open settings");
    env.rt.update(|s, tx| {
        s.core
            .apply_setting_from_ui(KEY_FORCE_ENGLISH, SettingValue::Bool(false))
            .expect("allowed in Settings");
        s.after_core_change(true, tx);
    });
    assert!(!env.rt.state.force_english());

    // 2. 注入一条新剪贴板条目并冷重启，验证 SQLite + settings.tsv 双双恢复
    let _ = env
        .clip_handle
        .record_capture(ClipboardCapture::Text("survives-cold-restart-token".into()));
    env.execute(MonkeyOp::ColdRestart, "cold restart");
    assert!(
        !env.rt.state.force_english(),
        "force_english must persist across restart"
    );

    env.execute(MonkeyOp::OpenWithClipboard, "open clipboard after restart");
    env.execute(MonkeyOp::PumpAsyncInOrder, "pump clipboard after restart");
    assert!(
        env.rt
            .state
            .rows
            .iter()
            .any(|r| r.title.contains("survives-cold-restart-token")),
        "SQLite clipboard history must survive cold restart"
    );
}

#[test]
fn l3_inline_prompt_alias_edit_clear_and_bidirectional_sync() {
    let _pb_shared = PASTEBOARD_RWLOCK.read().unwrap_or_else(|e| e.into_inner());
    let mut env = LiveMonkeyEnv::new("inline-prompt-alias");
    // 1. 打开剪贴板，置顶首条记录并打开“设置别名”行内输入浮层
    env.execute(MonkeyOp::OpenWithClipboard, "open clipboard");
    env.execute(MonkeyOp::PumpAsyncInOrder, "pump clipboard");
    assert!(!env.rt.state.rows.is_empty());

    // Tab -> 选到“收藏到统一收藏夹”（index 2）-> Enter
    env.execute(MonkeyOp::KeyTab, "open clip menu for pin");
    env.execute(MonkeyOp::KeyDown, "menu down 1");
    env.execute(MonkeyOp::KeyDown, "menu down 2");
    env.execute(MonkeyOp::KeyEnter, "activate pin");
    env.execute(MonkeyOp::PumpAsyncInOrder, "pump pin completion");
    env.execute(MonkeyOp::PumpAsyncInOrder, "pump pin refresh query");
    assert_eq!(env.rt.state.g2_node(), G2Node::SearchInput);

    // Tab -> 选到“设置别名”（index 3）-> Enter -> 进入 G2::InlinePromptOverlay
    env.execute(MonkeyOp::KeyTab, "open clip menu for alias");
    env.execute(MonkeyOp::KeyDown, "menu down 1");
    env.execute(MonkeyOp::KeyDown, "menu down 2");
    env.execute(MonkeyOp::KeyDown, "menu down 3");
    env.execute(MonkeyOp::KeyEnter, "activate edit alias");
    env.execute(MonkeyOp::PumpAsyncInOrder, "pump prompt open");
    assert_eq!(env.rt.state.g2_node(), G2Node::InlinePromptOverlay);

    // 浮层期间的粘贴与背景点击不得污染搜索输入或选区
    env.execute(MonkeyOp::ClickBackgroundRowProbe, "probe background click");
    env.rt.update(|s, _tx| {
        s.prompt_edit.clear();
        s.prompt_edit.text = "alpha-tag".into();
    });
    env.execute(MonkeyOp::KeyEnter, "submit clip alias");
    env.execute(MonkeyOp::PumpAsyncInOrder, "pump alias submit completion");
    env.execute(MonkeyOp::PumpAsyncInOrder, "pump alias refresh query");
    assert_eq!(env.rt.state.g2_node(), G2Node::SearchInput);

    // 在剪贴板与收藏夹均可凭 #alpha-tag 检索到该条目
    env.rt.update(|s, tx| {
        s.query.text = "alpha-tag".into();
        s.on_query_text_changed(tx);
    });
    env.execute(MonkeyOp::PumpAsyncInOrder, "query clip by alpha-tag");
    assert_eq!(env.rt.state.rows.len(), 1);

    env.rt.update(|s, tx| {
        s.dispatch_core_event(
            CoreEvent::Host(HostEvent::OpenWithInput("f alpha-tag".into())),
            tx,
        );
    });
    env.execute(MonkeyOp::PumpAsyncInOrder, "query fav by alpha-tag");
    assert_eq!(env.rt.state.rows.len(), 1);

    // 2. 在统一收藏夹侧行内改名为 beta-tag，验证反向同步回剪贴板并跨冷重启存活
    env.execute(MonkeyOp::KeyTab, "open fav menu for alias");
    // 置顶项的“修改 / 清除别名”在倒数第 2 项
    let alias_idx = env
        .rt
        .state
        .action_menu_model()
        .expect("fav menu")
        .rows
        .iter()
        .position(|r| r.label.contains("别名"))
        .expect("fav alias action");
    for _ in 0..alias_idx {
        env.execute(MonkeyOp::KeyDown, "fav menu down");
    }
    env.execute(MonkeyOp::KeyEnter, "activate fav alias prompt");
    env.execute(MonkeyOp::PumpAsyncInOrder, "pump fav prompt open");
    assert_eq!(env.rt.state.g2_node(), G2Node::InlinePromptOverlay);
    assert_eq!(env.rt.state.prompt_edit.text, "alpha-tag");

    env.rt.update(|s, _tx| {
        s.prompt_edit.text = "beta-tag".into();
    });
    env.execute(MonkeyOp::KeyEnter, "submit fav alias");
    env.execute(MonkeyOp::PumpAsyncInOrder, "pump fav alias submit");
    env.execute(MonkeyOp::PumpAsyncInOrder, "pump fav alias refresh");

    env.execute(MonkeyOp::ColdRestart, "cold restart after alias sync");
    env.rt.update(|s, tx| {
        s.dispatch_core_event(
            CoreEvent::Host(HostEvent::OpenWithInput("c beta-tag".into())),
            tx,
        );
    });
    env.execute(MonkeyOp::PumpAsyncInOrder, "query clip after cold restart");
    assert_eq!(
        env.rt.state.rows.len(),
        1,
        "Favorites alias edit must bidirectionally sync to Clipboard and survive cold restart"
    );
}

#[test]
fn l4_corrupt_persistent_files_never_overwritten_on_live_writes() {
    let _pb_shared = PASTEBOARD_RWLOCK.read().unwrap_or_else(|e| e.into_inner());
    let mut env = LiveMonkeyEnv::new("corrupt-non-overwrite");
    let settings_file = env.storage_root.join("settings.tsv");
    let pinned_file = env.storage_root.join("favorites/pinned.toml");
    let corrupt_settings = b"CORRUPT_HEADER\ncore.force_english\tfalse\n";
    let corrupt_pinned = b"[[items]\nbroken = [unclosed\x00";
    std::fs::write(&settings_file, corrupt_settings).unwrap();
    std::fs::write(&pinned_file, corrupt_pinned).unwrap();

    // 冷重启读入损坏文件后，刻意尝试修改设置与置顶收藏：磁盘原字节必须一比特都不变！
    env.execute(MonkeyOp::ColdRestart, "cold restart with corrupt files");

    env.execute(MonkeyOp::OpenSettings, "open settings");
    env.rt.update(|s, tx| {
        let _ = s
            .core
            .apply_setting_from_ui(KEY_FORCE_ENGLISH, SettingValue::Bool(false));
        s.after_core_change(true, tx);
    });
    assert_eq!(
        std::fs::read(&settings_file).unwrap(),
        corrupt_settings,
        "corrupt settings.tsv must NEVER be overwritten on commit"
    );

    env.execute(MonkeyOp::OpenWithClipboard, "open clipboard");
    env.execute(MonkeyOp::PumpAsyncInOrder, "pump clipboard");
    env.execute(MonkeyOp::KeyTab, "open clip menu");
    env.execute(MonkeyOp::KeyDown, "down 1");
    env.execute(MonkeyOp::KeyDown, "down 2");
    env.execute(MonkeyOp::KeyEnter, "try pin onto corrupt pinned.toml");
    env.execute(MonkeyOp::PumpAsyncInOrder, "pump failed pin");
    assert_eq!(
        std::fs::read(&pinned_file).unwrap(),
        corrupt_pinned,
        "corrupt pinned.toml must NEVER be overwritten on pin"
    );
    assert!(
        env.rt.state.error.is_some(),
        "failed write to corrupt pinned.toml should surface readable error"
    );
}

#[test]
fn l5_l0_script_timeout_recovery_keeps_launcher_usable() {
    let _pb_shared = PASTEBOARD_RWLOCK.read().unwrap_or_else(|e| e.into_inner());
    let mut env = LiveMonkeyEnv::new("ext-timeout");
    std::fs::write(
        env.storage_root.join("extensions/slow.toml"),
        r#"
[[commands]]
id = "slow-sleep"
title = "慢速超时脚本"
kind = "script"
program = "/bin/sleep"
args = ["3"]
timeout_ms = 200
"#,
    )
    .unwrap();

    env.rt.update(|s, tx| {
        s.dispatch_core_event(
            CoreEvent::Host(HostEvent::OpenWithInput("x 慢速超时脚本".into())),
            tx,
        );
    });
    env.execute(MonkeyOp::PumpAsyncInOrder, "query slow ext");
    assert_eq!(env.rt.state.rows.len(), 1);

    // 激活超时脚本：200ms 强杀回收，窗口保持可见可用且展示错误横幅
    env.execute(MonkeyOp::KeyEnter, "activate slow ext");
    env.execute(MonkeyOp::PumpAsyncInOrder, "pump slow ext timeout");
    assert_eq!(env.rt.state.g1_node(), G1Node::SearchExt);
    assert!(
        env.rt
            .state
            .error
            .as_deref()
            .is_some_and(|e| e.contains("超时")),
        "timeout error should be surfaced: {:?}",
        env.rt.state.error
    );
    assert!(
        !env.rt.state.core.session().unwrap().activation_in_flight,
        "activation_in_flight must reset after script timeout"
    );
    assert!(
        env.shadow.seen_g5.contains(&G5Node::ScriptTimedOut),
        "G5 ScriptTimedOut node must be recorded on timeout: {:?}",
        env.shadow.seen_g5
    );
    let g5_edges = env
        .shadow
        .hit_declared_edges
        .get(&SubgraphId::G5ExtAsyncTickets)
        .expect("G5 edges recorded");
    assert!(g5_edges.contains(&(
        "Activating".into(),
        "script_timeout".into(),
        "ScriptTimedOut".into()
    )));
    assert!(g5_edges.contains(&(
        "ScriptTimedOut".into(),
        "return_dormant".into(),
        "Dormant".into()
    )));

    // 超时后显式退出扩展模态，应用搜索仍完全正常；普通查询编辑不会隐式切换模态。
    env.execute(MonkeyOp::KeyEscape, "leave ext modality");
    env.execute(MonkeyOp::SetQuery(1), "recover search notes");
    env.execute(MonkeyOp::PumpAsyncInOrder, "pump notes after timeout");
    assert_eq!(env.rt.state.g1_node(), G1Node::SearchApp);
    assert!(!env.rt.state.rows.is_empty());
}

/// 生成 >=256 KiB 的高熵 PNG，用于验证 macOS ObjC `NSPasteboard` 大图流式直落盘（`StagedFile`）。
#[cfg(target_os = "macos")]
fn high_entropy_spill_png_bytes() -> Vec<u8> {
    let mut img = image::RgbaImage::new(384, 384);
    let mut rng = DeterministicRng::new(0x5A4A_B10B);
    for px in img.pixels_mut() {
        let v = rng.next_u64();
        *px = image::Rgba([
            (v & 0xff) as u8,
            ((v >> 8) & 0xff) as u8,
            ((v >> 16) & 0xff) as u8,
            255,
        ]);
    }
    let mut out = Vec::new();
    let mut cursor = std::io::Cursor::new(&mut out);
    img.write_to(&mut cursor, image::ImageFormat::Png)
        .expect("encode high-entropy spill png");
    assert!(
        out.len() >= pasteboard::IMAGE_SPILL_THRESHOLD_BYTES,
        "spill PNG must exceed 256 KiB threshold, got {}",
        out.len()
    );
    out
}

#[test]
fn l5_macos_native_bridge_headless_runtime_seam() {
    let _pb_exclusive = PASTEBOARD_RWLOCK.write().unwrap_or_else(|e| e.into_inner());

    let mut env = LiveMonkeyEnv::new("native-bridge-seam");

    // 1. launch 安全校验（即使在 dry_run 下也必须严格拦截危险协议与非法路径）
    assert!(sakana_macos::launch::open_url("javascript:alert(1)", None).is_err());
    assert!(sakana_macos::launch::open_url("https://example.com\n--evil", None).is_err());
    assert!(sakana_macos::launch::open_path(Path::new("")).is_err());
    assert!(sakana_macos::launch::open_path(Path::new("a\0b")).is_err());
    assert!(sakana_macos::launch::open_path(Path::new("-rf")).is_ok());

    // 2. IME / AX / Malloc 原生桥接安全调用（不抢焦、不弹系统权限框、不发送真实 Cmd+V）
    let saved_ime = SavedInputSource::switch_to_english();
    if let Some(s) = saved_ime {
        s.restore();
    }
    let _ax_trusted = sakana_macos::paste::is_accessibility_trusted();
    assert!(!sakana_macos::malloc::should_reexec(true, false, false));

    // 3. 250ms 自写静默窗门控（防止自身写回剪贴板触发回环捕获）
    pasteboard::mark_self_write();
    assert!(pasteboard::within_self_write_window());
    env.clip_handle.capture_if_changed();
    env.harvest_transitions("self_write_window_skip");
    let g4_edges = env
        .shadow
        .hit_declared_edges
        .get(&SubgraphId::G4ClipboardMemory)
        .expect("G4 edges after skip");
    assert!(g4_edges.contains(&(
        "ChangeDetected".into(),
        "skip_private_or_same".into(),
        "Idle".into()
    )));

    // 4. 在无头 Rune Runtime 下跑真实剪贴板多模态写入 -> 捕获 -> 渲染 -> 粘贴回流接缝
    #[cfg(target_os = "macos")]
    {
        let prev_text = match pasteboard::capture_snapshot(&env.storage_root.join("prev-stage")) {
            Some(ClipboardCapture::Text(t)) => Some(t),
            _ => None,
        };
        let wait_silence = || std::thread::sleep(std::time::Duration::from_millis(270));

        // 4a. 文本（含中文与 Emoji）往返真实 NSPasteboard -> ClipboardHandle -> 无头 Rune 渲染
        let token = format!("sakana-macos-seam-文本-🚀-{}", std::process::id());
        let cc_before = pasteboard::change_count();
        pasteboard::write_text(&token).expect("NSPasteboard write_text");
        assert!(pasteboard::change_count() > cc_before);
        assert!(!pasteboard::is_concealed());
        wait_silence();
        env.clip_handle.capture_if_changed();

        env.rt.update(|s, tx| {
            s.dispatch_core_event(
                CoreEvent::Host(HostEvent::OpenWithInput(format!("c {token}"))),
                tx,
            );
        });
        env.execute(MonkeyOp::PumpAsyncInOrder, "query macos pasteboard text");
        assert_eq!(env.rt.state.rows.len(), 1);
        assert!(env.rt.state.rows[0].title.contains("sakana-macos-seam"));

        // 4b. 小图 PNG 往返真实 NSPasteboard（NSImage/TIFFRepresentation -> InMemory 捕获）
        let small_png = sample_png_bytes(16, 180, 240);
        pasteboard::write_image_png_bytes(&small_png).expect("NSPasteboard write small PNG");
        wait_silence();
        env.clip_handle.capture_if_changed();

        // 4c. >256 KiB 大图 PNG 往返真实 NSPasteboard（ObjC 直接流式落盘 StagedFile！）
        let spill_png = high_entropy_spill_png_bytes();
        pasteboard::write_image_png_bytes(&spill_png).expect("NSPasteboard write spill PNG");
        wait_silence();
        let stage_dir = env.storage_root.join("objc-spill-stage");
        let captured = pasteboard::capture_snapshot(&stage_dir)
            .expect("macOS NSPasteboard must capture >256KiB PNG");
        match &captured {
            ClipboardCapture::Image {
                payload: CapturedImagePayload::StagedFile(p),
                width,
                height,
                ..
            } => {
                assert!(p.exists(), "ObjC spill file must exist on disk");
                assert_eq!((*width, *height), (384, 384));
            }
            other => panic!("expected ObjC StagedFile spill for >=256KiB PNG, got {other:?}"),
        }
        env.clip_handle
            .record_capture(captured)
            .expect("record spilled image");

        // 4d. 文件列表往返真实 NSPasteboard
        let sample_file = env.storage_root.join("pasteboard-sample.txt");
        std::fs::write(&sample_file, "hello").unwrap();
        let file_str = sample_file.to_string_lossy().into_owned();
        pasteboard::write_files(std::slice::from_ref(&file_str)).expect("NSPasteboard write_files");
        wait_silence();
        env.clip_handle.capture_if_changed();

        env.rt.update(|s, tx| {
            s.dispatch_core_event(
                CoreEvent::Host(HostEvent::OpenWithInput("c @file".into())),
                tx,
            );
        });
        env.execute(MonkeyOp::PumpAsyncInOrder, "query macos pasteboard files");
        assert!(
            env.rt
                .state
                .rows
                .iter()
                .any(|r| r.title.contains("pasteboard-sample.txt")),
            "macOS NSPasteboard file URL capture must render in headless Rune Runtime"
        );

        // 4e. 真实 macOS /System/Applications 只读扫描验证
        let sys_apps = sakana_macos::apps::discover_apps(&[PathBuf::from("/System/Applications")]);
        assert!(
            !sys_apps.is_empty(),
            "/System/Applications scan should find macOS system apps"
        );

        if let Some(orig) = prev_text {
            let _ = pasteboard::write_text(&orig);
        }
    }

    // 5. 验证在无头 Runtime 下激活剪贴板条目的 PasteToPreviousApp 宿主回流接线
    env.execute(MonkeyOp::OpenWithClipboard, "open clip for paste handoff");
    env.execute(MonkeyOp::PumpAsyncInOrder, "pump clip for paste handoff");
    assert!(!env.rt.state.rows.is_empty());
    let probes_before = env.paste_handoff_probes.load(Ordering::Relaxed);
    env.execute(MonkeyOp::KeyEnter, "activate clip item");
    env.execute(MonkeyOp::PumpAsyncInOrder, "pump clip paste handoff");
    assert_eq!(env.rt.state.g1_node(), G1Node::Hidden);
    assert!(
        env.paste_handoff_probes.load(Ordering::Relaxed) > probes_before,
        "PasteToPreviousApp native handoff hook must fire on clipboard activation"
    );
}

// =========================================================================
// 全量场景猴子测试扩展：
// 1) 双窗首次引导 + 初始化快捷键设置竞争压测（乱序回执、录制挂起、外部/自冲突、物理键捕获）
// 2) 应用图标异步提取 + 空白/损坏图拒收 + 隐藏回收/重载全链路压测
// 3) 设置中心 5 标签页 + 自定义收藏 + 剪贴板清理 + 启动器双向同步全场景压测
// =========================================================================

#[derive(Default)]
struct SimOsHotkeyState {
    next_id: u64,
    live: HashMap<u64, (String, Hotkey)>,
    external: HashMap<Hotkey, String>,
    hijacks_during_capture: usize,
}

#[derive(Clone, Default)]
struct SimOsHotkeyBackend {
    inner: Arc<Mutex<SimOsHotkeyState>>,
}

impl SimOsHotkeyBackend {
    fn reserve_external(&self, hk: Hotkey, owner: &str) {
        self.inner
            .lock()
            .unwrap()
            .external
            .insert(hk, owner.to_string());
    }

    fn live_count(&self) -> usize {
        self.inner.lock().unwrap().live.len()
    }

    fn live_map(&self) -> BTreeMap<String, Hotkey> {
        self.inner
            .lock()
            .unwrap()
            .live
            .values()
            .map(|(slot, hk)| (slot.clone(), *hk))
            .collect()
    }

    /// 模拟用户在系统任意位置按下某全局热键：若本应用当前仍在 OS 注册着该热键，则返回命中的槽位名。
    fn try_intercept_os_hotkey(&self, hk: &Hotkey, sw_capturing: bool) -> Option<String> {
        let mut g = self.inner.lock().unwrap();
        let hit = g
            .live
            .values()
            .find(|(_, bound)| bound == hk)
            .map(|(slot, _)| slot.clone());
        if hit.is_some() && sw_capturing {
            g.hijacks_during_capture += 1;
        }
        hit
    }

    fn hijacks_during_capture(&self) -> usize {
        self.inner.lock().unwrap().hijacks_during_capture
    }
}

impl HotkeyBackend for SimOsHotkeyBackend {
    type RegId = u64;

    fn register(&self, slot: &str, hotkey: &Hotkey) -> Result<Self::RegId, HotkeyBindError> {
        let mut g = self.inner.lock().unwrap();
        if g.external.contains_key(hotkey) {
            return Err(HotkeyBindError::Conflict);
        }
        if g.live.values().any(|(_, bound)| bound == hotkey) {
            return Err(HotkeyBindError::Conflict);
        }
        g.next_id += 1;
        let id = g.next_id;
        g.live.insert(id, (slot.to_string(), *hotkey));
        Ok(id)
    }

    fn unregister(&self, id: Self::RegId) {
        self.inner.lock().unwrap().live.remove(&id);
    }

    fn conflict_owner(&self, hotkey: &Hotkey) -> Option<String> {
        self.inner.lock().unwrap().external.get(hotkey).cloned()
    }
}

fn rects_intersect_monkey(a: [f32; 4], b: [f32; 4]) -> bool {
    a[0] < b[0] + b[2] && a[0] + a[2] > b[0] && a[1] < b[1] + b[3] && a[1] + a[3] > b[1]
}

fn assert_settings_window_chrome_healthy(rt: &Runtime<SettingsWindowState>, ctx: &str) {
    let layout_issues = layout_violations(
        &rt.elements(),
        (SETTINGS_WINDOW_WIDTH, SETTINGS_WINDOW_HEIGHT),
    );
    assert!(
        layout_issues.is_empty(),
        "{ctx}: settings Rune layout violations:\n{}",
        layout_issues.join("\n")
    );
    let chrome = settings_window_titlebar().mac_chrome(Chrome::DEFAULT);
    let lights = chrome
        .traffic_light_rects_in(SETTINGS_WINDOW_WIDTH, false)
        .expect("macOS traffic lights");
    let keys: &[&str] = match rt.state.mode {
        SettingsWindowMode::Onboarding(_) => &[
            "sw-ob-title",
            "sw-step-0",
            "sw-step-1",
            "sw-step-2",
            "sw-step-3",
        ],
        SettingsWindowMode::Settings => &[
            "sw-sidebar-brand",
            "sw-right-header",
            "sw-tab-general",
            "sw-reopen-onboarding",
        ],
    };
    for &k in keys {
        let Some((rect, _)) = rt.presented(k) else {
            panic!(
                "{ctx}: missing presented key {k} in mode {:?}",
                rt.state.mode
            );
        };
        assert!(
            rect[2] > 1.0 && rect[3] > 1.0,
            "{ctx}: collapsed rect for {k}: {rect:?}"
        );
        for (li, light) in lights.iter().enumerate() {
            assert!(
                !rects_intersect_monkey(rect, *light),
                "{ctx}: {k} {rect:?} overlaps traffic light #{li} {light:?}"
            );
        }
    }
}

fn click_sw_key(rt: &mut Runtime<SettingsWindowState>, key: &str) {
    rt.frame(0.0);
    if let Some((x, y)) = rt.find(key) {
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
    }
}

fn build_dual_window_diag(
    app_trim: &sakana_module_app::AppTrimHandle,
    clip: &ClipboardHandle,
    fav: &sakana_module_favorites::FavoritesHandle,
    ext: &sakana_module_ext::ExtHandle,
    force_fav: bool,
) -> SettingsDiagnostics {
    let cs = clip.stats();
    let fs = if force_fav {
        fav.force_rescan()
    } else {
        fav.scan_report()
    };
    let custom_favorites = favorites_store::load_custom(&fs.fav_dir)
        .into_iter()
        .map(|item| CustomFavoriteItemView {
            title: item.title,
            kind: match item.kind {
                FavoriteKind::Path => CustomFavKind::Path,
                FavoriteKind::Snippet => CustomFavKind::Snippet,
                FavoriteKind::Url | FavoriteKind::Image | FavoriteKind::Files => CustomFavKind::Url,
            },
            target: item.target,
            alias: item.alias,
        })
        .collect();
    let browser_sources = fs
        .browser_sources
        .into_iter()
        .map(|src| BrowserSourceInfo {
            browser_name: src.browser_name,
            profile: src.profile,
            count: src.count,
            permission_denied: false,
            parse_error: false,
        })
        .collect();
    SettingsDiagnostics {
        is_macos: true,
        ax_trusted: false,
        fda_granted: false,
        app_count: app_trim.app_count(),
        clipboard_total: cs.total_count,
        clipboard_favorites: cs.favorite_count,
        clipboard_bytes: cs.storage_bytes,
        pinned_count: fs.pinned_count,
        custom_favorites,
        browser_bookmark_count: fs.browser_bookmark_count,
        browser_sources,
        ext_count: ext.command_count(),
        ext_dir: ext.ext_dir().to_string_lossy().into_owned(),
    }
}

#[test]
fn l5_dual_window_onboarding_hotkey_race_monkey() {
    let _pb_shared = PASTEBOARD_RWLOCK.read().unwrap_or_else(|e| e.into_inner());
    let temp = TempDirGuard::new("onboarding-hotkey-race");
    let (storage_root, apps_dir, fake_home) = seed_fixtures(temp.path());

    let sim_os = SimOsHotkeyBackend::default();
    // 模拟 macOS 系统占用的外部热键：Spotlight (Cmd+Space) 与 Input Sources (Ctrl+Space)
    sim_os.reserve_external(
        Hotkey {
            modifiers: ProtoModifiers {
                ctrl: false,
                alt: false,
                shift: false,
                super_key: true,
            },
            key: ProtoKey::Space,
        },
        "Spotlight",
    );
    sim_os.reserve_external(
        Hotkey {
            modifiers: ProtoModifiers {
                ctrl: true,
                alt: false,
                shift: false,
                super_key: false,
            },
            key: ProtoKey::Space,
        },
        "Input Sources",
    );

    let hk_ctrl = Arc::new(HotkeyController::<SimOsHotkeyBackend>::new());
    hk_ctrl.attach_backend(sim_os.clone());

    let spawner = Arc::new(ChaosSpawner::default());
    let app_mod = AppModule::with_roots(vec![apps_dir]);
    let app_trim = app_mod.trim_handle();
    let clip_mod = ClipboardModule::new();
    let clip_handle = clip_mod.handle();
    let fav_mod = FavoritesModule::with_home(fake_home);
    let fav_handle = fav_mod.handle();
    let ext_mod = ExtModule::new();
    let ext_handle = ext_mod.handle();

    let mut reg = ModuleRegistry::new();
    reg.register(Box::new(app_mod)).unwrap();
    reg.register(Box::new(clip_mod)).unwrap();
    reg.register(Box::new(fav_mod)).unwrap();
    reg.register(Box::new(ext_mod)).unwrap();

    let c_main = Arc::clone(&hk_ctrl);
    let c_mod = Arc::clone(&hk_ctrl);
    let core = Core::new(
        CoreConfig {
            storage_root: storage_root.clone(),
            usage_file: Some(storage_root.join("usage.tsv")),
            settings_file: Some(storage_root.join("settings.tsv")),
            apply_hotkey: Some(Box::new(move |hk| c_main.apply(KEY_HOTKEY, *hk))),
            apply_module_hotkey: Some(Box::new(move |k, hk| {
                if k == KEY_CLIPBOARD_HOTKEY || k == KEY_FAVORITES_HOTKEY {
                    c_mod.apply(k, *hk)
                } else {
                    Ok(())
                }
            })),
            ..CoreConfig::default()
        },
        reg,
        spawner,
    )
    .unwrap();

    let initial_hk = core.hotkey();
    let initial_clip_hk = core.module_hotkey(KEY_CLIPBOARD_HOTKEY);
    let initial_fav_hk = core.module_hotkey(KEY_FAVORITES_HOTKEY);
    {
        let mut seed_slots = vec![(KEY_HOTKEY, initial_hk)];
        if let Some(hk) = initial_clip_hk {
            seed_slots.push((KEY_CLIPBOARD_HOTKEY, hk));
        }
        if let Some(hk) = initial_fav_hk {
            seed_slots.push((KEY_FAVORITES_HOTKEY, hk));
        }
        hk_ctrl.seed_desired(&seed_slots);
    }
    let initial_model = core.settings_snapshot();
    let initial_diag =
        build_dual_window_diag(&app_trim, &clip_handle, &fav_handle, &ext_handle, false);

    let mut launcher_rt = Runtime::new(
        LauncherState::new(core),
        launcher_view,
        (WINDOW_WIDTH, WINDOW_HEIGHT),
        Env::new(true, 2.0),
    );
    let launcher_hk = Arc::clone(&hk_ctrl);
    launcher_rt
        .state
        .set_hotkey_capture_hook(Box::new(move |cap| {
            let _ = launcher_hk.set_capture_suspended(cap);
        }));

    enum PendingLauncherJob {
        Action { ticket: u64, action: SettingsAction },
        ResumeCapture,
        BootInit,
    }
    struct PendingSwReply {
        ticket: u64,
        result: Result<SettingsRefreshPayload, String>,
    }

    let launcher_queue: Arc<Mutex<VecDeque<PendingLauncherJob>>> =
        Arc::new(Mutex::new(VecDeque::new()));
    let reply_queue: Arc<Mutex<VecDeque<PendingSwReply>>> = Arc::new(Mutex::new(VecDeque::new()));

    // 故意先将冷启动 BootInit 压入延迟队列（模拟首帧未执行完时用户就开始点击引导页与录制热键！）
    launcher_queue
        .lock()
        .unwrap()
        .push_back(PendingLauncherJob::BootInit);

    let mut sw_state = SettingsWindowState::new(
        SettingsWindowMode::Onboarding(OnboardingStep::WelcomePermissions),
        initial_model,
        initial_diag,
    );
    let lq_for_sw = Arc::clone(&launcher_queue);
    let hk_for_sw = Arc::clone(&hk_ctrl);
    sw_state.set_ticketed_action_handler(Box::new(move |ticket, action| {
        if let SettingsAction::SetHotkeyCapture(cap) = action {
            if cap {
                let _ = hk_for_sw.set_capture_suspended(true);
            } else {
                lq_for_sw
                    .lock()
                    .unwrap()
                    .push_back(PendingLauncherJob::ResumeCapture);
            }
            return Ok(SettingsActionOutcome::Pending);
        }
        lq_for_sw
            .lock()
            .unwrap()
            .push_back(PendingLauncherJob::Action { ticket, action });
        Ok(SettingsActionOutcome::Pending)
    }));

    let chrome = settings_window_titlebar().mac_chrome(Chrome::DEFAULT);
    let insets = ChromeInsets::new(chrome.titlebar_inset(), 0.0, SETTINGS_TITLEBAR_HEIGHT);
    let mut sw_rt = Runtime::new(
        sw_state,
        settings_window_view,
        (SETTINGS_WINDOW_WIDTH, SETTINGS_WINDOW_HEIGHT),
        Env::new(true, 2.0),
    );
    sw_rt.set_chrome_insets(insets);
    sw_rt.frame(0.0);

    let run_one_launcher_job = |launcher_rt: &mut Runtime<LauncherState>,
                                sw_rt: &mut Runtime<SettingsWindowState>,
                                job: PendingLauncherJob| {
        match job {
            PendingLauncherJob::BootInit => {
                let mut boot_slots = vec![(KEY_HOTKEY, initial_hk)];
                if let Some(hk) = initial_clip_hk {
                    boot_slots.push((KEY_CLIPBOARD_HOTKEY, hk));
                }
                if let Some(hk) = initial_fav_hk {
                    boot_slots.push((KEY_FAVORITES_HOTKEY, hk));
                }
                let boot_warns = hk_ctrl.init_boot(&boot_slots);
                let boot_warn = boot_warns.first().map(|(_, e)| e.clone());
                let model = launcher_rt.state.core.settings_snapshot();
                let diag = build_dual_window_diag(
                    &app_trim,
                    &clip_handle,
                    &fav_handle,
                    &ext_handle,
                    false,
                );
                sw_rt.update(|sw, _| sw.sync_snapshot_initial(model, diag, boot_warn));
            }
            PendingLauncherJob::ResumeCapture => {
                let _ = hk_ctrl.set_capture_suspended(false);
            }
            PendingLauncherJob::Action { ticket, action } => {
                let res: Result<SettingsRefreshPayload, String> = (|| {
                    let notice = match action {
                        SettingsAction::ApplySetting { key, value } => {
                            launcher_rt.state.core.apply_setting(&key, value)?;
                            Some("设置已保存并生效".into())
                        }
                        SettingsAction::CompleteOnboarding { .. } => {
                            launcher_rt.state.core.set_onboarding_completed(true);
                            None
                        }
                        _ => None,
                    };
                    let model = launcher_rt.state.core.settings_snapshot();
                    let diag = build_dual_window_diag(
                        &app_trim,
                        &clip_handle,
                        &fav_handle,
                        &ext_handle,
                        false,
                    );
                    Ok(SettingsRefreshPayload {
                        model,
                        diagnostics: diag,
                        notice,
                    })
                })();
                reply_queue.lock().unwrap().push_back(PendingSwReply {
                    ticket,
                    result: res,
                });
            }
        }
    };

    let candidate_physical: &[(PhysicalKeyCode, Mods)] = &[
        // macOS Option+Space / Option+Shift+V / Option+Shift+F / Cmd+K / Cmd+J / Ctrl+Alt+P
        (
            PhysicalKeyCode::Space,
            Mods {
                alt: true,
                ..Mods::default()
            },
        ),
        (
            PhysicalKeyCode::KeyV,
            Mods {
                alt: true,
                shift: true,
                ..Mods::default()
            },
        ),
        (
            PhysicalKeyCode::KeyF,
            Mods {
                alt: true,
                shift: true,
                ..Mods::default()
            },
        ),
        (
            PhysicalKeyCode::KeyK,
            Mods {
                alt: true,
                ..Mods::default()
            },
        ),
        (
            PhysicalKeyCode::KeyJ,
            Mods {
                ctrl: true,
                alt: true,
                ..Mods::default()
            },
        ),
        (
            PhysicalKeyCode::KeyP,
            Mods {
                alt: true,
                shift: true,
                ..Mods::default()
            },
        ),
        // 外部系统占用冲突（Spotlight / Input Sources）
        (
            PhysicalKeyCode::Space,
            Mods {
                logo: true,
                ..Mods::default()
            },
        ),
        (
            PhysicalKeyCode::Space,
            Mods {
                ctrl: true,
                ..Mods::default()
            },
        ),
        // 非法无修饰键 / 仅 Shift
        (PhysicalKeyCode::Space, Mods::default()),
        (
            PhysicalKeyCode::KeyA,
            Mods {
                shift: true,
                ..Mods::default()
            },
        ),
        // 纯修饰键与 Esc 取消
        (
            PhysicalKeyCode::AltLeft,
            Mods {
                alt: true,
                ..Mods::default()
            },
        ),
        (PhysicalKeyCode::Escape, Mods::default()),
    ];

    let hotkey_slots = [KEY_HOTKEY, KEY_CLIPBOARD_HOTKEY, KEY_FAVORITES_HOTKEY];
    let mut rng = DeterministicRng::new(0x5A4A_B007_0001);
    let mut stale_replies_dropped = 0usize;
    let mut os_probe_checks = 0usize;
    let mut successful_commits = 0usize;

    for step in 0..800 {
        let pick = rng.next_usize(100);
        if pick < 12 {
            // 引导步骤切换 / 重新开启引导
            let s_idx = rng.next_usize(4);
            sw_rt.update(|sw, _| sw.set_step(OnboardingStep::ALL[s_idx]));
        } else if pick < 22 {
            // 点击录制某热键槽位
            let slot = hotkey_slots[rng.next_usize(hotkey_slots.len())];
            sw_rt.update(|sw, tx| sw.toggle_hotkey_capture(slot, tx));
        } else if pick < 52 {
            // 向物理键捕获器投喂按键（含 Option+Space / 冲突 / 重复 / 松键）
            let (pk, mods) = candidate_physical[rng.next_usize(candidate_physical.len())];
            let pressed = rng.next_usize(5) != 0;
            let repeat = pressed && rng.next_usize(6) == 0;
            let before_seq = sw_rt.state.current_action_seq();
            sw_rt.update(|sw, tx| {
                let _ = sw.handle_physical_input(
                    &PhysicalInput::Key {
                        key: pk,
                        mods,
                        pressed,
                        repeat,
                        text: None,
                        consumed_mods: Mods::default(),
                    },
                    tx,
                );
            });
            if sw_rt.state.current_action_seq() > before_seq {
                successful_commits += 1;
            }
        } else if pick < 60 {
            // 录制期间模拟按下当前已绑定的 OS 热键 -> 严禁被系统截获弹出启动器！
            let capturing = sw_rt.state.capturing_hotkey_key.is_some();
            let desired = hk_ctrl.desired_snapshot();
            for hk in desired.values() {
                let intercepted = sim_os.try_intercept_os_hotkey(hk, capturing);
                if capturing {
                    assert!(
                        intercepted.is_none(),
                        "step {step}: OS hotkey {hk} hijacked input during capture! live={:?}",
                        sim_os.live_map()
                    );
                    os_probe_checks += 1;
                }
            }
        } else if pick < 68 {
            // 切到设置中心标签页或切换开关
            let tab = SettingsTab::ALL[rng.next_usize(SettingsTab::ALL.len())];
            sw_rt.update(|sw, _| {
                sw.mode = SettingsWindowMode::Settings;
                sw.select_tab(tab);
            });
        } else if pick < 74 {
            // 模拟窗口失焦或关闭（必须立刻退出录制并恢复全局热键）
            if rng.next_usize(2) == 0 {
                sw_rt.update(|sw, tx| sw.on_window_focus_lost(tx));
            } else {
                sw_rt.update(|sw, tx| sw.on_window_closed(tx));
            }
        } else if pick < 86 {
            // 消费 1 条 launcher 队列任务（保证 FIFO，模拟主事件循环）
            if let Some(job) = launcher_queue.lock().unwrap().pop_front() {
                run_one_launcher_job(&mut launcher_rt, &mut sw_rt, job);
            }
        } else if pick < 96 {
            // 故意以随机顺序（含 LIFO 乱序！）回推 settings 刷新快照，检验单调版本栅栏！
            let reply = {
                let mut q = reply_queue.lock().unwrap();
                if q.is_empty() {
                    None
                } else if rng.next_usize(2) == 0 {
                    q.pop_back()
                } else {
                    q.pop_front()
                }
            };
            if let Some(rep) = reply {
                let applied = sw_rt
                    .state
                    .apply_refresh_result_for_ticket(rep.ticket, rep.result);
                if !applied {
                    stale_replies_dropped += 1;
                }
            }
        } else {
            // 模拟迟到的二次冷启动同步或重新切回引导步骤 2
            let model = launcher_rt.state.core.settings_snapshot();
            let diag =
                build_dual_window_diag(&app_trim, &clip_handle, &fav_handle, &ext_handle, false);
            sw_rt.update(|sw, _| sw.sync_snapshot_initial(model, diag, None));
        }

        // 每 25 步做一次全界面渲染与交通灯零重叠审计
        if step % 25 == 0 {
            sw_rt.frame(1.0 / 60.0);
            assert_settings_window_chrome_healthy(&sw_rt, &format!("hotkey-race step {step}"));
        }
    }

    // 结束收尾：退出任意残余录制态，排空全部双窗队列
    sw_rt.update(|sw, tx| sw.on_window_closed(tx));
    while let Some(job) = launcher_queue.lock().unwrap().pop_front() {
        run_one_launcher_job(&mut launcher_rt, &mut sw_rt, job);
    }
    while let Some(rep) = reply_queue.lock().unwrap().pop_front() {
        let _ = sw_rt
            .state
            .apply_refresh_result_for_ticket(rep.ticket, rep.result);
    }

    // 核心不变量收尾审计：
    assert_eq!(
        sim_os.hijacks_during_capture(),
        0,
        "global hotkey must NEVER hijack keystrokes during hotkey capture"
    );
    assert!(
        os_probe_checks > 0 && successful_commits > 0,
        "monkey must exercise capture probes ({os_probe_checks}) and hotkey commits ({successful_commits})"
    );
    assert!(
        !hk_ctrl.is_suspended(),
        "hotkey controller must not remain suspended after capture exits"
    );
    let desired = hk_ctrl.desired_snapshot();
    let registered = hk_ctrl.registered_snapshot();
    assert_eq!(
        desired, registered,
        "after resume every desired slot must be live-registered"
    );
    assert_eq!(
        sim_os.live_count(),
        registered.len(),
        "zero leaked OS ShortcutIds allowed: live={:?}",
        sim_os.live_map()
    );
    assert_eq!(
        desired.get(KEY_HOTKEY).copied(),
        Some(launcher_rt.state.core.hotkey()),
        "Core core.hotkey must match HotkeyController desired state"
    );
    assert_eq!(
        desired.get(KEY_CLIPBOARD_HOTKEY).copied(),
        launcher_rt.state.core.module_hotkey(KEY_CLIPBOARD_HOTKEY),
        "Core clipboard hotkey must match HotkeyController"
    );
    assert_eq!(
        desired.get(KEY_FAVORITES_HOTKEY).copied(),
        launcher_rt.state.core.module_hotkey(KEY_FAVORITES_HOTKEY),
        "Core favorites hotkey must match HotkeyController"
    );
    // 验证 settings.tsv 落盘与内存完全一致（冷重启零漂移）
    let reloaded_settings = std::fs::read_to_string(storage_root.join("settings.tsv")).unwrap();
    assert!(
        reloaded_settings.contains(&launcher_rt.state.core.hotkey().to_string()),
        "settings.tsv must persist latest core.hotkey ({}), got:\n{reloaded_settings}",
        launcher_rt.state.core.hotkey()
    );
    let _ = stale_replies_dropped;
}

#[test]
fn l5_app_icon_async_pipeline_and_trim_reload_monkey() {
    let _pb_shared = PASTEBOARD_RWLOCK.read().unwrap_or_else(|e| e.into_inner());
    let temp = TempDirGuard::new("app-icon-pipeline");
    let storage_root = temp.path().join("storage");
    let apps_dir = temp.path().join("Applications");
    std::fs::create_dir_all(&storage_root).unwrap();
    std::fs::create_dir_all(&apps_dir).unwrap();

    let make_bundle = |name: &str, bid: &str, icns_data: Option<&[u8]>| {
        let b = apps_dir.join(format!("{name}.app"));
        std::fs::create_dir_all(b.join("Contents/Resources")).unwrap();
        std::fs::write(
            b.join("Contents/Info.plist"),
            format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleIdentifier</key><string>{bid}</string>
  <key>CFBundleDisplayName</key><string>{name}</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
</dict></plist>"#
            ),
        )
        .unwrap();
        if let Some(bytes) = icns_data {
            std::fs::write(b.join("Contents/Resources/AppIcon.icns"), bytes).unwrap();
        }
        b
    };

    let valid_icns = sample_icns_bytes();
    // 100% 全透明空白 PNG：必须被严格拒收且绝不污染磁盘缓存！
    let blank_png = {
        let img = image::RgbaImage::from_pixel(16, 16, image::Rgba([0, 0, 0, 0]));
        let mut out = Vec::new();
        let mut cur = std::io::Cursor::new(&mut out);
        img.write_to(&mut cur, image::ImageFormat::Png).unwrap();
        out
    };
    let mut blank_icns = Vec::new();
    blank_icns.extend_from_slice(b"icns");
    blank_icns.extend_from_slice(&((16 + blank_png.len()) as u32).to_be_bytes());
    blank_icns.extend_from_slice(b"ic07");
    blank_icns.extend_from_slice(&((8 + blank_png.len()) as u32).to_be_bytes());
    blank_icns.extend_from_slice(&blank_png);

    make_bundle("AlphaValid", "com.test.alpha", Some(&valid_icns));
    make_bundle("BetaValid", "com.test.beta", Some(&valid_icns));
    make_bundle("GammaBlank", "com.test.blank", Some(&blank_icns));
    make_bundle(
        "DeltaCorrupt",
        "com.test.corrupt",
        Some(b"not-a-valid-icns-buffer"),
    );
    make_bundle("EpsilonNoIcon", "com.test.noicon", None);

    let spawner = Arc::new(ChaosSpawner::default());
    let app_mod = AppModule::with_roots(vec![apps_dir]);
    let app_trim = app_mod.trim_handle();
    let mut reg = ModuleRegistry::new();
    reg.register(Box::new(app_mod)).unwrap();

    let mut core = Core::new(
        CoreConfig {
            storage_root: storage_root.clone(),
            ..CoreConfig::default()
        },
        reg,
        spawner.clone(),
    )
    .unwrap();
    let mut rx = core.take_event_receiver();

    let mut rt = Runtime::new(
        LauncherState::new(core),
        launcher_view,
        (WINDOW_WIDTH, WINDOW_HEIGHT),
        Env::new(true, 2.0),
    );
    let trim_for_ui = app_trim.clone();
    rt.state.set_trim_hook(Box::new(move || {
        trim_for_ui.trim_memory();
    }));

    let pump_all =
        |rt: &mut Runtime<LauncherState>,
         spawner: &ChaosSpawner,
         rx: &mut futures::channel::mpsc::UnboundedReceiver<CoreEvent>| {
            spawner.pump_in_order();
            for _ in 0..8 {
                let mut got = false;
                while let Ok(ev) = rx.try_recv() {
                    got = true;
                    rt.update(|s, tx| s.dispatch_core_event(ev, tx));
                }
                if !got {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(8));
            }
            rt.frame(1.0 / 60.0);
        };

    // 首次打开并等待后台图标线程完成提取
    rt.update(|s, tx| {
        s.dispatch_core_event(CoreEvent::Host(HostEvent::ShowRequested), tx);
    });
    for _ in 0..15 {
        pump_all(&mut rt, &spawner, &mut rx);
        let alpha_ready = rt.state.rows.iter().any(|r| {
            r.title.as_ref() == "AlphaValid" && matches!(r.icon, Some(ResultIcon::Raster(_)))
        });
        if alpha_ready {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    }

    // 随机压测 200 步：切换查询、隐藏回收缓存、重扫目录、重新打开并验证图标零变空
    let queries = ["", "alpha", "beta", "gamma", "delta", "epsilon", "valid"];
    let mut rng = DeterministicRng::new(0x1C05_9999);
    for step in 0..200 {
        match rng.next_usize(5) {
            0 => {
                // 隐藏 -> 触发 trim_memory() -> 再打开
                rt.update(|s, tx| {
                    s.dispatch_core_event(CoreEvent::Host(HostEvent::FocusLost), tx);
                });
                assert_eq!(
                    rt.state.icon_cache.len(),
                    0,
                    "hide must clear GPU PixelCache"
                );
                rt.update(|s, tx| {
                    s.dispatch_core_event(CoreEvent::Host(HostEvent::ShowRequested), tx);
                });
            }
            1 => {
                let q = queries[rng.next_usize(queries.len())];
                rt.update(|s, tx| {
                    s.core.input_changed(q.into());
                    s.after_core_change(true, tx);
                });
            }
            2 => {
                let _ = app_trim.rescan_now();
            }
            3 => {
                rt.state.trim_memory();
            }
            _ => {
                pump_all(&mut rt, &spawner, &mut rx);
            }
        }
        if step % 20 == 0 {
            rt.frame(1.0 / 60.0);
        }
    }

    // 最终稳态校验：有效应用 100% 加载出可见非空白图标 + PixelCache 命中；空白/损坏应用绝不产出空白光栅图
    rt.update(|s, tx| {
        s.dispatch_core_event(CoreEvent::Host(HostEvent::ShowRequested), tx);
        s.core.input_changed(String::new());
        s.after_core_change(true, tx);
    });
    for _ in 0..20 {
        pump_all(&mut rt, &spawner, &mut rx);
        let both_ready = ["AlphaValid", "BetaValid"].iter().all(|name| {
            rt.state
                .rows
                .iter()
                .any(|r| r.title.as_ref() == *name && matches!(r.icon, Some(ResultIcon::Raster(_))))
        });
        if both_ready {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    }

    for name in ["AlphaValid", "BetaValid"] {
        let row = rt
            .state
            .rows
            .iter()
            .find(|r| r.title.as_ref() == name)
            .unwrap_or_else(|| panic!("missing app {name}"));
        match &row.icon {
            Some(ResultIcon::Raster(img)) => {
                assert!(
                    sakana_macos::icon::has_visible_pixels(img),
                    "{name} icon must contain visible pixels"
                );
                assert!(
                    rt.state.lookup_pixels(img).is_some(),
                    "{name} icon must be uploaded into PixelCache"
                );
            }
            other => panic!("expected raster icon for {name}, got {other:?}"),
        }
    }
    #[cfg(not(target_os = "macos"))]
    for bad in ["GammaBlank", "DeltaCorrupt", "EpsilonNoIcon"] {
        let row = rt
            .state
            .rows
            .iter()
            .find(|r| r.title.as_ref() == bad)
            .unwrap_or_else(|| panic!("missing app {bad}"));
        assert!(
            row.icon.is_none(),
            "blank/corrupt app {bad} must NEVER produce a blank raster icon"
        );
    }

    // 校验磁盘缓存 icons-v3 目录内无任何全透明空白 PNG
    let icon_cache_dir = storage_root.join("cache/icons-v3");
    if let Ok(entries) = std::fs::read_dir(&icon_cache_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("png") {
                let bytes = std::fs::read(&path).unwrap();
                let img = sakana_macos::icns::decode_and_resize_rgba(&bytes, 64)
                    .expect("cached icon PNG must decode");
                assert!(
                    sakana_macos::icon::has_visible_pixels(&img),
                    "disk cache {} must never store a blank transparent PNG",
                    path.display()
                );
            }
        }
    }
}

#[test]
fn l5_settings_center_full_workflow_monkey() {
    let _pb_shared = PASTEBOARD_RWLOCK.read().unwrap_or_else(|e| e.into_inner());
    let temp = TempDirGuard::new("settings-center-workflow");
    let (storage_root, apps_dir, fake_home) = seed_fixtures(temp.path());

    let spawner = Arc::new(ChaosSpawner::default());
    let app_mod = AppModule::with_roots(vec![apps_dir]);
    let app_trim = app_mod.trim_handle();
    let clip_mod = ClipboardModule::new();
    let clip_handle = clip_mod.handle();
    let fav_mod = FavoritesModule::with_home(fake_home);
    let fav_handle = fav_mod.handle();
    let ext_mod = ExtModule::new();
    let ext_handle = ext_mod.handle();

    let mut reg = ModuleRegistry::new();
    reg.register(Box::new(app_mod)).unwrap();
    reg.register(Box::new(clip_mod)).unwrap();
    reg.register(Box::new(fav_mod)).unwrap();
    reg.register(Box::new(ext_mod)).unwrap();

    let mut core = Core::new(
        CoreConfig {
            storage_root: storage_root.clone(),
            usage_file: Some(storage_root.join("usage.tsv")),
            settings_file: Some(storage_root.join("settings.tsv")),
            ..CoreConfig::default()
        },
        reg,
        spawner.clone(),
    )
    .unwrap();
    let mut rx = core.take_event_receiver();

    // 预写入 3 条剪贴板历史，并通过真实 Core `⌘P` 快捷键把 Beta 置顶为永久收藏（检验清理非收藏绝不删收藏）
    clip_handle
        .record_capture(ClipboardCapture::Text("普通剪贴板条目 Alpha".into()))
        .unwrap();
    clip_handle
        .record_capture(ClipboardCapture::Text("永久保留的收藏片段 Beta".into()))
        .unwrap();
    clip_handle
        .record_capture(ClipboardCapture::Text("普通剪贴板条目 Gamma".into()))
        .unwrap();
    core.open_with_input("c 永久保留的收藏片段 Beta".into());
    spawner.pump_in_order();
    while let Ok(ev) = rx.try_recv() {
        core.handle_event(ev);
    }
    assert!(
        core.activate_selected_shortcut(ProtoShortcut::cmd(ProtoKey::Char('p'))),
        "Cmd+P must pin Beta as permanent favorite"
    );
    spawner.pump_in_order();
    while let Ok(ev) = rx.try_recv() {
        core.handle_event(ev);
    }
    core.close_session();
    assert_eq!(clip_handle.stats().favorite_count, 1);

    let shared_core = Rc::new(RefCell::new(core));
    let model0 = shared_core.borrow().settings_snapshot();
    let diag0 = build_dual_window_diag(&app_trim, &clip_handle, &fav_handle, &ext_handle, true);
    let mut sw_state = SettingsWindowState::new(SettingsWindowMode::Settings, model0, diag0);

    // 使用与真实双窗宿主（main.rs）完全一致的票据化异步 Pending 队列，覆盖异步回执与乱序栅栏。
    type PendingReply = (u64, Result<SettingsRefreshPayload, String>);
    let action_queue: Arc<Mutex<VecDeque<(u64, SettingsAction)>>> =
        Arc::new(Mutex::new(VecDeque::new()));
    let reply_queue: Arc<Mutex<VecDeque<PendingReply>>> = Arc::new(Mutex::new(VecDeque::new()));
    let aq_for_sw = Arc::clone(&action_queue);
    sw_state.set_ticketed_action_handler(Box::new(move |ticket, action| {
        if !matches!(action, SettingsAction::SetHotkeyCapture(_)) {
            aq_for_sw.lock().unwrap().push_back((ticket, action));
        }
        Ok(SettingsActionOutcome::Pending)
    }));

    let run_one_action = |fail_fav_write: bool| -> bool {
        let Some((ticket, action)) = action_queue.lock().unwrap().pop_front() else {
            return false;
        };
        let res: Result<SettingsRefreshPayload, String> = (|| {
            let mut force_fav = false;
            let notice = match action {
                SettingsAction::ApplySetting { key, value } => {
                    shared_core.borrow_mut().apply_setting(&key, value)?;
                    Some("已保存".into())
                }
                SettingsAction::ApplySettingText { key, text } => {
                    shared_core.borrow_mut().apply_setting_text(&key, &text)?;
                    Some("已保存".into())
                }
                SettingsAction::RescanApps => {
                    let _ = app_trim.rescan_now();
                    Some("已重扫应用".into())
                }
                SettingsAction::RescanFavorites | SettingsAction::RefreshDiagnostics => {
                    force_fav = true;
                    Some("已刷新".into())
                }
                SettingsAction::ClearClipboardNonFavorites => {
                    let _ = clip_handle.clear_non_favorites()?;
                    Some("已清理非收藏".into())
                }
                SettingsAction::AddCustomFavorite(draft) => {
                    if fail_fav_write {
                        return Err("模拟自定义收藏写入失败".into());
                    }
                    let fav_dir = fav_handle.fav_dir();
                    favorites_store::upsert_custom(
                        &fav_dir,
                        CustomFavorite {
                            title: draft.title,
                            kind: match draft.kind {
                                CustomFavKind::Url => FavoriteKind::Url,
                                CustomFavKind::Path => FavoriteKind::Path,
                                CustomFavKind::Snippet => FavoriteKind::Snippet,
                            },
                            target: draft.target,
                            alias: (!draft.alias.is_empty()).then_some(draft.alias),
                            browser: None,
                        },
                    )
                    .map_err(|e| e.to_string())?;
                    force_fav = true;
                    Some("已添加收藏".into())
                }
                SettingsAction::UpdateCustomFavorite {
                    old_title,
                    old_target,
                    draft,
                } => {
                    if fail_fav_write {
                        return Err("模拟自定义收藏更新失败".into());
                    }
                    let fav_dir = fav_handle.fav_dir();
                    favorites_store::replace_custom(
                        &fav_dir,
                        &old_title,
                        &old_target,
                        CustomFavorite {
                            title: draft.title,
                            kind: match draft.kind {
                                CustomFavKind::Url => FavoriteKind::Url,
                                CustomFavKind::Path => FavoriteKind::Path,
                                CustomFavKind::Snippet => FavoriteKind::Snippet,
                            },
                            target: draft.target,
                            alias: (!draft.alias.is_empty()).then_some(draft.alias),
                            browser: None,
                        },
                    )
                    .map_err(|e| e.to_string())?;
                    force_fav = true;
                    Some("已更新收藏".into())
                }
                SettingsAction::RemoveCustomFavorite { title, target } => {
                    let fav_dir = fav_handle.fav_dir();
                    favorites_store::remove_custom(&fav_dir, &title, &target)
                        .map_err(|e| e.to_string())?;
                    force_fav = true;
                    Some("已删除收藏".into())
                }
                SettingsAction::CompleteOnboarding { .. } => {
                    shared_core.borrow_mut().set_onboarding_completed(true);
                    None
                }
                SettingsAction::SetHotkeyCapture(_)
                | SettingsAction::OpenSettingPath { .. }
                | SettingsAction::OpenAccessibilitySettings
                | SettingsAction::OpenFullDiskAccessSettings
                | SettingsAction::CheckForUpdates => None,
            };
            let model = shared_core.borrow().settings_snapshot();
            let diagnostics = build_dual_window_diag(
                &app_trim,
                &clip_handle,
                &fav_handle,
                &ext_handle,
                force_fav,
            );
            Ok(SettingsRefreshPayload {
                model,
                diagnostics,
                notice,
            })
        })();
        reply_queue.lock().unwrap().push_back((ticket, res));
        true
    };

    let drain_all_sync = |rt: &mut Runtime<SettingsWindowState>| {
        while run_one_action(false) {}
        while let Some((ticket, res)) = reply_queue.lock().unwrap().pop_front() {
            let _ = rt.state.apply_refresh_result_for_ticket(ticket, res);
        }
    };

    let chrome = settings_window_titlebar().mac_chrome(Chrome::DEFAULT);
    let insets = ChromeInsets::new(chrome.titlebar_inset(), 0.0, SETTINGS_TITLEBAR_HEIGHT);
    let mut rt = Runtime::new(
        sw_state,
        settings_window_view,
        (SETTINGS_WINDOW_WIDTH, SETTINGS_WINDOW_HEIGHT),
        Env::new(true, 2.0),
    );
    rt.set_chrome_insets(insets);
    rt.frame(0.0);

    // 确定性双窗异步回归探针 1：行内编辑真实键 `module.clipboard.text_retention_days`
    // 异步校验失败必须保留编辑框和原输入，修正后异步成功才关闭并写入 Core。
    rt.update(|sw, tx| {
        sw.select_tab(SettingsTab::Clipboard);
        sw.begin_inline_edit("module.clipboard.text_retention_days", "not-a-number", tx);
        sw.commit_inline_edit(tx);
    });
    assert!(
        rt.state.editing_setting.is_some(),
        "Pending inline edit must stay open until async reply"
    );
    drain_all_sync(&mut rt);
    assert_eq!(
        rt.state
            .editing_setting
            .as_ref()
            .map(|(_, e)| e.text.as_str()),
        Some("not-a-number"),
        "async validation Err must preserve user's typed text"
    );
    assert!(rt.state.error.is_some());
    rt.update(|sw, tx| {
        sw.inline_edit_mut().text = "45".into();
        sw.commit_inline_edit(tx);
    });
    drain_all_sync(&mut rt);
    assert!(rt.state.editing_setting.is_none());
    assert!(rt.state.error.is_none());

    // 确定性双窗异步回归探针 2：自定义收藏异步写入失败必须保留表单内容，且三框切换单光标互斥
    rt.update(|sw, _| sw.select_tab(SettingsTab::Favorites));
    rt.frame(0.02);
    for key in ["sw-fav-title", "sw-fav-alias", "sw-fav-target"] {
        click_sw_key(&mut rt, key);
        rt.frame(0.02);
        let focused = usize::from(rt.state.fav_title.focused)
            + usize::from(rt.state.fav_target.focused)
            + usize::from(rt.state.fav_alias.focused);
        assert_eq!(
            focused, 1,
            "clicking {key} must maintain single-cursor focus exclusivity"
        );
    }
    rt.state.fav_title.text = "异步失败保留测试".into();
    rt.state.fav_target.text = "https://example.org/keep".into();
    rt.state.fav_alias.text = "keepme".into();
    rt.state.submit_custom_favorite();
    assert!(run_one_action(true));
    while let Some((t, r)) = reply_queue.lock().unwrap().pop_front() {
        let _ = rt.state.apply_refresh_result_for_ticket(t, r);
    }
    assert_eq!(
        rt.state.fav_title.text, "异步失败保留测试",
        "async custom favorite write Err must preserve form inputs"
    );
    assert!(rt.state.error.is_some());
    // 聚焦表单时按 Esc 仅失焦/取消编辑，不关闭设置窗
    rt.update(|sw, tx| {
        assert!(sw.handle_key(&KeyEvent::from(Key::Escape), tx));
    });
    assert!(!rt.state.has_fav_input_focus());
    rt.state.cancel_edit_custom_favorite();

    let mut rng = DeterministicRng::new(0x5E77_1C65);
    for step in 0..350 {
        match rng.next_usize(15) {
            0..=2 => {
                // 点击 5 个侧栏标签页
                let tab = SettingsTab::ALL[rng.next_usize(SettingsTab::ALL.len())];
                rt.update(|sw, _| {
                    sw.mode = SettingsWindowMode::Settings;
                    sw.select_tab(tab);
                });
            }
            3 => {
                // 常规页开关切换
                let keys = [KEY_FORCE_ENGLISH, KEY_HIDE_ON_FOCUS_LOSS, KEY_DND_MODE];
                let k = keys[rng.next_usize(keys.len())];
                let cur = rt
                    .state
                    .model
                    .rows
                    .iter()
                    .find(|r| r.key.as_ref() == k)
                    .and_then(|r| match r.value {
                        SettingValue::Bool(b) => Some(b),
                        _ => None,
                    })
                    .unwrap_or(false);
                let _ = rt.state.dispatch(SettingsAction::ApplySetting {
                    key: k.into(),
                    value: SettingValue::Bool(!cur),
                });
            }
            4 => {
                // 剪贴板枚举与真实整数键（text_retention_days / image_retention_days / max_items）校验
                let choice = if rng.next_usize(2) == 0 {
                    "paste"
                } else {
                    "copy"
                };
                let _ = rt.state.dispatch(SettingsAction::ApplySetting {
                    key: "module.clipboard.primary_action".into(),
                    value: SettingValue::Enum(choice.into()),
                });
                let real_int_keys = [
                    "module.clipboard.text_retention_days",
                    "module.clipboard.image_retention_days",
                    "module.clipboard.max_items",
                ];
                let int_key = real_int_keys[rng.next_usize(real_int_keys.len())];
                let val_text = match rng.next_usize(3) {
                    0 => "not-a-number",
                    1 => "45",
                    _ => "500",
                };
                rt.update(|sw, tx| {
                    sw.begin_inline_edit(int_key, val_text, tx);
                    sw.commit_inline_edit(tx);
                });
            }
            5 => {
                // 添加自定义收藏（URL / Path / Snippet）
                let kind = [
                    CustomFavKind::Url,
                    CustomFavKind::Path,
                    CustomFavKind::Snippet,
                ][rng.next_usize(3)];
                let idx = step % 5;
                let draft = CustomFavoriteDraft {
                    title: format!("猴子收藏{idx}"),
                    kind,
                    target: match kind {
                        CustomFavKind::Url => format!("https://example.com/{idx}"),
                        CustomFavKind::Path => format!("/tmp/monkey-path-{idx}"),
                        CustomFavKind::Snippet => format!("常用片段文本 {idx}"),
                    },
                    alias: format!("mk{idx}"),
                };
                let _ = rt.state.dispatch(SettingsAction::AddCustomFavorite(draft));
            }
            6 => {
                // 编辑现有第一条自定义收藏
                if let Some(first) = rt.state.diagnostics.custom_favorites.first().cloned() {
                    rt.update(|sw, tx| {
                        sw.begin_edit_custom_favorite(&first, tx);
                        sw.fav_alias = rune::TextEdit::new("edited");
                        sw.submit_custom_favorite();
                    });
                }
            }
            7 => {
                // 删除最后一条自定义收藏
                if let Some(last) = rt.state.diagnostics.custom_favorites.last().cloned() {
                    let _ = rt.state.dispatch(SettingsAction::RemoveCustomFavorite {
                        title: last.title,
                        target: last.target,
                    });
                }
            }
            8 => {
                // 清理剪贴板非收藏历史，排空后硬断言收藏项永不被删除
                let _ = rt
                    .state
                    .dispatch(SettingsAction::ClearClipboardNonFavorites);
                drain_all_sync(&mut rt);
                let stats = clip_handle.stats();
                assert!(
                    stats.favorite_count >= 1,
                    "step {step}: clearing non-favorites must NEVER delete favorite clipboard entries!"
                );
            }
            9 => {
                // 触发应用/书签重扫
                if rng.next_usize(2) == 0 {
                    click_sw_key(&mut rt, "sw-rescan-apps");
                } else {
                    let _ = rt.state.dispatch(SettingsAction::RescanFavorites);
                }
            }
            10 => {
                // 重开引导向导并走一步
                rt.update(|sw, _| sw.start_onboarding());
                let target_step = OnboardingStep::ALL[rng.next_usize(4)];
                rt.update(|sw, _| sw.set_step(target_step));
            }
            11 => {
                // 切到收藏页并随机点击 3 个表单框 + 按 Esc 探针
                rt.update(|sw, _| {
                    sw.mode = SettingsWindowMode::Settings;
                    sw.select_tab(SettingsTab::Favorites);
                });
                rt.frame(1.0 / 60.0);
                let field_keys = ["sw-fav-title", "sw-fav-alias", "sw-fav-target"];
                let fk = field_keys[rng.next_usize(field_keys.len())];
                click_sw_key(&mut rt, fk);
                if rng.next_usize(2) == 0 {
                    rt.update(|sw, tx| {
                        let _ = sw.handle_key(&KeyEvent::from(Key::Escape), tx);
                    });
                }
            }
            12..=13 => {
                // 模拟双窗异步队列执行（含随机 LIFO 乱序回推与偶发收藏写入失败）
                let _ = run_one_action(rng.next_usize(10) == 0);
                let reply = {
                    let mut q = reply_queue.lock().unwrap();
                    if q.is_empty() {
                        None
                    } else if rng.next_usize(3) == 0 {
                        q.pop_back()
                    } else {
                        q.pop_front()
                    }
                };
                if let Some((ticket, res)) = reply {
                    let _ = rt.state.apply_refresh_result_for_ticket(ticket, res);
                }
            }
            _ => {
                // 验证浅/深色切换渲染无崩溃
                rt.frame(1.0 / 60.0);
            }
        }

        // 每步硬断言：全窗口同时最多只有 1 个文本输入框持有 focused 光标！
        let focused_inputs = usize::from(rt.state.fav_title.focused)
            + usize::from(rt.state.fav_target.focused)
            + usize::from(rt.state.fav_alias.focused)
            + usize::from(
                rt.state
                    .editing_setting
                    .as_ref()
                    .is_some_and(|(_, e)| e.focused),
            );
        assert!(
            focused_inputs <= 1,
            "step {step}: multiple text inputs focused simultaneously ({focused_inputs})"
        );

        if step % 20 == 0 {
            rt.frame(1.0 / 60.0);
            assert_settings_window_chrome_healthy(&rt, &format!("settings-workflow step {step}"));
        }
    }

    drain_all_sync(&mut rt);

    // 最终添加一条确定性自定义收藏，验证 Core 启动器 "f " 检索立即可见！
    rt.state
        .dispatch(SettingsAction::AddCustomFavorite(CustomFavoriteDraft {
            title: "最终验证收藏".into(),
            kind: CustomFavKind::Url,
            target: "https://github.com/cyber-fishing/sakana".into(),
            alias: "finalcheck".into(),
        }))
        .expect("add final custom favorite");
    drain_all_sync(&mut rt);

    {
        let mut core_mut = shared_core.borrow_mut();
        core_mut.open_with_input("f finalcheck".into());
    }
    spawner.pump_in_order();
    while let Ok(ev) = rx.try_recv() {
        shared_core.borrow_mut().handle_event(ev);
    }
    let found_final = shared_core.borrow().session().is_some_and(|sess| {
        sess.results.iter().any(|item| {
            shared_core
                .borrow()
                .present(item)
                .is_some_and(|p| p.title.as_ref().contains("最终验证收藏"))
        })
    });
    assert!(
        found_final,
        "custom favorite added in Settings Center must be immediately searchable via `f finalcheck`"
    );
}
