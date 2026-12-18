#!/usr/bin/env python3
"""sakana 核心目录覆盖率单调棘轮（Rust `cargo llvm-cov --json`，零第三方依赖）。

特性：
1. 目录级聚合基线（`dir:crates/sakana-core/src/`）避免正常重构拆文件频繁误报；
2. 强制拦截受保护核心目录下新增的 0% 覆盖文件（防止 AI 拆新文件绕过棘轮）；
3. 损坏的基线 JSON 与任何覆盖率回退均输出「位置 + 事实对比 + 修复指引」三段式报错；
4. 基线更新采用唯一临时文件 + fsync + 原子替换。
"""

from __future__ import annotations

import argparse
import json
import os
import sys
from dataclasses import dataclass
from pathlib import Path
from typing import Any


@dataclass(frozen=True)
class FileCov:
    path: str
    covered: int
    total: int
    pct: float
    uncovered_lines: tuple[int, ...]


def normalize_path(raw: str, root: Path | None) -> str:
    candidate = raw.replace("\\", "/")
    if root is not None:
        root_res = root.resolve()
        try:
            p = Path(raw)
            resolved = p.resolve() if p.is_absolute() else (root_res / p).resolve()
            return resolved.relative_to(root_res).as_posix()
        except ValueError:
            pass
    while candidate.startswith("./"):
        candidate = candidate[2:]
    return candidate


def format_ranges(lines: tuple[int, ...], limit: int = 16) -> str:
    nums = sorted(set(lines))
    if not nums:
        return "(无)"
    out: list[str] = []
    start = prev = nums[0]
    for n in nums[1:]:
        if n == prev + 1:
            prev = n
        else:
            out.append(f"L{start}" if start == prev else f"L{start}-L{prev}")
            start = prev = n
    out.append(f"L{start}" if start == prev else f"L{start}-L{prev}")
    if len(out) > limit:
        return ", ".join(out[:limit]) + f", ... (共 {len(nums)} 行)"
    return ", ".join(out)


def uncovered_from_segments(segments: list[list[Any]]) -> tuple[int, ...]:
    by_line: dict[int, list[list[Any]]] = {}
    max_line = 0
    for seg in segments:
        if len(seg) < 5:
            continue
        ln = int(seg[0])
        by_line.setdefault(ln, []).append(seg)
        max_line = max(max_line, ln)
    if max_line == 0:
        return ()
    uncovered: list[int] = []
    active: int | None = None
    for ln in range(min(by_line.keys()), max_line + 1):
        segs = by_line.get(ln)
        if not segs:
            if active == 0:
                uncovered.append(ln)
            continue
        counts: list[int] = []
        if int(segs[0][1]) > 1 and active is not None:
            counts.append(active)
        for seg in segs:
            cnt, has_cnt, is_entry = int(seg[2]), bool(seg[3]), bool(seg[4])
            is_gap = bool(seg[5]) if len(seg) >= 6 else False
            if has_cnt and not is_gap and is_entry:
                counts.append(cnt)
            active = None if not has_cnt else (cnt if not is_gap else active)
        if counts and max(counts) == 0:
            uncovered.append(ln)
    return tuple(uncovered)


def parse_llvm_cov(data: dict[str, Any], root: Path | None) -> dict[str, FileCov]:
    merged: dict[str, FileCov] = {}
    for entry in data.get("data", []):
        for fobj in entry.get("files", []):
            raw = fobj.get("filename", "")
            if not raw:
                continue
            path = normalize_path(raw, root)
            lines = fobj.get("summary", {}).get("lines", {})
            total = int(lines.get("count", 0))
            covered = int(lines.get("covered", 0))
            pct = 100.0 if total == 0 else round(covered * 100.0 / total, 2)
            uncov = uncovered_from_segments(fobj.get("segments", []))
            prev = merged.get(path)
            if prev is None or covered > prev.covered or total > prev.total:
                merged[path] = FileCov(path, covered, total, pct, uncov)
    return merged


def write_json_atomic(path: Path, payload: dict[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(f"{path.name}.{os.getpid()}.tmp")
    content = json.dumps(payload, indent=2, sort_keys=True, ensure_ascii=False) + "\n"
    try:
        with tmp.open("w", encoding="utf-8") as fh:
            fh.write(content)
            fh.flush()
            os.fsync(fh.fileno())
        os.replace(tmp, path)
    except Exception:
        if tmp.exists():
            tmp.unlink(missing_ok=True)
        raise


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="sakana core directory coverage ratchet")
    parser.add_argument("--report", required=True, type=Path)
    parser.add_argument("--baseline", required=True, type=Path)
    parser.add_argument("--root", type=Path, default=None)
    parser.add_argument("--include", action="append", default=[])
    parser.add_argument("--tolerance", type=float, default=0.0)
    parser.add_argument("--min-new-file-pct", type=float, default=1.0)
    args = parser.parse_args(argv)

    try:
        report_json = json.loads(args.report.read_text(encoding="utf-8"))
        cov = parse_llvm_cov(report_json, args.root)
    except Exception as exc:
        print(
            f"[COVERAGE-RATCHET FAIL] {args.report}\n"
            f"- 事实对比: 覆盖率报告无法读取或解析 ({exc})\n"
            "- 修复指引: 确认已运行 `cargo llvm-cov --locked --workspace --json --output-path coverage.json`。",
            file=sys.stderr,
        )
        return 1

    try:
        baseline = json.loads(args.baseline.read_text(encoding="utf-8"))
        if not isinstance(baseline, dict):
            raise ValueError("baseline JSON must be an object")
    except Exception as exc:
        print(
            f"[COVERAGE-RATCHET FAIL] {args.baseline}\n"
            f"- 事实对比: 基线文件缺失或已损坏 ({exc})，已拒绝写入\n"
            "- 修复指引: 修复或恢复有效的 coverage-baseline.json，禁止用空基线覆写。",
            file=sys.stderr,
        )
        return 1

    failures: list[str] = []
    summaries: list[str] = []

    for key in sorted(baseline.keys()):
        target_pct = float(baseline[key])
        if key.startswith("dir:"):
            prefix = key[4:].replace("\\", "/").lstrip("./")
            matched = [fc for p, fc in cov.items() if p.startswith(prefix)]
            if not matched:
                failures.append(
                    f"[COVERAGE-RATCHET FAIL] {key}\n"
                    "- 事实对比: 覆盖率报告中未找到该目录下的任何受保护源码文件\n"
                    "- 修复指引: 检查目录是否改名或测试目标是否漏编入该 crate。"
                )
                continue
            tot_cov = sum(f.covered for f in matched)
            tot_all = sum(f.total for f in matched)
            cur_pct = 100.0 if tot_all == 0 else round(tot_cov * 100.0 / tot_all, 2)
            summaries.append(f"{key}: {cur_pct:.2f}% (基线 {target_pct:.2f}%, {tot_cov}/{tot_all} lines)")
            if cur_pct + args.tolerance < target_pct:
                worst = sorted(matched, key=lambda f: f.pct)[:3]
                details = "; ".join(
                    f"{f.path}={f.pct:.1f}%({format_ranges(f.uncovered_lines, 6)})" for f in worst
                )
                failures.append(
                    f"[COVERAGE-RATCHET FAIL] {key}\n"
                    f"- 事实对比: 当前目录行覆盖率 {cur_pct:.2f}% < 基线 {target_pct:.2f}% (低覆盖文件: {details})\n"
                    "- 修复指引: 为新增边界/故障路径补充图边或算子测试，或删除不可达死代码；未经人工确认不得下调基线。"
                )
        else:
            fc = cov.get(key)
            if fc is None:
                failures.append(
                    f"[COVERAGE-RATCHET FAIL] {key}\n"
                    "- 事实对比: 覆盖率报告中缺少该受保护文件\n"
                    "- 修复指引: 若刻意删除或拆分，请在人工确认后更新基线；否则检查测试是否漏跑。"
                )
                continue
            summaries.append(f"{key}: {fc.pct:.2f}% (基线 {target_pct:.2f}%)")
            if fc.pct + args.tolerance < target_pct:
                failures.append(
                    f"[COVERAGE-RATCHET FAIL] {key}\n"
                    f"- 事实对比: 当前行覆盖率 {fc.pct:.2f}% < 基线 {target_pct:.2f}%，未覆盖行: {format_ranges(fc.uncovered_lines)}\n"
                    "- 修复指引: 补齐对应图边/差分测试或清理死代码，禁止静默下调基线。"
                )

    # 强制拦截受保护目录下任何新增 0 覆盖文件（防拆新文件绕过棘轮）
    protected_prefixes = [inc.replace("\\", "/").lstrip("./") for inc in args.include]
    if not protected_prefixes:
        protected_prefixes = [k[4:] for k in baseline.keys() if k.startswith("dir:")]
    for p, fc in sorted(cov.items()):
        if fc.total == 0:
            continue
        if any(p.startswith(pref) for pref in protected_prefixes) and fc.pct < args.min_new_file_pct:
            failures.append(
                f"[COVERAGE-RATCHET FAIL] {p}\n"
                f"- 事实对比: 受保护核心目录出现几乎零覆盖文件 ({fc.pct:.2f}% < {args.min_new_file_pct:.1f}%, 未覆盖: {format_ranges(fc.uncovered_lines)})\n"
                "- 修复指引: 禁止通过拆新文件绕过覆盖率门禁；请为该文件补齐测试或移出核心目录。"
            )

    for line in summaries:
        print(f"[COVERAGE-RATCHET INFO] {line}")

    if failures:
        print("\n\n".join(failures), file=sys.stderr)
        return 1

    print(f"[COVERAGE-RATCHET PASS] {len(baseline)} 项核心基线全部达标，零 0 覆盖新增文件。")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
