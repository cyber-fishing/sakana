# CLAUDE.md

This file provides up-to-date guidance for AI coding assistants working in `sakana`.

## Project overview

**sakana** (`v0.8.0+`) is a macOS-first, low-memory native launcher built in Rust on **[Rune](https://github.com/anomalyco/rune)** (strictly zero GPUI, zero Electron, zero WebView; legacy Windows + GPUI v0.7.3 is archived on branch `archive/main-gpui`).

Core design thesis:
- **Restraint & Craft**: Ship only the 3 essential core capabilities — **App Launcher** (default), **Long-Term Multimodal Clipboard** (`c` / `cb`), and **Unified Favorites** (`f` / `b`: pinned clipboard/snippets + custom `favorites/custom.toml` + macOS browser bookmarks) — plus zero-resident **L0 Extensions** (`x`) and a reserved empty-state **WakeWidget** slot for future To Do / Calendar cards.
- **Native Rune Aesthetics with Minimal Memory**: `WindowOptions::launcher_panel()` (macOS non-activating `NSPanel`), `El::system_material(SystemMaterial::Popover)`, restrained `motion::SNAPPY` springs, automatic light/dark system palette, `default-features = false` on `rune`, `GpuMemoryPolicy::MemoryUsage`, `WideColorDepth::Compact`, macOS `MallocLargeCache=0`, and cache trimming on hide / `on_rest` / `on_memory_warning`.
- **Clean Architecture (aligned with `graph-harness`, see [AGENTS.md](AGENTS.md))**:
  - **Core owns how features run; Modules own how features work.**
  - Synchronous single-threaded `sakana-core` (`Event -> Vec<CoreEffect>`), `G1`–`G5` Tarjan `SCC == 1` state graph + `S1`–`S6` access-scope gate, monotonic fences (`QueryTicket` / `ActivationTicket` / `scan_gen`), Single-Writer `fsync` + corrupt-file-blocked persistence (`settings.tsv` / `usage.tsv` / `favorites/pinned.toml` / `clipboard.db`), operator differential tests, and `rune::Runtime` headless smart-monkey regression tests.

## Workspace layout (10 crates, strict one-way DAG)

```text
crates/
├── sakana                   Composition root (only crate tying Core + Rune UI + macOS host + modules)
├── sakana-protocol          Platform-neutral Core <-> Module contract (ModuleItem, ResultPreview, WakeWidget)
├── sakana-core              Synchronous state machine (G1-G5 graph, Session, triggers, corrupt-safe Settings & Usage)
├── sakana-ui                Rune GPU UI + rune-headless automated tests (zero platform FFI)
├── sakana-macos             Thin macOS bridge (ONLY crate allowed FFI unsafe_code; Linux stubs for dev/CI)
├── sakana-util-common       Platform-neutral shared utils (usage_bonus, fuzzy matcher, pinyin, url, favorites_store)
├── sakana-module-app        Default module: macOS .app discovery, Info.plist/zh-Hans names, 64px .icns LRU
├── sakana-module-clipboard  Trigger c / cb: SQLite history (cache_size=-512, mmap_size=0), spill-to-disk images
├── sakana-module-favorites  Trigger f / b: Unified favorites (pinned + custom.toml + Chrome/Arc/Edge/Brave/Safari)
└── sakana-module-ext        Trigger x: Zero-resident L0 TOML/script commands (dormant = 0 threads, 0 B)
```

## Non-negotiable architectural invariants

1. **Zero GPUI & strict Rune confinement**: Only `{sakana-ui, sakana}` may depend on `rune`. Enforced mechanically by `python3 scripts/check-arch.py`.
2. **Platform purity**: `sakana-protocol`, `sakana-core`, and `sakana-util-common` must contain zero platform crates or `std::os::{unix,windows}` references.
3. **`unsafe_code` confinement**: Workspace enforces `unsafe_code = "forbid"`. Only `sakana-macos` opts out locally for narrow macOS Carbon/AppKit/CoreGraphics FFI (`native/macos_bridge.m`); pure Rust submodules inside `sakana-macos` (`apps`, `icns`, `launch`, `malloc`) each declare `#![forbid(unsafe_code)]`.
4. **No cross-module coupling**: Modules never depend on each other; shared favorite persistence flows exclusively through `sakana_util_common::favorites_store` (Single-Writer atomic tmp+rename).
5. **No busy spins & bounded memory**: Never invoke a Rune `Waker` synchronously inside `AppSpec::poll`. Keep SQLite `mmap_size = 0` and `cache_size = -512`. Clear UI pixel caches and clipboard thumbnail LRUs on hide / `on_rest` / `on_memory_warning`. Large clipboard images spill straight to disk and generate thumbnails via short-lived `--helper-image-thumb` subprocess.
6. **Forced English IME on wake**: Controlled by `core.force_english` (default `true`); implemented on macOS via Carbon `TISSelectInputSource` on `ShowLauncher` and restored on `HideLauncher` / quit.

## Mandatory verification gate

Run all four checks before opening or updating any PR:

```bash
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
python3 scripts/check-arch.py
```

macOS bundle build (on macOS):

```bash
./scripts/build-macos.sh
```

## Workflow discipline

- Track work with GitHub Issues before implementing, link PRs (`Closes #N` / `Refs #N`), verify both `macos-latest` and `ubuntu-latest` CI pass, then close or update issues cleanly.
- Record major architecture shifts under `architecture/records/` using the next sequential `§` number (latest: `§154`).
