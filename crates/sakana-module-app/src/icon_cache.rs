//! 应用图标磁盘缓存 + 内存有界 LRU（64px，最多 96 张 ≈ 1.5 MB）。
//!
//! `present()` 永远零 IO：未命中时只投递一次异步提取请求，提取完成后通过
//! `ModuleEvent::PresentationInvalidated` 通知 UI 重画。

use image::{ImageFormat, RgbaImage};
use sakana_macos::{icns, icon};
use sakana_protocol::{IconImage, ItemId, ModuleEvent, ModuleEventSink};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};

static ICON_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// 图标缩放边长（64×64×4 = 16 KB，2× Retina 下 32pt 槽位完全清晰）。
pub const ICON_SIZE: u32 = 64;
/// 内存图标槽位上限：96 × 16 KB ≈ 1.5 MB（测试期缩容为 4 以快速命中淘汰路径）。
#[cfg(not(test))]
const MEMORY_CACHE_CAP: usize = 96;
#[cfg(test)]
const MEMORY_CACHE_CAP: usize = 4;

struct IconTask {
    item_id: ItemId,
    cache_key: String,
    bundle_path: PathBuf,
    icns_path: Option<PathBuf>,
}

struct CacheState {
    entries: HashMap<String, Option<IconImage>>,
    order: VecDeque<String>,
    in_flight: HashSet<String>,
}

impl CacheState {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            in_flight: HashSet::new(),
        }
    }

    fn touch(&mut self, key: &str) {
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            self.order.remove(pos);
            self.order.push_back(key.to_owned());
        }
    }

    fn insert(&mut self, key: String, icon: Option<IconImage>) {
        self.in_flight.remove(&key);
        if self.entries.contains_key(&key) {
            self.touch(&key);
        } else {
            if self.order.len() >= MEMORY_CACHE_CAP
                && let Some(evicted) = self.order.pop_front()
            {
                self.entries.remove(&evicted);
            }
            self.order.push_back(key.clone());
        }
        self.entries.insert(key, icon);
    }

    fn trim_memory(&mut self) {
        self.entries.clear();
        self.order.clear();
    }
}

pub struct AppIconStore {
    state: Arc<Mutex<CacheState>>,
    tx: Mutex<Option<mpsc::Sender<IconTask>>>,
    worker: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl AppIconStore {
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(CacheState::new())),
            tx: Mutex::new(None),
            worker: Mutex::new(None),
        }
    }

    pub fn start(&self, cache_dir: PathBuf, events: ModuleEventSink) {
        let _ = std::fs::create_dir_all(&cache_dir);
        let (tx, rx) = mpsc::channel::<IconTask>();
        *self.tx.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
        let state = Arc::clone(&self.state);
        if let Ok(handle) = std::thread::Builder::new()
            .name("sakana-app-icons".into())
            .spawn(move || {
                while let Ok(task) = rx.recv() {
                    let icon = load_or_extract(
                        &cache_dir,
                        &task.cache_key,
                        &task.bundle_path,
                        task.icns_path.as_deref(),
                    );
                    let changed = icon.is_some();
                    {
                        let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                        guard.insert(task.cache_key, icon);
                    }
                    if changed {
                        events.send(ModuleEvent::PresentationInvalidated {
                            items: vec![task.item_id],
                        });
                    }
                }
            })
        {
            *self.worker.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
        }
    }

    /// 窗口隐藏或系统内存告警时释放全部 64px 内存图标槽位。
    pub fn trim_memory(&self) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .trim_memory();
    }

    pub fn stop(&self) {
        *self.tx.lock().unwrap_or_else(|e| e.into_inner()) = None;
        if let Some(handle) = self.worker.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = handle.join();
        }
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.trim_memory();
        guard.in_flight.clear();
    }

    /// 零 IO 查询：命中直接返回复用 `Arc` 并更新 LRU；未命中时异步排队一次提取。
    /// 即使 `icns_path` 为 `None`（现代 macOS `Assets.car` 应用），也会按 `bundle_path` 调用
    /// `NSWorkspace iconForFile:` 提取系统图标。
    pub fn get_or_request(
        &self,
        item_id: ItemId,
        cache_key: &str,
        bundle_path: &Path,
        icns_path: Option<&Path>,
    ) -> Option<IconImage> {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = guard.entries.get(cache_key).cloned() {
            guard.touch(cache_key);
            return hit;
        }
        #[cfg(not(target_os = "macos"))]
        icns_path?;
        if guard.in_flight.contains(cache_key) {
            return None;
        }
        let tx = self.tx.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
        guard.in_flight.insert(cache_key.to_string());
        drop(guard);
        if tx
            .send(IconTask {
                item_id,
                cache_key: cache_key.to_string(),
                bundle_path: bundle_path.to_path_buf(),
                icns_path: icns_path.map(Path::to_path_buf),
            })
            .is_err()
        {
            self.state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .in_flight
                .remove(cache_key);
        }
        None
    }
}

fn cache_file_path(cache_dir: &Path, cache_key: &str) -> PathBuf {
    let mut hasher = Sha256::new();
    hasher.update(cache_key.as_bytes());
    let digest = hasher.finalize();
    let hex: String = digest.iter().take(10).map(|b| format!("{b:02x}")).collect();
    cache_dir.join(format!("{hex}.png"))
}

fn load_or_extract(
    cache_dir: &Path,
    cache_key: &str,
    bundle_path: &Path,
    icns_path: Option<&Path>,
) -> Option<IconImage> {
    let cached = cache_file_path(cache_dir, cache_key);
    if cached.is_file() {
        if let Ok(bytes) = std::fs::read(&cached)
            && let Some(icon) = icns::decode_and_resize_rgba(&bytes, ICON_SIZE)
            && icon::has_visible_pixels(&icon)
        {
            return Some(icon);
        }
        // 自动淘汰旧版留下的损坏/全透明空白磁盘缓存，避免永久卡死在无图状态。
        let _ = std::fs::remove_file(&cached);
    }
    let icon = icon::load_app_icon_rgba(bundle_path, icns_path, ICON_SIZE)?;
    if let Some(img) = RgbaImage::from_raw(icon.width, icon.height, icon.rgba.to_vec()) {
        let mut png_bytes = Vec::new();
        let mut cursor = Cursor::new(&mut png_bytes);
        if img.write_to(&mut cursor, ImageFormat::Png).is_ok() {
            let seq = ICON_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let tmp = cached.with_extension(format!("png.{}.{seq}.tmp", std::process::id()));
            let ok = (|| -> std::io::Result<()> {
                let mut f = std::fs::File::create(&tmp)?;
                f.write_all(&png_bytes)?;
                f.sync_all()?;
                Ok(())
            })();
            if ok.is_ok() {
                if std::fs::rename(&tmp, &cached).is_err() {
                    let _ = std::fs::remove_file(&tmp);
                }
            } else {
                let _ = std::fs::remove_file(&tmp);
            }
        }
    }
    Some(icon)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_lru_evicts_least_recently_used_and_trims() {
        let store = AppIconStore::new();
        let mk = |v: u8| Some(IconImage::new(Arc::from(vec![v; 4]), 1, 1));
        {
            let mut g = store.state.lock().unwrap();
            for i in 0..4u8 {
                g.insert(format!("k{i}"), mk(i));
            }
            // 命中 k0 后 k0 变成最新，接下来插入 k4 应淘汰 k1 而非 k0
            g.touch("k0");
            g.insert("k4".into(), mk(4));
            assert!(g.entries.contains_key("k0"));
            assert!(!g.entries.contains_key("k1"));
            assert_eq!(g.entries.len(), MEMORY_CACHE_CAP);
        }
        store.trim_memory();
        assert_eq!(store.state.lock().unwrap().entries.len(), 0);
    }
}
