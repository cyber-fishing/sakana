//! sakana-module-ext —— 零常驻开销 L0 扩展模块（触发词 `x`）。
//!
//! 借鉴 Pica Layer 0 声明式包与 Raycast Script Commands：
//! - 静态扫描 `<storage_root>/extensions/*.toml`，休眠期 **0 线程、0 VM、0 额外内存**；
//! - 支持三类克制扩展：`url`（查询模板）、`snippet`（片段粘贴）、`script`（参数数组短命子进程，零 shell 拼接，超时保护）。

use sakana_macos::{launch, pasteboard};
use sakana_protocol::*;
use sakana_util_common::{matcher, pinyin_index, usage_bonus};
use serde::Deserialize;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

const MAX_SCRIPT_TIMEOUT_MS: u64 = 5_000;
const MAX_SCRIPT_STDOUT_BYTES: u64 = 256 * 1024;
const MAX_SCRIPT_STDERR_BYTES: u64 = 16 * 1024;
const ACTION_COPY_ONLY: ActionId = ActionId(1);

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
enum ExtKind {
    Url,
    Snippet,
    Script,
}

#[derive(Clone, Debug, Deserialize)]
struct ExtCommandSpec {
    id: String,
    title: String,
    #[serde(default)]
    subtitle: Option<String>,
    kind: ExtKind,
    #[serde(default)]
    template: Option<String>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    program: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default = "default_timeout_ms")]
    timeout_ms: u64,
}

fn default_timeout_ms() -> u64 {
    2_000
}

#[derive(Clone, Debug, Default, Deserialize)]
struct ExtPackFile {
    #[serde(default)]
    commands: Vec<ExtCommandSpec>,
}

#[derive(Clone, Debug)]
struct ExtEntry {
    id: u64,
    spec: ExtCommandSpec,
    pinyin_full: String,
    pinyin_initials: String,
    arg_query: String,
}

#[derive(Default)]
struct ExtCache {
    dir: PathBuf,
    loaded: bool,
    dir_mtime: Option<SystemTime>,
    file_mtimes: Vec<(PathBuf, Option<SystemTime>, u64)>,
    specs: Vec<(ExtCommandSpec, String, String)>,
}

impl ExtCache {
    fn refresh_if_needed(&mut self) -> Vec<(ExtCommandSpec, String, String)> {
        let dir_m = file_mtime(&self.dir);
        let current_files = scan_toml_files(&self.dir);
        if self.loaded && dir_m == self.dir_mtime && current_files == self.file_mtimes {
            return self.specs.clone();
        }
        let mut loaded = Vec::new();
        for (path, _, _) in &current_files {
            if let Ok(raw) = std::fs::read_to_string(path)
                && let Ok(pack) = toml::from_str::<ExtPackFile>(&raw)
            {
                for cmd in pack.commands {
                    if cmd.id.trim().is_empty() || cmd.title.trim().is_empty() {
                        continue;
                    }
                    let (py_full, py_init) = pinyin_index::keys(&cmd.title);
                    loaded.push((cmd, py_full, py_init));
                }
            }
        }
        self.loaded = true;
        self.dir_mtime = dir_m;
        self.file_mtimes = current_files;
        self.specs = loaded.clone();
        loaded
    }
}

fn file_mtime(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).ok()?.modified().ok()
}

fn scan_toml_files(dir: &Path) -> Vec<(PathBuf, Option<SystemTime>, u64)> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<(PathBuf, Option<SystemTime>, u64)> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("toml"))
        })
        .map(|p| {
            let meta = std::fs::metadata(&p).ok();
            let m = meta.as_ref().and_then(|md| md.modified().ok());
            let sz = meta.map(|md| md.len()).unwrap_or(0);
            (p, m, sz)
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

const EXAMPLE_DISABLED: &str = r#"# sakana L0 声明式扩展包示例
# 重命名为 `my-tools.toml` 即可生效（休眠期 0 线程、0 内存占用）。
#
# [[commands]]
# id = "gh-search"
# title = "GitHub 代码搜索"
# subtitle = "使用关键词在 GitHub 搜索"
# kind = "url"
# template = "https://github.com/search?q={query}"
#
# [[commands]]
# id = "timestamp"
# title = "生成当前 Unix 时间戳"
# subtitle = "输出并复制到剪贴板"
# kind = "script"
# program = "/bin/date"
# args = ["+%s"]
# timeout_ms = 1500
"#;

/// 供设置页查询已加载扩展命令数与扩展目录的轻量句柄（共享同一缓存，零额外线程）。
#[derive(Clone)]
pub struct ExtHandle {
    cache: Arc<Mutex<ExtCache>>,
}

impl ExtHandle {
    pub fn command_count(&self) -> usize {
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .refresh_if_needed()
            .len()
    }

    pub fn ext_dir(&self) -> PathBuf {
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .dir
            .clone()
    }
}

pub struct ExtModule {
    descriptor: ModuleDescriptor,
    cache: Arc<Mutex<ExtCache>>,
    usage: Option<UsageReader>,
}

impl ExtModule {
    pub fn new() -> Self {
        Self {
            descriptor: ModuleDescriptor {
                id: ModuleId::from_static("ext"),
                name: "扩展",
                version: env!("CARGO_PKG_VERSION"),
            },
            cache: Arc::new(Mutex::new(ExtCache::default())),
            usage: None,
        }
    }

    pub fn handle(&self) -> ExtHandle {
        ExtHandle {
            cache: Arc::clone(&self.cache),
        }
    }
}

impl Default for ExtModule {
    fn default() -> Self {
        Self::new()
    }
}

fn percent_encode_query(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// 并发有界排空 stdout/stderr（防 >64 KiB 管道死锁与超大输出 OOM）+ 硬超时回收子进程。
fn run_bounded_script(program: &str, args: &[String], timeout_ms: u64) -> Result<String, String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("启动脚本命令失败 ({program}): {e}"))?;

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let stdout_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut r) = stdout_pipe {
            let _ = (&mut r).take(MAX_SCRIPT_STDOUT_BYTES).read_to_end(&mut buf);
            // 排空剩余字节防子进程写阻塞（但不保留在内存）
            let mut sink = [0u8; 4096];
            while let Ok(n) = r.read(&mut sink) {
                if n == 0 {
                    break;
                }
            }
        }
        buf
    });
    let stderr_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut r) = stderr_pipe {
            let _ = (&mut r).take(MAX_SCRIPT_STDERR_BYTES).read_to_end(&mut buf);
            let mut sink = [0u8; 4096];
            while let Ok(n) = r.read(&mut sink) {
                if n == 0 {
                    break;
                }
            }
        }
        buf
    });

    let deadline =
        Instant::now() + Duration::from_millis(timeout_ms.clamp(200, MAX_SCRIPT_TIMEOUT_MS));
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = stdout_reader.join();
                    let _ = stderr_reader.join();
                    return Err("脚本执行超时，已强制中止".into());
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_reader.join();
                let _ = stderr_reader.join();
                return Err(e.to_string());
            }
        }
    };

    let stdout_bytes = stdout_reader.join().unwrap_or_default();
    let stderr_bytes = stderr_reader.join().unwrap_or_default();
    if !status.success() {
        let err = String::from_utf8_lossy(&stderr_bytes).trim().to_string();
        return Err(if err.is_empty() {
            format!("脚本退出码: {:?}", status.code())
        } else {
            err
        });
    }
    Ok(String::from_utf8_lossy(&stdout_bytes).trim().to_string())
}

impl Module for ExtModule {
    fn descriptor(&self) -> &ModuleDescriptor {
        &self.descriptor
    }

    fn load(&mut self, ctx: ModuleContext) -> Result<(), ModuleError> {
        self.usage = Some(ctx.usage.clone());
        let ext_dir = ctx
            .storage
            .data
            .parent()
            .and_then(Path::parent)
            .and_then(Path::parent)
            .map(|root| root.join("extensions"))
            .unwrap_or_else(|| ctx.storage.data.join("extensions"));
        let _ = std::fs::create_dir_all(&ext_dir);
        let sample = ext_dir.join("example.toml.disabled");
        if !sample.exists() {
            let _ = std::fs::write(&sample, EXAMPLE_DISABLED);
        }
        self.cache.lock().unwrap_or_else(|e| e.into_inner()).dir = ext_dir;
        Ok(())
    }

    fn unload(&mut self) {
        let mut guard = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        guard.loaded = false;
        guard.specs.clear();
    }

    fn settings_schema(&self) -> SettingsSchema {
        let dir = self
            .cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .dir
            .clone();
        vec![SettingSpec {
            key: SettingKey(Arc::from("module.ext.dir")),
            label: "扩展 · 扩展目录（TOML 命令包）".into(),
            description: Some("放入 `*.toml` 即可按需加载，休眠期 0 内存占用".into()),
            kind: SettingKind::Path,
            default: SettingValue::Path(dir),
            apply_policy: ApplyPolicy::Immediate,
        }]
    }

    fn try_apply_settings(&mut self, _changes: SettingsChangeSet) -> Result<(), ModuleError> {
        Ok(())
    }
}

impl LauncherModule for ExtModule {
    fn launcher_descriptor(&self) -> LauncherDescriptor {
        LauncherDescriptor::triggered("x", &[])
    }

    fn query(&mut self, ctx: QueryContext) -> QueryFuture {
        let cache = Arc::clone(&self.cache);
        let usage = self.usage.clone();
        Box::pin(async move {
            let specs = cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .refresh_if_needed();
            let raw = ctx.query.trim();
            // 约定：首词可匹配命令名，余下文本作为 `{query}` 参数。
            let (head, arg_tail) = raw
                .split_once(char::is_whitespace)
                .map(|(h, t)| (h, t.trim()))
                .unwrap_or((raw, ""));
            let head_lower = head.to_lowercase();

            let mut scored: Vec<(i32, ExtEntry)> = specs
                .into_iter()
                .enumerate()
                .filter_map(|(idx, (spec, py_full, py_init))| {
                    let score = if head_lower.is_empty() {
                        usage_bonus(usage.as_ref(), &spec.id)
                    } else {
                        let mut keys: Vec<&str> = vec![&spec.title, &spec.id];
                        if !py_full.is_empty() {
                            keys.push(&py_full);
                        }
                        if !py_init.is_empty() {
                            keys.push(&py_init);
                        }
                        matcher::best_score(&head_lower, &keys)?
                            + usage_bonus(usage.as_ref(), &spec.id)
                    };
                    Some((
                        score,
                        ExtEntry {
                            id: (idx as u64) + 1,
                            spec,
                            pinyin_full: py_full,
                            pinyin_initials: py_init,
                            arg_query: arg_tail.to_string(),
                        },
                    ))
                })
                .collect();
            scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.spec.id.cmp(&b.1.spec.id)));
            scored.truncate(ctx.result_limit);

            let items = scored
                .into_iter()
                .map(|(_, e)| ModuleItem::new(ItemId(e.id), Arc::new(e)))
                .collect();
            Ok(QueryResponse { items })
        })
    }

    fn present(&self, item: &ModuleItem) -> ResultPresentation {
        let Some(entry) = item.downcast_ref::<Arc<ExtEntry>>() else {
            return ResultPresentation::new("(无效扩展命令)");
        };
        let mut pres = ResultPresentation::new(entry.spec.title.as_str());
        pres.subtitle = entry.spec.subtitle.as_deref().map(Arc::from);
        pres.glyph = Some(Arc::from(match entry.spec.kind {
            ExtKind::Url => "↗",
            ExtKind::Snippet => "⎘",
            ExtKind::Script => "▸",
        }));
        pres.badges.push(ResultBadge {
            text: Arc::from(match entry.spec.kind {
                ExtKind::Url => "URL",
                ExtKind::Snippet => "片段",
                ExtKind::Script => "脚本",
            }),
        });
        if !entry.arg_query.is_empty() {
            pres.accessory = Some(ResultAccessory::Text(Arc::from(entry.arg_query.as_str())));
        }
        let _ = (&entry.pinyin_full, &entry.pinyin_initials);
        pres
    }

    fn actions(&self, item: &ModuleItem) -> Vec<ActionDescriptor> {
        let Some(entry) = item.downcast_ref::<Arc<ExtEntry>>() else {
            return Vec::new();
        };
        match entry.spec.kind {
            ExtKind::Url => vec![
                ActionDescriptor::primary("打开模板链接"),
                ActionDescriptor {
                    id: ACTION_COPY_ONLY,
                    label: "复制生成链接".into(),
                    shortcut: None,
                },
            ],
            ExtKind::Snippet => vec![
                ActionDescriptor::primary("粘贴片段"),
                ActionDescriptor {
                    id: ACTION_COPY_ONLY,
                    label: "仅复制到剪贴板".into(),
                    shortcut: None,
                },
            ],
            ExtKind::Script => vec![ActionDescriptor::primary("运行并复制输出")],
        }
    }

    fn activate(&mut self, item: &ModuleItem, action: ActionId) -> ActivationFuture {
        let entry = item.downcast_ref::<Arc<ExtEntry>>().cloned();
        Box::pin(async move {
            let Some(entry) = entry else {
                return ModuleOutcome::failed(ModuleError::InvalidState("无效扩展项".into()));
            };
            let usage = Some(UsageRecordRequest {
                item_key: entry.spec.id.clone(),
                action_id: action,
            });
            match entry.spec.kind {
                ExtKind::Url => {
                    let Some(tpl) = &entry.spec.template else {
                        return ModuleOutcome::failed(ModuleError::InvalidState(
                            "缺少 template".into(),
                        ));
                    };
                    let url = tpl.replace("{query}", &percent_encode_query(&entry.arg_query));
                    let res = if action == ACTION_COPY_ONLY {
                        pasteboard::write_text(&url)
                    } else {
                        launch::open_url(&url, None)
                    };
                    match res {
                        Ok(()) => ModuleOutcome::success(SessionDisposition::Close, usage),
                        Err(e) => ModuleOutcome::failed(ModuleError::Io(e)),
                    }
                }
                ExtKind::Snippet => {
                    let text = entry.spec.text.as_deref().unwrap_or("");
                    match pasteboard::write_text(text) {
                        Ok(()) if action == ActionId::PRIMARY => {
                            ModuleOutcome::close_and_paste(usage)
                        }
                        Ok(()) => ModuleOutcome::success(SessionDisposition::Close, usage),
                        Err(e) => ModuleOutcome::failed(ModuleError::Io(e)),
                    }
                }
                ExtKind::Script => {
                    let Some(prog) = &entry.spec.program else {
                        return ModuleOutcome::failed(ModuleError::InvalidState(
                            "缺少 program".into(),
                        ));
                    };
                    let args: Vec<String> = entry
                        .spec
                        .args
                        .iter()
                        .map(|a| a.replace("{query}", &entry.arg_query))
                        .collect();
                    match run_bounded_script(prog, &args, entry.spec.timeout_ms) {
                        Ok(stdout) => {
                            if !stdout.is_empty() {
                                let _ = pasteboard::write_text(&stdout);
                            }
                            ModuleOutcome::success(SessionDisposition::Close, usage)
                        }
                        Err(e) => ModuleOutcome::failed(ModuleError::Io(e)),
                    }
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_l0_toml_pack_and_executes_bounded_script() {
        let root = std::env::temp_dir().join(format!("sakana-ext-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mod_data = root.join("modules/ext/data");
        std::fs::create_dir_all(&mod_data).unwrap();
        let ext_dir = root.join("extensions");
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(
            ext_dir.join("tools.toml"),
            r#"
[[commands]]
id = "echo-hi"
title = "打印问候"
kind = "script"
program = "/bin/echo"
args = ["hello", "{query}"]
timeout_ms = 1000
"#,
        )
        .unwrap();

        struct NoopLog;
        impl ModuleLog for NoopLog {
            fn log(&self, _: LogLevel, _: &str) {}
        }
        struct NoopEv;
        impl ModuleEventSend for NoopEv {
            fn send(&self, _: ModuleEvent) {}
        }
        struct NoopUsage;
        impl UsageRead for NoopUsage {
            fn stat(&self, _: &str, _: ActionId) -> Option<UsageStat> {
                None
            }
        }

        let mut module = ExtModule::new();
        module
            .load(ModuleContext {
                module_id: ModuleId::from_static("ext"),
                storage: ModuleStorage {
                    data: mod_data,
                    state: root.join("modules/ext/state"),
                    cache: root.join("modules/ext/cache"),
                },
                settings: ModuleSettings::default(),
                usage: Arc::new(NoopUsage),
                logger: Arc::new(NoopLog),
                events: Arc::new(NoopEv),
            })
            .unwrap();

        let resp = futures::executor::block_on(module.query(QueryContext {
            query: "dywh world".into(),
            result_limit: 10,
        }))
        .unwrap();
        assert_eq!(resp.items.len(), 1);
        let outcome =
            futures::executor::block_on(module.activate(&resp.items[0], ActionId::PRIMARY));
        assert!(matches!(outcome.status, OutcomeStatus::Success));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn script_large_output_avoids_pipe_deadlock_and_bounds_memory_and_shell_chars() {
        // 1. 超过 64 KiB 管道缓冲的输出不死锁且被封顶在 256 KiB 内
        let big_file =
            std::env::temp_dir().join(format!("sakana-ext-big-{}.txt", std::process::id()));
        std::fs::write(&big_file, "x".repeat(300 * 1024)).unwrap();
        let out = run_bounded_script(
            "/bin/cat",
            &[big_file.to_string_lossy().into_owned()],
            2_000,
        )
        .expect("large output ok");
        let _ = std::fs::remove_file(&big_file);
        assert!(out.len() <= MAX_SCRIPT_STDOUT_BYTES as usize);
        assert!(out.len() >= 200 * 1024);

        // 2. Shell 元字符原样按 argv 传递，绝不触发 shell 展开
        let metachar = "$(echo PWNED); `id` | cat && rm -rf /";
        let echoed =
            run_bounded_script("/bin/echo", &[metachar.to_string()], 1_000).expect("argv safe");
        assert_eq!(echoed, metachar);

        // 3. 超时脚本在时限内被强杀回收
        let start = Instant::now();
        let err = run_bounded_script("/bin/sleep", &["5".into()], 200).unwrap_err();
        assert!(err.contains("超时"));
        assert!(start.elapsed() < Duration::from_secs(2));
    }
}
