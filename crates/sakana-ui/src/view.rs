//! Rune 声明式启动器视图 —— 克制、通透、高可读性的原生 macOS 启动器界面。

use crate::icons;
use crate::state::{FOOTER_H, HEADER_H, LIST_PAD, LauncherState, ROW_GAP, ROW_H};
use crate::theme::{Palette, format_hotkey_display};
use rune::tok::TextStyle;
use rune::{
    Color, Cx, El, KeyEvent, ScrollSpec, Span, SurfaceFit, SystemMaterial, Tx, WheelEvent, col, el,
    icon, row, spacer, text, text_input,
};
use sakana_core::G1Node;
use sakana_core::{ActionMenuModel, InlinePromptModel, SettingsModel, SettingsRow};
use sakana_protocol::{ActionId, QueryFilter};
use sakana_protocol::{
    ResultAccessory, ResultIcon, ResultPresentation, ResultPreview, SettingKind, SettingValue,
    WakeWidget,
};

const FONT_INPUT: TextStyle = TextStyle::new(17.0, 500.0).lh(24.0);
const FONT_TITLE: TextStyle = TextStyle::new(15.0, 600.0);
const FONT_ROW_TITLE: TextStyle = TextStyle::new(14.0, 500.0).lh(18.0);
const FONT_BODY: TextStyle = TextStyle::new(13.0, 400.0);
const FONT_PREVIEW: TextStyle = TextStyle::new(12.5, 400.0).lh(19.0);
const FONT_WIDGET_BODY: TextStyle = TextStyle::new(12.5, 400.0);
const FONT_LABEL: TextStyle = TextStyle::new(12.0, 500.0);
const FONT_SUB: TextStyle = TextStyle::new(12.0, 400.0).lh(15.0);
const FONT_META: TextStyle = TextStyle::new(11.0, 500.0);
const FONT_KEYCAP: TextStyle = TextStyle::new(11.5, 500.0);

pub fn launcher_view(s: &LauncherState, cx: &mut Cx<LauncherState>) -> El {
    cx.press_cursor(rune::Cursor::Pointer);
    let p = Palette::for_mode(cx.system_dark());

    let window_size = cx.window_size();
    let window_width = window_size.0;
    let content = if let Some(settings) = s.settings_model() {
        settings_view(s, &settings, &p)
    } else {
        search_view(s, &p, window_size)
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
        .child(if s.core.in_action_menu() || s.core.in_inline_prompt() {
            content.inert()
        } else {
            content
        });

    if let Some(prompt) = s.inline_prompt_model() {
        shell = shell.child(inline_prompt_overlay(s, &prompt, &p, window_width));
    } else if let Some(menu) = s.action_menu_model() {
        shell = shell.child(action_menu_overlay(&menu, &p, window_width));
    }

    shell
}

fn scope_shortcuts(s: &LauncherState, p: &Palette) -> El {
    let mut bar = row().gap(4.0).center_y().no_window_drag().shrink_by(0.0);
    for (id, name, trigger) in s.core.launcher_shortcuts().take(3) {
        let id = id.clone();
        if let Some(filter) = s.core.home_filter(&id) {
            let target = id.clone();
            bar = bar.child(
                row()
                    .key(format!("scope-filter-{}", filter.token))
                    .role("button")
                    .label(format!("打开{}", filter.label))
                    .h(30.0)
                    .px(7.0)
                    .gap(4.0)
                    .radius(7.0)
                    .center_y()
                    .hover_fill(p.hover_bg)
                    .child(icon(&icons::STAR, 14.0).color(p.accent))
                    .child(
                        text(filter.label)
                            .font(FONT_LABEL)
                            .color(p.text)
                            .single_line(),
                    )
                    .on_press(move |st: &mut LauncherState, tx: &mut Tx| {
                        st.open_module_with_query(target.clone(), format!("{} ", filter.token), tx);
                    }),
            );
        }
        let hotkey_hint = s
            .core
            .module_hotkey(&format!("module.{id}.hotkey"))
            .map(|hk| format_hotkey_display(&hk));
        let word = trigger.chars().last().is_some_and(char::is_alphanumeric);
        let trigger_hint = if word {
            format!("{trigger} 空格")
        } else {
            trigger
        };
        let hint = hotkey_hint.as_deref().unwrap_or(&trigger_hint);
        let a11y_label = match &hotkey_hint {
            Some(hk) => format!("打开{name}，按 {hk} 或输入 {trigger_hint}"),
            None => format!("打开{name}，输入 {trigger_hint}"),
        };
        bar = bar.child(
            row()
                .key(format!("scope-{id}"))
                .role("button")
                .label(a11y_label)
                .h(30.0)
                .px(6.0)
                .gap(6.0)
                .radius(7.0)
                .center_y()
                .hover_fill(p.hover_bg)
                .child(
                    text(name)
                        .font(FONT_LABEL)
                        .color(p.text_secondary)
                        .max_w(64.0)
                        .single_line()
                        .truncate(),
                )
                .child(keycap(hint, p).max_w(62.0))
                .on_press(move |st: &mut LauncherState, tx: &mut Tx| {
                    st.open_module(id.clone(), tx)
                }),
        );
    }
    bar
}

fn filter_bar(filters: &[QueryFilter], input: &str, p: &Palette) -> El {
    let (active, _) = QueryFilter::split(filters, input);
    let mut bar = row()
        .padding(2.0)
        .gap(1.0)
        .center_y()
        .no_window_drag()
        .shrink_by(0.0)
        .radius(8.0)
        .fill(p.badge_bg);
    for (label, token) in
        std::iter::once(("全部", None)).chain(filters.iter().map(|f| (f.label, Some(f.token))))
    {
        let selected = token == active;
        let mut button = row()
            .key(format!("filter-{}", token.unwrap_or("all")))
            .a11y_selected(selected)
            .role("button")
            .label(format!("{label} {}", token.unwrap_or("")))
            .h(25.0)
            .px(8.0)
            .center()
            .radius(6.0)
            .fill(if selected {
                p.card_bg
            } else {
                Color::TRANSPARENT
            })
            .child(text(label).font(FONT_LABEL).color(if selected {
                p.accent_ink
            } else {
                p.text_secondary
            }))
            .on_press(move |st: &mut LauncherState, tx: &mut Tx| {
                let (_, words) = QueryFilter::split(st.core.query_filters(), &st.query.text);
                let query = match token {
                    Some(t) => format!("{t} {words}"),
                    None => words,
                };
                st.replace_query(query, tx);
            });
        if !selected {
            button = button.hover_fill(p.hover_bg);
        }
        bar = bar.child(button);
    }
    bar
}

fn search_view(s: &LauncherState, p: &Palette, window_size: (f32, f32)) -> El {
    let (window_width, window_height) = window_size;
    let search_disabled = s.g2_node() != sakana_core::G2Node::SearchInput;
    let placeholder = match s.g1_node() {
        G1Node::SearchClipboard => "搜索剪贴板历史",
        G1Node::SearchFavorites => "搜索收藏、别名或浏览器书签",
        G1Node::SearchExt => "搜索扩展命令，空格后输入参数",
        _ => "搜索应用、书签或算式",
    };
    let search_input = text_input(&s.query, FONT_INPUT)
        .key("search-input")
        .label(placeholder)
        .disabled(search_disabled)
        .single_line()
        .no_window_drag()
        .grow(1.0)
        .min_w(0.0)
        .color(p.text)
        .placeholder(placeholder, p.text_muted)
        .on_edit(|st: &mut LauncherState| &mut st.query)
        .on_input_key(|st: &mut LauncherState, ev: &KeyEvent, tx: &mut Tx| {
            st.handle_input_key(ev, tx)
        })
        .on_input_change(|st: &mut LauncherState, tx: &mut Tx| st.on_query_text_changed(tx))
        .on_submit(|st: &mut LauncherState, tx: &mut Tx| st.on_submit(tx));

    let mut header = row()
        .key("search-header")
        .h(HEADER_H)
        .shrink_by(0.0)
        .pl(17.0)
        .pr(12.0)
        .gap(11.0)
        .center_y()
        .window_drag();
    if let Some(badge) = &s.modal_badge {
        header = header.child(
            row()
                .key("modal-badge")
                .role("button")
                .label("返回主搜索，Esc")
                .no_window_drag()
                .h(29.0)
                .px(9.0)
                .gap(6.0)
                .radius(7.0)
                .center_y()
                .shrink_by(0.0)
                .fill(p.accent_soft)
                .hover_fill(p.selection_bg)
                .child(icon(&icons::BACK, 15.0).color(p.accent_ink))
                .child(text(badge.as_ref()).font(FONT_LABEL).color(p.accent_ink))
                .on_press(|st: &mut LauncherState, tx: &mut Tx| {
                    st.handle_input_key(&KeyEvent::from(rune::Key::Escape), tx);
                }),
        );
    } else {
        header = header.child(
            icon(&icons::SEARCH, 21.0)
                .color(p.text_secondary)
                .shrink_by(0.0),
        );
    }
    header = header.child(search_input);

    if !s.query.text.is_empty() {
        header = header.child(
            el().key("clear-query")
                .role("button")
                .label("清空搜索")
                .size(26.0, 26.0)
                .radius(13.0)
                .center()
                .no_window_drag()
                .shrink_by(0.0)
                .hover_fill(p.hover_bg)
                .child(icon(&icons::CLOSE, 16.0).color(p.text_secondary))
                .on_press(|st: &mut LauncherState, tx: &mut Tx| {
                    st.replace_query(String::new(), tx)
                }),
        );
    }
    let filters = s.core.query_filters();
    let inline_filters = !filters.is_empty() && window_width >= 460.0;
    let stacked_filters = !filters.is_empty() && !inline_filters;
    if inline_filters {
        header = header.child(filter_bar(filters, &s.query.text, p));
    } else if filters.is_empty()
        && window_width >= 580.0
        && s.query.text.is_empty()
        && s.modal_badge.is_none()
        && s.active_preedit().is_empty()
    {
        header = header.child(scope_shortcuts(s, p));
    }

    let active_preview = s
        .selected
        .and_then(|idx| s.rows.get(idx))
        .and_then(|r| r.preview.as_ref());

    let mut body = col().key("search-body").w_full().grow(1.0).min_h(0.0);
    let mut extra_body_h = 0.0_f32;

    if stacked_filters {
        extra_body_h += 40.0;
        body = body
            .child(
                row()
                    .key("filter-subbar")
                    .w_full()
                    .px(12.0)
                    .py(5.0)
                    .center_y()
                    .shrink_by(0.0)
                    .child(filter_bar(filters, &s.query.text, p)),
            )
            .child(hairline(p));
    }

    // 空输入态唤醒信息槽位（默认零注册、不占高度；未来挂接 To Do / 日程）
    if s.show_widgets() {
        extra_body_h += 77.0;
        body = body.child(wake_widgets_strip(&s.wake_widgets, p));
        body = body.child(hairline(p));
    }

    let available_list_h = (window_height - HEADER_H - FOOTER_H - 2.0 - extra_body_h).max(0.0);

    if let Some(preview) = active_preview
        && window_width >= 540.0
    {
        let list_col = result_list_view(s, p, true, available_list_h)
            .w(318.0)
            .shrink_by(0.0)
            .h_full();
        let preview_col = preview_pane_view(s, preview, p)
            .grow(1.0)
            .min_w(0.0)
            .h_full();
        body = body.child(
            row()
                .key("split-results")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .child(list_col)
                .child(el().w(1.0).h_full().fill(p.divider))
                .child(preview_col),
        );
    } else {
        body = body.child(
            result_list_view(s, p, false, available_list_h)
                .w_full()
                .grow(1.0)
                .min_h(0.0),
        );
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
            .min_w(0.0)
            .px(10.0)
            .py(7.0)
            .gap(4.0)
            .radius(8.0)
            .fill(p.preview_bg)
            .border(1.0, p.divider)
            .child(
                text(w.title.as_ref())
                    .font(FONT_META)
                    .color(p.text_muted)
                    .single_line()
                    .truncate()
                    .min_w(0.0),
            );
        for item in w.items.iter().take(2) {
            let mut line = row().gap(6.0).center_y().child(
                text(item.primary.as_ref())
                    .font(FONT_WIDGET_BODY)
                    .color(if item.done { p.text_muted } else { p.text })
                    .single_line()
                    .truncate()
                    .min_w(0.0),
            );
            if let Some(sec) = &item.secondary {
                line = line.child(spacer()).child(
                    text(sec.as_ref())
                        .font(FONT_META)
                        .color(p.text_muted)
                        .single_line()
                        .shrink_by(0.0),
                );
            }
            card = card.child(line);
        }
        strip = strip.child(card);
    }
    strip
}

fn result_list_view(s: &LauncherState, p: &Palette, compact: bool, available_h: f32) -> El {
    if s.rows.is_empty() {
        let pending = s
            .core
            .session()
            .is_some_and(|session| session.results_pending);
        let mut offer_bookmark_settings = false;
        let (title, detail) = if pending {
            ("正在搜索…", "")
        } else if s.error.is_some() {
            ("搜索失败", "查看下方提示后重试")
        } else if s.g1_node() == G1Node::SearchFavorites
            && let (Some(source), words) = QueryFilter::split(s.core.query_filters(), &s.query.text)
            && words.is_empty()
        {
            match source {
                "@bm" => {
                    offer_bookmark_settings = true;
                    ("没有读到浏览器书签", "")
                }
                "@pinned" => ("没有置顶记录", "在剪贴板中按 ⌘P 收藏常用内容"),
                _ => ("没有自定义收藏", "打开设置 → 收藏夹，添加链接、路径或片段"),
            }
        } else if !s.query.text.trim().is_empty() {
            ("没有匹配结果", "试试更短的关键词，或清空搜索")
        } else {
            match s.g1_node() {
                G1Node::SearchClipboard => ("暂无剪贴板记录", "复制文字、图片或文件后，在这里查看"),
                G1Node::SearchFavorites => (
                    "还没有收藏",
                    "在剪贴板中按 ⌘P 收藏，或前往设置添加链接和片段",
                ),
                G1Node::SearchExt => (
                    "还没有扩展命令",
                    "在设置的「扩展」页打开目录，添加 TOML 命令文件",
                ),
                _ => (
                    "搜索应用或书签",
                    "输入名称、拼音或首字母，也可以直接粘贴网址",
                ),
            }
        };
        let mut empty = col().key("results-empty").px(16.0).center().gap(6.0).child(
            text(title)
                .font(FONT_ROW_TITLE)
                .color(p.text_secondary)
                .wrap(),
        );
        if offer_bookmark_settings {
            empty = empty.child(
                row()
                    .key("open-bookmark-sources")
                    .role("button")
                    .label("查看书签来源")
                    .h(28.0)
                    .px(12.0)
                    .radius(7.0)
                    .center()
                    .fill(p.accent_soft)
                    .hover_fill(p.hover_bg)
                    .no_window_drag()
                    .child(text("查看书签来源").font(FONT_LABEL).color(p.accent_ink))
                    .on_press(|st: &mut LauncherState, tx: &mut Tx| {
                        st.request_settings_tab(Some(crate::SettingsTab::Favorites), tx);
                    }),
            );
        }
        if !detail.is_empty() {
            empty = empty.child(text(detail).font(FONT_SUB).color(p.text_muted).wrap());
        }
        return empty;
    }
    let fit_rows = (((available_h - 2.0 * LIST_PAD + ROW_GAP) / (ROW_H + ROW_GAP))
        .floor()
        .max(1.0)) as usize;
    let visible = s.visible_rows().min(fit_rows);
    let mut start = s.scroll_offset.min(s.rows.len().saturating_sub(visible));
    if let Some(sel) = s.selected {
        if sel < start {
            start = sel;
        } else if sel >= start + visible {
            start = sel + 1 - visible;
        }
    }
    let end = (start + visible).min(s.rows.len());
    let filters = s.core.query_filters();
    let terms;
    let highlight_query = if filters.is_empty() {
        s.query.text.trim()
    } else {
        (_, terms) = QueryFilter::split(filters, &s.query.text);
        &terms
    };
    let scrollable = s.rows.len() > visible;
    let mut list = col()
        .key("results-list")
        .role("listbox")
        .label("搜索结果")
        .min_h(0.0)
        .py(LIST_PAD)
        .pl(LIST_PAD)
        .pr(if scrollable { 14.0 } else { 8.0 })
        .gap(ROW_GAP)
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
        let track_h = (available_h.min(s.list_height()) - 2.0 * LIST_PAD).max(24.0);
        let thumb_h = (track_h * visible as f32 / s.rows.len() as f32).clamp(24.0, track_h);
        let max_scroll = (s.rows.len() - visible).max(1) as f32;
        let thumb_top = (track_h - thumb_h) * (start as f32 / max_scroll).clamp(0.0, 1.0);
        let thumb = el()
            .size(4.0, thumb_h)
            .radius(2.0)
            .fill(p.text_muted.alpha(0.5))
            .pin(None, Some(LIST_PAD + thumb_top), Some(4.0), None);
        el().min_h(0.0).child(list.w_full().h_full()).child(thumb)
    } else {
        list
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
                el().size(30.0, 30.0)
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
    let hl_spans: Vec<Span> = if !pres.title_highlights.is_empty() {
        let title_str = pres.title.as_ref();
        pres.title_highlights
            .iter()
            .copied()
            .filter(|&(start, end)| {
                start < end
                    && end <= title_str.len()
                    && title_str.is_char_boundary(start)
                    && title_str.is_char_boundary(end)
            })
            .map(|(start, end)| Span::new(start, end).color(p.accent_ink).weight(600.0))
            .collect()
    } else {
        compute_match_spans(highlight_query, pres.title.as_ref(), p.accent_ink)
    };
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
        .a11y_selected(selected)
        .label(pres.title.as_ref())
        .h(ROW_H)
        .shrink_by(0.0)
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
            1.0,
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

    if compact && pres.badges.iter().any(|b| b.text.as_ref() == "★ 收藏") {
        r = r.child(icon(&icons::STAR, 14.0).color(p.warn_text).shrink_by(0.0));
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
                            .max_w(112.0)
                            .single_line()
                            .truncate(),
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
                .max_w(if compact { 65.0 } else { 130.0 })
                .single_line()
                .truncate()
                .shrink_by(0.0),
        );
    }
    if !compact {
        r = r.child(
            text(format!("⌘{}", visible_slot + 1))
                .font(FONT_KEYCAP)
                .color(if selected { p.accent_ink } else { p.text_muted })
                .single_line()
                .shrink_by(0.0),
        );
    }

    r
}

fn fallback_glyph_box(pres: &ResultPresentation, selected: bool, p: &Palette) -> El {
    let glyph = pres.glyph.as_deref().unwrap_or("•");
    let symbol = match glyph {
        "⌘" | "•" => Some(&icons::APPS),
        "⎘" => Some(&icons::CLIP),
        "▸" => Some(&icons::COMMAND),
        "▣" => Some(&icons::PHOTO),
        "▤" => Some(&icons::FILE),
        "↗" => Some(&icons::LINK),
        "★" => Some(&icons::STAR),
        "=" => Some(&icons::CALC),
        "⌕" => Some(&icons::SEARCH),
        _ => None,
    };
    let mark = match symbol {
        Some(shape) => icon(shape, 17.0),
        None => text(glyph).font(FONT_ROW_TITLE),
    };
    el().size(30.0, 30.0)
        .radius(8.0)
        .center()
        .shrink_by(0.0)
        .fill(if selected { p.accent_soft } else { p.badge_bg })
        .child(mark.color(if selected {
            p.accent_ink
        } else {
            p.text_secondary
        }))
}

fn preview_pane_view(s: &LauncherState, preview: &ResultPreview, p: &Palette) -> El {
    let scroll = || {
        col()
            .key("preview-scroll")
            .grow(1.0)
            .min_h(0.0)
            .w_full()
            .scroll(ScrollSpec::default())
            .padding(16.0)
            .gap(6.0)
    };
    let (content_el, meta) = match preview {
        ResultPreview::Text { content, metadata } => {
            let body = scroll().child(
                text(content.as_ref())
                    .font(FONT_PREVIEW)
                    .color(p.text)
                    .wrap_anywhere()
                    .shrink_by(0.0),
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
            let frame = col().grow(1.0).min_h(0.0).w_full().center().padding(14.0);
            let image = if let Some(thumb) = thumbnail
                && let Some(pixels) = s.lookup_pixels(thumb)
            {
                frame.child(
                    el().w_full()
                        .h_full()
                        .radius(7.0)
                        .clip_rounded(7.0)
                        .pixels_fit(&pixels, SurfaceFit::Fit),
                )
            } else {
                frame
                    .gap(8.0)
                    .child(icon(&icons::PHOTO, 26.0).color(p.text_muted))
                    .child(
                        text(format!("暂无预览  ·  {width} × {height}"))
                            .font(FONT_WIDGET_BODY)
                            .color(p.text_secondary),
                    )
            };
            (image, metadata.as_slice())
        }
        ResultPreview::FileList { paths, metadata } => {
            let mut list = scroll();
            for path in paths.iter().take(50) {
                list = list.child(
                    row()
                        .w_full()
                        .px(8.0)
                        .py(6.0)
                        .gap(6.0)
                        .center_y()
                        .radius(6.0)
                        .fill(p.badge_bg)
                        .shrink_by(0.0)
                        .child(
                            icon(&icons::FILE, 15.0)
                                .color(p.text_secondary)
                                .shrink_by(0.0),
                        )
                        .child(
                            text(path.as_ref())
                                .font(FONT_SUB)
                                .color(p.text)
                                .single_line()
                                .truncate_middle()
                                .min_w(0.0),
                        ),
                );
            }
            if paths.len() > 50 {
                list = list.child(
                    text(format!("另有 {} 项", paths.len() - 50))
                        .font(FONT_SUB)
                        .color(p.text_muted),
                );
            }
            (list, metadata.as_slice())
        }
    };

    let mut pane = col()
        .key("preview-pane")
        .fill(p.preview_bg)
        .child(content_el);
    if !meta.is_empty() {
        let mut meta_bar = col().w_full().px(16.0).py(12.0).gap(5.0).shrink_by(0.0);
        for (k, v) in meta {
            meta_bar = meta_bar.child(
                row()
                    .w_full()
                    .center_y()
                    .gap(12.0)
                    .child(
                        text(k.as_ref())
                            .font(FONT_SUB)
                            .color(p.text_muted)
                            .shrink_by(0.0),
                    )
                    .child(spacer())
                    .child(
                        text(v.as_ref())
                            .font(FONT_SUB)
                            .color(p.text_secondary)
                            .max_w(228.0)
                            .min_w(0.0)
                            .single_line()
                            .truncate_middle(),
                    ),
            );
        }
        pane = pane.child(hairline(p)).child(meta_bar);
    }
    pane
}

fn action_menu_overlay(menu: &ActionMenuModel, p: &Palette, window_width: f32) -> El {
    let mut rows_col = col().gap(3.0);
    for (idx, r) in menu.rows.iter().enumerate() {
        let on = idx == menu.selected;
        let destructive = matches!(r.label.as_ref(), "删除此条记录" | "退出应用" | "移出收藏夹");
        if destructive {
            rows_col = rows_col.child(hairline(p));
        }
        let mut item = row()
            .key(format!("action-row-{idx}"))
            .role("menuitem")
            .a11y_selected(on)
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
            .child(
                text(r.label.as_ref())
                    .font(FONT_BODY)
                    .color(if destructive { p.error_text } else { p.text })
                    .single_line()
                    .truncate(),
            )
            .on_press(move |st: &mut LauncherState, tx: &mut Tx| {
                st.select_and_activate_action_menu(idx, tx);
            });
        if !on {
            item = item.hover_fill(p.hover_bg);
        }
        if idx == 0 {
            item = item.child(spacer()).child(keycap("↵", p));
        } else if let Some(sc) = &r.shortcut {
            item = item.child(spacer()).child(keycap(sc, p));
        }
        rows_col = rows_col.child(item);
    }

    let card = col()
        .key("action-menu")
        .role("dialog")
        .a11y_modal()
        .label("动作菜单")
        .w(312.0f32.min((window_width - 24.0).max(200.0)))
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
        .on_press(|_: &mut LauncherState| {})
        .child(
            row()
                .gap(8.0)
                .center_y()
                .child(
                    text(menu.item_title.as_ref())
                        .font(FONT_LABEL)
                        .color(p.text_secondary)
                        .grow(1.0)
                        .min_w(0.0)
                        .single_line()
                        .truncate_middle(),
                )
                .child(
                    keycap("Esc", p)
                        .key("action-close")
                        .role("button")
                        .label("关闭动作菜单")
                        .hover_fill(p.hover_bg)
                        .on_press(|st: &mut LauncherState, tx: &mut Tx| st.toggle_actions(tx)),
                ),
        )
        .child(hairline(p))
        .child(rows_col);

    el().key("action-menu-scrim")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .fill(Color::BLACK.alpha(if p.dark { 0.44 } else { 0.18 }))
        .center()
        .on_press(|st: &mut LauncherState, tx: &mut Tx| {
            st.toggle_actions(tx);
        })
        .child(card)
}

fn inline_prompt_overlay(
    s: &LauncherState,
    prompt: &InlinePromptModel,
    p: &Palette,
    window_width: f32,
) -> El {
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
        .a11y_modal()
        .label("行内输入")
        .w(372.0f32.min((window_width - 24.0).max(220.0)))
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
                .child(action_button(
                    "prompt-cancel",
                    "取消",
                    "Esc",
                    p,
                    false,
                    |st, tx| {
                        st.core.cancel_inline_prompt();
                        st.after_core_change(true, tx);
                    },
                ))
                .child(action_button(
                    "prompt-save",
                    "保存",
                    "↵",
                    p,
                    true,
                    |st, tx| st.on_submit(tx),
                )),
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
        .child(
            action_button("compact-close", "关闭", "Esc", p, false, |st, tx| {
                st.handle_input_key(&KeyEvent::from(rune::Key::Escape), tx);
            })
            .no_window_drag(),
        );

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
        let flat_err = err.split_whitespace().collect::<Vec<_>>().join(" ");
        bottom = bottom.child(
            row().px(8.0).py(4.0).radius(6.0).fill(p.error_bg).child(
                text(flat_err)
                    .font(FONT_SUB)
                    .color(p.error_text)
                    .wrap_anywhere(),
            ),
        );
    } else if model.restart_required {
        bottom = bottom.child(
            text("部分改动需重启 sakana 后生效")
                .font(FONT_SUB)
                .color(p.accent_ink),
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
    let value_slot = if selected && s.capturing_hotkey && matches!(r.kind, SettingKind::Hotkey) {
        keycap("按下新快捷键…", p)
    } else if let Some((edit_key, edit_buf)) = &s.editing_setting
        && edit_key == r.key.as_ref()
    {
        text_input(edit_buf, FONT_LABEL)
            .key("settings-inline-input")
            .label(r.label.as_ref())
            .single_line()
            .w(200.0)
            .min_w(0.0)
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
                    .color(p.accent_ink)
                    .single_line()
                    .truncate_middle()
                    .max_w(260.0)
                    .min_w(0.0)
            }
            (_, SettingValue::String(v)) => text(if v.is_empty() { "(空)" } else { v.as_str() })
                .font(FONT_LABEL)
                .color(p.accent_ink)
                .single_line()
                .truncate_middle()
                .max_w(260.0)
                .min_w(0.0),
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
        .child(
            text(r.label.as_ref())
                .font(FONT_BODY)
                .color(p.text)
                .single_line()
                .truncate()
                .min_w(0.0),
        )
        .child(spacer())
        .child(value_slot);
    if !selected {
        row_el = row_el.hover_fill(p.hover_bg);
    }
    row_el
}

fn action_button(
    key: &'static str,
    label: &str,
    shortcut: &str,
    p: &Palette,
    primary: bool,
    press: impl Fn(&mut LauncherState, &mut Tx) + 'static,
) -> El {
    row()
        .key(key)
        .role("button")
        .label(format!("{label} {shortcut}"))
        .h(29.0)
        .px(7.0)
        .gap(6.0)
        .center_y()
        .shrink_by(0.0)
        .radius(7.0)
        .fill(if primary {
            p.accent_soft
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(if primary { p.selection_bg } else { p.hover_bg })
        .child(
            text(label)
                .font(FONT_LABEL)
                .color(if primary {
                    p.accent_ink
                } else {
                    p.text_secondary
                })
                .max_w(168.0)
                .single_line()
                .truncate(),
        )
        .child(keycap(shortcut, p))
        .on_press(press)
}

fn footer_bar(s: &LauncherState, p: &Palette) -> El {
    let session = s.core.session();
    let busy = session.is_some_and(|ss| ss.activation_in_flight);
    let pending = session.is_some_and(|ss| ss.results_pending && ss.results.is_empty());
    let mut bar = row()
        .key("footer-bar")
        .h(FOOTER_H)
        .shrink_by(0.0)
        .px(9.0)
        .gap(5.0)
        .center_y()
        .fill(p.preview_bg)
        .child(action_button(
            "footer-settings-btn",
            "设置",
            "⌘,",
            p,
            false,
            |st, tx| {
                st.request_open_settings(tx);
            },
        ));
    let (message, color) = if let Some(err) = &s.error {
        (
            err.split_whitespace().collect::<Vec<_>>().join(" "),
            p.error_text,
        )
    } else if busy {
        ("正在执行…".into(), p.accent_ink)
    } else if pending && !s.rows.is_empty() {
        ("正在搜索…".into(), p.text_muted)
    } else if let Some(i) = s.selected {
        (format!("{} / {}", i + 1, s.rows.len()), p.text_muted)
    } else {
        (String::new(), p.text_muted)
    };
    bar = bar.child(
        text(message)
            .key("footer-status")
            .font(FONT_SUB)
            .color(color)
            .single_line()
            .truncate()
            .grow(1.0)
            .min_w(0.0),
    );
    if !busy && !pending && s.selected.is_some() {
        let actions = s.core.selected_actions();
        if let Some(primary) = actions.iter().find(|a| a.id == ActionId::PRIMARY) {
            bar = bar.child(action_button(
                "footer-primary",
                &primary.label,
                "↵",
                p,
                true,
                |st, tx| st.on_submit(tx),
            ));
        }
        if !actions.is_empty() {
            bar = bar.child(action_button(
                "footer-actions",
                "动作",
                "Tab",
                p,
                false,
                |st, tx| st.toggle_actions(tx),
            ));
        }
    }
    bar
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
                .single_line()
                .truncate(),
        )
}

fn hairline(p: &Palette) -> El {
    el().h(1.0).w_full().shrink_by(0.0).fill(p.divider)
}
