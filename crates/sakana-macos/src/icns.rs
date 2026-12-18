//! 纯 Rust `.icns` 图标提取与缩放（零 unsafe，macOS / Linux 均可单测，带解压缩炸弹上限）。
//!
//! 现代 macOS `.app` 图标在 `.icns` 容器中以标准 PNG 块存储（`ic07` 128px、`ic11` 64px、
//! `ic08` 256px、`ic12` 128px@2x、`ic09` 512px、`ic10` 1024px 等）。本模块优先挑最接近目标尺寸的
//! PNG 块，解码后缩放到 64×64 RGBA8，兼顾 Retina 清晰度与低内存占用（约 16 KB/张）。

#![forbid(unsafe_code)]

use image::imageops::FilterType;
use image::{ImageReader, Limits};
use sakana_protocol::IconImage;
use std::io::Cursor;
use std::path::Path;
use std::sync::Arc;

const PNG_SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
const MAX_ICON_FILE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_ICON_DIM: u32 = 4096;
const MAX_DECODE_ALLOC_BYTES: u64 = 64 * 1024 * 1024;

/// 偏好块优先级：最贴近 64–128px 的 PNG 块优先，避免解码 1024px 大图浪费内存。
const PREFERRED_CHUNKS: &[[u8; 4]] = &[
    *b"ic07", // 128x128
    *b"ic12", // 64x64@2x (128x128)
    *b"ic11", // 32x32@2x (64x64)
    *b"ic08", // 256x256
    *b"ic13", // 128x128@2x (256x256)
    *b"ic09", // 512x512
    *b"ic14", // 256x256@2x (512x512)
    *b"ic10", // 1024x1024
    *b"icp6", // 64x64
    *b"icp5", // 32x32
];

/// 从 `.icns` 字节流中提取最佳 PNG 块（抗畸形块、整数溢出与越界切片）。
pub fn extract_best_png(icns_bytes: &[u8]) -> Option<&[u8]> {
    if icns_bytes.len() < 8 || &icns_bytes[0..4] != b"icns" {
        return None;
    }
    let total_len = u32::from_be_bytes(icns_bytes[4..8].try_into().ok()?) as usize;
    let limit = total_len.min(icns_bytes.len());
    let mut offset = 8usize;
    let mut chunks: Vec<([u8; 4], &[u8])> = Vec::new();
    while let Some(header_end) = offset.checked_add(8)
        && header_end <= limit
    {
        let kind: [u8; 4] = icns_bytes[offset..offset + 4].try_into().ok()?;
        let len = u32::from_be_bytes(icns_bytes[offset + 4..header_end].try_into().ok()?) as usize;
        let Some(chunk_end) = offset.checked_add(len) else {
            break;
        };
        if len < 8 || chunk_end > limit {
            break;
        }
        let payload = &icns_bytes[header_end..chunk_end];
        if payload.len() >= PNG_SIG.len() && &payload[..8] == PNG_SIG {
            chunks.push((kind, payload));
        }
        offset = chunk_end;
    }
    for wanted in PREFERRED_CHUNKS {
        if let Some((_, data)) = chunks.iter().find(|(k, _)| k == wanted) {
            return Some(data);
        }
    }
    chunks.first().map(|(_, data)| *data)
}

/// 读取 `.icns`（或直接 PNG）文件，解码并缩放到 `target_size × target_size` 的 RGBA8 `IconImage`。
pub fn load_icon_rgba(path: &Path, target_size: u32) -> Option<IconImage> {
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() > MAX_ICON_FILE_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    let png_slice = if bytes.starts_with(b"icns") {
        extract_best_png(&bytes)?
    } else {
        bytes.as_slice()
    };
    decode_and_resize_rgba(png_slice, target_size)
}

/// 将任意编码图片字节解码为不超过 `target_size` 的等比缩放 RGBA8（带维度与内存上限防 OOM）。
pub fn decode_and_resize_rgba(encoded: &[u8], target_size: u32) -> Option<IconImage> {
    if target_size == 0 || encoded.is_empty() {
        return None;
    }
    let mut reader = ImageReader::new(Cursor::new(encoded))
        .with_guessed_format()
        .ok()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_ICON_DIM);
    limits.max_image_height = Some(MAX_ICON_DIM);
    limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);
    reader.limits(limits);
    let img = reader.decode().ok()?;
    let resized = if img.width() > target_size || img.height() > target_size {
        img.resize(target_size, target_size, FilterType::Triangle)
    } else {
        img
    };
    let rgba = resized.to_rgba8();
    let (w, h) = rgba.dimensions();
    Some(IconImage::new(Arc::from(rgba.into_raw()), w, h))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageFormat, RgbaImage};

    fn make_png(size: u32) -> Vec<u8> {
        let img = RgbaImage::from_pixel(size, size, image::Rgba([0x3b, 0x82, 0xf6, 0xff]));
        let mut out = Cursor::new(Vec::new());
        img.write_to(&mut out, ImageFormat::Png).unwrap();
        out.into_inner()
    }

    #[test]
    fn extracts_preferred_png_chunk_from_icns() {
        let png128 = make_png(128);
        let png512 = make_png(512);
        let mut icns = Vec::new();
        icns.extend_from_slice(b"icns");
        let total = 8 + (8 + png512.len()) + (8 + png128.len());
        icns.extend_from_slice(&(total as u32).to_be_bytes());
        icns.extend_from_slice(b"ic09");
        icns.extend_from_slice(&((8 + png512.len()) as u32).to_be_bytes());
        icns.extend_from_slice(&png512);
        icns.extend_from_slice(b"ic07");
        icns.extend_from_slice(&((8 + png128.len()) as u32).to_be_bytes());
        icns.extend_from_slice(&png128);

        let picked = extract_best_png(&icns).unwrap();
        assert_eq!(picked, png128.as_slice());

        let icon = decode_and_resize_rgba(picked, 64).unwrap();
        assert_eq!((icon.width, icon.height), (64, 64));
        assert_eq!(icon.rgba.len(), 64 * 64 * 4);
    }

    #[test]
    fn fuzz_malformed_icns_and_png_buffers_never_panic() {
        let mut state: u64 = 0x1C05_F022_1234_5678;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };

        // 明确边界：溢出块长、0 长块、截断头、超大声明尺寸
        let crafted: &[&[u8]] = &[
            b"",
            b"icns",
            b"icns\xff\xff\xff\xff",
            b"icns\x00\x00\x00\x18ic07\x00\x00\x00\x00\x89PNG\r\n\x1a\n",
            b"icns\x00\x00\x00\x20ic07\xff\xff\xff\xff\x89PNG\r\n\x1a\n12345678",
            b"icns\x00\x00\x00\x18ic07\x00\x00\x00\x07\x89PNG\r\n\x1a\n",
            b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x01\x00\x00\x00\x01\x00\x00\x08\x06\x00\x00\x00",
        ];
        for buf in crafted {
            let _ = extract_best_png(buf);
            let _ = decode_and_resize_rgba(buf, 64);
        }

        for _ in 0..400 {
            let len = (next() as usize) % 256;
            let mut buf = Vec::with_capacity(len + 8);
            if next() & 1 == 0 {
                buf.extend_from_slice(b"icns");
            }
            for _ in 0..len {
                buf.push((next() & 0xff) as u8);
            }
            if let Some(png) = extract_best_png(&buf) {
                let _ = decode_and_resize_rgba(png, 64);
            }
            let _ = decode_and_resize_rgba(&buf, 64);
        }
    }
}
