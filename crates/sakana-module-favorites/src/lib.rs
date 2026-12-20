//! sakana-module-favorites —— 统一收藏夹（方案 A，触发词 `f` / `b`）。
//!
//! 聚合三类高频常用物（零常驻 watcher，按需轻指纹 + 定期重新发现源）：
//! 1. 剪贴板置顶收藏项（`favorites/pinned.toml`：文本片段 / 链接 / 图片 / 文件）
//! 2. 自定义快捷收藏（`favorites/custom.toml`：URL / 本地路径 / 文本片段）
//! 3. 主流浏览器书签（Chrome 全渠道与多 Profile / Arc / Safari / Edge / Brave / Vivaldi / Opera / Dia / Comet / Firefox / Zen）

mod browsers;

pub use browsers::{BrowserSourceStatus, SourceScanState, installed_without_sources};

use sakana_macos::{launch, pasteboard};
use sakana_protocol::*;
use sakana_util_common::favorites_store::{
    self, FavoriteKind, PinnedFavorite, custom_path, ensure_custom_seeded,
    favorites_dir_from_module_data, pinned_path,
};
use sakana_util_common::{matcher, pinyin_index, url, usage_bonus};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

pub const KEY_FAVORITES_HOTKEY: &str = "module.favorites.hotkey";
pub const KEY_EXTRA_DIRS: &str = "module.favorites.extra_dirs";

pub const BOOKMARKS: &str = "@bm";
const PINNED: &str = "@pinned";
const CUSTOM: &str = "@custom";
const FILTERS: &[QueryFilter] = &[
    QueryFilter {
        label: "浏览器书签",
        token: BOOKMARKS,
        aliases: &["@bookmarks", "@书签"],
    },
    QueryFilter {
        label: "置顶",
        token: PINNED,
        aliases: &["@pin"],
    },
    QueryFilter {
        label: "自定义",
        token: CUSTOM,
        aliases: &[],
    },
];

const ACTION_SECONDARY: ActionId = ActionId(1);
const ACTION_UNPIN: ActionId = ActionId(2);
const ACTION_EDIT_ALIAS: ActionId = ActionId(3);
/// 每隔该间隔（或首次扫描结果为空、或显式 force_rescan）重新探测浏览器目录，
/// 防止安装后新开启 Chrome Profile 或刚授予完全磁盘访问权限时永远无法被发现。
const REDISCOVER_INTERVAL: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, PartialEq, Eq)]
enum FavSource {
    Pinned,
    Custom,
    Browser(Arc<str>),
}

impl FavSource {
    fn badge_label(&self) -> &str {
        match self {
            Self::Pinned => "置顶",
            Self::Custom => "收藏",
            Self::Browser(name) => name.as_ref(),
        }
    }
}

/// 供独立设置窗与首次引导页展示的收藏夹实时扫描诊断快照。
#[derive(Clone, Debug, Default)]
pub struct FavoritesScanSnapshot {
    pub fav_dir: PathBuf,
    pub pinned_count: usize,
    pub custom_count: usize,
    pub browser_bookmark_count: usize,
    pub browser_sources: Vec<BrowserSourceStatus>,
}

/// 供宿主查询扫描诊断或触发立即重扫的轻量句柄（与 `FavoritesModule` 共享缓存，零额外线程）。
#[derive(Clone)]
pub struct FavoritesHandle {
    cache: Arc<Mutex<CacheSnapshot>>,
}

impl FavoritesHandle {
    pub fn scan_report(&self) -> FavoritesScanSnapshot {
        let mut guard = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        guard.refresh_if_needed(false);
        guard.snapshot()
    }

    pub fn force_rescan(&self) -> FavoritesScanSnapshot {
        let mut guard = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        guard.refresh_if_needed(true);
        guard.snapshot()
    }

    pub fn fav_dir(&self) -> PathBuf {
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .fav_dir
            .clone()
    }

    pub fn custom_file_path(&self) -> PathBuf {
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .custom_file_path
            .clone()
    }
}

#[derive(Clone, Debug)]
struct FavoriteEntry {
    item_key: String,
    pinned_id: Option<String>,
    source: FavSource,
    kind: FavoriteKind,
    title: Arc<str>,
    subtitle: Arc<str>,
    target: String,
    file_paths: Vec<String>,
    image_path: Option<String>,
    image_dims: Option<(u32, u32, u64)>,
    browser_app: Option<String>,
    alias: Option<String>,
    domain: String,
    folder_path: String,
    folder_py_full: String,
    folder_py_init: String,
    pinyin_full: String,
    pinyin_initials: String,
}

impl FavoriteEntry {
    // 排序、筛选或重扫都会改变下标。使用同一个持久化键识别原条目。
    fn item(self: &Arc<Self>, score: i32) -> ModuleItem {
        let id = self.item_key.bytes().fold(0xcbf29ce484222325_u64, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
        });
        ModuleItem::new(ItemId(id), Arc::clone(self)).with_score(score)
    }
}

#[derive(Default)]
struct CacheSnapshot {
    fav_dir: PathBuf,
    home_dir: Option<PathBuf>,
    custom_file_path: PathBuf,
    extra_dirs: Vec<PathBuf>,
    loaded: bool,
    pinned_rev: u64,
    custom_rev: u64,
    pinned_mtime: Option<SystemTime>,
    custom_mtime: Option<SystemTime>,
    last_discover_at: Option<Instant>,
    browser_fp: Vec<(PathBuf, Option<SystemTime>)>,
    pinned_count: usize,
    custom_count: usize,
    browser_bookmark_count: usize,
    browser_sources: Vec<BrowserSourceStatus>,
    entries: Arc<Vec<Arc<FavoriteEntry>>>,
}

impl CacheSnapshot {
    fn snapshot(&self) -> FavoritesScanSnapshot {
        FavoritesScanSnapshot {
            fav_dir: self.fav_dir.clone(),
            pinned_count: self.pinned_count,
            custom_count: self.custom_count,
            browser_bookmark_count: self.browser_bookmark_count,
            browser_sources: self.browser_sources.clone(),
        }
    }

    fn refresh_if_needed(&mut self, force: bool) -> Arc<Vec<Arc<FavoriteEntry>>> {
        let p_rev = favorites_store::pinned_revision();
        let c_rev = favorites_store::custom_revision();
        let p_mtime = file_mtime(&pinned_path(&self.fav_dir));
        let c_mtime = file_mtime(&custom_path(&self.fav_dir));
        let b_paths: Vec<PathBuf> = self.browser_fp.iter().map(|(p, _)| p.clone()).collect();
        let should_rediscover = force
            || !self.loaded
            || self.browser_fp.is_empty()
            || self
                .last_discover_at
                .is_none_or(|t| t.elapsed() >= REDISCOVER_INTERVAL);
        let b_changed = should_rediscover || browsers::fingerprint(&b_paths) != self.browser_fp;

        if !b_changed
            && p_rev == self.pinned_rev
            && c_rev == self.custom_rev
            && p_mtime == self.pinned_mtime
            && c_mtime == self.custom_mtime
        {
            return Arc::clone(&self.entries);
        }

        let mut list: Vec<Arc<FavoriteEntry>> = Vec::new();

        // 1. 剪贴板置顶收藏项
        let pinned_items = favorites_store::load_pinned(&self.fav_dir);
        self.pinned_count = pinned_items.len();
        for pin in pinned_items {
            list.push(Arc::new(entry_from_pinned(pin)));
        }

        // 2. 用户自定义快捷收藏（favorites/custom.toml）
        let custom_items = favorites_store::load_custom(&self.fav_dir);
        self.custom_count = custom_items.len();
        for custom in custom_items {
            let expanded = expand_tilde(&custom.target, self.home_dir.as_deref());
            let domain = if custom.kind == FavoriteKind::Url {
                url::extract_domain(&expanded)
            } else {
                String::new()
            };
            let (py_full, py_init) = pinyin_index::keys(&custom.title);
            let item_key = format!("custom:{}:{expanded}", custom.title);
            list.push(Arc::new(FavoriteEntry {
                item_key,
                pinned_id: None,
                source: FavSource::Custom,
                kind: custom.kind,
                title: Arc::from(custom.title),
                subtitle: Arc::from(if domain.is_empty() {
                    expanded.as_str()
                } else {
                    domain.as_str()
                }),
                target: expanded,
                file_paths: Vec::new(),
                image_path: None,
                image_dims: None,
                browser_app: custom.browser,
                alias: custom.alias,
                domain,
                folder_path: String::new(),
                folder_py_full: String::new(),
                folder_py_init: String::new(),
                pinyin_full: py_full,
                pinyin_initials: py_init,
            }));
        }

        // 3. 浏览器书签（Chrome 全渠道与多 Profile + 其余主流浏览器 + 额外目录）
        if let Some(home) = &self.home_dir {
            let (bookmarks, fp, statuses) = browsers::load_all_bookmarks(home, &self.extra_dirs);
            self.browser_fp = fp;
            self.browser_bookmark_count = bookmarks.len();
            self.browser_sources = statuses;
            for bm in bookmarks {
                let domain = url::extract_domain(&bm.url);
                let (py_full, py_init) = pinyin_index::keys(&bm.title);
                let (folder_py_full, folder_py_init) = if bm.folder_path.is_empty() {
                    (String::new(), String::new())
                } else {
                    pinyin_index::keys(&bm.folder_path)
                };
                let subtitle = if bm.folder_path.is_empty() {
                    domain.clone()
                } else if domain.is_empty() {
                    bm.folder_path.clone()
                } else {
                    format!("{} · {domain}", bm.folder_path)
                };
                let item_key = format!("bm:{}:{}", bm.browser_name, bm.url);
                let browser_label: Arc<str> = Arc::from(bm.browser_name.as_str());
                list.push(Arc::new(FavoriteEntry {
                    item_key,
                    pinned_id: None,
                    source: FavSource::Browser(browser_label),
                    kind: FavoriteKind::Url,
                    title: Arc::from(bm.title),
                    subtitle: Arc::from(subtitle),
                    target: bm.url,
                    file_paths: Vec::new(),
                    image_path: None,
                    image_dims: None,
                    browser_app: (!bm.browser_app.is_empty()).then_some(bm.browser_app),
                    alias: None,
                    domain,
                    folder_path: bm.folder_path,
                    folder_py_full,
                    folder_py_init,
                    pinyin_full: py_full,
                    pinyin_initials: py_init,
                }));
            }
        } else {
            self.browser_fp.clear();
            self.browser_bookmark_count = 0;
            self.browser_sources.clear();
        }

        self.loaded = true;
        self.pinned_rev = p_rev;
        self.custom_rev = c_rev;
        self.pinned_mtime = p_mtime;
        self.custom_mtime = c_mtime;
        self.last_discover_at = Some(Instant::now());
        self.entries = Arc::new(list);
        Arc::clone(&self.entries)
    }
}

fn parse_extra_dirs(raw: &str, home: Option<&Path>) -> Vec<PathBuf> {
    raw.split(':')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| PathBuf::from(expand_tilde(s, home)))
        .collect()
}

fn entry_from_pinned(pin: PinnedFavorite) -> FavoriteEntry {
    let (py_full, py_init) = pinyin_index::keys(&pin.title);
    let domain = if pin.kind == FavoriteKind::Url {
        url::extract_domain(&pin.content)
    } else {
        String::new()
    };
    let subtitle = match pin.kind {
        FavoriteKind::Url => domain.clone(),
        FavoriteKind::Image => format!(
            "图片 {}×{}",
            pin.image_width.unwrap_or(0),
            pin.image_height.unwrap_or(0)
        ),
        FavoriteKind::Files => pin
            .file_paths
            .first()
            .cloned()
            .unwrap_or_else(|| "已收藏文件".into()),
        FavoriteKind::Path | FavoriteKind::Snippet => {
            format!("{} 字符", pin.content.chars().count())
        }
    };
    FavoriteEntry {
        item_key: format!("pin:{}", pin.id),
        pinned_id: Some(pin.id),
        source: FavSource::Pinned,
        kind: pin.kind,
        title: Arc::from(pin.title),
        subtitle: Arc::from(subtitle),
        target: pin.content,
        file_paths: pin.file_paths,
        image_path: pin.image_path,
        image_dims: pin
            .image_width
            .zip(pin.image_height)
            .map(|(w, h)| (w, h, pin.image_size.unwrap_or(0))),
        browser_app: None,
        alias: pin.alias,
        domain,
        folder_path: String::new(),
        folder_py_full: String::new(),
        folder_py_init: String::new(),
        pinyin_full: py_full,
        pinyin_initials: py_init,
    }
}

fn file_mtime(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).ok()?.modified().ok()
}

fn expand_tilde(raw: &str, home: Option<&Path>) -> String {
    if let (Some(rest), Some(h)) = (raw.strip_prefix("~/"), home) {
        return h.join(rest).to_string_lossy().into_owned();
    }
    raw.to_string()
}

pub struct FavoritesModule {
    descriptor: ModuleDescriptor,
    cache: Arc<Mutex<CacheSnapshot>>,
    usage: Option<UsageReader>,
    custom_home_override: Option<PathBuf>,
}

impl FavoritesModule {
    pub fn new() -> Self {
        Self {
            descriptor: ModuleDescriptor {
                id: ModuleId::from_static("favorites"),
                name: "收藏夹",
                version: env!("CARGO_PKG_VERSION"),
            },
            cache: Arc::new(Mutex::new(CacheSnapshot::default())),
            usage: None,
            custom_home_override: None,
        }
    }

    /// 测试用：覆盖浏览器书签扫描的 home 目录。
    pub fn with_home(home: PathBuf) -> Self {
        let mut m = Self::new();
        m.custom_home_override = Some(home);
        m
    }

    /// 获取供独立设置窗与引导向导查询实时扫描诊断的轻量句柄。
    pub fn handle(&self) -> FavoritesHandle {
        FavoritesHandle {
            cache: Arc::clone(&self.cache),
        }
    }
}

impl Default for FavoritesModule {
    fn default() -> Self {
        Self::new()
    }
}

fn search_favorites(
    entries: &[Arc<FavoriteEntry>],
    usage: Option<&UsageReader>,
    query: &str,
    limit: usize,
) -> Vec<ModuleItem> {
    // 先按来源筛选，再计算分数和结果上限。即使置顶项占满整页也能看到书签。
    let (source, terms) = QueryFilter::split(FILTERS, query);
    let entries = entries.iter().filter(|e| match source {
        Some(BOOKMARKS) => matches!(e.source, FavSource::Browser(_)),
        Some(PINNED) => e.source == FavSource::Pinned,
        Some(CUSTOM) => e.source == FavSource::Custom,
        _ => true,
    });
    if terms.is_empty() {
        // 空输入优先展示：置顶收藏 & 自定义收藏 > 高频使用书签
        let mut ranked: Vec<(i32, &Arc<FavoriteEntry>)> = entries
            .map(|e| {
                let tier = match e.source {
                    FavSource::Pinned => 200,
                    FavSource::Custom => 160,
                    FavSource::Browser(_) => 0,
                };
                (tier + usage_bonus(usage, &e.item_key), e)
            })
            .collect();
        ranked.sort_by_key(|item| std::cmp::Reverse(item.0));
        ranked.truncate(limit);
        return ranked.into_iter().map(|(score, e)| e.item(score)).collect();
    }

    let q_lower = terms.to_lowercase();
    let mut scored: Vec<(i32, &Arc<FavoriteEntry>)> = entries
        .filter_map(|e| {
            let mut keys: Vec<&str> = vec![&e.title];
            if let FavSource::Browser(name) = &e.source {
                keys.push(name);
            }
            if !e.pinyin_full.is_empty() {
                keys.push(&e.pinyin_full);
            }
            if !e.pinyin_initials.is_empty() {
                keys.push(&e.pinyin_initials);
            }
            if !e.domain.is_empty() {
                keys.push(&e.domain);
            }
            if !e.folder_path.is_empty() {
                keys.push(&e.folder_path);
            }
            if !e.folder_py_full.is_empty() {
                keys.push(&e.folder_py_full);
            }
            if !e.folder_py_init.is_empty() {
                keys.push(&e.folder_py_init);
            }
            if let Some(alias) = &e.alias {
                keys.push(alias);
            }
            if matches!(
                e.kind,
                FavoriteKind::Url | FavoriteKind::Snippet | FavoriteKind::Path
            ) && !e.target.is_empty()
            {
                keys.push(&e.target);
            }
            let base = matcher::multi_token_score(&q_lower, &keys)?;
            let pin_boost = match e.source {
                FavSource::Pinned | FavSource::Custom => 10,
                FavSource::Browser(_) => 0,
            };
            Some((base + pin_boost + usage_bonus(usage, &e.item_key), e))
        })
        .collect();
    scored.sort_by_key(|item| std::cmp::Reverse(item.0));
    scored.truncate(limit);
    scored.into_iter().map(|(score, e)| e.item(score)).collect()
}

impl Module for FavoritesModule {
    fn descriptor(&self) -> &ModuleDescriptor {
        &self.descriptor
    }

    fn load(&mut self, ctx: ModuleContext) -> Result<(), ModuleError> {
        self.usage = Some(ctx.usage.clone());
        let fav_dir = favorites_dir_from_module_data(&ctx.storage.data);
        let custom_file_path = ensure_custom_seeded(&fav_dir);
        let home_dir = self
            .custom_home_override
            .clone()
            .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
            .or_else(dirs::home_dir);
        let extra_dirs = match ctx.settings.get("extra_dirs") {
            Some(SettingValue::String(raw)) => parse_extra_dirs(raw, home_dir.as_deref()),
            _ => Vec::new(),
        };
        let mut guard = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        guard.fav_dir = fav_dir;
        guard.home_dir = home_dir;
        guard.custom_file_path = custom_file_path;
        guard.extra_dirs = extra_dirs;
        guard.loaded = false;
        Ok(())
    }

    fn unload(&mut self) {
        let mut guard = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        guard.loaded = false;
        guard.entries = Arc::new(Vec::new());
    }

    fn settings_schema(&self) -> SettingsSchema {
        let custom_file = self
            .cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .custom_file_path
            .clone();
        vec![
            SettingSpec {
                key: SettingKey(Arc::from(KEY_FAVORITES_HOTKEY)),
                label: "收藏夹 · 全局直达热键".into(),
                description: Some("从任意应用直接搜索收藏和浏览器书签。".into()),
                kind: SettingKind::Hotkey,
                default: SettingValue::Hotkey(
                    "alt+shift+f"
                        .parse()
                        .unwrap_or_else(|_| Hotkey::default()),
                ),
                apply_policy: ApplyPolicy::Immediate,
            },
            SettingSpec {
                key: SettingKey(Arc::from("module.favorites.custom_file")),
                label: "收藏夹 · 自定义收藏文件".into(),
                description: Some(
                    "在默认编辑器中修改 custom.toml，保存后生效。".into(),
                ),
                kind: SettingKind::Path,
                default: SettingValue::Path(custom_file),
                apply_policy: ApplyPolicy::Immediate,
            },
            SettingSpec {
                key: SettingKey(Arc::from(KEY_EXTRA_DIRS)),
                label: "额外书签来源".into(),
                description: Some(
                    "可添加配置目录、书签文件或导出的 HTML。多个路径用冒号分隔。移除路径可停止读取。"
                        .into(),
                ),
                kind: SettingKind::String,
                default: SettingValue::String(String::new()),
                apply_policy: ApplyPolicy::Immediate,
            },
        ]
    }

    fn try_apply_settings(&mut self, changes: SettingsChangeSet) -> Result<(), ModuleError> {
        let mut guard = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        let home = guard.home_dir.clone();
        for (k, v) in changes.changes {
            let short = k.0.strip_prefix("module.favorites.").unwrap_or(&k.0);
            if short == "extra_dirs"
                && let SettingValue::String(raw) = v
            {
                guard.extra_dirs = parse_extra_dirs(&raw, home.as_deref());
                guard.loaded = false;
            }
        }
        Ok(())
    }
}

impl LauncherModule for FavoritesModule {
    fn launcher_descriptor(&self) -> LauncherDescriptor {
        LauncherDescriptor::triggered("f", &["b"]).with_global_search()
    }

    fn home_filter(&self) -> Option<QueryFilter> {
        FILTERS
            .iter()
            .find(|filter| filter.token == BOOKMARKS)
            .copied()
    }

    fn query_filters(&self) -> &'static [QueryFilter] {
        FILTERS
    }

    fn query(&mut self, ctx: QueryContext) -> QueryFuture {
        let cache = Arc::clone(&self.cache);
        let usage = self.usage.clone();
        Box::pin(async move {
            let entries = {
                let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
                guard.refresh_if_needed(false)
            };
            let items = search_favorites(&entries, usage.as_ref(), &ctx.query, ctx.result_limit);
            Ok(QueryResponse { items })
        })
    }

    fn present(&self, item: &ModuleItem) -> ResultPresentation {
        let Some(entry) = item.downcast_ref::<Arc<FavoriteEntry>>() else {
            return ResultPresentation::new("(无效收藏项)");
        };
        let mut pres = ResultPresentation::new(Arc::clone(&entry.title));
        pres.subtitle = Some(Arc::clone(&entry.subtitle));
        pres.glyph = Some(Arc::from(match (&entry.source, &entry.kind) {
            (FavSource::Browser(name), _) if name.starts_with("Chrome") => "◉",
            (FavSource::Browser(name), _) if name.as_ref() == "Arc" => "◎",
            (FavSource::Browser(name), _) if name.as_ref() == "Safari" => "◈",
            (FavSource::Browser(_), _) => "◇",
            (_, FavoriteKind::Url) => "★",
            (_, FavoriteKind::Path) => "▤",
            (_, FavoriteKind::Snippet) => "⎘",
            (_, FavoriteKind::Image) => "▣",
            (_, FavoriteKind::Files) => "▤",
        }));
        pres.badges.push(ResultBadge {
            text: Arc::from(entry.source.badge_label()),
        });
        if let Some(alias) = entry.alias.as_deref().filter(|s| !s.is_empty()) {
            pres.accessory = Some(ResultAccessory::Shortcut(Arc::from(format!("#{alias}"))));
        }

        let alias_meta = entry
            .alias
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|a| (Arc::from("别名"), Arc::from(a)));

        // 仅片段/图片/文件类收藏附带多模态右侧预览，普通网页书签保持极简。
        pres.preview = match entry.kind {
            FavoriteKind::Snippet => {
                let mut metadata = vec![
                    (Arc::from("来源"), Arc::from(entry.source.badge_label())),
                    (Arc::from("类型"), Arc::from("常用片段")),
                ];
                if let Some(m) = alias_meta {
                    metadata.push(m);
                }
                Some(ResultPreview::Text {
                    content: Arc::from(entry.target.as_str()),
                    metadata,
                })
            }
            FavoriteKind::Image => {
                let (w, h, sz) = entry.image_dims.unwrap_or((0, 0, 0));
                let thumb = entry.image_path.as_deref().and_then(|p| {
                    let bytes = std::fs::read(p).ok()?;
                    let img = image::load_from_memory(&bytes).ok()?;
                    let scaled = img.resize(360, 360, image::imageops::FilterType::Triangle);
                    let rgba = scaled.to_rgba8();
                    let (tw, th) = rgba.dimensions();
                    Some(IconImage::new(Arc::from(rgba.into_raw()), tw, th))
                });
                let mut metadata = vec![
                    (Arc::from("来源"), Arc::from("置顶图片")),
                    (Arc::from("尺寸"), Arc::from(format!("{w}×{h}"))),
                ];
                if let Some(m) = alias_meta {
                    metadata.push(m);
                }
                Some(ResultPreview::Image {
                    path: entry
                        .image_path
                        .as_deref()
                        .map(PathBuf::from)
                        .unwrap_or_default(),
                    thumbnail: thumb,
                    width: w,
                    height: h,
                    file_size: sz,
                    metadata,
                })
            }
            FavoriteKind::Files => {
                let mut metadata = vec![(Arc::from("来源"), Arc::from("置顶文件"))];
                if let Some(m) = alias_meta {
                    metadata.push(m);
                }
                Some(ResultPreview::FileList {
                    paths: entry
                        .file_paths
                        .iter()
                        .map(|p| Arc::from(p.as_str()))
                        .collect(),
                    metadata,
                })
            }
            FavoriteKind::Url | FavoriteKind::Path => None,
        };
        pres
    }

    fn actions(&self, item: &ModuleItem) -> Vec<ActionDescriptor> {
        let Some(entry) = item.downcast_ref::<Arc<FavoriteEntry>>() else {
            return Vec::new();
        };
        let mut actions = match entry.kind {
            FavoriteKind::Url => vec![
                ActionDescriptor::primary("打开链接"),
                ActionDescriptor {
                    id: ACTION_SECONDARY,
                    label: "复制链接".into(),
                    shortcut: Some(Shortcut::cmd(Key::Char('c'))),
                },
            ],
            FavoriteKind::Path => vec![
                ActionDescriptor::primary("打开路径"),
                ActionDescriptor {
                    id: ACTION_SECONDARY,
                    label: "在 Finder 中显示".into(),
                    shortcut: Some(Shortcut::cmd(Key::Char('r'))),
                },
            ],
            FavoriteKind::Snippet | FavoriteKind::Image | FavoriteKind::Files => vec![
                ActionDescriptor::primary(sakana_macos::paste::paste_action_label()),
                ActionDescriptor {
                    id: ACTION_SECONDARY,
                    label: "仅复制到剪贴板".into(),
                    shortcut: Some(Shortcut::cmd(Key::Char('c'))),
                },
            ],
        };
        if entry.pinned_id.is_some() {
            actions.push(ActionDescriptor {
                id: ACTION_EDIT_ALIAS,
                label: if entry.alias.is_some() {
                    "修改 / 清除别名".into()
                } else {
                    "设置别名".into()
                },
                shortcut: Some(Shortcut::cmd(Key::Char('e'))),
            });
            actions.push(ActionDescriptor {
                id: ACTION_UNPIN,
                label: "移出收藏夹".into(),
                shortcut: Some(Shortcut::cmd(Key::Backspace)),
            });
        }
        actions
    }

    fn activate(&mut self, item: &ModuleItem, action: ActionId) -> ActivationFuture {
        let entry = item.downcast_ref::<Arc<FavoriteEntry>>().cloned();
        let fav_dir = self
            .cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .fav_dir
            .clone();
        Box::pin(async move {
            let Some(entry) = entry else {
                return ModuleOutcome::failed(ModuleError::InvalidState("无效收藏项".into()));
            };
            if action == ACTION_EDIT_ALIAS {
                if entry.pinned_id.is_some() {
                    return ModuleOutcome::open_prompt(PromptRequest {
                        title: Arc::from("设置收藏别名"),
                        placeholder: Arc::from("输入检索别名（留空并回车可清除）"),
                        initial_value: entry.alias.clone().unwrap_or_default(),
                        submit_action: ACTION_EDIT_ALIAS,
                    });
                }
                return ModuleOutcome::failed(ModuleError::InvalidState(
                    "仅置顶收藏项支持行内修改别名".into(),
                ));
            }
            if action == ACTION_UNPIN {
                if let Some(pin_id) = &entry.pinned_id {
                    match favorites_store::remove_pinned(&fav_dir, pin_id) {
                        Ok(_) => {
                            return ModuleOutcome::keep_open_and_refresh()
                                .with_trace_action("remove_pinned");
                        }
                        Err(e) => return ModuleOutcome::failed(ModuleError::Io(e.to_string())),
                    }
                }
                return ModuleOutcome::failed(ModuleError::InvalidState(
                    "非置顶项无法一键移除".into(),
                ));
            }

            let usage = Some(UsageRecordRequest {
                item_key: entry.item_key.clone(),
                action_id: action,
            });
            match entry.kind {
                FavoriteKind::Url => {
                    let res = match action {
                        ActionId::PRIMARY => {
                            launch::open_url(&entry.target, entry.browser_app.as_deref())
                        }
                        ACTION_SECONDARY => pasteboard::write_text(&entry.target),
                        _ => Err("不支持的动作".into()),
                    };
                    match res {
                        Ok(()) => ModuleOutcome::success(SessionDisposition::Close, usage),
                        Err(e) => ModuleOutcome::failed(ModuleError::Io(e)),
                    }
                }
                FavoriteKind::Path => {
                    let p = Path::new(&entry.target);
                    let res = match action {
                        ActionId::PRIMARY => launch::open_path(p),
                        ACTION_SECONDARY => launch::reveal_in_finder(p),
                        _ => Err("不支持的动作".into()),
                    };
                    match res {
                        Ok(()) => ModuleOutcome::success(SessionDisposition::Close, usage),
                        Err(e) => ModuleOutcome::failed(ModuleError::Io(e)),
                    }
                }
                FavoriteKind::Snippet | FavoriteKind::Image | FavoriteKind::Files => {
                    let write_res = match entry.kind {
                        FavoriteKind::Snippet => pasteboard::write_text(&entry.target),
                        FavoriteKind::Files => pasteboard::write_files(&entry.file_paths),
                        FavoriteKind::Image => match &entry.image_path {
                            Some(p) => pasteboard::write_image_png_file(Path::new(p)),
                            None => Err("收藏图片缺失".into()),
                        },
                        _ => Ok(()),
                    };
                    match write_res {
                        Ok(()) if action == ActionId::PRIMARY => {
                            ModuleOutcome::close_and_paste(usage)
                        }
                        Ok(()) => ModuleOutcome::success(SessionDisposition::Close, usage),
                        Err(e) => ModuleOutcome::failed(ModuleError::Io(e)),
                    }
                }
            }
        })
    }

    fn submit_prompt(
        &mut self,
        item: &ModuleItem,
        action: ActionId,
        text: String,
    ) -> ActivationFuture {
        let entry = item.downcast_ref::<Arc<FavoriteEntry>>().cloned();
        let fav_dir = self
            .cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .fav_dir
            .clone();
        Box::pin(async move {
            let Some(entry) = entry else {
                return ModuleOutcome::failed(ModuleError::InvalidState("无效收藏项".into()));
            };
            if action != ACTION_EDIT_ALIAS {
                return ModuleOutcome::failed(ModuleError::InvalidState(
                    "不支持的行内输入动作".into(),
                ));
            }
            let Some(pin_id) = entry.pinned_id.as_deref() else {
                return ModuleOutcome::failed(ModuleError::InvalidState(
                    "仅置顶收藏项支持行内修改别名".into(),
                ));
            };
            match favorites_store::update_pinned_alias(&fav_dir, pin_id, Some(text)) {
                Ok(_) => ModuleOutcome::keep_open_and_refresh(),
                Err(e) => ModuleOutcome::failed(ModuleError::Io(e.to_string())),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unified_favorites_aggregates_pinned_custom_and_browser_bookmarks() {
        let root = std::env::temp_dir().join(format!("sakana-fav-mod-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mod_data = root.join("modules/favorites/data");
        std::fs::create_dir_all(&mod_data).unwrap();

        let fav_dir = root.join("favorites");
        favorites_store::upsert_pinned(
            &fav_dir,
            PinnedFavorite {
                id: "pin-1".into(),
                kind: FavoriteKind::Snippet,
                title: "常用邮箱地址".into(),
                content: "dev@sakana.app".into(),
                file_paths: Vec::new(),
                image_path: None,
                image_width: None,
                image_height: None,
                image_size: None,
                alias: Some("mail".into()),
                pinned_at: 1,
            },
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
"#,
        )
        .unwrap();

        let fake_home = root.join("fake-home");
        let chrome_dir = fake_home.join("Library/Application Support/Google/Chrome/Default");
        std::fs::create_dir_all(&chrome_dir).unwrap();
        std::fs::write(
            chrome_dir.join("Bookmarks"),
            r#"{"roots":{"bookmark_bar":{"type":"folder","children":[{"type":"url","name":"Cyber Fishing","url":"https://github.com/cyber-fishing"}]}}}"#,
        )
        .unwrap();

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

        let mut module = FavoritesModule::with_home(fake_home);
        module
            .load(ModuleContext {
                module_id: ModuleId::from_static("favorites"),
                storage: ModuleStorage {
                    data: mod_data,
                    state: root.join("modules/favorites/state"),
                    cache: root.join("modules/favorites/cache"),
                },
                settings: ModuleSettings::default(),
                usage: Arc::new(NoopUsage),
                logger: Arc::new(NoopLog),
                events: Arc::new(NoopEv),
            })
            .unwrap();

        let all = futures::executor::block_on(module.query(QueryContext {
            query: String::new(),
            result_limit: 10,
        }))
        .unwrap();
        assert_eq!(all.items.len(), 3);
        // 混排只显示一个置顶项时，仍能直接找到浏览器书签。切换来源不改变条目 ID。
        for (query, index) in [
            ("", 0),
            ("@pinned", 0),
            ("@custom", 1),
            ("@bm", 2),
            ("@书签 Chrome cyber", 2),
        ] {
            let result = futures::executor::block_on(module.query(QueryContext {
                query: query.into(),
                result_limit: 1,
            }))
            .unwrap();
            assert_eq!(result.items.len(), 1);
            assert_eq!(result.items[0].id(), all.items[index].id(), "{query}");
        }

        // 按别名搜索置顶片段并支持行内修改别名
        let mail = futures::executor::block_on(module.query(QueryContext {
            query: "mail".into(),
            result_limit: 10,
        }))
        .unwrap();
        assert_eq!(mail.items.len(), 1);
        assert!(module.present(&mail.items[0]).preview.is_some());

        let prompt_out =
            futures::executor::block_on(module.activate(&mail.items[0], ACTION_EDIT_ALIAS));
        let prompt = prompt_out.prompt.expect("应返回收藏别名 PromptRequest");
        assert_eq!(prompt.initial_value, "mail");

        let submit_out = futures::executor::block_on(module.submit_prompt(
            &mail.items[0],
            ACTION_EDIT_ALIAS,
            "workmail".into(),
        ));
        assert!(submit_out.refresh_query);

        let renamed = futures::executor::block_on(module.query(QueryContext {
            query: "workmail".into(),
            result_limit: 10,
        }))
        .unwrap();
        assert_eq!(renamed.items.len(), 1);
        assert!(matches!(
            module.present(&renamed.items[0]).accessory,
            Some(ResultAccessory::Shortcut(ref s)) if s.as_ref() == "#workmail"
        ));

        // 按域名搜索浏览器书签
        let gh = futures::executor::block_on(module.query(QueryContext {
            query: "cyber-fishing".into(),
            result_limit: 10,
        }))
        .unwrap();
        assert_eq!(gh.items.len(), 1);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rediscovers_chrome_when_initially_empty_and_applies_extra_dirs() {
        let root =
            std::env::temp_dir().join(format!("sakana-fav-rediscover-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mod_data = root.join("modules/favorites/data");
        std::fs::create_dir_all(&mod_data).unwrap();
        let fake_home = root.join("home");
        std::fs::create_dir_all(&fake_home).unwrap();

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

        let mut module = FavoritesModule::with_home(fake_home.clone());
        let handle = module.handle();
        module
            .load(ModuleContext {
                module_id: ModuleId::from_static("favorites"),
                storage: ModuleStorage {
                    data: mod_data,
                    state: root.join("modules/favorites/state"),
                    cache: root.join("modules/favorites/cache"),
                },
                settings: ModuleSettings::default(),
                usage: Arc::new(NoopUsage),
                logger: Arc::new(NoopLog),
                events: Arc::new(NoopEv),
            })
            .unwrap();

        // 首次扫描为空，不应被永久缓存卡死
        let report0 = handle.scan_report();
        assert_eq!(report0.browser_bookmark_count, 0);
        assert!(report0.browser_sources.is_empty());

        // 随后出现 Chrome Profile 书签：下一次查询立即自动发现
        let chrome_dir = fake_home.join("Library/Application Support/Google/Chrome/Profile 2");
        std::fs::create_dir_all(&chrome_dir).unwrap();
        std::fs::write(
            chrome_dir.join("Preferences"),
            r#"{"profile":{"name":"Work"}}"#,
        )
        .unwrap();
        std::fs::write(
            chrome_dir.join("Bookmarks"),
            r#"{"roots":{"bookmark_bar":{"type":"folder","name":"书签栏","children":[{"type":"folder","name":"工程文档","children":[{"type":"url","name":"Rust Docs","url":"https://doc.rust-lang.org"}]}]}}}"#,
        )
        .unwrap();

        let resp = futures::executor::block_on(module.query(QueryContext {
            query: "rust".into(),
            result_limit: 10,
        }))
        .unwrap();
        assert_eq!(resp.items.len(), 1);
        assert!(
            module
                .present(&resp.items[0])
                .subtitle
                .as_deref()
                .unwrap_or("")
                .contains("工程文档")
        );
        // 按 Chrome 书签文件夹拼音检索也能命中
        let by_folder = futures::executor::block_on(module.query(QueryContext {
            query: "gcwd".into(),
            result_limit: 10,
        }))
        .unwrap();
        assert_eq!(by_folder.items.len(), 1);
        let report1 = handle.scan_report();
        assert_eq!(report1.browser_bookmark_count, 1);
        assert_eq!(report1.browser_sources.len(), 1);
        assert_eq!(report1.browser_sources[0].browser_name, "Chrome");
        assert_eq!(report1.browser_sources[0].profile, "Work");

        // 通过 extra_dirs 配置追加自定义目录，立即生效
        let extra = root.join("custom-browser");
        std::fs::create_dir_all(&extra).unwrap();
        std::fs::write(
            extra.join("Bookmarks"),
            r#"{"roots":{"bookmark_bar":{"type":"folder","children":[{"type":"url","name":"Wox Ref","url":"https://wox-launcher.github.io"}]}}}"#,
        )
        .unwrap();
        module
            .try_apply_settings(SettingsChangeSet {
                changes: vec![(
                    SettingKey(Arc::from(KEY_EXTRA_DIRS)),
                    SettingValue::String(extra.to_string_lossy().into_owned()),
                )],
            })
            .unwrap();

        let report2 = handle.force_rescan();
        assert_eq!(report2.browser_bookmark_count, 2);

        let _ = std::fs::remove_dir_all(&root);
    }
}
