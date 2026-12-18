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
use rune::{App, AppSpec, Env, Ime, Key, KeyEvent, Mods, Runtime, WheelEvent};
use sakana_core::state_graph::harness::{
    CoverageGuidedScheduler, DeterministicRng, shrink_minimal,
};
use sakana_core::{
    Core, CoreConfig, CoreEffect, CoreEvent, G1Node, G2Node, G3Node, HostEvent, KEY_FORCE_ENGLISH,
    ModuleRegistry, TaskSpawner,
};
use sakana_macos::pasteboard::{CapturedImagePayload, ClipboardCapture};
use sakana_module_app::AppModule;
use sakana_module_clipboard::{ClipboardHandle, ClipboardModule};
use sakana_module_ext::ExtModule;
use sakana_module_favorites::FavoritesModule;
use sakana_protocol::{SettingValue, WakeWidget, WakeWidgetItem, WakeWidgetProvider};
use sakana_ui::{LauncherState, WINDOW_HEIGHT, WINDOW_WIDTH, launcher_view};
use std::collections::{BTreeSet, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

static DIR_COUNTER: AtomicU64 = AtomicU64::new(1);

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
    seen_g1_edges: BTreeSet<(G1Node, G1Node)>,
    seen_g2_edges: BTreeSet<(G2Node, G2Node)>,
    last_g1: Option<G1Node>,
    last_g2: Option<G2Node>,
    zombie_commits_blocked: usize,
    overlay_paste_probes: usize,
    overlay_row_click_probes: usize,
    out_of_order_pumps: usize,
    corrupt_injections: usize,
    cold_restarts: usize,
    geometry_audits: usize,
    overlap_checks: usize,
}

/// 封闭、可序列化的 36 种聪明猴子操作字母表。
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
    ImeCancelAndZombieCommit,
    // G4 剪贴板写入、内存回收与异步乱序
    InjectClipText(u8),
    InjectClipImage,
    InjectClipFiles,
    TriggerMemoryTrim,
    PumpAsyncInOrder,
    PumpAsyncOutOfOrder,
    // L4 故障、损坏文件与冷重启
    InjectCorruptFiles,
    ColdRestart,
    ResizeAndFlipTheme(u8),
    RecoverToSafeBase,
}

const ALL_MONKEY_OPS: [MonkeyOp; 40] = [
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
    MonkeyOp::ImeCancelAndZombieCommit,
    MonkeyOp::InjectClipText(0),
    MonkeyOp::InjectClipImage,
    MonkeyOp::InjectClipFiles,
    MonkeyOp::TriggerMemoryTrim,
    MonkeyOp::PumpAsyncInOrder,
    MonkeyOp::PumpAsyncOutOfOrder,
    MonkeyOp::InjectCorruptFiles,
    MonkeyOp::ColdRestart,
    MonkeyOp::ResizeAndFlipTheme(0),
    MonkeyOp::RecoverToSafeBase,
];

fn materialize_op(base: MonkeyOp, rng: &mut DeterministicRng) -> MonkeyOp {
    match base {
        MonkeyOp::SetQuery(_) => MonkeyOp::SetQuery(rng.next_usize(16) as u8),
        MonkeyOp::TypeChar(_) => MonkeyOp::TypeChar(rng.next_usize(10) as u8),
        MonkeyOp::KeyLeftRight(_) => MonkeyOp::KeyLeftRight(rng.next_bool()),
        MonkeyOp::PasteIntoRuntime(_) => MonkeyOp::PasteIntoRuntime(rng.next_usize(6) as u8),
        MonkeyOp::ClickActionMenuRow(_) => MonkeyOp::ClickActionMenuRow(rng.next_usize(6) as u8),
        MonkeyOp::SettingsHotkeyPress(_) => MonkeyOp::SettingsHotkeyPress(rng.next_usize(5) as u8),
        MonkeyOp::ImePreedit(_) => MonkeyOp::ImePreedit(rng.next_usize(4) as u8),
        MonkeyOp::ImeCommit(_) => MonkeyOp::ImeCommit(rng.next_usize(4) as u8),
        MonkeyOp::InjectClipText(_) => MonkeyOp::InjectClipText(rng.next_usize(8) as u8),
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
        let (rt, spawner, clip_handle, event_rx) = build_stack(
            &storage_root,
            &apps_root,
            &fake_home,
            Arc::clone(&recorded_effects),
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

        let mut env = Self {
            _tmp: tmp,
            storage_root,
            apps_root,
            fake_home,
            spawner,
            clip_handle,
            event_rx,
            recorded_effects,
            rt,
            vp: (WINDOW_WIDTH, WINDOW_HEIGHT),
            scale: 2.0,
            dark: true,
            shadow: ShadowModel::default(),
        };
        env.rt.frame(1.0 / 60.0);
        env
    }

    fn cold_restart(&mut self) {
        let (rt, spawner, clip_handle, event_rx) = build_stack(
            &self.storage_root,
            &self.apps_root,
            &self.fake_home,
            Arc::clone(&self.recorded_effects),
            self.dark,
        );
        self.rt = rt;
        self.spawner = spawner;
        self.clip_handle = clip_handle;
        self.event_rx = event_rx;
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
            "{}|{}|{}|rows={}|sel={}|prev={}|pend={}|srow={}|arow={}",
            s.g1_node().node_id(),
            s.g2_node().node_id(),
            s.g3_node().node_id(),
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
            + u8::from(self.spawner.pending_len() > 0)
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
                let huge = "a".repeat(2048);
                let text: &str = match variant % 16 {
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
                    _ => &huge,
                };
                self.rt.update(|s, tx| {
                    if s.g1_node().is_search() && s.g2_node() == G2Node::SearchInput {
                        s.query.text = text.to_owned();
                        s.on_query_text_changed(tx);
                    }
                });
            }
            MonkeyOp::TypeChar(v) => {
                let ch = match v % 10 {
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
                };
                self.rt.key(KeyEvent::from(Key::Text(ch.into())));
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
                self.spawner.pump_in_order();
                self.drain_core_rx();
            }
            MonkeyOp::PumpAsyncOutOfOrder => {
                if self.spawner.pending_len() > 0 {
                    self.shadow.out_of_order_pumps += 1;
                }
                self.spawner.pump_reverse_order();
                self.drain_core_rx();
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
    }

    fn assert_live_invariants(&mut self, ctx: &str) {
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

        // I6: L5 Rune 布局、元素键唯一性、同级行几何零重叠/不越界与无障碍角色一致性审计
        let mut live_keys = HashSet::new();
        let mut result_row_rects: Vec<(String, [f32; 4])> = Vec::new();
        let mut action_row_rects: Vec<(String, [f32; 4])> = Vec::new();
        for el in self.rt.elements() {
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
    state.set_effect_handler(Box::new(move |eff, _ctx, _tx| {
        recorded_effects.lock().unwrap().push(eff);
    }));

    let rt = App::new(AppSpec {
        poll: Some(|s: &mut LauncherState, _dt, tx| s.drain_core_events(tx)),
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
    let has_pending = env.spawner.pending_len() > 0;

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
                MonkeyOp::InjectClipText(_) | MonkeyOp::InjectClipImage | MonkeyOp::InjectClipFiles,
            ) => 4,
            (G1Node::Hidden, _, MonkeyOp::ColdRestart | MonkeyOp::InjectCorruptFiles) => 2,
            (G1Node::Hidden, _, _) => 1,

            // Settings 态：重点压测 SettingsNav / SettingsTextEdit / HotkeyCapture
            (G1Node::Settings, G2Node::HotkeyCapture, MonkeyOp::SettingsHotkeyPress(_)) => 18,
            (
                G1Node::Settings,
                G2Node::HotkeyCapture,
                MonkeyOp::KeyEscape | MonkeyOp::KeyCmdComma | MonkeyOp::FocusLost,
            ) => 6,
            (
                G1Node::Settings,
                G2Node::SettingsTextEdit,
                MonkeyOp::TypeChar(_)
                | MonkeyOp::Backspace
                | MonkeyOp::PasteIntoRuntime(_)
                | MonkeyOp::KeyEnter
                | MonkeyOp::KeyEscape
                | MonkeyOp::FocusLost,
            ) => 16,
            (G1Node::Settings, G2Node::SettingsNav, MonkeyOp::SettingsActivateRow)
                if s.settings_model().is_some_and(|m| {
                    m.rows.get(m.selected).is_some_and(|r| {
                        matches!(
                            r.kind,
                            sakana_protocol::SettingKind::String
                                | sakana_protocol::SettingKind::Integer { .. }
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

            // ActionMenuOverlay 态：集中火力攻击浮层隔离红线，并主动引导进入 InlinePromptOverlay
            (_, G2Node::ActionMenuOverlay, MonkeyOp::KeyEnter)
                if s.action_menu_model().is_some_and(|m| {
                    m.rows
                        .get(m.selected)
                        .is_some_and(|r| r.label.contains("别名"))
                }) =>
            {
                64
            }
            (_, G2Node::ActionMenuOverlay, MonkeyOp::KeyDown)
                if s.action_menu_model()
                    .is_some_and(|m| m.rows.iter().any(|r| r.label.contains("别名"))) =>
            {
                48
            }
            (
                _,
                G2Node::ActionMenuOverlay,
                MonkeyOp::ClickBackgroundRowProbe | MonkeyOp::PasteIntoRuntime(_),
            ) => 22,
            (_, G2Node::ActionMenuOverlay, MonkeyOp::KeyDown) => 20,
            (
                _,
                G2Node::ActionMenuOverlay,
                MonkeyOp::ClickActionMenuRow(_) | MonkeyOp::KeyEnter,
            ) => 5,
            (
                _,
                G2Node::ActionMenuOverlay,
                MonkeyOp::TypeChar(_) | MonkeyOp::KeyUp | MonkeyOp::KeyEscape | MonkeyOp::KeyTab,
            ) => 4,
            (_, G2Node::ActionMenuOverlay, _) => 1,

            // InlinePromptOverlay 态：集中压测单行输入浮层聚焦隔离、编辑、提交与取消
            (
                _,
                G2Node::InlinePromptOverlay,
                MonkeyOp::ClickBackgroundRowProbe
                | MonkeyOp::PasteIntoRuntime(_)
                | MonkeyOp::TypeChar(_)
                | MonkeyOp::Backspace
                | MonkeyOp::KeyEnter
                | MonkeyOp::KeyEscape,
            ) => 18,
            (
                _,
                G2Node::InlinePromptOverlay,
                MonkeyOp::KeyTab
                | MonkeyOp::KeyDown
                | MonkeyOp::KeyUp
                | MonkeyOp::FocusLost
                | MonkeyOp::KeyCmdComma,
            ) => 8,
            (_, G2Node::InlinePromptOverlay, _) => 1,

            // SearchInput 态：有在途激活/查询时推动完成与乱序竞态；有结果时深入 Tab/预览/IME/点击
            (_, G2Node::SearchInput, MonkeyOp::PumpAsyncInOrder)
                if s.core
                    .session()
                    .is_some_and(|sess| sess.activation_in_flight) =>
            {
                80
            }
            (_, G2Node::SearchInput, MonkeyOp::PumpAsyncInOrder) if has_pending => 36,
            (_, G2Node::SearchInput, MonkeyOp::PumpAsyncOutOfOrder) if has_pending => 12,
            (_, G2Node::SearchInput, MonkeyOp::KeyTab) if has_rows => 22,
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
                | MonkeyOp::InjectClipFiles
                | MonkeyOp::TriggerMemoryTrim,
            ) => 3,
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
        env.shadow.overlay_paste_probes + env.shadow.overlay_row_click_probes > 0,
        "seed={seed}: never tested ActionMenuOverlay adversarial probes"
    );
    eprintln!(
        "[monkey seed={seed}] states={} edges={} depth={} g1={}/{} g2={}/{} g3={}/{} \
         zombie_blocked={} overlay_paste={} overlay_click={} ooo={} corrupt={} restarts={} geom_audits={}",
        report.unique_states,
        report.unique_edges,
        report.max_compound_depth,
        env.shadow.seen_g1.len(),
        G1Node::ALL.len(),
        env.shadow.seen_g2.len(),
        G2Node::ALL.len(),
        env.shadow.seen_g3.len(),
        G3Node::ALL.len(),
        env.shadow.zombie_commits_blocked,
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
    let steps: usize = std::env::var("SAKANA_MONKEY_STEPS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(500);

    if let Ok(raw) = std::env::var("SAKANA_MONKEY_SEED")
        && let Ok(seed) = raw.parse::<u64>()
    {
        let _ = run_smart_monkey_seed(seed, steps);
        return;
    }

    let mut union_g1 = BTreeSet::new();
    let mut union_g2 = BTreeSet::new();
    let mut union_g3 = BTreeSet::new();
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
    assert!(
        total_overlaps_checked > 0,
        "must audit sibling row geometry"
    );
    assert!(total_overlay_paste > 0 && total_overlay_click > 0);
    assert!(total_ooo > 0 && total_corrupt > 0 && total_restarts > 0);
}

#[test]
fn l4_targeted_cross_modal_stale_rows_and_settings_isolation() {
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
        s.query.text = "c alpha-tag".into();
        s.on_query_text_changed(tx);
    });
    env.execute(MonkeyOp::PumpAsyncInOrder, "query clip by alpha-tag");
    assert_eq!(env.rt.state.rows.len(), 1);

    env.rt.update(|s, tx| {
        s.query.text = "f alpha-tag".into();
        s.on_query_text_changed(tx);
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

    // 超时后立刻切回应用搜索仍完全正常
    env.execute(MonkeyOp::SetQuery(1), "recover search notes");
    env.execute(MonkeyOp::PumpAsyncInOrder, "pump notes after timeout");
    assert_eq!(env.rt.state.g1_node(), G1Node::SearchApp);
    assert!(!env.rt.state.rows.is_empty());
}
