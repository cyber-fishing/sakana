//! 全主流浏览器书签读取与逐源扫描诊断（主攻 Chrome 多 Profile/全渠道，兼顾 Arc / Safari /
//! Edge / Brave / Vivaldi / Opera / Dia / Comet / Firefox / Zen）。
//!
//! 设计原则：
//! - 零后台常驻 watcher，按需轻指纹刷新；
//! - Chrome 同时支持 `Bookmarks`、`AccountBookmarks` 与 `Bookmarks.bak` 兜底，自动读取 Profile 展示名；
//! - Arc 同时支持 Chromium `User Data` 与真实侧边栏 `StorableSidebar.json`；
//! - Firefox / Zen 将 `places.sqlite`（含 `-wal`/`-shm`）复制到短命临时目录只读打开，绝不锁浏览器；
//! - Safari 区分「不存在」与「缺完全磁盘访问权限 (`PermissionDenied`)」，供引导页与设置页显式提示。

use rusqlite::OpenFlags;
use sakana_util_common::url;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

const MAX_BOOKMARK_DEPTH: usize = 32;
const MAX_BOOKMARKS_PER_SOURCE: usize = 20_000;
static SQLITE_COPY_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrowserBookmark {
    pub title: String,
    pub url: String,
    pub folder_path: String,
    pub browser_name: String,
    pub browser_app: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceScanState {
    Ok,
    Empty,
    PermissionDenied,
    ParseError,
    Missing,
    Encrypted,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrowserSourceStatus {
    pub browser_name: String,
    pub profile: String,
    pub path: PathBuf,
    pub count: usize,
    pub state: SourceScanState,
}

#[derive(Clone, Copy)]
struct ChromiumBrowser {
    name: &'static str,
    app_name: &'static str,
    rel_dir: &'static str,
}

const CHROMIUM_BROWSERS: &[ChromiumBrowser] = &[
    // Chrome 全渠道（最高优先级）
    ChromiumBrowser {
        name: "Chrome",
        app_name: "Google Chrome",
        rel_dir: "Library/Application Support/Google/Chrome",
    },
    ChromiumBrowser {
        name: "Chrome Beta",
        app_name: "Google Chrome Beta",
        rel_dir: "Library/Application Support/Google/Chrome Beta",
    },
    ChromiumBrowser {
        name: "Chrome Canary",
        app_name: "Google Chrome Canary",
        rel_dir: "Library/Application Support/Google/Chrome Canary",
    },
    ChromiumBrowser {
        name: "Chrome Dev",
        app_name: "Google Chrome Dev",
        rel_dir: "Library/Application Support/Google/Chrome Dev",
    },
    ChromiumBrowser {
        name: "Chrome for Testing",
        app_name: "Google Chrome for Testing",
        rel_dir: "Library/Application Support/Google/Chrome for Testing",
    },
    ChromiumBrowser {
        name: "Chromium",
        app_name: "Chromium",
        rel_dir: "Library/Application Support/Chromium",
    },
    // Linux 跨平台开发与 CI 兜底路径
    ChromiumBrowser {
        name: "Chrome",
        app_name: "google-chrome",
        rel_dir: ".config/google-chrome",
    },
    ChromiumBrowser {
        name: "Chromium",
        app_name: "chromium",
        rel_dir: ".config/chromium",
    },
    // 其他 macOS Chromium 系浏览器
    ChromiumBrowser {
        name: "Arc",
        app_name: "Arc",
        rel_dir: "Library/Application Support/Arc/User Data",
    },
    ChromiumBrowser {
        name: "Edge",
        app_name: "Microsoft Edge",
        rel_dir: "Library/Application Support/Microsoft Edge",
    },
    ChromiumBrowser {
        name: "Brave",
        app_name: "Brave Browser",
        rel_dir: "Library/Application Support/BraveSoftware/Brave-Browser",
    },
    ChromiumBrowser {
        name: "Vivaldi",
        app_name: "Vivaldi",
        rel_dir: "Library/Application Support/Vivaldi",
    },
    ChromiumBrowser {
        name: "Opera",
        app_name: "Opera",
        rel_dir: "Library/Application Support/com.operasoftware.Opera",
    },
    ChromiumBrowser {
        name: "Dia",
        app_name: "Dia",
        rel_dir: "Library/Application Support/Dia/User Data",
    },
    ChromiumBrowser {
        name: "Comet",
        app_name: "Comet",
        rel_dir: "Library/Application Support/Comet/User Data",
    },
];

#[derive(Clone, Copy)]
struct GeckoBrowser {
    name: &'static str,
    app_name: &'static str,
    rel_dir: &'static str,
}

const GECKO_BROWSERS: &[GeckoBrowser] = &[
    GeckoBrowser {
        name: "Firefox",
        app_name: "Firefox",
        rel_dir: "Library/Application Support/Firefox/Profiles",
    },
    GeckoBrowser {
        name: "Zen",
        app_name: "Zen Browser",
        rel_dir: "Library/Application Support/zen/Profiles",
    },
];

/// 设置页单独探测已安装的浏览器。安装包不是书签文件，不能加入搜索索引或文件指纹。
pub fn installed_without_sources(
    app_roots: &[PathBuf],
    sources: &[BrowserSourceStatus],
) -> Vec<&'static str> {
    let mut seen: HashSet<&str> = sources.iter().map(|s| s.browser_name.as_str()).collect();
    let candidates = CHROMIUM_BROWSERS
        .iter()
        .filter(|b| b.rel_dir.starts_with("Library/"))
        .map(|b| (b.name, b.app_name))
        .chain(GECKO_BROWSERS.iter().map(|b| (b.name, b.app_name)))
        .chain([("Safari", "Safari")]);
    candidates
        .filter_map(|(name, app)| {
            if !seen.insert(name) {
                return None;
            }
            let bundle = format!("{app}.app");
            app_roots
                .iter()
                .any(|root| root.join(&bundle).is_dir())
                .then_some(name)
        })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SourceKind {
    ChromiumJson,
    ArcSidebarJson,
    SafariPlist,
    GeckoSqlite,
    BookmarkHtml,
    Unavailable(SourceScanState),
}

#[derive(Clone, Debug)]
struct DiscoveredSource {
    path: PathBuf,
    browser_name: String,
    browser_app: String,
    profile: String,
    kind: SourceKind,
}

fn read_chromium_profile_name(profile_dir: &Path) -> String {
    let fallback = profile_dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Default".into());
    let prefs = profile_dir.join("Preferences");
    let Ok(raw) = std::fs::read_to_string(&prefs) else {
        return fallback;
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return fallback;
    };
    val.get("profile")
        .and_then(|p| p.get("name"))
        .and_then(|n| n.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or(fallback)
}

fn denied(err: &std::io::Error) -> bool {
    err.kind() == std::io::ErrorKind::PermissionDenied
}

// macOS 对受限目录的 metadata 也可能直接返回 EPERM。让解析器报告拒绝读取，
// 避免 is_file() 将它与路径不存在合并成 false。
fn file_or_denied(path: &Path) -> bool {
    std::fs::metadata(path).map_or_else(|e| denied(&e), |m| m.is_file())
}

fn unavailable(path: &Path, browser: &str, state: SourceScanState) -> DiscoveredSource {
    DiscoveredSource {
        path: path.to_owned(),
        browser_name: browser.into(),
        browser_app: String::new(),
        profile: file_label(path),
        kind: SourceKind::Unavailable(state),
    }
}

fn file_label(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

fn collect_chromium_profile_sources(
    profile_dir: &Path,
    browser_name: &str,
    browser_app: &str,
    profile_name: Option<&str>,
    is_source: fn(&Path) -> bool,
    out: &mut Vec<DiscoveredSource>,
) {
    let mut profile = profile_name.map(str::to_string);
    let mut add = |path, suffix: &str, kind| {
        let name = profile.get_or_insert_with(|| read_chromium_profile_name(profile_dir));
        out.push(DiscoveredSource {
            path,
            browser_name: browser_name.to_owned(),
            browser_app: browser_app.to_owned(),
            profile: format!("{name}{suffix}"),
            kind,
        });
    };
    let mut found_primary = false;
    for (fname, label) in [("Bookmarks", ""), ("AccountBookmarks", " (账户)")] {
        let path = profile_dir.join(fname);
        if is_source(&path) {
            add(path, label, SourceKind::ChromiumJson);
            found_primary = true;
        }
        // 只识别加密来源，不读取内容。用户可用浏览器导出的 HTML。
        if let Some(encrypted) = ["2", ""]
            .into_iter()
            .map(|version| profile_dir.join(format!("Encrypted{fname}{version}")))
            .find(|p| p.is_file())
        {
            add(
                encrypted,
                label,
                SourceKind::Unavailable(SourceScanState::Encrypted),
            );
            found_primary = true;
        }
    }
    if !found_primary {
        for (filename, suffix) in [
            ("Bookmarks.bak", " (备份)"),
            ("AccountBookmarks.bak", " (账户备份)"),
        ] {
            let backup = profile_dir.join(filename);
            if backup.is_file() {
                add(backup, suffix, SourceKind::ChromiumJson);
            }
        }
    }
}

/// Chrome 的 Local State 即使在尚无书签文件时也能列出已知配置。
/// 只接受当前目录下单个文件夹名，不跟随配置内的绝对路径或上级路径。
fn chrome_profiles(root: &Path) -> BTreeMap<PathBuf, Option<String>> {
    let mut profiles = BTreeMap::new();
    let Some(state) = std::fs::read(root.join("Local State"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
    else {
        return profiles;
    };
    if let Some(cache) = state
        .pointer("/profile/info_cache")
        .and_then(|v| v.as_object())
    {
        for (dir, info) in cache {
            if Path::new(dir)
                .file_name()
                .is_none_or(|name| name != dir.as_str())
            {
                continue;
            }
            let name = info
                .get("name")
                .and_then(|n| n.as_str())
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .map(str::to_owned);
            profiles.insert(root.join(dir), name);
        }
    }
    profiles
}

fn collect_chromium_root(root: &Path, browser: &ChromiumBrowser, out: &mut Vec<DiscoveredSource>) {
    collect_chromium_entries(root, browser, std::fs::read_dir(root), out);
}

fn collect_chromium_entries(
    root: &Path,
    browser: &ChromiumBrowser,
    entries: std::io::Result<std::fs::ReadDir>,
    out: &mut Vec<DiscoveredSource>,
) {
    if matches!(&entries, Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
        return;
    }
    let before = out.len();
    let mut profiles = chrome_profiles(root);
    match entries {
        Ok(entries) => {
            collect_chromium_profile_sources(
                root,
                browser.name,
                browser.app_name,
                None,
                file_or_denied,
                out,
            );
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    profiles.entry(path).or_default();
                }
            }
        }
        Err(e) => {
            // 目录无法列举时，仍可能有权读取已知路径。只报告实际可读的文件，
            // 避免将受限父目录下每个猜测的 Profile 都列为权限错误。
            for dir in ["Default", "Profile 1", "Profile 2", "Profile 3"] {
                profiles.entry(root.join(dir)).or_default();
            }
            for (dir, name) in profiles {
                collect_chromium_profile_sources(
                    &dir,
                    browser.name,
                    browser.app_name,
                    name.as_deref(),
                    Path::is_file,
                    out,
                );
            }
            if out.len() == before {
                let state = if denied(&e) {
                    SourceScanState::PermissionDenied
                } else {
                    SourceScanState::ParseError
                };
                out.push(unavailable(root, browser.name, state));
            }
            return;
        }
    }
    for (dir, name) in profiles {
        let start = out.len();
        collect_chromium_profile_sources(
            &dir,
            browser.name,
            browser.app_name,
            name.as_deref(),
            file_or_denied,
            out,
        );
        let folder = file_label(&dir);
        if out.len() == start
            && (name.is_some() || folder == "Default" || folder.starts_with("Profile "))
        {
            let mut missing = unavailable(&dir, browser.name, SourceScanState::Missing);
            missing.profile = name.unwrap_or_else(|| read_chromium_profile_name(&dir));
            out.push(missing);
        }
    }
    if out.len() == before
        && browser.name.starts_with("Chrome")
        && !root.ends_with("User Data")
        && !root.join("User Data").is_dir()
    {
        out.push(unavailable(root, browser.name, SourceScanState::Missing));
    }
}

fn collect_extra_file(path: &Path, out: &mut Vec<DiscoveredSource>) {
    let name = file_label(path);
    let extension = path
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    let (browser_name, browser_app, kind) = match extension.as_str() {
        "htm" | "html" => ("导出书签", "", SourceKind::BookmarkHtml),
        "plist" => ("Safari", "Safari", SourceKind::SafariPlist),
        "sqlite" => ("Firefox", "", SourceKind::GeckoSqlite),
        _ if name == "StorableSidebar.json" => ("Arc", "Arc", SourceKind::ArcSidebarJson),
        _ if name.starts_with("Encrypted") && name.contains("Bookmarks") => (
            "Chrome",
            "",
            SourceKind::Unavailable(SourceScanState::Encrypted),
        ),
        _ => ("Chrome", "Google Chrome", SourceKind::ChromiumJson),
    };
    out.push(DiscoveredSource {
        path: path.to_owned(),
        browser_name: browser_name.into(),
        browser_app: browser_app.into(),
        profile: if kind == SourceKind::BookmarkHtml {
            name
        } else {
            path.parent().map(file_label).unwrap_or(name)
        },
        kind,
    });
}

fn collect_extra_dir(dir: &Path, out: &mut Vec<DiscoveredSource>) {
    collect_chromium_profile_sources(dir, "Chrome", "Google Chrome", None, file_or_denied, out);
    for name in ["Bookmarks.plist", "places.sqlite", "StorableSidebar.json"] {
        let path = dir.join(name);
        if file_or_denied(&path) {
            collect_extra_file(&path, out);
        }
    }
}

fn discover_sources(home: &Path, extra_dirs: &[PathBuf]) -> Vec<DiscoveredSource> {
    let mut out = Vec::new();
    let mut seen_paths = HashSet::new();

    for browser in CHROMIUM_BROWSERS {
        let user_data = home.join(browser.rel_dir);
        // 默认 macOS 目录直接包含各配置。也兼容迁移后还保留 User Data 的目录。
        if browser.name.starts_with("Chrome") && user_data.join("User Data").is_dir() {
            collect_chromium_root(&user_data.join("User Data"), browser, &mut out);
        }
        collect_chromium_root(&user_data, browser, &mut out);
    }

    // Arc 真实侧边栏收藏 / 固定标签（StorableSidebar.json）
    let arc_sidebar = home.join("Library/Application Support/Arc/StorableSidebar.json");
    if file_or_denied(&arc_sidebar) {
        out.push(DiscoveredSource {
            path: arc_sidebar,
            browser_name: "Arc".into(),
            browser_app: "Arc".into(),
            profile: "Sidebar".into(),
            kind: SourceKind::ArcSidebarJson,
        });
    }

    // Firefox / Zen（places.sqlite）
    for gecko in GECKO_BROWSERS {
        let profiles_root = home.join(gecko.rel_dir);
        match std::fs::read_dir(&profiles_root) {
            Err(e) if denied(&e) => out.push(unavailable(
                &profiles_root,
                gecko.name,
                SourceScanState::PermissionDenied,
            )),
            Err(_) => {}
            Ok(entries) => {
                let mut dirs: Vec<PathBuf> = entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.is_dir())
                    .collect();
                dirs.sort();
                for p in dirs {
                    let db = p.join("places.sqlite");
                    if file_or_denied(&db) {
                        let profile = p
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| "default".into());
                        out.push(DiscoveredSource {
                            path: db,
                            browser_name: gecko.name.to_owned(),
                            browser_app: gecko.app_name.to_owned(),
                            profile,
                            kind: SourceKind::GeckoSqlite,
                        });
                    }
                }
            }
        }
    }

    // Safari Bookmarks.plist（注意未授完全磁盘访问权限时 exists()/is_file() 仍可能为 true 或 EPERM）
    let safari_dir = home.join("Library/Safari");
    let safari = safari_dir.join("Bookmarks.plist");
    if file_or_denied(&safari)
        || matches!(std::fs::read_dir(&safari_dir), Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied)
    {
        out.push(DiscoveredSource {
            path: safari,
            browser_name: "Safari".into(),
            browser_app: "Safari".into(),
            profile: "Default".into(),
            kind: SourceKind::SafariPlist,
        });
    }

    // 用户手动追加的额外浏览器目录或直接书签文件
    for extra in extra_dirs {
        match std::fs::metadata(extra) {
            Ok(meta) if meta.is_file() => collect_extra_file(extra, &mut out),
            Ok(meta) if meta.is_dir() => {
                let before = out.len();
                match std::fs::read_dir(extra) {
                    Ok(entries) => {
                        collect_extra_dir(extra, &mut out);
                        let mut dirs: Vec<_> = entries
                            .flatten()
                            .map(|e| e.path())
                            .filter(|p| p.is_dir())
                            .collect();
                        dirs.sort();
                        for dir in dirs {
                            collect_extra_dir(&dir, &mut out);
                        }
                    }
                    Err(e) if denied(&e) => out.push(unavailable(
                        extra,
                        "自选目录",
                        SourceScanState::PermissionDenied,
                    )),
                    Err(_) => {}
                }
                if out.len() == before {
                    out.push(unavailable(extra, "自选目录", SourceScanState::Missing));
                }
            }
            Err(e) if denied(&e) => out.push(unavailable(
                extra,
                "自选来源",
                SourceScanState::PermissionDenied,
            )),
            _ => out.push(unavailable(extra, "自选来源", SourceScanState::Missing)),
        }
    }

    out.retain(|s| seen_paths.insert(s.path.clone()));
    out
}

pub type SourceFingerprint = Vec<(PathBuf, Option<SystemTime>)>;

pub fn fingerprint(paths: &[PathBuf]) -> SourceFingerprint {
    paths
        .iter()
        .map(|p| {
            let mtime = std::fs::metadata(p).ok().and_then(|m| m.modified().ok());
            (p.clone(), mtime)
        })
        .collect()
}

/// 扫描全部浏览器书签并返回：(去重后书签列表, 文件指纹, 逐源诊断报告)。
pub fn load_all_bookmarks(
    home: &Path,
    extra_dirs: &[PathBuf],
) -> (
    Vec<BrowserBookmark>,
    SourceFingerprint,
    Vec<BrowserSourceStatus>,
) {
    let sources = discover_sources(home, extra_dirs);
    let paths: Vec<PathBuf> = sources.iter().map(|s| s.path.clone()).collect();
    let fp = fingerprint(&paths);
    let mut bookmarks = Vec::new();
    let mut statuses = Vec::with_capacity(sources.len());
    let mut global_seen: HashSet<(String, String)> = HashSet::new();

    for src in sources {
        let mut local = Vec::new();
        let state = match src.kind {
            SourceKind::Unavailable(status) => status,
            SourceKind::BookmarkHtml => parse_html_export(&src.path, &mut local),
            SourceKind::ChromiumJson => {
                parse_chromium_json(&src.path, &src.browser_name, &src.browser_app, &mut local)
            }
            SourceKind::ArcSidebarJson => {
                parse_arc_sidebar(&src.path, &src.browser_name, &src.browser_app, &mut local)
            }
            SourceKind::SafariPlist => {
                parse_safari_plist(&src.path, &src.browser_name, &src.browser_app, &mut local)
            }
            SourceKind::GeckoSqlite => {
                parse_gecko_sqlite(&src.path, &src.browser_name, &src.browser_app, &mut local)
            }
        };
        let raw_count = local.len();
        for bm in local {
            let dedup_key = (bm.browser_name.clone(), bm.url.clone());
            if global_seen.insert(dedup_key) {
                bookmarks.push(bm);
            }
        }
        let final_state = match state {
            SourceScanState::Ok if raw_count == 0 => SourceScanState::Empty,
            other => other,
        };
        statuses.push(BrowserSourceStatus {
            browser_name: src.browser_name,
            profile: src.profile,
            path: src.path,
            count: raw_count,
            state: final_state,
        });
    }
    (bookmarks, fp, statuses)
}

/// 只接受用户指定的 Netscape 格式书签导出文件，仅读取文件夹和 HTTP(S) 链接。
fn parse_html_export(path: &Path, out: &mut Vec<BrowserBookmark>) -> SourceScanState {
    use quick_xml::{Reader, escape::unescape, events::Event};
    let raw = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if denied(&e) => return SourceScanState::PermissionDenied,
        Err(_) => return SourceScanState::ParseError,
    };
    let mut reader = Reader::from_str(&raw);
    // HTML 导出的 DT 和 P 通常都没有结束标签。
    reader.config_mut().check_end_names = false;
    reader.config_mut().allow_unmatched_ends = true;
    let mut folders = Vec::new();
    let mut pending = None;
    let mut saw_list = false;
    let mut entries = Vec::new();
    loop {
        match reader.read_event() {
            Ok(Event::Start(tag)) if tag.name().0.eq_ignore_ascii_case("dl") => {
                if folders.len() >= MAX_BOOKMARK_DEPTH {
                    return SourceScanState::ParseError;
                }
                saw_list = true;
                folders.push(pending.take().unwrap_or_default());
            }
            Ok(Event::End(tag)) if tag.name().0.eq_ignore_ascii_case("dl") => {
                folders.pop();
            }
            Ok(Event::Start(tag))
                if tag.name().0.eq_ignore_ascii_case("h3")
                    || tag.name().0.eq_ignore_ascii_case("a") && !folders.is_empty() =>
            {
                let Ok(text) = reader.read_text(tag.name()) else {
                    return SourceScanState::ParseError;
                };
                let title = unescape(text.trim())
                    .unwrap_or_else(|_| text.trim().into())
                    .into_owned();
                if tag.name().0.eq_ignore_ascii_case("h3") {
                    pending = Some(title);
                    continue;
                }
                let Some(attr) = tag
                    .html_attributes()
                    .flatten()
                    .find(|a| a.key.0.eq_ignore_ascii_case("href"))
                else {
                    continue;
                };
                let href = unescape(attr.value.trim()).unwrap_or_else(|_| attr.value.trim().into());
                if !url::is_http_url(&href) {
                    continue;
                }
                entries.push(BrowserBookmark {
                    title: if title.is_empty() {
                        href.to_string()
                    } else {
                        title
                    },
                    url: href.into_owned(),
                    folder_path: folders
                        .iter()
                        .filter(|s| !s.is_empty())
                        .map(String::as_str)
                        .collect::<Vec<_>>()
                        .join(" / "),
                    browser_name: "导出书签".into(),
                    browser_app: String::new(),
                });
                if entries.len() == MAX_BOOKMARKS_PER_SOURCE {
                    break;
                }
            }
            Ok(Event::Eof) if saw_list => break,
            Ok(Event::Eof) | Err(_) => return SourceScanState::ParseError,
            _ => {}
        }
    }
    out.extend(entries);
    SourceScanState::Ok
}

pub fn parse_chromium_json(
    path: &Path,
    browser_name: &str,
    browser_app: &str,
    out: &mut Vec<BrowserBookmark>,
) -> SourceScanState {
    let raw = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            return SourceScanState::PermissionDenied;
        }
        Err(_) => return SourceScanState::ParseError,
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return SourceScanState::ParseError;
    };
    let Some(roots) = val.get("roots").and_then(|r| r.as_object()) else {
        return SourceScanState::ParseError;
    };
    let mut folders = Vec::new();
    for node in roots.values() {
        walk_chromium_node(node, browser_name, browser_app, &mut folders, out, 0);
    }
    SourceScanState::Ok
}

fn walk_chromium_node(
    node: &serde_json::Value,
    browser_name: &str,
    browser_app: &str,
    folders: &mut Vec<String>,
    out: &mut Vec<BrowserBookmark>,
    depth: usize,
) {
    if depth >= MAX_BOOKMARK_DEPTH || out.len() >= MAX_BOOKMARKS_PER_SOURCE {
        return;
    }
    let kind = node.get("type").and_then(|v| v.as_str()).unwrap_or("");
    if kind == "url" {
        if let Some(raw_url) = node.get("url").and_then(|v| v.as_str())
            && url::is_http_url(raw_url)
        {
            let trimmed_url = raw_url.trim();
            let name = node
                .get("name")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(trimmed_url);
            out.push(BrowserBookmark {
                title: name.to_string(),
                url: trimmed_url.to_string(),
                folder_path: folders.join(" / "),
                browser_name: browser_name.to_owned(),
                browser_app: browser_app.to_owned(),
            });
        }
        return;
    }
    let pushed = if depth >= 1 {
        node.get("name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|n| {
                folders.push(n.to_string());
                true
            })
            .unwrap_or(false)
    } else {
        false
    };
    if let Some(children) = node.get("children").and_then(|v| v.as_array()) {
        for child in children {
            if out.len() >= MAX_BOOKMARKS_PER_SOURCE {
                break;
            }
            walk_chromium_node(child, browser_name, browser_app, folders, out, depth + 1);
        }
    }
    if pushed {
        folders.pop();
    }
}

/// 解析 Arc `StorableSidebar.json` 中的侧边栏固定/收藏条目（递归提取 `data.tab.savedURL`）。
pub fn parse_arc_sidebar(
    path: &Path,
    browser_name: &str,
    browser_app: &str,
    out: &mut Vec<BrowserBookmark>,
) -> SourceScanState {
    let raw = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            return SourceScanState::PermissionDenied;
        }
        Err(_) => return SourceScanState::ParseError,
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return SourceScanState::ParseError;
    };
    walk_arc_sidebar_value(&val, browser_name, browser_app, out, 0);
    SourceScanState::Ok
}

fn walk_arc_sidebar_value(
    val: &serde_json::Value,
    browser_name: &str,
    browser_app: &str,
    out: &mut Vec<BrowserBookmark>,
    depth: usize,
) {
    if depth >= MAX_BOOKMARK_DEPTH || out.len() >= MAX_BOOKMARKS_PER_SOURCE {
        return;
    }
    match val {
        serde_json::Value::Object(map) => {
            if let Some(tab) = map
                .get("data")
                .and_then(|d| d.get("tab"))
                .and_then(|t| t.as_object())
                && let Some(raw_url) = tab.get("savedURL").and_then(|u| u.as_str())
                && url::is_http_url(raw_url)
            {
                let trimmed_url = raw_url.trim();
                let title = map
                    .get("title")
                    .and_then(|t| t.as_str())
                    .or_else(|| tab.get("savedTitle").and_then(|t| t.as_str()))
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(trimmed_url);
                out.push(BrowserBookmark {
                    title: title.to_string(),
                    url: trimmed_url.to_string(),
                    folder_path: "Sidebar".into(),
                    browser_name: browser_name.to_owned(),
                    browser_app: browser_app.to_owned(),
                });
            }
            for child in map.values() {
                if out.len() >= MAX_BOOKMARKS_PER_SOURCE {
                    break;
                }
                walk_arc_sidebar_value(child, browser_name, browser_app, out, depth + 1);
            }
        }
        serde_json::Value::Array(arr) => {
            for item in arr {
                if out.len() >= MAX_BOOKMARKS_PER_SOURCE {
                    break;
                }
                walk_arc_sidebar_value(item, browser_name, browser_app, out, depth + 1);
            }
        }
        _ => {}
    }
}

pub fn parse_safari_plist(
    path: &Path,
    browser_name: &str,
    browser_app: &str,
    out: &mut Vec<BrowserBookmark>,
) -> SourceScanState {
    if let Err(e) = std::fs::File::open(path) {
        return if e.kind() == std::io::ErrorKind::PermissionDenied {
            SourceScanState::PermissionDenied
        } else {
            SourceScanState::ParseError
        };
    }
    let Ok(val) = plist::Value::from_file(path) else {
        return SourceScanState::ParseError;
    };
    let mut folders = Vec::new();
    walk_safari_node(&val, browser_name, browser_app, &mut folders, out, 0);
    SourceScanState::Ok
}

fn walk_safari_node(
    node: &plist::Value,
    browser_name: &str,
    browser_app: &str,
    folders: &mut Vec<String>,
    out: &mut Vec<BrowserBookmark>,
    depth: usize,
) {
    if depth >= MAX_BOOKMARK_DEPTH || out.len() >= MAX_BOOKMARKS_PER_SOURCE {
        return;
    }
    let Some(dict) = node.as_dictionary() else {
        return;
    };
    let kind = dict
        .get("WebBookmarkType")
        .and_then(plist::Value::as_string)
        .unwrap_or("");
    if kind == "WebBookmarkTypeLeaf" {
        let raw_url = dict
            .get("URLString")
            .and_then(plist::Value::as_string)
            .unwrap_or("")
            .trim();
        let title = dict
            .get("URIDictionary")
            .and_then(plist::Value::as_dictionary)
            .and_then(|u| u.get("title"))
            .and_then(plist::Value::as_string)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(raw_url);
        if url::is_http_url(raw_url) {
            out.push(BrowserBookmark {
                title: title.to_string(),
                url: raw_url.to_string(),
                folder_path: folders.join(" / "),
                browser_name: browser_name.to_owned(),
                browser_app: browser_app.to_owned(),
            });
        }
        return;
    }
    let pushed = dict
        .get("Title")
        .and_then(plist::Value::as_string)
        .map(str::trim)
        .filter(|t| {
            !t.is_empty()
                && !matches!(
                    *t,
                    "BookmarksBar" | "BookmarksMenu" | "com.apple.ReadingList"
                )
        })
        .map(|t| {
            folders.push(t.to_string());
            true
        })
        .unwrap_or(false);
    if let Some(children) = dict.get("Children").and_then(plist::Value::as_array) {
        for child in children {
            if out.len() >= MAX_BOOKMARKS_PER_SOURCE {
                break;
            }
            walk_safari_node(child, browser_name, browser_app, folders, out, depth + 1);
        }
    }
    if pushed {
        folders.pop();
    }
}

/// 读取 Firefox / Zen `places.sqlite` 书签：复制到临时目录后以 `SQLITE_OPEN_READ_ONLY` 打开，
/// 避免与正在运行的浏览器产生 SQLite 锁竞争，读取后立刻删除临时副本。
pub fn parse_gecko_sqlite(
    path: &Path,
    browser_name: &str,
    browser_app: &str,
    out: &mut Vec<BrowserBookmark>,
) -> SourceScanState {
    if let Err(e) = std::fs::File::open(path) {
        return if e.kind() == std::io::ErrorKind::PermissionDenied {
            SourceScanState::PermissionDenied
        } else {
            SourceScanState::ParseError
        };
    }
    let seq = SQLITE_COPY_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_dir =
        std::env::temp_dir().join(format!("sakana-gecko-bm-{}-{seq}", std::process::id()));
    if std::fs::create_dir_all(&tmp_dir).is_err() {
        return SourceScanState::ParseError;
    }
    let tmp_db = tmp_dir.join("places.sqlite");
    let state = (|| -> SourceScanState {
        if std::fs::copy(path, &tmp_db).is_err() {
            return SourceScanState::ParseError;
        }
        for suffix in ["-wal", "-shm"] {
            let sidecar = PathBuf::from(format!("{}{suffix}", path.display()));
            if sidecar.is_file() {
                let _ = std::fs::copy(&sidecar, tmp_dir.join(format!("places.sqlite{suffix}")));
            }
        }
        let Ok(conn) =
            rusqlite::Connection::open_with_flags(&tmp_db, OpenFlags::SQLITE_OPEN_READ_ONLY)
        else {
            return SourceScanState::ParseError;
        };
        let query_with_folder = "SELECT COALESCE(NULLIF(TRIM(b.title), ''), p.title, p.url), p.url, COALESCE(TRIM(parent.title), '')
             FROM moz_bookmarks b
             JOIN moz_places p ON b.fk = p.id
             LEFT JOIN moz_bookmarks parent ON b.parent = parent.id
             WHERE b.type = 1 AND p.url IS NOT NULL
             LIMIT ?1";
        let query_plain = "SELECT COALESCE(NULLIF(TRIM(b.title), ''), p.title, p.url), p.url, ''
             FROM moz_bookmarks b
             JOIN moz_places p ON b.fk = p.id
             WHERE b.type = 1 AND p.url IS NOT NULL
             LIMIT ?1";
        let Ok(mut stmt) = conn
            .prepare(query_with_folder)
            .or_else(|_| conn.prepare(query_plain))
        else {
            return SourceScanState::ParseError;
        };
        let Ok(rows) = stmt.query_map([MAX_BOOKMARKS_PER_SOURCE as i64], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        }) else {
            return SourceScanState::ParseError;
        };
        for row in rows.flatten() {
            let (title, raw_url, folder) = row;
            if url::is_http_url(&raw_url) {
                let trimmed = raw_url.trim();
                let clean_title = title.trim();
                let folder_path = match folder.as_str() {
                    "" | "menu" | "toolbar" | "unfiled" | "mobile" => String::new(),
                    other => other.to_string(),
                };
                out.push(BrowserBookmark {
                    title: if clean_title.is_empty() {
                        trimmed.to_string()
                    } else {
                        clean_title.to_string()
                    },
                    url: trimmed.to_string(),
                    folder_path,
                    browser_name: browser_name.to_owned(),
                    browser_app: browser_app.to_owned(),
                });
            }
        }
        SourceScanState::Ok
    })();
    let _ = std::fs::remove_dir_all(&tmp_dir);
    state
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_chrome_multi_profile_arc_sidebar_gecko_and_safari() {
        let dir = std::env::temp_dir().join(format!("sakana-bm-all-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);

        // 1. Chrome Default (Bookmarks + AccountBookmarks + Preferences profile name)
        let chrome_def = dir.join("Library/Application Support/Google/Chrome/Default");
        std::fs::create_dir_all(&chrome_def).unwrap();
        std::fs::write(
            chrome_def.join("Preferences"),
            r#"{"profile":{"name":"工作配置"}}"#,
        )
        .unwrap();
        std::fs::write(
            chrome_def.join("Bookmarks"),
            r#"{"roots":{"bookmark_bar":{"type":"folder","children":[
                {"type":"url","name":"Rust 官网","url":"https://www.rust-lang.org"}
            ]}}}"#,
        )
        .unwrap();
        std::fs::write(
            chrome_def.join("AccountBookmarks"),
            r#"{"roots":{"account_bookmark_bar":{"type":"folder","children":[
                {"type":"url","name":"Rust 官网","url":"https://www.rust-lang.org"},
                {"type":"url","name":"Chrome Sync","url":"HTTPS://github.com/cyber-fishing"}
            ]}}}"#,
        )
        .unwrap();

        // 2. Chrome Profile 1 fallback to Bookmarks.bak
        let chrome_p1 = dir.join("Library/Application Support/Google/Chrome/Profile 1");
        std::fs::create_dir_all(&chrome_p1).unwrap();
        std::fs::write(
            chrome_p1.join("Bookmarks.bak"),
            r#"{"roots":{"other":{"type":"folder","children":[
                {"type":"url","name":"Backup Link","url":"https://docs.rs"}
            ]}}}"#,
        )
        .unwrap();

        // 3. Arc StorableSidebar.json
        let arc_dir = dir.join("Library/Application Support/Arc");
        std::fs::create_dir_all(&arc_dir).unwrap();
        std::fs::write(
            arc_dir.join("StorableSidebar.json"),
            r#"{"sidebar":{"containers":[{"items":[
                "id-1",
                {"title":"Arc Pinned","data":{"tab":{"savedURL":"https://arc.net","savedTitle":"Arc Browser"}}}
            ]}]}}"#,
        )
        .unwrap();

        // 4. Firefox places.sqlite
        let ff_dir = dir.join("Library/Application Support/Firefox/Profiles/abc.default-release");
        std::fs::create_dir_all(&ff_dir).unwrap();
        {
            let db_path = ff_dir.join("places.sqlite");
            let conn = rusqlite::Connection::open_with_flags(
                &db_path,
                OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
            )
            .unwrap();
            conn.execute_batch(
                "CREATE TABLE moz_places(id INTEGER PRIMARY KEY, url TEXT, title TEXT);
                 CREATE TABLE moz_bookmarks(id INTEGER PRIMARY KEY, type INTEGER, fk INTEGER, parent INTEGER, title TEXT);
                 INSERT INTO moz_places VALUES (1, 'https://mozilla.org', 'Mozilla');
                 INSERT INTO moz_bookmarks VALUES (10, 2, NULL, 1, '前端参考');
                 INSERT INTO moz_bookmarks VALUES (1, 1, 1, 10, 'MDN 首页');",
            )
            .unwrap();
        }

        // 5. Safari Bookmarks.plist
        let safari_dir = dir.join("Library/Safari");
        std::fs::create_dir_all(&safari_dir).unwrap();
        std::fs::write(
            safari_dir.join("Bookmarks.plist"),
            r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
  <key>Children</key><array><dict>
    <key>WebBookmarkType</key><string>WebBookmarkTypeLeaf</string>
    <key>URLString</key><string>https://github.com/cyber-fishing/sakana</string>
    <key>URIDictionary</key><dict><key>title</key><string>Sakana Repo</string></dict>
  </dict></array>
</dict></plist>"#,
        )
        .unwrap();

        let (bookmarks, _fp, statuses) = load_all_bookmarks(&dir, &[]);
        assert!(
            bookmarks
                .iter()
                .any(|b| b.title == "Rust 官网" && b.browser_name == "Chrome")
        );
        assert!(
            bookmarks
                .iter()
                .any(|b| b.title == "Chrome Sync" && b.browser_name == "Chrome")
        );
        assert!(
            bookmarks
                .iter()
                .any(|b| b.title == "Backup Link" && b.browser_name == "Chrome")
        );
        assert!(
            bookmarks
                .iter()
                .any(|b| b.title == "Arc Pinned" && b.browser_name == "Arc")
        );
        assert!(bookmarks.iter().any(|b| b.title == "MDN 首页"
            && b.browser_name == "Firefox"
            && b.folder_path == "前端参考"));
        assert!(
            bookmarks
                .iter()
                .any(|b| b.title == "Sakana Repo" && b.browser_name == "Safari")
        );
        // Chrome 同一 URL 跨 Bookmarks / AccountBookmarks 应去重
        assert_eq!(
            bookmarks
                .iter()
                .filter(|b| b.url == "https://www.rust-lang.org")
                .count(),
            1
        );
        assert!(
            statuses
                .iter()
                .any(|s| s.browser_name == "Chrome" && s.profile == "工作配置")
        );
        assert!(
            statuses
                .iter()
                .any(|s| s.browser_name == "Arc" && s.count == 1)
        );
        assert!(
            statuses
                .iter()
                .any(|s| s.browser_name == "Firefox" && s.count == 1)
        );
        assert!(
            statuses
                .iter()
                .any(|s| s.browser_name == "Safari" && s.count == 1)
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unreadable_profile_listing_still_probes_known_files_but_never_invents_profiles() {
        let root =
            std::env::temp_dir().join(format!("sakana-chrome-direct-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let scan = || {
            let mut out = Vec::new();
            collect_chromium_entries(
                &root,
                &CHROMIUM_BROWSERS[0],
                Err(std::io::ErrorKind::PermissionDenied.into()),
                &mut out,
            );
            out
        };
        let denied_sources = scan();
        assert_eq!(denied_sources.len(), 1);
        assert_eq!(
            denied_sources[0].kind,
            SourceKind::Unavailable(SourceScanState::PermissionDenied)
        );
        for dir in [
            "Default",
            "Profile 1",
            "Profile 2",
            "Profile 3",
            "Profile 9",
        ] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
            std::fs::write(root.join(dir).join("AccountBookmarks"), r#"{"roots":{}}"#).unwrap();
        }
        std::fs::write(
            root.join("Local State"),
            r#"{"profile":{"info_cache":{"Profile 9":{"name":"工作"}}}}"#,
        )
        .unwrap();
        std::fs::write(root.join("Default/Bookmarks"), r#"{"roots":{}}"#).unwrap();
        let sources = scan();
        assert_eq!(sources.len(), 6);
        assert!(
            sources
                .iter()
                .all(|src| src.kind == SourceKind::ChromiumJson)
        );
        assert!(sources.iter().any(|src| src.profile.starts_with("工作")));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn chrome_local_state_reports_missing_profiles_and_nested_account_sources() {
        let home =
            std::env::temp_dir().join(format!("sakana-chrome-profiles-{}", std::process::id()));
        let root = home.join("Library/Application Support/Google/Chrome");
        std::fs::create_dir_all(root.join("Default")).unwrap();
        std::fs::write(
            root.join("Local State"),
            r#"{"profile":{"info_cache":{
            "Default":{"name":"私人"},"Profile 7":{"name":"工作"},"../outside":{"name":"忽略"}
        }}}"#,
        )
        .unwrap();
        let (_, _, statuses) = load_all_bookmarks(&home, &[]);
        assert_eq!(statuses.len(), 2);
        assert_eq!(statuses[0].profile, "私人");
        assert_eq!(statuses[1].profile, "工作");
        assert!(
            statuses
                .iter()
                .all(|s| s.browser_name == "Chrome" && s.state == SourceScanState::Missing)
        );

        let p = root.join("User Data/Profile 2");
        std::fs::create_dir_all(&p).unwrap();
        std::fs::write(
            p.join("AccountBookmarks"),
            r#"{"roots":{"other":{"children":[
            {"type":"url","name":"Docs","url":"https://docs.rs/"}
        ]}}}"#,
        )
        .unwrap();
        let (items, _, statuses) = load_all_bookmarks(&home, &[]);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].browser_name, "Chrome");
        assert!(
            statuses
                .iter()
                .any(|s| s.count == 1 && s.profile.contains("Profile 2"))
        );
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn html_exports_preserve_folder_names_and_use_only_web_links() {
        let dir = std::env::temp_dir().join(format!("sakana-bm-html-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let html = dir.join("工作 书签.html");
        std::fs::write(
            &html,
            r#"<!DOCTYPE NETSCAPE-Bookmark-file-1>
            <META HTTP-EQUIV="Content-Type" CONTENT="text/html; charset=UTF-8">
            <TITLE>Bookmarks</TITLE>
            <H1>Bookmarks</H1>
            <DL><p>
                <DT><H3 ADD_DATE="100">开发 &amp; 设计</H3>
                <DL><p>
                    <DT><A HREF="https://example.com/?a=1&amp;b=2" ADD_DATE="101">Rust &amp; Web</A>
                    <DT><A HREF="javascript:alert(1)">忽略</A>
                    <DT><A HREF="file:///private/ignore">忽略</A>
                </DL><p>
                <dt><a href="https://docs.example.com"></a>
            </DL><p>"#,
        )
        .unwrap();
        let (items, _, reports) = load_all_bookmarks(&dir, std::slice::from_ref(&html));
        assert_eq!(reports[0].state, SourceScanState::Ok);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].folder_path, "开发 & 设计");
        assert_eq!(items[0].title, "Rust & Web");
        assert_eq!(items[0].url, "https://example.com/?a=1&b=2");
        assert_eq!(items[1].title, "https://docs.example.com");
        assert!(items[1].folder_path.is_empty());
        std::fs::write(&html, "<DL><DT><A HREF='https://example.com'>unfinished").unwrap();
        let (items, _, reports) = load_all_bookmarks(&dir, std::slice::from_ref(&html));
        assert!(items.is_empty());
        assert_eq!(reports[0].state, SourceScanState::ParseError);
        std::fs::remove_file(&html).unwrap();
        let profile = dir.join("Library/Application Support/Google/Chrome/Profile 42");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::write(profile.join("EncryptedAccountBookmarks2"), b"placeholder").unwrap();
        let (items, _, reports) = load_all_bookmarks(&dir, &[html]);
        assert!(items.is_empty());
        assert_eq!(reports[0].state, SourceScanState::Encrypted);
        assert_eq!(reports[1].state, SourceScanState::Missing);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn deeply_nested_and_corrupt_bookmarks_never_overflow_or_panic() {
        let dir = std::env::temp_dir().join(format!("sakana-bm-depth-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // 45 层嵌套（远超 MAX_BOOKMARK_DEPTH=32）+ 空标题书签
        let mut node = serde_json::json!({
            "type": "url",
            "name": "   ",
            "url": "https://deep.example.com"
        });
        for _ in 0..45 {
            node = serde_json::json!({ "type": "folder", "children": [node] });
        }
        let shallow = serde_json::json!({
            "type": "url",
            "name": "",
            "url": "https://shallow.example.com"
        });
        let root = serde_json::json!({
            "roots": {
                "bookmark_bar": {
                    "type": "folder",
                    "children": [shallow, node]
                }
            }
        });
        let p = dir.join("Bookmarks");
        std::fs::write(&p, root.to_string()).unwrap();
        let mut out = Vec::new();
        assert_eq!(
            parse_chromium_json(&p, "Chrome", "Google Chrome", &mut out),
            SourceScanState::Ok
        );
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].title, "https://shallow.example.com");

        // 损坏文件返回 ParseError 不 panic
        std::fs::write(&p, b"{not json\x00\xff").unwrap();
        assert_eq!(
            parse_chromium_json(&p, "Chrome", "Google Chrome", &mut out),
            SourceScanState::ParseError
        );
        let bad_plist = dir.join("bad.plist");
        std::fs::write(&bad_plist, b"bplist00corrupt").unwrap();
        assert_eq!(
            parse_safari_plist(&bad_plist, "Safari", "Safari", &mut out),
            SourceScanState::ParseError
        );
        let bad_sql = dir.join("bad.sqlite");
        std::fs::write(&bad_sql, b"not sqlite").unwrap();
        assert_eq!(
            parse_gecko_sqlite(&bad_sql, "Firefox", "Firefox", &mut out),
            SourceScanState::ParseError
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
