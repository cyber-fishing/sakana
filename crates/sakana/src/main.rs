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
    HotkeyController, KEY_AUTO_UPDATE_CHECK, ModuleRegistry, TaskSpawner,
};
use sakana_macos::ime::SavedInputSource;
use sakana_macos::{launch, malloc, paste, updater};
use sakana_module_app::{AppModule, AppTrimHandle};
use sakana_module_clipboard::image_pipeline::{HELPER_FLAG, run_image_thumb_helper};
use sakana_module_clipboard::{ClipboardHandle, ClipboardModule, KEY_CLIPBOARD_HOTKEY};
use sakana_module_ext::{ExtHandle, ExtModule};
use sakana_module_favorites::{
    BOOKMARKS, BrowserSourceStatus, FavoritesHandle, FavoritesModule, KEY_EXTRA_DIRS,
    KEY_FAVORITES_HOTKEY, SourceScanState, installed_without_sources,
};
use sakana_protocol::{Hotkey, logln};
use sakana_ui::{
    BrowserSourceInfo, CustomFavKind, CustomFavoriteItemView, LauncherState, OnboardingStep,
    SETTINGS_WINDOW_HEIGHT, SETTINGS_WINDOW_WIDTH, SettingsAction, SettingsActionOutcome,
    SettingsDiagnostics, SettingsRefreshPayload, SettingsTab, SettingsWindowMode,
    SettingsWindowState, WINDOW_HEIGHT, WINDOW_WIDTH, launcher_view, launcher_window_options,
    prepare_desktop_startup, settings_window_options, settings_window_titlebar,
    settings_window_view,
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
const MENU_BOOKMARKS: &str = "sakana-bookmarks";
const MENU_EXTENSIONS: &str = "sakana-extensions";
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
    OpenModule(&'static str),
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
            HotkeyDispatch::OpenModule("clipboard"),
        )),
        KEY_FAVORITES_HOTKEY => Some((
            SHORTCUT_FAVORITES_ID,
            SHORTCUT_FAVORITES_DESC,
            HotkeyDispatch::OpenModule("favorites"),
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
                HotkeyDispatch::OpenModule(id) => s.trigger_module_hotkey(id.into(), tx),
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

fn embedded_app_icon_bytes() -> Option<Vec<u8>> {
    #[cfg(target_os = "macos")]
    {
        Some(EMBEDDED_APP_ICNS.to_vec())
    }
    #[cfg(not(target_os = "macos"))]
    {
        sakana_macos::icns::extract_best_png(EMBEDDED_APP_ICNS).map(|png| png.to_vec())
    }
}

fn install_runtime_app_icon() {
    if rune::is_headless() {
        return;
    }
    if let Some(bytes) = embedded_app_icon_bytes() {
        let _ = rune::set_app_icon(bytes);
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

fn resolve_storage_root_from(override_dir: Option<std::ffi::OsString>) -> PathBuf {
    if let Some(dir) = override_dir {
        return PathBuf::from(dir);
    }
    dirs::data_dir()
        .map(|d| d.join("sakana"))
        .unwrap_or_else(|| PathBuf::from(".sakana"))
}

fn resolve_storage_root() -> PathBuf {
    resolve_storage_root_from(std::env::var_os("SAKANA_DATA_DIR"))
}

fn parse_hotkey_str(raw: Option<&str>) -> Option<Hotkey> {
    raw?.parse().ok()
}

fn parse_hotkey_env() -> Option<Hotkey> {
    parse_hotkey_str(std::env::var("SAKANA_HOTKEY").ok().as_deref())
}

#[derive(Clone)]
struct RuntimeHandles {
    app_trim: AppTrimHandle,
    clipboard: ClipboardHandle,
    favorites: FavoritesHandle,
    ext: ExtHandle,
}

fn initial_hotkey_slots(
    initial_hotkey: Hotkey,
    clip_hotkey: Option<Hotkey>,
    fav_hotkey: Option<Hotkey>,
) -> Vec<(&'static str, Hotkey)> {
    let mut slots = vec![("core.hotkey", initial_hotkey)];
    if let Some(hk) = clip_hotkey {
        slots.push((KEY_CLIPBOARD_HOTKEY, hk));
    }
    if let Some(hk) = fav_hotkey {
        slots.push((KEY_FAVORITES_HOTKEY, hk));
    }
    slots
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

fn browser_source_views(
    sources: Vec<BrowserSourceStatus>,
    app_roots: &[PathBuf],
) -> Vec<BrowserSourceInfo> {
    let installed = installed_without_sources(app_roots, &sources);
    let mut rows: Vec<_> = sources
        .into_iter()
        .map(|src| BrowserSourceInfo {
            browser_name: if src.browser_name == "Safari"
                && !src.path.ends_with("Library/Safari/Bookmarks.plist")
            {
                "自选 Safari 文件".into()
            } else {
                src.browser_name
            },
            profile: match src.state {
                SourceScanState::Missing => format!("{} · 未找到书签文件", src.profile),
                SourceScanState::Encrypted => {
                    format!("{} · 已加密，可添加导出的 HTML", src.profile)
                }
                _ => src.profile,
            },
            count: src.count,
            permission_denied: src.state == SourceScanState::PermissionDenied,
            parse_error: src.state == SourceScanState::ParseError,
        })
        .collect();
    rows.extend(installed.into_iter().map(|name| BrowserSourceInfo {
        browser_name: name.into(),
        profile: "已安装，未找到书签文件".into(),
        count: 0,
        permission_denied: false,
        parse_error: false,
    }));
    // Chrome 即使还没有可读取的书签，也能在列表顶部找到。
    rows.sort_by_key(|row| (row.browser_name != "Chrome", row.count == 0));
    rows
}

fn collect_diagnostics(handles: &RuntimeHandles, force_fav_rescan: bool) -> SettingsDiagnostics {
    let clip_stats = handles.clipboard.stats();
    let fav_snap = if force_fav_rescan {
        handles.favorites.force_rescan()
    } else {
        handles.favorites.scan_report()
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
    let app_roots = if cfg!(target_os = "macos") {
        sakana_macos::apps::default_app_roots()
    } else {
        Vec::new()
    };
    // 只依据 Safari 实际书签读取结果显示状态，不推断系统级磁盘授权。
    let safari_readable = fav_snap.browser_sources.iter().any(|src| {
        src.browser_name == "Safari"
            && src.path.ends_with("Library/Safari/Bookmarks.plist")
            && matches!(src.state, SourceScanState::Ok | SourceScanState::Empty)
    });
    let browser_sources = browser_source_views(fav_snap.browser_sources, &app_roots);

    SettingsDiagnostics {
        is_macos: cfg!(target_os = "macos"),
        ax_trusted: paste::is_accessibility_trusted(),
        fda_granted: safari_readable,
        app_count: handles.app_trim.app_count(),
        clipboard_total: clip_stats.total_count,
        clipboard_favorites: clip_stats.favorite_count,
        clipboard_bytes: clip_stats.storage_bytes,
        pinned_count: fav_snap.pinned_count,
        custom_favorites,
        browser_bookmark_count: fav_snap.browser_bookmark_count,
        browser_sources,
        ext_count: handles.ext.command_count(),
        ext_dir: handles.ext.ext_dir().to_string_lossy().into_owned(),
    }
}

fn install_tray(
    handle: AppHandle<LauncherState>,
    open_settings: Arc<dyn Fn(Option<SettingsTab>) + Send + Sync>,
) -> Option<Tray> {
    if rune::is_headless() {
        return None;
    }
    let menu = vec![
        TrayItem::action(MENU_SHOW, "打开 sakana"),
        TrayItem::Separator,
        TrayItem::action(MENU_CLIPBOARD, "剪贴板历史"),
        TrayItem::action(MENU_FAVORITES, "收藏夹"),
        TrayItem::action(MENU_BOOKMARKS, "浏览器书签"),
        TrayItem::action(MENU_EXTENSIONS, "扩展命令"),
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
                MENU_CLIPBOARD => h.update(|s, tx| s.open_module("clipboard".into(), tx)),
                MENU_FAVORITES => h.update(|s, tx| s.open_module("favorites".into(), tx)),
                MENU_BOOKMARKS => h.update(|s, tx| {
                    s.open_module_with_query("favorites".into(), format!("{BOOKMARKS} "), tx)
                }),
                MENU_EXTENSIONS => h.update(|s, tx| s.open_module("ext".into(), tx)),
                MENU_SETTINGS => {
                    open_settings(None);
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

fn try_handle_cli_args(args: &[String]) -> Option<ExitCode> {
    // Wox 风格短命子进程：为 >1M 像素剪贴板大图生成缩略图后立即退出归还内存。
    if args.first().map(String::as_str) == Some(HELPER_FLAG) {
        return Some(match run_image_thumb_helper(&args[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("sakana image helper failed: {e}");
                ExitCode::FAILURE
            }
        });
    }

    if matches!(args, [a] if a == "--version" || a == "-V") {
        println!("sakana {}", env!("CARGO_PKG_VERSION"));
        return Some(ExitCode::SUCCESS);
    }

    if matches!(args, [a] if a == "--verify-state-graph") {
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
        return Some(if ok {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        });
    }

    if matches!(args, [a] if a == "--verify-macos-bridge") {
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
        return Some(ExitCode::SUCCESS);
    }

    if matches!(args, [a] if a == "--state-graph-mermaid") {
        for spec in sakana_core::state_graph::catalog::all_specs() {
            let code = spec.subgraph.code();
            println!("<!-- BEGIN GENERATED: {code} -->");
            println!("```mermaid");
            print!("{}", sakana_core::state_graph::render_mermaid(&spec));
            println!("```");
            println!("<!-- END GENERATED: {code} -->\n");
        }
        return Some(ExitCode::SUCCESS);
    }

    if args.iter().any(|a| a == "--help" || a == "-h") {
        malloc::ensure_malloc_large_cache_disabled(true);
        println!(
            concat!(
                "sakana {} — macOS 启动器\n\n",
                "使用 sakana [选项]\n",
                "  -h, --help              显示帮助\n",
                "  -V, --version           显示版本\n",
                "  --verify-state-graph    检查状态图\n",
                "  --verify-macos-bridge   检查原生桥接\n\n",
                "默认按 ⌥ Space 唤起，输入应用名、拼音、网址或算式。\n",
                "点击「浏览器书签」查看书签。输入 c、f 或 x 再按空格进入剪贴板、收藏夹或扩展。按 Tab 查看动作。"
            ),
            env!("CARGO_PKG_VERSION")
        );
        return Some(ExitCode::SUCCESS);
    }

    None
}

fn build_runtime_core<B: HotkeyBackend + Send + Sync + 'static>(
    storage_root: PathBuf,
    hotkey_ctrl: Arc<HotkeyController<B>>,
) -> (Core, RuntimeHandles) {
    let spawner = Arc::new(MiniPoolSpawner::new(2));
    let app_module = AppModule::new();
    let app_trim = app_module.trim_handle();
    let clipboard_module = ClipboardModule::new();
    let clipboard = clipboard_module.handle();
    let favorites_module = FavoritesModule::new();
    let favorites = favorites_module.handle();
    let ext_module = ExtModule::new();
    let ext = ext_module.handle();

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
            fullscreen_probe: Some(Box::new(sakana_macos::process::frontmost_is_fullscreen)),
            ..CoreConfig::default()
        },
        registry,
        spawner,
    )
    .expect("initialize sakana core");

    let handles = RuntimeHandles {
        app_trim,
        clipboard,
        favorites,
        ext,
    };
    (core, handles)
}

fn execute_settings_action(
    core: &mut Core,
    handles: &RuntimeHandles,
    action: SettingsAction,
) -> Result<(SettingsRefreshPayload, bool), String> {
    let mut force_fav = false;
    let mut should_open_launcher = false;
    let report_permissions = matches!(&action, SettingsAction::RefreshDiagnostics);
    let report_bookmarks = matches!(&action, SettingsAction::RescanFavorites)
        || matches!(&action, SettingsAction::ApplySettingText {key, ..} if key == KEY_EXTRA_DIRS);
    let mut notice = match action {
        SettingsAction::ApplySetting { key, value } => {
            core.apply_setting(&key, value)?;
            if key == KEY_AUTO_UPDATE_CHECK {
                updater::configure(core.auto_update_check());
            }
            Some("设置已保存并生效".to_string())
        }
        SettingsAction::ApplySettingText { key, text } => {
            core.apply_setting_text(&key, &text)?;
            if key == KEY_AUTO_UPDATE_CHECK {
                updater::configure(core.auto_update_check());
            }
            if key == KEY_EXTRA_DIRS {
                force_fav = true;
            }
            Some("设置已保存并生效".to_string())
        }
        SettingsAction::OpenSettingPath { key } => {
            core.open_setting_path(&key)?;
            Some("已在系统默认程序中打开".to_string())
        }
        SettingsAction::OpenAccessibilitySettings => {
            launch::open_accessibility_settings()?;
            Some(
                "系统设置 → 隐私与安全性 → 辅助功能。打开 sakana 旁的开关，返回后自动检测。"
                    .to_string(),
            )
        }
        SettingsAction::OpenFullDiskAccessSettings => {
            launch::open_full_disk_access_settings()?;
            Some("系统设置 → 隐私与安全性 → 完全磁盘访问权限。启用 sakana 后，按系统提示退出并重新打开。".to_string())
        }
        SettingsAction::CheckForUpdates => {
            updater::check_now()?;
            Some("正在检查更新，结果将在系统更新窗口中显示".to_string())
        }
        SettingsAction::RefreshDiagnostics => {
            force_fav = true;
            Some("已刷新数据源状态".into())
        }
        SettingsAction::RescanApps => {
            let count = handles.app_trim.rescan_now();
            Some(format!("应用重扫完成，共索引 {count} 个应用"))
        }
        SettingsAction::RescanFavorites => {
            force_fav = true;
            None
        }
        SettingsAction::ClearClipboardNonFavorites => {
            let removed = handles.clipboard.clear_non_favorites()?;
            Some(format!("已清空 {removed} 条非收藏历史（收藏项已永久保留）"))
        }
        SettingsAction::AddCustomFavorite(draft) => {
            let fav_dir = handles.favorites.fav_dir();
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
            let fav_dir = handles.favorites.fav_dir();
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
            let fav_dir = handles.favorites.fav_dir();
            favorites_store::remove_custom(&fav_dir, &title, &target)
                .map_err(|e| format!("删除自定义收藏失败: {e}"))?;
            force_fav = true;
            Some("已从自定义收藏移除".to_string())
        }
        SettingsAction::CompleteOnboarding { open_launcher } => {
            core.set_onboarding_completed(true);
            should_open_launcher = open_launcher;
            None
        }
        SettingsAction::SetHotkeyCapture(_) => None,
    };
    let model = core.settings_snapshot();
    let diagnostics = collect_diagnostics(handles, force_fav);
    if force_fav {
        core.refresh_module_results(&"favorites".into());
    }
    if report_permissions && diagnostics.is_macos {
        let paste = if diagnostics.ax_trusted {
            "自动粘贴已启用"
        } else {
            "辅助功能未开启，复制后按 ⌘V 粘贴"
        };
        let safari = if diagnostics.fda_granted {
            "Safari 书签可读取"
        } else {
            "尚未读取 Safari 书签"
        };
        notice = Some(format!("{paste}。{safari}。"));
    }
    if report_bookmarks {
        let n = diagnostics.browser_bookmark_count;
        notice = Some(if n == 0 {
            "没有读到可用的网页书签。请检查下方来源，或添加浏览器导出的 HTML。".into()
        } else {
            format!("已读取 {n} 条书签。可从菜单栏打开「浏览器书签」。")
        });
    }
    Ok((
        SettingsRefreshPayload {
            model,
            diagnostics,
            notice,
        },
        should_open_launcher,
    ))
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(code) = try_handle_cli_args(&args) {
        return code;
    }

    malloc::ensure_malloc_large_cache_disabled(false);

    if !rune::is_headless() && !rune::single_instance(APP_ID) {
        return ExitCode::SUCCESS;
    }

    let storage_root = resolve_storage_root();
    let _ = std::fs::create_dir_all(&storage_root);
    sakana_protocol::log::init(&storage_root.join(sakana_protocol::log::LOG_FILE_NAME));
    prepare_desktop_startup();

    let hotkey_ctrl = Arc::new(HotkeyController::<RuneHotkeyBackend>::new());
    let (core, handles) = build_runtime_core(storage_root, Arc::clone(&hotkey_ctrl));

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

    // 剪贴板捕获单工后台线程（合批队列容量 1，零阻塞 UI 线程，落库后即时刷新已打开的剪贴板列表）。
    let clip_refresh_slot: Arc<Mutex<Option<AppHandle<LauncherState>>>> =
        Arc::new(Mutex::new(None));
    let (clip_tx, clip_rx) = mpsc::sync_channel::<()>(1);
    {
        let handle = handles.clipboard.clone();
        let refresh_slot = Arc::clone(&clip_refresh_slot);
        let _ = std::thread::Builder::new()
            .name("sakana-clip-capture".into())
            .spawn(move || {
                while clip_rx.recv().is_ok() {
                    if handle.capture_if_changed_reported()
                        && let Some(lh) = refresh_slot
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .clone()
                    {
                        lh.update(|s, tx| {
                            s.core.refresh_module_results(&"clipboard".into());
                            s.after_core_change(true, tx);
                        });
                    }
                }
            });
    }

    let core_slot = Mutex::new(Some(core));
    let initial_model_slot = Mutex::new(Some(initial_settings_model));
    let clip_tx_slot = clip_tx.clone();
    let seed_slots = initial_hotkey_slots(initial_hotkey, initial_clip_hotkey, initial_fav_hotkey);
    hotkey_ctrl.seed_desired(&seed_slots);
    let hotkey_for_run = Arc::clone(&hotkey_ctrl);

    install_runtime_app_icon();

    rune::run_windows(move |_displays| {
        let launcher_spec = AppSpec::<LauncherState> {
            setup: Some(|s, waker| s.attach_waker(waker)),
            poll: Some(|s, _dt, tx| s.poll_ui(tx)),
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
        *clip_refresh_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle.clone());
        let me = handle.clone();
        let me_tray = handle.clone();
        hotkey_for_run.attach_backend(RuneHotkeyBackend {
            handle: handle.clone(),
        });

        let open_settings_window: Arc<dyn Fn(Option<SettingsTab>) + Send + Sync> = {
            let lh = handle.clone();
            let sh = settings_handle.clone();
            let h = handles.clone();
            Arc::new(move |tab: Option<SettingsTab>| {
                let sh2 = sh.clone();
                let h2 = h.clone();
                lh.update(move |launcher, _tx| {
                    let model = launcher.core.settings_snapshot();
                    let diag = collect_diagnostics(&h2, tab == Some(SettingsTab::Favorites));
                    sh2.update(move |sw, _tx| {
                        sw.sync_snapshot(model, diag, Some(SettingsWindowMode::Settings));
                        if let Some(tab) = tab {
                            sw.select_tab(tab);
                        }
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
            let h_boot = handles.clone();
            handle.update(move |launcher, _tx| {
                updater::configure(launcher.core.auto_update_check());
                let boot_slots =
                    initial_hotkey_slots(initial_hotkey, initial_clip_hotkey, initial_fav_hotkey);
                let boot_warnings = boot_ctrl.init_boot(&boot_slots);
                for (slot, err) in &boot_warnings {
                    logln!("[warn] initial global hotkey bind failed ({slot}): {err}");
                }
                if !initial_onboarding_done {
                    let boot_warn = boot_warnings
                        .first()
                        .map(|(_, err)| format!("{err}，可在「2 快捷键」重新录制"));
                    let model = launcher.core.settings_snapshot();
                    let diag = collect_diagnostics(&h_boot, false);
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
        let app_for_trim = handles.app_trim.clone();
        let clip_for_trim = handles.clipboard.clone();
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
                ui.set_open_settings_tab_hook(Box::new(move |tab| {
                    open_settings_for_launcher(tab);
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
                            if eff_ctx.force_english && ime_eff.borrow().is_none() {
                                *ime_eff.borrow_mut() = SavedInputSource::switch_to_english();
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
        let sw_handles = handles.clone();
        let sw_hk_ctrl = Arc::clone(&hotkey_for_run);
        let initial_mode = if initial_onboarding_done {
            SettingsWindowMode::Settings
        } else {
            SettingsWindowMode::Onboarding(OnboardingStep::WelcomePermissions)
        };

        let settings_app = settings_app
            .init(move || {
                let diag = collect_diagnostics(&sw_handles, false);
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
                    let h = sw_handles.clone();
                    lh.update(move |launcher, tx| {
                        let result = execute_settings_action(&mut launcher.core, &h, action).map(
                            |(payload, open_launcher)| {
                                if open_launcher {
                                    launcher.dispatch_core_event(
                                        CoreEvent::Host(HostEvent::ShowRequested),
                                        tx,
                                    );
                                }
                                payload
                            },
                        );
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
                if focused {
                    sw.on_window_focus_gained();
                } else {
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

#[cfg(test)]
mod tests {
    use super::*;
    use sakana_protocol::{Key, Modifiers, SettingValue};
    use sakana_ui::CustomFavoriteDraft;
    use std::ffi::OsString;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_dir(tag: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "sakana-main-test-{tag}-{}-{nanos}-{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }

    struct StubHotkeyBackend {
        next_id: AtomicU64,
    }

    impl StubHotkeyBackend {
        fn new() -> Self {
            Self {
                next_id: AtomicU64::new(1),
            }
        }
    }

    impl HotkeyBackend for StubHotkeyBackend {
        type RegId = u64;

        fn register(&self, _slot: &str, _hotkey: &Hotkey) -> Result<Self::RegId, HotkeyBindError> {
            Ok(self.next_id.fetch_add(1, Ordering::Relaxed))
        }

        fn unregister(&self, _id: Self::RegId) {}

        fn conflict_owner(&self, _hotkey: &Hotkey) -> Option<String> {
            None
        }
    }

    #[test]
    fn hotkey_meta_and_initial_slots_cover_all_entries() {
        let (id, _, dispatch) = hotkey_meta("core.hotkey").expect("core.hotkey");
        assert_eq!(id, SHORTCUT_TOGGLE_ID);
        assert!(matches!(dispatch, HotkeyDispatch::ToggleLauncher));

        let (cid, _, cdisp) = hotkey_meta(KEY_CLIPBOARD_HOTKEY).expect("clip hotkey");
        assert_eq!(cid, SHORTCUT_CLIPBOARD_ID);
        assert!(matches!(cdisp, HotkeyDispatch::OpenModule("clipboard")));

        let (fid, _, fdisp) = hotkey_meta(KEY_FAVORITES_HOTKEY).expect("fav hotkey");
        assert_eq!(fid, SHORTCUT_FAVORITES_ID);
        assert!(matches!(fdisp, HotkeyDispatch::OpenModule("favorites")));

        assert!(hotkey_meta("module.unknown.hotkey").is_none());

        let hk1: Hotkey = "alt+space".parse().unwrap();
        let hk2: Hotkey = "alt+shift+v".parse().unwrap();
        let hk3: Hotkey = "alt+shift+f".parse().unwrap();
        let slots = initial_hotkey_slots(hk1, Some(hk2), Some(hk3));
        assert_eq!(slots.len(), 3);
        assert_eq!(slots[0], ("core.hotkey", hk1));
        assert_eq!(slots[1], (KEY_CLIPBOARD_HOTKEY, hk2));
        assert_eq!(slots[2], (KEY_FAVORITES_HOTKEY, hk3));
    }

    #[test]
    fn env_helpers_and_embedded_icon_work() {
        let custom = resolve_storage_root_from(Some(OsString::from("/tmp/sakana-custom")));
        assert_eq!(custom, PathBuf::from("/tmp/sakana-custom"));

        let fallback = resolve_storage_root_from(None);
        assert!(fallback.ends_with("sakana") || fallback == std::path::Path::new(".sakana"));

        assert_eq!(parse_hotkey_str(Some("alt+space")), Some(Hotkey::default()));
        assert!(parse_hotkey_str(Some("invalid-key")).is_none());
        assert!(parse_hotkey_str(None).is_none());

        let icon_bytes = embedded_app_icon_bytes().expect("embedded app icon bytes");
        assert!(!icon_bytes.is_empty());
    }

    #[test]
    fn tray_fish_icon_renders_non_empty_1x_and_2x_templates() {
        for size in [18u32, 36u32] {
            let rgba = render_tray_fish_rgba(size);
            assert_eq!(rgba.len(), (size * size * 4) as usize);
            let (pixels, rem) = rgba.as_chunks::<4>();
            assert!(rem.is_empty());
            let opaque_pixels = pixels.iter().filter(|px| px[3] > 200).count();
            let transparent_pixels = pixels.iter().filter(|px| px[3] == 0).count();
            assert!(
                opaque_pixels > 20,
                "size={size} should have visible fish silhouette"
            );
            assert!(
                transparent_pixels > 20,
                "size={size} should keep transparent margins"
            );
            // 模板图标仅使用纯黑 RGB + alpha 通道
            assert!(
                pixels
                    .iter()
                    .all(|px| px[0] == 0 && px[1] == 0 && px[2] == 0)
            );
        }
        let _tray_icon = build_tray_icon();
    }

    #[test]
    fn mini_pool_spawner_executes_concurrent_jobs() {
        let spawner = MiniPoolSpawner::new(2);
        let (tx, rx) = mpsc::channel();
        for idx in 0..4usize {
            let tx = tx.clone();
            spawner.spawn(Box::pin(async move {
                let _ = tx.send(idx);
            }));
        }
        drop(tx);
        let mut got: Vec<usize> = rx.iter().collect();
        got.sort_unstable();
        assert_eq!(got, vec![0, 1, 2, 3]);
    }

    #[test]
    fn rune_hotkey_backend_validates_slots_modifiers_and_not_running() {
        let spec = AppSpec::<LauncherState>::new(
            "sakana-test",
            (WINDOW_WIDTH, WINDOW_HEIGHT),
            || unreachable!("not launched"),
            launcher_view,
        );
        let app = App::new(spec).windowless();
        let backend = RuneHotkeyBackend {
            handle: app.handle(),
        };

        let hk = Hotkey::default();
        assert!(matches!(
            backend.register("unknown.slot", &hk),
            Err(HotkeyBindError::Invalid(_))
        ));

        let bare = Hotkey {
            modifiers: Modifiers::NONE,
            key: Key::Space,
        };
        assert!(matches!(
            backend.register("core.hotkey", &bare),
            Err(HotkeyBindError::Invalid(_))
        ));

        // 未运行事件循环时应返回 NotRunning，而非 panic
        assert!(matches!(
            backend.register("core.hotkey", &hk),
            Err(HotkeyBindError::NotRunning)
        ));
        assert!(backend.conflict_owner(&hk).is_none());
    }

    #[test]
    fn cli_subcommands_dispatch_and_image_thumb_helper() {
        assert_eq!(
            try_handle_cli_args(&["--version".into()]),
            Some(ExitCode::SUCCESS)
        );
        assert_eq!(try_handle_cli_args(&["-V".into()]), Some(ExitCode::SUCCESS));
        assert_eq!(
            try_handle_cli_args(&["--help".into()]),
            Some(ExitCode::SUCCESS)
        );
        assert_eq!(
            try_handle_cli_args(&["--verify-state-graph".into()]),
            Some(ExitCode::SUCCESS)
        );
        assert_eq!(
            try_handle_cli_args(&["--verify-macos-bridge".into()]),
            Some(ExitCode::SUCCESS)
        );
        assert_eq!(
            try_handle_cli_args(&["--state-graph-mermaid".into()]),
            Some(ExitCode::SUCCESS)
        );
        assert!(try_handle_cli_args(&[]).is_none());

        // 缺少参数时 image helper 返回 FAILURE
        assert_eq!(
            try_handle_cli_args(&[HELPER_FLAG.into()]),
            Some(ExitCode::FAILURE)
        );

        // 正常 PNG 输入时生成主图/预览图/图标缩略图并返回 SUCCESS
        let dir = unique_temp_dir("thumb");
        let src = dir.join("src.png");
        let dst_img = dir.join("img.png");
        let dst_preview = dir.join("preview.png");
        let dst_icon = dir.join("icon.png");
        let img = image::RgbaImage::from_pixel(32, 32, image::Rgba([20, 120, 220, 255]));
        img.save(&src).expect("write test png");
        let code = try_handle_cli_args(&[
            HELPER_FLAG.into(),
            src.to_string_lossy().into_owned(),
            dst_img.to_string_lossy().into_owned(),
            dst_preview.to_string_lossy().into_owned(),
            dst_icon.to_string_lossy().into_owned(),
        ]);
        assert_eq!(code, Some(ExitCode::SUCCESS));
        assert!(dst_img.is_file() && dst_preview.is_file() && dst_icon.is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn installed_browser_is_visible_before_first_profile_and_never_hides_real_sources() {
        let dir = unique_temp_dir("installed-browser");
        let roots = [dir.join("Applications"), dir.join("user/Applications")];
        assert!(browser_source_views(vec![], &roots).is_empty());
        for root in &roots {
            std::fs::create_dir_all(root.join("Google Chrome.app")).unwrap();
            let rows = browser_source_views(vec![], &roots);
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].browser_name, "Chrome");
            assert_eq!(rows[0].count, 0);
            assert!(rows[0].profile.contains("已安装"));
            std::fs::remove_dir(root.join("Google Chrome.app")).unwrap();
        }
        std::fs::create_dir_all(roots[0].join("Google Chrome.app")).unwrap();
        std::fs::create_dir_all(roots[1].join("Google Chrome.app")).unwrap();
        assert_eq!(browser_source_views(vec![], &roots).len(), 1);
        let rows = browser_source_views(
            vec![BrowserSourceStatus {
                browser_name: "Chrome".into(),
                path: dir.join("Default"),
                profile: "私人".into(),
                state: SourceScanState::PermissionDenied,
                count: 0,
            }],
            &roots,
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].profile, "私人");
        assert!(rows[0].permission_denied);
        let rows = browser_source_views(
            [
                "Library/Safari/Bookmarks.plist",
                "Downloads/bookmarks.plist",
            ]
            .map(|path| BrowserSourceStatus {
                browser_name: "Safari".into(),
                path: dir.join(path),
                profile: "Default".into(),
                state: SourceScanState::PermissionDenied,
                count: 0,
            })
            .into(),
            &[],
        );
        assert_eq!(rows[0].browser_name, "Safari");
        assert_eq!(rows[1].browser_name, "自选 Safari 文件");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn bookmark_filter_reaches_macos_account_bookmarks_beyond_the_result_limit() {
        struct Inline;
        impl TaskSpawner for Inline {
            fn spawn(&self, task: BoxFuture<'static, ()>) {
                futures::executor::block_on(task);
            }
        }
        let dir = unique_temp_dir("bookmark-filter");
        let home = dir.join("home");
        let profile = home.join("Library/Application Support/Google/Chrome/Profile 3");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::create_dir_all(home.join("Applications/Google Chrome.app")).unwrap();
        let app_roots = [home.join("Applications")];
        std::fs::write(
            profile.join("Bookmarks"),
            r#"{"roots":{"bookmark_bar":{"type":"folder","children":[]}}}"#,
        )
        .unwrap();
        std::fs::write(
            profile.join("AccountBookmarks"),
            r#"{"roots":{"bookmark_bar":{
            "type":"folder","children":[{"type":"folder","name":"技术文档","children":[
            {"type":"url","name":"Rust 指南","url":"https://doc.rust-lang.org/book/"}
        ]}]}}}"#,
        )
        .unwrap();
        let mut registry = ModuleRegistry::new();
        registry
            .register(Box::new(AppModule::with_roots(vec![dir.join("Apps")])))
            .unwrap();
        let favorites = FavoritesModule::with_home(home);
        let handle = favorites.handle();
        registry.register(Box::new(favorites)).unwrap();
        let mut core = Core::new(
            CoreConfig {
                storage_root: dir.clone(),
                result_limit: 5,
                ..CoreConfig::default()
            },
            registry,
            Arc::new(Inline),
        )
        .unwrap();
        let mut rx = core.take_event_receiver();
        for i in 0..6 {
            favorites_store::upsert_custom(
                &handle.fav_dir(),
                CustomFavorite {
                    title: format!("自定义 {i}"),
                    kind: FavoriteKind::Url,
                    target: format!("https://test.example/{i}"),
                    alias: None,
                    browser: None,
                },
            )
            .unwrap();
        }
        let report = handle.scan_report();
        assert_eq!(report.browser_bookmark_count, 1);
        let rows = browser_source_views(report.browser_sources, &app_roots);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].count, 1);
        assert!(rows[0].profile.contains("账户"));
        core.open_session();
        core.input_changed("Rust 指南".into());
        while let Ok(event) = rx.try_recv() {
            core.handle_event(event);
        }
        assert!(
            core.session()
                .unwrap()
                .results
                .iter()
                .any(|item| { item.owner().is_some_and(|id| id.as_str() == "favorites") })
        );
        core.open_module("favorites".into());
        while let Ok(event) = rx.try_recv() {
            core.handle_event(event);
        }
        let mut state = LauncherState::new(core);
        state.refresh_snapshot();
        assert_eq!(state.rows.len(), 5);
        assert!(state.rows.iter().all(|r| r.title.starts_with("自定义")));
        let mut rt = rune::Runtime::new(
            state,
            launcher_view,
            (WINDOW_WIDTH, WINDOW_HEIGHT),
            rune::Env::new(true, 2.0),
        );
        rt.frame(0.0);
        rt.click("filter-@bm");
        rt.update(|s, tx| {
            while let Ok(event) = rx.try_recv() {
                s.dispatch_core_event(event, tx);
            }
        });
        rt.frame(0.1);
        assert_eq!(rt.state.rows.len(), 1);
        let row = &rt.state.rows[0];
        assert_eq!(row.title.as_ref(), "Rust 指南");
        assert!(row.subtitle.as_deref().unwrap().contains("技术文档"));
        assert_eq!(row.badges[0].text.as_ref(), "Chrome");
        assert!(rt.find("result-row-0").is_some());
        // 首页直接进入同一个筛选，无需先切换到收藏夹或记住触发词。
        rt.update(|s, tx| {
            s.open_module("app".into(), tx);
            while let Ok(event) = rx.try_recv() {
                s.dispatch_core_event(event, tx);
            }
        });
        rt.frame(0.12);
        assert!(rt.find("scope-filter-@bm").is_some());
        rt.click("scope-filter-@bm");
        rt.update(|s, tx| {
            while let Ok(event) = rx.try_recv() {
                s.dispatch_core_event(event, tx);
            }
        });
        rt.frame(0.14);
        assert_eq!(rt.state.rows.len(), 1);
        assert_eq!(rt.state.rows[0].title.as_ref(), "Rust 指南");
        // 设置中重扫时，旧查询的回执不能把已经移除的书签带回来。
        rt.update(|s, tx| {
            s.core.refresh_module_results(&"favorites".into());
            std::fs::remove_file(profile.join("AccountBookmarks")).unwrap();
            assert_eq!(handle.force_rescan().browser_bookmark_count, 0);
            s.core.refresh_module_results(&"favorites".into());
            assert!(!s.core.handle_event(rx.try_recv().unwrap()));
            s.dispatch_core_event(rx.try_recv().unwrap(), tx);
        });
        rt.frame(0.1);
        assert!(rt.state.rows.is_empty());
        assert!(rt.find("results-empty").is_some());
        assert!(rt.find("open-bookmark-sources").is_some());
        let issues = sakana_ui::layout_audit::layout_violations(
            &rt.elements(),
            (WINDOW_WIDTH, WINDOW_HEIGHT),
        );
        assert!(issues.is_empty(), "{issues:?}");
        let selected = Rc::new(RefCell::new(None));
        let target = Rc::clone(&selected);
        rt.state
            .set_open_settings_tab_hook(Box::new(move |tab| *target.borrow_mut() = tab));
        rt.click("open-bookmark-sources");
        assert_eq!(*selected.borrow(), Some(SettingsTab::Favorites));
        drop(rt);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn runtime_core_and_settings_actions_execute_end_to_end() {
        let dir = unique_temp_dir("settings");
        let hotkey_ctrl = Arc::new(HotkeyController::<StubHotkeyBackend>::new());
        hotkey_ctrl.attach_backend(StubHotkeyBackend::new());
        let (mut core, handles) = build_runtime_core(dir.clone(), Arc::clone(&hotkey_ctrl));

        let model = core.settings_snapshot();
        for (key, path) in [
            ("module.ext.dir", dir.join("extensions")),
            (
                "module.favorites.custom_file",
                handles.favorites.custom_file_path(),
            ),
        ] {
            assert!(path.exists());
            assert_eq!(
                model
                    .rows
                    .iter()
                    .find(|row| row.key.as_ref() == key)
                    .unwrap()
                    .value,
                SettingValue::Path(path)
            );
        }

        let initial_hk = core.hotkey();
        let slots = initial_hotkey_slots(
            initial_hk,
            core.module_hotkey(KEY_CLIPBOARD_HOTKEY),
            core.module_hotkey(KEY_FAVORITES_HOTKEY),
        );
        hotkey_ctrl.seed_desired(&slots);
        assert!(hotkey_ctrl.init_boot(&slots).is_empty());

        // ApplySetting（布尔开关与热键）
        let (payload, open) = execute_settings_action(
            &mut core,
            &handles,
            SettingsAction::ApplySetting {
                key: "core.force_english".into(),
                value: SettingValue::Bool(false),
            },
        )
        .expect("apply bool setting");
        assert!(!open);
        assert!(payload.notice.is_some());

        let new_hk: Hotkey = "ctrl+alt+k".parse().unwrap();
        execute_settings_action(
            &mut core,
            &handles,
            SettingsAction::ApplySetting {
                key: "core.hotkey".into(),
                value: SettingValue::Hotkey(new_hk),
            },
        )
        .expect("apply core hotkey");

        let new_clip_hk: Hotkey = "ctrl+alt+v".parse().unwrap();
        execute_settings_action(
            &mut core,
            &handles,
            SettingsAction::ApplySetting {
                key: KEY_CLIPBOARD_HOTKEY.into(),
                value: SettingValue::Hotkey(new_clip_hk),
            },
        )
        .expect("apply clipboard hotkey");

        // ApplySettingText（整数 + 收藏夹额外目录触发重扫）
        execute_settings_action(
            &mut core,
            &handles,
            SettingsAction::ApplySettingText {
                key: "module.clipboard.max_items".into(),
                text: "250".into(),
            },
        )
        .expect("apply max_items");
        execute_settings_action(
            &mut core,
            &handles,
            SettingsAction::ApplySettingText {
                key: "module.favorites.extra_dirs".into(),
                text: dir.to_string_lossy().into_owned(),
            },
        )
        .expect("apply extra_dirs");

        // 搜索行为同样走真实独立设置窗动作桥，并立即反映到 Core 查询配置。
        execute_settings_action(
            &mut core,
            &handles,
            SettingsAction::ApplySettingText {
                key: "core.query_debounce_ms".into(),
                text: "120".into(),
            },
        )
        .expect("apply query debounce");
        assert_eq!(core.query_debounce_ms(), 120);
        execute_settings_action(
            &mut core,
            &handles,
            SettingsAction::ApplySetting {
                key: "core.result_limit".into(),
                value: SettingValue::Integer(35),
            },
        )
        .expect("apply result limit");
        assert_eq!(core.result_limit(), 35);
        execute_settings_action(
            &mut core,
            &handles,
            SettingsAction::ApplySetting {
                key: KEY_AUTO_UPDATE_CHECK.into(),
                value: SettingValue::Bool(false),
            },
        )
        .expect("apply automatic update preference");
        assert!(!core.auto_update_check());
        #[cfg(not(target_os = "macos"))]
        assert!(
            execute_settings_action(&mut core, &handles, SettingsAction::CheckForUpdates).is_err()
        );

        // 无效路径键应安全返回 Err（不启动外部程序）
        assert!(
            execute_settings_action(
                &mut core,
                &handles,
                SettingsAction::OpenSettingPath {
                    key: "nonexistent.path.key".into(),
                },
            )
            .is_err()
        );

        // 诊断刷新 / 重扫应用 / 重扫收藏 / 清空剪贴板非收藏
        let (p_diag, _) =
            execute_settings_action(&mut core, &handles, SettingsAction::RefreshDiagnostics)
                .expect("refresh diagnostics");
        assert!(p_diag.notice.is_some());

        let (p_apps, _) = execute_settings_action(&mut core, &handles, SettingsAction::RescanApps)
            .expect("rescan apps");
        assert!(p_apps.notice.unwrap_or_default().contains("应用重扫完成"));

        let (p_fav, _) =
            execute_settings_action(&mut core, &handles, SettingsAction::RescanFavorites)
                .expect("rescan favorites");
        assert!(p_fav.notice.is_some());

        let (p_clip, _) = execute_settings_action(
            &mut core,
            &handles,
            SettingsAction::ClearClipboardNonFavorites,
        )
        .expect("clear clipboard");
        assert!(p_clip.notice.unwrap_or_default().contains("已清空"));

        // 自定义收藏夹增 / 改 / 删（覆盖 Url / Path / Snippet 与别名）
        for (kind, title, target, alias) in [
            (CustomFavKind::Url, "GitHub", "https://github.com", "gh"),
            (CustomFavKind::Path, "Temp", "/tmp", ""),
            (CustomFavKind::Snippet, "Greet", "hello world", "hi"),
        ] {
            execute_settings_action(
                &mut core,
                &handles,
                SettingsAction::AddCustomFavorite(CustomFavoriteDraft {
                    title: title.into(),
                    kind,
                    target: target.into(),
                    alias: alias.into(),
                }),
            )
            .expect("add custom favorite");
        }

        let (p_upd, _) = execute_settings_action(
            &mut core,
            &handles,
            SettingsAction::UpdateCustomFavorite {
                old_title: "GitHub".into(),
                old_target: "https://github.com".into(),
                draft: CustomFavoriteDraft {
                    title: "GitHub Home".into(),
                    kind: CustomFavKind::Url,
                    target: "https://github.com/cyber-fishing".into(),
                    alias: "cf".into(),
                },
            },
        )
        .expect("update custom favorite");
        assert_eq!(p_upd.diagnostics.custom_favorites.len(), 3);

        let (p_del, _) = execute_settings_action(
            &mut core,
            &handles,
            SettingsAction::RemoveCustomFavorite {
                title: "GitHub Home".into(),
                target: "https://github.com/cyber-fishing".into(),
            },
        )
        .expect("remove custom favorite");
        assert_eq!(p_del.diagnostics.custom_favorites.len(), 2);

        // CompleteOnboarding + SetHotkeyCapture no-op 分支
        let (_, should_open) = execute_settings_action(
            &mut core,
            &handles,
            SettingsAction::CompleteOnboarding {
                open_launcher: true,
            },
        )
        .expect("complete onboarding");
        assert!(should_open);
        assert!(core.onboarding_completed());

        let (_, open_cap) =
            execute_settings_action(&mut core, &handles, SettingsAction::SetHotkeyCapture(true))
                .expect("set hotkey capture");
        assert!(!open_cap);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
