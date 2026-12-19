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
    Core, CoreConfig, CoreEffect, CoreEvent, HostEvent, ModuleRegistry, TaskSpawner,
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
use std::collections::HashMap;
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

#[derive(Clone, Copy)]
enum HotkeyDispatch {
    ToggleLauncher,
    OpenPrefix(&'static str),
}

struct BoundHotkeySlot {
    active_id: ShortcutId,
    active_hotkey: Hotkey,
}

/// 运行时多热键动态绑定表：每个槽位均先注册新热键、成功后再注销旧热键，冲突时零窗口期保留原热键。
#[derive(Default)]
struct LiveHotkeyBinding {
    handle: Option<AppHandle<LauncherState>>,
    slots: HashMap<String, BoundHotkeySlot>,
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

fn apply_live_hotkey(
    slot: &Arc<Mutex<LiveHotkeyBinding>>,
    setting_key: &str,
    hotkey: &Hotkey,
) -> Result<(), String> {
    let Some((shortcut_id, desc, dispatch)) = hotkey_meta(setting_key) else {
        return Ok(());
    };
    let accel = hotkey.to_rune_accelerator();
    let shortcut: Shortcut = accel
        .parse()
        .map_err(|e| format!("无效快捷键 {hotkey} ({accel}): {e}"))?;
    shortcut
        .require_modifier()
        .map_err(|_| "全局热键至少需要 ⌘ / ⌃ / ⌥ 修饰键或功能键".to_string())?;

    let (handle, prev_id) = {
        let guard = slot.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = guard.slots.get(setting_key)
            && existing.active_hotkey == *hotkey
        {
            return Ok(());
        }
        // 禁止本应用内不同入口绑定到同一个热键
        for (other_key, bound) in &guard.slots {
            if other_key != setting_key && bound.active_hotkey == *hotkey {
                return Err(format!(
                    "热键 {hotkey} 已绑定给 {other_key}，请换一个组合键"
                ));
            }
        }
        let Some(handle) = guard.handle.clone() else {
            return Err("热键服务尚未就绪，请稍后重试".into());
        };
        (handle, guard.slots.get(setting_key).map(|b| b.active_id))
    };

    // 事务化切换：先注册新热键，成功后再注销旧热键；任何冲突/权限错误均完整保留旧热键。
    let register_res =
        handle.register_shortcut_named(shortcut.clone(), shortcut_id, desc, move |s, tx| {
            match dispatch {
                HotkeyDispatch::ToggleLauncher => {
                    s.dispatch_core_event(CoreEvent::Host(HostEvent::HotkeyPressed), tx);
                }
                HotkeyDispatch::OpenPrefix(prefix) => {
                    s.dispatch_core_event(
                        CoreEvent::Host(HostEvent::OpenWithInput(prefix.into())),
                        tx,
                    );
                }
            }
        });
    let new_id = match register_res {
        Ok(id) => id,
        Err(ShortcutError::Conflict) => {
            if let Some(owner) = handle.shortcut_owner(&shortcut) {
                return Err(format!("热键 {hotkey} 已被 {owner} 占用，保留原热键"));
            }
            return Err(format!("热键 {hotkey} 已被其他应用占用，保留原热键"));
        }
        Err(ShortcutError::PermissionDenied) => {
            return Err("系统拒绝了全局热键权限请求，保留原热键".into());
        }
        Err(err) => {
            return Err(format!("注册热键 {hotkey} 失败: {err}"));
        }
    };

    let old_to_drop = {
        let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .slots
            .insert(
                setting_key.to_string(),
                BoundHotkeySlot {
                    active_id: new_id,
                    active_hotkey: *hotkey,
                },
            )
            .map(|b| b.active_id)
            .or(prev_id)
    };
    if let Some(old_id) = old_to_drop
        && old_id != new_id
    {
        let _ = handle.unregister_shortcut(old_id);
    }
    logln!("[hotkey] live bound {setting_key}={accel}");
    Ok(())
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

/// 生成极简 18×18 单色模板菜单栏图标（macOS 自动适配浅/深色菜单栏，零外部资源依赖）。
fn build_tray_icon() -> TrayIcon {
    const W: u32 = 18;
    const H: u32 = 18;
    let mut rgba = vec![0u8; (W * H * 4) as usize];
    let mut put = |x: u32, y: u32, alpha: u8| {
        if x < W && y < H {
            let i = ((y * W + x) * 4) as usize;
            rgba[i] = 0;
            rgba[i + 1] = 0;
            rgba[i + 2] = 0;
            rgba[i + 3] = alpha;
        }
    };
    for y in 4..14 {
        let dy = (y as i32 - 9).unsigned_abs();
        let span = 5u32.saturating_sub(dy);
        for dx in 0..=span {
            let alpha = if dx == span { 230 } else { 190 };
            put(7u32.saturating_sub(dx), y, alpha);
            put(7 + dx, y, alpha);
        }
    }
    for y in 6..12 {
        let dy = (y as i32 - 9).unsigned_abs();
        put(13 + dy / 2, y, 220);
        put(14 + dy / 2, y, 220);
    }
    TrayIcon::rgba(W, H, rgba).template(true)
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
        let (sys_apps, icon_ok) = {
            let apps = sakana_macos::apps::discover_apps(&[PathBuf::from("/System/Applications")]);
            let icon_ok = apps.first().is_some_and(|a| {
                sakana_macos::icon::workspace_icon_png(&a.bundle_path, 32)
                    .is_some_and(|png| png.starts_with(b"\x89PNG\r\n\x1a\n"))
            });
            (apps.len(), icon_ok)
        };
        #[cfg(not(target_os = "macos"))]
        let (sys_apps, icon_ok) = (0usize, false);
        println!(
            "[OK] native-bridge: ime_switched={switched} ax_trusted={trusted} change_count={cc} concealed={concealed} sys_apps={sys_apps} icon_ok={icon_ok}"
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

    let live_hotkey = Arc::new(Mutex::new(LiveHotkeyBinding::default()));
    let hotkey_for_core = Arc::clone(&live_hotkey);
    let apply_hotkey = move |hk: &Hotkey| -> Result<(), String> {
        if rune::is_headless() {
            return Ok(());
        }
        apply_live_hotkey(&hotkey_for_core, "core.hotkey", hk)
    };
    let mod_hotkey_for_core = Arc::clone(&live_hotkey);
    let apply_module_hotkey = move |key: &str, hk: &Hotkey| -> Result<(), String> {
        if rune::is_headless() {
            return Ok(());
        }
        apply_live_hotkey(&mod_hotkey_for_core, key, hk)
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
    let hotkey_for_run = Arc::clone(&live_hotkey);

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
        {
            let mut guard = hotkey_for_run.lock().unwrap_or_else(|e| e.into_inner());
            guard.handle = Some(handle.clone());
        }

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

        // 在宿主事件循环就绪后的首个 UI 回调动态注册全部全局热键；首次安装自动打开 4 步引导向导。
        if !rune::is_headless() {
            let boot_slot = Arc::clone(&hotkey_for_run);
            let open_ob = Arc::clone(&open_settings_window);
            handle.update(move |_s, _tx| {
                if let Err(err) = apply_live_hotkey(&boot_slot, "core.hotkey", &initial_hotkey) {
                    logln!("[warn] initial global hotkey bind failed: {err}");
                }
                if let Some(hk) = initial_clip_hotkey
                    && let Err(err) = apply_live_hotkey(&boot_slot, KEY_CLIPBOARD_HOTKEY, &hk)
                {
                    logln!("[warn] clipboard hotkey bind failed: {err}");
                }
                if let Some(hk) = initial_fav_hotkey
                    && let Err(err) = apply_live_hotkey(&boot_slot, KEY_FAVORITES_HOTKEY, &hk)
                {
                    logln!("[warn] favorites hotkey bind failed: {err}");
                }
                if !initial_onboarding_done {
                    open_ob(SettingsWindowMode::Onboarding(
                        OnboardingStep::WelcomePermissions,
                    ));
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
        let initial_mode = if initial_onboarding_done {
            SettingsWindowMode::Settings
        } else {
            SettingsWindowMode::Onboarding(OnboardingStep::WelcomePermissions)
        };

        let settings_app = settings_app.init(move || {
            let diag = collect_diagnostics(&sw_app, &sw_clip, &sw_fav, &sw_ext, false);
            let mut state = SettingsWindowState::new(initial_mode, initial_model, diag);
            state.set_action_handler(Box::new(move |action| {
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
                                Some(format!("已清空 {removed} 条非收藏历史（收藏项已永久保留）"))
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
                        sw.apply_refresh_result(result);
                    });
                });
                Ok(SettingsActionOutcome::Pending)
            }));
            state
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
