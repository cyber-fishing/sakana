//! macOS 浏览器书签读取（Chrome / Arc / Edge / Brave JSON + Safari `Bookmarks.plist`）。
//!
//! 零后台 watcher：仅在查询时通过 `(路径, mtime)` 指纹判断是否需要重读；
//! 若 Safari `Bookmarks.plist` 因未授「完全磁盘访问权限」不可读，静默跳过绝不报错弹窗。

use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrowserBookmark {
    pub title: String,
    pub url: String,
    pub browser_name: &'static str,
    pub browser_app: &'static str,
}

#[derive(Clone, Copy)]
struct ChromiumBrowser {
    name: &'static str,
    app_name: &'static str,
    rel_dir: &'static str,
}

const CHROMIUM_BROWSERS: &[ChromiumBrowser] = &[
    ChromiumBrowser {
        name: "Chrome",
        app_name: "Google Chrome",
        rel_dir: "Library/Application Support/Google/Chrome",
    },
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
];

pub fn discover_bookmark_sources(home: &Path) -> Vec<(PathBuf, &'static str, &'static str, bool)> {
    let mut out = Vec::new();
    for browser in CHROMIUM_BROWSERS {
        let user_data = home.join(browser.rel_dir);
        if !user_data.is_dir() {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&user_data) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if !p.is_dir() {
                continue;
            }
            for fname in ["Bookmarks", "AccountBookmarks"] {
                let candidate = p.join(fname);
                if candidate.is_file() {
                    out.push((candidate, browser.name, browser.app_name, false));
                }
            }
        }
    }
    let safari = home.join("Library/Safari/Bookmarks.plist");
    if safari.is_file() {
        out.push((safari, "Safari", "Safari", true));
    }
    out
}

pub fn fingerprint(paths: &[PathBuf]) -> Vec<(PathBuf, Option<SystemTime>)> {
    paths
        .iter()
        .map(|p| {
            let mtime = std::fs::metadata(p).ok().and_then(|m| m.modified().ok());
            (p.clone(), mtime)
        })
        .collect()
}

pub fn load_all_bookmarks(
    home: &Path,
) -> (Vec<BrowserBookmark>, Vec<(PathBuf, Option<SystemTime>)>) {
    let sources = discover_bookmark_sources(home);
    let paths: Vec<PathBuf> = sources.iter().map(|s| s.0.clone()).collect();
    let fp = fingerprint(&paths);
    let mut bookmarks = Vec::new();
    for (path, bname, bapp, is_safari) in sources {
        if is_safari {
            parse_safari_plist(&path, bname, bapp, &mut bookmarks);
        } else {
            parse_chromium_json(&path, bname, bapp, &mut bookmarks);
        }
    }
    (bookmarks, fp)
}

pub fn parse_chromium_json(
    path: &Path,
    browser_name: &'static str,
    browser_app: &'static str,
    out: &mut Vec<BrowserBookmark>,
) {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return;
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return;
    };
    let Some(roots) = val.get("roots").and_then(|r| r.as_object()) else {
        return;
    };
    for node in roots.values() {
        walk_chromium_node(node, browser_name, browser_app, out);
    }
}

fn walk_chromium_node(
    node: &serde_json::Value,
    browser_name: &'static str,
    browser_app: &'static str,
    out: &mut Vec<BrowserBookmark>,
) {
    let kind = node.get("type").and_then(|v| v.as_str()).unwrap_or("");
    if kind == "url" {
        if let (Some(name), Some(url)) = (
            node.get("name").and_then(|v| v.as_str()),
            node.get("url").and_then(|v| v.as_str()),
        ) && (url.starts_with("http://") || url.starts_with("https://"))
        {
            out.push(BrowserBookmark {
                title: name.trim().to_string(),
                url: url.trim().to_string(),
                browser_name,
                browser_app,
            });
        }
        return;
    }
    if let Some(children) = node.get("children").and_then(|v| v.as_array()) {
        for child in children {
            walk_chromium_node(child, browser_name, browser_app, out);
        }
    }
}

pub fn parse_safari_plist(
    path: &Path,
    browser_name: &'static str,
    browser_app: &'static str,
    out: &mut Vec<BrowserBookmark>,
) {
    let Ok(val) = plist::Value::from_file(path) else {
        return;
    };
    walk_safari_node(&val, browser_name, browser_app, out);
}

fn walk_safari_node(
    node: &plist::Value,
    browser_name: &'static str,
    browser_app: &'static str,
    out: &mut Vec<BrowserBookmark>,
) {
    let Some(dict) = node.as_dictionary() else {
        return;
    };
    let kind = dict
        .get("WebBookmarkType")
        .and_then(plist::Value::as_string)
        .unwrap_or("");
    if kind == "WebBookmarkTypeLeaf" {
        let url = dict
            .get("URLString")
            .and_then(plist::Value::as_string)
            .unwrap_or("")
            .trim();
        let title = dict
            .get("URIDictionary")
            .and_then(plist::Value::as_dictionary)
            .and_then(|u| u.get("title"))
            .and_then(plist::Value::as_string)
            .unwrap_or(url)
            .trim();
        if url.starts_with("http://") || url.starts_with("https://") {
            out.push(BrowserBookmark {
                title: title.to_string(),
                url: url.to_string(),
                browser_name,
                browser_app,
            });
        }
        return;
    }
    if let Some(children) = dict.get("Children").and_then(plist::Value::as_array) {
        for child in children {
            walk_safari_node(child, browser_name, browser_app, out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_chromium_and_safari_bookmarks() {
        let dir = std::env::temp_dir().join(format!("sakana-bm-parse-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let json_p = dir.join("Bookmarks");
        std::fs::write(
            &json_p,
            r#"{"roots":{"bookmark_bar":{"type":"folder","children":[{"type":"url","name":"Rust 官网","url":"https://www.rust-lang.org"}]}}}"#,
        )
        .unwrap();
        let mut out = Vec::new();
        parse_chromium_json(&json_p, "Chrome", "Google Chrome", &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].title, "Rust 官网");

        let plist_p = dir.join("Bookmarks.plist");
        std::fs::write(
            &plist_p,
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
        let mut safari = Vec::new();
        parse_safari_plist(&plist_p, "Safari", "Safari", &mut safari);
        assert_eq!(safari.len(), 1);
        assert_eq!(safari[0].title, "Sakana Repo");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
