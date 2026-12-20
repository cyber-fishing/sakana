//! 克制的浅/深色系统主题色板与快捷键显示格式化。
//!
//! 视觉原则：保持克制也是一种美 —— 利用 Rune 原生 `SystemMaterial::Popover`、
//! 连续圆角、精细 `1px` 发丝分隔线与清晰层级，拒绝多余嵌套框与炫技动效。

use rune::Color;
use sakana_protocol::{Hotkey, Key as ProtoKey};

#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub dark: bool,
    pub surface: Color,
    pub surface_elevated: Color,
    pub window_bg: Color,
    pub sidebar_bg: Color,
    pub card_bg: Color,
    pub preview_bg: Color,
    pub hover_bg: Color,
    pub border: Color,
    pub border_strong: Color,
    pub divider: Color,
    pub text: Color,
    pub text_secondary: Color,
    pub text_muted: Color,
    pub selection_bg: Color,
    pub selection_border: Color,
    pub accent: Color,
    pub accent_ink: Color,
    pub accent_hover: Color,
    pub accent_soft: Color,
    pub badge_bg: Color,
    pub keycap_bg: Color,
    pub keycap_border: Color,
    pub switch_off: Color,
    pub ok_bg: Color,
    pub ok_text: Color,
    pub warn_bg: Color,
    pub warn_text: Color,
    pub error_bg: Color,
    pub error_text: Color,
}

impl Palette {
    pub fn for_mode(dark: bool) -> Self {
        if dark {
            Self {
                dark: true,
                // 配合 macOS SystemMaterial::Popover 呈现通透且高对比的深色磨砂面板
                surface: Color::srgba_u8(0x17, 0x1a, 0x20, 0xed),
                surface_elevated: Color::srgba_u8(0x23, 0x26, 0x2f, 0xfb),
                window_bg: Color::srgb_u8(0x14, 0x15, 0x19),
                sidebar_bg: Color::srgb_u8(0x1a, 0x1c, 0x22),
                card_bg: Color::srgb_u8(0x1f, 0x22, 0x29),
                preview_bg: Color::srgba_u8(0x11, 0x12, 0x16, 0x76),
                hover_bg: Color::WHITE.alpha(0.06),
                border: Color::WHITE.alpha(0.085),
                border_strong: Color::WHITE.alpha(0.15),
                divider: Color::WHITE.alpha(0.065),
                text: Color::srgb_u8(0xf2, 0xf3, 0xf5),
                text_secondary: Color::srgb_u8(0xb5, 0xbd, 0xcb),
                text_muted: Color::srgb_u8(0x96, 0x9e, 0xaf),
                selection_bg: Color::srgba_u8(0x53, 0x92, 0xff, 0x35),
                selection_border: Color::srgba_u8(0x85, 0xb4, 0xff, 0x27),
                accent: Color::srgb_u8(0x25, 0x65, 0xd0),
                accent_ink: Color::srgb_u8(0x90, 0xbf, 0xff),
                accent_hover: Color::srgb_u8(0x31, 0x70, 0xd4),
                accent_soft: Color::srgba_u8(0x4f, 0x8f, 0xf7, 0x28),
                badge_bg: Color::WHITE.alpha(0.075),
                keycap_bg: Color::WHITE.alpha(0.07),
                keycap_border: Color::WHITE.alpha(0.12),
                switch_off: Color::WHITE.alpha(0.17),
                ok_bg: Color::srgba_u8(0x10, 0xb9, 0x81, 0x26),
                ok_text: Color::srgb_u8(0x6e, 0xe7, 0xb7),
                warn_bg: Color::srgba_u8(0xf5, 0x9e, 0x0b, 0x24),
                warn_text: Color::srgb_u8(0xfc, 0xd3, 0x4d),
                error_bg: Color::srgba_u8(0xef, 0x44, 0x44, 0x26),
                error_text: Color::srgb_u8(0xfc, 0xa5, 0xa5),
            }
        } else {
            Self {
                dark: false,
                surface: Color::srgba_u8(0xfc, 0xfd, 0xff, 0xf2),
                surface_elevated: Color::srgba_u8(0xff, 0xff, 0xff, 0xfc),
                window_bg: Color::srgb_u8(0xf4, 0xf5, 0xf8),
                sidebar_bg: Color::srgb_u8(0xeb, 0xed, 0xf2),
                card_bg: Color::srgb_u8(0xff, 0xff, 0xff),
                preview_bg: Color::srgba_u8(0xf2, 0xf3, 0xf7, 0x8a),
                hover_bg: Color::BLACK.alpha(0.045),
                border: Color::BLACK.alpha(0.08),
                border_strong: Color::BLACK.alpha(0.13),
                divider: Color::BLACK.alpha(0.06),
                text: Color::srgb_u8(0x18, 0x19, 0x1d),
                text_secondary: Color::srgb_u8(0x5b, 0x60, 0x6b),
                text_muted: Color::srgb_u8(0x63, 0x6c, 0x7c),
                selection_bg: Color::srgba_u8(0x2c, 0x78, 0xf2, 0x1b),
                selection_border: Color::srgba_u8(0x2c, 0x78, 0xf2, 0x20),
                accent: Color::srgb_u8(0x1c, 0x60, 0xcf),
                accent_ink: Color::srgb_u8(0x14, 0x50, 0xb0),
                accent_hover: Color::srgb_u8(0x1d, 0x4e, 0xd8),
                accent_soft: Color::srgba_u8(0x25, 0x63, 0xeb, 0x18),
                badge_bg: Color::BLACK.alpha(0.05),
                keycap_bg: Color::BLACK.alpha(0.045),
                keycap_border: Color::BLACK.alpha(0.10),
                switch_off: Color::BLACK.alpha(0.15),
                ok_bg: Color::srgba_u8(0x05, 0x96, 0x69, 0x18),
                ok_text: Color::srgb_u8(0x04, 0x78, 0x57),
                warn_bg: Color::srgba_u8(0xd9, 0x77, 0x06, 0x18),
                warn_text: Color::srgb_u8(0xb4, 0x53, 0x09),
                error_bg: Color::srgba_u8(0xdc, 0x26, 0x26, 0x16),
                error_text: Color::srgb_u8(0xb9, 0x1c, 0x1c),
            }
        }
    }
}

/// 将 `Hotkey` 格式化为原生 macOS 键帽样式（如 `⌥ Space`、`⌥⇧V`、`⌘K`），
/// 避免在设置页裸露原始小写配置串 `alt+space`。
pub fn format_hotkey_display(hk: &Hotkey) -> String {
    let mut mods = String::new();
    if hk.modifiers.ctrl {
        mods.push('⌃');
    }
    if hk.modifiers.alt {
        mods.push('⌥');
    }
    if hk.modifiers.shift {
        mods.push('⇧');
    }
    if hk.modifiers.super_key {
        mods.push('⌘');
    }
    let (key_str, needs_space) = match hk.key {
        ProtoKey::Space => ("Space".to_string(), true),
        ProtoKey::Tab => ("Tab".to_string(), true),
        ProtoKey::Enter => ("↵".to_string(), false),
        ProtoKey::Escape => ("Esc".to_string(), true),
        ProtoKey::Backspace => ("⌫".to_string(), false),
        ProtoKey::Delete => ("⌦".to_string(), false),
        ProtoKey::Insert => ("Ins".to_string(), true),
        ProtoKey::Up => ("↑".to_string(), false),
        ProtoKey::Down => ("↓".to_string(), false),
        ProtoKey::Left => ("←".to_string(), false),
        ProtoKey::Right => ("→".to_string(), false),
        ProtoKey::Home => ("Home".to_string(), true),
        ProtoKey::End => ("End".to_string(), true),
        ProtoKey::PageUp => ("PgUp".to_string(), true),
        ProtoKey::PageDown => ("PgDn".to_string(), true),
        ProtoKey::F1 => ("F1".to_string(), true),
        ProtoKey::F2 => ("F2".to_string(), true),
        ProtoKey::F3 => ("F3".to_string(), true),
        ProtoKey::F4 => ("F4".to_string(), true),
        ProtoKey::F5 => ("F5".to_string(), true),
        ProtoKey::F6 => ("F6".to_string(), true),
        ProtoKey::F7 => ("F7".to_string(), true),
        ProtoKey::F8 => ("F8".to_string(), true),
        ProtoKey::F9 => ("F9".to_string(), true),
        ProtoKey::F10 => ("F10".to_string(), true),
        ProtoKey::F11 => ("F11".to_string(), true),
        ProtoKey::F12 => ("F12".to_string(), true),
        ProtoKey::Char(c) => (c.to_ascii_uppercase().to_string(), false),
    };
    if !mods.is_empty() && needs_space {
        format!("{mods} {key_str}")
    } else {
        format!("{mods}{key_str}")
    }
}
