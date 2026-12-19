//! 剪贴板图片低内存管线（参考 Wox `image_helper.go`）。
//!
//! - 捕获时大图直接由原生层流式落盘（`StagedFile`）；
//! - 超过 `LARGE_IMAGE_PIXELS`（1M 像素）时优先调短命子进程 `--helper-image-thumb` 生成
//!   原图 PNG + 360px 预览 PNG + 64px 列表图标 PNG，解码内存随子进程退出立刻还给 OS；
//! - 主进程内仅缓存极少量 64px 列表图标与 360px 预览图（容量硬上限，关窗/休眠立刻清空）。

use image::imageops::FilterType;
use image::{DynamicImage, ImageFormat, ImageReader, Limits};
use sakana_macos::pasteboard::CapturedImagePayload;
use sakana_protocol::IconImage;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

static IMG_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

pub const HELPER_FLAG: &str = "--helper-image-thumb";
const LARGE_IMAGE_PIXELS: u64 = 1_000_000;
const HELPER_TIMEOUT_MS: u64 = 5_000;
const MAX_IMAGE_DIM: u32 = 16_384;
const MAX_DECODE_ALLOC_BYTES: u64 = 128 * 1024 * 1024;
pub const ICON_THUMB_SIZE: u32 = 64;
pub const PREVIEW_MAX_WIDTH: u32 = 360;
#[cfg(not(test))]
const MEMORY_THUMB_CAP: usize = 32;
#[cfg(test)]
const MEMORY_THUMB_CAP: usize = 4;

fn decode_bounded_image(encoded: &[u8]) -> Result<DynamicImage, String> {
    let mut reader = ImageReader::new(Cursor::new(encoded))
        .with_guessed_format()
        .map_err(|e| format!("识别图片格式失败: {e}"))?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_DIM);
    limits.max_image_height = Some(MAX_IMAGE_DIM);
    limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);
    reader.limits(limits);
    reader.decode().map_err(|e| format!("解码图片失败: {e}"))
}

/// 短命缩略图子进程执行结果（用于 G4 真实状态投影与边覆盖审计）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThumbHelperOutcome {
    NotUsed,
    Succeeded,
    FallbackOrError,
}

#[derive(Clone, Debug)]
pub struct PreparedImage {
    pub content_hash: String,
    pub image_path: PathBuf,
    pub preview_path: PathBuf,
    pub icon_path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub file_size: u64,
    pub thumb_helper: ThumbHelperOutcome,
}

/// 在子进程入口被 `sakana --helper-image-thumb <src> <dst_img> <dst_preview> <dst_icon>` 调用。
pub fn run_image_thumb_helper(args: &[String]) -> Result<(), String> {
    if args.len() < 4 {
        return Err("helper args: <src> <dst_img> <dst_preview> <dst_icon>".into());
    }
    let src = Path::new(&args[0]);
    let dst_img = Path::new(&args[1]);
    let dst_preview = Path::new(&args[2]);
    let dst_icon = Path::new(&args[3]);
    let bytes = std::fs::read(src).map_err(|e| format!("read src: {e}"))?;
    let (w, h, size) = write_image_variants(&bytes, dst_img, dst_preview, dst_icon)?;
    println!("{w} {h} {size}");
    Ok(())
}

/// 为一条捕获的剪贴板图片准备磁盘文件（原图 + 预览 + 图标），不把整张解码位图留在主进程。
pub fn prepare_captured_image(
    media_dir: &Path,
    id: &str,
    payload: CapturedImagePayload,
    hint_width: u32,
    hint_height: u32,
) -> Result<PreparedImage, String> {
    prepare_captured_image_with_helper(media_dir, id, payload, hint_width, hint_height, None)
        .map_err(|(_, e)| e)
}

/// 同 [`prepare_captured_image`]，支持显式指定 `--helper-image-thumb` 可执行文件并在错误时返回是否进入过子进程分支。
pub fn prepare_captured_image_with_helper(
    media_dir: &Path,
    id: &str,
    payload: CapturedImagePayload,
    hint_width: u32,
    hint_height: u32,
    helper_exe: Option<&Path>,
) -> Result<PreparedImage, (ThumbHelperOutcome, String)> {
    std::fs::create_dir_all(media_dir).map_err(|e| (ThumbHelperOutcome::NotUsed, e.to_string()))?;
    let image_path = media_dir.join(format!("{id}.png"));
    let preview_path = media_dir.join(format!("{id}_preview.png"));
    let icon_path = media_dir.join(format!("{id}_icon.png"));

    let (source_path, cleanup_stage, raw_opt) = match payload {
        CapturedImagePayload::StagedFile(p) => (Some(p), true, None),
        CapturedImagePayload::InMemory(bytes) => (None, false, Some(bytes)),
    };

    let content_hash = match (&source_path, &raw_opt) {
        (Some(p), _) => sha256_file(p).map_err(|e| (ThumbHelperOutcome::NotUsed, e))?,
        (None, Some(b)) => sha256_bytes(b),
        _ => return Err((ThumbHelperOutcome::NotUsed, "空图片载荷".into())),
    };

    let is_large = u64::from(hint_width) * u64::from(hint_height) >= LARGE_IMAGE_PIXELS;
    let mut thumb_helper = ThumbHelperOutcome::NotUsed;
    let res = if is_large && let Some(stage_p) = &source_path {
        match run_subprocess_helper(helper_exe, stage_p, &image_path, &preview_path, &icon_path) {
            Ok(dims) => {
                thumb_helper = ThumbHelperOutcome::Succeeded;
                Ok(dims)
            }
            Err(_) => {
                thumb_helper = ThumbHelperOutcome::FallbackOrError;
                std::fs::read(stage_p)
                    .map_err(|e| e.to_string())
                    .and_then(|bytes| {
                        write_image_variants(&bytes, &image_path, &preview_path, &icon_path)
                    })
            }
        }
    } else if let Some(bytes) = raw_opt {
        write_image_variants(&bytes, &image_path, &preview_path, &icon_path)
    } else if let Some(stage_p) = &source_path {
        let bytes =
            std::fs::read(stage_p).map_err(|e| (ThumbHelperOutcome::NotUsed, e.to_string()))?;
        write_image_variants(&bytes, &image_path, &preview_path, &icon_path)
    } else {
        Err("空图片载荷".into())
    };

    if cleanup_stage && let Some(p) = source_path {
        let _ = std::fs::remove_file(p);
    }

    let (width, height, file_size) = res.map_err(|e| (thumb_helper, e))?;
    Ok(PreparedImage {
        content_hash,
        image_path,
        preview_path,
        icon_path,
        width,
        height,
        file_size,
        thumb_helper,
    })
}

fn run_subprocess_helper(
    helper_exe: Option<&Path>,
    src: &Path,
    dst_img: &Path,
    dst_preview: &Path,
    dst_icon: &Path,
) -> Result<(u32, u32, u64), String> {
    let exe = match helper_exe {
        Some(p) => p.to_path_buf(),
        None => std::env::current_exe().map_err(|e| e.to_string())?,
    };
    let mut child = Command::new(exe)
        .arg(HELPER_FLAG)
        .arg(src)
        .arg(dst_img)
        .arg(dst_preview)
        .arg(dst_icon)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;

    let deadline = Instant::now() + Duration::from_millis(HELPER_TIMEOUT_MS);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => {
                let output = child.wait_with_output().map_err(|e| e.to_string())?;
                if !output.status.success() {
                    return Err(String::from_utf8_lossy(&output.stderr).into_owned());
                }
                let stdout = String::from_utf8_lossy(&output.stdout);
                let mut parts = stdout.split_whitespace();
                let w: u32 = parts.next().and_then(|s| s.parse().ok()).ok_or("bad w")?;
                let h: u32 = parts.next().and_then(|s| s.parse().ok()).ok_or("bad h")?;
                let sz: u64 = parts.next().and_then(|s| s.parse().ok()).ok_or("bad sz")?;
                return Ok((w, h, sz));
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("thumbnail helper timed out".into());
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(e) => return Err(e.to_string()),
        }
    }
}

fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let seq = IMG_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("png.{}.{seq}.tmp", std::process::id()));
    let res = (|| -> std::io::Result<()> {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.to_string());
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.to_string());
    }
    Ok(())
}

fn atomic_save_png(path: &Path, img: &DynamicImage) -> Result<(), String> {
    let mut buf = Vec::new();
    let mut cursor = Cursor::new(&mut buf);
    img.write_to(&mut cursor, ImageFormat::Png)
        .map_err(|e| e.to_string())?;
    atomic_write_bytes(path, &buf)
}

pub fn write_image_variants(
    encoded: &[u8],
    dst_img: &Path,
    dst_preview: &Path,
    dst_icon: &Path,
) -> Result<(u32, u32, u64), String> {
    let img = decode_bounded_image(encoded)?;
    let (w, h) = (img.width(), img.height());

    // 若本身就是标准 PNG 直接原子落盘，省一次重编码 CPU 与峰值内存。
    if encoded.starts_with(b"\x89PNG\r\n\x1a\n") {
        atomic_write_bytes(dst_img, encoded)?;
    } else {
        atomic_save_png(dst_img, &img)?;
    }
    let file_size = std::fs::metadata(dst_img).map(|m| m.len()).unwrap_or(0);

    let preview = if w > PREVIEW_MAX_WIDTH {
        let new_h = ((u64::from(h) * u64::from(PREVIEW_MAX_WIDTH)) / u64::from(w.max(1))) as u32;
        img.resize(PREVIEW_MAX_WIDTH, new_h.max(1), FilterType::Triangle)
    } else {
        img.clone()
    };
    let _ = atomic_save_png(dst_preview, &preview);

    let icon = preview.resize(ICON_THUMB_SIZE, ICON_THUMB_SIZE, FilterType::Triangle);
    let _ = atomic_save_png(dst_icon, &icon);

    Ok((w, h, file_size))
}

pub fn sha256_bytes(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    h.finalize()
        .iter()
        .take(16)
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn sha256_file(path: &Path) -> Result<String, String> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut h = Sha256::new();
    let mut buf = [0u8; 16 * 1024];
    loop {
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize()
        .iter()
        .take(16)
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// 极小容量缩略图 LRU（最多 32 张，关窗/休眠一键清零）。
#[derive(Default)]
pub struct ThumbLru {
    map: HashMap<PathBuf, IconImage>,
    order: VecDeque<PathBuf>,
}

impl ThumbLru {
    pub fn load_or_get(&mut self, path: &Path, max_side: u32) -> Option<IconImage> {
        if let Some(hit) = self.map.get(path).cloned() {
            if let Some(pos) = self.order.iter().position(|p| p == path) {
                self.order.remove(pos);
                self.order.push_back(path.to_path_buf());
            }
            return Some(hit);
        }
        let bytes = std::fs::read(path).ok()?;
        let img = decode_bounded_image(&bytes).ok()?;
        let scaled = if img.width() > max_side || img.height() > max_side {
            img.resize(max_side, max_side, FilterType::Triangle)
        } else {
            img
        };
        let rgba = scaled.to_rgba8();
        let (w, h) = rgba.dimensions();
        let icon = IconImage::new(Arc::from(rgba.into_raw()), w, h);
        if self.order.len() >= MEMORY_THUMB_CAP
            && let Some(old) = self.order.pop_front()
        {
            self.map.remove(&old);
        }
        self.order.push_back(path.to_path_buf());
        self.map.insert(path.to_path_buf(), icon.clone());
        Some(icon)
    }

    pub fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_png(w: u32, h: u32, color: [u8; 4]) -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(w, h, image::Rgba(color));
        let mut out = Vec::new();
        let mut cursor = Cursor::new(&mut out);
        img.write_to(&mut cursor, ImageFormat::Png).unwrap();
        out
    }

    #[test]
    fn image_thumb_helper_and_lru_eviction_work_deterministically() {
        assert!(run_image_thumb_helper(&[]).is_err());

        let dir = std::env::temp_dir().join(format!("sakana-img-pipe-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let src = dir.join("wide.png");
        let dst_img = dir.join("img.png");
        let dst_prev = dir.join("prev.png");
        let dst_icon = dir.join("icon.png");
        std::fs::write(&src, encode_png(480, 240, [10, 120, 220, 255])).unwrap();
        run_image_thumb_helper(&[
            src.to_string_lossy().into_owned(),
            dst_img.to_string_lossy().into_owned(),
            dst_prev.to_string_lossy().into_owned(),
            dst_icon.to_string_lossy().into_owned(),
        ])
        .unwrap();
        assert!(dst_img.exists() && dst_prev.exists() && dst_icon.exists());

        // 缩容 MEMORY_THUMB_CAP = 4 下的真实 LRU 淘汰
        let mut lru = ThumbLru::default();
        let mut paths = Vec::new();
        for i in 0..5u8 {
            let p = dir.join(format!("slot-{i}.png"));
            std::fs::write(&p, encode_png(80, 80, [i * 40, 80, 160, 255])).unwrap();
            paths.push(p);
        }
        for p in &paths[..4] {
            assert!(lru.load_or_get(p, ICON_THUMB_SIZE).is_some());
        }
        // 刷新 slot-0 使其成为最新，插入 slot-4 应淘汰最久未用的 slot-1
        assert!(lru.load_or_get(&paths[0], ICON_THUMB_SIZE).is_some());
        assert!(lru.load_or_get(&paths[4], ICON_THUMB_SIZE).is_some());
        assert_eq!(lru.map.len(), MEMORY_THUMB_CAP);
        assert!(lru.map.contains_key(&paths[0]));
        assert!(!lru.map.contains_key(&paths[1]));
        lru.clear();
        assert!(lru.map.is_empty());

        // StagedFile 准备 + 损坏字节报错
        let staged = dir.join("staged.png");
        std::fs::write(&staged, encode_png(16, 16, [200, 40, 80, 255])).unwrap();
        let prepared = prepare_captured_image(
            &dir.join("media"),
            "p1",
            CapturedImagePayload::StagedFile(staged.clone()),
            16,
            16,
        )
        .unwrap();
        assert_eq!((prepared.width, prepared.height), (16, 16));
        assert!(!staged.exists());
        assert!(
            prepare_captured_image(
                &dir.join("media"),
                "bad",
                CapturedImagePayload::InMemory(b"bad".to_vec()),
                4,
                4,
            )
            .is_err()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
