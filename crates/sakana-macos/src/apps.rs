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

/// 标准 macOS 应用扫描根目录（涵盖系统、Setapp、JetBrains Toolbox 与 Chrome PWA）。
pub fn default_app_roots() -> Vec<PathBuf> {
    let mut roots = vec![
        PathBuf::from("/Applications"),
        PathBuf::from("/Applications/Setapp"),
        PathBuf::from("/System/Applications"),
        PathBuf::from("/System/Applications/Utilities"),
        PathBuf::from("/System/Library/CoreServices/Applications"),
    ];
    if let Some(home) = std::env::var_os("HOME") {
        let h = PathBuf::from(home);
        roots.push(h.join("Applications"));
        roots.push(h.join("Applications/JetBrains Toolbox"));
        roots.push(h.join("Applications/Chrome Apps.localized"));
    }
    roots
}

/// 扫描给定根目录下的 `.app` bundle（支持 Homebrew Cask / Toolbox 软链接，最多深入 2 层子目录，
/// 经规范目录防环集合保护），按 `bundle_id` 或规范路径去重。
pub fn discover_apps(roots: &[PathBuf]) -> Vec<DiscoveredApp> {
    let mut out = Vec::new();
    let mut seen_keys: HashSet<String> = HashSet::new();
    let mut visited_dirs: HashSet<PathBuf> = HashSet::new();

    for root in roots {
        if !root.is_dir() {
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

/// 解析单个 `.app` bundle 的 `Info.plist`、简中本地化名与 `.icns` 路径。
pub fn inspect_app_bundle(bundle: &Path) -> Option<DiscoveredApp> {
    let stem = bundle.file_stem()?.to_string_lossy().into_owned();
    let info_path = bundle.join("Contents").join("Info.plist");
    let plist_dict = plist::Value::from_file(&info_path)
        .ok()
        .and_then(|v| v.into_dictionary());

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
    let localized_zh = read_localized_name(bundle);

    let display_name = localized_zh
        .clone()
        .or_else(|| plist_display.clone())
        .unwrap_or_else(|| stem.clone());

    let mut aliases = Vec::new();
    for candidate in [plist_display, Some(stem)] {
        if let Some(c) = candidate
            && c != display_name
            && !aliases.iter().any(|a: &String| a.eq_ignore_ascii_case(&c))
        {
            aliases.push(c);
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

fn read_localized_name(bundle: &Path) -> Option<String> {
    let resources = bundle.join("Contents").join("Resources");
    for lproj in ["zh-Hans.lproj", "zh_CN.lproj", "zh-Hans-CN.lproj"] {
        let strings_path = resources.join(lproj).join("InfoPlist.strings");
        if !strings_path.is_file() {
            continue;
        }
        // macOS .strings 可能是二进制 plist，也可能是 UTF-8/UTF-16 文本格式。
        if let Ok(plist::Value::Dictionary(dict)) = plist::Value::from_file(&strings_path) {
            for key in ["CFBundleDisplayName", "CFBundleName"] {
                if let Some(val) = dict
                    .get(key)
                    .and_then(plist::Value::as_string)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    return Some(val.to_string());
                }
            }
        }
        if let Some(name) = parse_text_strings_file(&strings_path) {
            return Some(name);
        }
    }
    None
}

fn parse_text_strings_file(path: &Path) -> Option<String> {
    let raw = std::fs::read(path).ok()?;
    let text = if raw.starts_with(&[0xFE, 0xFF]) {
        let u16s: Vec<u16> = raw[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_be_bytes(*c))
            .collect();
        String::from_utf16_lossy(&u16s)
    } else if raw.starts_with(&[0xFF, 0xFE]) {
        let u16s: Vec<u16> = raw[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        String::from_utf16_lossy(&u16s)
    } else {
        String::from_utf8(raw).ok()?
    };

    for key in ["CFBundleDisplayName", "CFBundleName"] {
        for line in text.lines() {
            let line = line.trim();
            if !line.contains(key) {
                continue;
            }
            if let Some((_, rhs)) = line.split_once('=') {
                let val = rhs.trim().trim_end_matches(';').trim().trim_matches('"');
                if !val.is_empty() {
                    return Some(val.to_string());
                }
            }
        }
    }
    None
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
}
