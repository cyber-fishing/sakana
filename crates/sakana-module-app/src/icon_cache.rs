//! 应用图标磁盘缓存 + 内存有界 LRU（64px，最多 96 张 ≈ 1.5 MB）。
//!
//! `present()` 永远零 IO：未命中时只投递一次异步提取请求，提取完成后通过
//! `ModuleEvent::PresentationInvalidated` 通知 UI 重画。

use image::{ImageFormat, RgbaImage};
use sakana_macos::icns;
use sakana_protocol::{IconImage, ItemId, ModuleEvent, ModuleEventSink};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};

/// 图标缩放边长（64×64×4 = 16 KB，2× Retina 下 32pt 槽位完全清晰）。
pub const ICON_SIZE: u32 = 64;
/// 内存图标槽位上限：96 × 16 KB ≈ 1.5 MB，绝不无限膨胀。
const MEMORY_CACHE_CAP: usize = 96;

struct IconTask {
    item_id: ItemId,
    cache_key: String,
    source_path: PathBuf,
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

    fn insert(&mut self, key: String, icon: Option<IconImage>) {
        self.in_flight.remove(&key);
        if !self.entries.contains_key(&key) {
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
}

impl AppIconStore {
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(CacheState::new())),
            tx: Mutex::new(None),
        }
    }

    pub fn start(&self, cache_dir: PathBuf, events: ModuleEventSink) {
        let _ = std::fs::create_dir_all(&cache_dir);
        let (tx, rx) = mpsc::channel::<IconTask>();
        *self.tx.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
        let state = Arc::clone(&self.state);
        let _ = std::thread::Builder::new()
            .name("sakana-app-icons".into())
            .spawn(move || {
                while let Ok(task) = rx.recv() {
                    let icon = load_or_extract(&cache_dir, &task.cache_key, &task.source_path);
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
            });
    }

    pub fn stop(&self) {
        *self.tx.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .trim_memory();
    }

    /// 零 IO 查询：命中直接返回复用 `Arc`；未命中时异步排队一次提取。
    pub fn get_or_request(
        &self,
        item_id: ItemId,
        cache_key: &str,
        source_path: Option<&Path>,
    ) -> Option<IconImage> {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = guard.entries.get(cache_key) {
            return hit.clone();
        }
        let src = source_path?;
        if guard.in_flight.insert(cache_key.to_string()) {
            drop(guard);
            if let Some(tx) = self.tx.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                let _ = tx.send(IconTask {
                    item_id,
                    cache_key: cache_key.to_string(),
                    source_path: src.to_path_buf(),
                });
            }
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

fn load_or_extract(cache_dir: &Path, cache_key: &str, source_path: &Path) -> Option<IconImage> {
    let cached = cache_file_path(cache_dir, cache_key);
    if cached.is_file()
        && let Ok(bytes) = std::fs::read(&cached)
        && let Some(icon) = icns::decode_and_resize_rgba(&bytes, ICON_SIZE)
    {
        return Some(icon);
    }
    let icon = icns::load_icon_rgba(source_path, ICON_SIZE)?;
    if let Some(img) = RgbaImage::from_raw(icon.width, icon.height, icon.rgba.to_vec()) {
        let tmp = cached.with_extension("png.tmp");
        if img.save_with_format(&tmp, ImageFormat::Png).is_ok() {
            let _ = std::fs::rename(&tmp, &cached);
        }
    }
    Some(icon)
}
