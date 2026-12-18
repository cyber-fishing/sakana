#!/usr/bin/env python3
"""sakana 架构边界机械守卫（macOS / Linux 通用，零第三方依赖）。

验证五条硬红线：
1. 全仓零 GPUI 残留；
2. 仅 sakana-ui 与 sakana 链接 Rune；
3. sakana-protocol / sakana-core / sakana-util-common 零平台绑定与零平台代码；
4. 严格单向依赖 DAG（模块间零横向耦合、Core 不认识具体模块或 UI）；
5. 仅 sakana-macos 允许本地 FFI unsafe_code，其余 crate 继承 workspace forbid。
"""

from __future__ import annotations

import json
import pathlib
import re
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent

ALLOWED_WORKSPACE_DEPS: dict[str, set[str]] = {
    "sakana-protocol": set(),
    "sakana-util-common": {"sakana-protocol"},
    "sakana-core": {"sakana-protocol"},
    "sakana-macos": {"sakana-protocol"},
    "sakana-ui": {"sakana-core", "sakana-protocol"},
    "sakana-module-app": {"sakana-protocol", "sakana-util-common", "sakana-macos"},
    "sakana-module-clipboard": {"sakana-protocol", "sakana-util-common", "sakana-macos"},
    "sakana-module-favorites": {"sakana-protocol", "sakana-util-common", "sakana-macos"},
    "sakana-module-ext": {"sakana-protocol", "sakana-util-common", "sakana-macos"},
}

RUNE_ALLOWED_CRATES = {"sakana-ui", "sakana"}
PLATFORM_PURE_CRATES = {"sakana-protocol", "sakana-core", "sakana-util-common"}
UNSAFE_ALLOWED_CRATES = {"sakana-macos"}

PLATFORM_SRC_RE = re.compile(
    r"std::os::(?:windows|unix)|windows::Win32|windows_sys|objc2|cocoa|core_foundation|core_graphics|core_text|sakana_macos"
)
CORE_CONCRETE_RE = re.compile(
    r"sakana_(?:ui|macos|module_[a-z_]+)"
)
PLATFORM_DEP_PREFIXES = (
    "windows",
    "objc",
    "cocoa",
    "core-foundation",
    "core-graphics",
    "core-text",
    "metal",
)


def fail(errors: list[str], msg: str) -> None:
    print(f"FAIL: {msg}", file=sys.stderr)
    errors.append(msg)


def main() -> int:
    errors: list[str] = []

    # 1. Cargo metadata 依赖图检查
    raw = subprocess.check_output(
        ["cargo", "metadata", "--format-version", "1", "--no-deps", "--locked"],
        cwd=ROOT,
        text=True,
    )
    meta = json.loads(raw)
    member_ids = set(meta["workspace_members"])

    for pkg in meta["packages"]:
        if pkg["id"] not in member_ids:
            continue
        name = pkg["name"]
        deps = [d["name"] for d in pkg["dependencies"]]

        for dep in deps:
            if dep == "gpui" or dep.startswith("gpui-"):
                fail(errors, f"{name} -> {dep}: 禁止引入 GPUI 依赖")
            if (dep == "rune" or dep.startswith("rune-")) and name not in RUNE_ALLOWED_CRATES:
                fail(errors, f"{name} -> {dep}: 仅 sakana-ui 与 sakana 允许链接 Rune")
            if name in PLATFORM_PURE_CRATES and (
                dep == "sakana-macos" or dep.startswith(PLATFORM_DEP_PREFIXES)
            ):
                fail(errors, f"{name} -> {dep}: 平台中立 crate 禁止依赖平台绑定")
            if name != "sakana" and dep.startswith("sakana-"):
                allowed = ALLOWED_WORKSPACE_DEPS.get(name)
                if allowed is None or dep not in allowed:
                    fail(errors, f"{name} -> {dep}: 违反单向依赖 DAG（未在白名单中）")

        # 5. unsafe_code 仅限 sakana-macos
        manifest_path = pathlib.Path(pkg["manifest_path"])
        manifest_text = manifest_path.read_text(encoding="utf-8")
        if name not in UNSAFE_ALLOWED_CRATES:
            if 'unsafe_code = "allow"' in manifest_text or 'unsafe_code = "warn"' in manifest_text:
                fail(errors, f"{name}: 仅 sakana-macos 允许放开 unsafe_code")
            if "[lints]\nworkspace = true" not in manifest_text:
                fail(errors, f"{name}: Cargo.toml 必须继承 [lints] workspace = true")

    # 2. 源码扫描：平台纯净度 + Core composition root 纯净度 + 零 gpui
    for crate_name in PLATFORM_PURE_CRATES:
        src_dir = ROOT / "crates" / crate_name / "src"
        for rs in sorted(src_dir.rglob("*.rs")):
            text = rs.read_text(encoding="utf-8")
            if PLATFORM_SRC_RE.search(text):
                fail(errors, f"{rs.relative_to(ROOT)}: 平台中立 crate 出现平台 API 引用")

    core_src = ROOT / "crates" / "sakana-core" / "src"
    for rs in sorted(core_src.rglob("*.rs")):
        text = rs.read_text(encoding="utf-8")
        if CORE_CONCRETE_RE.search(text):
            fail(errors, f"{rs.relative_to(ROOT)}: sakana-core 禁止引用具体 UI/宿主/模块 crate")

    for rs in sorted((ROOT / "crates").rglob("*.rs")):
        text = rs.read_text(encoding="utf-8")
        if re.search(r"\buse\s+gpui\b|\bgpui::", text):
            fail(errors, f"{rs.relative_to(ROOT)}: 源码残留 GPUI 引用")

    if errors:
        print(f"\narch check failed with {len(errors)} error(s).", file=sys.stderr)
        return 1

    print("arch check OK: 零 GPUI + Rune 隔离 + 平台纯净 + 单向 DAG + unsafe 隔离")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
