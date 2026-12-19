#!/usr/bin/env python3
"""Generate macOS AppIcon.icns for sakana (zero external dependencies, pure Python).

Renders a macOS HIG-proportioned squircle with deep ocean-slate depth and a crisp
minimalist geometric fish mark using analytical anti-aliased SDFs, then writes a
multi-resolution Apple `.icns` bundle (`icp4`..`ic14`, 16px to 1024px).
"""

from __future__ import annotations

import math
import pathlib
import struct
import sys
import zlib

PNG_SIG = b"\x89PNG\r\n\x1a\n"


def clamp01(v: float) -> float:
    return 0.0 if v < 0.0 else (1.0 if v > 1.0 else v)


def smoothstep(edge0: float, edge1: float, x: float) -> float:
    t = clamp01((x - edge0) / (edge1 - edge0))
    return t * t * (3.0 - 2.0 * t)


def lerp(a: float, b: float, t: float) -> float:
    return a + (b - a) * t


def png_chunk(tag: bytes, data: bytes) -> bytes:
    crc = zlib.crc32(tag + data) & 0xFFFFFFFF
    return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", crc)


def encode_png_rgba(w: int, h: int, rgba: bytes) -> bytes:
    ihdr = struct.pack(">IIBBBBB", w, h, 8, 6, 0, 0, 0)
    stride = w * 4
    rows = bytearray()
    for y in range(h):
        rows.append(0)
        start = y * stride
        rows.extend(rgba[start : start + stride])
    idat = zlib.compress(bytes(rows), level=6)
    return PNG_SIG + png_chunk(b"IHDR", ihdr) + png_chunk(b"IDAT", idat) + png_chunk(b"IEND", b"")


def sd_triangle(px: float, py: float, ax: float, ay: float, bx: float, by: float, cx: float, cy: float) -> float:
    e0x, e0y = bx - ax, by - ay
    e1x, e1y = cx - bx, cy - by
    e2x, e2y = ax - cx, ay - cy
    v0x, v0y = px - ax, py - ay
    v1x, v1y = px - bx, py - by
    v2x, v2y = px - cx, py - cy

    t0 = clamp01((v0x * e0x + v0y * e0y) / (e0x * e0x + e0y * e0y))
    t1 = clamp01((v1x * e1x + v1y * e1y) / (e1x * e1x + e1y * e1y))
    t2 = clamp01((v2x * e2x + v2y * e2y) / (e2x * e2x + e2y * e2y))

    pq0x, pq0y = v0x - e0x * t0, v0y - e0y * t0
    pq1x, pq1y = v1x - e1x * t1, v1y - e1y * t1
    pq2x, pq2y = v2x - e2x * t2, v2y - e2y * t2

    s = 1.0 if (e0x * e2y - e0y * e2x) > 0.0 else -1.0
    d0 = pq0x * pq0x + pq0y * pq0y
    d1 = pq1x * pq1x + pq1y * pq1y
    d2 = pq2x * pq2x + pq2y * pq2y
    c0 = s * (v0x * e0y - v0y * e0x)
    c1 = s * (v1x * e1y - v1y * e1x)
    c2 = s * (v2x * e2y - v2y * e2x)

    d = min(d0, d1, d2)
    c = min(c0, c1, c2)
    return -math.sqrt(d) if c > 0.0 else math.sqrt(d)


def smin(a: float, b: float, k: float) -> float:
    h = clamp01(0.5 + 0.5 * (b - a) / k)
    return lerp(b, a, h) - k * h * (1.0 - h)


def sd_fish(u: float, v: float) -> float:
    """Minimalist geometric fish SDF in normalized [-1, 1] icon coordinates (facing left)."""
    # Vesica piscis body: intersection of two large circles centered above and below x-axis
    bx = u + 0.09
    by = v
    r = 0.55
    cy = 0.335
    d_top = math.hypot(bx, by + cy) - r
    d_bot = math.hypot(bx, by - cy) - r
    d_body = max(d_top, d_bot)

    # Graceful crescent tail fin on the right side
    d_tail_tri = sd_triangle(u, v, 0.21, 0.0, 0.55, -0.26, 0.55, 0.26)
    d_notch = -(math.hypot(u - 0.61, v) - 0.215)
    d_tail = max(d_tail_tri, d_notch) - 0.018

    d_fish = smin(d_body, d_tail, 0.035)

    # Crisp negative-space eye dot near the front-left of the body
    d_eye = math.hypot(u + 0.30, v + 0.042) - 0.045
    return max(d_fish, -d_eye)


def render_icon(size: int) -> bytes:
    """Render size x size RGBA8 icon bytes."""
    buf = bytearray(size * size * 4)
    inv = 2.0 / size
    aa = inv * 1.15  # ~1.15px analytical anti-aliasing band

    # macOS HIG squircle radius (~80.5% of canvas)
    sq_r = 0.805
    sq_n = 4.6
    inv_sq_n = 1.0 / sq_n

    for y in range(size):
        v = (y + 0.5) * inv - 1.0
        v_shadow = v - 0.022
        av_s = abs(v_shadow) ** sq_n
        av = abs(v) ** sq_n
        row_off = y * size * 4

        for x in range(size):
            u = (x + 0.5) * inv - 1.0
            au = abs(u) ** sq_n

            # Squircle signed distance approximation
            norm = (au + av) ** inv_sq_n
            d_sq = norm - sq_r
            alpha_sq = 1.0 - smoothstep(-aa, aa, d_sq)

            # Soft ambient drop shadow beneath the squircle
            norm_s = (au + av_s) ** inv_sq_n
            d_sh = norm_s - sq_r
            sh_a = (1.0 - smoothstep(-0.02, 0.085, d_sh)) * 0.28 * (1.0 - alpha_sq)

            if alpha_sq <= 0.0005 and sh_a <= 0.0005:
                continue

            # Background vertical gradient: deep indigo-slate -> nocturnal navy
            t_grad = clamp01((v + sq_r) / (2.0 * sq_r))
            bg_r = lerp(28.0, 13.0, t_grad)
            bg_g = lerp(39.0, 19.0, t_grad)
            bg_b = lerp(66.0, 36.0, t_grad)

            # Subtle upper-center cerulean glow
            glow_d = math.hypot(u * 0.85, (v + 0.28) * 1.1)
            glow = (1.0 - smoothstep(0.0, 1.05, glow_d)) * 0.32
            bg_r = lerp(bg_r, 82.0, glow)
            bg_g = lerp(bg_g, 148.0, glow)
            bg_b = lerp(bg_b, 246.0, glow)

            # Crisp inner rim highlight (stronger at top, subtle at bottom)
            rim_band = smoothstep(-0.032, -0.006, d_sq) * (1.0 - smoothstep(-0.006, 0.004, d_sq))
            rim_top = lerp(0.24, 0.05, t_grad)
            rim = rim_band * rim_top
            bg_r = lerp(bg_r, 235.0, rim)
            bg_g = lerp(bg_g, 244.0, rim)
            bg_b = lerp(bg_b, 255.0, rim)

            # Fish mark (with subtle dark drop shadow on the plate for depth)
            d_f_sh = sd_fish(u, v - 0.028)
            f_sh = (1.0 - smoothstep(-0.01, 0.065, d_f_sh)) * 0.32
            bg_r *= 1.0 - f_sh
            bg_g *= 1.0 - f_sh
            bg_b *= 1.0 - f_sh

            d_f = sd_fish(u, v)
            f_a = 1.0 - smoothstep(-aa * 0.9, aa * 0.9, d_f)
            if f_a > 0.0:
                ft = clamp01((v + 0.30) / 0.60)
                fg_r = lerp(250.0, 206.0, ft)
                fg_g = lerp(252.0, 226.0, ft)
                fg_b = lerp(255.0, 252.0, ft)
                bg_r = lerp(bg_r, fg_r, f_a)
                bg_g = lerp(bg_g, fg_g, f_a)
                bg_b = lerp(bg_b, fg_b, f_a)

            out_a = alpha_sq + sh_a
            if out_a > 0.0:
                # Shadow is black (0, 0, 0), so premultiplied composition simplifies cleanly
                scale_rgb = alpha_sq / out_a
                r = int(round(clamp01(bg_r * scale_rgb / 255.0) * 255.0))
                g = int(round(clamp01(bg_g * scale_rgb / 255.0) * 255.0))
                b = int(round(clamp01(bg_b * scale_rgb / 255.0) * 255.0))
                a = int(round(clamp01(out_a) * 255.0))
                idx = row_off + x * 4
                buf[idx] = r
                buf[idx + 1] = g
                buf[idx + 2] = b
                buf[idx + 3] = a

    return bytes(buf)


def downsample_box2(w: int, h: int, rgba: bytes) -> tuple[int, int, bytes]:
    nw, nh = w // 2, h // 2
    out = bytearray(nw * nh * 4)
    stride = w * 4
    for y in range(nh):
        y0 = (y * 2) * stride
        y1 = (y * 2 + 1) * stride
        dst_row = y * nw * 4
        for x in range(nw):
            i00 = y0 + (x * 2) * 4
            i10 = i00 + 4
            i01 = y1 + (x * 2) * 4
            i11 = i01 + 4
            a00, a10, a01, a11 = rgba[i00 + 3], rgba[i10 + 3], rgba[i01 + 3], rgba[i11 + 3]
            a_sum = a00 + a10 + a01 + a11
            di = dst_row + x * 4
            if a_sum == 0:
                continue
            out[di] = (
                rgba[i00] * a00 + rgba[i10] * a10 + rgba[i01] * a01 + rgba[i11] * a11
            ) // a_sum
            out[di + 1] = (
                rgba[i00 + 1] * a00 + rgba[i10 + 1] * a10 + rgba[i01 + 1] * a01 + rgba[i11 + 1] * a11
            ) // a_sum
            out[di + 2] = (
                rgba[i00 + 2] * a00 + rgba[i10 + 2] * a10 + rgba[i01 + 2] * a01 + rgba[i11 + 2] * a11
            ) // a_sum
            out[di + 3] = a_sum // 4
    return nw, nh, bytes(out)


def render_all_sizes() -> dict[int, bytes]:
    w, h = 1024, 1024
    rgba = render_icon(1024)
    pngs: dict[int, bytes] = {1024: encode_png_rgba(w, h, rgba)}
    for target in (512, 256, 128, 64, 32, 16):
        w, h, rgba = downsample_box2(w, h, rgba)
        pngs[target] = encode_png_rgba(w, h, rgba)
    return pngs


def build_iconset(iconset_dir: pathlib.Path, pngs: dict[int, bytes] | None = None) -> None:
    """Write an Apple-standard 10-file `.iconset` directory for `/usr/bin/iconutil -c icns`."""
    if pngs is None:
        pngs = render_all_sizes()
    iconset_dir.mkdir(parents=True, exist_ok=True)
    files = [
        ("icon_16x16.png", 16),
        ("icon_16x16@2x.png", 32),
        ("icon_32x32.png", 32),
        ("icon_32x32@2x.png", 64),
        ("icon_128x128.png", 128),
        ("icon_128x128@2x.png", 256),
        ("icon_256x256.png", 256),
        ("icon_256x256@2x.png", 512),
        ("icon_512x512.png", 512),
        ("icon_512x512@2x.png", 1024),
    ]
    for name, sz in files:
        (iconset_dir / name).write_bytes(pngs[sz])


def build_icns(out_icns: pathlib.Path, preview_png: pathlib.Path | None = None) -> None:
    pngs = render_all_sizes()

    if preview_png is not None:
        preview_png.parent.mkdir(parents=True, exist_ok=True)
        preview_png.write_bytes(pngs[256])

    # Modern Apple ICNS PNG chunks covering standard and Retina (@2x) resolutions
    chunk_map = [
        (b"icp4", 16),
        (b"icp5", 32),
        (b"ic11", 32),  # 16@2x
        (b"icp6", 64),
        (b"ic12", 64),  # 32@2x
        (b"ic07", 128),
        (b"ic08", 256),
        (b"ic13", 256),  # 128@2x
        (b"ic09", 512),
        (b"ic14", 512),  # 256@2x
        (b"ic10", 1024),  # 512@2x
    ]
    body = bytearray()
    for tag, sz in chunk_map:
        payload = pngs[sz]
        body.extend(tag)
        body.extend(struct.pack(">I", 8 + len(payload)))
        body.extend(payload)

    out_icns.parent.mkdir(parents=True, exist_ok=True)
    header = b"icns" + struct.pack(">I", 8 + len(body))
    out_icns.write_bytes(header + bytes(body))


if __name__ == "__main__":
    if len(sys.argv) >= 3 and sys.argv[1] == "--iconset":
        out_dir = pathlib.Path(sys.argv[2])
        build_iconset(out_dir)
        print(f"generated iconset {out_dir}")
    else:
        icns_out = pathlib.Path(sys.argv[1]) if len(sys.argv) > 1 else pathlib.Path("macos/AppIcon.icns")
        preview = pathlib.Path(sys.argv[2]) if len(sys.argv) > 2 else None
        build_icns(icns_out, preview)
        print(f"generated {icns_out} ({icns_out.stat().st_size} bytes)")
