//! 串行化多槽位全局热键生命周期控制器（纯 Rust，零平台绑定）。
//!
//! 解决初始化热键设置与引导录制阶段的三类竞争：
//! 1. **录制劫持竞争**：录制热键期间通过引用计数挂起（`set_capture_suspended(true)`）
//!    临时注销本应用全部全局热键，防止按下当前热键被系统 Carbon/全局热键截获并拉起启动器；
//!    退出录制 / 取消 / 切页 / 关窗后自动恢复全部槽位。
//! 2. **冷启动 vs 用户操作竞争**：通过 `user_modified_slots` 记录用户已显式改动的槽位，
//!    迟到的冷启动 `init_boot` 绝不覆盖用户新设置的热键。
//! 3. **单锁原子换绑**：冲突检查、系统注册、槽位更新与旧柄注销在同一互斥锁内完成，
//!    消除两次加锁间隙导致的 `RegId` 泄漏或并发交错覆写。

use sakana_protocol::{Hotkey, Key};
use std::collections::{HashMap, HashSet};
use std::fmt::Debug;
use std::sync::Mutex;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HotkeyBindError {
    Conflict,
    PermissionDenied,
    Invalid(String),
    NotRunning,
    Other(String),
}

pub trait HotkeyBackend: Send + Sync + 'static {
    type RegId: Copy + Eq + Debug + Send + 'static;

    fn register(&self, slot: &str, hotkey: &Hotkey) -> Result<Self::RegId, HotkeyBindError>;
    fn unregister(&self, id: Self::RegId);
    fn conflict_owner(&self, hotkey: &Hotkey) -> Option<String>;
}

struct ControllerState<B: HotkeyBackend> {
    backend: Option<B>,
    desired: HashMap<String, Hotkey>,
    registered: HashMap<String, (B::RegId, Hotkey)>,
    user_modified_slots: HashSet<String>,
    suspend_depth: usize,
}

impl<B: HotkeyBackend> Default for ControllerState<B> {
    fn default() -> Self {
        Self {
            backend: None,
            desired: HashMap::new(),
            registered: HashMap::new(),
            user_modified_slots: HashSet::new(),
            suspend_depth: 0,
        }
    }
}

pub struct HotkeyController<B: HotkeyBackend> {
    inner: Mutex<ControllerState<B>>,
}

impl<B: HotkeyBackend> Default for HotkeyController<B> {
    fn default() -> Self {
        Self::new()
    }
}

fn has_valid_global_modifier(hk: &Hotkey) -> bool {
    let is_fn_key = matches!(
        hk.key,
        Key::F1
            | Key::F2
            | Key::F3
            | Key::F4
            | Key::F5
            | Key::F6
            | Key::F7
            | Key::F8
            | Key::F9
            | Key::F10
            | Key::F11
            | Key::F12
    );
    is_fn_key || hk.modifiers.ctrl || hk.modifiers.alt || hk.modifiers.super_key
}

fn format_bind_error<B: HotkeyBackend>(
    backend: &B,
    hotkey: &Hotkey,
    err: HotkeyBindError,
) -> String {
    match err {
        HotkeyBindError::Conflict => {
            if let Some(owner) = backend.conflict_owner(hotkey) {
                format!("热键 {hotkey} 已被 {owner} 占用，保留原热键")
            } else {
                format!("热键 {hotkey} 已被其他应用占用，保留原热键")
            }
        }
        HotkeyBindError::PermissionDenied => "系统拒绝了全局热键权限请求，保留原热键".into(),
        HotkeyBindError::NotRunning => "热键服务尚未就绪，请稍后重试".into(),
        HotkeyBindError::Invalid(msg) => format!("无效快捷键 {hotkey}: {msg}"),
        HotkeyBindError::Other(msg) => format!("注册热键 {hotkey} 失败: {msg}"),
    }
}

impl<B: HotkeyBackend> HotkeyController<B> {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(ControllerState::default()),
        }
    }

    pub fn attach_backend(&self, backend: B) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.backend = Some(backend);
    }

    /// 在事件循环启动前预先播种已知期望热键槽位，避免用户操作早于 `init_boot` 到达时漏检同应用内槽位互冲。
    pub fn seed_desired(&self, initial_slots: &[(&str, Hotkey)]) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        for &(slot, hotkey) in initial_slots {
            if !guard.user_modified_slots.contains(slot) {
                guard.desired.entry(slot.to_string()).or_insert(hotkey);
            }
        }
    }

    /// 冷启动幂等初始化全部热键槽位：
    /// 若用户已在迟到的启动回调前修改过某槽位，保留用户值绝不覆写；
    /// 若此时正处于热键录制挂起态，仅记录期望映射，待退出录制后统一恢复注册。
    pub fn init_boot(&self, initial_slots: &[(&str, Hotkey)]) -> Vec<(String, String)> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut warnings = Vec::new();

        for &(slot, hotkey) in initial_slots {
            if guard.user_modified_slots.contains(slot) {
                continue;
            }
            if !has_valid_global_modifier(&hotkey) {
                warnings.push((
                    slot.to_string(),
                    "全局热键至少需要 ⌘ / ⌃ / ⌥ 修饰键或功能键".into(),
                ));
                continue;
            }
            // 同应用内槽位互检，避免配置文件手改导致两个入口重复绑定
            if let Some(other) = guard
                .desired
                .iter()
                .find(|(k, v)| k.as_str() != slot && **v == hotkey)
                .map(|(k, _)| k.clone())
            {
                warnings.push((
                    slot.to_string(),
                    format!("热键 {hotkey} 与 {other} 重复，已跳过"),
                ));
                continue;
            }
            guard.desired.insert(slot.to_string(), hotkey);
            if guard.suspend_depth > 0 {
                continue;
            }
            if guard
                .registered
                .get(slot)
                .is_some_and(|(_, cur)| *cur == hotkey)
            {
                continue;
            }
            let Some(backend) = guard.backend.as_ref() else {
                warnings.push((slot.to_string(), "热键服务尚未就绪".into()));
                continue;
            };
            match backend.register(slot, &hotkey) {
                Ok(new_id) => {
                    if let Some((old_id, _)) =
                        guard.registered.insert(slot.to_string(), (new_id, hotkey))
                        && old_id != new_id
                        && let Some(backend) = guard.backend.as_ref()
                    {
                        backend.unregister(old_id);
                    }
                }
                Err(err) => {
                    let msg = format_bind_error(backend, &hotkey, err);
                    warnings.push((slot.to_string(), msg));
                }
            }
        }
        warnings
    }

    /// 挂起 / 恢复本应用全部全局热键（供热键录制期避让 Carbon / OS 截获）。
    pub fn set_capture_suspended(&self, suspend: bool) -> Vec<(String, String)> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut warnings = Vec::new();
        if suspend {
            guard.suspend_depth = guard.suspend_depth.saturating_add(1);
            if guard.suspend_depth == 1 {
                let drained: Vec<_> = guard.registered.drain().collect();
                if let Some(backend) = guard.backend.as_ref() {
                    for (_, (id, _)) in drained {
                        backend.unregister(id);
                    }
                }
            }
            return warnings;
        }

        if guard.suspend_depth == 0 {
            return warnings;
        }
        guard.suspend_depth -= 1;
        if guard.suspend_depth > 0 {
            return warnings;
        }

        let desired_list: Vec<(String, Hotkey)> =
            guard.desired.iter().map(|(k, v)| (k.clone(), *v)).collect();
        for (slot, hotkey) in desired_list {
            if guard
                .registered
                .get(&slot)
                .is_some_and(|(_, cur)| *cur == hotkey)
            {
                continue;
            }
            let Some(backend) = guard.backend.as_ref() else {
                break;
            };
            match backend.register(&slot, &hotkey) {
                Ok(id) => {
                    if let Some((old_id, _)) = guard.registered.insert(slot, (id, hotkey))
                        && old_id != id
                        && let Some(backend) = guard.backend.as_ref()
                    {
                        backend.unregister(old_id);
                    }
                }
                Err(err) => {
                    let msg = format_bind_error(backend, &hotkey, err);
                    warnings.push((slot, msg));
                }
            }
        }
        warnings
    }

    /// 事务化变更单个热键槽位：
    /// - 全程单锁保护，零并发交错窗口；
    /// - 无论是否处于录制挂起态，都会立即校验修饰键、本应用内槽位互冲与系统级外部占用；
    /// - 任何冲突或权限拒绝均完整保留旧热键。
    pub fn apply(&self, slot: &str, hotkey: Hotkey) -> Result<(), String> {
        if !has_valid_global_modifier(&hotkey) {
            return Err("全局热键至少需要 ⌘ / ⌃ / ⌥ 修饰键或功能键".into());
        }

        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        for (other_slot, other_hk) in &guard.desired {
            if other_slot != slot && *other_hk == hotkey {
                return Err(format!(
                    "热键 {hotkey} 已绑定给 {other_slot}，请换一个组合键"
                ));
            }
        }

        // 未挂起且已生效的相同热键直接幂等返回
        if guard.suspend_depth == 0
            && guard.desired.get(slot) == Some(&hotkey)
            && guard
                .registered
                .get(slot)
                .is_some_and(|(_, cur)| *cur == hotkey)
        {
            guard.user_modified_slots.insert(slot.to_string());
            return Ok(());
        }

        let Some(backend) = guard.backend.as_ref() else {
            return Err("热键服务尚未就绪，请稍后重试".into());
        };
        let new_id = backend
            .register(slot, &hotkey)
            .map_err(|err| format_bind_error(backend, &hotkey, err))?;

        guard.desired.insert(slot.to_string(), hotkey);
        guard.user_modified_slots.insert(slot.to_string());

        if guard.suspend_depth > 0 {
            // 录制尚未结束：已确认外部无冲突，先立即释放探测句柄，待退出录制时统一恢复
            let stale_id = guard.registered.remove(slot).map(|(id, _)| id);
            if let Some(backend) = guard.backend.as_ref() {
                backend.unregister(new_id);
                if let Some(old_id) = stale_id
                    && old_id != new_id
                {
                    backend.unregister(old_id);
                }
            }
        } else if let Some((old_id, _)) =
            guard.registered.insert(slot.to_string(), (new_id, hotkey))
            && old_id != new_id
            && let Some(backend) = guard.backend.as_ref()
        {
            backend.unregister(old_id);
        }
        Ok(())
    }

    pub fn is_suspended(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .suspend_depth
            > 0
    }

    pub fn desired_snapshot(&self) -> HashMap<String, Hotkey> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .desired
            .clone()
    }

    pub fn registered_snapshot(&self) -> HashMap<String, Hotkey> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .registered
            .iter()
            .map(|(k, (_, hk))| (k.clone(), *hk))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sakana_protocol::Modifiers;
    use std::sync::Arc;

    #[derive(Default)]
    struct FakeOsState {
        next_id: u64,
        live: HashMap<u64, (String, Hotkey)>,
        external: HashMap<Hotkey, String>,
    }

    #[derive(Clone, Default)]
    struct FakeBackend {
        os: Arc<Mutex<FakeOsState>>,
    }

    impl FakeBackend {
        fn reserve_external(&self, hk: Hotkey, owner: &str) {
            self.os
                .lock()
                .unwrap()
                .external
                .insert(hk, owner.to_string());
        }

        fn live_count(&self) -> usize {
            self.os.lock().unwrap().live.len()
        }

        fn live_hotkeys(&self) -> HashSet<Hotkey> {
            self.os
                .lock()
                .unwrap()
                .live
                .values()
                .map(|(_, hk)| *hk)
                .collect()
        }
    }

    impl HotkeyBackend for FakeBackend {
        type RegId = u64;

        fn register(&self, slot: &str, hotkey: &Hotkey) -> Result<Self::RegId, HotkeyBindError> {
            let mut g = self.os.lock().unwrap();
            if g.external.contains_key(hotkey) {
                return Err(HotkeyBindError::Conflict);
            }
            if g.live.values().any(|(_, hk)| hk == hotkey) {
                return Err(HotkeyBindError::Conflict);
            }
            g.next_id += 1;
            let id = g.next_id;
            g.live.insert(id, (slot.to_string(), *hotkey));
            Ok(id)
        }

        fn unregister(&self, id: Self::RegId) {
            self.os.lock().unwrap().live.remove(&id);
        }

        fn conflict_owner(&self, hotkey: &Hotkey) -> Option<String> {
            self.os.lock().unwrap().external.get(hotkey).cloned()
        }
    }

    fn hk(alt: bool, shift: bool, super_key: bool, key: Key) -> Hotkey {
        Hotkey {
            modifiers: Modifiers {
                ctrl: false,
                alt,
                shift,
                super_key,
            },
            key,
        }
    }

    #[test]
    fn suspend_during_capture_prevents_os_hijack_and_restores_cleanly() {
        let backend = FakeBackend::default();
        let ctrl = HotkeyController::new();
        ctrl.attach_backend(backend.clone());

        let h_main = hk(true, false, false, Key::Space);
        let h_clip = hk(true, true, false, Key::Char('v'));
        let h_fav = hk(true, true, false, Key::Char('f'));
        assert!(
            ctrl.init_boot(&[
                ("core.hotkey", h_main),
                ("module.clipboard.hotkey", h_clip),
                ("module.favorites.hotkey", h_fav),
            ])
            .is_empty()
        );
        assert_eq!(backend.live_count(), 3);

        // 进入录制态：全部 OS 句柄临时注销，按下当前热键不再被系统截获
        ctrl.set_capture_suspended(true);
        assert!(ctrl.is_suspended());
        assert_eq!(backend.live_count(), 0);

        // 录制期间允许重新提交同一个热键（不误报自冲突）
        assert!(ctrl.apply("core.hotkey", h_main).is_ok());
        assert_eq!(backend.live_count(), 0);

        // 录制期间仍然拦截本应用其他槽位冲突
        let self_conflict = ctrl.apply("core.hotkey", h_clip).unwrap_err();
        assert!(self_conflict.contains("module.clipboard.hotkey"));

        // 录制期间拦截外部系统冲突（如 Spotlight Cmd+Space）
        let spotlight = hk(false, false, true, Key::Space);
        backend.reserve_external(spotlight, "Spotlight");
        let ext_err = ctrl.apply("core.hotkey", spotlight).unwrap_err();
        assert!(ext_err.contains("Spotlight"));

        // 录制新热键 Cmd+K 并退出录制
        let new_main = hk(false, false, true, Key::Char('k'));
        assert!(ctrl.apply("core.hotkey", new_main).is_ok());
        assert_eq!(backend.live_count(), 0);
        assert!(ctrl.set_capture_suspended(false).is_empty());
        assert!(!ctrl.is_suspended());
        assert_eq!(backend.live_count(), 3);
        let live = backend.live_hotkeys();
        assert!(live.contains(&new_main));
        assert!(live.contains(&h_clip));
        assert!(live.contains(&h_fav));
        assert!(!live.contains(&h_main));
    }

    #[test]
    fn delayed_boot_init_never_clobbers_user_modified_slot() {
        let backend = FakeBackend::default();
        let ctrl = HotkeyController::new();
        ctrl.attach_backend(backend.clone());

        let user_hk = hk(false, false, true, Key::Char('j'));
        let default_hk = hk(true, false, false, Key::Space);
        let clip_hk = hk(true, true, false, Key::Char('v'));

        // 用户在引导页抢先改了 core.hotkey，随后迟到的 boot init 才到达
        assert!(ctrl.apply("core.hotkey", user_hk).is_ok());
        assert!(
            ctrl.init_boot(&[
                ("core.hotkey", default_hk),
                ("module.clipboard.hotkey", clip_hk),
            ])
            .is_empty()
        );

        let desired = ctrl.desired_snapshot();
        assert_eq!(desired.get("core.hotkey"), Some(&user_hk));
        assert_eq!(desired.get("module.clipboard.hotkey"), Some(&clip_hk));
        assert_eq!(backend.live_count(), 2);
        assert!(backend.live_hotkeys().contains(&user_hk));
        assert!(!backend.live_hotkeys().contains(&default_hk));
    }

    #[test]
    fn rejects_shift_only_and_handles_nested_or_extra_resumes() {
        let backend = FakeBackend::default();
        let ctrl = HotkeyController::new();
        ctrl.attach_backend(backend.clone());

        let shift_only = hk(false, true, false, Key::Char('a'));
        assert!(ctrl.apply("core.hotkey", shift_only).is_err());

        // 未挂起时多调 resume 不 panic
        assert!(ctrl.set_capture_suspended(false).is_empty());

        let valid = hk(true, false, false, Key::Space);
        assert!(ctrl.apply("core.hotkey", valid).is_ok());
        assert_eq!(backend.live_count(), 1);

        // 嵌套挂起两层，仅在彻底解挂后恢复
        ctrl.set_capture_suspended(true);
        ctrl.set_capture_suspended(true);
        assert_eq!(backend.live_count(), 0);
        ctrl.set_capture_suspended(false);
        assert!(ctrl.is_suspended());
        assert_eq!(backend.live_count(), 0);
        ctrl.set_capture_suspended(false);
        assert!(!ctrl.is_suspended());
        assert_eq!(backend.live_count(), 1);
    }
}
