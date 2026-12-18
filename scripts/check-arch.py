#!/usr/bin/env python3
"""sakana 架构与持久化单写者机械守卫（macOS / Linux 通用，零第三方依赖）。

验证七条硬红线，全部失败均输出「位置 + 事实对比 + 修复指引」三段式 AI 可读报错：
1. 全仓零 GPUI 残留；
2. 仅 sakana-ui 与 sakana 链接 Rune；
3. sakana-protocol / sakana-core / sakana-util-common 零平台绑定与零平台代码；
4. 严格单向依赖 DAG（模块间零横向耦合、Core 不认识具体模块或 UI）；
5. 仅 sakana-macos 允许本地 FFI unsafe_code，其余 crate 继承 workspace forbid；
6. 持久文件单写者（settings.tsv / usage.tsv / pinned.toml / custom.toml / clipboard.db）；
7. 原子持久化写盘必须先调用 sync_all() (fsync) 再 rename。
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

SINGLE_WRITER_RULES: list[tuple[str, re.Pattern[str], set[str]]] = [
    (
        "clipboard.db",
        re.compile(r"Connection::open\("),
        {"crates/sakana-module-clipboard/src/db.rs"},
    ),
    (
        "settings.tsv / usage.tsv",
        re.compile(r'with_extension\("tsv\.' ),
        {"crates/sakana-core/src/settings.rs", "crates/sakana-core/src/usage.rs"},
    ),
    (
        "pinned.toml / custom.toml",
        re.compile(r"PINNED_FILE|CUSTOM_FILE"),
        {"crates/sakana-util-common/src/favorites_store.rs"},
    ),
]

FSYNC_REQUIRED_WRITERS: tuple[str, ...] = (
    "crates/sakana-core/src/settings.rs",
    "crates/sakana-core/src/usage.rs",
    "crates/sakana-util-common/src/favorites_store.rs",
    "crates/sakana-module-clipboard/src/image_pipeline.rs",
    "crates/sakana-module-app/src/icon_cache.rs",
)

PLATFORM_SRC_RE = re.compile(
    r"std::os::(?:windows|unix)|windows::Win32|windows_sys|objc2|cocoa|core_foundation|core_graphics|core_text|sakana_macos"
)
CORE_CONCRETE_RE = re.compile(r"sakana_(?:ui|macos|module_[a-z_]+)")
PLATFORM_DEP_PREFIXES = (
    "windows",
    "objc",
    "cocoa",
    "core-foundation",
    "core-graphics",
    "core-text",
    "metal",
)


def fail(errors: list[str], location: str, fact: str, fix: str) -> None:
    msg = (
        f"[ARCH-GUARD FAIL] {location}\n"
        f"- 事实对比: {fact}\n"
        f"- 修复指引: {fix}"
    )
    print(msg, file=sys.stderr)
    errors.append(msg)


def production_code_only(text: str) -> str:
    """剔除文件尾部的 `#[cfg(test)] mod tests` 段，避免测试夹具误报生产写盘规则。"""
    m = re.search(r"\n#\[cfg\(test\)\]\s*\n\s*mod\s+", text)
    return text if m is None else text[: m.start()]


def main() -> int:
    errors: list[str] = []

    # 1. Cargo metadata 依赖图与 unsafe 边界检查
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
        manifest_path = pathlib.Path(pkg["manifest_path"])
        rel_manifest = manifest_path.relative_to(ROOT).as_posix()

        for dep in deps:
            if dep == "gpui" or dep.startswith("gpui-"):
                fail(
                    errors,
                    rel_manifest,
                    f"{name} 依赖了禁用 crate `{dep}`",
                    "移除 GPUI 依赖；sakana 全面基于 Rune 构建。",
                )
            if (dep == "rune" or dep.startswith("rune-")) and name not in RUNE_ALLOWED_CRATES:
                fail(
                    errors,
                    rel_manifest,
                    f"{name} 链接了 `{dep}`（允许范围: {sorted(RUNE_ALLOWED_CRATES)}）",
                    "将 UI 渲染与 Rune 依赖收敛回 sakana-ui 或 composition root sakana。",
                )
            if name in PLATFORM_PURE_CRATES and (
                dep == "sakana-macos" or dep.startswith(PLATFORM_DEP_PREFIXES)
            ):
                fail(
                    errors,
                    rel_manifest,
                    f"平台中立 crate `{name}` 依赖了平台绑定 `{dep}`",
                    "将平台相关逻辑下沉到 sakana-macos，纯核只保留平台无关类型与逻辑。",
                )
            if name != "sakana" and dep.startswith("sakana-"):
                allowed = ALLOWED_WORKSPACE_DEPS.get(name)
                if allowed is None or dep not in allowed:
                    fail(
                        errors,
                        rel_manifest,
                        f"{name} -> {dep} 违反单向依赖 DAG（白名单: {sorted(allowed or set())}）",
                        "消除跨模块横向依赖；共享纯数据抽象请下沉到 sakana-protocol 或 sakana-util-common。",
                    )

        manifest_text = manifest_path.read_text(encoding="utf-8")
        if name not in UNSAFE_ALLOWED_CRATES:
            if 'unsafe_code = "allow"' in manifest_text or 'unsafe_code = "warn"' in manifest_text:
                fail(
                    errors,
                    rel_manifest,
                    f"`{name}` 放开了 unsafe_code（仅允许 sakana-macos）",
                    "删除本地 unsafe_code 放宽项并继承 workspace forbid。",
                )
            if "[lints]\nworkspace = true" not in manifest_text:
                fail(
                    errors,
                    rel_manifest,
                    f"`{name}` 未继承 `[lints] workspace = true`",
                    "在 Cargo.toml 末尾补充 `[lints]\\nworkspace = true`。",
                )

    # 2. 源码扫描：平台纯净度 + Core composition root 纯净度 + 零 gpui
    for crate_name in PLATFORM_PURE_CRATES:
        src_dir = ROOT / "crates" / crate_name / "src"
        for rs in sorted(src_dir.rglob("*.rs")):
            text = rs.read_text(encoding="utf-8")
            if PLATFORM_SRC_RE.search(text):
                fail(
                    errors,
                    rs.relative_to(ROOT).as_posix(),
                    "平台中立 crate 源码中出现平台 API 引用",
                    "移除平台符号引用，通过回调或 trait 边界由 sakana-macos 注入。",
                )

    core_src = ROOT / "crates" / "sakana-core" / "src"
    for rs in sorted(core_src.rglob("*.rs")):
        text = rs.read_text(encoding="utf-8")
        if CORE_CONCRETE_RE.search(text):
            fail(
                errors,
                rs.relative_to(ROOT).as_posix(),
                "sakana-core 引用了具体 UI/宿主/模块 crate",
                "仅通过 sakana-protocol 契约交互，绝不反向依赖具体模块或 UI。",
            )

    for rs in sorted((ROOT / "crates").rglob("*.rs")):
        rel = rs.relative_to(ROOT).as_posix()
        text = rs.read_text(encoding="utf-8")
        if re.search(r"\buse\s+gpui\b|\bgpui::", text):
            fail(
                errors,
                rel,
                "源码残留 GPUI 引用",
                "替换为等价的 Rune API 或移除遗留代码。",
            )

        # 3. 持久文件单写者扫描（仅扫 src/ 生产代码）
        if "/src/" in rel:
            prod = production_code_only(text)
            for store_label, pattern, allowed_owners in SINGLE_WRITER_RULES:
                if pattern.search(prod) and rel not in allowed_owners:
                    fail(
                        errors,
                        rel,
                        f"非唯一写者直接触碰 `{store_label}`（唯一写者: {sorted(allowed_owners)}）",
                        f"改为调用 `{sorted(allowed_owners)[0]}` 暴露的 Single-Writer API。",
                    )

    # 4. 关键原子写盘点必须调用 sync_all() (fsync)
    for rel in FSYNC_REQUIRED_WRITERS:
        path = ROOT / rel
        if not path.is_file():
            fail(
                errors,
                rel,
                "预期持久化写者文件缺失",
                "确认文件是否重命名并同步更新 scripts/check-arch.py 中的 FSYNC_REQUIRED_WRITERS。",
            )
            continue
        prod = production_code_only(path.read_text(encoding="utf-8"))
        if ".sync_all()" not in prod:
            fail(
                errors,
                rel,
                "原子持久化写盘路径缺少 `.sync_all()` (fsync)",
                "写临时文件后先调用 `file.sync_all()?` 刷盘，再执行 `std::fs::rename`。",
            )

    if errors:
        print(f"\n[ARCH-GUARD] failed with {len(errors)} violation(s).", file=sys.stderr)
        return 1

    print(
        "arch check OK: 零 GPUI + Rune 隔离 + 平台纯净 + 单向 DAG + unsafe 隔离 + 单写者 + fsync"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
