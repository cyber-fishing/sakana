//! 纯 Rust macOS `.app` 应用发现（零 unsafe，支持 `Info.plist` 与中文本地化名称）。

#![forbid(unsafe_code)]

use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveredApp {
    /// 展示名（若存在简中本地化名且与英文名不同，以本地化名为主，英文名保留作别名）。
    pub display_name: String,
    /// 额外英文/包名别名（如 `System Settings`、`Safari`、`com.apple.Safari` 尾段）。
    pub aliases: Vec<String>,
    pub bundle_id: Option<String>,
    pub bundle_path: PathBuf,
    pub icon_path: Option<PathBuf>,
}

/// 标准 macOS 应用扫描根目录（涵盖系统、Finder、Setapp、JetBrains Toolbox 与 Chrome PWA）。
pub fn default_app_roots() -> Vec<PathBuf> {
    let mut roots = vec![
        PathBuf::from("/Applications"),
        PathBuf::from("/Applications/Setapp"),
        PathBuf::from("/System/Applications"),
        PathBuf::from("/System/Applications/Utilities"),
        PathBuf::from("/System/Library/CoreServices/Applications"),
        PathBuf::from("/System/Library/CoreServices/Finder.app"),
    ];
    if let Some(home) = std::env::var_os("HOME") {
        let h = PathBuf::from(home);
        roots.push(h.join("Applications"));
        roots.push(h.join("Applications/JetBrains Toolbox"));
        roots.push(h.join("Applications/Chrome Apps.localized"));
    }
    roots
}

/// 扫描给定根目录下的 `.app` bundle（支持直接传入单个 `.app` 路径与 Homebrew Cask / Toolbox
/// 软链接，最多深入 2 层子目录，经规范目录防环集合保护），按 `bundle_id` 或规范路径去重。
pub fn discover_apps(roots: &[PathBuf]) -> Vec<DiscoveredApp> {
    let mut out = Vec::new();
    let mut seen_keys: HashSet<String> = HashSet::new();
    let mut visited_dirs: HashSet<PathBuf> = HashSet::new();

    for root in roots {
        if !root.is_dir() {
            continue;
        }
        let is_app = root
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("app"));
        if is_app {
            if let Some(app) = inspect_app_bundle(root) {
                let dedup = app
                    .bundle_id
                    .as_deref()
                    .map(str::to_ascii_lowercase)
                    .unwrap_or_else(|| app.bundle_path.to_string_lossy().to_ascii_lowercase());
                if seen_keys.insert(dedup) {
                    out.push(app);
                }
            }
            continue;
        }
        scan_dir(root, 0, &mut visited_dirs, &mut seen_keys, &mut out);
    }
    out
}

fn scan_dir(
    dir: &Path,
    depth: usize,
    visited_dirs: &mut HashSet<PathBuf>,
    seen: &mut HashSet<String>,
    out: &mut Vec<DiscoveredApp>,
) {
    let canon = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    if !visited_dirs.insert(canon) {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let is_app = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("app"));
        // `path.is_dir()` 自动跟随指向 `.app` 目录的软链接（覆盖 Homebrew Cask / Nix / Toolbox）。
        if is_app && path.is_dir() {
            if let Some(app) = inspect_app_bundle(&path) {
                let dedup = app
                    .bundle_id
                    .as_deref()
                    .map(str::to_ascii_lowercase)
                    .unwrap_or_else(|| app.bundle_path.to_string_lossy().to_ascii_lowercase());
                if seen.insert(dedup) {
                    out.push(app);
                }
            }
            continue;
        }
        // 向下展开最多 2 层普通子文件夹（如 Utilities / Setapp / JetBrains 子目录），绝不钻进 `.app` 内部。
        if depth < 2 && path.is_dir() {
            scan_dir(&path, depth + 1, visited_dirs, seen, out);
        }
    }
}

const ZH_LOCALES: &[&str] = &[
    "zh_CN",
    "zh-Hans",
    "zh_Hans",
    "zh-Hans-CN",
    "zh_Hans_CN",
    "zh-CN",
    "zh",
    "zh_SG",
    "zh-SG",
];

const ZH_LPROJS: &[&str] = &[
    "zh-Hans.lproj",
    "zh_CN.lproj",
    "zh_Hans.lproj",
    "zh-CN.lproj",
    "zh-Hans-CN.lproj",
    "zh_Hans_CN.lproj",
    "zh.lproj",
    "Chinese.lproj",
];

fn push_unique_name(out: &mut Vec<String>, candidate: &str) {
    let trimmed = candidate.trim();
    if trimmed.is_empty() {
        return;
    }
    if !out.iter().any(|existing| {
        if existing.is_ascii() && trimmed.is_ascii() {
            existing.eq_ignore_ascii_case(trimmed)
        } else {
            existing == trimmed
        }
    }) {
        out.push(trimmed.to_string());
    }
}

fn builtin_chinese_names(
    bundle_id: Option<&str>,
    stem: &str,
) -> (Option<&'static str>, &'static [&'static str]) {
    if let Some(bid) = bundle_id {
        match bid.to_ascii_lowercase().as_str() {
            "com.tencent.xinwechat" => return (Some("微信"), &[]),
            "com.alibaba.dingtalkmac" => return (Some("钉钉"), &[]),
            "com.electron.lark" | "com.bytedance.feishu" => return (Some("飞书"), &[]),
            "com.tencent.meeting" => return (Some("腾讯会议"), &[]),
            "com.netease.163music" => return (Some("网易云音乐"), &[]),
            "com.apple.terminal" => return (Some("终端"), &[]),
            "com.apple.finder" => return (Some("访达"), &[]),
            "com.apple.systempreferences" => return (Some("系统设置"), &["偏好设置"]),
            "com.apple.notes" => return (Some("备忘录"), &[]),
            "com.apple.activitymonitor" => return (Some("活动监视器"), &["任务管理器"]),
            "com.apple.calculator" => return (Some("计算器"), &[]),
            "com.googlecode.iterm2"
            | "com.mitchellh.ghostty"
            | "dev.warp.warp-stable"
            | "com.github.wez.wezterm"
            | "org.alacritty"
            | "net.kovidgoyal.kitty" => return (None, &["终端"]),
            "com.google.chrome" | "com.google.chrome.canary" => {
                return (None, &["谷歌浏览器", "浏览器"]);
            }
            "com.apple.safari" => return (None, &["浏览器"]),
            _ => {}
        }
    }
    match stem.to_ascii_lowercase().as_str() {
        "wechat" => (Some("微信"), &[]),
        "dingtalk" => (Some("钉钉"), &[]),
        "feishu" | "lark" => (Some("飞书"), &[]),
        "tencentmeeting" | "voov meeting" => (Some("腾讯会议"), &[]),
        "neteasemusic" => (Some("网易云音乐"), &[]),
        "terminal" => (Some("终端"), &[]),
        "finder" => (Some("访达"), &[]),
        "system settings" | "system preferences" => (Some("系统设置"), &["偏好设置"]),
        "iterm" | "iterm2" | "ghostty" | "warp" | "wezterm" | "alacritty" | "kitty" => {
            (None, &["终端"])
        }
        "google chrome" => (None, &["谷歌浏览器", "浏览器"]),
        "safari" => (None, &["浏览器"]),
        _ => (None, &[]),
    }
}

fn resolve_info_plist(bundle: &Path) -> Option<plist::Dictionary> {
    let mut candidates = vec![
        bundle.join("Contents").join("Info.plist"),
        bundle.join("Info.plist"),
    ];
    if let Ok(entries) = std::fs::read_dir(bundle.join("Wrapper")) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("app"))
            {
                candidates.push(p.join("Info.plist"));
            }
        }
    }
    for path in candidates {
        if let Ok(plist::Value::Dictionary(dict)) = plist::Value::from_file(&path) {
            return Some(dict);
        }
    }
    None
}

/// 解析单个 `.app` bundle 的 `Info.plist`、简中本地化名（`InfoPlist.loctable` / `InfoPlist.strings`）与 `.icns` 路径。
pub fn inspect_app_bundle(bundle: &Path) -> Option<DiscoveredApp> {
    let stem = bundle.file_stem()?.to_string_lossy().into_owned();
    let plist_dict = resolve_info_plist(bundle);

    let str_field = |key: &str| -> Option<String> {
        plist_dict
            .as_ref()?
            .get(key)?
            .as_string()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
    };

    let bundle_id = str_field("CFBundleIdentifier");
    let plist_display = str_field("CFBundleDisplayName").or_else(|| str_field("CFBundleName"));
    let localized_zh_names = read_localized_names(bundle);
    let (builtin_zh, builtin_aliases) = builtin_chinese_names(bundle_id.as_deref(), &stem);

    let display_name = localized_zh_names
        .first()
        .cloned()
        .or_else(|| builtin_zh.map(ToString::to_string))
        .or_else(|| plist_display.clone())
        .unwrap_or_else(|| stem.clone());

    let mut aliases = Vec::new();
    for extra in localized_zh_names.iter().skip(1) {
        if extra != &display_name {
            push_unique_name(&mut aliases, extra);
        }
    }
    if let Some(zh) = builtin_zh
        && zh != display_name
    {
        push_unique_name(&mut aliases, zh);
    }
    for extra in builtin_aliases {
        if *extra != display_name {
            push_unique_name(&mut aliases, extra);
        }
    }
    for candidate in [plist_display, Some(stem)] {
        if let Some(c) = candidate
            && c != display_name
        {
            push_unique_name(&mut aliases, &c);
        }
    }

    let icon_path = resolve_icon_path(
        bundle,
        str_field("CFBundleIconFile")
            .or_else(|| str_field("CFBundleIconName"))
            .as_deref(),
    );

    Some(DiscoveredApp {
        display_name,
        aliases,
        bundle_id,
        bundle_path: bundle.to_path_buf(),
        icon_path,
    })
}

fn resource_roots(bundle: &Path) -> Vec<PathBuf> {
    let mut roots = vec![
        bundle.join("Contents").join("Resources"),
        bundle.to_path_buf(),
    ];
    if let Ok(entries) = std::fs::read_dir(bundle.join("Wrapper")) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("app"))
                && p.is_dir()
            {
                roots.push(p);
            }
        }
    }
    roots
}

fn read_loctable_names(path: &Path) -> Vec<String> {
    let mut names = Vec::new();
    let Ok(plist::Value::Dictionary(root)) = plist::Value::from_file(path) else {
        return names;
    };
    for locale in ZH_LOCALES {
        if let Some(plist::Value::Dictionary(dict)) = root.get(locale) {
            for key in ["CFBundleDisplayName", "CFBundleName"] {
                if let Some(val) = dict
                    .get(key)
                    .and_then(plist::Value::as_string)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    push_unique_name(&mut names, val);
                }
            }
            if !names.is_empty() {
                return names;
            }
        }
    }
    names
}

fn read_localized_names(bundle: &Path) -> Vec<String> {
    let mut names = Vec::new();
    for resources in resource_roots(bundle) {
        if !resources.is_dir() {
            continue;
        }
        // 1. 优先解析 macOS 13+ 系统应用与 Xcode 15+ 应用的 `InfoPlist.loctable`
        let loctable = resources.join("InfoPlist.loctable");
        if loctable.is_file() {
            for name in read_loctable_names(&loctable) {
                push_unique_name(&mut names, &name);
            }
            if !names.is_empty() {
                return names;
            }
        }

        // 2. 扫描简中 `.lproj` 目录下的 `InfoPlist.loctable` 与 `InfoPlist.strings`
        for lproj in ZH_LPROJS {
            let lproj_dir = resources.join(lproj);
            let lproj_loctable = lproj_dir.join("InfoPlist.loctable");
            if lproj_loctable.is_file() {
                for name in read_loctable_names(&lproj_loctable) {
                    push_unique_name(&mut names, &name);
                }
                if !names.is_empty() {
                    return names;
                }
            }

            let strings_path = lproj_dir.join("InfoPlist.strings");
            if !strings_path.is_file() {
                continue;
            }
            // macOS .strings 可能是二进制/XML plist，也可能是 UTF-8/UTF-16 文本格式。
            if let Ok(plist::Value::Dictionary(dict)) = plist::Value::from_file(&strings_path) {
                for key in ["CFBundleDisplayName", "CFBundleName"] {
                    if let Some(val) = dict
                        .get(key)
                        .and_then(plist::Value::as_string)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        push_unique_name(&mut names, val);
                    }
                }
                if !names.is_empty() {
                    return names;
                }
            }
            for name in parse_text_strings_file(&strings_path) {
                push_unique_name(&mut names, &name);
            }
            if !names.is_empty() {
                return names;
            }
        }
    }
    names
}

fn decode_strings_bytes(raw: &[u8]) -> Option<String> {
    if raw.starts_with(&[0xFE, 0xFF]) {
        let u16s: Vec<u16> = raw[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_be_bytes(*c))
            .collect();
        return Some(String::from_utf16_lossy(&u16s));
    }
    if raw.starts_with(&[0xFF, 0xFE]) {
        let u16s: Vec<u16> = raw[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        return Some(String::from_utf16_lossy(&u16s));
    }
    if raw.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return std::str::from_utf8(&raw[3..]).ok().map(ToString::to_string);
    }
    // 无 BOM UTF-16LE / UTF-16BE 探测：ASCII 键名在奇/偶位产生密集 0x00 字节。
    if raw.len() >= 4 && raw.contains(&0) {
        let sample_len = raw.len().min(256) & !1;
        let pairs = sample_len / 2;
        if pairs > 0 {
            let mut even_nuls = 0usize;
            let mut odd_nuls = 0usize;
            for pair in raw[..sample_len].as_chunks::<2>().0 {
                if pair[0] == 0 {
                    even_nuls += 1;
                }
                if pair[1] == 0 {
                    odd_nuls += 1;
                }
            }
            if odd_nuls > even_nuls && odd_nuls * 4 >= pairs {
                let u16s: Vec<u16> = raw
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| u16::from_le_bytes(*c))
                    .collect();
                return Some(String::from_utf16_lossy(&u16s));
            }
            if even_nuls > odd_nuls && even_nuls * 4 >= pairs {
                let u16s: Vec<u16> = raw
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| u16::from_be_bytes(*c))
                    .collect();
                return Some(String::from_utf16_lossy(&u16s));
            }
        }
    }
    std::str::from_utf8(raw).ok().map(ToString::to_string)
}

fn strip_strings_comments(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let mut in_quotes = false;
    while i < chars.len() {
        let c = chars[i];
        if in_quotes {
            out.push(c);
            if c == '\\' && i + 1 < chars.len() {
                i += 1;
                out.push(chars[i]);
            } else if c == '"' {
                in_quotes = false;
            }
            i += 1;
            continue;
        }
        if c == '"' {
            in_quotes = true;
            out.push(c);
            i += 1;
            continue;
        }
        if c == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
            i += 2;
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '/' && i + 1 < chars.len() && chars[i + 1] == '*' {
            i += 2;
            while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            i = (i + 2).min(chars.len());
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

fn unescape_strings_value(raw: &str) -> String {
    let chars: Vec<char> = raw.chars().collect();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\\' && i + 1 < chars.len() {
            match chars[i + 1] {
                '"' => {
                    out.push('"');
                    i += 2;
                }
                '\\' => {
                    out.push('\\');
                    i += 2;
                }
                'n' => {
                    out.push('\n');
                    i += 2;
                }
                't' => {
                    out.push('\t');
                    i += 2;
                }
                'u' | 'U' if i + 5 < chars.len() => {
                    let hex: String = chars[i + 2..i + 6].iter().collect();
                    if let Ok(code) = u16::from_str_radix(&hex, 16)
                        && let Some(ch) = char::from_u32(u32::from(code))
                    {
                        out.push(ch);
                        i += 6;
                        continue;
                    }
                    out.push(chars[i + 1]);
                    i += 2;
                }
                other => {
                    out.push(other);
                    i += 2;
                }
            }
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

fn parse_text_strings_file(path: &Path) -> Vec<String> {
    let Ok(raw) = std::fs::read(path) else {
        return Vec::new();
    };
    let Some(decoded) = decode_strings_bytes(&raw) else {
        return Vec::new();
    };
    let cleaned = strip_strings_comments(&decoded);
    let mut display_val = None;
    let mut bundle_val = None;

    for stmt in cleaned.split(';') {
        let Some((lhs, rhs)) = stmt.split_once('=') else {
            continue;
        };
        let key = lhs.trim().trim_matches('"').trim();
        let val_trimmed = rhs.trim();
        let val = if let Some(inner) = val_trimmed
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
        {
            unescape_strings_value(inner)
        } else {
            val_trimmed.to_string()
        };
        let val = val.trim().to_string();
        if val.is_empty() {
            continue;
        }
        if key == "CFBundleDisplayName" && display_val.is_none() {
            display_val = Some(val);
        } else if key == "CFBundleName" && bundle_val.is_none() {
            bundle_val = Some(val);
        }
    }

    let mut out = Vec::new();
    if let Some(d) = display_val {
        push_unique_name(&mut out, &d);
    }
    if let Some(b) = bundle_val {
        push_unique_name(&mut out, &b);
    }
    out
}

fn resolve_icon_path(bundle: &Path, icon_name: Option<&str>) -> Option<PathBuf> {
    let resources = bundle.join("Contents").join("Resources");
    if let Some(name) = icon_name {
        let direct = resources.join(name);
        if direct.is_file() {
            return Some(direct);
        }
        let with_ext = resources.join(format!("{name}.icns"));
        if with_ext.is_file() {
            return Some(with_ext);
        }
    }
    // 兜底：取 Resources 下的第一个 .icns 文件。
    let entries = std::fs::read_dir(&resources).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("icns"))
        {
            return Some(p);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovers_app_bundle_with_plist_and_zh_localization() {
        let root = std::env::temp_dir().join(format!("sakana-app-scan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bundle = root.join("Notes.app");
        let res = bundle.join("Contents/Resources/zh-Hans.lproj");
        std::fs::create_dir_all(&res).unwrap();

        let plist_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleIdentifier</key><string>com.apple.Notes</string>
  <key>CFBundleName</key><string>Notes</string>
</dict></plist>"#;
        std::fs::write(bundle.join("Contents/Info.plist"), plist_xml).unwrap();
        std::fs::write(
            res.join("InfoPlist.strings"),
            "\"CFBundleDisplayName\" = \"备忘录\";\n",
        )
        .unwrap();

        let apps = discover_apps(std::slice::from_ref(&root));
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].display_name, "备忘录");
        assert!(apps[0].aliases.contains(&"Notes".to_string()));
        assert_eq!(apps[0].bundle_id.as_deref(), Some("com.apple.Notes"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn corrupt_plist_and_utf16_strings_never_panic() {
        let root = std::env::temp_dir().join(format!("sakana-app-corrupt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);

        // 1) 损坏 Info.plist 仍按 bundle 文件名安全回退
        let broken = root.join("BrokenApp.app/Contents");
        std::fs::create_dir_all(&broken).unwrap();
        std::fs::write(broken.join("Info.plist"), b"\x00\xff<not-valid-plist").unwrap();

        // 2) UTF-16LE 与奇数截断字节的 InfoPlist.strings 均不 panic
        let utf16_app = root.join("Utf16App.app/Contents/Resources/zh-Hans.lproj");
        std::fs::create_dir_all(&utf16_app).unwrap();
        let mut bytes = vec![0xFFu8, 0xFEu8];
        for u in "\"CFBundleDisplayName\" = \"演示应用\";\n".encode_utf16() {
            bytes.extend_from_slice(&u.to_le_bytes());
        }
        bytes.push(0x99); // 故意加奇数尾字节检验 chunks 截断安全
        std::fs::write(utf16_app.join("InfoPlist.strings"), bytes).unwrap();

        let apps = discover_apps(std::slice::from_ref(&root));
        assert_eq!(apps.len(), 2);
        assert!(apps.iter().any(|a| a.display_name == "BrokenApp"));
        assert!(apps.iter().any(|a| a.display_name == "演示应用"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn discovers_symlinked_and_nested_apps_without_symlink_loop() {
        use std::os::unix::fs::symlink;

        let root = std::env::temp_dir().join(format!("sakana-app-sym-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let target_app = root.join("store/RustRover.app/Contents");
        std::fs::create_dir_all(&target_app).unwrap();
        std::fs::write(
            target_app.join("Info.plist"),
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleIdentifier</key><string>com.jetbrains.rustrover</string>
  <key>CFBundleName</key><string>RustRover</string>
</dict></plist>"#,
        )
        .unwrap();

        let scan_root = root.join("Apps");
        let nested = scan_root.join("Toolbox/Apps");
        std::fs::create_dir_all(&nested).unwrap();
        symlink(
            root.join("store/RustRover.app"),
            nested.join("RustRover.app"),
        )
        .unwrap();
        // 制造目录软链接自环，验证防环集合绝不死循环
        symlink(&scan_root, nested.join("loop-back")).unwrap();

        let apps = discover_apps(&[scan_root]);
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].display_name, "RustRover");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn discovers_loctable_bomless_utf16_direct_app_and_builtin_chinese_fallbacks() {
        let root = std::env::temp_dir().join(format!("sakana-app-loctable-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);

        // 1) macOS 13+ InfoPlist.loctable (二进制 plist) 解析出「终端」并保留英文别名 Terminal
        let term = root.join("Terminal.app");
        let term_res = term.join("Contents/Resources");
        std::fs::create_dir_all(&term_res).unwrap();
        let mut zh_dict = plist::Dictionary::new();
        zh_dict.insert(
            "CFBundleDisplayName".into(),
            plist::Value::String("终端".into()),
        );
        let mut loctable = plist::Dictionary::new();
        loctable.insert("zh_CN".into(), plist::Value::Dictionary(zh_dict));
        plist::Value::Dictionary(loctable)
            .to_file_binary(term_res.join("InfoPlist.loctable"))
            .unwrap();
        std::fs::write(
            term.join("Contents/Info.plist"),
            r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
  <key>CFBundleIdentifier</key><string>com.apple.Terminal</string>
  <key>CFBundleName</key><string>Terminal</string>
</dict></plist>"#,
        )
        .unwrap();

        // 2) 无 BOM UTF-16LE + 注释 + \U 转义的 InfoPlist.strings
        let custom = root.join("EscapedApp.app");
        let custom_lproj = custom.join("Contents/Resources/zh.lproj");
        std::fs::create_dir_all(&custom_lproj).unwrap();
        let strings_src = "/* comment CFBundleDisplayName = \"ignored\"; */\n// line\nCFBundleDisplayName = \"\\U5fae\\U4fe1\";\n";
        let mut bomless_le = Vec::new();
        for u in strings_src.encode_utf16() {
            bomless_le.extend_from_slice(&u.to_le_bytes());
        }
        std::fs::write(custom_lproj.join("InfoPlist.strings"), bomless_le).unwrap();

        // 3) 纯英文包 WeChat.app / Ghostty.app 兜底中文名与类别别名
        let wechat = root.join("WeChat.app/Contents");
        std::fs::create_dir_all(&wechat).unwrap();
        std::fs::write(
            wechat.join("Info.plist"),
            r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
  <key>CFBundleIdentifier</key><string>com.tencent.xinWeChat</string>
  <key>CFBundleName</key><string>WeChat</string>
</dict></plist>"#,
        )
        .unwrap();

        let ghostty = root.join("Ghostty.app/Contents");
        std::fs::create_dir_all(&ghostty).unwrap();
        std::fs::write(
            ghostty.join("Info.plist"),
            r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
  <key>CFBundleIdentifier</key><string>com.mitchellh.ghostty</string>
  <key>CFBundleName</key><string>Ghostty</string>
</dict></plist>"#,
        )
        .unwrap();

        // 4) 直接传入单个 `.app` 路径作为扫描根（模拟 /System/Library/CoreServices/Finder.app）
        let direct_dir = root.join("CoreServices");
        let finder = direct_dir.join("Finder.app/Contents");
        std::fs::create_dir_all(&finder).unwrap();
        std::fs::write(
            finder.join("Info.plist"),
            r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
  <key>CFBundleIdentifier</key><string>com.apple.finder</string>
  <key>CFBundleName</key><string>Finder</string>
</dict></plist>"#,
        )
        .unwrap();

        let apps = discover_apps(&[root.clone(), direct_dir.join("Finder.app")]);
        let by_id = |bid: &str| {
            apps.iter()
                .find(|a| a.bundle_id.as_deref() == Some(bid))
                .expect(bid)
        };

        let t = by_id("com.apple.Terminal");
        assert_eq!(t.display_name, "终端");
        assert!(t.aliases.iter().any(|a| a == "Terminal"));

        let w = by_id("com.tencent.xinWeChat");
        assert_eq!(w.display_name, "微信");
        assert!(w.aliases.iter().any(|a| a == "WeChat"));

        let g = by_id("com.mitchellh.ghostty");
        assert_eq!(g.display_name, "Ghostty");
        assert!(g.aliases.iter().any(|a| a == "终端"));

        let f = by_id("com.apple.finder");
        assert_eq!(f.display_name, "访达");
        assert!(f.aliases.iter().any(|a| a == "Finder"));

        let esc = apps
            .iter()
            .find(|a| a.bundle_path.ends_with("EscapedApp.app"))
            .unwrap();
        assert_eq!(esc.display_name, "微信");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn builtin_fallbacks_strings_encodings_escapes_wrapper_and_icons() {
        // 1) 内置中文名与类别别名覆盖（bundle_id 与仅 stem 回退双路径）
        let id_cases: &[(&str, Option<&str>, &[&str])] = &[
            ("com.alibaba.DingTalkMac", Some("钉钉"), &[]),
            ("com.electron.lark", Some("飞书"), &[]),
            ("com.tencent.meeting", Some("腾讯会议"), &[]),
            ("com.netease.163music", Some("网易云音乐"), &[]),
            (
                "com.apple.systempreferences",
                Some("系统设置"),
                &["偏好设置"],
            ),
            ("com.apple.Notes", Some("备忘录"), &[]),
            (
                "com.apple.ActivityMonitor",
                Some("活动监视器"),
                &["任务管理器"],
            ),
            ("com.apple.calculator", Some("计算器"), &[]),
            ("com.googlecode.iterm2", None, &["终端"]),
            ("com.google.Chrome", None, &["谷歌浏览器", "浏览器"]),
            ("com.apple.Safari", None, &["浏览器"]),
        ];
        for &(bid, exp_zh, exp_aliases) in id_cases {
            let (zh, aliases) = builtin_chinese_names(Some(bid), "Other");
            assert_eq!(zh, exp_zh, "bundle_id={bid}");
            assert_eq!(aliases, exp_aliases, "bundle_id={bid}");
        }

        let stem_cases: &[(&str, Option<&str>, &[&str])] = &[
            ("WeChat", Some("微信"), &[]),
            ("DingTalk", Some("钉钉"), &[]),
            ("Feishu", Some("飞书"), &[]),
            ("TencentMeeting", Some("腾讯会议"), &[]),
            ("NeteaseMusic", Some("网易云音乐"), &[]),
            ("Terminal", Some("终端"), &[]),
            ("Finder", Some("访达"), &[]),
            ("System Settings", Some("系统设置"), &["偏好设置"]),
            ("iTerm2", None, &["终端"]),
            ("Google Chrome", None, &["谷歌浏览器", "浏览器"]),
            ("Safari", None, &["浏览器"]),
            ("UnknownCustomTool", None, &[]),
        ];
        for &(stem, exp_zh, exp_aliases) in stem_cases {
            let (zh, aliases) = builtin_chinese_names(None, stem);
            assert_eq!(zh, exp_zh, "stem={stem}");
            assert_eq!(aliases, exp_aliases, "stem={stem}");
        }

        // 2) UTF-16BE BOM、UTF-8 BOM、无 BOM UTF-16BE 解码
        let sample = "\"CFBundleDisplayName\" = \"演示\";";
        let mut be_bom = vec![0xFEu8, 0xFFu8];
        let mut be_bomless = Vec::new();
        for u in sample.encode_utf16() {
            be_bom.extend_from_slice(&u.to_be_bytes());
            be_bomless.extend_from_slice(&u.to_be_bytes());
        }
        assert_eq!(decode_strings_bytes(&be_bom).as_deref(), Some(sample));
        assert_eq!(decode_strings_bytes(&be_bomless).as_deref(), Some(sample));

        let mut utf8_bom = vec![0xEFu8, 0xBBu8, 0xBFu8];
        utf8_bom.extend_from_slice(sample.as_bytes());
        assert_eq!(decode_strings_bytes(&utf8_bom).as_deref(), Some(sample));

        // 3) 注释剥离（含引号内 // 与 /* 不误删）及完整转义解码
        let commented = "\"a // not comment /* ok */ \\\"q\\\"\" = \"val\"; // tail\n/* block */";
        let stripped = strip_strings_comments(commented);
        assert!(stripped.contains("not comment"));
        assert!(!stripped.contains("tail"));
        assert!(!stripped.contains("block"));
        assert_eq!(
            unescape_strings_value(r#"\"\\a\nb\tc\uZZZZ\q"#),
            "\"\\a\nb\tcuZZZZq"
        );

        // 4) Wrapper/*.app 布局（iOS-on-Mac 风格）+ lproj 内 InfoPlist.loctable + 图标解析
        let root = std::env::temp_dir().join(format!("sakana-app-wrapper-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);

        let wrapped = root.join("Wrapped.app");
        let inner = wrapped.join("Wrapper/Inner.app");
        let inner_lproj = inner.join("zh_Hans.lproj");
        std::fs::create_dir_all(&inner_lproj).unwrap();
        std::fs::write(
            inner.join("Info.plist"),
            r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
  <key>CFBundleIdentifier</key><string>com.example.wrapped</string>
  <key>CFBundleName</key><string>Wrapped</string>
</dict></plist>"#,
        )
        .unwrap();
        let mut zh_dict = plist::Dictionary::new();
        zh_dict.insert(
            "CFBundleDisplayName".into(),
            plist::Value::String("包装应用".into()),
        );
        let mut loctable = plist::Dictionary::new();
        loctable.insert("zh_CN".into(), plist::Value::Dictionary(zh_dict));
        plist::Value::Dictionary(loctable)
            .to_file_binary(inner_lproj.join("InfoPlist.loctable"))
            .unwrap();

        let discovered_wrapped = inspect_app_bundle(&wrapped).unwrap();
        assert_eq!(discovered_wrapped.display_name, "包装应用");
        assert!(discovered_wrapped.aliases.iter().any(|a| a == "Wrapped"));

        // 5) 图标路径解析（无扩展名补 .icns + 缺字段时回退扫描首个 .icns）
        let icon_app = root.join("IconApp.app");
        let icon_res = icon_app.join("Contents/Resources");
        std::fs::create_dir_all(&icon_res).unwrap();
        std::fs::write(icon_res.join("AppIcon.icns"), b"icns").unwrap();
        std::fs::write(
            icon_app.join("Contents/Info.plist"),
            r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>IconApp</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
</dict></plist>"#,
        )
        .unwrap();
        let icon_info = inspect_app_bundle(&icon_app).unwrap();
        assert_eq!(icon_info.icon_path, Some(icon_res.join("AppIcon.icns")));

        let fallback_icon_app = root.join("FallbackIcon.app");
        let fallback_res = fallback_icon_app.join("Contents/Resources");
        std::fs::create_dir_all(&fallback_res).unwrap();
        std::fs::write(fallback_res.join("Custom.icns"), b"icns").unwrap();
        let fallback_info = inspect_app_bundle(&fallback_icon_app).unwrap();
        assert_eq!(
            fallback_info.icon_path,
            Some(fallback_res.join("Custom.icns"))
        );

        let _ = std::fs::remove_dir_all(&root);
    }
}
