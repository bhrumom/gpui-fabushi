//! Minimalist Muse-style single-column Editorial Feed (`动态`) renderer.
//!
//! Supports two unified display modes:
//! - [`EditorialFeedDisplayMode::Standalone`] (`image.png`): serene single centered column with
//!   top-left dock toggle `[| ]`, bold `动态` title, top-right sliders toggle, and borderless items.
//! - [`EditorialFeedDisplayMode::DockedSidebar`] (`image_3.png`): compact right-sidebar tab inside
//!   Messages where clicking `[| ]` expands back to Standalone and clicking `讨论` / `立即开始`
//!   prefills or starts a conversation directly in the left chat pane.

use std::ops::Range;

use chrono::{Datelike, Local, Timelike};
use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::components::ui::{
    notify_caret_activity, render_unified_multiline_input, render_unified_single_line_input,
};
use crate::i18n::tr_str;
use crate::views::stage::openbot_stage_chrome::{OpenBotStageIcon, openbot_stage_icon};

use fabushi_harness::feed::FeedGenerationStage;

use super::editorial_feed_controls::{
    EditorialActionKind, EditorialFeedDisplayMode, EditorialFeedFilter, EditorialPostItem,
    EditorialPreviewCard, EditorialSourceLink, editorial_ime_anchor,
    format_generation_stage_label, render_editorial_controls_panel,
    render_editorial_status_banner, render_provider_unavailable_banner,
};
use super::state::ActiveCommunityInput;
use super::workspace::CommunityWorkspace;

/// Parsed body prose with inline byte-range links and any remaining un-inlined grounded links.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditorialParsedBody {
    pub plain_text: String,
    pub inline_links: Vec<(Range<usize>, String)>,
    pub extra_links: Vec<EditorialSourceLink>,
}

/// Validates that a URL is strictly `http://` or `https://` with a non-empty host.
pub fn is_safe_http_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    let rest = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"));
    let Some(after_scheme) = rest else {
        return false;
    };
    let host = after_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .trim();
    !host.is_empty() && !host.contains(char::is_whitespace)
}

/// Extracts a concise display domain (`site2us.com`, `github.com`) from an HTTP(S) URL.
pub fn extract_domain_label(url: &str) -> String {
    let trimmed = url.trim();
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    let host = without_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or(without_scheme)
        .trim();
    host.strip_prefix("www.").unwrap_or(host).to_string()
}

/// Parses inline Markdown `[label](https://...)` links and matches grounded `source_links`
/// labels in-place so blue clickable links flow seamlessly inside Chinese/English prose.
pub fn parse_editorial_body_links(
    body: &str,
    source_links: &[EditorialSourceLink],
) -> EditorialParsedBody {
    let mut plain = String::with_capacity(body.len());
    let mut inline_links: Vec<(Range<usize>, String)> = Vec::new();
    let mut matched_urls: Vec<String> = Vec::new();

    let bytes = body.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'[' {
            if let Some(rel_close) = body[i + 1..].find("](") {
                let label_start = i + 1;
                let label_end = label_start + rel_close;
                let url_start = label_end + 2;
                if let Some(rel_paren) = body[url_start..].find(')') {
                    let url_end = url_start + rel_paren;
                    let label = &body[label_start..label_end];
                    let url = body[url_start..url_end].trim();
                    if !label.is_empty()
                        && !label.contains('\n')
                        && is_safe_http_url(url)
                    {
                        let start_pos = plain.len();
                        plain.push_str(label);
                        let end_pos = plain.len();
                        inline_links.push((start_pos..end_pos, url.to_string()));
                        matched_urls.push(url.to_string());
                        i = url_end + 1;
                        continue;
                    }
                }
            }
        }
        let ch = body[i..].chars().next().unwrap_or(' ');
        plain.push(ch);
        i += ch.len_utf8();
    }

    let mut extra_links = Vec::new();
    for link in source_links {
        if !is_safe_http_url(&link.url) {
            continue;
        }
        if matched_urls.iter().any(|u| u == &link.url) {
            continue;
        }
        let lbl = link.label.trim();
        let mut attached_inline = false;
        if !lbl.is_empty() {
            if let Some(pos) = plain.find(lbl) {
                let candidate = pos..(pos + lbl.len());
                let overlaps = inline_links
                    .iter()
                    .any(|(r, _)| r.start < candidate.end && candidate.start < r.end);
                if !overlaps {
                    inline_links.push((candidate, link.url.clone()));
                    matched_urls.push(link.url.clone());
                    attached_inline = true;
                }
            }
        }
        if !attached_inline {
            extra_links.push(link.clone());
        }
    }

    inline_links.sort_by_key(|(r, _)| r.start);

    EditorialParsedBody {
        plain_text: plain,
        inline_links,
        extra_links,
    }
}

const MAX_EDITORIAL_PARSED_BODY_CACHE: usize = 256;

struct EditorialBodyCacheEntry {
    post_id: String,
    parsed: std::sync::Arc<EditorialParsedBody>,
    last_used_tick: u64,
}

#[derive(Default)]
struct EditorialBodyLruCache {
    entries: std::collections::HashMap<(u64, u64, usize, usize), EditorialBodyCacheEntry>,
    tick: u64,
}

fn cached_parse_editorial_body_links(
    post_id: &str,
    body: &str,
    source_links: &[EditorialSourceLink],
) -> std::sync::Arc<EditorialParsedBody> {
    use std::cell::RefCell;
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let post_id_hash = {
        let mut h = DefaultHasher::new();
        post_id.hash(&mut h);
        h.finish()
    };
    let body_hash = {
        let mut h = DefaultHasher::new();
        body.hash(&mut h);
        for link in source_links {
            link.label.hash(&mut h);
            link.url.hash(&mut h);
            link.domain.hash(&mut h);
        }
        h.finish()
    };
    let key = (post_id_hash, body_hash, body.len(), source_links.len());

    thread_local! {
        static EDITORIAL_BODY_CACHE: RefCell<EditorialBodyLruCache> =
            RefCell::new(EditorialBodyLruCache::default());
    }

    if let Some(hit) = EDITORIAL_BODY_CACHE.with(|cache| {
        let mut guard = cache.borrow_mut();
        let next_tick = guard.tick.wrapping_add(1);
        if let Some(entry) = guard.entries.get_mut(&key) {
            if entry.post_id == post_id {
                entry.last_used_tick = next_tick;
                let cloned = std::sync::Arc::clone(&entry.parsed);
                guard.tick = next_tick;
                return Some(cloned);
            }
        }
        None
    }) {
        return hit;
    }

    let parsed = std::sync::Arc::new(parse_editorial_body_links(body, source_links));
    EDITORIAL_BODY_CACHE.with(|cache| {
        let mut guard = cache.borrow_mut();
        guard.tick = guard.tick.wrapping_add(1);
        let tick = guard.tick;
        if guard.entries.len() >= MAX_EDITORIAL_PARSED_BODY_CACHE
            && !guard.entries.contains_key(&key)
        {
            if let Some(oldest_key) = guard
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used_tick)
                .map(|(&k, _)| k)
            {
                guard.entries.remove(&oldest_key);
            }
        }
        guard.entries.insert(
            key,
            EditorialBodyCacheEntry {
                post_id: post_id.to_string(),
                parsed: std::sync::Arc::clone(&parsed),
                last_used_tick: tick,
            },
        );
    });
    parsed
}

/// Formats relative timestamp matching Muse (`刚刚`, `11分钟前`, `1小时前`, `昨天`, `12月4日`).
pub fn format_editorial_relative_time(created_at_ms: i64, now_ms: i64, is_zh: bool) -> String {
    let delta_secs = (now_ms.saturating_sub(created_at_ms)) / 1000;
    if delta_secs < 60 {
        return if is_zh {
            "刚刚".to_string()
        } else {
            "Just now".to_string()
        };
    }
    let mins = delta_secs / 60;
    if mins < 60 {
        return if is_zh {
            format!("{mins}分钟前")
        } else {
            format!("{mins}m ago")
        };
    }
    let hours = mins / 60;
    if hours < 24 {
        return if is_zh {
            format!("{hours}小时前")
        } else {
            format!("{hours}h ago")
        };
    }
    if hours < 48 {
        return if is_zh {
            "昨天".to_string()
        } else {
            "Yesterday".to_string()
        };
    }
    if let Some(dt) = chrono::DateTime::from_timestamp_millis(created_at_ms) {
        let local = dt.with_timezone(&Local);
        if is_zh {
            return format!("{}月{}日", local.month(), local.day());
        }
        return format!("{:02}/{:02}", local.month(), local.day());
    }
    if is_zh {
        format!("{}天前", hours / 24)
    } else {
        format!("{}d ago", hours / 24)
    }
}

/// Formats a subtle deadline badge: `(label, is_urgent, is_expired)`.
pub fn format_editorial_deadline_badge(
    deadline_at_ms: i64,
    now_ms: i64,
    is_zh: bool,
) -> (String, bool, bool) {
    let diff_ms = deadline_at_ms - now_ms;
    if diff_ms <= 0 {
        return (
            if is_zh {
                "已截止".to_string()
            } else {
                "Expired".to_string()
            },
            false,
            true,
        );
    }
    let hours = (diff_ms / 3_600_000).max(1);
    if hours <= 24 {
        let label = if is_zh {
            format!("剩余 {hours} 小时截止")
        } else {
            format!("Due in {hours}h")
        };
        return (label, true, false);
    }
    if let Some(dt) = chrono::DateTime::from_timestamp_millis(deadline_at_ms) {
        let local = dt.with_timezone(&Local);
        let urgent = hours <= 72;
        let label = if is_zh {
            format!(
                "截止 {}月{}日 {:02}:{:02}",
                local.month(),
                local.day(),
                local.hour(),
                local.minute()
            )
        } else {
            format!(
                "Due {:02}/{:02} {:02}:{:02}",
                local.month(),
                local.day(),
                local.hour(),
                local.minute()
            )
        };
        return (label, urgent, false);
    }
    let days = (hours / 24).max(1);
    (
        if is_zh {
            format!("{days} 天后截止")
        } else {
            format!("Due in {days}d")
        },
        hours <= 72,
        false,
    )
}

/// Filters ranked editorial posts by the active filter pill.
pub fn filtered_editorial_posts(
    posts: &[EditorialPostItem],
    filter: EditorialFeedFilter,
) -> Vec<&EditorialPostItem> {
    posts
        .iter()
        .filter(|p| match filter {
            EditorialFeedFilter::All => true,
            EditorialFeedFilter::Unread => !p.is_read,
            EditorialFeedFilter::Actionable => {
                p.action_kind == EditorialActionKind::StartNow || p.action_prompt.is_some()
            }
            EditorialFeedFilter::Liked => p.is_liked,
        })
        .collect()
}

/// Renders the minimalist single-column editorial Feed in either Standalone (`image.png`)
/// or DockedSidebar (`image_3.png`) mode.
pub fn render_editorial_feed(
    ws: &CommunityWorkspace,
    mode: EditorialFeedDisplayMode,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let ob = pal.openbot_palette();
    let lang = ws.language_id.as_str();
    let is_zh = lang.starts_with("zh");
    let ed = &ws.state.editorial;
    let docked = mode == EditorialFeedDisplayMode::DockedSidebar;
    let now_ms = chrono::Utc::now().timestamp_millis();

    let visible_posts = filtered_editorial_posts(&ed.posts, ed.filter);
    let total_posts = ed.posts.len();

    // Top-left `[| ]` dock/split toggle icon button matching `image.png` & `image_3.png`.
    let mut dock_toggle_btn = Some(
        div()
            .id(if docked {
                "editorial-feed-undock-btn"
            } else {
                "editorial-feed-dock-btn"
            })
            .cursor_pointer()
            .w(px(28.0))
            .h(px(28.0))
            .rounded(px(7.0))
            .hover(|s| s.bg(ob.hover()))
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    this.toggle_dock_feed_to_messages(cx);
                }),
            )
            .child(openbot_stage_icon(
                OpenBotStageIcon::PanelLeft,
                16.5,
                ob.text_muted(),
            )),
    );

    // Top-right circular quick-generate (`✦`) & sliders buttons.
    let sliders_size = if docked { 30.0 } else { 34.0 };
    let quick_generate_btn = div()
        .id(if docked {
            "editorial-feed-quick-generate-docked"
        } else {
            "editorial-feed-quick-generate-standalone"
        })
        .w(px(sliders_size))
        .h(px(sliders_size))
        .rounded_full()
        .bg(ob.bg_control())
        .flex()
        .items_center()
        .justify_center()
        .when(!ed.is_generating, |el| {
            el.cursor_pointer()
                .hover(|s| s.bg(ob.bg_control_hover()))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.trigger_editorial_generate_now(cx);
                    }),
                )
        })
        .when(ed.is_generating, |el| el.opacity(0.55))
        .child(openbot_stage_icon(
            OpenBotStageIcon::Sparkles,
            if docked { 14.0 } else { 15.0 },
            if ed.is_generating {
                ob.text_muted()
            } else {
                ob.accent_text()
            },
        ));

    let sliders_btn = div()
        .id(if docked {
            "editorial-feed-sliders-docked"
        } else {
            "editorial-feed-sliders-standalone"
        })
        .cursor_pointer()
        .w(px(sliders_size))
        .h(px(sliders_size))
        .rounded_full()
        .bg(if ed.controls_open {
            ob.bg_control_active()
        } else {
            ob.bg_control()
        })
        .hover(|s| s.bg(ob.bg_control_hover()))
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                cx.stop_propagation();
                this.toggle_editorial_controls(cx);
            }),
        )
        .child(openbot_stage_icon(
            OpenBotStageIcon::Sliders,
            if docked { 14.5 } else { 15.5 },
            if ed.controls_open {
                ob.text_primary()
            } else {
                ob.text_secondary()
            },
        ));

    let generating_pill_text = if docked {
        tr_str(lang, "更新中…", "Updating…")
    } else {
        match ed.generation_stage {
            None | Some(FeedGenerationStage::GatheringContext) => {
                tr_str(lang, "检索素材…", "Gathering…")
            }
            Some(FeedGenerationStage::Synthesizing) => {
                tr_str(lang, "撰写动态…", "Writing…")
            }
            Some(FeedGenerationStage::Saving) => tr_str(lang, "保存中…", "Saving…"),
        }
    };

    let generating_pill = ed.is_generating.then(|| {
        div()
            .px(px(9.0))
            .py(px(3.5))
            .rounded_full()
            .bg(ob.bg_control())
            .flex()
            .items_center()
            .gap(px(5.0))
            .child(openbot_stage_icon(
                OpenBotStageIcon::Sparkles,
                11.5,
                ob.accent_text(),
            ))
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(ob.text_secondary())
                    .child(generating_pill_text),
            )
    });

    // Editorial column header (`动态` + quick generate + sliders toggle).
    let header_row = div()
        .w_full()
        .pt(px(if docked { 4.0 } else { 8.0 }))
        .pb(px(if docked { 14.0 } else { 20.0 }))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(10.0))
                .child(
                    div()
                        .text_size(px(if docked { 22.0 } else { 28.0 }))
                        .font_weight(FontWeight::BOLD)
                        .text_color(ob.text_primary())
                        .child(tr_str(lang, "动态", "Feed")),
                )
                .when_some(generating_pill, |row, pill| row.child(pill)),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(if docked { 6.0 } else { 8.0 }))
                .child(quick_generate_btn)
                .child(sliders_btn),
        );

    let mut column = div()
        .id(if docked {
            "editorial-feed-column-docked"
        } else {
            "editorial-feed-column-standalone"
        })
        .w_full()
        .when(!docked, |el| el.max_w(px(640.0)).mx_auto().px(px(28.0)))
        .when(docked, |el| el.px(px(16.0)))
        .pb(px(40.0))
        .flex()
        .flex_col();

    if docked {
        if let Some(btn) = dock_toggle_btn.take() {
            // In docked sidebar (`image_3.png`), `[| ]` sits cleanly top-left directly above `动态`.
            column = column.child(
                div()
                    .w_full()
                    .pt(px(10.0))
                    .pb(px(2.0))
                    .flex()
                    .items_center()
                    .child(btn),
            );
        }
    }

    column = column.child(header_row);

    // Collapsible Brief / Controls panel (closed by default for serene `image.png` landing).
    if ed.controls_open {
        column = column.child(render_editorial_controls_panel(ws, mode, cx));
    } else if let Some(ref reason) = ed.provider_unavailable_reason {
        column = column.child(
            div()
                .mb(px(14.0))
                .child(render_provider_unavailable_banner(reason, &pal, lang, cx)),
        );
    } else if let Some((ref notice, is_err)) = ed.status_notice {
        column = column.child(
            div().mb(px(14.0)).child(render_editorial_status_banner(
                notice,
                is_err,
                ed.is_generating,
                &pal,
                lang,
                cx,
            )),
        );
    }

    // Feed Stream, Live Composing State, or Honest Empty State
    let filtered_out = total_posts > 0 && ed.filter != EditorialFeedFilter::All;
    if visible_posts.is_empty() {
        if ed.is_generating && !filtered_out {
            column = column.child(render_editorial_generating_card(
                ed.generation_stage,
                docked,
                &pal,
                lang,
            ));
        } else {
            column = column.child(render_editorial_empty_state(
                total_posts,
                ed.filter,
                ed.is_generating,
                docked,
                &pal,
                lang,
                cx,
            ));
        }
    } else {
        if ed.is_generating {
            column = column.child(render_editorial_inline_generating_strip(
                ed.generation_stage,
                &pal,
                lang,
            ));
        }
        let count = visible_posts.len();
        let mut list = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(if docked { 6.0 } else { 10.0 }));
        for (idx, post) in visible_posts.iter().copied().enumerate() {
            list = list.child(render_editorial_post_item(
                ws,
                post,
                idx,
                count,
                mode,
                now_ms,
                is_zh,
                cx,
            ));
        }
        column = column.child(list);
    }

    let scroll_area = div()
        .id(if docked {
            "editorial-feed-scroll-docked"
        } else {
            "editorial-feed-scroll-standalone"
        })
        .flex_1()
        .w_full()
        .min_h(px(0.0))
        .overflow_y_scroll()
        .when(!docked, |el| el.track_scroll(&ws.feed_scroll_handle))
        .child(column);

    let mut root = div()
        .id(if docked {
            "editorial-feed-root-docked"
        } else {
            "editorial-feed-root-standalone"
        })
        .relative()
        .flex_1()
        .w_full()
        .min_w(px(0.0))
        .h_full()
        .bg(ob.bg_canvas())
        .overflow_hidden()
        .flex()
        .flex_col()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                let mut changed = false;
                if this.state.editorial.open_menu_post_id.is_some() {
                    this.state.editorial.open_menu_post_id = None;
                    changed = true;
                }
                if this.has_active_editorial_input() {
                    this.state.blur_input();
                    changed = true;
                }
                if changed {
                    cx.notify();
                }
            }),
        );

    if !docked {
        if let Some(btn) = dock_toggle_btn.take() {
            // Standalone top-left `[| ]` dock toggle sits quietly in the upper-left corner (`image.png`).
            root = root.child(
                div()
                    .w_full()
                    .px(px(14.0))
                    .pt(px(10.0))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .child(btn),
            );
        }
    }

    root.child(scroll_area).into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_editorial_post_item(
    ws: &CommunityWorkspace,
    post: &EditorialPostItem,
    idx: usize,
    total_visible: usize,
    mode: EditorialFeedDisplayMode,
    now_ms: i64,
    is_zh: bool,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let ob = pal.openbot_palette();
    let lang = ws.language_id.as_str();
    let ed = &ws.state.editorial;
    let docked = mode == EditorialFeedDisplayMode::DockedSidebar;
    let is_menu_open = ed.open_menu_post_id.as_deref() == Some(post.id.as_str());
    let is_why_expanded = ed.expanded_why_post_ids.contains(&post.id);
    let is_editing = ed.editing_post_id.as_deref() == Some(post.id.as_str());
    let rel_time = format_editorial_relative_time(post.created_at_ms, now_ms, is_zh);

    // Inline editing form if user clicked `编辑` in overflow menu.
    if is_editing {
        return render_editorial_inline_editor(ws, &post.id, mode, cx);
    }

    let parsed = cached_parse_editorial_body_links(&post.id, &post.body, &post.source_links);

    // Build inline styled prose with clickable blue grounded links (`InteractiveText`).
    let body_el: AnyElement = if parsed.inline_links.is_empty() {
        div()
            .w_full()
            .text_size(px(if docked { 13.5 } else { 14.0 }))
            .line_height(px(if docked { 20.5 } else { 22.0 }))
            .text_color(ob.text_secondary())
            .child(parsed.plain_text.clone())
            .into_any_element()
    } else {
        let mut highlights: Vec<(Range<usize>, HighlightStyle)> =
            Vec::with_capacity(parsed.inline_links.len());
        let mut ranges: Vec<Range<usize>> = Vec::with_capacity(parsed.inline_links.len());
        let mut urls: Vec<String> = Vec::with_capacity(parsed.inline_links.len());
        for (range, url) in &parsed.inline_links {
            let mut hs = HighlightStyle::default();
            hs.color = Some(Hsla::from(ob.accent_text()));
            highlights.push((range.clone(), hs));
            ranges.push(range.clone());
            urls.push(url.clone());
        }
        let styled =
            StyledText::new(SharedString::from(parsed.plain_text.clone())).with_highlights(highlights);
        let weak = cx.weak_entity();
        let post_id_for_read = post.id.clone();
        let interactive = InteractiveText::new(
            SharedString::from(format!("editorial-body-txt-{}-{idx}", post.id)),
            styled,
        )
        .on_click(ranges, move |range_ix, _, app_cx| {
            if let Some(url) = urls.get(range_ix).cloned() {
                let pid = post_id_for_read.clone();
                let _ = weak.update(app_cx, |this, view_cx| {
                    this.mark_editorial_post_read(pid, view_cx);
                    this.open_editorial_url(url, view_cx);
                });
            }
        });
        div()
            .w_full()
            .text_size(px(if docked { 13.5 } else { 14.0 }))
            .line_height(px(if docked { 20.5 } else { 22.0 }))
            .text_color(ob.text_secondary())
            .child(interactive)
            .into_any_element()
    };

    // Left topic icon + subtle unread indicator dot.
    let icon_glyph = post.icon.trim();
    let left_gutter = div()
        .w(px(30.0))
        .pt(px(2.0))
        .flex_shrink_0()
        .flex()
        .flex_col()
        .items_center()
        .gap(px(5.0))
        .child(if icon_glyph.is_empty() {
            div()
                .w(px(26.0))
                .h(px(26.0))
                .rounded(px(8.0))
                .bg(ob.bg_control())
                .flex()
                .items_center()
                .justify_center()
                .child(openbot_stage_icon(
                    OpenBotStageIcon::Sparkles,
                    14.0,
                    ob.text_secondary(),
                ))
                .into_any_element()
        } else {
            div()
                .text_size(px(21.0))
                .line_height(px(24.0))
                .child(icon_glyph.to_string())
                .into_any_element()
        })
        .when(!post.is_read, |col| {
            col.child(div().w(px(5.0)).h(px(5.0)).rounded_full().bg(ob.accent()))
        });

    let pid_title = post.id.clone();
    let pid_menu = post.id.clone();
    let pid_like = post.id.clone();
    let pid_action = post.id.clone();
    let is_start_now = post.action_kind == EditorialActionKind::StartNow;

    let action_btn_label = if !post.action_label.trim().is_empty() {
        post.action_label.trim().to_string()
    } else if is_start_now {
        tr_str(lang, "立即开始", "Start now").to_string()
    } else {
        tr_str(lang, "讨论", "Discuss").to_string()
    };

    let mut right_col = div()
        .flex_1()
        .min_w(px(0.0))
        .flex()
        .flex_col()
        .gap(px(7.0))
        // Header row: Bold concise title + muted relative time + `···` menu
        .child(
            div()
                .relative()
                .w_full()
                .flex()
                .items_start()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .id(SharedString::from(format!("editorial-title-{idx}")))
                        .flex_1()
                        .min_w(px(0.0))
                        .cursor_pointer()
                        .text_size(px(if docked { 14.5 } else { 15.0 }))
                        .line_height(px(21.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_primary())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.mark_editorial_post_read(pid_title.clone(), cx);
                            }),
                        )
                        .child(post.title.clone()),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .pt(px(2.0))
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .whitespace_nowrap()
                                .text_size(px(12.0))
                                .text_color(ob.text_dim())
                                .child(rel_time),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("editorial-more-btn-{idx}")))
                                .cursor_pointer()
                                .w(px(22.0))
                                .h(px(22.0))
                                .rounded(px(6.0))
                                .bg(if is_menu_open {
                                    ob.bg_control_hover()
                                } else {
                                    Rgba::default()
                                })
                                .hover(|s| s.bg(ob.hover()))
                                .flex()
                                .items_center()
                                .justify_center()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.toggle_editorial_post_menu(pid_menu.clone(), cx);
                                    }),
                                )
                                .child(openbot_stage_icon(
                                    OpenBotStageIcon::MoreHorizontal,
                                    14.0,
                                    ob.text_muted(),
                                )),
                        ),
                ),
        );

    // Inline crisp overflow menu right below header when `···` is toggled.
    if is_menu_open {
        right_col = right_col.child(render_editorial_post_menu(
            post,
            idx,
            total_visible,
            &pal,
            lang,
            cx,
        ));
    }

    // Body prose with inline blue links.
    right_col = right_col.child(body_el);

    // Remaining non-inlined grounded source links (compact subtle inline row).
    if !parsed.extra_links.is_empty() {
        let mut links_row = div().flex().flex_wrap().items_center().gap(px(10.0));
        for (lidx, link) in parsed.extra_links.iter().enumerate() {
            let url = link.url.clone();
            let pid_link = post.id.clone();
            let lbl = if !link.label.trim().is_empty() {
                link.label.trim().to_string()
            } else if !link.domain.trim().is_empty() {
                link.domain.trim().to_string()
            } else {
                extract_domain_label(&link.url)
            };
            links_row = links_row.child(
                div()
                    .id(SharedString::from(format!("editorial-src-{idx}-{lidx}")))
                    .cursor_pointer()
                    .text_size(px(12.5))
                    .text_color(ob.accent_text())
                    .hover(|s| s.opacity(0.82))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.mark_editorial_post_read(pid_link.clone(), cx);
                            this.open_editorial_url(url.clone(), cx);
                        }),
                    )
                    .child(lbl),
            );
        }
        right_col = right_col.child(links_row);
    }

    // Optional deadline badge (subtle amber/accent if approaching, muted if expired).
    if let Some(deadline_ms) = post.deadline_at_ms {
        let (badge_txt, is_urgent, is_expired) =
            format_editorial_deadline_badge(deadline_ms, now_ms, is_zh);
        let badge_col = if is_urgent {
            ob.warning()
        } else if is_expired {
            ob.text_dim()
        } else {
            ob.text_muted()
        };
        right_col = right_col.child(
            div()
                .flex()
                .items_center()
                .gap(px(5.0))
                .child(openbot_stage_icon(
                    OpenBotStageIcon::CalendarClock,
                    11.5,
                    badge_col,
                ))
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(if is_urgent {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(badge_col)
                        .child(badge_txt),
                ),
        );
    }

    // Optional expandable "为什么给你看这个" rationale line.
    if is_why_expanded && !post.why_shown.trim().is_empty() {
        right_col = right_col.child(
            div()
                .w_full()
                .px(px(10.0))
                .py(px(7.0))
                .rounded(px(9.0))
                .bg(ob.bg_surface())
                .border_1()
                .border_color(ob.border_hairline())
                .text_size(px(12.0))
                .line_height(px(18.0))
                .text_color(ob.text_muted())
                .child(format!(
                    "{}：{}",
                    tr_str(lang, "为什么给你看这个", "Why this is here"),
                    post.why_shown.trim()
                )),
        );
    }

    // Optional Preview Card(s) — 1-up card (`image.png`) or 2-up thumbnails (`image_3.png`).
    if !post.preview_cards.is_empty() {
        right_col = right_col.child(render_editorial_preview_cards(
            &post.id,
            &post.preview_cards,
            idx,
            docked,
            &pal,
            cx,
        ));
    }

    // Minimalist bottom action row: `♡`/`♥` like + `💬 讨论` OR `✨ 立即开始`.
    let heart_color: Rgba = if post.is_liked {
        rgb(0xFF375F).into()
    } else {
        ob.text_muted()
    };

    right_col = right_col.child(
        div()
            .pt(px(3.0))
            .flex()
            .items_center()
            .gap(px(14.0))
            .child(
                div()
                    .id(SharedString::from(format!("editorial-like-btn-{idx}")))
                    .cursor_pointer()
                    .px(px(5.0))
                    .py(px(4.0))
                    .rounded(px(7.0))
                    .hover(|s| s.bg(ob.hover()))
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.toggle_editorial_post_like(pid_like.clone(), cx);
                        }),
                    )
                    .child(openbot_stage_icon(
                        if post.is_liked {
                            OpenBotStageIcon::HeartFilled
                        } else {
                            OpenBotStageIcon::Heart
                        },
                        15.0,
                        heart_color,
                    )),
            )
            .child(
                div()
                    .id(SharedString::from(format!("editorial-action-btn-{idx}")))
                    .cursor_pointer()
                    .px(px(6.0))
                    .py(px(4.0))
                    .rounded(px(7.0))
                    .hover(|s| s.bg(ob.hover()))
                    .flex()
                    .items_center()
                    .gap(px(5.5))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            if is_start_now {
                                this.start_editorial_post_action(pid_action.clone(), cx);
                            } else {
                                this.discuss_editorial_post(pid_action.clone(), cx);
                            }
                        }),
                    )
                    .child(openbot_stage_icon(
                        if is_start_now {
                            OpenBotStageIcon::Sparkles
                        } else {
                            OpenBotStageIcon::MessageCircle
                        },
                        14.5,
                        ob.text_muted(),
                    ))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(ob.text_muted())
                            .child(action_btn_label),
                    ),
            ),
    );

    div()
        .id(SharedString::from(format!("editorial-post-row-{idx}")))
        .w_full()
        .py(px(if docked { 12.0 } else { 15.0 }))
        .flex()
        .items_start()
        .gap(px(12.0))
        .child(left_gutter)
        .child(right_col)
        .into_any_element()
}

fn render_editorial_preview_cards(
    post_id: &str,
    cards: &[EditorialPreviewCard],
    post_idx: usize,
    docked: bool,
    pal: &crate::theme::TdesktopThemePalette,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    if cards.len() == 1 {
        let card = &cards[0];
        let url = card.url.clone();
        let pid = post_id.to_string();
        let domain = if !card.domain.trim().is_empty() {
            card.domain.trim().to_string()
        } else {
            extract_domain_label(&card.url)
        };
        let site = if !card.site_name.trim().is_empty() {
            card.site_name.trim().to_string()
        } else {
            domain.clone()
        };
        let has_img = card
            .image_url
            .as_deref()
            .is_some_and(is_safe_http_url);

        let mut box_el = div()
            .id(SharedString::from(format!("editorial-preview-single-{post_idx}")))
            .mt(px(3.0))
            .w_full()
            .max_w(px(if docked { 340.0 } else { 384.0 }))
            .rounded(px(12.0))
            .bg(ob.bg_surface_raised())
            .border_1()
            .border_color(ob.border_hairline())
            .hover(|s| s.border_color(ob.border_strong_hairline()))
            .overflow_hidden()
            .cursor_pointer()
            .flex()
            .flex_col()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.mark_editorial_post_read(pid.clone(), cx);
                    if is_safe_http_url(&url) {
                        this.open_editorial_url(url.clone(), cx);
                    }
                }),
            );

        if has_img {
            if let Some(src) = card
                .image_url
                .as_deref()
                .and_then(|u| crate::views::stage::rich_meta::resolve_image_source(u, None))
            {
                box_el = box_el.child(
                    div()
                        .w_full()
                        .h(px(if docked { 132.0 } else { 156.0 }))
                        .bg(ob.bg_surface())
                        .overflow_hidden()
                        .child(img(src).size_full().object_fit(ObjectFit::Cover)),
                );
            }
        }

        box_el = box_el.child(
            div()
                .w_full()
                .px(px(14.0))
                .py(px(12.0))
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(openbot_stage_icon(
                                    OpenBotStageIcon::Globe,
                                    12.0,
                                    ob.text_muted(),
                                ))
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ob.text_secondary())
                                        .child(site),
                                ),
                        )
                        .when_some(card.tag.clone(), |row, tag| {
                            row.child(
                                div()
                                    .px(px(7.0))
                                    .py(px(1.5))
                                    .rounded_full()
                                    .bg(ob.accent_soft())
                                    .text_size(px(10.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ob.accent_text())
                                    .child(tag),
                            )
                        }),
                )
                .when(!card.title.trim().is_empty(), |col| {
                    col.child(
                        div()
                            .text_size(px(14.5))
                            .line_height(px(20.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(ob.text_primary())
                            .line_clamp(2)
                            .child(card.title.clone()),
                    )
                })
                .when(!card.excerpt.trim().is_empty(), |col| {
                    col.child(
                        div()
                            .text_size(px(12.0))
                            .line_height(px(17.0))
                            .text_color(ob.text_muted())
                            .line_clamp(2)
                            .child(card.excerpt.clone()),
                    )
                })
                .child(
                    div()
                        .pt(px(2.0))
                        .text_size(px(11.0))
                        .text_color(ob.text_dim())
                        .truncate()
                        .child(domain),
                ),
        );

        return box_el.into_any_element();
    }

    // 2-up rounded side-by-side preview thumbnails/cards (`image_3.png`).
    let mut row = div()
        .mt(px(3.0))
        .w_full()
        .max_w(px(if docked { 340.0 } else { 420.0 }))
        .flex()
        .items_start()
        .gap(px(8.0));

    for (cidx, card) in cards.iter().take(2).enumerate() {
        let url = card.url.clone();
        let pid = post_id.to_string();
        let domain = if !card.domain.trim().is_empty() {
            card.domain.trim().to_string()
        } else {
            extract_domain_label(&card.url)
        };
        let has_img = card.image_url.as_deref().is_some_and(is_safe_http_url);

        let mut tile = div()
            .id(SharedString::from(format!(
                "editorial-preview-pair-{post_idx}-{cidx}"
            )))
            .flex_1()
            .min_w(px(0.0))
            .rounded(px(12.0))
            .bg(ob.bg_surface_raised())
            .border_1()
            .border_color(ob.border_hairline())
            .hover(|s| s.border_color(ob.border_strong_hairline()))
            .overflow_hidden()
            .cursor_pointer()
            .flex()
            .flex_col()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.mark_editorial_post_read(pid.clone(), cx);
                    if is_safe_http_url(&url) {
                        this.open_editorial_url(url.clone(), cx);
                    }
                }),
            );

        if has_img {
            if let Some(src) = card
                .image_url
                .as_deref()
                .and_then(|u| crate::views::stage::rich_meta::resolve_image_source(u, None))
            {
                tile = tile.child(
                    div()
                        .w_full()
                        .h(px(112.0))
                        .bg(ob.bg_surface())
                        .overflow_hidden()
                        .child(img(src).size_full().object_fit(ObjectFit::Cover)),
                );
            }
        }

        tile = tile.child(
            div()
                .w_full()
                .p(px(10.0))
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_primary())
                        .line_clamp(2)
                        .child(if !card.title.trim().is_empty() {
                            card.title.clone()
                        } else {
                            domain.clone()
                        }),
                )
                .when(!card.excerpt.trim().is_empty(), |col| {
                    col.child(
                        div()
                            .text_size(px(11.0))
                            .text_color(ob.text_muted())
                            .line_clamp(2)
                            .child(card.excerpt.clone()),
                    )
                })
                .child(
                    div()
                        .text_size(px(10.5))
                        .text_color(ob.text_dim())
                        .truncate()
                        .child(domain),
                ),
        );

        row = row.child(tile);
    }

    row.into_any_element()
}

fn render_editorial_post_menu(
    post: &EditorialPostItem,
    idx: usize,
    total_visible: usize,
    pal: &crate::theme::TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let pid_edit = post.id.clone();
    let pid_up = post.id.clone();
    let pid_down = post.id.clone();
    let pid_read = post.id.clone();
    let pid_why = post.id.clone();
    let pid_del = post.id.clone();
    let can_up = idx > 0;
    let can_down = idx + 1 < total_visible;
    let has_why = !post.why_shown.trim().is_empty();

    let mut bar = div()
        .id(SharedString::from(format!("editorial-post-menu-{idx}")))
        .w_full()
        .p(px(6.0))
        .rounded(px(10.0))
        .bg(ob.bg_surface())
        .border_1()
        .border_color(ob.border_strong_hairline())
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(4.0))
        .child(menu_chip(
            format!("ed-m-edit-{idx}"),
            OpenBotStageIcon::Edit,
            tr_str(lang, "编辑", "Edit"),
            ob.text_primary(),
            ob.hover(),
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.begin_edit_editorial_post(pid_edit.clone(), cx);
            }),
        ));

    if can_up {
        bar = bar.child(menu_chip(
            format!("ed-m-up-{idx}"),
            OpenBotStageIcon::ChevronUp,
            tr_str(lang, "上移", "Move up"),
            ob.text_secondary(),
            ob.hover(),
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.move_editorial_post(pid_up.clone(), -1, cx);
            }),
        ));
    }
    if can_down {
        bar = bar.child(menu_chip(
            format!("ed-m-down-{idx}"),
            OpenBotStageIcon::ChevronDown,
            tr_str(lang, "下移", "Move down"),
            ob.text_secondary(),
            ob.hover(),
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.move_editorial_post(pid_down.clone(), 1, cx);
            }),
        ));
    }

    bar = bar.child(menu_chip(
        format!("ed-m-read-{idx}"),
        OpenBotStageIcon::Check,
        if post.is_read {
            tr_str(lang, "标为未读", "Mark unread")
        } else {
            tr_str(lang, "标为已读", "Mark read")
        },
        ob.text_secondary(),
        ob.hover(),
        cx.listener(move |this, _, _, cx| {
            cx.stop_propagation();
            this.toggle_editorial_post_read(pid_read.clone(), cx);
        }),
    ));

    if has_why {
        bar = bar.child(menu_chip(
            format!("ed-m-why-{idx}"),
            OpenBotStageIcon::Sparkles,
            tr_str(lang, "为什么看这个", "Why this"),
            ob.text_secondary(),
            ob.hover(),
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.toggle_editorial_post_why_shown(pid_why.clone(), cx);
            }),
        ));
    }

    bar = bar.child(menu_chip(
        format!("ed-m-del-{idx}"),
        OpenBotStageIcon::Trash,
        tr_str(lang, "删除", "Delete"),
        ob.danger(),
        ob.hover(),
        cx.listener(move |this, _, _, cx| {
            cx.stop_propagation();
            this.delete_editorial_post(pid_del.clone(), cx);
        }),
    ));

    bar.into_any_element()
}

fn menu_chip(
    id: String,
    icon: OpenBotStageIcon,
    label: &'static str,
    color: Rgba,
    hover_bg: Rgba,
    on_click: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(SharedString::from(id))
        .cursor_pointer()
        .px(px(8.0))
        .py(px(4.0))
        .rounded(px(7.0))
        .hover(move |s| s.bg(hover_bg))
        .flex()
        .items_center()
        .gap(px(4.5))
        .on_mouse_down(MouseButton::Left, on_click)
        .child(openbot_stage_icon(icon, 12.0, color))
        .child(div().text_size(px(11.5)).text_color(color).child(label))
        .into_any_element()
}

fn render_editorial_inline_editor(
    ws: &CommunityWorkspace,
    post_id: &str,
    mode: EditorialFeedDisplayMode,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let ob = pal.openbot_palette();
    let lang = ws.language_id.as_str();
    let ed = &ws.state.editorial;
    let anchor = editorial_ime_anchor(mode);
    let active = ws.state.active_input;
    let preedit = ws.state.ime_preedit.as_deref();

    let title_f = active == ActiveCommunityInput::EditorialEditTitle;
    let body_f = active == ActiveCommunityInput::EditorialEditBody;
    let why_f = active == ActiveCommunityInput::EditorialEditWhyShown;
    let dl_f = active == ActiveCommunityInput::EditorialEditDeadline;

    div()
        .id(SharedString::from(format!("editorial-inline-edit-{post_id}")))
        .w_full()
        .my(px(8.0))
        .p(px(12.0))
        .rounded(px(12.0))
        .bg(ob.bg_surface())
        .border_1()
        .border_color(ob.border_strong_hairline())
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(
            div()
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(ob.text_primary())
                .child(tr_str(lang, "编辑动态", "Edit post")),
        )
        .child(
            div()
                .id("editorial-edit-title-box")
                .w_full()
                .h(px(32.0))
                .px(px(9.0))
                .rounded(px(7.0))
                .bg(ob.bg_canvas())
                .border_1()
                .border_color(if title_f {
                    ob.accent()
                } else {
                    ob.border_hairline()
                })
                .cursor_text()
                .flex()
                .items_center()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        notify_caret_activity();
                        this.focus_editorial_input(ActiveCommunityInput::EditorialEditTitle, cx);
                    }),
                )
                .child(render_unified_single_line_input(
                    &ed.edit_title_draft,
                    if title_f { preedit } else { None },
                    tr_str(lang, "标题", "Title"),
                    title_f,
                    false,
                    false,
                    13.0,
                    anchor,
                    &pal,
                )),
        )
        .child(
            div()
                .id("editorial-edit-body-box")
                .w_full()
                .min_h(px(64.0))
                .px(px(9.0))
                .py(px(7.0))
                .rounded(px(7.0))
                .bg(ob.bg_canvas())
                .border_1()
                .border_color(if body_f {
                    ob.accent()
                } else {
                    ob.border_hairline()
                })
                .cursor_text()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        notify_caret_activity();
                        this.focus_editorial_input(ActiveCommunityInput::EditorialEditBody, cx);
                    }),
                )
                .child(render_unified_multiline_input(
                    &ed.edit_body_draft,
                    if body_f { preedit } else { None },
                    tr_str(lang, "正文内容", "Body"),
                    body_f,
                    false,
                    12.5,
                    anchor,
                    &pal,
                )),
        )
        .child(
            div()
                .flex()
                .gap(px(8.0))
                .child(
                    div()
                        .id("editorial-edit-why-box")
                        .flex_1()
                        .min_w(px(0.0))
                        .h(px(30.0))
                        .px(px(9.0))
                        .rounded(px(7.0))
                        .bg(ob.bg_canvas())
                        .border_1()
                        .border_color(if why_f {
                            ob.accent()
                        } else {
                            ob.border_hairline()
                        })
                        .cursor_text()
                        .flex()
                        .items_center()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                notify_caret_activity();
                                this.focus_editorial_input(
                                    ActiveCommunityInput::EditorialEditWhyShown,
                                    cx,
                                );
                            }),
                        )
                        .child(render_unified_single_line_input(
                            &ed.edit_why_draft,
                            if why_f { preedit } else { None },
                            tr_str(lang, "推荐理由（可选）", "Why shown (optional)"),
                            why_f,
                            false,
                            false,
                            11.5,
                            anchor,
                            &pal,
                        )),
                )
                .child(
                    div()
                        .id("editorial-edit-deadline-box")
                        .w(px(156.0))
                        .flex_shrink_0()
                        .h(px(30.0))
                        .px(px(9.0))
                        .rounded(px(7.0))
                        .bg(ob.bg_canvas())
                        .border_1()
                        .border_color(if dl_f {
                            ob.accent()
                        } else {
                            ob.border_hairline()
                        })
                        .cursor_text()
                        .flex()
                        .items_center()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                notify_caret_activity();
                                this.focus_editorial_input(
                                    ActiveCommunityInput::EditorialEditDeadline,
                                    cx,
                                );
                            }),
                        )
                        .child(render_unified_single_line_input(
                            &ed.edit_deadline_draft,
                            if dl_f { preedit } else { None },
                            tr_str(lang, "YYYY-MM-DD HH:MM", "YYYY-MM-DD HH:MM"),
                            dl_f,
                            false,
                            false,
                            11.5,
                            anchor,
                            &pal,
                        )),
                ),
        )
        .when_some(ed.edit_error.clone(), |col, err| {
            col.child(
                div()
                    .text_size(px(11.5))
                    .text_color(ob.danger())
                    .child(err),
            )
        })
        .child(
            div()
                .flex()
                .items_center()
                .justify_end()
                .gap(px(6.0))
                .child(
                    div()
                        .id("editorial-edit-cancel-btn")
                        .cursor_pointer()
                        .px(px(10.0))
                        .py(px(4.5))
                        .rounded(px(7.0))
                        .hover(|s| s.bg(ob.hover()))
                        .text_size(px(12.0))
                        .text_color(ob.text_muted())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.cancel_edit_editorial_post(cx);
                            }),
                        )
                        .child(tr_str(lang, "取消", "Cancel")),
                )
                .child(
                    div()
                        .id("editorial-edit-save-btn")
                        .cursor_pointer()
                        .px(px(12.0))
                        .py(px(4.5))
                        .rounded(px(7.0))
                        .bg(ob.accent())
                        .hover(|s| s.bg(ob.accent_hover()))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(0xFFFFFF))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.save_edit_editorial_post(cx);
                            }),
                        )
                        .child(tr_str(lang, "保存", "Save")),
                ),
        )
        .into_any_element()
}

fn render_editorial_generating_card(
    stage: Option<FeedGenerationStage>,
    docked: bool,
    pal: &crate::theme::TdesktopThemePalette,
    lang: &str,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let active_step: u8 = match stage {
        None | Some(FeedGenerationStage::GatheringContext) => 0,
        Some(FeedGenerationStage::Synthesizing) => 1,
        Some(FeedGenerationStage::Saving) => 2,
    };
    let steps = [
        tr_str(lang, "1. 检索上下文", "1. Gather"),
        tr_str(lang, "2. AI 撰写", "2. Synthesize"),
        tr_str(lang, "3. 保存呈现", "3. Save"),
    ];

    let mut step_row = div().flex().flex_wrap().items_center().gap(px(6.0));
    for (idx, label) in steps.iter().enumerate() {
        let step_idx = idx as u8;
        let is_active = step_idx == active_step;
        let is_done = step_idx < active_step;
        step_row = step_row.child(
            div()
                .px(px(8.5))
                .py(px(3.0))
                .rounded_full()
                .bg(if is_active {
                    ob.bg_control_active()
                } else {
                    ob.bg_control()
                })
                .flex()
                .items_center()
                .gap(px(5.0))
                .child(
                    div()
                        .w(px(5.5))
                        .h(px(5.5))
                        .rounded_full()
                        .bg(if is_active {
                            ob.accent()
                        } else if is_done {
                            ob.text_secondary()
                        } else {
                            ob.text_muted()
                        }),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .font_weight(if is_active {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if is_active {
                            ob.text_primary()
                        } else if is_done {
                            ob.text_secondary()
                        } else {
                            ob.text_muted()
                        })
                        .child(*label),
                ),
        );
    }

    div()
        .id("editorial-feed-generating-card")
        .w_full()
        .my(px(if docked { 8.0 } else { 14.0 }))
        .p(px(if docked { 14.0 } else { 20.0 }))
        .rounded(px(14.0))
        .bg(ob.bg_surface())
        .border_1()
        .border_color(ob.border_hairline())
        .flex()
        .flex_col()
        .gap(px(14.0))
        .child(
            div()
                .flex()
                .items_start()
                .gap(px(11.0))
                .child(
                    div()
                        .w(px(32.0))
                        .h(px(32.0))
                        .rounded_full()
                        .bg(ob.bg_control())
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(openbot_stage_icon(
                            OpenBotStageIcon::Sparkles,
                            15.5,
                            ob.accent_text(),
                        )),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .flex_col()
                        .gap(px(3.5))
                        .child(
                            div()
                                .text_size(px(if docked { 13.5 } else { 14.5 }))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_primary())
                                .child(format_generation_stage_label(stage, lang)),
                        )
                        .child(
                            div()
                                .text_size(px(12.0))
                                .line_height(px(18.0))
                                .text_color(ob.text_muted())
                                .child(tr_str(
                                    lang,
                                    "正在结合你的 Brief 与最新信息整理一条高信号动态，完成后将自动呈现。",
                                    "Curating a high-signal post from your Brief and fresh sources — it will appear here automatically.",
                                )),
                        ),
                ),
        )
        .child(step_row)
        .child(
            div()
                .pt(px(2.0))
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .w(relative(0.58))
                        .h(px(12.0))
                        .rounded(px(6.0))
                        .bg(ob.bg_control()),
                )
                .child(
                    div()
                        .w_full()
                        .h(px(10.0))
                        .rounded(px(5.0))
                        .bg(ob.bg_control())
                        .opacity(0.75),
                )
                .child(
                    div()
                        .w(relative(0.82))
                        .h(px(10.0))
                        .rounded(px(5.0))
                        .bg(ob.bg_control())
                        .opacity(0.55),
                ),
        )
        .into_any_element()
}

fn render_editorial_inline_generating_strip(
    stage: Option<FeedGenerationStage>,
    pal: &crate::theme::TdesktopThemePalette,
    lang: &str,
) -> AnyElement {
    let ob = pal.openbot_palette();
    div()
        .id("editorial-feed-inline-generating")
        .w_full()
        .mb(px(12.0))
        .px(px(12.0))
        .py(px(9.0))
        .rounded(px(11.0))
        .bg(ob.bg_surface())
        .border_1()
        .border_color(ob.border_hairline())
        .flex()
        .items_center()
        .gap(px(8.0))
        .child(openbot_stage_icon(
            OpenBotStageIcon::Sparkles,
            13.5,
            ob.accent_text(),
        ))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(ob.text_secondary())
                .child(format_generation_stage_label(stage, lang)),
        )
        .into_any_element()
}

fn render_editorial_empty_state(
    total_posts: usize,
    filter: EditorialFeedFilter,
    is_generating: bool,
    docked: bool,
    pal: &crate::theme::TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let filtered_out = total_posts > 0 && filter != EditorialFeedFilter::All;

    let starter_topics: [(&'static str, &'static str, &'static str); 3] = [
        (
            "editorial-starter-topic-ai",
            tr_str(lang, "科技与 AI", "Tech & AI"),
            tr_str(
                lang,
                "AI、大模型与前沿工程动态",
                "Notable AI, developer tools, and engineering updates today",
            ),
        ),
        (
            "editorial-starter-topic-news",
            tr_str(lang, "今日热点", "Today's Highlights"),
            tr_str(
                lang,
                "今日值得关注的重要科技与行业新闻",
                "Important tech and world highlights worth knowing today",
            ),
        ),
        (
            "editorial-starter-topic-craft",
            tr_str(lang, "效率与工作流", "Workflow & Craft"),
            tr_str(
                lang,
                "提升个人效率、工具链与工作流的实用发现",
                "Practical tools and ideas for better personal workflows",
            ),
        ),
    ];

    div()
        .id("editorial-feed-empty-state")
        .w_full()
        .py(px(if docked { 40.0 } else { 56.0 }))
        .px(px(16.0))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(10.0))
        .child(
            div()
                .w(px(44.0))
                .h(px(44.0))
                .rounded_full()
                .bg(ob.bg_control())
                .flex()
                .items_center()
                .justify_center()
                .child(openbot_stage_icon(
                    OpenBotStageIcon::Sparkles,
                    20.0,
                    ob.accent_text(),
                )),
        )
        .child(
            div()
                .text_size(px(15.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(ob.text_primary())
                .child(if filtered_out {
                    tr_str(lang, "当前筛选下暂无动态", "No posts match this filter")
                } else {
                    tr_str(lang, "动态暂时为空", "Your feed is quiet")
                }),
        )
        .child(
            div()
                .max_w(px(380.0))
                .text_center()
                .text_size(px(12.5))
                .line_height(px(19.0))
                .text_color(ob.text_muted())
                .child(if filtered_out {
                    tr_str(
                        lang,
                        "切换回「全部」查看最近与历史动态。",
                        "Switch back to All to view all posts.",
                    )
                } else {
                    tr_str(
                        lang,
                        "助手会根据你的 Brief、记忆与实时信息，在早晚安静地为你整理真正相关的动态。",
                        "Your assistant quietly curates relevant updates from your Brief, memory, and fresh sources.",
                    )
                }),
        )
        .child(
            div()
                .pt(px(8.0))
                .flex()
                .flex_wrap()
                .items_center()
                .justify_center()
                .gap(px(8.0))
                .when(filtered_out, |row| {
                    row.child(
                        div()
                            .id("editorial-empty-reset-filter")
                            .cursor_pointer()
                            .px(px(14.0))
                            .py(px(7.0))
                            .rounded(px(9.0))
                            .bg(ob.bg_control())
                            .hover(|s| s.bg(ob.bg_control_hover()))
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.text_primary())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.set_editorial_filter(EditorialFeedFilter::All, cx);
                                }),
                            )
                            .child(tr_str(lang, "查看全部动态", "Show all posts")),
                    )
                })
                .when(!filtered_out, |row| {
                    row.child(
                        div()
                            .id("editorial-empty-generate-first")
                            .px(px(15.0))
                            .py(px(7.5))
                            .rounded(px(9.5))
                            .bg(ob.accent())
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .when(!is_generating, |el| {
                                el.cursor_pointer()
                                    .hover(|s| s.bg(ob.accent_hover()))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.trigger_editorial_generate_now(cx);
                                        }),
                                    )
                            })
                            .when(is_generating, |el| el.opacity(0.65))
                            .child(openbot_stage_icon(
                                OpenBotStageIcon::Sparkles,
                                13.5,
                                rgb(0xFFFFFF),
                            ))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(0xFFFFFF))
                                    .child(if is_generating {
                                        tr_str(lang, "正在生成…", "Generating…")
                                    } else {
                                        tr_str(lang, "立即生成第一条动态", "Generate first post")
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .id("editorial-empty-edit-brief")
                            .cursor_pointer()
                            .px(px(13.0))
                            .py(px(7.5))
                            .rounded(px(9.5))
                            .bg(ob.bg_control())
                            .hover(|s| s.bg(ob.bg_control_hover()))
                            .text_size(px(12.5))
                            .text_color(ob.text_secondary())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.state.editorial.controls_open = true;
                                    this.focus_editorial_input(
                                        ActiveCommunityInput::EditorialBrief,
                                        cx,
                                    );
                                }),
                            )
                            .child(tr_str(lang, "编辑 Brief", "Edit Brief")),
                    )
                }),
        )
        .when(!filtered_out && !is_generating, |col| {
            let mut chips = div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_center()
                .gap(px(6.0));
            for (chip_id, label, topic_prompt) in starter_topics {
                let prompt = topic_prompt.to_string();
                chips = chips.child(
                    div()
                        .id(chip_id)
                        .cursor_pointer()
                        .px(px(10.5))
                        .py(px(5.0))
                        .rounded_full()
                        .bg(ob.bg_surface())
                        .border_1()
                        .border_color(ob.border_hairline())
                        .hover(|s| s.bg(ob.bg_control()))
                        .text_size(px(11.5))
                        .text_color(ob.text_secondary())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.trigger_editorial_generate_with_topic(
                                    Some(prompt.clone()),
                                    cx,
                                );
                            }),
                        )
                        .child(label),
                );
            }
            col.child(
                div()
                    .pt(px(14.0))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(7.0))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(ob.text_muted())
                            .child(tr_str(
                                lang,
                                "或直接选一个主题开始",
                                "Or start directly from a topic",
                            )),
                    )
                    .child(chips),
            )
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[std::prelude::v1::test]
    fn parses_inline_markdown_and_source_links_safely() {
        let links = vec![
            EditorialSourceLink {
                label: "GitHub 文档".to_string(),
                url: "https://docs.github.com/codespaces".to_string(),
                domain: "docs.github.com".to_string(),
            },
            EditorialSourceLink {
                label: "extra".to_string(),
                url: "javascript:alert(1)".to_string(),
                domain: String::new(),
            },
            EditorialSourceLink {
                label: "Oracle Limits".to_string(),
                url: "https://site2us.com/oracle-free".to_string(),
                domain: "site2us.com".to_string(),
            },
        ];
        let parsed = parse_editorial_body_links(
            "GitHub 文档写明，[最新公告](https://example.com/news)确认额度变更。",
            &links,
        );
        assert_eq!(parsed.plain_text, "GitHub 文档写明，最新公告确认额度变更。");
        assert_eq!(parsed.inline_links.len(), 2);
        assert_eq!(
            &parsed.plain_text[parsed.inline_links[0].0.clone()],
            "GitHub 文档"
        );
        assert_eq!(
            parsed.inline_links[0].1,
            "https://docs.github.com/codespaces"
        );
        assert_eq!(
            &parsed.plain_text[parsed.inline_links[1].0.clone()],
            "最新公告"
        );
        assert_eq!(parsed.inline_links[1].1, "https://example.com/news");
        // Unsafe javascript: URL rejected; unmatched safe URL stays in extra_links.
        assert_eq!(parsed.extra_links.len(), 1);
        assert_eq!(parsed.extra_links[0].url, "https://site2us.com/oracle-free");
    }

    #[std::prelude::v1::test]
    fn formats_relative_time_and_deadlines() {
        let now = 1_765_000_000_000_i64;
        assert_eq!(format_editorial_relative_time(now - 20_000, now, true), "刚刚");
        assert_eq!(
            format_editorial_relative_time(now - 11 * 60_000, now, true),
            "11分钟前"
        );
        assert_eq!(
            format_editorial_relative_time(now - 3_600_000, now, true),
            "1小时前"
        );
        let (lbl_exp, urgent_exp, expired_exp) =
            format_editorial_deadline_badge(now - 1_000, now, true);
        assert_eq!(lbl_exp, "已截止");
        assert!(!urgent_exp);
        assert!(expired_exp);
        let (lbl_soon, urgent_soon, expired_soon) =
            format_editorial_deadline_badge(now + 6 * 3_600_000, now, true);
        assert!(lbl_soon.contains("6"));
        assert!(urgent_soon);
        assert!(!expired_soon);
    }

    #[std::prelude::v1::test]
    fn formats_generation_stage_labels_bilingually() {
        let g_zh = format_generation_stage_label(Some(FeedGenerationStage::GatheringContext), "zh-CN");
        let s_zh = format_generation_stage_label(Some(FeedGenerationStage::Synthesizing), "zh-CN");
        let w_zh = format_generation_stage_label(Some(FeedGenerationStage::Saving), "zh-CN");
        assert_ne!(g_zh, s_zh);
        assert_ne!(s_zh, w_zh);
        assert!(s_zh.contains("AI"));

        let g_en = format_generation_stage_label(Some(FeedGenerationStage::GatheringContext), "en");
        let s_en = format_generation_stage_label(Some(FeedGenerationStage::Synthesizing), "en");
        let w_en = format_generation_stage_label(Some(FeedGenerationStage::Saving), "en");
        assert_ne!(g_en, s_en);
        assert_ne!(s_en, w_en);
        assert!(s_en.contains("Writing"));
    }
}
