#!/usr/bin/env python3
"""sakana CLI 与短命缩略图子进程端到端冒烟验证（macOS / Linux 通用，零第三方依赖）。"""

from __future__ import annotations

import pathlib
import struct
import subprocess
import sys
import tempfile
import zlib

PNG_SIG = b"\x89PNG\r\n\x1a\n"


def png_chunk(tag: bytes, data: bytes) -> bytes:
    crc = zlib.crc32(tag + data) & 0xFFFFFFFF
    return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", crc)


def make_test_png(width: int, height: int) -> bytes:
    ihdr = struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0)
    row = b"\x00" + (b"\x20\x80\xf0\xff" * width)
    raw = row * height
    idat = zlib.compress(raw)
    return PNG_SIG + png_chunk(b"IHDR", ihdr) + png_chunk(b"IDAT", idat) + png_chunk(b"IEND", b"")


def main() -> int:
    if len(sys.argv) != 2:
        print(f"usage: {sys.argv[0]} <path-to-sakana-binary>", file=sys.stderr)
        return 2

    binary = pathlib.Path(sys.argv[1]).resolve()
    if not binary.is_file():
        print(f"FAIL: binary not found: {binary}", file=sys.stderr)
        return 1

    ver = subprocess.check_output([str(binary), "--version"], text=True).strip()
    if not ver.startswith("sakana "):
        print(f"FAIL: unexpected --version output: {ver!r}", file=sys.stderr)
        return 1

    help_out = subprocess.check_output([str(binary), "--help"], text=True).strip()
    if "sakana " not in help_out:
        print(f"FAIL: unexpected --help output: {help_out!r}", file=sys.stderr)
        return 1

    sg_out = subprocess.check_output([str(binary), "--verify-state-graph"], text=True)
    for code in ("G1", "G2", "G3", "G4", "G5"):
        if f"[OK] {code} " not in sg_out:
            print(f"FAIL: --verify-state-graph missing [OK] {code}:\n{sg_out}", file=sys.stderr)
            return 1

    bridge_out = subprocess.check_output([str(binary), "--verify-macos-bridge"], text=True).strip()
    if not bridge_out.startswith("[OK] native-bridge:"):
        print(f"FAIL: unexpected --verify-macos-bridge output: {bridge_out!r}", file=sys.stderr)
        return 1
    if sys.platform == "darwin":
        if "sys_apps=0" in bridge_out:
            print(f"FAIL: macOS /System/Applications scan returned 0 apps: {bridge_out!r}", file=sys.stderr)
            return 1
        if "icon_ok=true" not in bridge_out:
            print(f"FAIL: macOS NSWorkspace app icon extraction failed: {bridge_out!r}", file=sys.stderr)
            return 1
        if "bundle_icon_ok=true" not in bridge_out:
            print(f"FAIL: macOS bundle icon extraction failed: {bridge_out!r}", file=sys.stderr)
            return 1
        if binary.parent.name == "MacOS":
            icns = binary.parent.parent / "Resources" / "AppIcon.icns"
            if not icns.is_file() or not icns.read_bytes().startswith(b"icns"):
                print(f"FAIL: missing or invalid bundle icon: {icns}", file=sys.stderr)
                return 1

    with tempfile.TemporaryDirectory(prefix="sakana-smoke-") as tmp:
        tmp_dir = pathlib.Path(tmp)
        src = tmp_dir / "src.png"
        dst_img = tmp_dir / "img.png"
        dst_preview = tmp_dir / "preview.png"
        dst_icon = tmp_dir / "icon.png"
        src.write_bytes(make_test_png(80, 60))

        out = subprocess.check_output(
            [
                str(binary),
                "--helper-image-thumb",
                str(src),
                str(dst_img),
                str(dst_preview),
                str(dst_icon),
            ],
            text=True,
        ).strip()
        parts = out.split()
        if len(parts) != 3 or parts[0] != "80" or parts[1] != "60" or int(parts[2]) <= 0:
            print(f"FAIL: unexpected --helper-image-thumb output: {out!r}", file=sys.stderr)
            return 1

        for path in (dst_img, dst_preview, dst_icon):
            data = path.read_bytes()
            if not data.startswith(PNG_SIG):
                print(f"FAIL: {path.name} is not a valid PNG", file=sys.stderr)
                return 1

    print(f"smoke check OK: {ver} | G1-G5 SCC=1 | --helper-image-thumb (80x60 -> PNGs)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
