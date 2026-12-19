//! Settings Host:设置的唯一所有者。
//!
//! 职责边界:本模块只管"规格表 + 当前值 + 持久化 + core.* 的
//! try-apply 回调";事务编排(校验 → try-apply → commit → persist)
//! 由 Core::apply_setting 驱动,module.* 的 try-apply 由 Core
//! 经 registry 调 `Module::try_apply_settings`。
//!
//! 持久化:`<storage_root>/settings.tsv`,版本头 + 整体重写 + tmp
//! rename(与 usage 同一规则):坏行跳过、头不符整个忽略、IO 失败
//! 仅告警——设置文件损坏永远不构成启动失败。

use sakana_protocol::logln;
use sakana_protocol::*;
use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

static SETTINGS_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// 同步例外:core.hotkey 的 try-apply 由 Core 直接调用
/// Host 注入的这个函数(先注册新的,成功再注销旧的)。是函数,不是
/// HostPlatform trait。Core 是 UI 线程单线程状态机,
/// 回调只在 UI 线程被调用,不要求 Send。
pub type ApplyHotkey = Box<dyn FnMut(&Hotkey) -> Result<(), String>>;

/// 模块级独立全局热键（如 `module.clipboard.hotkey` / `module.favorites.hotkey`）的
/// 同步 try-apply 回调：Host 注入、UI 线程调用、失败不 commit。
pub type ApplyModuleHotkey = Box<dyn FnMut(&str, &Hotkey) -> Result<(), String>>;

/// core.start_on_boot 的 try-apply 回调(写登录启动项),与 ApplyHotkey
/// 同一模式:Host 注入、UI 线程调用、失败不 commit。
pub type ApplyStartOnBoot = Box<dyn FnMut(bool) -> Result<(), String>>;

/// Path 类设置行的"打开"动作:Host 注入的同步回调(用系统默认程序
/// 打开该路径——名单、日志这类给人看/给人改的文件)。与 try-apply
/// 无关:不是值变更,不 commit;同一模式,函数不是 trait,只在
/// UI 线程调用。
pub type OpenPath = Box<dyn FnMut(&std::path::Path) -> Result<(), String>>;

/// core.dnd_mode 的 commit 后通知(托盘状态图标,§127):Host 注入、
/// UI 线程调用、无返回值——通知不会失败,不参与事务(与 try-apply
/// 不同)。Core::new 以初始值调一次,此后每次成功 commit 调一次;
/// 重复同值 commit 也会通知(host 侧换图标幂等,无需 Core 去重)。
pub type NotifyDndMode = Box<dyn FnMut(bool)>;

const HEADER: &str = "cue-settings-v1";

pub const KEY_HOTKEY: &str = "core.hotkey";
pub const KEY_FORCE_ENGLISH: &str = "core.force_english";
pub const KEY_HIDE_ON_FOCUS_LOSS: &str = "core.hide_on_focus_loss";
pub const KEY_START_ON_BOOT: &str = "core.start_on_boot";
pub const KEY_DND_MODE: &str = "core.dnd_mode";
/// Sparkle 每日自动检查；发现更新后仍由用户确认下载与安装。
pub const KEY_AUTO_UPDATE_CHECK: &str = "core.auto_update_check";
/// 输入停止后多久分发查询；0 表示每次编辑立即查询。
pub const KEY_QUERY_DEBOUNCE_MS: &str = "core.query_debounce_ms";
/// 每个模块每次查询的结果预算。
pub const KEY_RESULT_LIMIT: &str = "core.result_limit";
pub const DEFAULT_QUERY_DEBOUNCE_MS: u64 = 80;
pub const DEFAULT_RESULT_LIMIT: usize = 20;
/// 首次启动引导向导是否已完成（独立状态键，不渲染为紧凑设置列表原始行）。
pub const KEY_ONBOARDING_COMPLETED: &str = "core.onboarding_completed";
/// 诊断日志文件(§132):Path 行,Enter 用系统默认程序打开。
pub const KEY_LOG_FILE: &str = "core.log_file";
/// 旧 key(§127,2026-08-24 更名免打扰模式前):read_persisted 读入时
/// 映射到新 key,下次整体重写时旧 key 自愈消失。
const KEY_GAME_MODE_LEGACY: &str = "core.game_mode";

/// 给 UI 的渲染模型:Core 出模型,sakana-ui 只渲染——
/// Module 永远不画 GPUI(禁止 `render_settings_gpui`)。
#[derive(Clone, Debug)]
pub struct SettingsModel {
    pub rows: Vec<SettingsRow>,
    pub selected: usize,
    /// try-apply 失败信息(旧值保留)。
    pub error: Option<Arc<str>>,
    /// RestartApplication:有改动待重启生效。
    pub restart_required: bool,
}

#[derive(Clone, Debug)]
pub struct SettingsRow {
    pub key: Arc<str>,
    pub label: Arc<str>,
    pub description: Option<Arc<str>>,
    pub kind: SettingKind,
    pub value: SettingValue,
}

/// 设置视图的 Core 侧状态(选中项、上次 apply 错误)。
#[derive(Clone, Debug, Default)]
pub struct SettingsViewState {
    pub selected: usize,
    pub error: Option<Arc<str>>,
}

pub struct SettingsHost {
    specs: Vec<SettingSpec>,
    /// key → 当前已 commit 的值。一定有值(spec 注册时先填 default,
    /// 持久化 overlay,apply 时替换)。
    values: HashMap<String, SettingValue>,
    file: Option<PathBuf>,
    /// 启动时读一次的持久化 overlay,register_specs 复用——
    /// 不为每次注册重读 settings.tsv(§77 冷启动路径)。
    persisted: HashMap<String, String>,
    /// Core 自有的合成行(§128 触发词):不进模块的设置快照。
    core_owned_keys: std::collections::HashSet<String>,
    apply_hotkey: Option<ApplyHotkey>,
    apply_start_on_boot: Option<ApplyStartOnBoot>,
    open_path: Option<OpenPath>,
    restart_required: bool,
    /// 读取到损坏的 `settings.tsv` 时置为 true：拒绝覆写原文件以保护用户原字节。
    corrupt_blocked: bool,
}

impl SettingsHost {
    pub fn new(
        file: Option<PathBuf>,
        apply_hotkey: Option<ApplyHotkey>,
        apply_start_on_boot: Option<ApplyStartOnBoot>,
        open_path: Option<OpenPath>,
    ) -> Self {
        Self::with_result_limit_default(
            file,
            apply_hotkey,
            apply_start_on_boot,
            open_path,
            DEFAULT_RESULT_LIMIT,
        )
    }

    /// CoreConfig 可提供代码级默认值；持久化设置仍优先于它。
    pub fn with_result_limit_default(
        file: Option<PathBuf>,
        apply_hotkey: Option<ApplyHotkey>,
        apply_start_on_boot: Option<ApplyStartOnBoot>,
        open_path: Option<OpenPath>,
        default_result_limit: usize,
    ) -> Self {
        let (persisted, corrupt_blocked) = Self::read_persisted(file.as_deref());
        // core.* 日志 Path 行(§132,只读):路径 = settings 文件同目录,
        // 与编排层 init 的公式一致(file 随即移入结构体,先算好)。
        let log_path = file
            .as_deref()
            .and_then(|f| f.parent())
            .map(|p| p.join(sakana_protocol::log::LOG_FILE_NAME))
            .unwrap_or_else(|| PathBuf::from(sakana_protocol::log::LOG_FILE_NAME));
        let mut host = Self {
            specs: Vec::new(),
            values: HashMap::new(),
            file,
            persisted,
            core_owned_keys: std::collections::HashSet::new(),
            apply_hotkey,
            apply_start_on_boot,
            open_path,
            restart_required: false,
            corrupt_blocked,
        };
        // core.*:V1 四项 Immediate + 日志 Path 行。
        host.register_specs(core_specs(log_path, default_result_limit));
        // 首次引导完成标志：独立持久化在 settings.tsv，但不占据紧凑设置列表的行位。
        let onboarding = host
            .persisted
            .get(KEY_ONBOARDING_COMPLETED)
            .and_then(|raw| decode_value(SettingKind::Bool, raw))
            .unwrap_or(SettingValue::Bool(false));
        host.values
            .insert(KEY_ONBOARDING_COMPLETED.to_string(), onboarding);
        host
    }

    /// 模块 load 之后注册其 schema。key 必须带
    /// `module.<id>.` 前缀;不符的条目跳过(不 panic)。
    pub fn register_module_specs(&mut self, module_id: &ModuleId, schema: SettingsSchema) {
        let prefix = format!("module.{}.", module_id.as_str());
        self.register_specs(
            schema
                .into_iter()
                .filter(|s| s.key.0.starts_with(&prefix))
                .collect(),
        );
    }

    /// Core 合成的触发词设置行(§128)。触发词是 Core 路由状态,
    /// 不属于模块 schema,但放在模块命名空间下展示;
    /// default = 模块声明值。返回完整 key 供 Core 登记所有权。
    pub fn register_trigger_spec(
        &mut self,
        module_id: &ModuleId,
        module_name: &str,
        default_trigger: &str,
    ) -> String {
        let key = format!("module.{}.trigger", module_id.as_str());
        self.core_owned_keys.insert(key.clone());
        self.register_specs(vec![SettingSpec {
            key: SettingKey(Arc::from(key.as_str())),
            label: format!("{module_name} · 触发词").into(),
            description: Some(
                "在输入开头键入它进入该模块;以字母/数字结尾时后面需跟空格(如 `b github`),标点类直接前缀匹配(如 `/路径`)"
                    .into(),
            ),
            kind: SettingKind::String,
            default: SettingValue::String(default_trigger.to_string()),
            apply_policy: ApplyPolicy::Immediate,
        }]);
        key
    }

    fn register_specs(&mut self, specs: Vec<SettingSpec>) {
        for spec in specs {
            let key = spec.key.0.to_string();
            // first-wins:同 key 重复注册(模块 schema 撞上 Core 合成行,
            // 或模块自身重复)只留第一份——设置页不出双行,spec() 查找
            // 结果确定。
            if self.specs.iter().any(|s| s.key.0.as_ref() == key) {
                logln!("[warn] duplicate setting key skipped: {key}");
                continue;
            }
            if let Err(error) = spec.kind.validate_declaration(&spec.default) {
                logln!("[warn] invalid setting declaration skipped: {key}: {error}");
                continue;
            }
            let value = self
                .persisted
                .get(&key)
                .and_then(|raw| decode_value(spec.kind, raw))
                .filter(|v| spec.kind.validate(v).is_ok())
                .unwrap_or_else(|| spec.default.clone());
            self.values.insert(key, value);
            self.specs.push(spec);
        }
    }

    pub fn spec(&self, key: &str) -> Option<&SettingSpec> {
        self.specs.iter().find(|s| s.key.0.as_ref() == key)
    }

    pub fn value(&self, key: &str) -> Option<&SettingValue> {
        self.values.get(key)
    }

    pub fn hotkey(&self) -> Hotkey {
        match self.values.get(KEY_HOTKEY) {
            Some(SettingValue::Hotkey(h)) => *h,
            _ => Hotkey::default(),
        }
    }

    pub fn module_hotkey(&self, key: &str) -> Option<Hotkey> {
        match self.values.get(key) {
            Some(SettingValue::Hotkey(h)) => Some(*h),
            _ => None,
        }
    }

    pub fn hide_on_focus_loss(&self) -> bool {
        match self.values.get(KEY_HIDE_ON_FOCUS_LOSS) {
            Some(SettingValue::Bool(b)) => *b,
            _ => true,
        }
    }

    pub fn force_english(&self) -> bool {
        match self.values.get(KEY_FORCE_ENGLISH) {
            Some(SettingValue::Bool(b)) => *b,
            _ => true,
        }
    }

    pub fn start_on_boot(&self) -> bool {
        match self.values.get(KEY_START_ON_BOOT) {
            Some(SettingValue::Bool(b)) => *b,
            _ => false,
        }
    }

    pub fn dnd_mode(&self) -> bool {
        match self.values.get(KEY_DND_MODE) {
            Some(SettingValue::Bool(b)) => *b,
            _ => true,
        }
    }

    pub fn auto_update_check(&self) -> bool {
        match self.values.get(KEY_AUTO_UPDATE_CHECK) {
            Some(SettingValue::Bool(enabled)) => *enabled,
            _ => true,
        }
    }

    pub fn query_debounce_ms(&self) -> u64 {
        match self.values.get(KEY_QUERY_DEBOUNCE_MS) {
            Some(SettingValue::Integer(ms)) => (*ms).clamp(0, 500) as u64,
            _ => DEFAULT_QUERY_DEBOUNCE_MS,
        }
    }

    pub fn result_limit(&self) -> usize {
        match self.values.get(KEY_RESULT_LIMIT) {
            Some(SettingValue::Integer(n)) => (*n).clamp(5, 100) as usize,
            _ => DEFAULT_RESULT_LIMIT,
        }
    }

    pub fn onboarding_completed(&self) -> bool {
        match self.values.get(KEY_ONBOARDING_COMPLETED) {
            Some(SettingValue::Bool(b)) => *b,
            _ => false,
        }
    }

    pub fn set_onboarding_completed(&mut self, done: bool) {
        self.commit(KEY_ONBOARDING_COMPLETED, SettingValue::Bool(done));
    }

    /// 模块设置快照(ModuleContext.settings):短 key(去掉
    /// `module.<id>.` 前缀)——模块知道自己的 id,不需要全限定名。
    /// Core 自有的合成行(§128 触发词)不进快照:它不是模块 schema。
    pub fn values_for_module(&self, module_id: &ModuleId) -> ModuleSettings {
        let prefix = format!("module.{}.", module_id.as_str());
        let map = self
            .values
            .iter()
            .filter(|(k, _)| !self.core_owned_keys.contains(*k))
            .filter_map(|(k, v)| {
                k.strip_prefix(&prefix)
                    .map(|short| (short.to_string(), v.clone()))
            })
            .collect();
        ModuleSettings::new(map)
    }

    /// Immediate 的 core.hotkey try-apply:同步回调,失败不 commit。
    pub fn try_apply_hotkey(&mut self, hotkey: &Hotkey) -> Result<(), String> {
        match self.apply_hotkey.as_mut() {
            Some(f) => f(hotkey),
            // 无回调(测试环境):try-apply 视为通过。
            None => Ok(()),
        }
    }

    /// core.start_on_boot try-apply:写登录启动项,失败不 commit。
    pub fn try_apply_start_on_boot(&mut self, on: bool) -> Result<(), String> {
        match self.apply_start_on_boot.as_mut() {
            Some(f) => f(on),
            None => Ok(()),
        }
    }

    /// Path 行激活 = 用系统默认程序打开当前路径值。只读值、校验
    /// kind,然后交给 Host 回调——不是设置变更,不 commit、不 persist。
    pub fn open_path(&mut self, key: &str) -> Result<(), String> {
        let spec = self
            .spec(key)
            .ok_or_else(|| format!("unknown setting: {key}"))?;
        if spec.kind != SettingKind::Path {
            return Err(format!("{key} 不是 Path 类设置"));
        }
        let Some(SettingValue::Path(path)) = self.values.get(key) else {
            return Err(format!("{key} 没有路径值"));
        };
        let path = path.clone();
        match self.open_path.as_mut() {
            Some(f) => f(&path),
            // 无回调(测试环境):视为成功。
            None => Ok(()),
        }
    }

    /// 仅改内存中的已 commit 值,不写盘:Core 对自愈类值(手工
    /// 改坏的空触发词)的归一用——随下一次事务的整体重写落盘。
    pub fn set_value_no_persist(&mut self, key: &str, value: SettingValue) {
        self.values.insert(key.to_string(), value);
    }

    /// commit + persist(顺序的最后两步,永远一起)。
    pub fn commit(&mut self, key: &str, value: SettingValue) {
        self.values.insert(key.to_string(), value);
        self.persist();
    }

    pub fn mark_restart_required(&mut self) {
        self.restart_required = true;
    }

    pub fn restart_required(&self) -> bool {
        self.restart_required
    }

    /// 若磁盘上的 `settings.tsv` 损坏，则进入写保护态（绝不覆写原字节）。
    pub fn is_corrupt_blocked(&self) -> bool {
        self.corrupt_blocked
    }

    pub fn model(&self, view: &SettingsViewState) -> SettingsModel {
        SettingsModel {
            rows: self
                .specs
                .iter()
                .map(|spec| SettingsRow {
                    key: spec.key.0.clone(),
                    label: spec.label.clone(),
                    description: spec.description.clone(),
                    kind: spec.kind,
                    value: self
                        .values
                        .get(spec.key.0.as_ref())
                        .cloned()
                        .unwrap_or_else(|| spec.default.clone()),
                })
                .collect(),
            selected: view.selected.min(self.specs.len().saturating_sub(1)),
            error: view.error.clone(),
            restart_required: self.restart_required,
        }
    }

    pub fn row_count(&self) -> usize {
        self.specs.len()
    }

    // ------------------------------------------------------------------
    // 持久化(版本头 + 整体重写 + tmp rename,与 usage 同一规则)
    // ------------------------------------------------------------------

    fn read_persisted(path: Option<&std::path::Path>) -> (HashMap<String, String>, bool) {
        let mut out = HashMap::new();
        let Some(path) = path else {
            return (out, false);
        };
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (out, false),
            Err(e) => {
                logln!(
                    "[warn] settings file unreadable ({}), write-blocked to preserve bytes: {e}",
                    path.display()
                );
                return (out, true);
            }
        };
        if text.trim().is_empty() {
            return (out, false);
        }
        let mut lines = text.lines();
        if lines.next() != Some(HEADER) {
            logln!(
                "[warn] settings header mismatch ({}), write-blocked to preserve original file",
                path.display()
            );
            return (out, true);
        }
        for line in lines {
            let Some((k, v)) = line.split_once('\t') else {
                continue; // 坏行跳过
            };
            // 更名迁移:core.game_mode → core.dnd_mode。新旧并存时
            // 新 key 赢(与行序无关);旧 key 不写回,自愈。
            if k == KEY_GAME_MODE_LEGACY {
                if !out.contains_key(KEY_DND_MODE) {
                    out.insert(KEY_DND_MODE.to_string(), v.to_string());
                }
            } else {
                out.insert(k.to_string(), v.to_string());
            }
        }
        (out, false)
    }

    fn persist(&self) {
        let Some(path) = &self.file else { return };
        if self.corrupt_blocked {
            logln!(
                "[warn] settings persist skipped because original file is corrupt: {}",
                path.display()
            );
            return;
        }
        let mut text = String::from(HEADER);
        text.push('\n');
        for (k, v) in &self.values {
            // key 由代码构造(命名空间标识符),不含制表符;value 编码后亦然。
            text.push_str(&format!("{k}\t{}\n", encode_value(v)));
        }
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let seq = SETTINGS_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_extension(format!("tsv.{}.{seq}.tmp", std::process::id()));
        let write_ok = (|| -> std::io::Result<()> {
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(text.as_bytes())?;
            f.sync_all()?;
            Ok(())
        })();
        if write_ok.is_err() || std::fs::rename(&tmp, path).is_err() {
            let _ = std::fs::remove_file(&tmp);
            logln!("[warn] settings persist failed: {}", path.display());
        }
    }
}

/// Core settings(V1)。
fn core_specs(log_path: PathBuf, default_result_limit: usize) -> Vec<SettingSpec> {
    vec![
        SettingSpec {
            key: SettingKey(Arc::from(KEY_LOG_FILE)),
            label: "诊断日志".into(),
            description: Some(
                "回车用系统默认程序打开;启动/唤起/模块告警等诊断行,超 1MB 自动滚动一代".into(),
            ),
            kind: SettingKind::Path,
            default: SettingValue::Path(log_path),
            apply_policy: ApplyPolicy::Immediate,
        },
        SettingSpec {
            key: SettingKey(Arc::from(KEY_HOTKEY)),
            label: "全局热键".into(),
            description: Some("唤起 / 隐藏 Launcher（默认 Option+Space，支持实时生效）".into()),
            kind: SettingKind::Hotkey,
            default: SettingValue::Hotkey(Hotkey::default()),
            apply_policy: ApplyPolicy::Immediate,
        },
        SettingSpec {
            key: SettingKey(Arc::from(KEY_QUERY_DEBOUNCE_MS)),
            label: "查询响应延迟".into(),
            description: Some(
                "停止输入后再更新结果，减少连续击键时的闪烁；0 表示立即查询，修改后下一次输入生效"
                    .into(),
            ),
            kind: SettingKind::Integer {
                min: 0,
                max: 500,
                step: 10,
                unit: "ms",
            },
            default: SettingValue::Integer(DEFAULT_QUERY_DEBOUNCE_MS as i64),
            apply_policy: ApplyPolicy::Immediate,
        },
        SettingSpec {
            key: SettingKey(Arc::from(KEY_RESULT_LIMIT)),
            label: "每次结果上限".into(),
            description: Some("每个模块单次查询最多返回多少条；较小数值可减少搜索与渲染开销".into()),
            kind: SettingKind::Integer {
                min: 5,
                max: 100,
                step: 5,
                unit: "条",
            },
            default: SettingValue::Integer(default_result_limit.clamp(5, 100) as i64),
            apply_policy: ApplyPolicy::Immediate,
        },
        SettingSpec {
            key: SettingKey(Arc::from(KEY_FORCE_ENGLISH)),
            label: "唤起时强制切换英文输入法".into(),
            description: Some(
                "唤起时自动切到英文输入源（拼音/首字母与触发词直输），隐藏时恢复原输入法；唤起后仍可手动切中文"
                    .into(),
            ),
            kind: SettingKind::Bool,
            default: SettingValue::Bool(true),
            apply_policy: ApplyPolicy::Immediate,
        },
        SettingSpec {
            key: SettingKey(Arc::from(KEY_HIDE_ON_FOCUS_LOSS)),
            label: "失焦隐藏".into(),
            description: Some("前台焦点离开时自动隐藏窗口；关闭后失焦仅退出聚焦态".into()),
            kind: SettingKind::Bool,
            default: SettingValue::Bool(true),
            apply_policy: ApplyPolicy::Immediate,
        },
        SettingSpec {
            key: SettingKey(Arc::from(KEY_START_ON_BOOT)),
            label: "开机自启".into(),
            description: Some("登录系统时自动启动 sakana（macOS 登录项）".into()),
            kind: SettingKind::Bool,
            default: SettingValue::Bool(false),
            apply_policy: ApplyPolicy::Immediate,
        },
        SettingSpec {
            key: SettingKey(Arc::from(KEY_AUTO_UPDATE_CHECK)),
            label: "自动检查更新".into(),
            description: Some("每天检查一次新版本；发现更新后先显示版本信息，确认后才下载并安装".into()),
            kind: SettingKind::Bool,
            default: SettingValue::Bool(true),
            apply_policy: ApplyPolicy::Immediate,
        },
        SettingSpec {
            key: SettingKey(Arc::from(KEY_DND_MODE)),
            label: "免打扰模式:全屏时不唤起".into(),
            description: Some(
                "前台是全屏应用(游戏、全屏视频)时热键静默失效;只拦截热键唤起,托盘/第二实例照常"
                    .into(),
            ),
            kind: SettingKind::Bool,
            default: SettingValue::Bool(true),
            apply_policy: ApplyPolicy::Immediate,
        },
    ]
}

fn encode_value(v: &SettingValue) -> String {
    match v {
        SettingValue::Bool(b) => b.to_string(),
        SettingValue::Integer(i) => i.to_string(),
        SettingValue::Hotkey(h) => h.to_string(),
        SettingValue::String(s) | SettingValue::Enum(s) => escape(s),
        SettingValue::Path(p) => escape(&p.to_string_lossy()),
    }
}

/// 严格解析:失败返回 None,由调用方回落到规格默认值(§141/§142)。
/// Bool 只认 "true"/"false"——手工改坏的值不能静默变成 false。
fn decode_value(kind: SettingKind, raw: &str) -> Option<SettingValue> {
    Some(match kind {
        SettingKind::Bool => match raw {
            "true" => SettingValue::Bool(true),
            "false" => SettingValue::Bool(false),
            _ => return None,
        },
        SettingKind::Integer { .. } => SettingValue::Integer(raw.parse().ok()?),
        SettingKind::Hotkey => SettingValue::Hotkey(raw.parse().ok()?),
        SettingKind::String => SettingValue::String(unescape(raw)?),
        SettingKind::Enum(_) => SettingValue::Enum(unescape(raw)?),
        SettingKind::Path => SettingValue::Path(PathBuf::from(unescape(raw)?)),
    })
}

/// TSV 转义:反斜杠 + 制表符 + 换行 + 回车。
fn escape(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('\t', "\\t")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
}

fn unescape(s: &str) -> Option<String> {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next() {
                Some('\\') => out.push('\\'),
                Some('t') => out.push('\t'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                _ => return None,
            }
        } else {
            out.push(c);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    #[test]
    fn persisted_value_overrides_default() {
        let dir = std::env::temp_dir().join(format!("sakana-settings-test-{}", std::process::id()));
        let file = dir.join("settings.tsv");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            &file,
            "cue-settings-v1\ncore.hotkey\tctrl+alt+k\ncore.hide_on_focus_loss\tfalse\n",
        )
        .unwrap();

        let host = SettingsHost::new(Some(file.clone()), None, None, None);
        assert_eq!(host.hotkey(), Hotkey::from_str("ctrl+alt+k").unwrap());
        assert!(!host.hide_on_focus_loss());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stale_lockkeys_keys_are_ignored_and_core_rows_still_load() {
        let dir = std::env::temp_dir().join(format!("sakana-lockkeys-test-{}", std::process::id()));
        let file = dir.join("settings.tsv");
        std::fs::create_dir_all(&dir).unwrap();
        // §148 裁撤:锁键行(§144 遗留 + enabled/osd)留在文件里——
        // 无对应 spec 的行加载时忽略,下次整体重写自愈消失;
        // 仍在册的行照常生效。
        std::fs::write(
            &file,
            "cue-settings-v1\ncore.lockkeys.enabled\tfalse\ncore.lockkeys.osd\tfalse\ncore.lockkeys.hold_ms\tabc\ncore.hotkey\tctrl+alt+k\ncore.hide_on_focus_loss\tfalse\n",
        )
        .unwrap();
        let host = SettingsHost::new(Some(file.clone()), None, None, None);
        assert_eq!(host.hotkey(), Hotkey::from_str("ctrl+alt+k").unwrap());
        assert!(!host.hide_on_focus_loss());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_file_falls_back_to_defaults_and_preserves_original_bytes() {
        let dir =
            std::env::temp_dir().join(format!("sakana-settings-test2-{}", std::process::id()));
        let file = dir.join("settings.tsv");
        std::fs::create_dir_all(&dir).unwrap();
        let original = "garbage\ncore.hotkey\tnot-a-hotkey\nbadline\n";
        std::fs::write(&file, original).unwrap();

        let mut host = SettingsHost::new(Some(file.clone()), None, None, None);
        assert!(host.is_corrupt_blocked());
        assert_eq!(host.hotkey(), Hotkey::default());
        assert!(host.hide_on_focus_loss());

        // 即使发生写入，也绝不覆写磁盘上损坏的原文件字节
        host.commit(KEY_HIDE_ON_FOCUS_LOSS, SettingValue::Bool(false));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), original);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_game_mode_key_migrates_to_dnd_mode() {
        let dir =
            std::env::temp_dir().join(format!("sakana-settings-test4-{}", std::process::id()));
        let file = dir.join("settings.tsv");
        std::fs::create_dir_all(&dir).unwrap();

        // 旧 key 读入即映射为新 key。
        std::fs::write(&file, "cue-settings-v1\ncore.game_mode\tfalse\n").unwrap();
        let host = SettingsHost::new(Some(file.clone()), None, None, None);
        assert!(!host.dnd_mode());

        // 新旧并存:新 key 赢,与行序无关。
        for text in [
            "cue-settings-v1\ncore.game_mode\tfalse\ncore.dnd_mode\ttrue\n",
            "cue-settings-v1\ncore.dnd_mode\ttrue\ncore.game_mode\tfalse\n",
        ] {
            std::fs::write(&file, text).unwrap();
            let host = SettingsHost::new(Some(file.clone()), None, None, None);
            assert!(host.dnd_mode());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn commit_persists_and_reloads() {
        let dir =
            std::env::temp_dir().join(format!("sakana-settings-test3-{}", std::process::id()));
        let file = dir.join("settings.tsv");

        let mut host = SettingsHost::new(Some(file.clone()), None, None, None);
        host.commit(KEY_HIDE_ON_FOCUS_LOSS, SettingValue::Bool(false));
        drop(host);

        let host = SettingsHost::new(Some(file.clone()), None, None, None);
        assert!(!host.hide_on_focus_loss());
        assert_eq!(host.hotkey(), Hotkey::default()); // 未动的保持默认
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn onboarding_completed_persists_without_altering_spec_rows() {
        let dir =
            std::env::temp_dir().join(format!("sakana-settings-onboarding-{}", std::process::id()));
        let file = dir.join("settings.tsv");
        let _ = std::fs::remove_dir_all(&dir);

        let mut host = SettingsHost::new(Some(file.clone()), None, None, None);
        assert!(!host.onboarding_completed());
        assert_eq!(host.row_count(), 9);
        host.set_onboarding_completed(true);
        assert!(host.onboarding_completed());
        drop(host);

        let reloaded = SettingsHost::new(Some(file.clone()), None, None, None);
        assert!(reloaded.onboarding_completed());
        assert_eq!(reloaded.row_count(), 9);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
