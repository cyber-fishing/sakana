//! Rune 声明式启动器视图 —— 克制、通透、高可读性的原生 macOS 启动器界面。

use crate::state::{LauncherState, VISIBLE_ROWS};
use crate::theme::{Palette, format_hotkey_display};
use rune::tok::TextStyle;
use rune::{
    Color, Cx, El, KeyEvent, ScrollSpec, Span, SurfaceFit, SystemMaterial, Tx, WheelEvent, col, el,
    row, spacer, text, text_input,
};
use sakana_core::{ActionMenuModel, InlinePromptModel, SettingsModel, SettingsRow};
use sakana_protocol::{
    ResultAccessory, ResultIcon, ResultPresentation, ResultPreview, SettingKind, SettingValue,
    WakeWidget,
};

const FONT_INPUT: TextStyle = TextStyle::new(16.0, 500.0).lh(24.0);
const FONT_SEARCH_ICON: TextStyle = TextStyle::new(18.0, 500.0);
const FONT_TITLE: TextStyle = TextStyle::new(15.0, 600.0);
const FONT_ROW_TITLE: TextStyle = TextStyle::new(13.5, 500.0).lh(18.0);
const FONT_BODY: TextStyle = TextStyle::new(13.0, 400.0);
const FONT_PREVIEW: TextStyle = TextStyle::new(12.5, 400.0).lh(19.0);
const FONT_WIDGET_BODY: TextStyle = TextStyle::new(12.5, 400.0);
const FONT_LABEL: TextStyle = TextStyle::new(12.0, 500.0);
const FONT_SUB: TextStyle = TextStyle::new(11.5, 400.0).lh(15.0);
const FONT_META: TextStyle = TextStyle::new(11.0, 500.0);
const FONT_KEYCAP: TextStyle = TextStyle::new(10.5, 500.0);

pub fn launcher_view(s: &LauncherState, cx: &mut Cx<LauncherState>) -> El {
    let p = Palette::for_mode(cx.system_dark());

    let content = if let Some(settings) = s.settings_model() {
        settings_view(s, &settings, &p)
    } else {
        search_view(s, &p)
    };

    let mut shell = col()
        .key("sakana-shell")
        .w_full()
        .h_full()
        .radius(14.0)
        .continuous_corners()
        .clip_rounded(14.0)
        .system_material(SystemMaterial::Popover)
        .fill(p.surface)
        .border(1.0, p.border)
        .child(content);

    if let Some(prompt) = s.inline_prompt_model() {
        shell = shell.child(inline_prompt_overlay(s, &prompt, &p));
    } else if let Some(menu) = s.action_menu_model() {
        shell = shell.child(action_menu_overlay(&menu, &p));
    }

    shell
}

fn search_view(s: &LauncherState, p: &Palette) -> El {
    let search_disabled = s.g2_node() != sakana_core::G2Node::SearchInput;
    let search_input = text_input(&s.query, FONT_INPUT)
        .key("search-input")
        .label("搜索应用、剪贴板或收藏夹")
        .disabled(search_disabled)
        .single_line()
        .grow(1.0)
        .color(p.text)
        .placeholder(
            "搜索应用与 Chrome 书签 · c 剪贴板 · f 收藏夹 · x 扩展",
            p.text_muted,
        )
        .on_edit(|st: &mut LauncherState| &mut st.query)
        .on_input_key(|st: &mut LauncherState, ev: &KeyEvent, tx: &mut Tx| {
            st.handle_input_key(ev, tx)
        })
        .on_input_change(|st: &mut LauncherState, tx: &mut Tx| st.on_query_text_changed(tx))
        .on_submit(|st: &mut LauncherState, tx: &mut Tx| st.on_submit(tx));

    let mut header = row()
        .key("search-header")
        .h(54.0)
        .px(16.0)
        .gap(10.0)
        .center_y()
        .window_drag()
        .child(text("⌕").font(FONT_SEARCH_ICON).color(p.text_secondary));

    if let Some(badge) = &s.modal_badge {
        header = header.child(
            row()
                .key("modal-badge")
                .h(24.0)
                .px(9.0)
                .radius(6.0)
                .center_y()
                .fill(p.accent_soft)
                .child(text(badge.as_ref()).font(FONT_LABEL).color(p.accent)),
        );
    }

    header = header.child(search_input);

    let active_preview = s
        .selected
        .and_then(|idx| s.rows.get(idx))
        .and_then(|r| r.preview.as_ref());

    let mut body = col().key("search-body").w_full().grow(1.0);

    // 空输入态唤醒信息槽位（默认零注册、不占高度；未来挂接 To Do / 日程）
    if s.query.text.is_empty() && !s.wake_widgets.is_empty() {
        body = body.child(wake_widgets_strip(&s.wake_widgets, p));
        body = body.child(hairline(p));
    }

    if let Some(preview) = active_preview {
        let list_col = result_list_view(s, p, true).w(304.0).h_full();
        let preview_col = preview_pane_view(s, preview, p).grow(1.0).h_full();
        body = body.child(
            row()
                .key("split-results")
                .w_full()
                .grow(1.0)
                .child(list_col)
                .child(el().w(1.0).h_full().fill(p.divider))
                .child(preview_col),
        );
    } else {
        body = body.child(result_list_view(s, p, false).w_full().grow(1.0));
    }

    col()
        .w_full()
        .h_full()
        .child(header)
        .child(hairline(p))
        .child(body)
        .child(hairline(p))
        .child(footer_bar(s, p))
}

fn wake_widgets_strip(widgets: &[WakeWidget], p: &Palette) -> El {
    let mut strip = row().key("wake-widgets").w_full().px(12.0).py(8.0).gap(8.0);
    for w in widgets.iter().take(2) {
        let mut card = col()
            .key(format!("wake-widget-{}", w.id))
            .grow(1.0)
            .px(10.0)
            .py(7.0)
            .gap(4.0)
            .radius(8.0)
            .fill(p.preview_bg)
            .border(1.0, p.divider)
            .child(text(w.title.as_ref()).font(FONT_META).color(p.text_muted));
        for item in w.items.iter().take(2) {
            let mut line = row().gap(6.0).center_y().child(
                text(item.primary.as_ref())
                    .font(FONT_WIDGET_BODY)
                    .color(if item.done { p.text_muted } else { p.text })
                    .single_line(),
            );
            if let Some(sec) = &item.secondary {
                line = line
                    .child(spacer())
                    .child(text(sec.as_ref()).font(FONT_META).color(p.text_muted));
            }
            card = card.child(line);
        }
        strip = strip.child(card);
    }
    strip
}

fn result_list_view(s: &LauncherState, p: &Palette, compact: bool) -> El {
    if s.rows.is_empty() {
        let empty_msg = if s.query.text.is_empty() {
            "输入关键词开始搜索，或键入 c / f / x 切换模态"
        } else {
            "没有匹配结果"
        };
        return col()
            .key("results-empty")
            .center()
            .padding(24.0)
            .child(text(empty_msg).font(FONT_BODY).color(p.text_muted));
    }

    let start = s.scroll_offset.min(s.rows.len());
    let end = (start + VISIBLE_ROWS).min(s.rows.len());
    let highlight_query = active_highlight_term(s);
    let scrollable = s.rows.len() > VISIBLE_ROWS;
    let mut list = col()
        .key("results-list")
        .min_h(0.0)
        .pt(8.0)
        .pb(8.0)
        .pl(8.0)
        .pr(if scrollable { 14.0 } else { 8.0 })
        .gap(3.0)
        .on_wheel(|st: &mut LauncherState, ev: WheelEvent, tx: &mut Tx| {
            st.handle_list_wheel(ev.dy, tx)
        });
    for (rel_i, pres) in s.rows[start..end].iter().enumerate() {
        let abs_i = start + rel_i;
        let selected = s.selected == Some(abs_i);
        list = list.child(result_row_view(
            s,
            abs_i,
            rel_i,
            pres,
            selected,
            compact,
            highlight_query,
            p,
        ));
    }
    if scrollable {
        let total = s.rows.len() as f32;
        let frac_top = (start as f32 / total).clamp(0.0, 0.85);
        let frac_len = ((VISIBLE_ROWS as f32) / total).clamp(0.15, 1.0);
        let track_h = 310.0;
        let thumb_h = (track_h * frac_len).max(24.0);
        let thumb_top =
            (track_h - thumb_h) * (frac_top / (1.0 - frac_len).max(0.01)).clamp(0.0, 1.0);
        let thumb = el()
            .size(4.0, thumb_h)
            .radius(2.0)
            .fill(p.text_muted.alpha(0.5))
            .pin(None, Some(8.0 + thumb_top), Some(4.0), None);
        el().min_h(0.0).child(list.w_full().h_full()).child(thumb)
    } else {
        list
    }
}

fn active_highlight_term(s: &LauncherState) -> &str {
    let raw = s.query.text.trim();
    if s.modal_badge.is_some() {
        raw.split_once(char::is_whitespace)
            .map(|(_, rest)| rest.trim())
            .unwrap_or("")
    } else {
        raw
    }
}

fn compute_match_spans(query: &str, title: &str, accent: Color) -> Vec<Span> {
    if query.is_empty() || title.is_empty() {
        return Vec::new();
    }
    let char_bytes: Vec<(usize, usize, char)> = title
        .char_indices()
        .map(|(idx, ch)| {
            let lc = if ch.is_ascii() {
                ch.to_ascii_lowercase()
            } else {
                ch.to_lowercase().next().unwrap_or(ch)
            };
            (idx, idx + ch.len_utf8(), lc)
        })
        .collect();
    if char_bytes.is_empty() {
        return Vec::new();
    }

    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for tok in query.split_whitespace() {
        if tok.starts_with('@') || tok.is_empty() {
            continue;
        }
        let q_chars: Vec<char> = tok
            .chars()
            .map(|c| {
                if c.is_ascii() {
                    c.to_ascii_lowercase()
                } else {
                    c.to_lowercase().next().unwrap_or(c)
                }
            })
            .collect();
        if q_chars.is_empty() || q_chars.len() > char_bytes.len() {
            continue;
        }
        // 优先匹配连续子串，高亮成一整段更清晰；否则回退到子序列逐字高亮。
        let mut found_contiguous = false;
        for start_ci in 0..=(char_bytes.len() - q_chars.len()) {
            if (0..q_chars.len()).all(|k| char_bytes[start_ci + k].2 == q_chars[k]) {
                let b_start = char_bytes[start_ci].0;
                let b_end = char_bytes[start_ci + q_chars.len() - 1].1;
                ranges.push((b_start, b_end));
                found_contiguous = true;
                break;
            }
        }
        if !found_contiguous {
            let mut qi = 0;
            let mut sub = Vec::new();
            for &(b_start, b_end, lc) in &char_bytes {
                if qi < q_chars.len() && lc == q_chars[qi] {
                    sub.push((b_start, b_end));
                    qi += 1;
                }
            }
            if qi == q_chars.len() {
                ranges.extend(sub);
            }
        }
    }
    if ranges.is_empty() {
        return Vec::new();
    }
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for (s, e) in ranges {
        if let Some(last) = merged.last_mut()
            && s <= last.1
        {
            last.1 = last.1.max(e);
        } else {
            merged.push((s, e));
        }
    }
    merged
        .into_iter()
        .map(|(s, e)| Span::new(s, e).color(accent).weight(600.0))
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn result_row_view(
    s: &LauncherState,
    index: usize,
    visible_slot: usize,
    pres: &ResultPresentation,
    selected: bool,
    compact: bool,
    highlight_query: &str,
    p: &Palette,
) -> El {
    let icon_box = match &pres.icon {
        Some(ResultIcon::Raster(img)) => {
            if let Some(pixels) = s.lookup_pixels(img) {
                el().size(28.0, 28.0)
                    .radius(6.0)
                    .clip_rounded(6.0)
                    .shrink_by(0.0)
                    .pixels_fit(&pixels, SurfaceFit::Fit)
            } else {
                fallback_glyph_box(pres, selected, p)
            }
        }
        None => fallback_glyph_box(pres, selected, p),
    };

    let mut title_el = text(pres.title.as_ref())
        .font(FONT_ROW_TITLE)
        .color(p.text)
        .single_line()
        .truncate_fade();
    let hl_spans = compute_match_spans(highlight_query, pres.title.as_ref(), p.accent);
    if !hl_spans.is_empty() {
        title_el = title_el.spans(hl_spans);
    }

    let mut text_col = col().grow(1.0).min_w(0.0).gap(2.0).child(title_el);

    if let Some(sub) = &pres.subtitle {
        text_col = text_col.child(
            text(sub.as_ref())
                .font(FONT_SUB)
                .color(p.text_secondary)
                .single_line()
                .truncate_middle(),
        );
    }

    let mut r = row()
        .key(format!("result-row-{index}"))
        .role("option")
        .label(pres.title.as_ref())
        .h(if compact { 50.0 } else { 52.0 })
        .px(10.0)
        .gap(10.0)
        .radius(8.0)
        .continuous_corners()
        .center_y()
        .fill(if selected {
            p.selection_bg
        } else {
            Color::TRANSPARENT
        })
        .border(
            if selected { 1.0 } else { 0.0 },
            if selected {
                p.selection_border
            } else {
                Color::TRANSPARENT
            },
        )
        .child(icon_box)
        .child(text_col)
        .on_press(move |st: &mut LauncherState, tx: &mut Tx| {
            st.click_result_row(index, tx);
        })
        .on_double_press(move |st: &mut LauncherState, tx: &mut Tx| {
            st.select_and_activate_row(index, tx);
        });
    if !selected {
        r = r.hover_fill(p.hover_bg);
    }

    if !compact {
        for badge in pres.badges.iter().take(2) {
            let is_running = badge.text.as_ref() == "运行中";
            r = r.child(
                row()
                    .h(20.0)
                    .px(7.0)
                    .radius(5.0)
                    .center()
                    .shrink_by(0.0)
                    .fill(if is_running { p.ok_bg } else { p.badge_bg })
                    .child(
                        text(badge.text.as_ref())
                            .font(FONT_META)
                            .color(if is_running {
                                p.ok_text
                            } else {
                                p.text_secondary
                            })
                            .single_line(),
                    ),
            );
        }
    }

    if let Some(acc) = &pres.accessory {
        let label = match acc {
            ResultAccessory::Text(t) | ResultAccessory::Shortcut(t) => t.as_ref(),
        };
        r = r.child(
            text(label)
                .font(FONT_META)
                .color(p.text_muted)
                .single_line()
                .shrink_by(0.0),
        );
    } else if !compact && visible_slot < 9 {
        r = r.child(
            text(format!("⌘{}", visible_slot + 1))
                .font(FONT_KEYCAP)
                .color(p.text_muted)
                .single_line()
                .shrink_by(0.0),
        );
    }

    r
}

fn fallback_glyph_box(pres: &ResultPresentation, selected: bool, p: &Palette) -> El {
    let glyph = pres.glyph.as_deref().unwrap_or("•");
    el().size(28.0, 28.0)
        .radius(6.0)
        .center()
        .shrink_by(0.0)
        .fill(if selected { p.accent_soft } else { p.badge_bg })
        .child(text(glyph).font(FONT_ROW_TITLE).color(if selected {
            p.accent
        } else {
            p.text_secondary
        }))
}

fn preview_pane_view(s: &LauncherState, preview: &ResultPreview, p: &Palette) -> El {
    let (content_el, meta) = match preview {
        ResultPreview::Text { content, metadata } => {
            let body = col().grow(1.0).w_full().padding(14.0).child(
                text(content.as_ref())
                    .font(FONT_PREVIEW)
                    .color(p.text)
                    .wrap()
                    .max_lines(14),
            );
            (body, metadata.as_slice())
        }
        ResultPreview::Image {
            thumbnail,
            width,
            height,
            metadata,
            ..
        } => {
            let img_box = if let Some(thumb) = thumbnail
                && let Some(pixels) = s.lookup_pixels(thumb)
            {
                col().grow(1.0).w_full().center().padding(14.0).child(
                    el().size(320.0, 220.0)
                        .radius(8.0)
                        .clip_rounded(8.0)
                        .border(1.0, p.divider)
                        .pixels_fit(&pixels, SurfaceFit::Fit),
                )
            } else {
                col().grow(1.0).w_full().center().padding(14.0).child(
                    text(format!("图片预览 {width}×{height}"))
                        .font(FONT_WIDGET_BODY)
                        .color(p.text_muted),
                )
            };
            (img_box, metadata.as_slice())
        }
        ResultPreview::FileList { paths, metadata } => {
            let mut list = col().grow(1.0).w_full().padding(14.0).gap(6.0);
            for path in paths.iter().take(10) {
                list = list.child(
                    row().px(8.0).py(5.0).radius(6.0).fill(p.badge_bg).child(
                        text(path.as_ref())
                            .font(FONT_SUB)
                            .color(p.text)
                            .single_line()
                            .truncate_middle(),
                    ),
                );
            }
            (list, metadata.as_slice())
        }
    };

    let mut meta_bar = col().w_full().px(14.0).py(10.0).gap(4.0);
    for (k, v) in meta {
        meta_bar = meta_bar.child(
            row()
                .w_full()
                .center_y()
                .child(text(k.as_ref()).font(FONT_META).color(p.text_muted))
                .child(spacer())
                .child(text(v.as_ref()).font(FONT_META).color(p.text_secondary)),
        );
    }

    col()
        .key("preview-pane")
        .fill(p.preview_bg)
        .child(content_el)
        .child(hairline(p))
        .child(meta_bar)
}

fn action_menu_overlay(menu: &ActionMenuModel, p: &Palette) -> El {
    let mut rows_col = col().gap(3.0);
    for (idx, r) in menu.rows.iter().enumerate() {
        let on = idx == menu.selected;
        let mut item = row()
            .key(format!("action-row-{idx}"))
            .role("menuitem")
            .label(r.label.as_ref())
            .h(34.0)
            .px(10.0)
            .radius(7.0)
            .continuous_corners()
            .center_y()
            .fill(if on {
                p.selection_bg
            } else {
                Color::TRANSPARENT
            })
            .child(text(r.label.as_ref()).font(FONT_BODY).color(p.text))
            .on_press(move |st: &mut LauncherState, tx: &mut Tx| {
                st.select_and_activate_action_menu(idx, tx);
            });
        if !on {
            item = item.hover_fill(p.hover_bg);
        }
        if let Some(sc) = &r.shortcut {
            item = item.child(spacer()).child(keycap(sc, p));
        }
        rows_col = rows_col.child(item);
    }

    let card = col()
        .key("action-menu")
        .role("dialog")
        .label("动作菜单")
        .w(312.0)
        .padding(12.0)
        .gap(8.0)
        .radius(12.0)
        .continuous_corners()
        .fill(p.surface_elevated)
        .border(1.0, p.border_strong)
        .shadow(
            14.0,
            36.0,
            Color::BLACK.alpha(if p.dark { 0.58 } else { 0.20 }),
        )
        .child(
            text(menu.item_title.as_ref())
                .font(FONT_SUB)
                .color(p.text_muted)
                .single_line()
                .truncate_middle(),
        )
        .child(hairline(p))
        .child(rows_col);

    el().key("action-menu-scrim")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .fill(Color::BLACK.alpha(if p.dark { 0.44 } else { 0.18 }))
        .center()
        .on_press(|_st: &mut LauncherState, tx: &mut Tx| {
            tx.blur();
        })
        .child(card)
}

fn inline_prompt_overlay(s: &LauncherState, prompt: &InlinePromptModel, p: &Palette) -> El {
    let input = text_input(&s.prompt_edit, FONT_BODY)
        .key("inline-prompt-input")
        .label(prompt.title.as_ref())
        .single_line()
        .grow(1.0)
        .color(p.text)
        .placeholder(prompt.placeholder.as_ref(), p.text_muted)
        .on_edit(|st: &mut LauncherState| st.prompt_edit_mut())
        .on_input_key(|st: &mut LauncherState, ev: &KeyEvent, tx: &mut Tx| {
            st.handle_input_key(ev, tx)
        })
        .on_submit(|st: &mut LauncherState, tx: &mut Tx| st.on_submit(tx));

    let input_box = row()
        .w_full()
        .h(36.0)
        .px(10.0)
        .radius(8.0)
        .center_y()
        .fill(p.preview_bg)
        .border(1.0, p.border_strong)
        .child(input);

    let card = col()
        .key("inline-prompt")
        .role("dialog")
        .label("行内输入")
        .w(372.0)
        .padding(14.0)
        .gap(10.0)
        .radius(12.0)
        .continuous_corners()
        .fill(p.surface_elevated)
        .border(1.0, p.border_strong)
        .shadow(
            14.0,
            36.0,
            Color::BLACK.alpha(if p.dark { 0.58 } else { 0.20 }),
        )
        .child(
            col()
                .gap(2.0)
                .child(text(prompt.title.as_ref()).font(FONT_TITLE).color(p.text))
                .child(
                    text(prompt.item_title.as_ref())
                        .font(FONT_SUB)
                        .color(p.text_muted)
                        .single_line()
                        .truncate_middle(),
                ),
        )
        .child(input_box)
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(spacer())
                .child(keycap("↵ 保存", p))
                .child(keycap("Esc 取消", p)),
        );

    el().key("inline-prompt-scrim")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .fill(Color::BLACK.alpha(if p.dark { 0.46 } else { 0.20 }))
        .center()
        .on_press(|st: &mut LauncherState, tx: &mut Tx| {
            st.prompt_edit.focused = true;
            tx.focus("inline-prompt-input", false);
        })
        .child(card)
}

fn settings_view(s: &LauncherState, model: &SettingsModel, p: &Palette) -> El {
    let header = row()
        .key("settings-header")
        .h(48.0)
        .px(16.0)
        .center_y()
        .window_drag()
        .child(text("sakana 设置").font(FONT_TITLE).color(p.text))
        .child(spacer())
        .child(keycap("Esc 返回", p));

    let mut rows_col = col()
        .key("settings-list")
        .grow(1.0)
        .min_h(0.0)
        .padding(8.0)
        .gap(3.0)
        .scroll(ScrollSpec::default());
    for (idx, r) in model.rows.iter().enumerate() {
        let selected = idx == model.selected;
        rows_col = rows_col.child(settings_row_view(s, idx, r, selected, p));
    }

    let desc = model
        .rows
        .get(model.selected)
        .and_then(|r| r.description.as_deref())
        .unwrap_or("方向键选择，Enter 修改或打开");

    let mut bottom = col().px(14.0).py(9.0).gap(4.0);
    if let Some(err) = &model.error {
        bottom = bottom.child(
            row()
                .px(8.0)
                .py(4.0)
                .radius(6.0)
                .fill(p.error_bg)
                .child(text(err.as_ref()).font(FONT_SUB).color(p.error_text)),
        );
    } else if model.restart_required {
        bottom = bottom.child(
            text("部分改动需重启 sakana 后生效")
                .font(FONT_SUB)
                .color(p.accent),
        );
    }
    bottom = bottom.child(
        text(desc)
            .font(FONT_SUB)
            .color(p.text_muted)
            .single_line()
            .truncate_middle(),
    );

    col()
        .key("settings-view")
        .w_full()
        .h_full()
        .child(header)
        .child(hairline(p))
        .child(rows_col)
        .child(hairline(p))
        .child(bottom)
}

fn settings_row_view(
    s: &LauncherState,
    index: usize,
    r: &SettingsRow,
    selected: bool,
    p: &Palette,
) -> El {
    let value_slot = if s.capturing_hotkey && r.key.as_ref() == "core.hotkey" {
        keycap("按下新快捷键…", p)
    } else if let Some((edit_key, edit_buf)) = &s.editing_setting
        && edit_key == r.key.as_ref()
    {
        text_input(edit_buf, FONT_LABEL)
            .key("settings-inline-input")
            .label(r.label.as_ref())
            .single_line()
            .w(200.0)
            .color(p.text)
            .on_edit(|st: &mut LauncherState| st.inline_edit_mut())
            .on_input_key(|st: &mut LauncherState, ev: &KeyEvent, tx: &mut Tx| {
                st.handle_input_key(ev, tx)
            })
    } else {
        match (&r.kind, &r.value) {
            (SettingKind::Bool, SettingValue::Bool(on)) => bool_switch(*on, p),
            (SettingKind::Hotkey, SettingValue::Hotkey(hk)) => {
                keycap(&format_hotkey_display(hk), p)
            }
            (SettingKind::Enum(options), SettingValue::Enum(val)) => {
                let label = options
                    .iter()
                    .find(|o| o.value == val)
                    .map(|o| o.label)
                    .unwrap_or(val.as_str());
                keycap(label, p)
            }
            (SettingKind::Path, SettingValue::Path(path)) => {
                text(path.to_string_lossy().into_owned())
                    .font(FONT_SUB)
                    .color(p.accent)
                    .single_line()
                    .truncate_middle()
                    .max_w(260.0)
                    .shrink_by(0.0)
            }
            (_, SettingValue::String(v)) => text(if v.is_empty() { "(空)" } else { v.as_str() })
                .font(FONT_LABEL)
                .color(p.accent)
                .single_line()
                .shrink_by(0.0),
            (_, SettingValue::Integer(n)) => keycap(&n.to_string(), p),
            _ => text("").font(FONT_LABEL),
        }
    };

    let mut row_el = row()
        .key(format!("setting-row-{index}"))
        .h(38.0)
        .px(10.0)
        .gap(12.0)
        .radius(7.0)
        .continuous_corners()
        .center_y()
        .fill(if selected {
            p.selection_bg
        } else {
            Color::TRANSPARENT
        })
        .on_press(move |st: &mut LauncherState, tx: &mut Tx| {
            st.click_settings_row(index, tx);
        })
        .child(text(r.label.as_ref()).font(FONT_BODY).color(p.text))
        .child(spacer())
        .child(value_slot);
    if !selected {
        row_el = row_el.hover_fill(p.hover_bg);
    }
    row_el
}

fn footer_bar(s: &LauncherState, p: &Palette) -> El {
    let left = if let Some(err) = &s.error {
        row().px(7.0).py(2.0).radius(4.0).fill(p.error_bg).child(
            text(err.as_str())
                .font(FONT_META)
                .color(p.error_text)
                .single_line()
                .truncate(),
        )
    } else {
        let count_hint = if s.rows.is_empty() {
            "sakana".to_string()
        } else if s.rows.len() > VISIBLE_ROWS {
            let cur = s.selected.map(|i| i + 1).unwrap_or(1);
            format!("{cur}/{} 项 · 滚轮翻页", s.rows.len())
        } else {
            format!("{} 项", s.rows.len())
        };
        text(count_hint)
            .font(FONT_META)
            .color(p.text_muted)
            .single_line()
            .truncate()
    };

    let settings_btn = keycap("⌘, 设置", p).key("footer-settings-btn").on_press(
        |st: &mut LauncherState, tx: &mut Tx| {
            st.request_open_settings(tx);
        },
    );

    row()
        .key("footer-bar")
        .h(30.0)
        .px(14.0)
        .gap(8.0)
        .center_y()
        .child(left)
        .child(spacer())
        .child(keycap("↵ 执行", p))
        .child(keycap("⇥ 动作", p))
        .child(settings_btn)
}

fn bool_switch(on: bool, p: &Palette) -> El {
    let knob = el().size(12.0, 12.0).radius(6.0).fill(Color::WHITE).pin(
        Some(if on { 16.0 } else { 2.0 }),
        Some(2.0),
        None,
        None,
    );
    el().size(30.0, 16.0)
        .radius(8.0)
        .fill(if on { p.accent } else { p.switch_off })
        .child(knob)
}

fn keycap(label: &str, p: &Palette) -> El {
    row()
        .h(20.0)
        .px(6.0)
        .radius(5.0)
        .center()
        .shrink_by(0.0)
        .fill(p.keycap_bg)
        .border(1.0, p.keycap_border)
        .child(
            text(label)
                .font(FONT_KEYCAP)
                .color(p.text_secondary)
                .single_line(),
        )
}

fn hairline(p: &Palette) -> El {
    el().h(1.0).w_full().fill(p.divider)
}
