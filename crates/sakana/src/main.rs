//! sakana —— macOS 优先的轻量 Rune 启动器（唯一 composition root）。
//!
//! 职责边界：
//! - 仅本 crate 同时连接 Core、Rune UI、macOS 适配层与具体 Module；
//! - 内置 3 大核心模块（应用 / 长时间多模态剪贴板 / 统一收藏夹）+ 零常驻 L0 扩展；
//! - 严格低内存策略：`MallocLargeCache=0`、`GpuMemoryPolicy::MemoryUsage`、
//!   `WideColorDepth::Compact`、隐藏与内存告警即时回收缓存。

use futures::future::BoxFuture;
use rune::{
    Align, App, AppHandle, AppSpec, DisplayTarget, OverlayPlacement, PowerEvent, ScreenEdge,
    Shortcut, ShortcutError, ShortcutId, Tray, TrayEvent, TrayIcon, TrayItem, TraySpec,
    WideColorDepth, WindowSpec,
};
use sakana_core::{
    Core, CoreConfig, CoreEffect, CoreEvent, HostEvent, HotkeyBackend, HotkeyBindError,
    HotkeyController, ModuleRegistry, TaskSpawner,
};
use sakana_macos::ime::SavedInputSource;
use sakana_macos::{launch, malloc, paste};
use sakana_module_app::{AppModule, AppTrimHandle};
use sakana_module_clipboard::image_pipeline::{HELPER_FLAG, run_image_thumb_helper};
use sakana_module_clipboard::{ClipboardHandle, ClipboardModule, KEY_CLIPBOARD_HOTKEY};
use sakana_module_ext::{ExtHandle, ExtModule};
use sakana_module_favorites::{
    FavoritesHandle, FavoritesModule, KEY_FAVORITES_HOTKEY, SourceScanState,
};
use sakana_protocol::{Hotkey, logln};
use sakana_ui::{
    BrowserSourceInfo, CustomFavKind, CustomFavoriteItemView, LauncherState, OnboardingStep,
    SETTINGS_WINDOW_HEIGHT, SETTINGS_WINDOW_WIDTH, SettingsAction, SettingsActionOutcome,
    SettingsDiagnostics, SettingsRefreshPayload, SettingsWindowMode, SettingsWindowState,
    WINDOW_HEIGHT, WINDOW_WIDTH, launcher_view, launcher_window_options, prepare_desktop_startup,
    settings_window_options, settings_window_titlebar, settings_window_view,
};
use sakana_util_common::favorites_store::{self, CustomFavorite, FavoriteKind};
use std::cell::RefCell;
use std::path::PathBuf;
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::{Arc, Mutex, mpsc};

const APP_ID: &str = "com.cyber-fishing.sakana";
const TRAY_ID: &str = "com.cyber-fishing.sakana.tray";
const MENU_SHOW: &str = "sakana-show";
const MENU_CLIPBOARD: &str = "sakana-clipboard";
const MENU_FAVORITES: &str = "sakana-favorites";
const MENU_SETTINGS: &str = "sakana-settings";
const MENU_QUIT: &str = "sakana-quit";
const SHORTCUT_TOGGLE_ID: &str = "sakana.toggle";
const SHORTCUT_TOGGLE_DESC: &str = "唤起或隐藏 sakana 启动器";
const SHORTCUT_CLIPBOARD_ID: &str = "sakana.clipboard";
const SHORTCUT_CLIPBOARD_DESC: &str = "直接打开 sakana 剪贴板历史";
const SHORTCUT_FAVORITES_ID: &str = "sakana.favorites";
const SHORTCUT_FAVORITES_DESC: &str = "直接打开 sakana 统一收藏夹";

const EMBEDDED_APP_ICNS: &[u8] = include_bytes!("../../../macos/AppIcon.icns");

#[derive(Clone, Copy)]
enum HotkeyDispatch {
    ToggleLauncher,
    OpenPrefix(&'static str),
}

fn hotkey_meta(setting_key: &str) -> Option<(&'static str, &'static str, HotkeyDispatch)> {
    match setting_key {
        "core.hotkey" => Some((
            SHORTCUT_TOGGLE_ID,
            SHORTCUT_TOGGLE_DESC,
            HotkeyDispatch::ToggleLauncher,
        )),
        KEY_CLIPBOARD_HOTKEY => Some((
            SHORTCUT_CLIPBOARD_ID,
            SHORTCUT_CLIPBOARD_DESC,
            HotkeyDispatch::OpenPrefix("c "),
        )),
        KEY_FAVORITES_HOTKEY => Some((
            SHORTCUT_FAVORITES_ID,
            SHORTCUT_FAVORITES_DESC,
            HotkeyDispatch::OpenPrefix("f "),
        )),
        _ => None,
    }
}

#[derive(Clone)]
struct RuneHotkeyBackend {
    handle: AppHandle<LauncherState>,
}

impl HotkeyBackend for RuneHotkeyBackend {
    type RegId = ShortcutId;

    fn register(&self, slot: &str, hotkey: &Hotkey) -> Result<Self::RegId, HotkeyBindError> {
        let Some((shortcut_id, desc, dispatch)) = hotkey_meta(slot) else {
            return Err(HotkeyBindError::Invalid(format!("未知热键槽位 {slot}")));
        };
        let accel = hotkey.to_rune_accelerator();
        let shortcut: Shortcut = accel
            .parse()
            .map_err(|e| HotkeyBindError::Invalid(format!("{accel}: {e}")))?;
        shortcut
            .require_modifier()
            .map_err(|_| HotkeyBindError::Invalid("缺少 ⌘ / ⌃ / ⌥ 修饰键".into()))?;
        self.handle
            .register_shortcut_named(shortcut, shortcut_id, desc, move |s, tx| match dispatch {
                HotkeyDispatch::ToggleLauncher => {
                    s.dispatch_core_event(CoreEvent::Host(HostEvent::HotkeyPressed), tx);
                }
                HotkeyDispatch::OpenPrefix(prefix) => {
                    s.dispatch_core_event(
                        CoreEvent::Host(HostEvent::OpenWithInput(prefix.into())),
                        tx,
                    );
                }
            })
            .map_err(|err| match err {
                ShortcutError::Conflict => HotkeyBindError::Conflict,
                ShortcutError::PermissionDenied => HotkeyBindError::PermissionDenied,
                ShortcutError::NotRunning => HotkeyBindError::NotRunning,
                other => HotkeyBindError::Other(other.to_string()),
            })
    }

    fn unregister(&self, id: Self::RegId) {
        let _ = self.handle.unregister_shortcut(id);
    }

    fn conflict_owner(&self, hotkey: &Hotkey) -> Option<String> {
        let shortcut: Shortcut = hotkey.to_rune_accelerator().parse().ok()?;
        self.handle.shortcut_owner(&shortcut)
    }
}

fn install_runtime_app_icon() {
    if rune::is_headless() {
        return;
    }
    #[cfg(target_os = "macos")]
    {
        let _ = rune::set_app_icon(EMBEDDED_APP_ICNS.to_vec());
    }
    #[cfg(not(target_os = "macos"))]
    {
        if let Some(png) = sakana_macos::icns::extract_best_png(EMBEDDED_APP_ICNS) {
            let _ = rune::set_app_icon(png.to_vec());
        }
    }
}

/// 极轻量双线程异步执行器（零 Tokio / async-std 常驻开销）。
struct MiniPoolSpawner {
    tx: mpsc::Sender<BoxFuture<'static, ()>>,
}

impl MiniPoolSpawner {
    fn new(workers: usize) -> Self {
        let (tx, rx) = mpsc::channel::<BoxFuture<'static, ()>>();
        let shared = Arc::new(Mutex::new(rx));
        for idx in 0..workers.max(1) {
            let rx = Arc::clone(&shared);
            let _ = std::thread::Builder::new()
                .name(format!("sakana-worker-{idx}"))
                .spawn(move || {
                    loop {
                        let job = {
                            let guard = rx.lock().unwrap_or_else(|e| e.into_inner());
                            guard.recv()
                        };
                        match job {
                            Ok(fut) => futures::executor::block_on(fut),
                            Err(_) => break,
                        }
                    }
                });
        }
        Self { tx }
    }
}

impl TaskSpawner for MiniPoolSpawner {
    fn spawn(&self, fut: BoxFuture<'static, ()>) {
        let _ = self.tx.send(fut);
    }
}

fn resolve_storage_root() -> PathBuf {
    if let Some(override_dir) = std::env::var_os("SAKANA_DATA_DIR") {
        return PathBuf::from(override_dir);
    }
    dirs::data_dir()
        .map(|d| d.join("sakana"))
        .unwrap_or_else(|| PathBuf::from(".sakana"))
}

fn parse_hotkey_env() -> Option<Hotkey> {
    std::env::var("SAKANA_HOTKEY").ok()?.parse().ok()
}

/// 渲染解析抗锯齿几何鱼形单色模板位图（支持 1× 18px 与 2× Retina 36px 像素级锐利显示）。
fn render_tray_fish_rgba(size: u32) -> Vec<u8> {
    let mut rgba = vec![0u8; (size * size * 4) as usize];
    let inv = 2.0 / (size as f32);
    let aa = inv * 1.1;

    let clamp01 = |v: f32| v.clamp(0.0, 1.0);
    let smoothstep = |e0: f32, e1: f32, x: f32| {
        let t = clamp01((x - e0) / (e1 - e0));
        t * t * (3.0 - 2.0 * t)
    };
    let sd_tri = |px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32, cx: f32, cy: f32| -> f32 {
        let (e0x, e0y) = (bx - ax, by - ay);
        let (e1x, e1y) = (cx - bx, cy - by);
        let (e2x, e2y) = (ax - cx, ay - cy);
        let (v0x, v0y) = (px - ax, py - ay);
        let (v1x, v1y) = (px - bx, py - by);
        let (v2x, v2y) = (px - cx, py - cy);
        let t0 = clamp01((v0x * e0x + v0y * e0y) / (e0x * e0x + e0y * e0y));
        let t1 = clamp01((v1x * e1x + v1y * e1y) / (e1x * e1x + e1y * e1y));
        let t2 = clamp01((v2x * e2x + v2y * e2y) / (e2x * e2x + e2y * e2y));
        let (p0x, p0y) = (v0x - e0x * t0, v0y - e0y * t0);
        let (p1x, p1y) = (v1x - e1x * t1, v1y - e1y * t1);
        let (p2x, p2y) = (v2x - e2x * t2, v2y - e2y * t2);
        let s = if e0x * e2y - e0y * e2x > 0.0 {
            1.0
        } else {
            -1.0
        };
        let d = (p0x * p0x + p0y * p0y)
            .min(p1x * p1x + p1y * p1y)
            .min(p2x * p2x + p2y * p2y);
        let c = (s * (v0x * e0y - v0y * e0x))
            .min(s * (v1x * e1y - v1y * e1x))
            .min(s * (v2x * e2y - v2y * e2x));
        if c > 0.0 { -d.sqrt() } else { d.sqrt() }
    };

    for y in 0..size {
        let v = (y as f32 + 0.5) * inv - 1.0;
        for x in 0..size {
            let u = (x as f32 + 0.5) * inv - 1.0;
            // 与 AppIcon 一致的几何鱼形（占满 18pt 菜单栏安全视觉框）
            let bx = u + 0.14;
            let d_body = (bx.hypot(v + 0.44) - 0.72).max(bx.hypot(v - 0.44) - 0.72);
            let d_tail_tri = sd_tri(u, v, 0.25, 0.0, 0.78, -0.38, 0.78, 0.38);
            let d_notch = -((u - 0.87).hypot(v) - 0.31);
            let d_tail = d_tail_tri.max(d_notch) - 0.025;
            let h = clamp01(0.5 + 0.5 * (d_tail - d_body) / 0.05);
            let d_fish = (d_tail + (d_body - d_tail) * h) - 0.05 * h * (1.0 - h);
            let d_eye = (u + 0.42).hypot(v + 0.055) - 0.075;
            let d = d_fish.max(-d_eye);
            let alpha = ((1.0 - smoothstep(-aa, aa, d)) * 255.0).round() as u8;
            if alpha > 0 {
                let idx = ((y * size + x) * 4) as usize;
                rgba[idx] = 0;
                rgba[idx + 1] = 0;
                rgba[idx + 2] = 0;
                rgba[idx + 3] = alpha;
            }
        }
    }
    rgba
}

/// 生成 1× (18px) + 2× Retina (36px) 单色模板菜单栏图标（macOS 自动适配浅/深色菜单栏）。
fn build_tray_icon() -> TrayIcon {
    TrayIcon::rgba(18, 18, render_tray_fish_rgba(18))
        .with_rgba(36, 36, render_tray_fish_rgba(36))
        .point_size(18.0, 18.0)
        .template(true)
}

fn collect_diagnostics(
    app_handle: &AppTrimHandle,
    clip_handle: &ClipboardHandle,
    fav_handle: &FavoritesHandle,
    ext_handle: &ExtHandle,
    force_fav_rescan: bool,
) -> SettingsDiagnostics {
    let clip_stats = clip_handle.stats();
    let fav_snap = if force_fav_rescan {
        fav_handle.force_rescan()
    } else {
        fav_handle.scan_report()
    };
    let custom_favorites = favorites_store::load_custom(&fav_snap.fav_dir)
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
    let browser_sources = fav_snap
        .browser_sources
        .into_iter()
        .map(|src| BrowserSourceInfo {
            browser_name: src.browser_name,
            profile: src.profile,
            count: src.count,
            permission_denied: src.state == SourceScanState::PermissionDenied,
            parse_error: src.state == SourceScanState::ParseError,
        })
        .collect();

    SettingsDiagnostics {
        is_macos: cfg!(target_os = "macos"),
        ax_trusted: paste::is_accessibility_trusted(),
        fda_granted: paste::has_full_disk_access(),
        app_count: app_handle.app_count(),
        clipboard_total: clip_stats.total_count,
        clipboard_favorites: clip_stats.favorite_count,
        clipboard_bytes: clip_stats.storage_bytes,
        pinned_count: fav_snap.pinned_count,
        custom_favorites,
        browser_bookmark_count: fav_snap.browser_bookmark_count,
        browser_sources,
        ext_count: ext_handle.command_count(),
        ext_dir: ext_handle.ext_dir().to_string_lossy().into_owned(),
    }
}

fn install_tray(
    handle: AppHandle<LauncherState>,
    open_settings: Arc<dyn Fn(SettingsWindowMode) + Send + Sync>,
) -> Option<Tray> {
    if rune::is_headless() {
        return None;
    }
    let menu = vec![
        TrayItem::action(MENU_SHOW, "打开 sakana"),
        TrayItem::Separator,
        TrayItem::action(MENU_CLIPBOARD, "剪贴板历史 (c)"),
        TrayItem::action(MENU_FAVORITES, "统一收藏夹 (f)"),
        TrayItem::Separator,
        TrayItem::action(MENU_SETTINGS, "设置…"),
        TrayItem::action(MENU_QUIT, "退出 sakana"),
    ];
    let spec = TraySpec::new(TRAY_ID, "sakana", build_tray_icon())
        .tooltip("sakana")
        .menu(menu)
        .menu_on_primary_click(true);

    Tray::new(spec, move |event| match event {
        TrayEvent::Menu(id) => {
            let h = handle.clone();
            match id.as_str() {
                MENU_SHOW => h.update(|s, tx| {
                    s.dispatch_core_event(CoreEvent::Host(HostEvent::ShowRequested), tx);
                }),
                MENU_CLIPBOARD => h.update(|s, tx| {
                    s.dispatch_core_event(
                        CoreEvent::Host(HostEvent::OpenWithInput("c ".into())),
                        tx,
                    );
                }),
                MENU_FAVORITES => h.update(|s, tx| {
                    s.dispatch_core_event(
                        CoreEvent::Host(HostEvent::OpenWithInput("f ".into())),
                        tx,
                    );
                }),
                MENU_SETTINGS => {
                    open_settings(SettingsWindowMode::Settings);
                }
                MENU_QUIT => h.update(|s, tx| {
                    s.dispatch_core_event(CoreEvent::Host(HostEvent::QuitRequested), tx);
                }),
                _ => {}
            }
        }
        TrayEvent::Activate { .. } => {
            handle.update(|s, tx| {
                s.dispatch_core_event(CoreEvent::Host(HostEvent::ShowRequested), tx);
            });
        }
        _ => {}
    })
    .ok()
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();

    // Wox 风格短命子进程：为 >1M 像素剪贴板大图生成缩略图后立即退出归还内存。
    if args.first().map(String::as_str) == Some(HELPER_FLAG) {
        return match run_image_thumb_helper(&args[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("sakana image helper failed: {e}");
                ExitCode::FAILURE
            }
        };
    }

    if matches!(args.as_slice(), [a] if a == "--version" || a == "-V") {
        println!("sakana {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }

    if matches!(args.as_slice(), [a] if a == "--verify-state-graph") {
        let mut ok = true;
        for spec in sakana_core::state_graph::catalog::all_specs() {
            match sakana_core::state_graph::verify_graph(&spec) {
                Ok(sum) => println!(
                    "[OK] {} ({}): {} nodes, {} edges, SCC={}",
                    spec.subgraph.code(),
                    spec.title,
                    sum.node_count,
                    sum.edge_count,
                    sum.scc_count
                ),
                Err(errs) => {
                    ok = false;
                    eprintln!("[FAIL] {}:", spec.subgraph.code());
                    for e in errs {
                        eprintln!("  - {e}");
                    }
                }
            }
        }
        return if ok {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }

    if matches!(args.as_slice(), [a] if a == "--verify-macos-bridge") {
        let saved = SavedInputSource::switch_to_english();
        let switched = saved.is_some();
        if let Some(s) = saved {
            s.restore();
        }
        let trusted = paste::is_accessibility_trusted();
        let cc = sakana_macos::pasteboard::change_count();
        let concealed = sakana_macos::pasteboard::is_concealed();
        #[cfg(target_os = "macos")]
        let (sys_apps, icon_ok, bundle_icon_ok) = {
            let apps = sakana_macos::apps::discover_apps(&[PathBuf::from("/System/Applications")]);
            let icon_ok = apps.first().is_some_and(|a| {
                sakana_macos::icon::load_app_icon_rgba(&a.bundle_path, a.icon_path.as_deref(), 64)
                    .is_some_and(|img| sakana_macos::icon::has_visible_pixels(&img))
            });
            let bundle_icon_ok = std::env::current_exe()
                .ok()
                .and_then(|exe| {
                    let macos_dir = exe.parent()?;
                    if macos_dir.file_name()?.to_str()? != "MacOS" {
                        return None;
                    }
                    let bundle = macos_dir.parent()?.parent()?;
                    let icns = bundle.join("Contents/Resources/AppIcon.icns");
                    Some(
                        sakana_macos::icon::load_app_icon_rgba(bundle, Some(&icns), 64)
                            .is_some_and(|img| sakana_macos::icon::has_visible_pixels(&img)),
                    )
                })
                .unwrap_or(true);
            (apps.len(), icon_ok, bundle_icon_ok)
        };
        #[cfg(not(target_os = "macos"))]
        let (sys_apps, icon_ok, bundle_icon_ok) = (0usize, false, false);
        println!(
            "[OK] native-bridge: ime_switched={switched} ax_trusted={trusted} change_count={cc} concealed={concealed} sys_apps={sys_apps} icon_ok={icon_ok} bundle_icon_ok={bundle_icon_ok}"
        );
        return ExitCode::SUCCESS;
    }

    if matches!(args.as_slice(), [a] if a == "--state-graph-mermaid") {
        for spec in sakana_core::state_graph::catalog::all_specs() {
            let code = spec.subgraph.code();
            println!("<!-- BEGIN GENERATED: {code} -->");
            println!("```mermaid");
            print!("{}", sakana_core::state_graph::render_mermaid(&spec));
            println!("```");
            println!("<!-- END GENERATED: {code} -->\n");
        }
        return ExitCode::SUCCESS;
    }

    let is_help = args.iter().any(|a| a == "--help" || a == "-h");
    malloc::ensure_malloc_large_cache_disabled(is_help);
    if is_help {
        println!(
            "sakana {} — macOS 轻量 Rune 启动器（应用 / 剪贴板 / 统一收藏夹）",
            env!("CARGO_PKG_VERSION")
        );
        return ExitCode::SUCCESS;
    }

    if !rune::is_headless() && !rune::single_instance(APP_ID) {
        return ExitCode::SUCCESS;
    }

    let storage_root = resolve_storage_root();
    let _ = std::fs::create_dir_all(&storage_root);
    sakana_protocol::log::init(&storage_root.join(sakana_protocol::log::LOG_FILE_NAME));
    prepare_desktop_startup();

    let spawner = Arc::new(MiniPoolSpawner::new(2));
    let app_module = AppModule::new();
    let app_trim_handle = app_module.trim_handle();
    let clipboard_module = ClipboardModule::new();
    let clipboard_handle = clipboard_module.handle();
    let favorites_module = FavoritesModule::new();
    let favorites_handle = favorites_module.handle();
    let ext_module = ExtModule::new();
    let ext_handle = ext_module.handle();

    let mut registry = ModuleRegistry::new();
    registry
        .register(Box::new(app_module))
        .expect("register app module");
    registry
        .register(Box::new(clipboard_module))
        .expect("register clipboard module");
    registry
        .register(Box::new(favorites_module))
        .expect("register favorites module");
    registry
        .register(Box::new(ext_module))
        .expect("register ext module");

    let hotkey_ctrl = Arc::new(HotkeyController::<RuneHotkeyBackend>::new());
    let hotkey_for_core = Arc::clone(&hotkey_ctrl);
    let apply_hotkey = move |hk: &Hotkey| -> Result<(), String> {
        if rune::is_headless() {
            return Ok(());
        }
        hotkey_for_core.apply("core.hotkey", *hk)
    };
    let mod_hotkey_for_core = Arc::clone(&hotkey_ctrl);
    let apply_module_hotkey = move |key: &str, hk: &Hotkey| -> Result<(), String> {
        if rune::is_headless() {
            return Ok(());
        }
        if hotkey_meta(key).is_none() {
            return Ok(());
        }
        mod_hotkey_for_core.apply(key, *hk)
    };
    let apply_start_on_boot = |on: bool| -> Result<(), String> {
        rune::login_item::set_enabled(on)
            .map(|_| ())
            .map_err(|e| format!("更新登录项失败: {e:?}"))
    };
    let open_path = |path: &std::path::Path| -> Result<(), String> { launch::open_path(path) };

    let core = Core::new(
        CoreConfig {
            storage_root: storage_root.clone(),
            usage_file: Some(storage_root.join("usage.tsv")),
            settings_file: Some(storage_root.join("settings.tsv")),
            apply_hotkey: Some(Box::new(apply_hotkey)),
            apply_module_hotkey: Some(Box::new(apply_module_hotkey)),
            apply_start_on_boot: Some(Box::new(apply_start_on_boot)),
            open_path: Some(Box::new(open_path)),
            ..CoreConfig::default()
        },
        registry,
        spawner,
    )
    .expect("initialize sakana core");

    let initial_hotkey = parse_hotkey_env().unwrap_or_else(|| core.hotkey());
    let initial_clip_hotkey = core.module_hotkey(KEY_CLIPBOARD_HOTKEY);
    let initial_fav_hotkey = core.module_hotkey(KEY_FAVORITES_HOTKEY);
    let initial_onboarding_done = core.onboarding_completed();
    let initial_settings_model = core.settings_snapshot();
    let accelerator = initial_hotkey.to_rune_accelerator();
    logln!(
        "[boot] sakana {} hotkey={accelerator} onboarding_done={initial_onboarding_done}",
        env!("CARGO_PKG_VERSION")
    );

    // 剪贴板捕获单工后台线程（合批队列容量 1，零阻塞 UI 线程）。
    let (clip_tx, clip_rx) = mpsc::sync_channel::<()>(1);
    {
        let handle = clipboard_handle.clone();
        let _ = std::thread::Builder::new()
            .name("sakana-clip-capture".into())
            .spawn(move || {
                while clip_rx.recv().is_ok() {
                    handle.capture_if_changed();
                }
            });
    }

    let core_slot = Mutex::new(Some(core));
    let initial_model_slot = Mutex::new(Some(initial_settings_model));
    let app_trim_slot = app_trim_handle;
    let clip_slot = clipboard_handle.clone();
    let fav_slot = favorites_handle;
    let ext_slot = ext_handle;
    let clip_tx_slot = clip_tx.clone();
    {
        let mut seed_slots = vec![("core.hotkey", initial_hotkey)];
        if let Some(hk) = initial_clip_hotkey {
            seed_slots.push((KEY_CLIPBOARD_HOTKEY, hk));
        }
        if let Some(hk) = initial_fav_hotkey {
            seed_slots.push((KEY_FAVORITES_HOTKEY, hk));
        }
        hotkey_ctrl.seed_desired(&seed_slots);
    }
    let hotkey_for_run = Arc::clone(&hotkey_ctrl);

    install_runtime_app_icon();

    rune::run_windows(move |_displays| {
        let launcher_spec = AppSpec::<LauncherState> {
            setup: Some(|s, waker| s.attach_waker(waker)),
            poll: Some(|s, _dt, tx| s.drain_core_events(tx)),
            on_key: Some(|s, ev, tx| s.handle_input_key(ev, tx)),
            ..AppSpec::new(
                "sakana",
                (WINDOW_WIDTH, WINDOW_HEIGHT),
                || unreachable!("initialized via App::init"),
                launcher_view,
            )
        };

        let settings_spec = AppSpec::<SettingsWindowState> {
            on_key: Some(|s, ev, tx| s.handle_key(ev, tx)),
            ..AppSpec::new(
                "sakana 设置",
                (SETTINGS_WINDOW_WIDTH, SETTINGS_WINDOW_HEIGHT),
                || unreachable!("initialized via App::init"),
                settings_window_view,
            )
        };

        let app = App::new(launcher_spec)
            .windowless()
            .keep_running()
            .wide_color_depth(WideColorDepth::Compact);

        let settings_app = App::new(settings_spec)
            .titlebar(settings_window_titlebar())
            .windowless()
            .keep_running()
            .wide_color_depth(WideColorDepth::Compact);

        let handle = app.handle();
        let settings_handle = settings_app.handle();
        let me = handle.clone();
        let me_tray = handle.clone();
        hotkey_for_run.attach_backend(RuneHotkeyBackend {
            handle: handle.clone(),
        });

        let open_settings_window: Arc<dyn Fn(SettingsWindowMode) + Send + Sync> = {
            let lh = handle.clone();
            let sh = settings_handle.clone();
            let ah = app_trim_slot.clone();
            let ch = clip_slot.clone();
            let fh = fav_slot.clone();
            let eh = ext_slot.clone();
            Arc::new(move |mode: SettingsWindowMode| {
                let sh2 = sh.clone();
                let ah2 = ah.clone();
                let ch2 = ch.clone();
                let fh2 = fh.clone();
                let eh2 = eh.clone();
                lh.update(move |launcher, _tx| {
                    let model = launcher.core.settings_snapshot();
                    let diag = collect_diagnostics(&ah2, &ch2, &fh2, &eh2, false);
                    sh2.update(move |sw, _tx| {
                        sw.sync_snapshot(model, diag, Some(mode));
                    });
                    sh2.open();
                    sh2.focus();
                });
            })
        };

        // 在宿主事件循环就绪后的单个 UI 回调内原子注册初始全局热键，并单跳打开首次引导向导，
        // 避免冷启动双跳与用户引导操作竞争覆写热键或步骤。
        if !rune::is_headless() {
            let boot_ctrl = Arc::clone(&hotkey_for_run);
            let sh_boot = settings_handle.clone();
            let ah_boot = app_trim_slot.clone();
            let ch_boot = clip_slot.clone();
            let fh_boot = fav_slot.clone();
            let eh_boot = ext_slot.clone();
            handle.update(move |launcher, _tx| {
                let mut boot_slots = vec![("core.hotkey", initial_hotkey)];
                if let Some(hk) = initial_clip_hotkey {
                    boot_slots.push((KEY_CLIPBOARD_HOTKEY, hk));
                }
                if let Some(hk) = initial_fav_hotkey {
                    boot_slots.push((KEY_FAVORITES_HOTKEY, hk));
                }
                let boot_warnings = boot_ctrl.init_boot(&boot_slots);
                for (slot, err) in &boot_warnings {
                    logln!("[warn] initial global hotkey bind failed ({slot}): {err}");
                }
                if !initial_onboarding_done {
                    let boot_warn = boot_warnings
                        .first()
                        .map(|(_, err)| format!("{err}，可在「2 快捷键」重新录制"));
                    let model = launcher.core.settings_snapshot();
                    let diag = collect_diagnostics(&ah_boot, &ch_boot, &fh_boot, &eh_boot, false);
                    sh_boot.update(move |sw, _tx| {
                        sw.sync_snapshot_initial(model, diag, boot_warn);
                    });
                    sh_boot.open();
                    sh_boot.focus();
                }
            });
        }
        let core_taken = core_slot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .expect("core initialized once");
        let initial_model = initial_model_slot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .expect("initial settings model initialized once");

        // macOS 菜单栏常驻模式：不占 Dock 图标
        handle.set_dock_icon(false);

        let tray_guard = Arc::new(Mutex::new(install_tray(
            me_tray,
            Arc::clone(&open_settings_window),
        )));
        let saved_ime: Rc<RefCell<Option<SavedInputSource>>> = Rc::new(RefCell::new(None));
        let app_for_trim = app_trim_slot.clone();
        let clip_for_trim = clip_slot.clone();
        let clip_trigger = clip_tx_slot.clone();
        let open_settings_for_launcher = Arc::clone(&open_settings_window);
        let launcher_hk_ctrl = Arc::clone(&hotkey_for_run);

        let app = app
            .init(move || {
                let mut ui = LauncherState::new(core_taken);
                ui.set_dynamic_resize(true);
                ui.set_clipboard_hook(Box::new(move || {
                    let _ = clip_trigger.try_send(());
                }));
                ui.set_trim_hook(Box::new(move || {
                    app_for_trim.trim_memory();
                    clip_for_trim.trim_memory();
                }));
                ui.set_open_settings_window_hook(Box::new(move || {
                    open_settings_for_launcher(SettingsWindowMode::Settings);
                }));
                ui.set_hotkey_capture_hook(Box::new(move |capturing| {
                    for (slot, err) in launcher_hk_ctrl.set_capture_suspended(capturing) {
                        logln!("[warn] hotkey resume failed ({slot}): {err}");
                    }
                }));

                let me_eff = me.clone();
                let ime_eff = Rc::clone(&saved_ime);
                let tray_keep = Arc::clone(&tray_guard);
                ui.set_effect_handler(Box::new(move |effect, eff_ctx, tx| {
                    let _ = &tray_keep;
                    match effect {
                        CoreEffect::ShowLauncher => {
                            if eff_ctx.force_english && ime_eff.borrow().is_none() {
                                *ime_eff.borrow_mut() = SavedInputSource::switch_to_english();
                            }
                            me_eff.place(
                                DisplayTarget::UnderPointer,
                                OverlayPlacement::Edge {
                                    edge: ScreenEdge::Top,
                                    margin: 140.0,
                                    align: Align::Center,
                                    inset: 0.0,
                                },
                            );
                            if let Some(token) = tx.activation_token() {
                                me_eff.activate(token);
                            } else {
                                me_eff.open();
                            }
                        }
                        CoreEffect::HideLauncher => {
                            tx.close_window();
                            if let Some(prev) = ime_eff.borrow_mut().take() {
                                prev.restore();
                            }
                        }
                        CoreEffect::FocusInput => {}
                        CoreEffect::PasteToPreviousApp => {
                            paste::trigger_paste_after_hide();
                        }
                        CoreEffect::QuitApplication => {
                            if let Some(prev) = ime_eff.borrow_mut().take() {
                                prev.restore();
                            }
                            tx.quit();
                        }
                    }
                }));
                ui
            })
            .on_focus(|s, focused, tx| {
                let ev = if focused {
                    HostEvent::FocusGained
                } else {
                    HostEvent::FocusLost
                };
                s.dispatch_core_event(CoreEvent::Host(ev), tx);
            })
            .on_power(|s, ev, tx| {
                if matches!(ev, PowerEvent::ScreenLocked | PowerEvent::WillSleep) {
                    s.dispatch_core_event(CoreEvent::Host(HostEvent::FocusLost), tx);
                }
            })
            .on_reopen(|s, _has_visible, tx| {
                s.dispatch_core_event(CoreEvent::Host(HostEvent::ShowRequested), tx);
                true
            })
            .on_clipboard_change(|s, _tx| {
                s.notify_clipboard_changed();
            })
            .on_rest(|s, _tx| {
                s.trim_memory();
                false
            })
            .on_memory_warning(|s, _tx| {
                s.trim_memory();
                false
            })
            .on_ime(|s, ime, tx| s.handle_ime(ime, tx))
            .on_quit(|s, tx| {
                s.dispatch_core_event(CoreEvent::Host(HostEvent::QuitRequested), tx);
            });

        let sw_launcher = handle.clone();
        let sw_self = settings_handle.clone();
        let sw_app = app_trim_slot.clone();
        let sw_clip = clip_slot.clone();
        let sw_fav = fav_slot.clone();
        let sw_ext = ext_slot.clone();
        let sw_hk_ctrl = Arc::clone(&hotkey_for_run);
        let initial_mode = if initial_onboarding_done {
            SettingsWindowMode::Settings
        } else {
            SettingsWindowMode::Onboarding(OnboardingStep::WelcomePermissions)
        };

        let settings_app = settings_app
            .init(move || {
                let diag = collect_diagnostics(&sw_app, &sw_clip, &sw_fav, &sw_ext, false);
                let mut state = SettingsWindowState::new(initial_mode, initial_model, diag);
                state.set_ticketed_action_handler(Box::new(move |ticket, action| {
                    // 进入热键录制时在当前 UI 帧立即挂起全部全局热键（0ms 消除 Carbon 劫持）；
                    // 退出录制时排入 lh.update FIFO 队列，确保先完成前面的 ApplySetting 再恢复。
                    if let SettingsAction::SetHotkeyCapture(capturing) = action {
                        if capturing {
                            let _ = sw_hk_ctrl.set_capture_suspended(true);
                        } else {
                            let ctrl = Arc::clone(&sw_hk_ctrl);
                            sw_launcher.update(move |_launcher, _tx| {
                                for (slot, err) in ctrl.set_capture_suspended(false) {
                                    logln!("[warn] hotkey resume failed ({slot}): {err}");
                                }
                            });
                        }
                        return Ok(SettingsActionOutcome::Pending);
                    }
                    let lh = sw_launcher.clone();
                    let sh = sw_self.clone();
                    let ah = sw_app.clone();
                    let ch = sw_clip.clone();
                    let fh = sw_fav.clone();
                    let eh = sw_ext.clone();
                    lh.update(move |launcher, tx| {
                        let result: Result<SettingsRefreshPayload, String> = (|| {
                            let mut force_fav = false;
                            let notice = match action {
                                SettingsAction::ApplySetting { key, value } => {
                                    launcher.core.apply_setting(&key, value)?;
                                    Some("设置已保存并生效".to_string())
                                }
                                SettingsAction::ApplySettingText { key, text } => {
                                    launcher.core.apply_setting_text(&key, &text)?;
                                    if key == "module.favorites.extra_dirs" {
                                        force_fav = true;
                                    }
                                    Some("设置已保存并生效".to_string())
                                }
                                SettingsAction::OpenSettingPath { key } => {
                                    launcher.core.open_setting_path(&key)?;
                                    Some("已在系统默认程序中打开".to_string())
                                }
                                SettingsAction::OpenAccessibilitySettings => {
                                    launch::open_accessibility_settings()?;
                                    Some(
                                        "已打开「系统设置 → 辅助功能」，授权后请点击「重新检测」"
                                            .to_string(),
                                    )
                                }
                                SettingsAction::OpenFullDiskAccessSettings => {
                                    launch::open_full_disk_access_settings()?;
                                    Some(
                                        "已打开「系统设置 → 完全磁盘访问权限」，授权后请点击「重新检测」"
                                            .to_string(),
                                    )
                                }
                                SettingsAction::RefreshDiagnostics => {
                                    force_fav = true;
                                    Some("已刷新权限与数据源状态".to_string())
                                }
                                SettingsAction::RescanApps => {
                                    let count = ah.rescan_now();
                                    Some(format!("应用重扫完成，共索引 {count} 个应用"))
                                }
                                SettingsAction::RescanFavorites => {
                                    force_fav = true;
                                    Some("浏览器书签与收藏夹已重新扫描".to_string())
                                }
                                SettingsAction::ClearClipboardNonFavorites => {
                                    let removed = ch.clear_non_favorites()?;
                                    Some(format!(
                                        "已清空 {removed} 条非收藏历史（收藏项已永久保留）"
                                    ))
                                }
                                SettingsAction::AddCustomFavorite(draft) => {
                                    let fav_dir = fh.fav_dir();
                                    let kind = match draft.kind {
                                        CustomFavKind::Url => FavoriteKind::Url,
                                        CustomFavKind::Path => FavoriteKind::Path,
                                        CustomFavKind::Snippet => FavoriteKind::Snippet,
                                    };
                                    favorites_store::upsert_custom(
                                        &fav_dir,
                                        CustomFavorite {
                                            title: draft.title,
                                            kind,
                                            target: draft.target,
                                            alias: if draft.alias.is_empty() {
                                                None
                                            } else {
                                                Some(draft.alias)
                                            },
                                            browser: None,
                                        },
                                    )
                                    .map_err(|e| format!("保存自定义收藏失败: {e}"))?;
                                    force_fav = true;
                                    Some("已添加到统一收藏夹".to_string())
                                }
                                SettingsAction::UpdateCustomFavorite {
                                    old_title,
                                    old_target,
                                    draft,
                                } => {
                                    let fav_dir = fh.fav_dir();
                                    let kind = match draft.kind {
                                        CustomFavKind::Url => FavoriteKind::Url,
                                        CustomFavKind::Path => FavoriteKind::Path,
                                        CustomFavKind::Snippet => FavoriteKind::Snippet,
                                    };
                                    favorites_store::replace_custom(
                                        &fav_dir,
                                        &old_title,
                                        &old_target,
                                        CustomFavorite {
                                            title: draft.title,
                                            kind,
                                            target: draft.target,
                                            alias: if draft.alias.is_empty() {
                                                None
                                            } else {
                                                Some(draft.alias)
                                            },
                                            browser: None,
                                        },
                                    )
                                    .map_err(|e| format!("更新自定义收藏失败: {e}"))?;
                                    force_fav = true;
                                    Some("已保存自定义收藏修改".to_string())
                                }
                                SettingsAction::RemoveCustomFavorite { title, target } => {
                                    let fav_dir = fh.fav_dir();
                                    favorites_store::remove_custom(&fav_dir, &title, &target)
                                        .map_err(|e| format!("删除自定义收藏失败: {e}"))?;
                                    force_fav = true;
                                    Some("已从自定义收藏移除".to_string())
                                }
                                SettingsAction::CompleteOnboarding { open_launcher } => {
                                    launcher.core.set_onboarding_completed(true);
                                    if open_launcher {
                                        launcher.dispatch_core_event(
                                            CoreEvent::Host(HostEvent::ShowRequested),
                                            tx,
                                        );
                                    }
                                    None
                                }
                                SettingsAction::SetHotkeyCapture(_) => None,
                            };
                            let model = launcher.core.settings_snapshot();
                            let diagnostics = collect_diagnostics(&ah, &ch, &fh, &eh, force_fav);
                            Ok(SettingsRefreshPayload {
                                model,
                                diagnostics,
                                notice,
                            })
                        })();
                        sh.update(move |sw, _tx| {
                            let _ = sw.apply_refresh_result_for_ticket(ticket, result);
                        });
                    });
                    Ok(SettingsActionOutcome::Pending)
                }));
                state
            })
            .on_close(|sw, tx| {
                sw.on_window_closed(tx);
            })
            .on_focus(|sw, focused, tx| {
                if !focused {
                    sw.on_window_focus_lost(tx);
                }
            });

        vec![
            WindowSpec::from_app("sakana", app)
                .options(launcher_window_options())
                .boxed(),
            WindowSpec::from_app("settings", settings_app)
                .options(settings_window_options())
                .boxed(),
        ]
    });

    ExitCode::SUCCESS
}
