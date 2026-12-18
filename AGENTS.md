# AGENTS.md

`sakana` 遵循 `cyber-fishing/graph-harness` 工程边界与测试原则。本文件只列地图与红线，不抄写业务实现。

## 一、架构与持久化红线

1. **严格单向依赖与纯净边界**：仅 `sakana-ui` / `sakana` 链接 Rune；`sakana-protocol` / `sakana-core` / `sakana-util-common` 零平台绑定；除 `sakana-macos` 窄 FFI 外全仓 `unsafe_code = "forbid"`；模块间零横向耦合。
2. **高危可变量显式化、版本栅栏与损坏免疫**：
   - `G1`–`G5` 声明式强连通子图（`Tarjan SCC == 1`）与 `S1`–`S6` 数据真源访问范围门控是唯一真相，`docs/state-graph-design.md` Mermaid 零漂移校验。
   - 跨异步查询/激活/应用重扫必须携带单调版本栅栏（`QueryTicket` / `ActivationTicket` / `scan_gen`）与不可变稳定 ID，过期回执直接丢弃。
   - 共享持久文件（`settings.tsv` / `usage.tsv` / `pinned.toml` / `clipboard.db`）严格单写者、唯一临时文件 + `sync_all()` + 原子 `rename`；读到损坏原文件必须停写（`Blocked`），绝不静默覆写原字节。
3. **防 AI 同源共谋人审红线**：
   - AI 可自由重构业务实现，但修改以下 **4 类契约资产**前必须明确告知人类并获确认，禁止静默放宽来凑绿灯：
     1. 程序图拓扑与访问范围声明（`crates/sakana-core/src/state_graph/catalog.rs` / `gate.rs`）；
     2. 真实状态投影函数（`Core::g1_node` / `LauncherState::g2_node` / `g3_node`）；
     3. 核心覆盖率基线（`coverage-baseline.json` 下调）；
     4. 门禁脚本与不变量断言（`scripts/check-arch.py`、`crates/sakana/tests/smart_monkey.rs` 删除/弱化断言）。

## 二、三级风险分级（不跨级过度设计）

- **普通层（~70%）**：`sakana-ui/src/view.rs`、`theme.rs`、薄胶水 → 守住边界与 Lint，不画状态图。
- **算子层（~15%）**：`sakana-util-common/{matcher,url,pinyin_index}`、`sakana-macos/{icns,apps}`、`ClipboardDb::search_full_db` → 笨参考实现随机差分 + 畸形输入轰炸 + `#[cfg(test)]` 缩容。
- **高危核心层（~15%）**：`sakana-core`、`sakana-util-common/favorites_store`、模块异步刷新与持久化 → 正交小图（`SCC=1`）+ 覆盖引导随机行走 + `ddmin` 自动缩减 + 核心目录覆盖率单调棘轮。
- **接缝层（Seam）**：Rune 无头 `Runtime` 焦点/IME/几何零重叠审计（`smart_monkey.rs`）、macOS `plutil`/`codesign` 与 `--helper-image-thumb` 端到端冒烟（`scripts/smoke-cli.py`）。

## 三、强制验证命令

```sh
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
python3 scripts/check-arch.py
cargo run --locked -p sakana -- --verify-state-graph
python3 scripts/smoke-cli.py target/debug/sakana
```
