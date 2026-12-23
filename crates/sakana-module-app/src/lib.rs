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
use sakana_macos::{launch, pasteboard, process};
use sakana_protocol::*;
use sakana_util_common::{matcher, url, usage_bonus};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};

const SETTING_EXTRA_DIRS: &str = "extra_dirs";
const ACTION_REVEAL: ActionId = ActionId(1);
const ACTION_COPY_PATH: ActionId = ActionId(2);
const ACTION_REFRESH_CATALOG: ActionId = ActionId(3);
const ACTION_QUIT_APP: ActionId = ActionId(4);
const LAZY_REFRESH_MIN_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Clone, Debug)]
struct AppEntry {
    id: u64,
    item_key: String,
    bundle_id: Option<String>,
    display_name: Arc<str>,
    subtitle: Arc<str>,
    aliases: Vec<String>,
    bundle_path: PathBuf,
    icon_path: Option<PathBuf>,
    icon_cache_key: String,
}

#[derive(Clone, Debug)]
enum AppItemPayload {
    App {
        entry: Arc<AppEntry>,
        is_running: bool,
        matched_query: Arc<str>,
    },
    SwitchModule {
        module_id: ModuleId,
        initial_query: &'static str,
        title: &'static str,
        subtitle: &'static str,
        glyph: &'static str,
        matched_query: Arc<str>,
    },
    OpenUrl {
        url: String,
        domain: String,
    },
    CalcResult {
        expression: String,
        formatted: String,
    },
    WebSearch {
        query: String,
        url: String,
    },
}

struct BuiltinModalEntry {
    id: u64,
    module_id: &'static str,
    initial_query: &'static str,
    title: &'static str,
    subtitle: &'static str,
    glyph: &'static str,
    keywords: &'static [&'static str],
}

const BUILTIN_MODAL_ENTRIES: &[BuiltinModalEntry] = &[
    BuiltinModalEntry {
        id: 4,
        module_id: "clipboard",
        initial_query: "",
        title: "剪贴板历史",
        subtitle: "查看、搜索并粘贴近期复制的文字、图片与文件",
        glyph: "⎘",
        keywords: &["剪贴板历史", "剪贴板", "clipboard", "cb"],
    },
    BuiltinModalEntry {
        id: 5,
        module_id: "favorites",
        initial_query: "",
        title: "收藏夹",
        subtitle: "搜索置顶剪贴板、自定义收藏与浏览器书签",
        glyph: "★",
        keywords: &["收藏夹", "统一收藏夹", "收藏", "favorites"],
    },
    BuiltinModalEntry {
        id: 6,
        module_id: "favorites",
        initial_query: "@bm ",
        title: "浏览器书签",
        subtitle: "按标题、域名或文件夹搜索浏览器书签",
        glyph: "★",
        keywords: &["浏览器书签", "书签", "bookmarks"],
    },
    BuiltinModalEntry {
        id: 7,
        module_id: "ext",
        initial_query: "",
        title: "扩展命令",
        subtitle: "运行链接模板、文本片段与本地脚本",
        glyph: "▸",
        keywords: &["扩展命令", "扩展", "extensions"],
    },
];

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
                version: env!("CARGO_PKG_VERSION"),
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
            let item_key = app
                .bundle_id
                .clone()
                .unwrap_or_else(|| app.bundle_path.to_string_lossy().into_owned());
            let subtitle = app
                .bundle_path
                .parent()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|| app.bundle_path.to_string_lossy().into_owned());
            let icon_cache_key = format!("v3:{item_key}@{}", app.bundle_path.display());
            let id = stable_app_id(&item_key);
            Arc::new(AppEntry {
                id,
                item_key,
                bundle_id: app.bundle_id.map(|b| b.to_ascii_lowercase()),
                display_name: Arc::from(app.display_name),
                subtitle: Arc::from(subtitle),
                aliases: app.aliases,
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

/// 零依赖本地算式求值器（支持 `+ - * / % ^`、括号与负号；要求至少包含一个运算符，避免纯数字误触发）。
fn eval_math_expression(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return None;
    }
    let has_op = trimmed
        .bytes()
        .any(|b| matches!(b, b'+' | b'-' | b'*' | b'/' | b'%' | b'^'));
    if !has_op {
        return None;
    }
    if !trimmed.bytes().all(|b| {
        b.is_ascii_digit()
            || matches!(
                b,
                b'+' | b'-' | b'*' | b'/' | b'%' | b'^' | b'(' | b')' | b'.' | b' ' | b'\t'
            )
    }) {
        return None;
    }
    let mut parser = MathParser {
        bytes: trimmed.as_bytes(),
        pos: 0,
    };
    let val = parser.parse_expr()?;
    parser.skip_ws();
    if parser.pos != parser.bytes.len() || !val.is_finite() {
        return None;
    }
    if (val - val.round()).abs() < 1e-9 && val.abs() < 1e15 {
        Some(format!("{}", val.round() as i64))
    } else {
        let s = format!("{val:.6}");
        Some(s.trim_end_matches('0').trim_end_matches('.').to_string())
    }
}

struct MathParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl MathParser<'_> {
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.bytes.get(self.pos).copied()
    }

    fn parse_expr(&mut self) -> Option<f64> {
        let mut lhs = self.parse_term()?;
        while let Some(op) = self.peek() {
            match op {
                b'+' => {
                    self.pos += 1;
                    lhs += self.parse_term()?;
                }
                b'-' => {
                    self.pos += 1;
                    lhs -= self.parse_term()?;
                }
                _ => break,
            }
        }
        Some(lhs)
    }

    fn parse_term(&mut self) -> Option<f64> {
        let mut lhs = self.parse_power()?;
        while let Some(op) = self.peek() {
            match op {
                b'*' => {
                    self.pos += 1;
                    lhs *= self.parse_power()?;
                }
                b'/' => {
                    self.pos += 1;
                    let rhs = self.parse_power()?;
                    if rhs == 0.0 {
                        return None;
                    }
                    lhs /= rhs;
                }
                b'%' => {
                    self.pos += 1;
                    let rhs = self.parse_power()?;
                    if rhs == 0.0 {
                        return None;
                    }
                    lhs %= rhs;
                }
                _ => break,
            }
        }
        Some(lhs)
    }

    fn parse_power(&mut self) -> Option<f64> {
        let base = self.parse_unary()?;
        if self.peek() == Some(b'^') {
            self.pos += 1;
            let exp = self.parse_unary()?;
            return Some(base.powf(exp));
        }
        Some(base)
    }

    fn parse_unary(&mut self) -> Option<f64> {
        match self.peek()? {
            b'+' => {
                self.pos += 1;
                self.parse_unary()
            }
            b'-' => {
                self.pos += 1;
                Some(-self.parse_unary()?)
            }
            b'(' => {
                self.pos += 1;
                let inner = self.parse_expr()?;
                if self.peek() != Some(b')') {
                    return None;
                }
                self.pos += 1;
                Some(inner)
            }
            _ => self.parse_number(),
        }
    }

    fn parse_number(&mut self) -> Option<f64> {
        self.skip_ws();
        let start = self.pos;
        let mut saw_dot = false;
        let mut saw_digit = false;
        while self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b'0'..=b'9' => {
                    saw_digit = true;
                    self.pos += 1;
                }
                b'.' if !saw_dot => {
                    saw_dot = true;
                    self.pos += 1;
                }
                _ => break,
            }
        }
        if !saw_digit {
            return None;
        }
        std::str::from_utf8(&self.bytes[start..self.pos])
            .ok()?
            .parse::<f64>()
            .ok()
    }
}

fn encode_search_query(q: &str) -> String {
    let mut out = String::with_capacity(q.len());
    for b in q.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn search_catalog(
    entries: &[Arc<AppEntry>],
    usage: Option<&UsageReader>,
    running: &HashSet<String>,
    query: &str,
    limit: usize,
) -> Vec<ModuleItem> {
    let is_running_of = |e: &AppEntry| {
        e.bundle_id
            .as_deref()
            .is_some_and(|bid| running.contains(bid))
    };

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
            .map(|(score, e)| {
                ModuleItem::new(
                    ItemId(e.id),
                    AppItemPayload::App {
                        entry: Arc::clone(e),
                        is_running: is_running_of(e),
                        matched_query: Arc::from(""),
                    },
                )
                .with_score(score)
            })
            .collect();
    }

    let mut out = Vec::new();
    if let Some(formatted) = eval_math_expression(trimmed) {
        out.push(
            ModuleItem::new(
                ItemId(2),
                AppItemPayload::CalcResult {
                    expression: trimmed.to_string(),
                    formatted,
                },
            )
            .with_score(260),
        );
    }
    if url::is_http_url(trimmed) {
        let domain = url::extract_domain(trimmed);
        out.push(
            ModuleItem::new(
                ItemId(1),
                AppItemPayload::OpenUrl {
                    url: trimmed.to_string(),
                    domain,
                },
            )
            .with_score(240),
        );
    }

    let matched_query: Arc<str> = Arc::from(trimmed);
    let mut candidates_out: Vec<(i32, String, ModuleItem)> = Vec::new();

    // 2 字及以上时支持主搜索按中文或拼音缩写直达内置模块（如 jtb → 剪贴板历史、scj → 收藏夹、sq → 浏览器书签）。
    if trimmed.chars().count() >= 2 {
        for modal in BUILTIN_MODAL_ENTRIES {
            if let Some(base) = matcher::multi_token_smart_score(trimmed, modal.keywords)
                && base >= 24
            {
                let item = ModuleItem::new(
                    ItemId(modal.id),
                    AppItemPayload::SwitchModule {
                        module_id: ModuleId::from_static(modal.module_id),
                        initial_query: modal.initial_query,
                        title: modal.title,
                        subtitle: modal.subtitle,
                        glyph: modal.glyph,
                        matched_query: Arc::clone(&matched_query),
                    },
                )
                .with_score(base + 20);
                candidates_out.push((base + 20, modal.title.to_lowercase(), item));
            }
        }
    }

    for e in entries {
        let mut keys: Vec<&str> = Vec::with_capacity(1 + e.aliases.len());
        keys.push(&e.display_name);
        for alias in &e.aliases {
            keys.push(alias);
        }
        let Some(base) = matcher::multi_token_smart_score(trimmed, &keys) else {
            continue;
        };
        let primary_bonus =
            if matcher::multi_token_smart_score(trimmed, &[&e.display_name]).is_some() {
                6
            } else {
                0
            };
        // 全局混搜时给予应用轻微加权，确保应用匹配不被大量书签淹没
        let score = base + primary_bonus + usage_bonus(usage, &e.item_key) + 15;
        let item = ModuleItem::new(
            ItemId(e.id),
            AppItemPayload::App {
                entry: Arc::clone(e),
                is_running: is_running_of(e),
                matched_query: Arc::clone(&matched_query),
            },
        )
        .with_score(score);
        candidates_out.push((score, e.display_name.to_lowercase(), item));
    }

    candidates_out.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let remaining = limit.saturating_sub(out.len());
    candidates_out.truncate(remaining);
    out.extend(candidates_out.into_iter().map(|(_, _, item)| item));

    // 零命中兜底：负分条目仅在全模块混搜均无正向命中时保留展示。
    if out.is_empty() {
        let search_url = format!(
            "https://www.google.com/search?q={}",
            encode_search_query(trimmed)
        );
        out.push(
            ModuleItem::new(
                ItemId(3),
                AppItemPayload::WebSearch {
                    query: trimmed.to_string(),
                    url: search_url,
                },
            )
            .with_score(-1000),
        );
    }
    out
}

impl Module for AppModule {
    fn descriptor(&self) -> &ModuleDescriptor {
        &self.descriptor
    }

    fn load(&mut self, ctx: ModuleContext) -> Result<(), ModuleError> {
        self.usage = Some(ctx.usage.clone());
        let icon_dir = ctx.storage.cache.join("icons-v3");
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
            let running = process::running_bundle_ids();
            let items = search_catalog(
                &entries,
                usage.as_ref(),
                &running,
                &ctx.query,
                ctx.result_limit,
            );
            Ok(QueryResponse { items })
        })
    }

    fn present(&self, item: &ModuleItem) -> ResultPresentation {
        match item.downcast_ref::<AppItemPayload>() {
            Some(AppItemPayload::App {
                entry,
                is_running,
                matched_query,
            }) => {
                let mut pres = ResultPresentation::new(Arc::clone(&entry.display_name));
                if !matched_query.is_empty() {
                    pres.title_highlights =
                        matcher::highlight_ranges(matched_query, &entry.display_name);
                }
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
                if *is_running {
                    pres.badges.push(ResultBadge {
                        text: Arc::from("运行中"),
                    });
                }
                pres.accessory = Some(ResultAccessory::Text(Arc::from("应用")));
                pres
            }
            Some(AppItemPayload::SwitchModule {
                title,
                subtitle,
                glyph,
                matched_query,
                ..
            }) => {
                let mut pres = ResultPresentation::new(*title);
                if !matched_query.is_empty() {
                    pres.title_highlights = matcher::highlight_ranges(matched_query, title);
                }
                pres.subtitle = Some(Arc::from(*subtitle));
                pres.glyph = Some(Arc::from(*glyph));
                pres.accessory = Some(ResultAccessory::Text(Arc::from("进入")));
                pres
            }
            Some(AppItemPayload::OpenUrl { url, domain }) => {
                let mut pres = ResultPresentation::new(format!("打开 {domain}"));
                pres.subtitle = Some(Arc::from(url.as_str()));
                pres.glyph = Some(Arc::from("↗"));
                pres.accessory = Some(ResultAccessory::Text(Arc::from("链接")));
                pres
            }
            Some(AppItemPayload::CalcResult {
                expression,
                formatted,
            }) => {
                let mut pres = ResultPresentation::new(format!("= {formatted}"));
                pres.subtitle = Some(Arc::from(expression.as_str()));
                pres.glyph = Some(Arc::from("="));
                pres.badges.push(ResultBadge {
                    text: Arc::from("计算"),
                });
                pres
            }
            Some(AppItemPayload::WebSearch { query, .. }) => {
                let mut pres = ResultPresentation::new(format!("用 Google 搜索「{query}」"));
                pres.subtitle = Some(Arc::from("没有本地匹配，按回车将搜索词发送给 Google"));
                pres.glyph = Some(Arc::from("⌕"));
                pres.badges.push(ResultBadge {
                    text: Arc::from("网页搜索"),
                });
                pres
            }
            None => ResultPresentation::new("(无效应用项)"),
        }
    }

    fn actions(&self, item: &ModuleItem) -> Vec<ActionDescriptor> {
        match item.downcast_ref::<AppItemPayload>() {
            Some(AppItemPayload::App {
                entry, is_running, ..
            }) => {
                let mut list = vec![
                    ActionDescriptor::primary("打开"),
                    ActionDescriptor {
                        id: ACTION_REVEAL,
                        label: "在 Finder 中显示".into(),
                        shortcut: Some(Shortcut::cmd(Key::Char('r'))),
                    },
                    ActionDescriptor {
                        id: ACTION_COPY_PATH,
                        label: "复制路径".into(),
                        shortcut: Some(Shortcut::cmd(Key::Char('c'))),
                    },
                ];
                if *is_running && entry.bundle_id.is_some() {
                    list.push(ActionDescriptor {
                        id: ACTION_QUIT_APP,
                        label: "退出应用".into(),
                        shortcut: Some(Shortcut::cmd(Key::Char('q'))),
                    });
                }
                list.push(ActionDescriptor {
                    id: ACTION_REFRESH_CATALOG,
                    label: "刷新应用列表".into(),
                    shortcut: None,
                });
                list
            }
            Some(AppItemPayload::SwitchModule { .. }) => vec![ActionDescriptor::primary("进入")],
            Some(AppItemPayload::OpenUrl { .. } | AppItemPayload::WebSearch { .. }) => vec![
                ActionDescriptor::primary("在默认浏览器打开"),
                ActionDescriptor {
                    id: ACTION_COPY_PATH,
                    label: "复制链接".into(),
                    shortcut: Some(Shortcut::cmd(Key::Char('c'))),
                },
            ],
            Some(AppItemPayload::CalcResult { .. }) => vec![
                ActionDescriptor::primary("粘贴计算结果"),
                ActionDescriptor {
                    id: ACTION_COPY_PATH,
                    label: "仅复制结果".into(),
                    shortcut: Some(Shortcut::cmd(Key::Char('c'))),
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
                AppItemPayload::App { entry, .. } => {
                    if action == ACTION_QUIT_APP {
                        let Some(bid) = entry.bundle_id.as_deref() else {
                            return ModuleOutcome::failed(ModuleError::InvalidState(
                                "缺少应用 Bundle ID".into(),
                            ));
                        };
                        return match process::quit_app(bid) {
                            Ok(()) => ModuleOutcome::keep_open_and_refresh(),
                            Err(msg) => ModuleOutcome::failed(ModuleError::Io(msg)),
                        };
                    }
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
                AppItemPayload::SwitchModule {
                    module_id,
                    initial_query,
                    ..
                } => ModuleOutcome::switch_to_module(module_id, initial_query),
                AppItemPayload::OpenUrl { url, .. } | AppItemPayload::WebSearch { url, .. } => {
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
                AppItemPayload::CalcResult { formatted, .. } => {
                    match pasteboard::write_text(&formatted) {
                        Ok(()) if action == ActionId::PRIMARY => {
                            ModuleOutcome::close_and_paste(None)
                        }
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

        let running = HashSet::from(["com.apple.notes".to_string()]);
        let by_initials = search_catalog(&apps, None, &running, "bwl", 10);
        assert_eq!(by_initials.len(), 1);
        assert!(matches!(
            by_initials[0].downcast_ref::<AppItemPayload>(),
            Some(AppItemPayload::App {
                is_running: true,
                ..
            })
        ));

        let by_alias = search_catalog(&apps, None, &running, "notes", 10);
        assert_eq!(by_alias.len(), 1);

        let by_url = search_catalog(
            &apps,
            None,
            &running,
            "https://github.com/cyber-fishing/sakana",
            10,
        );
        assert_eq!(by_url.len(), 1);
        assert!(matches!(
            by_url[0].downcast_ref::<AppItemPayload>(),
            Some(AppItemPayload::OpenUrl { .. })
        ));

        let by_math = search_catalog(&apps, None, &running, "(128 * 36) + 2^10 - 10", 10);
        assert_eq!(by_math.len(), 1);
        assert!(matches!(
            by_math[0].downcast_ref::<AppItemPayload>(),
            Some(AppItemPayload::CalcResult { formatted, .. }) if formatted == "5622"
        ));
        assert!(eval_math_expression("2025").is_none());
        assert!(eval_math_expression("1 / 0").is_none());

        let fallback = search_catalog(&apps, None, &running, "unlikely-query-xyz", 10);
        assert_eq!(fallback.len(), 1);
        assert!(fallback[0].score() < 0);
        assert!(matches!(
            fallback[0].downcast_ref::<AppItemPayload>(),
            Some(AppItemPayload::WebSearch { .. })
        ));
    }

    #[test]
    fn pinyin_abbreviations_and_builtin_modal_entries_work() {
        let apps = build_entries(vec![
            DiscoveredApp {
                display_name: "微信".into(),
                aliases: vec!["WeChat".into()],
                bundle_id: Some("com.tencent.xinWeChat".into()),
                bundle_path: PathBuf::from("/Applications/WeChat.app"),
                icon_path: None,
            },
            DiscoveredApp {
                display_name: "终端".into(),
                aliases: vec!["Terminal".into()],
                bundle_id: Some("com.apple.Terminal".into()),
                bundle_path: PathBuf::from("/System/Applications/Utilities/Terminal.app"),
                icon_path: None,
            },
            DiscoveredApp {
                display_name: "Ghostty".into(),
                aliases: vec!["终端".into()],
                bundle_id: Some("com.mitchellh.ghostty".into()),
                bundle_path: PathBuf::from("/Applications/Ghostty.app"),
                icon_path: None,
            },
        ]);
        let running = HashSet::new();

        // WX → 微信（大写/小写均可）
        let wx = search_catalog(&apps, None, &running, "WX", 10);
        assert_eq!(wx.len(), 1);
        assert!(matches!(
            wx[0].downcast_ref::<AppItemPayload>(),
            Some(AppItemPayload::App { entry, .. }) if entry.display_name.as_ref() == "微信"
        ));

        // ZD → 终端排第一，第三方终端 Ghostty 紧随其后；gd 不误命中终端
        let zd = search_catalog(&apps, None, &running, "ZD", 10);
        assert_eq!(zd.len(), 2);
        assert!(matches!(
            zd[0].downcast_ref::<AppItemPayload>(),
            Some(AppItemPayload::App { entry, .. }) if entry.display_name.as_ref() == "终端"
        ));
        assert!(matches!(
            zd[1].downcast_ref::<AppItemPayload>(),
            Some(AppItemPayload::App { entry, .. }) if entry.display_name.as_ref() == "Ghostty"
        ));
        let gd = search_catalog(&apps, None, &running, "gd", 10);
        assert!(matches!(
            gd[0].downcast_ref::<AppItemPayload>(),
            Some(AppItemPayload::WebSearch { .. })
        ));

        // JTB / cb / 剪贴板 → 置顶内置入口「剪贴板历史」，激活切换到 clipboard
        let mut module = AppModule::new();
        for q in ["JTB", "jtb", "cb", "剪贴板"] {
            let res = search_catalog(&apps, None, &running, q, 10);
            assert!(!res.is_empty(), "query={q}");
            assert!(matches!(
                res[0].downcast_ref::<AppItemPayload>(),
                Some(AppItemPayload::SwitchModule { module_id, .. }) if module_id.as_str() == "clipboard"
            ));
            let pres = module.present(&res[0]);
            if q == "JTB" || q == "jtb" || q == "剪贴板" {
                assert!(
                    !pres.title_highlights.is_empty(),
                    "query={q} should highlight title"
                );
            }
            let out = block_ready(module.activate(&res[0], ActionId::PRIMARY));
            assert_eq!(
                out.switch_module,
                Some((ModuleId::from_static("clipboard"), String::new()))
            );
        }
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
    fn lazy_refresh_checks_fingerprint_and_publishes_discovered_apps() {
        let root = std::env::temp_dir().join(format!("sakana-app-lazy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let apps_dir = root.join("Apps");
        std::fs::create_dir_all(&apps_dir).unwrap();
        write_stub_app(&apps_dir, "LazyApp", "com.test.lazy");

        let gate = Arc::new(CatalogGate::new());
        gate.maybe_spawn_lazy_refresh(); // 无扫描根目录：保持零后台线程。
        let (scan_gen, fp) = gate.configure(vec![apps_dir], None);
        gate.maybe_spawn_lazy_refresh(); // 初始扫描仍在进行：不得重复启动。
        assert!(gate.publish(scan_gen, Vec::new(), fp.clone(), "initial"));
        gate.maybe_spawn_lazy_refresh(); // 五秒节流窗口内不重复 stat。

        {
            let mut guard = gate.inner.lock().unwrap();
            guard.last_checked = None;
        }
        gate.maybe_spawn_lazy_refresh(); // fingerprint 未变：只更新检查时间。
        assert!(!gate.inner.lock().unwrap().scanning);

        {
            let mut guard = gate.inner.lock().unwrap();
            guard.last_checked = None;
            guard.dir_fp.clear();
        }
        gate.maybe_spawn_lazy_refresh(); // fingerprint 改变：启动一次短命重扫。

        let mut published = false;
        for _ in 0..80 {
            {
                let guard = gate.inner.lock().unwrap();
                published = !guard.scanning
                    && guard.entries.as_ref().is_some_and(|entries| {
                        entries.len() == 1 && entries[0].display_name.as_ref() == "LazyApp"
                    });
            }
            if published {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(
            published,
            "lazy rescan must publish the newly discovered app"
        );
        let _ = std::fs::remove_dir_all(&root);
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
