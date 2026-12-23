//! sakana-module-clipboard —— 长时间多模态剪贴板历史（触发词 `c` / `cb`）。
//!
//! 特性：
//! - 文本 / 链接（派生筛选）/ 图片（大图落盘 + 缩略图预览）/ 文件列表四类多模态内容；
//! - SQLite 单文件持久化 + 独立文本/图片保留天数 + 最大条数清理（收藏项永不过期）；
//! - 双向联动统一收藏夹（`sakana_util_common::favorites_store`）；
//! - 行内类型过滤：`@text` / `@link` / `@img` / `@file` + 英文/拼音模糊搜索。

pub mod db;
pub mod image_pipeline;

use db::{ClipKind, ClipRecord, ClipboardDb, now_millis};
use image_pipeline::{
    ICON_THUMB_SIZE, PREVIEW_MAX_WIDTH, ThumbHelperOutcome, ThumbLru,
    prepare_captured_image_with_helper,
};
use sakana_macos::pasteboard::{self, ClipboardCapture};
use sakana_macos::{launch, process};
use sakana_protocol::*;
use sakana_util_common::favorites_store::{
    self, FavoriteKind, PinnedFavorite, favorites_dir_from_module_data, now_unix_secs, pinned_path,
    retain_favorite_image, stable_content_id,
};
use sakana_util_common::{matcher, url};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

const G4_TRACE_CAPACITY: usize = 128;

/// 剪贴板 `G4` 真实生命周期状态投影（零依赖 `sakana-core`，与 `catalog.rs` 节点名一一对应）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ClipboardG4State {
    Idle,
    ChangeDetected,
    Capturing,
    ThumbSubprocess,
    Trimmed,
}

impl ClipboardG4State {
    #[must_use]
    pub const fn node_id(self) -> &'static str {
        match self {
            Self::Idle => "Idle",
            Self::ChangeDetected => "ChangeDetected",
            Self::Capturing => "Capturing",
            Self::ThumbSubprocess => "ThumbSubprocess",
            Self::Trimmed => "Trimmed",
        }
    }
}

/// 剪贴板 `G4` 真实运行时跃迁记录（供全栈猴子测试与 `catalog.rs` 逐边对账）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClipboardG4Transition {
    pub from: ClipboardG4State,
    pub action: &'static str,
    pub to: ClipboardG4State,
}

pub const KEY_CLIPBOARD_HOTKEY: &str = "module.clipboard.hotkey";
pub const KEY_CLIPBOARD_IGNORE_APPS: &str = "module.clipboard.ignore_apps";

const SETTING_TEXT_DAYS: &str = "text_retention_days";
const SETTING_IMAGE_DAYS: &str = "image_retention_days";
const SETTING_MAX_ITEMS: &str = "max_items";
const SETTING_PRIMARY_ACTION: &str = "primary_action";
const SETTING_IGNORE_APPS: &str = "ignore_apps";
const DEFAULT_IGNORE_APPS: &str = "1Password,Bitwarden,Keychain Access,KeePassXC";

const ACTION_ALT_TRANSFER: ActionId = ActionId(1);
const ACTION_TOGGLE_FAVORITE: ActionId = ActionId(2);
const ACTION_OPEN_EXTERNAL: ActionId = ActionId(3);
const ACTION_DELETE: ActionId = ActionId(4);
const ACTION_EDIT_ALIAS: ActionId = ActionId(5);
/// 内存拼音/模糊窗口：生产为最近 600 条，测试期缩容为 8 条以快速覆盖 SQLite 全库回退路径。
#[cfg(not(test))]
const RECENT_WINDOW_LIMIT: usize = 600;
#[cfg(test)]
const RECENT_WINDOW_LIMIT: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PrimaryAction {
    Paste,
    Copy,
}

#[derive(Clone, Debug)]
struct ClipboardConfig {
    text_days: i64,
    image_days: i64,
    max_items: usize,
    primary_action: PrimaryAction,
    ignore_apps: Vec<String>,
}

impl Default for ClipboardConfig {
    fn default() -> Self {
        Self {
            text_days: 90,
            image_days: 7,
            max_items: 3000,
            primary_action: PrimaryAction::Paste,
            ignore_apps: parse_ignore_apps(DEFAULT_IGNORE_APPS),
        }
    }
}

fn parse_ignore_apps(raw: &str) -> Vec<String> {
    raw.split([',', '，', ';', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .collect()
}

fn is_ignored_app(app: &process::FrontmostApp, ignore_list: &[String]) -> bool {
    let name_l = app.name.to_ascii_lowercase();
    let bid_l = app.bundle_id.to_ascii_lowercase();
    ignore_list.iter().any(|pat| {
        (!name_l.is_empty() && name_l.contains(pat)) || (!bid_l.is_empty() && bid_l.contains(pat))
    })
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClipboardStats {
    pub total_count: usize,
    pub favorite_count: usize,
    pub storage_bytes: u64,
}

struct SharedState {
    db: Option<ClipboardDb>,
    db_path: PathBuf,
    media_dir: PathBuf,
    stage_dir: PathBuf,
    fav_dir: PathBuf,
    config: ClipboardConfig,
    thumbs: ThumbLru,
    last_pinned_rev: u64,
    last_pinned_mtime: Option<SystemTime>,
    g4_state: ClipboardG4State,
    g4_trace: VecDeque<ClipboardG4Transition>,
    thumb_helper_exe: Option<PathBuf>,
}

impl SharedState {
    fn transition_g4(&mut self, action: &'static str, to: ClipboardG4State) {
        let from = self.g4_state;
        if self.g4_trace.len() >= G4_TRACE_CAPACITY {
            self.g4_trace.pop_front();
        }
        self.g4_trace
            .push_back(ClipboardG4Transition { from, action, to });
        self.g4_state = to;
    }
}

/// 供编排层（Rune `App::on_clipboard_change` / 休眠钩子）安全调用的轻量句柄。
#[derive(Clone)]
pub struct ClipboardHandle {
    state: Arc<Mutex<SharedState>>,
    last_change_count: Arc<AtomicI64>,
}

impl ClipboardHandle {
    /// 读取当前剪贴板 `G4` 实时状态投影。
    pub fn g4_state(&self) -> ClipboardG4State {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .g4_state
    }

    /// 取走并清空自上次采集以来记录的 `G4` 真实跃迁。
    pub fn drain_g4_transitions(&self) -> Vec<ClipboardG4Transition> {
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        g.g4_trace.drain(..).collect()
    }

    /// 供集成/猴子测试显式指向 `sakana` 主二进制以端到端演练 `--helper-image-thumb` 子进程。
    pub fn set_thumb_helper_exe(&self, exe: Option<PathBuf>) {
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        g.thumb_helper_exe = exe;
    }

    /// 当 OS 剪贴板变更计数前进且不在自身写回静默窗内时，捕获并落盘一条记录。
    pub fn capture_if_changed(&self) {
        let _ = self.capture_if_changed_reported();
    }

    /// 同 [`Self::capture_if_changed`]，成功写入剪贴板历史时返回 `true`（便于刷新已打开的剪贴板视图）。
    pub fn capture_if_changed_reported(&self) -> bool {
        let (stage_dir, ignore_apps) = {
            let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
            g.transition_g4("clipboard_changed", ClipboardG4State::ChangeDetected);
            (g.stage_dir.clone(), g.config.ignore_apps.clone())
        };
        if pasteboard::within_self_write_window() {
            let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
            g.transition_g4("skip_private_or_same", ClipboardG4State::Idle);
            return false;
        }
        let cc = pasteboard::change_count();
        if cc != 0 {
            let prev = self.last_change_count.swap(cc, Ordering::Relaxed);
            if prev == cc {
                let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
                g.transition_g4("skip_private_or_same", ClipboardG4State::Idle);
                return false;
            }
        }
        let frontmost = process::frontmost_app();
        if let Some(app) = frontmost.as_ref()
            && is_ignored_app(app, &ignore_apps)
        {
            let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
            g.transition_g4("skip_private_or_same", ClipboardG4State::Idle);
            return false;
        }
        let Some(capture) = pasteboard::capture_snapshot(&stage_dir) else {
            let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
            g.transition_g4("skip_private_or_same", ClipboardG4State::Idle);
            return false;
        };
        let source_app = frontmost
            .map(|f| f.name)
            .filter(|name| !name.trim().is_empty());
        self.record_capture_from_detected(capture, source_app)
            .is_ok()
    }

    /// 将一条已捕获的快照写入 SQLite 并按策略清理过期条目（单测可直接驱动）。
    pub fn record_capture(&self, capture: ClipboardCapture) -> Result<String, String> {
        self.record_capture_with_source(capture, None)
    }

    pub fn record_capture_with_source(
        &self,
        capture: ClipboardCapture,
        source_app: Option<String>,
    ) -> Result<String, String> {
        {
            let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
            g.transition_g4("clipboard_changed", ClipboardG4State::ChangeDetected);
        }
        self.record_capture_from_detected(capture, source_app)
    }

    fn record_capture_from_detected(
        &self,
        capture: ClipboardCapture,
        source_app: Option<String>,
    ) -> Result<String, String> {
        let now = now_millis();
        let (media_dir, cfg, helper_exe) = {
            let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
            g.transition_g4("begin_capture", ClipboardG4State::Capturing);
            (
                g.media_dir.clone(),
                g.config.clone(),
                g.thumb_helper_exe.clone(),
            )
        };

        let mut thumb_helper_outcome = ThumbHelperOutcome::NotUsed;
        let rec = match capture {
            ClipboardCapture::Text(text) => {
                if text.trim().is_empty() {
                    let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    g.transition_g4("capture_failed", ClipboardG4State::Idle);
                    return Err("忽略纯空白文本".into());
                }
                let hash = image_pipeline::sha256_bytes(text.as_bytes());
                ClipRecord {
                    id: stable_content_id("clip-txt", text.as_bytes()),
                    kind: ClipKind::Text,
                    content: text,
                    content_hash: hash,
                    image_path: None,
                    preview_path: None,
                    icon_path: None,
                    file_paths: Vec::new(),
                    width: None,
                    height: None,
                    file_size: None,
                    alias: None,
                    source_app,
                    is_favorite: false,
                    updated_at: now,
                    created_at: now,
                }
            }
            ClipboardCapture::Files(paths) => {
                if paths.is_empty() {
                    let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    g.transition_g4("capture_failed", ClipboardG4State::Idle);
                    return Err("空文件列表".into());
                }
                let joined = paths.join("\n");
                let hash = image_pipeline::sha256_bytes(joined.as_bytes());
                let summary = if paths.len() == 1 {
                    Path::new(&paths[0])
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| paths[0].clone())
                } else {
                    format!("{} 个文件", paths.len())
                };
                ClipRecord {
                    id: stable_content_id("clip-file", joined.as_bytes()),
                    kind: ClipKind::File,
                    content: summary,
                    content_hash: hash,
                    image_path: None,
                    preview_path: None,
                    icon_path: None,
                    file_paths: paths,
                    width: None,
                    height: None,
                    file_size: None,
                    alias: None,
                    source_app,
                    is_favorite: false,
                    updated_at: now,
                    created_at: now,
                }
            }
            ClipboardCapture::Image {
                payload,
                width,
                height,
                ..
            } => {
                let tmp_id = format!("img-{now}");
                let prepared = match prepare_captured_image_with_helper(
                    &media_dir,
                    &tmp_id,
                    payload,
                    width,
                    height,
                    helper_exe.as_deref(),
                ) {
                    Ok(p) => p,
                    Err((outcome, err)) => {
                        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
                        match outcome {
                            ThumbHelperOutcome::NotUsed => {
                                g.transition_g4("capture_failed", ClipboardG4State::Idle);
                            }
                            ThumbHelperOutcome::Succeeded | ThumbHelperOutcome::FallbackOrError => {
                                g.transition_g4(
                                    "spawn_thumb_helper",
                                    ClipboardG4State::ThumbSubprocess,
                                );
                                g.transition_g4("thumb_timeout_or_error", ClipboardG4State::Idle);
                            }
                        }
                        return Err(err);
                    }
                };
                thumb_helper_outcome = prepared.thumb_helper;
                let id = format!("clip-img-{}", &prepared.content_hash[..16]);
                ClipRecord {
                    id,
                    kind: ClipKind::Image,
                    content: format!(
                        "图片 {}×{} ({})",
                        prepared.width,
                        prepared.height,
                        format_bytes(prepared.file_size)
                    ),
                    content_hash: prepared.content_hash,
                    image_path: Some(prepared.image_path.to_string_lossy().into_owned()),
                    preview_path: Some(prepared.preview_path.to_string_lossy().into_owned()),
                    icon_path: Some(prepared.icon_path.to_string_lossy().into_owned()),
                    file_paths: Vec::new(),
                    width: Some(prepared.width),
                    height: Some(prepared.height),
                    file_size: Some(prepared.file_size),
                    alias: None,
                    source_app,
                    is_favorite: false,
                    updated_at: now,
                    created_at: now,
                }
            }
        };

        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(db) = guard.db.as_ref() else {
            guard.transition_g4("capture_failed", ClipboardG4State::Idle);
            return Err("剪贴板数据库未初始化".into());
        };
        let (id, inserted) = match db.upsert_dedup(&rec) {
            Ok(v) => v,
            Err(e) => {
                guard.transition_g4("capture_failed", ClipboardG4State::Idle);
                return Err(e);
            }
        };
        if !inserted && rec.kind == ClipKind::Image {
            // 重复图片直接清掉刚生成的新临时产物。
            for p in [&rec.image_path, &rec.preview_path, &rec.icon_path]
                .into_iter()
                .flatten()
            {
                let _ = std::fs::remove_file(p);
            }
        }
        if let Ok(expired) = db.prune_expired(now, cfg.text_days, cfg.image_days) {
            remove_files(&expired.paths);
        }
        if let Ok(excess) = db.enforce_max_count(cfg.max_items) {
            remove_files(&excess.paths);
        }
        match thumb_helper_outcome {
            ThumbHelperOutcome::NotUsed => {
                guard.transition_g4("commit_small_or_text", ClipboardG4State::Idle);
            }
            ThumbHelperOutcome::Succeeded => {
                guard.transition_g4("spawn_thumb_helper", ClipboardG4State::ThumbSubprocess);
                guard.transition_g4("thumb_done", ClipboardG4State::Idle);
            }
            ThumbHelperOutcome::FallbackOrError => {
                guard.transition_g4("spawn_thumb_helper", ClipboardG4State::ThumbSubprocess);
                guard.transition_g4("thumb_timeout_or_error", ClipboardG4State::Idle);
            }
        }
        Ok(id)
    }

    /// 窗口隐藏或系统内存告警时收缩缩略图缓存与 SQLite 页缓存。
    pub fn trim_memory(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.thumbs.clear();
        if let Some(db) = guard.db.as_ref() {
            db.shrink_memory();
        }
        if guard.g4_state == ClipboardG4State::Idle {
            guard.transition_g4("trim_memory", ClipboardG4State::Trimmed);
        }
    }

    /// 读取剪贴板库条数与磁盘占用统计（供设置页展示）。
    pub fn stats(&self) -> ClipboardStats {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let db_stats = guard
            .db
            .as_ref()
            .and_then(|db| db.stats().ok())
            .unwrap_or_default();
        let db_bytes = std::fs::metadata(&guard.db_path)
            .map(|m| m.len())
            .unwrap_or(0);
        let media_bytes = dir_total_bytes(&guard.media_dir);
        ClipboardStats {
            total_count: db_stats.total_count,
            favorite_count: db_stats.favorite_count,
            storage_bytes: db_bytes.saturating_add(media_bytes),
        }
    }

    /// 清空所有非收藏历史并删除其磁盘图片产物（收藏条目永久保留）。
    pub fn clear_non_favorites(&self) -> Result<usize, String> {
        let (removed, media) = {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let db = guard
                .db
                .as_ref()
                .ok_or_else(|| "剪贴板数据库未初始化".to_string())?;
            db.clear_non_favorites()?
        };
        remove_files(&media.paths);
        Ok(removed)
    }
}

fn dir_total_bytes(dir: &Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return 0;
    };
    rd.flatten()
        .filter_map(|e| e.metadata().ok())
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .sum()
}

pub struct ClipboardModule {
    descriptor: ModuleDescriptor,
    handle: ClipboardHandle,
}

impl ClipboardModule {
    pub fn new() -> Self {
        let state = Arc::new(Mutex::new(SharedState {
            db: None,
            db_path: PathBuf::new(),
            media_dir: PathBuf::new(),
            stage_dir: PathBuf::new(),
            fav_dir: PathBuf::new(),
            config: ClipboardConfig::default(),
            thumbs: ThumbLru::default(),
            last_pinned_rev: 0,
            last_pinned_mtime: None,
            g4_state: ClipboardG4State::Idle,
            g4_trace: VecDeque::with_capacity(G4_TRACE_CAPACITY),
            thumb_helper_exe: None,
        }));
        Self {
            descriptor: ModuleDescriptor {
                id: ModuleId::from_static("clipboard"),
                name: "剪贴板",
                version: env!("CARGO_PKG_VERSION"),
            },
            handle: ClipboardHandle {
                state,
                last_change_count: Arc::new(AtomicI64::new(pasteboard::change_count())),
            },
        }
    }

    pub fn handle(&self) -> ClipboardHandle {
        self.handle.clone()
    }
}

impl Default for ClipboardModule {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TypeFilter {
    All,
    Text,
    Link,
    Image,
    File,
}

const FILTERS: &[QueryFilter] = &[
    QueryFilter {
        label: "文本",
        token: "@text",
        aliases: &["@t"],
    },
    QueryFilter {
        label: "链接",
        token: "@link",
        aliases: &["@url", "@l"],
    },
    QueryFilter {
        label: "图片",
        token: "@img",
        aliases: &["@image", "@i"],
    },
    QueryFilter {
        label: "文件",
        token: "@file",
        aliases: &["@f"],
    },
];

fn parse_query_filter(raw: &str) -> (TypeFilter, String) {
    let (token, terms) = QueryFilter::split(FILTERS, raw);
    let filter = match token {
        Some("@text") => TypeFilter::Text,
        Some("@link") => TypeFilter::Link,
        Some("@img") => TypeFilter::Image,
        Some("@file") => TypeFilter::File,
        _ => TypeFilter::All,
    };
    (filter, terms)
}

fn record_matches_filter(rec: &ClipRecord, filter: TypeFilter) -> bool {
    match filter {
        TypeFilter::All => true,
        TypeFilter::Text => rec.kind == ClipKind::Text,
        TypeFilter::Link => rec.kind == ClipKind::Text && url::is_http_url(&rec.content),
        TypeFilter::Image => rec.kind == ClipKind::Image,
        TypeFilter::File => rec.kind == ClipKind::File,
    }
}

fn record_matches_query(rec: &ClipRecord, q_lower: &str) -> bool {
    if q_lower.is_empty() {
        return true;
    }
    let mut keys: Vec<&str> = vec![&rec.content];
    if let Some(alias) = &rec.alias {
        keys.push(alias);
    }
    if let Some(src) = &rec.source_app {
        keys.push(src);
    }
    for p in &rec.file_paths {
        keys.push(p);
    }
    matcher::multi_token_smart_score(q_lower, &keys).is_some()
}

fn file_mtime(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).ok()?.modified().ok()
}

fn sync_pinned_changes_into_db(guard: &mut SharedState) {
    let cur_rev = favorites_store::pinned_revision();
    let p_path = pinned_path(&guard.fav_dir);
    let cur_mtime = file_mtime(&p_path);
    if cur_rev == guard.last_pinned_rev && cur_mtime == guard.last_pinned_mtime {
        return;
    }
    if cur_mtime.is_some() || guard.last_pinned_mtime.is_some() {
        let pinned: Vec<(String, Option<String>)> = favorites_store::load_pinned(&guard.fav_dir)
            .into_iter()
            .map(|p| (p.id, p.alias))
            .collect();
        if let Some(db) = guard.db.as_ref() {
            let _ = db.sync_from_pinned(&pinned);
        }
    }
    guard.last_pinned_rev = cur_rev;
    guard.last_pinned_mtime = cur_mtime;
}

fn remove_files(paths: &[String]) {
    for p in paths {
        let _ = std::fs::remove_file(p);
    }
}

fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn format_relative_time(ts_ms: i64) -> String {
    let diff_secs = ((now_millis() - ts_ms) / 1000).max(0);
    if diff_secs < 60 {
        "刚刚".into()
    } else if diff_secs < 3600 {
        format!("{} 分钟前", diff_secs / 60)
    } else if diff_secs < 86_400 {
        format!("{} 小时前", diff_secs / 3600)
    } else {
        format!("{} 天前", diff_secs / 86_400)
    }
}

fn single_line_excerpt(s: &str, max_chars: usize) -> String {
    let flat: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = flat.chars().take(max_chars).collect();
    if flat.chars().count() > max_chars {
        out.push('…');
    }
    out
}

fn hash_str_id(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn apply_config_from_settings(cfg: &mut ClipboardConfig, settings: &ModuleSettings) {
    if let Some(SettingValue::Integer(d)) = settings.get(SETTING_TEXT_DAYS) {
        cfg.text_days = (*d).clamp(1, 3650);
    }
    if let Some(SettingValue::Integer(d)) = settings.get(SETTING_IMAGE_DAYS) {
        cfg.image_days = (*d).clamp(1, 365);
    }
    if let Some(SettingValue::Integer(n)) = settings.get(SETTING_MAX_ITEMS) {
        cfg.max_items = (*n).clamp(100, 20_000) as usize;
    }
    if let Some(SettingValue::Enum(v)) = settings.get(SETTING_PRIMARY_ACTION) {
        cfg.primary_action = if v == "copy" {
            PrimaryAction::Copy
        } else {
            PrimaryAction::Paste
        };
    }
    if let Some(SettingValue::String(raw)) = settings.get(SETTING_IGNORE_APPS) {
        cfg.ignore_apps = parse_ignore_apps(raw);
    }
}

impl Module for ClipboardModule {
    fn descriptor(&self) -> &ModuleDescriptor {
        &self.descriptor
    }

    fn load(&mut self, ctx: ModuleContext) -> Result<(), ModuleError> {
        let db_path = ctx.storage.data.join("clipboard.db");
        let media_dir = ctx.storage.data.join("images");
        let stage_dir = ctx.storage.cache.join("stage");
        let fav_dir = favorites_dir_from_module_data(&ctx.storage.data);
        let db = ClipboardDb::open(&db_path).map_err(ModuleError::Io)?;

        let mut guard = self.handle.state.lock().unwrap_or_else(|e| e.into_inner());
        apply_config_from_settings(&mut guard.config, &ctx.settings);
        let text_days = guard.config.text_days;
        let image_days = guard.config.image_days;
        if let Ok(expired) = db.prune_expired(now_millis(), text_days, image_days) {
            remove_files(&expired.paths);
        }
        guard.db = Some(db);
        guard.db_path = db_path;
        guard.media_dir = media_dir;
        guard.stage_dir = stage_dir;
        guard.fav_dir = fav_dir;
        guard.last_pinned_rev = 0;
        guard.last_pinned_mtime = None;
        sync_pinned_changes_into_db(&mut guard);
        Ok(())
    }

    fn unload(&mut self) {
        let mut guard = self.handle.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.thumbs.clear();
        guard.db = None;
    }

    fn settings_schema(&self) -> SettingsSchema {
        const PRIMARY_OPTIONS: &[SettingOption] = &[
            SettingOption {
                value: "paste",
                label: "粘贴到上个应用",
            },
            SettingOption {
                value: "copy",
                label: "仅复制到剪贴板",
            },
        ];
        vec![
            SettingSpec {
                key: SettingKey(Arc::from(KEY_CLIPBOARD_HOTKEY)),
                label: "剪贴板 · 全局直达热键".into(),
                description: Some("从任意应用直接打开剪贴板历史。".into()),
                kind: SettingKind::Hotkey,
                default: SettingValue::Hotkey(
                    "alt+shift+v".parse().unwrap_or_else(|_| Hotkey::default()),
                ),
                apply_policy: ApplyPolicy::Immediate,
            },
            SettingSpec {
                key: SettingKey(Arc::from("module.clipboard.primary_action")),
                label: "剪贴板 · 回车默认动作".into(),
                description: Some("按 ⇧⌘↵ 可临时使用另一个动作。".into()),
                kind: SettingKind::Enum(PRIMARY_OPTIONS),
                default: SettingValue::Enum("paste".into()),
                apply_policy: ApplyPolicy::Immediate,
            },
            SettingSpec {
                key: SettingKey(Arc::from(KEY_CLIPBOARD_IGNORE_APPS)),
                label: "剪贴板 · 忽略来源应用".into(),
                description: Some(
                    "逗号分隔的应用名或 Bundle ID，前台为这些应用时不记录剪贴板（保护密码与隐私）"
                        .into(),
                ),
                kind: SettingKind::String,
                default: SettingValue::String(DEFAULT_IGNORE_APPS.into()),
                apply_policy: ApplyPolicy::Immediate,
            },
            SettingSpec {
                key: SettingKey(Arc::from("module.clipboard.text_retention_days")),
                label: "剪贴板 · 文本保留天数".into(),
                description: Some("非收藏文本与文件记录的自动过期天数（默认 90 天）".into()),
                kind: SettingKind::Integer {
                    min: 1,
                    max: 3650,
                    step: 1,
                    unit: "天",
                },
                default: SettingValue::Integer(90),
                apply_policy: ApplyPolicy::Immediate,
            },
            SettingSpec {
                key: SettingKey(Arc::from("module.clipboard.image_retention_days")),
                label: "剪贴板 · 图片保留天数".into(),
                description: Some("非收藏图片的自动过期天数（默认 7 天，收藏后永久保留）".into()),
                kind: SettingKind::Integer {
                    min: 1,
                    max: 365,
                    step: 1,
                    unit: "天",
                },
                default: SettingValue::Integer(7),
                apply_policy: ApplyPolicy::Immediate,
            },
            SettingSpec {
                key: SettingKey(Arc::from("module.clipboard.max_items")),
                label: "剪贴板 · 最大历史条数".into(),
                description: Some("超出上限时自动清理最旧的非收藏条目".into()),
                kind: SettingKind::Integer {
                    min: 100,
                    max: 20_000,
                    step: 100,
                    unit: "条",
                },
                default: SettingValue::Integer(3000),
                apply_policy: ApplyPolicy::Immediate,
            },
        ]
    }

    fn try_apply_settings(&mut self, changes: SettingsChangeSet) -> Result<(), ModuleError> {
        let mut guard = self.handle.state.lock().unwrap_or_else(|e| e.into_inner());
        for (k, v) in changes.changes {
            let short = k.0.strip_prefix("module.clipboard.").unwrap_or(&k.0);
            match (short, v) {
                (SETTING_TEXT_DAYS, SettingValue::Integer(d)) => {
                    guard.config.text_days = d.clamp(1, 3650);
                }
                (SETTING_IMAGE_DAYS, SettingValue::Integer(d)) => {
                    guard.config.image_days = d.clamp(1, 365);
                }
                (SETTING_MAX_ITEMS, SettingValue::Integer(n)) => {
                    guard.config.max_items = n.clamp(100, 20_000) as usize;
                }
                (SETTING_PRIMARY_ACTION, SettingValue::Enum(v)) => {
                    guard.config.primary_action = if v == "copy" {
                        PrimaryAction::Copy
                    } else {
                        PrimaryAction::Paste
                    };
                }
                (SETTING_IGNORE_APPS, SettingValue::String(raw)) => {
                    guard.config.ignore_apps = parse_ignore_apps(&raw);
                }
                _ => {}
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
struct ClipResultItem {
    record: Arc<ClipRecord>,
    matched_query: Arc<str>,
}

impl LauncherModule for ClipboardModule {
    fn query_filters(&self) -> &'static [QueryFilter] {
        FILTERS
    }

    fn launcher_descriptor(&self) -> LauncherDescriptor {
        LauncherDescriptor::triggered("c", &["cb", "jtb", "剪贴板"])
    }

    fn query(&mut self, ctx: QueryContext) -> QueryFuture {
        let state = Arc::clone(&self.handle.state);
        Box::pin(async move {
            let (filter, term) = parse_query_filter(&ctx.query);
            let q_lower = term.to_lowercase();
            let db_kind = match filter {
                TypeFilter::All => None,
                TypeFilter::Text | TypeFilter::Link => Some(ClipKind::Text),
                TypeFilter::Image => Some(ClipKind::Image),
                TypeFilter::File => Some(ClipKind::File),
            };
            // 1) 优先扫描最近 600 条做拼音 + 模糊排序（空查询仅读 result_limit 条）；
            // 2) 若带关键词（或 @link）且结果尚未填满预算，自动回退 SQLite 全库 LIKE 检索，
            //    确保 600–3000+ 条长期历史与早期收藏都能被准确搜到。
            let scan_limit = if q_lower.is_empty() && filter != TypeFilter::Link {
                ctx.result_limit
            } else {
                RECENT_WINDOW_LIMIT
            };
            let tokens: Vec<String> = q_lower.split_whitespace().map(str::to_owned).collect();
            let (recent_rows, full_db_rows) = {
                let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                if guard.g4_state == ClipboardG4State::Trimmed {
                    guard.transition_g4("resume_idle", ClipboardG4State::Idle);
                }
                sync_pinned_changes_into_db(&mut guard);
                let Some(db) = guard.db.as_ref() else {
                    return Ok(QueryResponse { items: Vec::new() });
                };
                let recent = db
                    .list_recent(db_kind, scan_limit)
                    .map_err(ModuleError::Io)?;
                let need_full = !tokens.is_empty() || filter == TypeFilter::Link;
                let extra = if need_full {
                    db.search_full_db(
                        db_kind,
                        filter == TypeFilter::Link,
                        &tokens,
                        ctx.result_limit.saturating_mul(2).max(20),
                    )
                    .map_err(ModuleError::Io)?
                } else {
                    Vec::new()
                };
                (recent, extra)
            };

            let mut seen_ids = std::collections::HashSet::with_capacity(ctx.result_limit);
            let mut matched: Vec<ClipRecord> = Vec::with_capacity(ctx.result_limit);
            for r in recent_rows {
                if matched.len() >= ctx.result_limit {
                    break;
                }
                if record_matches_filter(&r, filter)
                    && record_matches_query(&r, &q_lower)
                    && seen_ids.insert(r.id.clone())
                {
                    matched.push(r);
                }
            }
            for r in full_db_rows {
                if matched.len() >= ctx.result_limit {
                    break;
                }
                if record_matches_filter(&r, filter) && seen_ids.insert(r.id.clone()) {
                    matched.push(r);
                }
            }
            let matched_query: Arc<str> = Arc::from(term.as_str());
            let items: Vec<ModuleItem> = matched
                .into_iter()
                .map(|r| {
                    ModuleItem::new(
                        ItemId(hash_str_id(&r.id)),
                        ClipResultItem {
                            record: Arc::new(r),
                            matched_query: Arc::clone(&matched_query),
                        },
                    )
                })
                .collect();
            Ok(QueryResponse { items })
        })
    }

    fn present(&self, item: &ModuleItem) -> ResultPresentation {
        let Some(clip_item) = item.downcast_ref::<ClipResultItem>() else {
            return ResultPresentation::new("(无效剪贴板条目)");
        };
        let rec = &clip_item.record;
        let matched_query = clip_item.matched_query.as_ref();
        let rel_time = format_relative_time(rec.updated_at);
        let mut badges = Vec::new();
        if let Some(alias) = rec.alias.as_deref().filter(|s| !s.is_empty()) {
            badges.push(ResultBadge {
                text: Arc::from(format!("#{alias}")),
            });
        }
        if rec.is_favorite {
            badges.push(ResultBadge {
                text: Arc::from("★ 收藏"),
            });
        }
        let with_alias_prefix = |base: String| -> Arc<str> {
            let mut parts: Vec<String> = Vec::new();
            if let Some(alias) = rec.alias.as_deref().filter(|s| !s.is_empty()) {
                parts.push(format!("#{alias}"));
            }
            if let Some(src) = rec.source_app.as_deref().filter(|s| !s.is_empty()) {
                parts.push(src.to_string());
            }
            if !base.is_empty() {
                parts.push(base);
            }
            Arc::from(parts.join(" · "))
        };

        match rec.kind {
            ClipKind::Text => {
                let is_link = url::is_http_url(&rec.content);
                let title = single_line_excerpt(&rec.content, 68);
                let mut pres = ResultPresentation::new(title.as_str());
                if !matched_query.is_empty() {
                    pres.title_highlights = matcher::highlight_ranges(matched_query, &title);
                }
                pres.glyph = Some(Arc::from(if is_link { "↗" } else { "⎘" }));
                pres.subtitle = Some(with_alias_prefix(if is_link {
                    url::extract_domain(&rec.content)
                } else {
                    format!("{} 字符", rec.content.chars().count())
                }));
                pres.badges = badges;
                pres.accessory = Some(ResultAccessory::Text(Arc::from(rel_time.as_str())));

                let lines = rec.content.lines().count().max(1);
                let excerpt: String = rec.content.chars().take(4000).collect();
                let mut metadata = vec![
                    (
                        Arc::from("类型"),
                        Arc::from(if is_link { "链接" } else { "文本" }),
                    ),
                    (
                        Arc::from("长度"),
                        Arc::from(format!(
                            "{} 字符 · {} 行",
                            rec.content.chars().count(),
                            lines
                        )),
                    ),
                    (Arc::from("时间"), Arc::from(rel_time)),
                ];
                if let Some(src) = rec.source_app.as_deref().filter(|s| !s.is_empty()) {
                    metadata.push((Arc::from("来源应用"), Arc::from(src)));
                }
                if let Some(alias) = rec.alias.as_deref().filter(|s| !s.is_empty()) {
                    metadata.push((Arc::from("别名"), Arc::from(alias)));
                }
                pres.preview = Some(ResultPreview::Text {
                    content: Arc::from(excerpt),
                    metadata,
                });
                pres
            }
            ClipKind::Image => {
                let mut pres = ResultPresentation::new(rec.content.as_str());
                if !matched_query.is_empty() {
                    pres.title_highlights = matcher::highlight_ranges(matched_query, &rec.content);
                }
                pres.glyph = Some(Arc::from("▣"));
                let dims = format!("{}×{}", rec.width.unwrap_or(0), rec.height.unwrap_or(0));
                let size_str = format_bytes(rec.file_size.unwrap_or(0));
                pres.subtitle = Some(with_alias_prefix(format!("{dims} · {size_str}")));
                pres.badges = badges;
                pres.accessory = Some(ResultAccessory::Text(Arc::from(rel_time.as_str())));

                let mut guard = self.handle.state.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(icon_p) = &rec.icon_path
                    && let Some(icon) = guard.thumbs.load_or_get(Path::new(icon_p), ICON_THUMB_SIZE)
                {
                    pres.icon = Some(ResultIcon::Raster(icon));
                }
                let preview_thumb = rec
                    .preview_path
                    .as_deref()
                    .or(rec.image_path.as_deref())
                    .and_then(|p| guard.thumbs.load_or_get(Path::new(p), PREVIEW_MAX_WIDTH));
                let preview_path = rec
                    .preview_path
                    .as_deref()
                    .or(rec.image_path.as_deref())
                    .map(PathBuf::from)
                    .unwrap_or_default();
                let mut metadata = vec![
                    (Arc::from("类型"), Arc::from("图片")),
                    (Arc::from("尺寸"), Arc::from(dims)),
                    (Arc::from("大小"), Arc::from(size_str)),
                    (Arc::from("时间"), Arc::from(rel_time)),
                ];
                if let Some(src) = rec.source_app.as_deref().filter(|s| !s.is_empty()) {
                    metadata.push((Arc::from("来源应用"), Arc::from(src)));
                }
                if let Some(alias) = rec.alias.as_deref().filter(|s| !s.is_empty()) {
                    metadata.push((Arc::from("别名"), Arc::from(alias)));
                }
                pres.preview = Some(ResultPreview::Image {
                    path: preview_path,
                    thumbnail: preview_thumb,
                    width: rec.width.unwrap_or(0),
                    height: rec.height.unwrap_or(0),
                    file_size: rec.file_size.unwrap_or(0),
                    metadata,
                });
                pres
            }
            ClipKind::File => {
                let mut pres = ResultPresentation::new(rec.content.as_str());
                if !matched_query.is_empty() {
                    pres.title_highlights = matcher::highlight_ranges(matched_query, &rec.content);
                }
                pres.glyph = Some(Arc::from("▤"));
                pres.subtitle = rec.file_paths.first().map(|p| with_alias_prefix(p.clone()));
                pres.badges = badges;
                pres.accessory = Some(ResultAccessory::Text(Arc::from(rel_time.as_str())));
                let mut metadata = vec![
                    (Arc::from("类型"), Arc::from("文件")),
                    (
                        Arc::from("数量"),
                        Arc::from(format!("{} 项", rec.file_paths.len())),
                    ),
                    (Arc::from("时间"), Arc::from(rel_time)),
                ];
                if let Some(src) = rec.source_app.as_deref().filter(|s| !s.is_empty()) {
                    metadata.push((Arc::from("来源应用"), Arc::from(src)));
                }
                if let Some(alias) = rec.alias.as_deref().filter(|s| !s.is_empty()) {
                    metadata.push((Arc::from("别名"), Arc::from(alias)));
                }
                pres.preview = Some(ResultPreview::FileList {
                    paths: rec
                        .file_paths
                        .iter()
                        .map(|s| Arc::from(s.as_str()))
                        .collect(),
                    metadata,
                });
                pres
            }
        }
    }

    fn actions(&self, item: &ModuleItem) -> Vec<ActionDescriptor> {
        let Some(clip_item) = item.downcast_ref::<ClipResultItem>() else {
            return Vec::new();
        };
        let rec = &clip_item.record;
        let primary_paste = self
            .handle
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .config
            .primary_action
            == PrimaryAction::Paste;

        let mut list = vec![
            ActionDescriptor::primary(if primary_paste {
                sakana_macos::paste::paste_action_label()
            } else {
                "复制到剪贴板"
            }),
            ActionDescriptor {
                id: ACTION_ALT_TRANSFER,
                label: if primary_paste {
                    "仅复制到剪贴板".into()
                } else {
                    sakana_macos::paste::paste_action_label().into()
                },
                shortcut: Some(Shortcut::cmd_shift(Key::Enter)),
            },
            ActionDescriptor {
                id: ACTION_TOGGLE_FAVORITE,
                label: if rec.is_favorite {
                    "取消收藏".into()
                } else {
                    "加入收藏夹".into()
                },
                shortcut: Some(Shortcut::cmd(Key::Char('p'))),
            },
            ActionDescriptor {
                id: ACTION_EDIT_ALIAS,
                label: if rec.alias.is_some() {
                    "修改 / 清除别名".into()
                } else {
                    "设置别名".into()
                },
                shortcut: Some(Shortcut::cmd(Key::Char('e'))),
            },
        ];
        if (rec.kind == ClipKind::Text && url::is_http_url(&rec.content))
            || (rec.kind == ClipKind::File && !rec.file_paths.is_empty())
        {
            list.push(ActionDescriptor {
                id: ACTION_OPEN_EXTERNAL,
                label: if rec.kind == ClipKind::File {
                    "在 Finder 中显示".into()
                } else {
                    "在浏览器中打开".into()
                },
                shortcut: Some(Shortcut::cmd(Key::Char('o'))),
            });
        }
        list.push(ActionDescriptor {
            id: ACTION_DELETE,
            label: "删除此条记录".into(),
            shortcut: Some(Shortcut::cmd(Key::Backspace)),
        });
        list
    }

    fn activate(&mut self, item: &ModuleItem, action: ActionId) -> ActivationFuture {
        let rec = item
            .downcast_ref::<ClipResultItem>()
            .map(|it| Arc::clone(&it.record));
        let state = Arc::clone(&self.handle.state);
        Box::pin(async move {
            let Some(rec) = rec else {
                return ModuleOutcome::failed(ModuleError::InvalidState("无效剪贴板条目".into()));
            };
            let (primary_paste, fav_dir) = {
                let g = state.lock().unwrap_or_else(|e| e.into_inner());
                (
                    g.config.primary_action == PrimaryAction::Paste,
                    g.fav_dir.clone(),
                )
            };

            match action {
                ActionId::PRIMARY | ACTION_ALT_TRANSFER => {
                    let should_paste = if action == ActionId::PRIMARY {
                        primary_paste
                    } else {
                        !primary_paste
                    };
                    let write_res = match rec.kind {
                        ClipKind::Text => pasteboard::write_text(&rec.content),
                        ClipKind::File => pasteboard::write_files(&rec.file_paths),
                        ClipKind::Image => match &rec.image_path {
                            Some(p) => pasteboard::write_image_png_file(Path::new(p)),
                            None => Err("图片文件已不存在".into()),
                        },
                    };
                    match write_res {
                        Ok(()) => {
                            if should_paste {
                                ModuleOutcome::close_and_paste(None)
                            } else {
                                ModuleOutcome::success(SessionDisposition::Close, None)
                            }
                        }
                        Err(e) => ModuleOutcome::failed(ModuleError::Io(e)),
                    }
                }
                ACTION_TOGGLE_FAVORITE => {
                    let next_fav = !rec.is_favorite;
                    let db_res = {
                        let g = state.lock().unwrap_or_else(|e| e.into_inner());
                        g.db.as_ref()
                            .ok_or_else(|| "数据库未就绪".to_string())
                            .and_then(|db| db.set_favorite(&rec.id, next_fav))
                    };
                    if let Err(e) = db_res {
                        return ModuleOutcome::failed(ModuleError::Io(e));
                    }
                    let sync_res = if next_fav {
                        let (kind, retained_img) = match rec.kind {
                            ClipKind::Text => (
                                if url::is_http_url(&rec.content) {
                                    FavoriteKind::Url
                                } else {
                                    FavoriteKind::Snippet
                                },
                                None,
                            ),
                            ClipKind::File => (FavoriteKind::Files, None),
                            ClipKind::Image => {
                                let copied = rec.image_path.as_deref().and_then(|src| {
                                    retain_favorite_image(&fav_dir, &rec.id, Path::new(src)).ok()
                                });
                                (
                                    FavoriteKind::Image,
                                    copied.map(|p| p.to_string_lossy().into_owned()),
                                )
                            }
                        };
                        favorites_store::upsert_pinned(
                            &fav_dir,
                            PinnedFavorite {
                                id: rec.id.clone(),
                                kind,
                                title: single_line_excerpt(&rec.content, 60),
                                content: rec.content.clone(),
                                file_paths: rec.file_paths.clone(),
                                image_path: retained_img,
                                image_width: rec.width,
                                image_height: rec.height,
                                image_size: rec.file_size,
                                alias: rec.alias.clone(),
                                pinned_at: now_unix_secs(),
                            },
                        )
                        .map_err(|e| e.to_string())
                    } else {
                        favorites_store::remove_pinned(&fav_dir, &rec.id)
                            .map(|_| ())
                            .map_err(|e| e.to_string())
                    };
                    match sync_res {
                        Ok(()) => {
                            let mut g = state.lock().unwrap_or_else(|e| e.into_inner());
                            g.last_pinned_rev = favorites_store::pinned_revision();
                            g.last_pinned_mtime = file_mtime(&pinned_path(&fav_dir));
                            ModuleOutcome::keep_open_and_refresh()
                                .with_trace_action("toggle_pin_favorite")
                        }
                        Err(e) => ModuleOutcome::failed(ModuleError::Io(e)),
                    }
                }
                ACTION_EDIT_ALIAS => ModuleOutcome::open_prompt(PromptRequest {
                    title: Arc::from("设置剪贴板别名"),
                    placeholder: Arc::from("输入检索别名（留空并回车可清除）"),
                    initial_value: rec.alias.clone().unwrap_or_default(),
                    submit_action: ACTION_EDIT_ALIAS,
                }),
                ACTION_OPEN_EXTERNAL => {
                    let res = match rec.kind {
                        ClipKind::File => rec
                            .file_paths
                            .first()
                            .ok_or_else(|| "无文件路径".to_string())
                            .and_then(|p| launch::reveal_in_finder(Path::new(p))),
                        _ => launch::open_url(&rec.content, None),
                    };
                    match res {
                        Ok(()) => ModuleOutcome::success(SessionDisposition::Close, None),
                        Err(e) => ModuleOutcome::failed(ModuleError::Io(e)),
                    }
                }
                ACTION_DELETE => {
                    let res = {
                        let g = state.lock().unwrap_or_else(|e| e.into_inner());
                        g.db.as_ref()
                            .ok_or_else(|| "数据库未就绪".to_string())
                            .and_then(|db| db.delete(&rec.id))
                    };
                    match res {
                        Ok(removed) => {
                            remove_files(&removed.paths);
                            let _ = favorites_store::remove_pinned(&fav_dir, &rec.id);
                            let mut g = state.lock().unwrap_or_else(|e| e.into_inner());
                            g.last_pinned_rev = favorites_store::pinned_revision();
                            g.last_pinned_mtime = file_mtime(&pinned_path(&fav_dir));
                            ModuleOutcome::keep_open_and_refresh()
                                .with_trace_action("delete_clip_item")
                        }
                        Err(e) => ModuleOutcome::failed(ModuleError::Io(e)),
                    }
                }
                _ => ModuleOutcome::failed(ModuleError::InvalidState("不支持的动作".into())),
            }
        })
    }

    fn submit_prompt(
        &mut self,
        item: &ModuleItem,
        action: ActionId,
        text: String,
    ) -> ActivationFuture {
        let rec = item
            .downcast_ref::<ClipResultItem>()
            .map(|it| Arc::clone(&it.record));
        let state = Arc::clone(&self.handle.state);
        Box::pin(async move {
            let Some(rec) = rec else {
                return ModuleOutcome::failed(ModuleError::InvalidState("无效剪贴板条目".into()));
            };
            if action != ACTION_EDIT_ALIAS {
                return ModuleOutcome::failed(ModuleError::InvalidState(
                    "不支持的行内输入动作".into(),
                ));
            }
            let normalized = {
                let t = text.trim();
                (!t.is_empty()).then(|| t.to_owned())
            };
            let fav_dir = {
                let g = state.lock().unwrap_or_else(|e| e.into_inner());
                let res =
                    g.db.as_ref()
                        .ok_or_else(|| "数据库未就绪".to_string())
                        .and_then(|db| db.update_alias(&rec.id, normalized.as_deref()));
                if let Err(e) = res {
                    return ModuleOutcome::failed(ModuleError::Io(e));
                }
                g.fav_dir.clone()
            };
            match favorites_store::update_pinned_alias(&fav_dir, &rec.id, normalized) {
                Ok(true) => {
                    let mut g = state.lock().unwrap_or_else(|e| e.into_inner());
                    g.last_pinned_rev = favorites_store::pinned_revision();
                    g.last_pinned_mtime = file_mtime(&pinned_path(&fav_dir));
                }
                Ok(false) => {}
                Err(e) => return ModuleOutcome::failed(ModuleError::Io(e.to_string())),
            }
            ModuleOutcome::keep_open_and_refresh()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_inline_type_filters() {
        assert_eq!(
            parse_query_filter("@link github"),
            (TypeFilter::Link, "github".into())
        );
        assert_eq!(parse_query_filter("@img"), (TypeFilter::Image, "".into()));
        assert_eq!(
            parse_query_filter("文档 @i @URL  @work"),
            (TypeFilter::Link, "文档 @work".into())
        );
        assert_eq!(
            parse_query_filter("hello @file doc"),
            (TypeFilter::File, "hello doc".into())
        );
    }

    #[test]
    fn clipboard_end_to_end_record_query_and_pin() {
        let root =
            std::env::temp_dir().join(format!("sakana-clip-mod-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mod_root = root.join("modules/clipboard");
        let storage = ModuleStorage {
            data: mod_root.join("data"),
            state: mod_root.join("state"),
            cache: mod_root.join("cache"),
        };
        std::fs::create_dir_all(&storage.data).unwrap();
        std::fs::create_dir_all(&storage.cache).unwrap();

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

        let mut module = ClipboardModule::new();
        let handle = module.handle();
        module
            .load(ModuleContext {
                module_id: ModuleId::from_static("clipboard"),
                storage,
                settings: ModuleSettings::default(),
                usage: Arc::new(NoopUsage),
                logger: Arc::new(NoopLog),
                events: Arc::new(NoopEv),
            })
            .unwrap();

        handle
            .record_capture(ClipboardCapture::Text(
                "https://github.com/cyber-fishing/sakana".into(),
            ))
            .unwrap();
        handle
            .record_capture(ClipboardCapture::Text("会议纪要：今晚发版".into()))
            .unwrap();

        // 拼音首字母搜索中文剪贴板条目
        let resp = futures::executor::block_on(module.query(QueryContext {
            query: "hyjy".into(),
            result_limit: 10,
        }))
        .unwrap();
        assert_eq!(resp.items.len(), 1);

        // @link 过滤只返回链接
        let link_resp = futures::executor::block_on(module.query(QueryContext {
            query: "@link".into(),
            result_limit: 10,
        }))
        .unwrap();
        assert_eq!(link_resp.items.len(), 1);

        // 加入收藏夹
        let outcome =
            futures::executor::block_on(module.activate(&resp.items[0], ACTION_TOGGLE_FAVORITE));
        assert!(outcome.refresh_query);
        let pinned = favorites_store::load_pinned(&root.join("favorites"));
        assert_eq!(pinned.len(), 1);

        // 行内设置别名并同步到统一收藏夹
        let reloaded = futures::executor::block_on(module.query(QueryContext {
            query: "hyjy".into(),
            result_limit: 10,
        }))
        .unwrap();
        let prompt_outcome =
            futures::executor::block_on(module.activate(&reloaded.items[0], ACTION_EDIT_ALIAS));
        let prompt = prompt_outcome.prompt.expect("应返回行内输入 PromptRequest");
        assert_eq!(prompt.submit_action, ACTION_EDIT_ALIAS);

        let submit_outcome = futures::executor::block_on(module.submit_prompt(
            &reloaded.items[0],
            ACTION_EDIT_ALIAS,
            "release-note".into(),
        ));
        assert!(submit_outcome.refresh_query);
        let by_alias = futures::executor::block_on(module.query(QueryContext {
            query: "release-note".into(),
            result_limit: 10,
        }))
        .unwrap();
        assert_eq!(by_alias.items.len(), 1);
        assert!(
            module
                .present(&by_alias.items[0])
                .badges
                .iter()
                .any(|b| b.text.as_ref() == "#release-note")
        );
        assert_eq!(
            favorites_store::load_pinned(&root.join("favorites"))[0]
                .alias
                .as_deref(),
            Some("release-note")
        );

        // 留空回车清除别名，双向清空
        let clear_outcome = futures::executor::block_on(module.submit_prompt(
            &by_alias.items[0],
            ACTION_EDIT_ALIAS,
            "   ".into(),
        ));
        assert!(clear_outcome.refresh_query);
        assert_eq!(
            favorites_store::load_pinned(&root.join("favorites"))[0].alias,
            None
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn source_app_ignore_list_stats_and_clear_non_favorites_work() {
        let root = std::env::temp_dir().join(format!("sakana-clip-stats-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mod_root = root.join("modules/clipboard");
        let storage = ModuleStorage {
            data: mod_root.join("data"),
            state: mod_root.join("state"),
            cache: mod_root.join("cache"),
        };
        std::fs::create_dir_all(&storage.data).unwrap();
        std::fs::create_dir_all(&storage.cache).unwrap();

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

        let mut module = ClipboardModule::new();
        let handle = module.handle();
        module
            .load(ModuleContext {
                module_id: ModuleId::from_static("clipboard"),
                storage,
                settings: ModuleSettings::default(),
                usage: Arc::new(NoopUsage),
                logger: Arc::new(NoopLog),
                events: Arc::new(NoopEv),
            })
            .unwrap();

        // 忽略名单校验
        let ignore = parse_ignore_apps("1Password, com.bitwarden.desktop");
        assert!(is_ignored_app(
            &process::FrontmostApp {
                name: "1Password".into(),
                bundle_id: "com.1password.1password".into(),
            },
            &ignore
        ));
        assert!(!is_ignored_app(
            &process::FrontmostApp {
                name: "Google Chrome".into(),
                bundle_id: "com.google.Chrome".into(),
            },
            &ignore
        ));

        handle
            .record_capture_with_source(
                ClipboardCapture::Text("first item".into()),
                Some("Google Chrome".into()),
            )
            .unwrap();
        handle
            .record_capture_with_source(
                ClipboardCapture::Text("pinned item".into()),
                Some("Terminal".into()),
            )
            .unwrap();

        // 按来源应用搜索命中
        let from_chrome = futures::executor::block_on(module.query(QueryContext {
            query: "chrome".into(),
            result_limit: 10,
        }))
        .unwrap();
        assert_eq!(from_chrome.items.len(), 1);
        assert!(
            module
                .present(&from_chrome.items[0])
                .subtitle
                .as_deref()
                .unwrap_or("")
                .contains("Google Chrome")
        );

        // 收藏第二条后清空非收藏历史，收藏条应保留
        let from_term = futures::executor::block_on(module.query(QueryContext {
            query: "terminal".into(),
            result_limit: 10,
        }))
        .unwrap();
        let _ = futures::executor::block_on(
            module.activate(&from_term.items[0], ACTION_TOGGLE_FAVORITE),
        );

        let before = handle.stats();
        assert_eq!(before.total_count, 2);
        assert_eq!(before.favorite_count, 1);
        assert!(before.storage_bytes > 0);

        let removed = handle.clear_non_favorites().unwrap();
        assert_eq!(removed, 1);
        let after = handle.stats();
        assert_eq!(after.total_count, 1);
        assert_eq!(after.favorite_count, 1);

        let _ = std::fs::remove_dir_all(&root);
    }
}
