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
use std::collections::HashSet;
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SourceKind {
    ChromiumJson,
    ArcSidebarJson,
    SafariPlist,
    GeckoSqlite,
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

fn collect_chromium_profile_sources(
    profile_dir: &Path,
    browser_name: &str,
    browser_app: &str,
    out: &mut Vec<DiscoveredSource>,
) {
    let profile = read_chromium_profile_name(profile_dir);
    let mut found_primary = false;
    for fname in ["Bookmarks", "AccountBookmarks"] {
        let candidate = profile_dir.join(fname);
        if candidate.is_file() {
            found_primary = true;
            let label = if fname == "AccountBookmarks" {
                format!("{profile} (账户)")
            } else {
                profile.clone()
            };
            out.push(DiscoveredSource {
                path: candidate,
                browser_name: browser_name.to_owned(),
                browser_app: browser_app.to_owned(),
                profile: label,
                kind: SourceKind::ChromiumJson,
            });
        }
    }
    if !found_primary {
        let bak = profile_dir.join("Bookmarks.bak");
        if bak.is_file() {
            out.push(DiscoveredSource {
                path: bak,
                browser_name: browser_name.to_owned(),
                browser_app: browser_app.to_owned(),
                profile: format!("{profile} (备份)"),
                kind: SourceKind::ChromiumJson,
            });
        }
    }
}

fn discover_sources(home: &Path, extra_dirs: &[PathBuf]) -> Vec<DiscoveredSource> {
    let mut out = Vec::new();
    let mut seen_paths = HashSet::new();

    for browser in CHROMIUM_BROWSERS {
        let user_data = home.join(browser.rel_dir);
        if !user_data.is_dir() {
            continue;
        }
        // 支持直接在 user_data 下存在 Bookmarks 或位于各 Profile 子目录
        collect_chromium_profile_sources(&user_data, browser.name, browser.app_name, &mut out);
        if let Ok(entries) = std::fs::read_dir(&user_data) {
            let mut dirs: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect();
            dirs.sort();
            for p in dirs {
                collect_chromium_profile_sources(&p, browser.name, browser.app_name, &mut out);
            }
        }
    }

    // Arc 真实侧边栏收藏 / 固定标签（StorableSidebar.json）
    let arc_sidebar = home.join("Library/Application Support/Arc/StorableSidebar.json");
    if arc_sidebar.is_file() {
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
        if !profiles_root.is_dir() {
            continue;
        }
        if let Ok(entries) = std::fs::read_dir(&profiles_root) {
            let mut dirs: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect();
            dirs.sort();
            for p in dirs {
                let db = p.join("places.sqlite");
                if db.is_file() {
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

    // Safari Bookmarks.plist（注意未授完全磁盘访问权限时 exists()/is_file() 仍可能为 true 或 EPERM）
    let safari_dir = home.join("Library/Safari");
    let safari = safari_dir.join("Bookmarks.plist");
    if safari.exists()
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
        if extra.is_file() {
            let is_plist = extra
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("plist"));
            let is_sqlite = extra
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("sqlite"));
            let kind = if is_plist {
                SourceKind::SafariPlist
            } else if is_sqlite {
                SourceKind::GeckoSqlite
            } else {
                SourceKind::ChromiumJson
            };
            let profile = extra
                .parent()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "自定义".into());
            out.push(DiscoveredSource {
                path: extra.clone(),
                browser_name: "Chrome".into(),
                browser_app: "Google Chrome".into(),
                profile,
                kind,
            });
        } else if extra.is_dir() {
            collect_chromium_profile_sources(extra, "Chrome", "Google Chrome", &mut out);
            if let Ok(entries) = std::fs::read_dir(extra) {
                for entry in entries.flatten() {
                    let p = entry.path();
                    if p.is_dir() {
                        collect_chromium_profile_sources(&p, "Chrome", "Google Chrome", &mut out);
                    }
                }
            }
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
