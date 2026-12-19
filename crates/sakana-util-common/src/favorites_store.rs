//! 统一收藏夹的共享持久化存储（Single-Writer 原子写盘）。
//!
//! 两类文件位于 `<storage_root>/favorites/`：
//! - `pinned.toml`：从剪贴板或快捷操作置顶的条目（文本/链接/图片/文件），永不过期；
//! - `custom.toml`：用户手编的快捷收藏（URL / 本地路径 / 常用片段），首次运行自动播种模板。
//!
//! 所有写操作通过同目录 `.tmp` + `rename` 原子替换，绝不损坏用户原文件。

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// 进程内 Single-Writer 互斥锁，杜绝 Clipboard 与 Favorites 并发改写 `pinned.toml` 导致丢更新。
static PINNED_WRITE_LOCK: Mutex<()> = Mutex::new(());
static CUSTOM_WRITE_LOCK: Mutex<()> = Mutex::new(());
static TMP_SEQ: AtomicU64 = AtomicU64::new(1);
static PINNED_REV: AtomicU64 = AtomicU64::new(1);
static CUSTOM_REV: AtomicU64 = AtomicU64::new(1);

/// 进程内 `pinned.toml` 写入版本号（用于子毫秒级跨模块双向同步与刷新）。
pub fn pinned_revision() -> u64 {
    PINNED_REV.load(Ordering::Acquire)
}

/// 进程内 `custom.toml` 写入版本号（用于设置页/引导页可视化增删后即时刷新收藏夹）。
pub fn custom_revision() -> u64 {
    CUSTOM_REV.load(Ordering::Acquire)
}

pub const PINNED_FILE: &str = "pinned.toml";
pub const CUSTOM_FILE: &str = "custom.toml";
pub const MEDIA_DIR: &str = "media";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FavoriteKind {
    Url,
    Path,
    Snippet,
    Image,
    Files,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinnedFavorite {
    pub id: String,
    pub kind: FavoriteKind,
    pub title: String,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub file_paths: Vec<String>,
    #[serde(default)]
    pub image_path: Option<String>,
    #[serde(default)]
    pub image_width: Option<u32>,
    #[serde(default)]
    pub image_height: Option<u32>,
    #[serde(default)]
    pub image_size: Option<u64>,
    #[serde(default)]
    pub alias: Option<String>,
    #[serde(default)]
    pub pinned_at: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct PinnedFileDoc {
    #[serde(default)]
    items: Vec<PinnedFavorite>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomFavorite {
    pub title: String,
    pub kind: FavoriteKind,
    pub target: String,
    #[serde(default)]
    pub alias: Option<String>,
    #[serde(default)]
    pub browser: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct CustomFileDoc {
    #[serde(default)]
    favorites: Vec<CustomFavorite>,
}

/// 解析 `<storage_root>/favorites` 目录（模块存储根位于 `<storage_root>/modules/<id>/data`，
/// 本助手统一回退到共享 `<storage_root>/favorites`）。
pub fn favorites_dir(storage_root: &Path) -> PathBuf {
    storage_root.join("favorites")
}

/// 从任意模块的 `storage.data` (`<root>/modules/<id>/data`) 推导出共享 `<root>/favorites`。
pub fn favorites_dir_from_module_data(module_data_dir: &Path) -> PathBuf {
    module_data_dir
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .map(favorites_dir)
        .unwrap_or_else(|| module_data_dir.join("favorites"))
}

pub fn pinned_path(fav_dir: &Path) -> PathBuf {
    fav_dir.join(PINNED_FILE)
}

pub fn custom_path(fav_dir: &Path) -> PathBuf {
    fav_dir.join(CUSTOM_FILE)
}

pub fn media_dir(fav_dir: &Path) -> PathBuf {
    fav_dir.join(MEDIA_DIR)
}

pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 为剪贴板内容生成稳定短 ID（用于去重与双向收藏同步）。
pub fn stable_content_id(prefix: &str, payload: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(prefix.as_bytes());
    hasher.update(b"\0");
    hasher.update(payload);
    let digest = hasher.finalize();
    let hex: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    format!("{prefix}-{hex}")
}

pub fn load_pinned(fav_dir: &Path) -> Vec<PinnedFavorite> {
    load_pinned_checked(fav_dir).unwrap_or_default()
}

/// 严格读取 `pinned.toml`：文件不存在或为空返回空列表；
/// 若文件存在但解析失败，返回 `InvalidData` 拒绝后续写入，绝不覆盖用户损坏的原文件。
pub fn load_pinned_checked(fav_dir: &Path) -> std::io::Result<Vec<PinnedFavorite>> {
    let path = pinned_path(fav_dir);
    let raw = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    if raw.trim().is_empty() {
        return Ok(Vec::new());
    }
    toml::from_str::<PinnedFileDoc>(&raw)
        .map(|d| d.items)
        .map_err(|e| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("pinned.toml 已损坏，已暂停写入以保护原文件: {e}"),
            )
        })
}

pub fn save_pinned(fav_dir: &Path, items: &[PinnedFavorite]) -> std::io::Result<()> {
    std::fs::create_dir_all(fav_dir)?;
    let doc = PinnedFileDoc {
        items: items.to_vec(),
    };
    let text = toml::to_string_pretty(&doc).map_err(std::io::Error::other)?;
    atomic_write(&pinned_path(fav_dir), text.as_bytes())?;
    PINNED_REV.fetch_add(1, Ordering::Release);
    Ok(())
}

/// 置顶或更新一条收藏项；若已存在同 `id` 则更新并移到顶部（Single-Writer 串行化）。
pub fn upsert_pinned(fav_dir: &Path, item: PinnedFavorite) -> std::io::Result<()> {
    let _guard = PINNED_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut items = load_pinned_checked(fav_dir)?;
    items.retain(|existing| existing.id != item.id);
    items.insert(0, item);
    save_pinned(fav_dir, &items)
}

/// 移除一条置顶收藏项；返回是否命中移除（Single-Writer 串行化）。
pub fn remove_pinned(fav_dir: &Path, id: &str) -> std::io::Result<bool> {
    let _guard = PINNED_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut items = load_pinned_checked(fav_dir)?;
    let before = items.len();
    items.retain(|existing| existing.id != id);
    if items.len() == before {
        return Ok(false);
    }
    save_pinned(fav_dir, &items)?;
    Ok(true)
}

/// 更新一条置顶收藏项的别名（`None` 或空串表示清除别名，Single-Writer 串行化）。
pub fn update_pinned_alias(
    fav_dir: &Path,
    id: &str,
    alias: Option<String>,
) -> std::io::Result<bool> {
    let _guard = PINNED_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut items = load_pinned_checked(fav_dir)?;
    let normalized = alias
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let mut updated = false;
    for item in &mut items {
        if item.id == id {
            item.alias = normalized.clone();
            updated = true;
            break;
        }
    }
    if !updated {
        return Ok(false);
    }
    save_pinned(fav_dir, &items)?;
    Ok(true)
}

/// 将图片副本保留到 `<fav_dir>/media/<id>.png`，避免剪贴板过期清理删掉收藏图片。
pub fn retain_favorite_image(fav_dir: &Path, id: &str, src: &Path) -> std::io::Result<PathBuf> {
    let dir = media_dir(fav_dir);
    std::fs::create_dir_all(&dir)?;
    let mut safe_id: String = id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    if safe_id.is_empty() {
        safe_id = stable_content_id("img", id.as_bytes());
    }
    let dst = dir.join(format!("{safe_id}.png"));
    if src != dst {
        std::fs::copy(src, &dst)?;
    }
    Ok(dst)
}

const CUSTOM_SEED: &str = r#"# sakana 统一收藏夹（自定义条目）
# 保存后下一次搜索立即生效，无需重启。
# 支持类型：kind = "url" | "path" | "snippet"
#
# 示例：
# [[favorites]]
# title = "GitHub"
# kind = "url"
# target = "https://github.com"
# alias = "gh"
#
# [[favorites]]
# title = "项目目录"
# kind = "path"
# target = "~/Projects"
# alias = "proj"
#
# [[favorites]]
# title = "常用邮箱"
# kind = "snippet"
# target = "you@example.com"
# alias = "mail"

favorites = []
"#;

pub fn ensure_custom_seeded(fav_dir: &Path) -> PathBuf {
    let path = custom_path(fav_dir);
    if !path.exists() {
        let _ = std::fs::create_dir_all(fav_dir);
        let _ = atomic_write(&path, CUSTOM_SEED.as_bytes());
    }
    path
}

pub fn load_custom(fav_dir: &Path) -> Vec<CustomFavorite> {
    load_custom_checked(fav_dir).unwrap_or_default()
}

/// 严格读取 `custom.toml`：不存在或空白返回空列表；解析损坏时返回 `InvalidData` 停写保护原字节。
pub fn load_custom_checked(fav_dir: &Path) -> std::io::Result<Vec<CustomFavorite>> {
    let path = custom_path(fav_dir);
    let raw = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    if raw.trim().is_empty() {
        return Ok(Vec::new());
    }
    toml::from_str::<CustomFileDoc>(&raw)
        .map(|d| d.favorites)
        .map_err(|e| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("custom.toml 已损坏，已暂停写入以保护原文件: {e}"),
            )
        })
}

pub fn save_custom(fav_dir: &Path, items: &[CustomFavorite]) -> std::io::Result<()> {
    std::fs::create_dir_all(fav_dir)?;
    let doc = CustomFileDoc {
        favorites: items.to_vec(),
    };
    let text = toml::to_string_pretty(&doc).map_err(std::io::Error::other)?;
    atomic_write(&custom_path(fav_dir), text.as_bytes())?;
    CUSTOM_REV.fetch_add(1, Ordering::Release);
    Ok(())
}

/// 新增或更新一条自定义收藏项（Single-Writer 串行化 + `fsync` 原子落盘 + 坏文件免疫）。
pub fn upsert_custom(fav_dir: &Path, mut item: CustomFavorite) -> std::io::Result<()> {
    item.title = item.title.trim().to_string();
    item.target = item.target.trim().to_string();
    item.alias = item
        .alias
        .map(|a| a.trim().to_string())
        .filter(|a| !a.is_empty());
    if item.title.is_empty() || item.target.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "收藏标题与目标内容均不能为空",
        ));
    }
    let _guard = CUSTOM_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut items = load_custom_checked(fav_dir)?;
    items.retain(|existing| {
        !(existing.title.eq_ignore_ascii_case(&item.title) && existing.target == item.target)
    });
    items.insert(0, item);
    save_custom(fav_dir, &items)
}

/// 原地更新一条自定义收藏项（编辑标题/类型/目标/别名时保持列表顺序，Single-Writer + 坏文件免疫）。
pub fn replace_custom(
    fav_dir: &Path,
    old_title: &str,
    old_target: &str,
    mut new_item: CustomFavorite,
) -> std::io::Result<()> {
    new_item.title = new_item.title.trim().to_string();
    new_item.target = new_item.target.trim().to_string();
    new_item.alias = new_item
        .alias
        .map(|a| a.trim().to_string())
        .filter(|a| !a.is_empty());
    if new_item.title.is_empty() || new_item.target.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "收藏标题与目标内容均不能为空",
        ));
    }
    let _guard = CUSTOM_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut items = load_custom_checked(fav_dir)?;
    if let Some(pos) = items
        .iter()
        .position(|existing| existing.title == old_title && existing.target == old_target)
    {
        items[pos] = new_item;
    } else {
        items.insert(0, new_item);
    }
    save_custom(fav_dir, &items)
}

/// 移除一条自定义收藏项（按标题 + 目标匹配，Single-Writer 串行化）。
pub fn remove_custom(fav_dir: &Path, title: &str, target: &str) -> std::io::Result<bool> {
    let _guard = CUSTOM_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut items = load_custom_checked(fav_dir)?;
    let before = items.len();
    items.retain(|existing| !(existing.title == title && existing.target == target));
    if items.len() == before {
        return Ok(false);
    }
    save_custom(fav_dir, &items)?;
    Ok(true)
}

fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("toml.{}.{seq}.tmp", std::process::id()));
    let write_res = (|| -> std::io::Result<()> {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_upsert_and_remove_roundtrip() {
        let dir =
            std::env::temp_dir().join(format!("sakana-fav-store-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let item = PinnedFavorite {
            id: stable_content_id("text", b"hello sakana"),
            kind: FavoriteKind::Snippet,
            title: "hello sakana".into(),
            content: "hello sakana".into(),
            file_paths: Vec::new(),
            image_path: None,
            image_width: None,
            image_height: None,
            image_size: None,
            alias: Some("hi".into()),
            pinned_at: 12345,
        };
        upsert_pinned(&dir, item.clone()).unwrap();
        let loaded = load_pinned(&dir);
        assert_eq!(loaded, vec![item.clone()]);

        // 更新并清空别名
        let rev_before = pinned_revision();
        assert!(update_pinned_alias(&dir, &item.id, Some("  greet  ".into())).unwrap());
        assert!(pinned_revision() > rev_before);
        assert_eq!(load_pinned(&dir)[0].alias.as_deref(), Some("greet"));

        assert!(update_pinned_alias(&dir, &item.id, Some("   ".into())).unwrap());
        assert_eq!(load_pinned(&dir)[0].alias, None);

        assert!(remove_pinned(&dir, &item.id).unwrap());
        assert!(!remove_pinned(&dir, &item.id).unwrap());
        assert!(!update_pinned_alias(&dir, &item.id, Some("nope".into())).unwrap());
        assert!(load_pinned(&dir).is_empty());

        // 空白文件视为合法空收藏列表
        std::fs::write(pinned_path(&dir), "   \n\t  ").unwrap();
        assert!(load_pinned_checked(&dir).unwrap().is_empty());
        assert!(now_unix_secs() > 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn retain_favorite_image_and_dir_helpers_cover_edge_paths() {
        let dir =
            std::env::temp_dir().join(format!("sakana-fav-media-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let nested = dir.join("modules").join("clipboard").join("data");
        assert_eq!(
            favorites_dir_from_module_data(&nested),
            dir.join("favorites")
        );
        assert_eq!(
            favorites_dir_from_module_data(Path::new("shallow")),
            PathBuf::from("shallow/favorites")
        );

        let src = dir.join("src.png");
        let payload = b"\x89PNG\r\n\x1a\nfake-image";
        std::fs::write(&src, payload).unwrap();

        let kept = retain_favorite_image(&dir, "img-01_ok", &src).unwrap();
        assert_eq!(kept, media_dir(&dir).join("img-01_ok.png"));
        assert_eq!(std::fs::read(&kept).unwrap(), payload);

        // 同路径复用分支（src == dst）与全非法字符 ID 回退分支
        let same = retain_favorite_image(&dir, "img-01_ok", &kept).unwrap();
        assert_eq!(same, kept);
        let fallback = retain_favorite_image(&dir, "///...", &src).unwrap();
        assert!(fallback.exists());
        assert_eq!(std::fs::read(&fallback).unwrap(), payload);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn custom_seed_parses_cleanly() {
        let dir =
            std::env::temp_dir().join(format!("sakana-fav-custom-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = ensure_custom_seeded(&dir);
        assert!(path.exists());
        assert!(load_custom(&dir).is_empty());

        let rev_before = custom_revision();
        let entry = CustomFavorite {
            title: "  GitHub ".into(),
            kind: FavoriteKind::Url,
            target: " https://github.com ".into(),
            alias: Some("  gh ".into()),
            browser: None,
        };
        upsert_custom(&dir, entry).unwrap();
        assert!(custom_revision() > rev_before);
        let loaded = load_custom(&dir);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].title, "GitHub");
        assert_eq!(loaded[0].target, "https://github.com");
        assert_eq!(loaded[0].alias.as_deref(), Some("gh"));

        assert!(remove_custom(&dir, "GitHub", "https://github.com").unwrap());
        assert!(!remove_custom(&dir, "GitHub", "https://github.com").unwrap());
        assert!(load_custom(&dir).is_empty());

        // 原地编辑自定义收藏项保留顺序并原子持久化
        upsert_custom(
            &dir,
            CustomFavorite {
                title: "Old".into(),
                kind: FavoriteKind::Url,
                target: "https://old.example".into(),
                alias: Some("o".into()),
                browser: None,
            },
        )
        .unwrap();
        replace_custom(
            &dir,
            "Old",
            "https://old.example",
            CustomFavorite {
                title: "New".into(),
                kind: FavoriteKind::Path,
                target: "~/Projects".into(),
                alias: Some("proj".into()),
                browser: None,
            },
        )
        .unwrap();
        let after_edit = load_custom(&dir);
        assert_eq!(after_edit.len(), 1);
        assert_eq!(after_edit[0].title, "New");
        assert_eq!(after_edit[0].kind, FavoriteKind::Path);
        assert_eq!(after_edit[0].alias.as_deref(), Some("proj"));
        assert!(
            replace_custom(
                &dir,
                "New",
                "~/Projects",
                CustomFavorite {
                    title: " ".into(),
                    kind: FavoriteKind::Url,
                    target: "x".into(),
                    alias: None,
                    browser: None,
                },
            )
            .is_err()
        );
        assert!(remove_custom(&dir, "New", "~/Projects").unwrap());
        assert!(
            upsert_custom(
                &dir,
                CustomFavorite {
                    title: " ".into(),
                    kind: FavoriteKind::Snippet,
                    target: "x".into(),
                    alias: None,
                    browser: None,
                },
            )
            .is_err()
        );

        // 损坏 custom.toml 拒绝覆写原字节
        let corrupt = b"[[favorites]\nbroken = [unclosed\x00";
        std::fs::write(&path, corrupt).unwrap();
        assert!(
            upsert_custom(
                &dir,
                CustomFavorite {
                    title: "Ok".into(),
                    kind: FavoriteKind::Snippet,
                    target: "val".into(),
                    alias: None,
                    browser: None,
                },
            )
            .is_err()
        );
        assert_eq!(std::fs::read(&path).unwrap(), corrupt);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_pinned_file_is_never_overwritten_on_mutation() {
        let dir =
            std::env::temp_dir().join(format!("sakana-fav-corrupt-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let corrupt_bytes = b"[[items]\nbroken = [unclosed\x00";
        let path = pinned_path(&dir);
        std::fs::write(&path, corrupt_bytes).unwrap();

        let item = PinnedFavorite {
            id: "pin-x".into(),
            kind: FavoriteKind::Snippet,
            title: "t".into(),
            content: "c".into(),
            file_paths: Vec::new(),
            image_path: None,
            image_width: None,
            image_height: None,
            image_size: None,
            alias: None,
            pinned_at: 1,
        };
        assert!(upsert_pinned(&dir, item).is_err());
        assert!(update_pinned_alias(&dir, "pin-x", Some("a".into())).is_err());
        assert!(remove_pinned(&dir, "pin-x").is_err());
        assert_eq!(
            std::fs::read(&path).unwrap(),
            corrupt_bytes,
            "corrupt pinned.toml bytes must NEVER be overwritten"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
