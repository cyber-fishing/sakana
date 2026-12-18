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

const SETTING_EXTRA_DIRS: &str = "extra_dirs";
const ACTION_REVEAL: ActionId = ActionId(1);
const ACTION_COPY_PATH: ActionId = ActionId(2);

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

struct CatalogGate {
    inner: Mutex<Option<Arc<Vec<Arc<AppEntry>>>>>,
    ready: Condvar,
}

impl CatalogGate {
    fn new() -> Self {
        Self {
            inner: Mutex::new(None),
            ready: Condvar::new(),
        }
    }

    fn publish(&self, entries: Vec<Arc<AppEntry>>) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(Arc::new(entries));
        self.ready.notify_all();
    }

    fn snapshot_or_wait(&self) -> Arc<Vec<Arc<AppEntry>>> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        while guard.is_none() {
            guard = self.ready.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
        Arc::clone(guard.as_ref().expect("catalog published"))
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
}

impl Default for AppModule {
    fn default() -> Self {
        Self::new()
    }
}

fn build_entries(discovered: Vec<DiscoveredApp>) -> Vec<Arc<AppEntry>> {
    let mut entries: Vec<Arc<AppEntry>> = discovered
        .into_iter()
        .enumerate()
        .map(|(idx, app)| {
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
            let icon_cache_key = format!("{item_key}@{}", app.bundle_path.display());
            Arc::new(AppEntry {
                id: (idx as u64) + 10,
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
        let catalog = Arc::clone(&self.catalog);
        let logger = ctx.logger.clone();
        let _ = std::thread::Builder::new()
            .name("sakana-app-scan".into())
            .spawn(move || {
                let discovered = apps::discover_apps(&roots);
                let count = discovered.len();
                catalog.publish(build_entries(discovered));
                logger.log(LogLevel::Info, &format!("app catalog ready: {count} apps"));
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
            description: Some("冒号分隔（如 `~/Tools:/opt/apps`），重启后生效".into()),
            kind: SettingKind::String,
            default: SettingValue::String(String::new()),
            apply_policy: ApplyPolicy::RestartApplication,
        }]
    }

    fn try_apply_settings(&mut self, _changes: SettingsChangeSet) -> Result<(), ModuleError> {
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
        Box::pin(async move {
            let Some(payload) = payload else {
                return ModuleOutcome::failed(ModuleError::InvalidState("无效应用条目".into()));
            };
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
}
