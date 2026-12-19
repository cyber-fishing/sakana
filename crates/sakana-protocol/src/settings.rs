use crate::hotkey::Hotkey;
use std::path::PathBuf;
use std::sync::Arc;

/// 设置 key。带完整命名空间(`core.*` / `module.<module-id>.*`)。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SettingKey(pub Arc<str>);

/// 声明式设置控件。UI 只根据 kind 渲染，不为模块特设表单。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingKind {
    /// 开关：点击立即提交。
    Bool,
    /// 有界整数：步进按钮或直接输入；unit 仅用于显示，持久化仍是基础单位。
    Integer {
        min: i64,
        max: i64,
        step: i64,
        unit: &'static str,
    },
    /// 单行填空：Enter/保存提交，Esc/取消放弃。
    String,
    /// 单选：少量选项使用分段控件。
    Enum(&'static [SettingOption]),
    /// 只读资源路径：提供系统打开动作，不伪装成可编辑文本。
    Path,
    /// 全局热键录制器。
    Hotkey,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SettingOption {
    pub value: &'static str,
    pub label: &'static str,
}

impl SettingKind {
    /// 校验 schema 本身与默认值，防止坏声明进入设置中心。
    pub fn validate_declaration(self, default: &SettingValue) -> Result<(), String> {
        if let Self::Integer { min, max, step, .. } = self {
            if min > max {
                return Err(format!("整数设置范围颠倒: {min}–{max}"));
            }
            if step <= 0 {
                return Err(format!("整数设置步进必须为正数: {step}"));
            }
        }
        self.validate(default)
            .map_err(|error| format!("默认值不符合设置声明: {error}"))
    }

    pub fn validate(self, value: &SettingValue) -> Result<(), String> {
        match (self, value) {
            (Self::Integer { min, max, .. }, SettingValue::Integer(n))
                if (min..=max).contains(n) =>
            {
                Ok(())
            }
            (Self::Integer { min, max, .. }, SettingValue::Integer(_)) => {
                Err(format!("请输入 {min}–{max} 之间的整数"))
            }
            (Self::Enum(options), SettingValue::Enum(v))
                if options.iter().any(|o| o.value == v) =>
            {
                Ok(())
            }
            (Self::Enum(options), SettingValue::Enum(_)) => Err(format!(
                "可选值:{}",
                options
                    .iter()
                    .map(|o| o.label)
                    .collect::<Vec<_>>()
                    .join(" / ")
            )),
            (Self::Bool, SettingValue::Bool(_))
            | (Self::String, SettingValue::String(_))
            | (Self::Path, SettingValue::Path(_))
            | (Self::Hotkey, SettingValue::Hotkey(_)) => Ok(()),
            _ => Err(format!("type mismatch: expected {self:?}")),
        }
    }
}

/// 设置值。注意 `core.*` 的设置值必须是 OS-neutral 数据描述。
#[derive(Clone, Debug, PartialEq)]
pub enum SettingValue {
    Bool(bool),
    Integer(i64),
    String(String),
    Enum(String),
    Path(PathBuf),
    Hotkey(Hotkey),
}

/// `apply_policy` 是每个设置的事务挂载点,不可省略。
#[derive(Clone, Debug)]
pub struct SettingSpec {
    pub key: SettingKey,
    pub label: Arc<str>,
    pub description: Option<Arc<str>>,
    pub kind: SettingKind,
    pub default: SettingValue,
    pub apply_policy: ApplyPolicy,
}

pub type SettingsSchema = Vec<SettingSpec>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApplyPolicy {
    Immediate,
    ReloadModule,
    RestartApplication,
}

/// 一次设置变更的全部改动(同一 Module 维度)。
#[derive(Clone, Debug, Default)]
pub struct SettingsChangeSet {
    pub changes: Vec<(SettingKey, SettingValue)>,
}

#[cfg(test)]
mod tests {
    use super::*;

    const OPTS: &[SettingOption] = &[
        SettingOption {
            value: "fast",
            label: "快速",
        },
        SettingOption {
            value: "full",
            label: "完整",
        },
    ];

    #[test]
    fn validate_covers_all_kinds_and_errors() {
        assert!(
            SettingKind::Bool
                .validate(&SettingValue::Bool(true))
                .is_ok()
        );
        assert!(
            SettingKind::String
                .validate(&SettingValue::String("ok".into()))
                .is_ok()
        );
        assert!(
            SettingKind::Path
                .validate(&SettingValue::Path(PathBuf::from("/tmp")))
                .is_ok()
        );
        assert!(
            SettingKind::Hotkey
                .validate(&SettingValue::Hotkey(Hotkey::default()))
                .is_ok()
        );

        let int_kind = SettingKind::Integer {
            min: 1,
            max: 10,
            step: 1,
            unit: "项",
        };
        assert!(int_kind.validate(&SettingValue::Integer(1)).is_ok());
        assert!(int_kind.validate(&SettingValue::Integer(10)).is_ok());
        assert!(
            int_kind
                .validate(&SettingValue::Integer(11))
                .unwrap_err()
                .contains("1–10")
        );

        let enum_kind = SettingKind::Enum(OPTS);
        assert!(
            enum_kind
                .validate(&SettingValue::Enum("fast".into()))
                .is_ok()
        );
        assert!(
            int_kind
                .validate_declaration(&SettingValue::Integer(10))
                .is_ok()
        );
        assert!(
            SettingKind::Integer {
                min: 10,
                max: 1,
                step: 1,
                unit: "",
            }
            .validate_declaration(&SettingValue::Integer(5))
            .is_err()
        );
        assert!(
            SettingKind::Integer {
                min: 1,
                max: 10,
                step: 0,
                unit: "",
            }
            .validate_declaration(&SettingValue::Integer(5))
            .is_err()
        );
        assert!(
            int_kind
                .validate_declaration(&SettingValue::Integer(11))
                .is_err()
        );

        let err = enum_kind
            .validate(&SettingValue::Enum("unknown".into()))
            .unwrap_err();
        assert!(err.contains("快速") && err.contains("完整"));

        assert!(
            SettingKind::Bool
                .validate(&SettingValue::Integer(1))
                .unwrap_err()
                .contains("type mismatch")
        );
    }
}
