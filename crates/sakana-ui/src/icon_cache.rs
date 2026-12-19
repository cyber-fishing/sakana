//! 有界 GPU 像素缓存（最多 96 槽，窗口隐藏 / 休眠 / 内存告警时一键清零）。
//!
//! 按 `Arc::as_ptr(&icon.rgba)` 指针索引并钉住 `Arc<[u8]>` 防止 ABA 复址冒名；
//! 使用 `Pixels::from_shared` 直接零拷贝共享已缓存的 `Arc<[u8]>`，既零额外内存开销，
//! 又彻底避免 `rest_after` / 隐藏唤醒 / GPU 图集整理后 `from_rgba_gpu_only` 丢失像素变空白。

use rune::Pixels;
use sakana_protocol::IconImage;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

const PIXEL_CACHE_CAP: usize = 96;

#[derive(Default)]
pub struct PixelCache {
    map: HashMap<usize, (Arc<[u8]>, Pixels)>,
    order: VecDeque<usize>,
}

impl PixelCache {
    pub fn get_or_upload(&mut self, icon: &IconImage) -> Option<Pixels> {
        let expected = (icon.width as usize)
            .checked_mul(icon.height as usize)?
            .checked_mul(4)?;
        if icon.rgba.len() != expected || icon.width == 0 || icon.height == 0 {
            return None;
        }
        let key = Arc::as_ptr(&icon.rgba) as *const u8 as usize;
        if let Some((_, pixels)) = self.map.get(&key) {
            return Some(pixels.clone());
        }
        if self.order.len() >= PIXEL_CACHE_CAP
            && let Some(evicted) = self.order.pop_front()
        {
            self.map.remove(&evicted);
        }
        let pixels = Pixels::from_shared(icon.width, icon.height, Arc::clone(&icon.rgba));
        self.order.push_back(key);
        self.map
            .insert(key, (Arc::clone(&icon.rgba), pixels.clone()));
        Some(pixels)
    }

    pub fn get(&self, icon: &IconImage) -> Option<Pixels> {
        let key = Arc::as_ptr(&icon.rgba) as *const u8 as usize;
        self.map.get(&key).map(|(_, pixels)| pixels.clone())
    }

    pub fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }
}
