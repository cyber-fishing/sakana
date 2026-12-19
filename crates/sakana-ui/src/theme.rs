//! 克制的浅/深色系统主题色板。
//!
//! 视觉原则：保持克制也是一种美 —— 利用 Rune 原生 `SystemMaterial::Popover`、
//! 精细 `1px` 发丝边线与清晰字阶，拒绝多余渐变和炫技动效。

use rune::Color;

#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub dark: bool,
    pub surface: Color,
    pub surface_elevated: Color,
    pub window_bg: Color,
    pub sidebar_bg: Color,
    pub card_bg: Color,
    pub preview_bg: Color,
    pub border: Color,
    pub divider: Color,
    pub text: Color,
    pub text_secondary: Color,
    pub text_muted: Color,
    pub selection_bg: Color,
    pub selection_border: Color,
    pub accent: Color,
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
                surface: Color::srgba_u8(0x16, 0x17, 0x1b, 0xd8),
                surface_elevated: Color::srgba_u8(0x1f, 0x21, 0x27, 0xf2),
                window_bg: Color::srgb_u8(0x14, 0x15, 0x19),
                sidebar_bg: Color::srgb_u8(0x19, 0x1b, 0x21),
                card_bg: Color::srgb_u8(0x1e, 0x20, 0x27),
                preview_bg: Color::srgba_u8(0x12, 0x13, 0x17, 0x70),
                border: Color::WHITE.alpha(0.11),
                divider: Color::WHITE.alpha(0.08),
                text: Color::srgb_u8(0xf2, 0xf3, 0xf5),
                text_secondary: Color::srgb_u8(0x9e, 0xa3, 0xb0),
                text_muted: Color::srgb_u8(0x6e, 0x73, 0x80),
                selection_bg: Color::WHITE.alpha(0.10),
                selection_border: Color::WHITE.alpha(0.08),
                accent: Color::srgb_u8(0x5b, 0x9b, 0xf8),
                accent_soft: Color::srgba_u8(0x5b, 0x9b, 0xf8, 0x28),
                badge_bg: Color::WHITE.alpha(0.08),
                keycap_bg: Color::WHITE.alpha(0.07),
                keycap_border: Color::WHITE.alpha(0.11),
                switch_off: Color::WHITE.alpha(0.16),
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
                surface: Color::srgba_u8(0xf9, 0xf9, 0xfb, 0xe2),
                surface_elevated: Color::srgba_u8(0xff, 0xff, 0xff, 0xf5),
                window_bg: Color::srgb_u8(0xf4, 0xf5, 0xf8),
                sidebar_bg: Color::srgb_u8(0xeb, 0xed, 0xf2),
                card_bg: Color::srgb_u8(0xff, 0xff, 0xff),
                preview_bg: Color::srgba_u8(0xf2, 0xf3, 0xf7, 0x88),
                border: Color::BLACK.alpha(0.09),
                divider: Color::BLACK.alpha(0.07),
                text: Color::srgb_u8(0x18, 0x19, 0x1d),
                text_secondary: Color::srgb_u8(0x5e, 0x63, 0x6e),
                text_muted: Color::srgb_u8(0x88, 0x8e, 0x99),
                selection_bg: Color::BLACK.alpha(0.065),
                selection_border: Color::BLACK.alpha(0.06),
                accent: Color::srgb_u8(0x25, 0x63, 0xeb),
                accent_soft: Color::srgba_u8(0x25, 0x63, 0xeb, 0x1a),
                badge_bg: Color::BLACK.alpha(0.055),
                keycap_bg: Color::BLACK.alpha(0.045),
                keycap_border: Color::BLACK.alpha(0.09),
                switch_off: Color::BLACK.alpha(0.15),
                ok_bg: Color::srgba_u8(0x05, 0x96, 0x69, 0x1a),
                ok_text: Color::srgb_u8(0x04, 0x78, 0x57),
                warn_bg: Color::srgba_u8(0xd9, 0x77, 0x06, 0x1a),
                warn_text: Color::srgb_u8(0xb4, 0x53, 0x09),
                error_bg: Color::srgba_u8(0xdc, 0x26, 0x26, 0x18),
                error_text: Color::srgb_u8(0xb9, 0x1c, 0x1c),
            }
        }
    }
}
