use std::fmt;

/// Module 错误模型。V1 不需要复杂的 error hierarchy。
///
/// Module 与 Core 同进程,外部数据失败必须返回本类型而不是 panic。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModuleError {
    Unavailable(String),
    QueryFailed(String),
    ActivationFailed(String),
    Io(String),
    InvalidState(String),
    Internal(String),
}

impl fmt::Display for ModuleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable(m) => write!(f, "module unavailable: {m}"),
            Self::QueryFailed(m) => write!(f, "query failed: {m}"),
            Self::ActivationFailed(m) => write!(f, "activation failed: {m}"),
            Self::Io(m) => write!(f, "io error: {m}"),
            Self::InvalidState(m) => write!(f, "invalid state: {m}"),
            Self::Internal(m) => write!(f, "internal error: {m}"),
        }
    }
}

impl std::error::Error for ModuleError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_formats_all_variants() {
        let cases = [
            (
                ModuleError::Unavailable("x".into()),
                "module unavailable: x",
            ),
            (ModuleError::QueryFailed("q".into()), "query failed: q"),
            (
                ModuleError::ActivationFailed("a".into()),
                "activation failed: a",
            ),
            (ModuleError::Io("disk".into()), "io error: disk"),
            (ModuleError::InvalidState("s".into()), "invalid state: s"),
            (ModuleError::Internal("i".into()), "internal error: i"),
        ];
        for (err, expected) in cases {
            let as_std: &dyn std::error::Error = &err;
            assert_eq!(as_std.to_string(), expected);
        }
    }
}
