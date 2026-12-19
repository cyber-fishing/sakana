use crate::hotkey::{Key, Modifiers};
use std::sync::Arc;

/// Action ID。每个结果至少有一个 Primary Action,通常绑定 Enter。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ActionId(pub u32);

impl ActionId {
    pub const PRIMARY: ActionId = ActionId(0);
}

#[derive(Clone, Debug)]
pub struct ActionDescriptor {
    pub id: ActionId,
    pub label: Arc<str>,
    pub shortcut: Option<Shortcut>,
}

impl ActionDescriptor {
    pub fn primary(label: impl Into<Arc<str>>) -> Self {
        Self {
            id: ActionId::PRIMARY,
            label: label.into(),
            shortcut: None,
        }
    }
}

/// Action 快捷键描述。形状与 Hotkey 相同,但不共用一个类型——
/// 两者演化方向不同(热键可配置、Shortcut 由 Module 静态给出)。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shortcut {
    pub modifiers: Modifiers,
    pub key: Key,
}

impl Shortcut {
    pub const fn cmd(key: Key) -> Self {
        Self {
            modifiers: Modifiers {
                ctrl: false,
                alt: false,
                shift: false,
                super_key: true,
            },
            key,
        }
    }

    pub const fn cmd_shift(key: Key) -> Self {
        Self {
            modifiers: Modifiers {
                ctrl: false,
                alt: false,
                shift: true,
                super_key: true,
            },
            key,
        }
    }

    /// 用于 UI 动作菜单与底栏的紧凑键帽符号（如 `⌘P`、`⌘⌫`、`⌘⇧↵`）。
    pub fn display_keycap(self) -> String {
        let mut s = String::new();
        if self.modifiers.ctrl {
            s.push('⌃');
        }
        if self.modifiers.alt {
            s.push('⌥');
        }
        if self.modifiers.shift {
            s.push('⇧');
        }
        if self.modifiers.super_key {
            s.push('⌘');
        }
        match self.key {
            Key::Char(c) => s.push(c.to_ascii_uppercase()),
            Key::Enter => s.push('↵'),
            Key::Backspace => s.push('⌫'),
            Key::Delete => s.push('⌦'),
            Key::Tab => s.push('⇥'),
            Key::Space => s.push_str("Space"),
            other => s.push_str(&format!("{other:?}")),
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptor_and_keycap_formatting() {
        let primary = ActionDescriptor::primary("打开");
        assert_eq!(primary.id, ActionId::PRIMARY);
        assert_eq!(&*primary.label, "打开");
        assert!(primary.shortcut.is_none());

        assert_eq!(Shortcut::cmd(Key::Char('p')).display_keycap(), "⌘P");
        assert_eq!(Shortcut::cmd_shift(Key::Enter).display_keycap(), "⇧⌘↵");
        assert_eq!(Shortcut::cmd(Key::Backspace).display_keycap(), "⌘⌫");
        assert_eq!(Shortcut::cmd(Key::Delete).display_keycap(), "⌘⌦");
        assert_eq!(Shortcut::cmd(Key::Tab).display_keycap(), "⌘⇥");
        assert_eq!(Shortcut::cmd(Key::Space).display_keycap(), "⌘Space");

        let all = Shortcut {
            modifiers: Modifiers {
                ctrl: true,
                alt: true,
                shift: true,
                super_key: true,
            },
            key: Key::F5,
        };
        assert_eq!(all.display_keycap(), "⌃⌥⇧⌘F5");
    }
}
