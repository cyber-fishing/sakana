//! sakana-module-app —— macOS 应用搜索与启动（默认无前缀模态）。
//!
//! 职责：
//! - 后台扫描 `.app` bundle（支持 `Info.plist` 与中文本地化名称），不阻塞冷启动；
//! - 英文 / 拼音全拼 / 拼音首字母 / 英文别名模糊匹配 + `usage_bonus` 频次近因排序；
//! - 空输入展示最常用应用（冷启动无 usage 时按名称给出首批可用应用）；
//! - 输入或粘贴 URL 时置顶「打开链接」快捷行；
//! - 64px 磁盘缓存 + 96 槽有界内存 LRU 异步图标。

mod icon_cache;

use icon_cache::AppIconStore;
use sakana_macos::apps::{self, DiscoveredApp};
use sakana_macos::{launch, pasteboard};
use sakana_protocol::*;
use sakana_util_common::{matcher, pinyin_index, url, usage_bonus};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};

const SETTING_EXTRA_DIRS: &str = "extra_dirs";
const ACTION_REVEAL: ActionId = ActionId(1);
const ACTION_COPY_PATH: ActionId = ActionId(2);
const ACTION_REFRESH_CATALOG: ActionId = ActionId(3);
const LAZY_REFRESH_MIN_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Clone, Debug)]
struct AppEntry {
    id: u64,
    item_key: String,
    display_name: Arc<str>,
    subtitle: Arc<str>,
    aliases: Vec<String>,
    pinyin_full: String,
    pinyin_initials: String,
    bundle_path: PathBuf,
    icon_path: Option<PathBuf>,
    icon_cache_key: String,
}

#[derive(Clone, Debug)]
enum AppItemPayload {
    App(Arc<AppEntry>),
    OpenUrl { url: String, domain: String },
}

struct CatalogState {
    entries: Option<Arc<Vec<Arc<AppEntry>>>>,
    roots: Vec<PathBuf>,
    dir_fp: Vec<(PathBuf, Option<SystemTime>)>,
    last_checked: Option<Instant>,
    scanning: bool,
    /// 单调递增扫描代号：任何早于 `latest_gen` 的慢速后台扫描回执直接丢弃，杜绝旧覆盖新。
    latest_gen: u64,
    logger: Option<ModuleLogger>,
}

struct CatalogGate {
    inner: Mutex<CatalogState>,
    ready: Condvar,
}

fn dir_fingerprint(roots: &[PathBuf]) -> Vec<(PathBuf, Option<SystemTime>)> {
    roots
        .iter()
        .map(|p| {
            let mtime = std::fs::metadata(p).ok().and_then(|m| m.modified().ok());
            (p.clone(), mtime)
        })
        .collect()
}

impl CatalogGate {
    fn new() -> Self {
        Self {
            inner: Mutex::new(CatalogState {
                entries: None,
                roots: Vec::new(),
                dir_fp: Vec::new(),
                last_checked: None,
                scanning: false,
                latest_gen: 0,
                logger: None,
            }),
            ready: Condvar::new(),
        }
    }

    fn configure(
        &self,
        roots: Vec<PathBuf>,
        logger: Option<ModuleLogger>,
    ) -> (u64, Vec<(PathBuf, Option<SystemTime>)>) {
        let fp = dir_fingerprint(&roots);
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.latest_gen = guard.latest_gen.saturating_add(1);
        let scan_gen = guard.latest_gen;
        guard.roots = roots;
        guard.dir_fp = fp.clone();
        guard.last_checked = Some(Instant::now());
        guard.scanning = true;
        if let Some(log) = logger {
            guard.logger = Some(log);
        }
        (scan_gen, fp)
    }

    fn publish(
        &self,
        scan_gen: u64,
        entries: Vec<Arc<AppEntry>>,
        fp: Vec<(PathBuf, Option<SystemTime>)>,
        log_prefix: &str,
    ) -> bool {
        let count = entries.len();
        let logger = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if scan_gen < guard.latest_gen {
                // 过期后台扫描线程晚于新扫描完成，直接丢弃以防旧目录覆写新目录。
                return false;
            }
            guard.entries = Some(Arc::new(entries));
            guard.dir_fp = fp;
            guard.last_checked = Some(Instant::now());
            guard.scanning = false;
            guard.logger.clone()
        };
        self.ready.notify_all();
        if let Some(log) = logger {
            log.log(LogLevel::Info, &format!("{log_prefix}: {count} apps"));
        }
        true
    }

    fn snapshot_or_wait(&self) -> Arc<Vec<Arc<AppEntry>>> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        while guard.entries.is_none() {
            guard = self.ready.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
        Arc::clone(guard.entries.as_ref().expect("catalog published"))
    }

    /// 零常驻 watcher：每次查询最多每 5 秒比对一次扫描根目录 mtime；
    /// 若新装/卸载了 `.app`，立即拉起单次短命后台线程增量刷新目录。
    fn maybe_spawn_lazy_refresh(self: &Arc<Self>) {
        let job = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if guard.scanning || guard.roots.is_empty() {
                return;
            }
            if guard
                .last_checked
                .is_some_and(|t| t.elapsed() < LAZY_REFRESH_MIN_INTERVAL)
            {
                return;
            }
            guard.last_checked = Some(Instant::now());
            let cur_fp = dir_fingerprint(&guard.roots);
            if cur_fp == guard.dir_fp {
                return;
            }
            guard.latest_gen = guard.latest_gen.saturating_add(1);
            guard.scanning = true;
            Some((guard.latest_gen, guard.roots.clone(), cur_fp))
        };
        if let Some((scan_gen, roots, fp)) = job {
            let gate = Arc::clone(self);
            let _ = std::thread::Builder::new()
                .name("sakana-app-rescan".into())
                .spawn(move || {
                    let discovered = apps::discover_apps(&roots);
                    gate.publish(
                        scan_gen,
                        build_entries(discovered),
                        fp,
                        "app catalog refreshed",
                    );
                });
        }
    }

    /// 显式同步重扫（由工作线程执行，完成后立即可见）。
    fn rescan_now(&self) {
        let (scan_gen, roots) = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.latest_gen = guard.latest_gen.saturating_add(1);
            guard.scanning = true;
            (guard.latest_gen, guard.roots.clone())
        };
        let fp = dir_fingerprint(&roots);
        let discovered = apps::discover_apps(&roots);
        self.publish(
            scan_gen,
            build_entries(discovered),
            fp,
            "app catalog refreshed",
        );
    }
}

/// 供编排层与设置页使用的应用模块轻量句柄（回收图标缓存 / 查询已索引数量 / 触发重扫）。
#[derive(Clone)]
pub struct AppTrimHandle {
    icons: Arc<AppIconStore>,
    catalog: Arc<CatalogGate>,
}

impl AppTrimHandle {
    pub fn trim_memory(&self) {
        self.icons.trim_memory();
    }

    pub fn app_count(&self) -> usize {
        self.catalog
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entries
            .as_ref()
            .map_or(0, |v| v.len())
    }

    pub fn rescan_now(&self) -> usize {
        self.catalog.rescan_now();
        self.app_count()
    }
}

pub struct AppModule {
    descriptor: ModuleDescriptor,
    catalog: Arc<CatalogGate>,
    icons: Arc<AppIconStore>,
    usage: Option<UsageReader>,
    custom_roots: Option<Vec<PathBuf>>,
}

impl AppModule {
    pub fn new() -> Self {
        Self {
            descriptor: ModuleDescriptor {
                id: ModuleId::from_static("app"),
                name: "应用",
                version: "0.8.0",
            },
            catalog: Arc::new(CatalogGate::new()),
            icons: Arc::new(AppIconStore::new()),
            usage: None,
            custom_roots: None,
        }
    }

    /// 测试或隔离环境用：注入自定义 `.app` 扫描根目录。
    pub fn with_roots(roots: Vec<PathBuf>) -> Self {
        let mut m = Self::new();
        m.custom_roots = Some(roots);
        m
    }

    /// 返回用于休眠/内存告警回收 64px 图标缓存及设置页状态诊断的轻量句柄。
    pub fn trim_handle(&self) -> AppTrimHandle {
        AppTrimHandle {
            icons: Arc::clone(&self.icons),
            catalog: Arc::clone(&self.catalog),
        }
    }
}

impl Default for AppModule {
    fn default() -> Self {
        Self::new()
    }
}

/// 基于应用 `item_key` 的不可变稳定哈希 ID（确保跨重扫后异步图标回执不会错位打到别的应用）。
fn stable_app_id(item_key: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in item_key.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100000001b3);
    }
    // 避开保留 ID（0/1 用于 OpenUrl 等合成项）
    h.max(10)
}

fn build_entries(discovered: Vec<DiscoveredApp>) -> Vec<Arc<AppEntry>> {
    let mut entries: Vec<Arc<AppEntry>> = discovered
        .into_iter()
        .map(|app| {
            let (py_full, py_init) = pinyin_index::keys(&app.display_name);
            let item_key = app
                .bundle_id
                .clone()
                .unwrap_or_else(|| app.bundle_path.to_string_lossy().into_owned());
            let subtitle = app
                .bundle_path
                .parent()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|| app.bundle_path.to_string_lossy().into_owned());
            let icon_cache_key = format!("v2:{item_key}@{}", app.bundle_path.display());
            let id = stable_app_id(&item_key);
            Arc::new(AppEntry {
                id,
                item_key,
                display_name: Arc::from(app.display_name),
                subtitle: Arc::from(subtitle),
                aliases: app.aliases,
                pinyin_full: py_full,
                pinyin_initials: py_init,
                bundle_path: app.bundle_path,
                icon_path: app.icon_path,
                icon_cache_key,
            })
        })
        .collect();
    entries.sort_by(|a, b| {
        a.display_name
            .to_lowercase()
            .cmp(&b.display_name.to_lowercase())
    });
    entries
}

fn parse_extra_dirs(raw: &str) -> Vec<PathBuf> {
    raw.split([':', ';'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            if let Some(rest) = s.strip_prefix("~/")
                && let Some(home) = std::env::var_os("HOME")
            {
                return PathBuf::from(home).join(rest);
            }
            PathBuf::from(s)
        })
        .collect()
}

fn search_catalog(
    entries: &[Arc<AppEntry>],
    usage: Option<&UsageReader>,
    query: &str,
    limit: usize,
) -> Vec<ModuleItem> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        let mut ranked: Vec<(i32, &Arc<AppEntry>)> = entries
            .iter()
            .map(|e| (usage_bonus(usage, &e.item_key), e))
            .collect();
        ranked.sort_by(|a, b| {
            b.0.cmp(&a.0).then_with(|| {
                a.1.display_name
                    .to_lowercase()
                    .cmp(&b.1.display_name.to_lowercase())
            })
        });
        ranked.truncate(limit);
        return ranked
            .into_iter()
            .map(|(_, e)| ModuleItem::new(ItemId(e.id), AppItemPayload::App(Arc::clone(e))))
            .collect();
    }

    let mut out = Vec::new();
    if url::is_http_url(trimmed) {
        let domain = url::extract_domain(trimmed);
        out.push(ModuleItem::new(
            ItemId(1),
            AppItemPayload::OpenUrl {
                url: trimmed.to_string(),
                domain,
            },
        ));
    }

    let q_lower = trimmed.to_lowercase();
    let mut scored: Vec<(i32, &Arc<AppEntry>)> = entries
        .iter()
        .filter_map(|e| {
            let mut keys: Vec<&str> = Vec::with_capacity(3 + e.aliases.len());
            keys.push(&e.display_name);
            if !e.pinyin_full.is_empty() {
                keys.push(&e.pinyin_full);
            }
            if !e.pinyin_initials.is_empty() {
                keys.push(&e.pinyin_initials);
            }
            for alias in &e.aliases {
                keys.push(alias);
            }
            let base = matcher::multi_token_score(&q_lower, &keys)?;
            Some((base + usage_bonus(usage, &e.item_key), e))
        })
        .collect();
    scored.sort_by(|a, b| {
        b.0.cmp(&a.0).then_with(|| {
            a.1.display_name
                .to_lowercase()
                .cmp(&b.1.display_name.to_lowercase())
        })
    });
    let remaining = limit.saturating_sub(out.len());
    scored.truncate(remaining);
    out.extend(
        scored
            .into_iter()
            .map(|(_, e)| ModuleItem::new(ItemId(e.id), AppItemPayload::App(Arc::clone(e)))),
    );
    out
}

impl Module for AppModule {
    fn descriptor(&self) -> &ModuleDescriptor {
        &self.descriptor
    }

    fn load(&mut self, ctx: ModuleContext) -> Result<(), ModuleError> {
        self.usage = Some(ctx.usage.clone());
        let icon_dir = ctx.storage.cache.join("icons");
        self.icons.start(icon_dir, ctx.events.clone());

        let mut roots = self
            .custom_roots
            .clone()
            .unwrap_or_else(apps::default_app_roots);
        if let Some(SettingValue::String(extra)) = ctx.settings.get(SETTING_EXTRA_DIRS) {
            roots.extend(parse_extra_dirs(extra));
        }
        let (scan_gen, fp) = self.catalog.configure(roots.clone(), Some(ctx.logger));
        let catalog = Arc::clone(&self.catalog);
        let _ = std::thread::Builder::new()
            .name("sakana-app-scan".into())
            .spawn(move || {
                let discovered = apps::discover_apps(&roots);
                catalog.publish(scan_gen, build_entries(discovered), fp, "app catalog ready");
            });
        Ok(())
    }

    fn unload(&mut self) {
        self.icons.stop();
    }

    fn settings_schema(&self) -> SettingsSchema {
        vec![SettingSpec {
            key: SettingKey(Arc::from("module.app.extra_dirs")),
            label: "额外应用扫描目录".into(),
            description: Some("冒号分隔（如 `~/Tools:/opt/apps`），保存后立即重新扫描".into()),
            kind: SettingKind::String,
            default: SettingValue::String(String::new()),
            apply_policy: ApplyPolicy::Immediate,
        }]
    }

    fn try_apply_settings(&mut self, changes: SettingsChangeSet) -> Result<(), ModuleError> {
        for (k, v) in changes.changes {
            let short = k.0.strip_prefix("module.app.").unwrap_or(&k.0);
            if short == SETTING_EXTRA_DIRS
                && let SettingValue::String(extra) = v
            {
                let mut roots = self
                    .custom_roots
                    .clone()
                    .unwrap_or_else(apps::default_app_roots);
                roots.extend(parse_extra_dirs(&extra));
                let (scan_gen, fp) = self.catalog.configure(roots.clone(), None);
                let catalog = Arc::clone(&self.catalog);
                let _ = std::thread::Builder::new()
                    .name("sakana-app-rescan".into())
                    .spawn(move || {
                        let discovered = apps::discover_apps(&roots);
                        catalog.publish(
                            scan_gen,
                            build_entries(discovered),
                            fp,
                            "app catalog refreshed",
                        );
                    });
            }
        }
        Ok(())
    }
}

impl LauncherModule for AppModule {
    fn launcher_descriptor(&self) -> LauncherDescriptor {
        LauncherDescriptor::default_module()
    }

    fn query(&mut self, ctx: QueryContext) -> QueryFuture {
        let catalog = Arc::clone(&self.catalog);
        let usage = self.usage.clone();
        Box::pin(async move {
            catalog.maybe_spawn_lazy_refresh();
            let entries = catalog.snapshot_or_wait();
            let items = search_catalog(&entries, usage.as_ref(), &ctx.query, ctx.result_limit);
            Ok(QueryResponse { items })
        })
    }

    fn present(&self, item: &ModuleItem) -> ResultPresentation {
        match item.downcast_ref::<AppItemPayload>() {
            Some(AppItemPayload::App(entry)) => {
                let mut pres = ResultPresentation::new(Arc::clone(&entry.display_name));
                pres.subtitle = Some(Arc::clone(&entry.subtitle));
                pres.glyph = Some(Arc::from("⌘"));
                if let Some(icon) = self.icons.get_or_request(
                    item.id(),
                    &entry.icon_cache_key,
                    &entry.bundle_path,
                    entry.icon_path.as_deref(),
                ) {
                    pres.icon = Some(ResultIcon::Raster(icon));
                }
                pres.accessory = Some(ResultAccessory::Text(Arc::from("应用")));
                pres
            }
            Some(AppItemPayload::OpenUrl { url, domain }) => {
                let mut pres = ResultPresentation::new(format!("打开 {domain}"));
                pres.subtitle = Some(Arc::from(url.as_str()));
                pres.glyph = Some(Arc::from("↗"));
                pres.accessory = Some(ResultAccessory::Text(Arc::from("链接")));
                pres
            }
            None => ResultPresentation::new("(无效应用项)"),
        }
    }

    fn actions(&self, item: &ModuleItem) -> Vec<ActionDescriptor> {
        match item.downcast_ref::<AppItemPayload>() {
            Some(AppItemPayload::App(_)) => vec![
                ActionDescriptor::primary("打开"),
                ActionDescriptor {
                    id: ACTION_REVEAL,
                    label: "在 Finder 中显示".into(),
                    shortcut: None,
                },
                ActionDescriptor {
                    id: ACTION_COPY_PATH,
                    label: "复制路径".into(),
                    shortcut: None,
                },
                ActionDescriptor {
                    id: ACTION_REFRESH_CATALOG,
                    label: "刷新应用列表".into(),
                    shortcut: None,
                },
            ],
            Some(AppItemPayload::OpenUrl { .. }) => vec![
                ActionDescriptor::primary("在默认浏览器打开"),
                ActionDescriptor {
                    id: ACTION_COPY_PATH,
                    label: "复制链接".into(),
                    shortcut: None,
                },
            ],
            None => Vec::new(),
        }
    }

    fn activate(&mut self, item: &ModuleItem, action: ActionId) -> ActivationFuture {
        let payload = item.downcast_ref::<AppItemPayload>().cloned();
        let catalog = Arc::clone(&self.catalog);
        Box::pin(async move {
            let Some(payload) = payload else {
                return ModuleOutcome::failed(ModuleError::InvalidState("无效应用条目".into()));
            };
            if action == ACTION_REFRESH_CATALOG {
                catalog.rescan_now();
                return ModuleOutcome::keep_open_and_refresh();
            }
            match payload {
                AppItemPayload::App(entry) => {
                    let res = match action {
                        ActionId::PRIMARY => launch::open_path(&entry.bundle_path),
                        ACTION_REVEAL => launch::reveal_in_finder(&entry.bundle_path),
                        ACTION_COPY_PATH => {
                            pasteboard::write_text(&entry.bundle_path.to_string_lossy())
                        }
                        _ => Err("不支持的动作".into()),
                    };
                    match res {
                        Ok(()) => ModuleOutcome::success(
                            SessionDisposition::Close,
                            Some(UsageRecordRequest {
                                item_key: entry.item_key.clone(),
                                action_id: action,
                            }),
                        ),
                        Err(msg) => ModuleOutcome::failed(ModuleError::Io(msg)),
                    }
                }
                AppItemPayload::OpenUrl { url, .. } => {
                    let res = match action {
                        ActionId::PRIMARY => launch::open_url(&url, None),
                        ACTION_COPY_PATH => pasteboard::write_text(&url),
                        _ => Err("不支持的动作".into()),
                    };
                    match res {
                        Ok(()) => ModuleOutcome::success(SessionDisposition::Close, None),
                        Err(msg) => ModuleOutcome::failed(ModuleError::Io(msg)),
                    }
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn searches_chinese_pinyin_and_english_aliases_and_urls() {
        let apps = build_entries(vec![
            DiscoveredApp {
                display_name: "备忘录".into(),
                aliases: vec!["Notes".into()],
                bundle_id: Some("com.apple.Notes".into()),
                bundle_path: PathBuf::from("/System/Applications/Notes.app"),
                icon_path: None,
            },
            DiscoveredApp {
                display_name: "Safari".into(),
                aliases: Vec::new(),
                bundle_id: Some("com.apple.Safari".into()),
                bundle_path: PathBuf::from("/Applications/Safari.app"),
                icon_path: None,
            },
        ]);

        let by_initials = search_catalog(&apps, None, "bwl", 10);
        assert_eq!(by_initials.len(), 1);

        let by_alias = search_catalog(&apps, None, "notes", 10);
        assert_eq!(by_alias.len(), 1);

        let by_url = search_catalog(&apps, None, "https://github.com/cyber-fishing/sakana", 10);
        assert_eq!(by_url.len(), 1);
        assert!(matches!(
            by_url[0].downcast_ref::<AppItemPayload>(),
            Some(AppItemPayload::OpenUrl { .. })
        ));
    }

    fn write_stub_app(dir: &std::path::Path, name: &str, bundle_id: &str) {
        let contents = dir.join(format!("{name}.app/Contents"));
        std::fs::create_dir_all(&contents).unwrap();
        let plist = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
  <key>CFBundleIdentifier</key><string>{bundle_id}</string>
  <key>CFBundleName</key><string>{name}</string>
</dict></plist>"#
        );
        std::fs::write(contents.join("Info.plist"), plist).unwrap();
    }

    fn block_ready<F: std::future::Future>(fut: F) -> F::Output {
        let mut fut = std::pin::pin!(fut);
        let waker = std::task::Waker::noop();
        let mut cx = std::task::Context::from_waker(waker);
        match fut.as_mut().poll(&mut cx) {
            std::task::Poll::Ready(out) => out,
            std::task::Poll::Pending => panic!("expected immediately ready future"),
        }
    }

    #[test]
    fn refresh_catalog_action_and_extra_dirs_pick_up_new_apps() {
        let root = std::env::temp_dir().join(format!("sakana-app-refresh-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir1 = root.join("apps1");
        let dir2 = root.join("apps2");
        std::fs::create_dir_all(&dir1).unwrap();
        std::fs::create_dir_all(&dir2).unwrap();
        write_stub_app(&dir1, "Alpha", "com.test.alpha");

        struct NoopLog;
        impl ModuleLog for NoopLog {
            fn log(&self, _: LogLevel, _: &str) {}
        }
        struct NoopEv;
        impl ModuleEventSend for NoopEv {
            fn send(&self, _: ModuleEvent) {}
        }
        struct NoopUsage;
        impl UsageRead for NoopUsage {
            fn stat(&self, _: &str, _: ActionId) -> Option<UsageStat> {
                None
            }
        }

        let mut module = AppModule::with_roots(vec![dir1.clone()]);
        module
            .load(ModuleContext {
                module_id: ModuleId::from_static("app"),
                storage: ModuleStorage {
                    data: root.join("data"),
                    state: root.join("state"),
                    cache: root.join("cache"),
                },
                settings: ModuleSettings::default(),
                usage: Arc::new(NoopUsage),
                logger: Arc::new(NoopLog),
                events: Arc::new(NoopEv),
            })
            .unwrap();

        let initial = block_ready(module.query(QueryContext {
            query: String::new(),
            result_limit: 10,
        }))
        .unwrap();
        assert_eq!(initial.items.len(), 1);

        // 1) 新安装 Beta.app 后通过显式动作“刷新应用列表”立即可见
        write_stub_app(&dir1, "Beta", "com.test.beta");
        let outcome = block_ready(module.activate(&initial.items[0], ACTION_REFRESH_CATALOG));
        assert!(outcome.refresh_query);

        let beta = block_ready(module.query(QueryContext {
            query: "beta".into(),
            result_limit: 10,
        }))
        .unwrap();
        assert_eq!(beta.items.len(), 1);

        // 2) 即时修改 module.app.extra_dirs 后立刻扫描第二目录中的 Gamma.app
        write_stub_app(&dir2, "Gamma", "com.test.gamma");
        let mut cs = SettingsChangeSet::default();
        cs.changes.push((
            SettingKey(Arc::from("module.app.extra_dirs")),
            SettingValue::String(dir2.to_string_lossy().into_owned()),
        ));
        module.try_apply_settings(cs).unwrap();
        let mut found_gamma = false;
        for _ in 0..40 {
            let gamma = block_ready(module.query(QueryContext {
                query: "gamma".into(),
                result_limit: 10,
            }))
            .unwrap();
            if gamma.items.len() == 1 {
                found_gamma = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(
            found_gamma,
            "extra_dirs Immediate rescan must discover Gamma.app"
        );

        module.unload();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn stale_scan_generation_cannot_overwrite_newer_catalog_and_ids_are_stable() {
        let gate = CatalogGate::new();
        let (gen1, fp1) = gate.configure(vec![PathBuf::from("/tmp/a")], None);
        let (gen2, fp2) = gate.configure(vec![PathBuf::from("/tmp/b")], None);
        assert!(gen2 > gen1);

        let app_new = DiscoveredApp {
            display_name: "NewApp".into(),
            aliases: Vec::new(),
            bundle_id: Some("com.test.new".into()),
            bundle_path: PathBuf::from("/tmp/b/NewApp.app"),
            icon_path: None,
        };
        let app_old = DiscoveredApp {
            display_name: "OldApp".into(),
            aliases: Vec::new(),
            bundle_id: Some("com.test.old".into()),
            bundle_path: PathBuf::from("/tmp/a/OldApp.app"),
            icon_path: None,
        };

        // 较新的 gen2 先到达并发布，随后慢速旧 gen1 到达必须被版本栅栏丢弃
        assert!(gate.publish(gen2, build_entries(vec![app_new.clone()]), fp2, "new"));
        assert!(!gate.publish(gen1, build_entries(vec![app_old.clone()]), fp1, "stale"));
        let snap = gate.snapshot_or_wait();
        assert_eq!(snap.len(), 1);
        assert_eq!(snap[0].display_name.as_ref(), "NewApp");

        // 不可变稳定 ID：重扫新增其他应用前后，同应用的 ItemId 绝不漂移
        let before = build_entries(vec![app_new.clone()]);
        let after = build_entries(vec![app_old, app_new]);
        let id_before = before[0].id;
        let id_after = after
            .iter()
            .find(|e| e.item_key == "com.test.new")
            .unwrap()
            .id;
        assert_eq!(id_before, id_after);
    }

    #[test]
    fn trim_handle_reports_count_and_rescans_new_apps() {
        let root = std::env::temp_dir().join(format!("sakana-app-rescan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let apps_dir = root.join("Apps");
        std::fs::create_dir_all(&apps_dir).unwrap();

        struct NoopLog;
        impl ModuleLog for NoopLog {
            fn log(&self, _: LogLevel, _: &str) {}
        }
        struct NoopEv;
        impl ModuleEventSend for NoopEv {
            fn send(&self, _: ModuleEvent) {}
        }
        struct NoopUsage;
        impl UsageRead for NoopUsage {
            fn stat(&self, _: &str, _: ActionId) -> Option<UsageStat> {
                None
            }
        }

        let mut module = AppModule::with_roots(vec![apps_dir.clone()]);
        let handle = module.trim_handle();
        module
            .load(ModuleContext {
                module_id: ModuleId::from_static("app"),
                storage: ModuleStorage {
                    data: root.join("data"),
                    state: root.join("state"),
                    cache: root.join("cache"),
                },
                settings: ModuleSettings::default(),
                usage: Arc::new(NoopUsage),
                logger: Arc::new(NoopLog),
                events: Arc::new(NoopEv),
            })
            .unwrap();

        assert_eq!(handle.rescan_now(), 0);
        assert_eq!(handle.app_count(), 0);

        let fake_app = apps_dir.join("SakanaNote.app/Contents");
        std::fs::create_dir_all(&fake_app).unwrap();
        std::fs::write(
            fake_app.join("Info.plist"),
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleDisplayName</key><string>SakanaNote</string>
  <key>CFBundleIdentifier</key><string>com.test.sakananote</string>
</dict></plist>"#,
        )
        .unwrap();

        assert_eq!(handle.rescan_now(), 1);
        assert_eq!(handle.app_count(), 1);
        handle.trim_memory();
        module.unload();
        let _ = std::fs::remove_dir_all(&root);
    }
}
