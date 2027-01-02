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
use fabushi_ui_specs::contracts::avatar::AvatarMood;
use gpui::prelude::FluentBuilder;
use gpui::*;

use fabushi_desktop_ui::components::avatar::{
    parse_fabushi_hex_color, render_canonical_bot_avatar, render_fabushi_shape_avatar,
};
use fabushi_desktop_ui::components::ui::{
    notify_caret_activity, render_unified_multiline_input, render_unified_single_line_input,
};
use fabushi_desktop_ui::i18n::tr_str;
use fabushi_desktop_ui::theme::{IconName, tg_icon_rgba};
use fabushi_desktop_ui::openbot_stage_chrome::{OpenBotStageIcon, openbot_stage_icon};

use fabushi_harness::feed::{
    FeedActionKind, FeedAttachmentCard, FeedCardTone, FeedGenerationStage, FeedSignalKind,
    canonical_action_label, is_allowed_feed_link_url,
};

use super::editorial_feed_cards::render_editorial_attachment_cards;
use super::editorial_feed_controls::{
    EditorialActionKind, EditorialBotProfile, EditorialFeedDisplayMode, EditorialFeedFilter,
    EditorialPostItem, EditorialPreviewCard, EditorialSourceLink, editorial_ime_anchor,
    format_generation_stage_label, render_editorial_controls_panel,
    render_editorial_status_banner, render_provider_unavailable_banner,
};
use super::editorial_feed_icons::{icon_badge_palette, render_editorial_icon_badge};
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

/// Validates that a link is either a safe public HTTP(S) URL or an allowlisted internal `fabushi://` route.
pub fn is_allowed_editorial_link(raw: &str) -> bool {
    is_allowed_feed_link_url(raw)
}

/// Extracts a concise display domain (`site2us.com`, `github.com`) from an HTTP(S) URL.
pub fn extract_domain_label(url: &str) -> String {
    let trimmed = url.trim();
    if let Some(internal) = trimmed.strip_prefix("fabushi://") {
        return internal
            .split(['?', '#'])
            .next()
            .unwrap_or("fabushi")
            .trim_matches('/')
            .to_string();
    }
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

/// Parses inline Markdown `[label](https://...)` / `[label](fabushi://...)` links and matches
/// grounded `source_links` labels in-place so blue clickable links flow seamlessly inside prose.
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
                        && is_allowed_editorial_link(url)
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
        if !is_allowed_editorial_link(&link.url) {
            continue;
        }
        if matched_urls.iter().any(|u| u == &link.url) {
            continue;
        }
        let lbl = link.label.trim();
        let mut attached_inline = false;
        if !lbl.is_empty() && !lbl.contains('\n') {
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

pub(super) fn cached_parse_editorial_body_links(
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
    let diff_ms = deadline_at_ms.saturating_sub(now_ms);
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

/// Filters ranked editorial posts by the active filter pill (always excluding dismissed posts).
pub fn filtered_editorial_posts(
    posts: &[EditorialPostItem],
    filter: EditorialFeedFilter,
) -> Vec<&EditorialPostItem> {
    posts
        .iter()
        .filter(|p| {
            if p.dismissed {
                return false;
            }
            match filter {
                EditorialFeedFilter::All => true,
                EditorialFeedFilter::Unread => !p.is_read,
                EditorialFeedFilter::Actionable => {
                    p.action_kind == EditorialActionKind::StartNow
                        || matches!(
                            p.signal_kind,
                            FeedSignalKind::ActionRequired
                                | FeedSignalKind::WorkflowAlert
                                | FeedSignalKind::ConnectorHealth
                        )
                        || p.action_prompt.is_some()
                }
                EditorialFeedFilter::Deadlines => {
                    p.deadline_at_ms.is_some()
                        || p.signal_kind == FeedSignalKind::Deadline
                        || p.attachment_cards
                            .iter()
                            .any(|c| matches!(c, FeedAttachmentCard::Deadline { .. }))
                }
                EditorialFeedFilter::Liked => p.is_liked,
                EditorialFeedFilter::Bookmarked => p.is_bookmarked,
            }
        })
        .collect()
}

/// Formats compact Twitter/X-style engagement counts (`0 -> None`, `12 -> "12"`, `1500 -> "1.5K"`).
pub fn format_compact_tweet_count(n: u32) -> Option<String> {
    if n == 0 {
        return None;
    }
    if n < 1_000 {
        return Some(n.to_string());
    }
    if n < 1_000_000 {
        let formatted = format!("{:.1}", (n as f64) / 1_000.0);
        return Some(format!("{}K", formatted.trim_end_matches(".0")));
    }
    let formatted = format!("{:.1}", (n as f64) / 1_000_000.0);
    Some(format!("{}M", formatted.trim_end_matches(".0")))
}

/// Resolved author presentation for an Editorial Feed post (Bot or Human).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedEditorialAuthor {
    pub bot_user_id: Option<i64>,
    pub avatar_seed: String,
    pub display_name: String,
    pub handle: Option<String>,
    pub avatar_shape: Option<String>,
    pub avatar_color: Option<String>,
    pub avatar_url: Option<String>,
    pub is_bot: bool,
}

fn clean_author_handle(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_start_matches('@').trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn is_generic_default_author(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    lower.is_empty()
        || matches!(
            lower.as_str(),
            "fabushi" | "fabushi ai" | "fabushi bot" | "assistant" | "bot" | "ai"
        )
}

fn author_from_bot_profile(
    prof: &EditorialBotProfile,
    post: &EditorialPostItem,
) -> ResolvedEditorialAuthor {
    let handle = clean_author_handle(&prof.handle)
        .or_else(|| post.author_handle.as_deref().and_then(clean_author_handle));
    let display_name = {
        let live = prof.display_name.trim();
        if !live.is_empty() {
            live.to_string()
        } else if let Some(ref h) = handle {
            h.clone()
        } else if !post.author_name.trim().is_empty() {
            post.author_name.trim().to_string()
        } else {
            "Fabushi".to_string()
        }
    };
    let avatar_seed = {
        let aid = prof.agent_id.trim();
        if !aid.is_empty() {
            aid.to_string()
        } else if let Some(ref h) = handle {
            h.clone()
        } else {
            display_name.clone()
        }
    };
    let avatar_shape = {
        let sh = prof.avatar_shape.trim();
        if !sh.is_empty() {
            Some(sh.to_string())
        } else {
            post.author_avatar_shape
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
        }
    };
    let avatar_color = {
        let col = prof.avatar_color.trim();
        if !col.is_empty() {
            Some(col.to_string())
        } else {
            post.author_avatar_color
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
        }
    };
    let avatar_url = prof
        .avatar_url
        .as_deref()
        .or(post.author_avatar_url.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    ResolvedEditorialAuthor {
        bot_user_id: (prof.bot_user_id > 0).then_some(prof.bot_user_id),
        avatar_seed,
        display_name,
        handle,
        avatar_shape,
        avatar_color,
        avatar_url,
        is_bot: true,
    }
}

/// Resolves the canonical Bot (or Human, for manual user posts) author name, handle, and avatar
/// for an editorial post using live `bot_profiles` first so renames and avatar edits reflect
/// immediately, falling back cleanly for legacy unattributed posts without ever showing a generic
/// speech bubble.
pub fn resolve_editorial_post_author(
    post: &EditorialPostItem,
    bot_profiles: &[EditorialBotProfile],
    human_name: Option<&str>,
    human_handle: Option<&str>,
    is_zh: bool,
) -> ResolvedEditorialAuthor {
    let post_agent_id = post
        .author_agent_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let post_handle = post.author_handle.as_deref().and_then(clean_author_handle);

    // 1. Manually authored user posts without explicit Bot attribution.
    if post.is_user_created && post.author_bot_id.is_none() && post_agent_id.is_none() {
        let display_name = human_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| {
                let raw = post.author_name.trim();
                (!raw.is_empty() && !raw.eq_ignore_ascii_case("you")).then(|| raw.to_string())
            })
            .unwrap_or_else(|| if is_zh { "我" } else { "You" }.to_string());
        let handle = human_handle.and_then(clean_author_handle).or(post_handle);
        return ResolvedEditorialAuthor {
            bot_user_id: None,
            avatar_seed: display_name.clone(),
            display_name,
            handle,
            avatar_shape: Some("classic".to_string()),
            avatar_color: post.author_avatar_color.clone(),
            avatar_url: post.author_avatar_url.clone(),
            is_bot: false,
        };
    }

    // 2. Match live Bot registry so renames and avatar changes update immediately.
    if let Some(bid) = post.author_bot_id.filter(|&id| id > 0) {
        if let Some(prof) = bot_profiles.iter().find(|p| p.bot_user_id == bid) {
            return author_from_bot_profile(prof, post);
        }
    }
    if let Some(aid) = post_agent_id {
        if let Some(prof) = bot_profiles
            .iter()
            .find(|p| !p.agent_id.trim().is_empty() && p.agent_id.trim().eq_ignore_ascii_case(aid))
        {
            return author_from_bot_profile(prof, post);
        }
    }
    if let Some(ref h) = post_handle {
        if let Some(prof) = bot_profiles.iter().find(|p| {
            clean_author_handle(&p.handle).is_some_and(|ph| ph.eq_ignore_ascii_case(h))
        }) {
            return author_from_bot_profile(prof, post);
        }
    }
    if post.author_bot_id.is_none() && !is_generic_default_author(&post.author_name) {
        let target_name = post.author_name.trim();
        if let Some(prof) = bot_profiles
            .iter()
            .find(|p| p.display_name.trim().eq_ignore_ascii_case(target_name))
        {
            return author_from_bot_profile(prof, post);
        }
    }

    // 3. Unattributed legacy posts map cleanly to the user's primary official Fabushi Bot
    // (or first available Bot) so old rows immediately display a real Bot identity.
    if post.author_bot_id.is_none() && is_generic_default_author(&post.author_name) {
        let official_id = fabushi_agent::fabushi_bot::OFFICIAL_DEFAULT_BOT_USER_ID;
        if let Some(primary) = bot_profiles
            .iter()
            .find(|p| p.bot_user_id == official_id)
            .or_else(|| bot_profiles.first())
        {
            return author_from_bot_profile(primary, post);
        }
    }

    // 4. Persisted Bot metadata fallback (archived/external Bot or cold-start before bot sync).
    let display_name = {
        let trimmed = post.author_name.trim();
        if !trimmed.is_empty() {
            trimmed.to_string()
        } else if let Some(ref h) = post_handle {
            h.clone()
        } else {
            "Fabushi".to_string()
        }
    };
    let avatar_seed = post_agent_id
        .map(ToString::to_string)
        .or_else(|| post_handle.clone())
        .unwrap_or_else(|| {
            if is_generic_default_author(&display_name) {
                "fabushi-ai-bot".to_string()
            } else {
                display_name.clone()
            }
        });
    let handle = post_handle.or_else(|| {
        is_generic_default_author(&display_name).then(|| "fabushi_ai_bot".to_string())
    });
    let avatar_shape = post
        .author_avatar_shape
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let avatar_color = post
        .author_avatar_color
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let avatar_url = post
        .author_avatar_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    ResolvedEditorialAuthor {
        bot_user_id: post.author_bot_id.filter(|&id| id > 0),
        avatar_seed,
        display_name,
        handle,
        avatar_shape,
        avatar_color,
        avatar_url,
        is_bot: true,
    }
}

/// Resolves an editorial author's `avatar_url` safely for GPUI image loading:
/// - Public `http://` / `https://` URLs pass through after [`is_safe_http_url`] validation.
/// - Server-relative `/api/v1/files/...` paths (rejecting `..`, `\`, and whitespace) join cleanly
///   with `media_base_url` and validate via [`is_safe_http_url`].
/// - Existing local files are accepted for locally cached avatars.
pub fn resolve_editorial_avatar_url(raw: &str, media_base_url: Option<&str>) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
        return None;
    }
    if is_safe_http_url(trimmed) {
        return Some(trimmed.to_string());
    }
    if trimmed.starts_with("/api/v1/files/")
        && !trimmed.contains("..")
        && !trimmed.contains('\\')
        && !trimmed.starts_with("//")
    {
        let base = media_base_url?.trim().trim_end_matches('/');
        if is_safe_http_url(base) {
            let joined = format!("{base}{trimmed}");
            if is_safe_http_url(&joined) {
                return Some(joined);
            }
        }
        return None;
    }
    if std::path::Path::new(trimmed).is_file() {
        return Some(trimmed.to_string());
    }
    None
}

fn render_editorial_author_avatar(
    author: &ResolvedEditorialAuthor,
    size_px: f32,
    media_base_url: &str,
    pal: &fabushi_desktop_ui::theme::TdesktopThemePalette,
) -> Div {
    let ob = pal.openbot_palette();
    if let Some(url) = author
        .avatar_url
        .as_deref()
        .and_then(|u| resolve_editorial_avatar_url(u, Some(media_base_url)))
    {
        if let Some(src) = fabushi_desktop_ui::rich_meta::resolve_image_source(&url, None) {
            return div()
                .w(px(size_px))
                .h(px(size_px))
                .flex_shrink_0()
                .rounded_full()
                .overflow_hidden()
                .bg(ob.bg_control())
                .border_1()
                .border_color(ob.border_hairline())
                .child(img(src).size_full().object_fit(ObjectFit::Cover));
        }
    }

    if author.is_bot {
        return div()
            .w(px(size_px))
            .h(px(size_px))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .child(render_canonical_bot_avatar(
                &author.avatar_seed,
                author.avatar_shape.as_deref(),
                author.avatar_color.as_deref(),
                size_px,
                AvatarMood::Idle,
                None,
                pal.mode.is_dark(),
            ));
    }

    let bg_hex = author
        .avatar_color
        .as_deref()
        .and_then(parse_fabushi_hex_color)
        .unwrap_or(pal.accent);
    render_fabushi_shape_avatar("classic", bg_hex, &author.display_name, size_px)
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
    let total_posts = ed.posts.iter().filter(|p| !p.dismissed).count();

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
    let sliders_size = if docked { 30.0 } else { 32.0 };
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
            if docked { 14.0 } else { 14.5 },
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
            if docked { 14.5 } else { 15.0 },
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

    // Minimalist Twitter/X timeline header (`动态` + quick generate + sliders toggle + hairline rule).
    let header_row = div()
        .w_full()
        .min_w(px(0.0))
        .pt(px(if docked { 4.0 } else { 8.0 }))
        .pb(px(if docked { 12.0 } else { 16.0 }))
        .border_b_1()
        .border_color(ob.border_hairline())
        .flex()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .items_center()
                .gap(px(10.0))
                .child(
                    div()
                        .text_size(px(if docked { 20.0 } else { 24.0 }))
                        .font_weight(FontWeight::BOLD)
                        .text_color(ob.text_primary())
                        .child(tr_str(lang, "动态", "Feed")),
                )
                .when_some(generating_pill, |row, pill| row.child(pill)),
        )
        .child(
            div()
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap(px(if docked { 6.0 } else { 8.0 }))
                .child(quick_generate_btn)
                .child(sliders_btn),
        );

    // Use a 1-column CSS Grid (`repeat(1, minmax(0, 1fr))`) inside the `overflow_y_scroll()`
    // container so Taffy 0.9.0 always resolves a definite track width and never poisons
    // `final_layout_entry` during preliminary MinContent/MaxContent passes (which previously
    // collapsed `header_row` and clipped unwrapped post text off the right viewport edge).
    let mut column = div()
        .id(if docked {
            "editorial-feed-column-docked"
        } else {
            "editorial-feed-column-standalone"
        })
        .w_full()
        .min_w(px(0.0))
        .when(!docked, |el| el.max_w(px(680.0)).mx_auto().px(px(28.0)))
        .when(docked, |el| el.px(px(14.0)))
        .pb(px(48.0))
        .grid()
        .grid_cols(1);

    if docked {
        if let Some(btn) = dock_toggle_btn.take() {
            // In docked sidebar (`image_3.png`), `[| ]` sits cleanly top-left directly above `动态`.
            column = column.child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .pt(px(10.0))
                    .pb(px(2.0))
                    .flex()
                    .items_center()
                    .child(btn),
            );
        }
    }

    column = column.child(header_row);

    // Collapsible Brief / Controls panel (closed by default for serene landing).
    if ed.controls_open {
        column = column.child(render_editorial_controls_panel(ws, mode, cx));
    } else if let Some(ref reason) = ed.provider_unavailable_reason {
        column = column.child(
            div()
                .w_full()
                .min_w(px(0.0))
                .mt(px(12.0))
                .mb(px(6.0))
                .child(render_provider_unavailable_banner(reason, &pal, lang, cx)),
        );
    } else if let Some((ref notice, is_err)) = ed.status_notice {
        column = column.child(
            div()
                .w_full()
                .min_w(px(0.0))
                .mt(px(12.0))
                .mb(px(6.0))
                .child(render_editorial_status_banner(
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
        let mut list = div().w_full().min_w(px(0.0)).flex().flex_col();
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
        .min_w(px(0.0))
        .min_h(px(0.0))
        .overflow_y_scroll()
        .overflow_x_hidden()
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
            // Standalone top-left `[| ]` dock toggle sits quietly in the upper-left corner.
            root = root.child(
                div()
                    .w_full()
                    .min_w(px(0.0))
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

fn split_body_paragraphs(
    parsed: &EditorialParsedBody,
) -> Vec<(String, Vec<(Range<usize>, String)>)> {
    let text = parsed.plain_text.as_str();
    let mut paragraphs = Vec::new();
    let mut offset = 0usize;
    for raw_line in text.split('\n') {
        let line_len = raw_line.len();
        let line_start = offset;
        let line_end = line_start + line_len;
        offset = line_end + 1;

        let trimmed_start = raw_line.len() - raw_line.trim_start().len();
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let abs_start = line_start + trimmed_start;
        let abs_end = abs_start + trimmed.len();

        let mut para_links: Vec<(Range<usize>, String)> = Vec::new();
        for (range, url) in &parsed.inline_links {
            if range.start >= abs_start && range.end <= abs_end && range.start < range.end {
                let rel = (range.start - abs_start)..(range.end - abs_start);
                if para_links
                    .last()
                    .is_none_or(|(prev, _)| prev.end <= rel.start)
                {
                    para_links.push((rel, url.clone()));
                }
            }
        }
        paragraphs.push((trimmed.to_string(), para_links));
    }
    if paragraphs.is_empty() && !text.trim().is_empty() {
        paragraphs.push((text.trim().to_string(), Vec::new()));
    }
    paragraphs
}

#[allow(clippy::too_many_arguments)]
fn render_editorial_body_paragraphs(
    post_id: &str,
    post_idx: usize,
    parsed: &EditorialParsedBody,
    docked: bool,
    pal: &fabushi_desktop_ui::theme::TdesktopThemePalette,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let font_px = if docked { 13.5 } else { 14.0 };
    let line_h_px = if docked { 21.0 } else { 22.5 };
    let paragraphs = split_body_paragraphs(parsed);

    let mut stack = div()
        .w_full()
        .min_w(px(0.0))
        .flex()
        .flex_col()
        .gap(px(6.5));
    for (pidx, (para_text, para_links)) in paragraphs.into_iter().enumerate() {
        if para_links.is_empty() {
            stack = stack.child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .whitespace_normal()
                    .overflow_hidden()
                    .text_size(px(font_px))
                    .line_height(px(line_h_px))
                    .text_color(ob.text_secondary())
                    .child(para_text),
            );
        } else {
            let mut highlights: Vec<(Range<usize>, HighlightStyle)> =
                Vec::with_capacity(para_links.len());
            let mut ranges: Vec<Range<usize>> = Vec::with_capacity(para_links.len());
            let mut urls: Vec<String> = Vec::with_capacity(para_links.len());
            for (range, url) in para_links {
                let mut hs = HighlightStyle::default();
                hs.color = Some(Hsla::from(ob.accent_text()));
                highlights.push((range.clone(), hs));
                ranges.push(range);
                urls.push(url);
            }
            let styled =
                StyledText::new(SharedString::from(para_text)).with_highlights(highlights);
            let weak = cx.weak_entity();
            let post_id_for_read = post_id.to_string();
            let interactive = InteractiveText::new(
                SharedString::from(format!("editorial-body-txt-{post_id}-{post_idx}-{pidx}")),
                styled,
            )
            .on_click(ranges, move |range_ix, _, app_cx| {
                if let Some(url) = urls.get(range_ix).cloned() {
                    let pid = post_id_for_read.clone();
                    let _ = weak.update(app_cx, |this, view_cx| {
                        this.mark_editorial_post_read(pid, view_cx);
                        this.open_editorial_link(url, view_cx);
                    });
                }
            });
            stack = stack.child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .whitespace_normal()
                    .overflow_hidden()
                    .text_size(px(font_px))
                    .line_height(px(line_h_px))
                    .text_color(ob.text_secondary())
                    .child(interactive),
            );
        }
    }
    stack.into_any_element()
}

fn signal_kind_chip_label(kind: FeedSignalKind, is_zh: bool) -> Option<&'static str> {
    match kind {
        FeedSignalKind::Deadline => Some(if is_zh { "截止" } else { "Deadline" }),
        FeedSignalKind::PolicyChange => Some(if is_zh { "政策" } else { "Policy" }),
        FeedSignalKind::ActionRequired => Some(if is_zh { "待办" } else { "Action" }),
        FeedSignalKind::WorkflowAlert => Some(if is_zh { "工作流" } else { "Workflow" }),
        FeedSignalKind::ConnectorHealth => Some(if is_zh { "连接器" } else { "Connector" }),
        FeedSignalKind::ThreadFollowup => Some(if is_zh { "跟进" } else { "Follow-up" }),
        FeedSignalKind::DigestBriefing => None,
    }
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
    let is_dark = pal.mode.is_dark();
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

    let human_actor = ws
        .state
        .identities
        .as_ref()
        .and_then(|ids| ids.human_actor.as_ref());
    let author = resolve_editorial_post_author(
        post,
        &ed.bot_profiles,
        human_actor.map(|h| h.display_name.as_str()),
        human_actor.map(|h| h.handle.as_str()),
        is_zh,
    );
    let author_bot_id = author.bot_user_id;

    let parsed = cached_parse_editorial_body_links(&post.id, &post.body, &post.source_links);
    let body_el = render_editorial_body_paragraphs(&post.id, idx, &parsed, docked, &pal, cx);

    // Icon & Author Harmony:
    // - Explicit Bot or Human authored posts show the crisp clickable author avatar + Twitter/X
    //   author header (with a subtle tinted signal-kind pill when applicable).
    // - Proactive system intelligence / alert posts without a specific custom Bot identity render
    //   the rich layered Muse contextual vector icon badge (`34×34` / `30×30`).
    let has_explicit_bot_identity = !post.is_user_created
        && (post.author_bot_id.is_some()
            || post
                .author_agent_id
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            || post
                .author_avatar_url
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            || post
                .author_avatar_shape
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()));
    let use_author_avatar_gutter = post.is_user_created || has_explicit_bot_identity;

    let left_gutter: AnyElement = if use_author_avatar_gutter {
        let avatar_px = if docked { 34.0 } else { 40.0 };
        div()
            .id(SharedString::from(format!("editorial-author-avi-{idx}")))
            .w(px(avatar_px))
            .pt(px(1.0))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .items_center()
            .when_some(author_bot_id, |el, bid| {
                el.cursor_pointer()
                    .hover(|s| s.opacity(0.88))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.open_editorial_author_bot_chat(bid, cx);
                        }),
                    )
            })
            .child(render_editorial_author_avatar(
                &author,
                avatar_px,
                &ws.media_base_url,
                &pal,
            ))
            .into_any_element()
    } else {
        div()
            .pt(px(1.5))
            .flex_shrink_0()
            .child(render_editorial_icon_badge(
                post.icon_kind,
                post.severity,
                !post.is_read,
                docked,
                &pal,
            ))
            .into_any_element()
    };

    let pid_title = post.id.clone();
    let pid_menu = post.id.clone();
    let pid_like = post.id.clone();
    let pid_repost = post.id.clone();
    let pid_bookmark = post.id.clone();
    let pid_share = post.id.clone();
    let pid_action = post.id.clone();
    let is_start_now = post.action_kind == EditorialActionKind::StartNow;

    // ALWAYS use canonical CTA label (`立即开始` / `讨论`) — never leak arbitrary LLM text.
    let harness_action = if is_start_now {
        FeedActionKind::StartNow
    } else {
        FeedActionKind::Discuss
    };
    let action_btn_label = canonical_action_label(harness_action, is_zh);

    let signal_chip: Option<AnyElement> = signal_kind_chip_label(post.signal_kind, is_zh).map(|lbl| {
        let spec = icon_badge_palette(post.icon_kind, is_dark);
        div()
            .flex_shrink_0()
            .px(px(5.5))
            .py(px(1.0))
            .rounded(px(4.5))
            .bg(rgb(spec.tile_bg))
            .border_1()
            .border_color(rgb(spec.tile_border))
            .text_size(px(9.5))
            .line_height(px(12.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(rgb(spec.fg_primary))
            .child(lbl)
            .into_any_element()
    });

    let more_btn = div()
        .id(SharedString::from(format!("editorial-more-btn-{idx}")))
        .cursor_pointer()
        .w(px(24.0))
        .h(px(24.0))
        .rounded_full()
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
            14.5,
            ob.text_muted(),
        ));

    let has_title = !post.title.trim().is_empty();
    let show_author_header = use_author_avatar_gutter || !has_title;

    let mut right_col = div()
        .flex_1()
        .min_w(px(0.0))
        .flex()
        .flex_col()
        .gap(px(if show_author_header { 6.0 } else { 8.0 }));

    if show_author_header {
        let author_name_el = div()
            .id(SharedString::from(format!("editorial-author-name-{idx}")))
            .flex_shrink_0()
            .max_w(px(if docked { 145.0 } else { 220.0 }))
            .min_w(px(0.0))
            .truncate()
            .text_size(px(if docked { 13.5 } else { 14.0 }))
            .line_height(px(19.0))
            .font_weight(FontWeight::BOLD)
            .text_color(ob.text_primary())
            .when_some(author_bot_id, |el, bid| {
                el.cursor_pointer()
                    .hover(|s| s.opacity(0.80))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.open_editorial_author_bot_chat(bid, cx);
                        }),
                    )
            })
            .child(author.display_name.clone());

        // Single-line Twitter/X author header: Bot Name + BOT tag + optional signal chip + @handle + · timestamp | unread dot + ···
        let author_row = div()
            .relative()
            .w_full()
            .min_w(px(0.0))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .overflow_hidden()
                    .child(author_name_el)
                    .when(author.is_bot, |row| {
                        row.child(
                            div()
                                .flex_shrink_0()
                                .px(px(4.5))
                                .py(px(1.0))
                                .rounded(px(4.0))
                                .bg(ob.bg_control())
                                .text_size(px(9.5))
                                .line_height(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_muted())
                                .child("BOT"),
                        )
                    })
                    .when_some(signal_chip, |row, chip| row.child(chip))
                    .when_some(author.handle.as_ref(), |row, handle| {
                        row.child(
                            div()
                                .flex_shrink()
                                .min_w(px(0.0))
                                .truncate()
                                .text_size(px(12.5))
                                .line_height(px(18.0))
                                .text_color(ob.text_muted())
                                .child(format!("@{handle}")),
                        )
                    })
                    .child(
                        div()
                            .flex_shrink_0()
                            .whitespace_nowrap()
                            .text_size(px(12.5))
                            .line_height(px(18.0))
                            .text_color(ob.text_dim())
                            .child(format!("· {rel_time}")),
                    ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .when(!post.is_read, |row| {
                        row.child(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(ob.accent()))
                    })
                    .child(more_btn),
            );
        right_col = right_col.child(author_row);

        // Inline crisp overflow menu right below header when `···` is toggled.
        if is_menu_open {
            right_col = right_col.child(render_editorial_post_menu(
                post,
                author_bot_id,
                idx,
                total_visible,
                &pal,
                lang,
                cx,
            ));
        }

        // Optional concise headline (strictly wrapped, clicking marks read).
        if has_title {
            right_col = right_col.child(
                div()
                    .id(SharedString::from(format!("editorial-title-{idx}")))
                    .w_full()
                    .min_w(px(0.0))
                    .whitespace_normal()
                    .overflow_hidden()
                    .cursor_pointer()
                    .text_size(px(if docked { 14.0 } else { 15.0 }))
                    .line_height(px(if docked { 20.0 } else { 21.5 }))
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
            );
        }
    } else {
        // Muse-style proactive intelligence alert header: bold wrapped headline + signal chip + relative time + `···`
        right_col = right_col.child(
            div()
                .relative()
                .w_full()
                .min_w(px(0.0))
                .flex()
                .items_start()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .id(SharedString::from(format!("editorial-title-{idx}")))
                        .flex_1()
                        .min_w(px(0.0))
                        .whitespace_normal()
                        .overflow_hidden()
                        .cursor_pointer()
                        .text_size(px(if docked { 14.5 } else { 15.5 }))
                        .line_height(px(21.5))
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
                        .pt(px(1.5))
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .when_some(signal_chip, |row, chip| row.child(chip))
                        .child(
                            div()
                                .whitespace_nowrap()
                                .text_size(px(12.0))
                                .text_color(ob.text_dim())
                                .child(rel_time),
                        )
                        .child(more_btn),
                ),
        );

        // Inline crisp overflow menu right below header when `···` is toggled.
        if is_menu_open {
            right_col = right_col.child(render_editorial_post_menu(
                post,
                author_bot_id,
                idx,
                total_visible,
                &pal,
                lang,
                cx,
            ));
        }
    }

    // Body prose with preserved paragraphs, strict wrapping, and clickable blue inline links (`https://` + `fabushi://`).
    right_col = right_col.child(body_el);

    // Remaining non-inlined grounded source links (compact subtle inline row).
    if !parsed.extra_links.is_empty() {
        let mut links_row = div()
            .w_full()
            .min_w(px(0.0))
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(10.0));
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
                            this.open_editorial_link(url.clone(), cx);
                        }),
                    )
                    .child(lbl),
            );
        }
        right_col = right_col.child(links_row);
    }

    // Embedded structured attachment cards (`Deadline`, `Status`, `Checklist`), with automatic
    // Muse calendar-card synthesis for legacy posts that only populated `deadline_at_ms`.
    if !post.attachment_cards.is_empty() {
        right_col = right_col.child(render_editorial_attachment_cards(
            &post.id,
            &post.attachment_cards,
            post.action_kind,
            idx,
            docked,
            now_ms,
            is_zh,
            &pal,
            lang,
            cx,
        ));
    } else if let Some(deadline_ms) = post.deadline_at_ms {
        let fallback_card = [FeedAttachmentCard::Deadline {
            title: post.title.clone(),
            subtitle: String::new(),
            due_at_ms: deadline_ms,
            month_label: None,
            day_number: None,
            weekday_label: None,
            time_label: None,
            tone: if deadline_ms.saturating_sub(now_ms) <= 48 * 3_600_000 {
                FeedCardTone::Critical
            } else {
                FeedCardTone::Soon
            },
            action_url: post.source_links.first().map(|l| l.url.clone()),
        }];
        right_col = right_col.child(render_editorial_attachment_cards(
            &post.id,
            &fallback_card,
            post.action_kind,
            idx,
            docked,
            now_ms,
            is_zh,
            &pal,
            lang,
            cx,
        ));
    }

    // Optional expandable "为什么看到这条" rationale box (includes `source_origin` + `why_shown`).
    let origin_clean = post
        .source_origin
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let why_clean = post.why_shown.trim();
    if is_why_expanded && (!why_clean.is_empty() || origin_clean.is_some()) {
        right_col = right_col.child(
            div()
                .w_full()
                .min_w(px(0.0))
                .whitespace_normal()
                .px(px(11.0))
                .py(px(8.0))
                .rounded(px(9.0))
                .bg(ob.bg_surface())
                .border_1()
                .border_color(ob.border_hairline())
                .flex()
                .flex_col()
                .gap(px(4.0))
                .when_some(origin_clean.map(ToString::to_string), |col, origin| {
                    col.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .px(px(6.5))
                                    .py(px(1.5))
                                    .rounded(px(5.0))
                                    .bg(ob.bg_control())
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ob.text_secondary())
                                    .child(format!(
                                        "{}: {}",
                                        tr_str(lang, "来源", "Source"),
                                        origin
                                    )),
                            ),
                    )
                })
                .when(!why_clean.is_empty(), |col| {
                    col.child(
                        div()
                            .w_full()
                            .min_w(px(0.0))
                            .whitespace_normal()
                            .text_size(px(12.0))
                            .line_height(px(18.0))
                            .text_color(ob.text_muted())
                            .child(format!(
                                "{}：{}",
                                tr_str(lang, "为什么看到这条", "Why this is here"),
                                why_clean
                            )),
                    )
                }),
        );
    }

    // Optional external URL Preview Card(s) — 1-up card or 2-up thumbnails.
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

    // Unified bottom action bar: canonical Muse CTA (`✨ 立即开始` / `💬 讨论`) + Twitter/X engagement
    // controls (Repost, Like, Bookmark, Share to Chat).
    let heart_color: Rgba = if post.is_liked {
        if is_dark {
            rgb(0xF91880).into()
        } else {
            rgb(0xE0245E).into()
        }
    } else {
        ob.text_muted()
    };
    let repost_color: Rgba = if post.is_reposted {
        if is_dark {
            rgb(0x00BA7C).into()
        } else {
            rgb(0x008A5E).into()
        }
    } else {
        ob.text_muted()
    };
    let bookmark_color: Rgba = if post.is_bookmarked {
        ob.accent_text()
    } else {
        ob.text_muted()
    };
    let cta_icon_color: Rgba = if is_start_now {
        ob.accent_text()
    } else {
        ob.text_muted()
    };
    let cta_text_color: Rgba = if is_start_now {
        ob.accent_text()
    } else {
        ob.text_muted()
    };
    let reply_count_txt = format_compact_tweet_count(post.reply_count);
    let repost_count_txt = format_compact_tweet_count(post.repost_count);
    let like_count_txt = format_compact_tweet_count(post.like_count);

    right_col = right_col.child(
        div()
            .w_full()
            .min_w(px(0.0))
            .max_w(px(460.0))
            .pt(px(5.0))
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(4.0))
            // 1. Canonical Primary CTA (`立即开始` / `讨论`) routing to target chat / Bot chat
            .child(
                div()
                    .id(SharedString::from(format!("editorial-action-btn-{idx}")))
                    .cursor_pointer()
                    .px(px(7.0))
                    .py(px(4.0))
                    .rounded_full()
                    .hover(|s| s.bg(ob.hover()))
                    .flex()
                    .items_center()
                    .gap(px(5.0))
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
                        cta_icon_color,
                    ))
                    .child(
                        div()
                            .whitespace_nowrap()
                            .text_size(px(12.5))
                            .font_weight(if is_start_now {
                                FontWeight::MEDIUM
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(cta_text_color)
                            .child(action_btn_label),
                    )
                    .when_some(reply_count_txt, |btn, cnt| {
                        btn.child(
                            div()
                                .whitespace_nowrap()
                                .text_size(px(11.5))
                                .text_color(ob.text_dim())
                                .child(cnt),
                        )
                    }),
            )
            // 2. Repost toggle + count
            .child(
                div()
                    .id(SharedString::from(format!("editorial-repost-btn-{idx}")))
                    .cursor_pointer()
                    .px(px(6.0))
                    .py(px(4.0))
                    .rounded_full()
                    .hover(|s| s.bg(ob.hover()))
                    .flex()
                    .items_center()
                    .gap(px(4.5))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.toggle_editorial_post_repost(pid_repost.clone(), cx);
                        }),
                    )
                    .child(tg_icon_rgba(IconName::Repost, 14.5, repost_color))
                    .when_some(repost_count_txt, |btn, cnt| {
                        btn.child(
                            div()
                                .whitespace_nowrap()
                                .text_size(px(12.0))
                                .text_color(repost_color)
                                .child(cnt),
                        )
                    }),
            )
            // 3. Like toggle + count
            .child(
                div()
                    .id(SharedString::from(format!("editorial-like-btn-{idx}")))
                    .cursor_pointer()
                    .px(px(6.0))
                    .py(px(4.0))
                    .rounded_full()
                    .hover(|s| s.bg(ob.hover()))
                    .flex()
                    .items_center()
                    .gap(px(4.5))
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
                        14.5,
                        heart_color,
                    ))
                    .when_some(like_count_txt, |btn, cnt| {
                        btn.child(
                            div()
                                .whitespace_nowrap()
                                .text_size(px(12.0))
                                .text_color(heart_color)
                                .child(cnt),
                        )
                    }),
            )
            // 4. Bookmark / Save toggle
            .child(
                div()
                    .id(SharedString::from(format!("editorial-bookmark-btn-{idx}")))
                    .cursor_pointer()
                    .px(px(6.0))
                    .py(px(4.0))
                    .rounded_full()
                    .hover(|s| s.bg(ob.hover()))
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.toggle_editorial_post_bookmark(pid_bookmark.clone(), cx);
                        }),
                    )
                    .child(tg_icon_rgba(IconName::Bookmark, 14.0, bookmark_color)),
            )
            // 5. Share to Chat
            .child(
                div()
                    .id(SharedString::from(format!("editorial-share-btn-{idx}")))
                    .cursor_pointer()
                    .px(px(6.0))
                    .py(px(4.0))
                    .rounded_full()
                    .hover(|s| s.bg(ob.hover()))
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.share_editorial_post_to_chat(pid_share.clone(), cx);
                        }),
                    )
                    .child(tg_icon_rgba(IconName::Forward, 14.0, ob.text_muted())),
            ),
    );

    let is_last = idx + 1 >= total_visible;
    div()
        .id(SharedString::from(format!("editorial-post-row-{idx}")))
        .w_full()
        .min_w(px(0.0))
        .py(px(if docked { 14.0 } else { 17.0 }))
        .px(px(if docked { 4.0 } else { 8.0 }))
        .when(!is_last, |el| {
            el.border_b_1().border_color(ob.border_hairline())
        })
        .hover(|s| s.bg(ob.hover()))
        .flex()
        .items_start()
        .gap(px(if docked { 10.0 } else { 13.0 }))
        .child(left_gutter)
        .child(right_col)
        .into_any_element()
}

pub(super) fn render_editorial_preview_cards(
    post_id: &str,
    cards: &[EditorialPreviewCard],
    post_idx: usize,
    docked: bool,
    pal: &fabushi_desktop_ui::theme::TdesktopThemePalette,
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
            .mt(px(4.0))
            .w_full()
            .min_w(px(0.0))
            .max_w(px(if docked { 392.0 } else { 540.0 }))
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
                    this.record_moment_click_and_mark_read(pid.clone(), cx);
                    if is_allowed_editorial_link(&url) {
                        this.open_editorial_link(url.clone(), cx);
                    }
                }),
            );

        if has_img {
            if let Some(src) = card
                .image_url
                .as_deref()
                .and_then(|u| fabushi_desktop_ui::rich_meta::resolve_image_source(u, None))
            {
                box_el = box_el.child(
                    div()
                        .w_full()
                        .h(px(if docked { 132.0 } else { 164.0 }))
                        .bg(ob.bg_surface())
                        .overflow_hidden()
                        .child(img(src).size_full().object_fit(ObjectFit::Cover)),
                );
            }
        }

        box_el = box_el.child(
            div()
                .w_full()
                .min_w(px(0.0))
                .px(px(14.0))
                .py(px(11.0))
                .flex()
                .flex_col()
                .gap(px(5.0))
                .child(
                    div()
                        .w_full()
                        .min_w(px(0.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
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
                                        .min_w(px(0.0))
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
                                    .flex_shrink_0()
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
                            .w_full()
                            .min_w(px(0.0))
                            .whitespace_normal()
                            .text_size(px(14.0))
                            .line_height(px(19.5))
                            .font_weight(FontWeight::BOLD)
                            .text_color(ob.text_primary())
                            .line_clamp(2)
                            .child(card.title.clone()),
                    )
                })
                .when(!card.excerpt.trim().is_empty(), |col| {
                    col.child(
                        div()
                            .w_full()
                            .min_w(px(0.0))
                            .whitespace_normal()
                            .text_size(px(12.0))
                            .line_height(px(17.0))
                            .text_color(ob.text_muted())
                            .line_clamp(2)
                            .child(card.excerpt.clone()),
                    )
                })
                .child(
                    div()
                        .w_full()
                        .min_w(px(0.0))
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
        .mt(px(4.0))
        .w_full()
        .min_w(px(0.0))
        .max_w(px(if docked { 392.0 } else { 540.0 }))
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
                    this.record_moment_click_and_mark_read(pid.clone(), cx);
                    if is_allowed_editorial_link(&url) {
                        this.open_editorial_link(url.clone(), cx);
                    }
                }),
            );

        if has_img {
            if let Some(src) = card
                .image_url
                .as_deref()
                .and_then(|u| fabushi_desktop_ui::rich_meta::resolve_image_source(u, None))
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
                .min_w(px(0.0))
                .p(px(10.0))
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .w_full()
                        .min_w(px(0.0))
                        .whitespace_normal()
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
                            .w_full()
                            .min_w(px(0.0))
                            .whitespace_normal()
                            .text_size(px(11.0))
                            .text_color(ob.text_muted())
                            .line_clamp(2)
                            .child(card.excerpt.clone()),
                    )
                })
                .child(
                    div()
                        .w_full()
                        .min_w(px(0.0))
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
    author_bot_id: Option<i64>,
    idx: usize,
    total_visible: usize,
    pal: &fabushi_desktop_ui::theme::TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let pid_dismiss = post.id.clone();
    let pid_edit = post.id.clone();
    let pid_up = post.id.clone();
    let pid_down = post.id.clone();
    let pid_read = post.id.clone();
    let pid_why = post.id.clone();
    let pid_del = post.id.clone();
    let can_up = idx > 0;
    let can_down = idx + 1 < total_visible;
    let origin_clean = post
        .source_origin
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let has_why = !post.why_shown.trim().is_empty() || origin_clean.is_some();

    let mut bar = div()
        .id(SharedString::from(format!("editorial-post-menu-{idx}")))
        .w_full()
        .min_w(px(0.0))
        .p(px(6.0))
        .rounded(px(10.0))
        .bg(ob.bg_surface())
        .border_1()
        .border_color(ob.border_strong_hairline())
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(4.0))
        .when_some(origin_clean.map(ToString::to_string), |row, origin| {
            row.child(
                div()
                    .px(px(7.0))
                    .py(px(3.0))
                    .rounded(px(6.0))
                    .bg(ob.bg_control())
                    .text_size(px(10.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ob.text_muted())
                    .child(format!(
                        "{}: {}",
                        tr_str(lang, "来源", "Source"),
                        origin
                    )),
            )
        })
        .child(menu_chip(
            format!("ed-m-dismiss-{idx}"),
            OpenBotStageIcon::Close,
            tr_str(lang, "不感兴趣 / 隐藏", "Hide / Less like this"),
            ob.text_primary(),
            ob.hover(),
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.dismiss_editorial_post(pid_dismiss.clone(), cx);
            }),
        ));

    if let Some(bid) = author_bot_id {
        bar = bar.child(menu_chip(
            format!("ed-m-chat-{idx}"),
            OpenBotStageIcon::MessageCircle,
            tr_str(lang, "和 Bot 聊天", "Open Bot Chat"),
            ob.text_secondary(),
            ob.hover(),
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.open_editorial_author_bot_chat(bid, cx);
            }),
        ));
    }

    if has_why {
        bar = bar.child(menu_chip(
            format!("ed-m-why-{idx}"),
            OpenBotStageIcon::Sparkles,
            tr_str(lang, "为什么看到这条", "Why this"),
            ob.text_secondary(),
            ob.hover(),
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.toggle_editorial_post_why_shown(pid_why.clone(), cx);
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

    bar = bar.child(menu_chip(
        format!("ed-m-edit-{idx}"),
        OpenBotStageIcon::Edit,
        tr_str(lang, "编辑", "Edit"),
        ob.text_secondary(),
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
                .w_full()
                .min_w(px(0.0))
                .flex()
                .flex_wrap()
                .gap(px(8.0))
                .child(
                    div()
                        .id("editorial-edit-why-box")
                        .flex_1()
                        .min_w(px(140.0))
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
                    .w_full()
                    .min_w(px(0.0))
                    .whitespace_normal()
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
    pal: &fabushi_desktop_ui::theme::TdesktopThemePalette,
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
        .min_w(px(0.0))
        .my(px(if docked { 10.0 } else { 16.0 }))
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
                .w_full()
                .min_w(px(0.0))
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
                                .w_full()
                                .min_w(px(0.0))
                                .whitespace_normal()
                                .text_size(px(if docked { 13.5 } else { 14.5 }))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_primary())
                                .child(format_generation_stage_label(stage, lang)),
                        )
                        .child(
                            div()
                                .w_full()
                                .min_w(px(0.0))
                                .whitespace_normal()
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
    pal: &fabushi_desktop_ui::theme::TdesktopThemePalette,
    lang: &str,
) -> AnyElement {
    let ob = pal.openbot_palette();
    div()
        .id("editorial-feed-inline-generating")
        .w_full()
        .min_w(px(0.0))
        .mt(px(12.0))
        .mb(px(6.0))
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
                .whitespace_normal()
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
    pal: &fabushi_desktop_ui::theme::TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let filtered_out = total_posts > 0 && filter != EditorialFeedFilter::All;

    let starter_topics: [(&'static str, &'static str, &'static str); 3] = [
        (
            "editorial-starter-topic-ai",
            tr_str(lang, "AI 与工程发布", "AI & Engineering"),
            tr_str(
                lang,
                "最新大模型、开发工具链与重要工程版本变更",
                "Recent AI model releases, developer tools, and notable engineering updates",
            ),
        ),
        (
            "editorial-starter-topic-cloud",
            tr_str(lang, "云服务与额度政策", "Cloud & Quotas"),
            tr_str(
                lang,
                "主流云服务免费层回收、API 变更与安全合规公告",
                "Major cloud free-tier policy changes, API deprecations, and security advisories",
            ),
        ),
        (
            "editorial-starter-topic-security",
            tr_str(lang, "安全与重要截止", "Security & Deadlines"),
            tr_str(
                lang,
                "近期需要关注的重要安全补丁、迁移截止日与服务变更",
                "Notable security patches, migration deadlines, and upcoming service cutoffs",
            ),
        ),
    ];

    div()
        .id("editorial-feed-empty-state")
        .w_full()
        .min_w(px(0.0))
        .py(px(if docked { 38.0 } else { 54.0 }))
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
                .w_full()
                .min_w(px(0.0))
                .text_center()
                .whitespace_normal()
                .text_size(px(15.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(ob.text_primary())
                .child(if filtered_out {
                    tr_str(lang, "当前筛选下暂无动态", "No posts match this filter")
                } else {
                    tr_str(lang, "暂无需处理的动态", "All caught up")
                }),
        )
        .child(
            div()
                .w_full()
                .min_w(px(0.0))
                .max_w(px(400.0))
                .whitespace_normal()
                .text_center()
                .text_size(px(12.5))
                .line_height(px(19.5))
                .text_color(ob.text_muted())
                .child(if filtered_out {
                    tr_str(
                        lang,
                        "切换回「全部」查看全部主动提醒与精选动态。",
                        "Switch back to All to view every proactive update.",
                    )
                } else {
                    tr_str(
                        lang,
                        "只有检测到真实的截止日、工作流阻塞、待审批项、连接器异常或高价值追踪更新时，这里才会推送——绝不为了凑数编造空泛建议。",
                        "Updates appear only when grounded in real deadlines, workflow blockers, approvals, connector alerts, or tracked topics — never filler tips.",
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
                                        tr_str(lang, "正在扫描…", "Scanning…")
                                    } else {
                                        tr_str(lang, "立即扫描动态", "Scan for updates")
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
                    .child(
                        div()
                            .id("editorial-empty-connectors")
                            .cursor_pointer()
                            .px(px(12.0))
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
                                    this.open_editorial_link(
                                        "fabushi://settings/connectors".to_string(),
                                        cx,
                                    );
                                }),
                            )
                            .child(tr_str(lang, "管理连接器", "Connectors")),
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
                                "或按追踪方向立即检索",
                                "Or scan a tracked domain right now",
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
    use fabushi_harness::feed::{FeedIconKind, FeedSeverity};

    fn sample_post(id: &str) -> EditorialPostItem {
        EditorialPostItem {
            id: id.to_string(),
            title: "Sample".to_string(),
            body: "Body".to_string(),
            icon: String::new(),
            category: "ops".to_string(),
            why_shown: "Grounded".to_string(),
            signal_kind: FeedSignalKind::DigestBriefing,
            severity: FeedSeverity::Normal,
            icon_kind: FeedIconKind::SparkleInsight,
            attachment_cards: Vec::new(),
            source_origin: None,
            dismissed: false,
            target_chat_hint: None,
            source_links: Vec::new(),
            preview_cards: Vec::new(),
            action_kind: EditorialActionKind::Discuss,
            action_label: "讨论".to_string(),
            action_prompt: None,
            deadline_at_ms: None,
            is_read: false,
            is_liked: false,
            is_bookmarked: false,
            is_reposted: false,
            like_count: 0,
            reply_count: 0,
            repost_count: 0,
            author_bot_id: None,
            author_agent_id: None,
            author_name: "Fabushi".to_string(),
            author_handle: None,
            author_avatar_shape: None,
            author_avatar_color: None,
            author_avatar_url: None,
            is_user_created: false,
            manual_rank: None,
            created_at_ms: 1_765_000_000_000,
            usefulness_score: 50.0,
            is_recent_bucket: true,
        }
    }

    fn sample_editorial_post(id: &str) -> EditorialPostItem {
        EditorialPostItem {
            id: id.to_string(),
            title: "Rust 1.90 发布要点".to_string(),
            body: "编译器增量构建提速并优化诊断信息。".to_string(),
            icon: "🦀".to_string(),
            category: "engineering".to_string(),
            why_shown: String::new(),
            signal_kind: FeedSignalKind::DigestBriefing,
            severity: FeedSeverity::Normal,
            icon_kind: FeedIconKind::SparkleInsight,
            attachment_cards: Vec::new(),
            source_origin: None,
            dismissed: false,
            target_chat_hint: None,
            source_links: Vec::new(),
            preview_cards: Vec::new(),
            action_kind: EditorialActionKind::Discuss,
            action_label: "讨论".to_string(),
            action_prompt: None,
            deadline_at_ms: None,
            is_read: false,
            is_liked: false,
            is_bookmarked: false,
            is_reposted: false,
            like_count: 0,
            reply_count: 0,
            repost_count: 0,
            author_bot_id: None,
            author_agent_id: None,
            author_name: "Fabushi".to_string(),
            author_handle: None,
            author_avatar_shape: None,
            author_avatar_color: None,
            author_avatar_url: None,
            is_user_created: false,
            manual_rank: None,
            created_at_ms: 1_765_000_000_000,
            usefulness_score: 0.85,
            is_recent_bucket: true,
        }
    }

    #[std::prelude::v1::test]
    fn parses_inline_markdown_http_and_fabushi_deep_links_safely() {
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
                label: "bad internal".to_string(),
                url: "fabushi://evil/exec".to_string(),
                domain: String::new(),
            },
            EditorialSourceLink {
                label: "Oracle Limits".to_string(),
                url: "https://site2us.com/oracle-free".to_string(),
                domain: "site2us.com".to_string(),
            },
        ];
        let parsed = parse_editorial_body_links(
            "GitHub 文档写明，[最新公告](https://example.com/news)确认额度变更。\n可在[模型设置](fabushi://settings/providers)查看。",
            &links,
        );
        assert_eq!(
            parsed.plain_text,
            "GitHub 文档写明，最新公告确认额度变更。\n可在模型设置查看。"
        );
        assert_eq!(parsed.inline_links.len(), 3);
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
        assert_eq!(
            &parsed.plain_text[parsed.inline_links[2].0.clone()],
            "模型设置"
        );
        assert_eq!(parsed.inline_links[2].1, "fabushi://settings/providers");

        // Paragraph splitting preserves `\n` and translates byte offsets per paragraph cleanly.
        let paras = split_body_paragraphs(&parsed);
        assert_eq!(paras.len(), 2);
        assert_eq!(paras[0].1.len(), 2);
        assert_eq!(paras[1].1.len(), 1);
        assert_eq!(&paras[1].0[paras[1].1[0].0.clone()], "模型设置");

        // Unsafe javascript: and unallowlisted fabushi://evil rejected; unmatched safe URL stays in extra_links.
        assert_eq!(parsed.extra_links.len(), 1);
        assert_eq!(parsed.extra_links[0].url, "https://site2us.com/oracle-free");
    }

    #[std::prelude::v1::test]
    fn filters_deadlines_actionable_and_excludes_dismissed_posts() {
        let mut p_deadline = sample_post("p1");
        p_deadline.signal_kind = FeedSignalKind::Deadline;
        p_deadline.deadline_at_ms = Some(1_765_086_400_000);

        let mut p_dismissed = sample_post("p2");
        p_dismissed.dismissed = true;
        p_dismissed.deadline_at_ms = Some(1_765_086_400_000);

        let mut p_alert = sample_post("p3");
        p_alert.signal_kind = FeedSignalKind::WorkflowAlert;
        p_alert.action_kind = EditorialActionKind::StartNow;

        let posts = vec![p_deadline, p_dismissed, p_alert];
        assert_eq!(
            filtered_editorial_posts(&posts, EditorialFeedFilter::All).len(),
            2
        );
        let dl = filtered_editorial_posts(&posts, EditorialFeedFilter::Deadlines);
        assert_eq!(dl.len(), 1);
        assert_eq!(dl[0].id, "p1");

        let act = filtered_editorial_posts(&posts, EditorialFeedFilter::Actionable);
        assert_eq!(act.len(), 1);
        assert_eq!(act[0].id, "p3");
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

    #[std::prelude::v1::test]
    fn formats_compact_tweet_counts_cleanly() {
        assert_eq!(format_compact_tweet_count(0), None);
        assert_eq!(format_compact_tweet_count(1), Some("1".to_string()));
        assert_eq!(format_compact_tweet_count(999), Some("999".to_string()));
        assert_eq!(format_compact_tweet_count(1_000), Some("1K".to_string()));
        assert_eq!(format_compact_tweet_count(1_540), Some("1.5K".to_string()));
        assert_eq!(
            format_compact_tweet_count(2_000_000),
            Some("2M".to_string())
        );
    }

    #[std::prelude::v1::test]
    fn resolves_live_bot_profile_on_rename_and_legacy_fallback() {
        let bots = vec![
            EditorialBotProfile {
                bot_user_id: fabushi_agent::fabushi_bot::OFFICIAL_DEFAULT_BOT_USER_ID,
                agent_id: "fabushi-ai-bot".to_string(),
                display_name: "法布施主助手".to_string(),
                handle: "fabushi_bot".to_string(),
                avatar_shape: "plush:nexo".to_string(),
                avatar_color: "#3f7ee8".to_string(),
                avatar_url: None,
                companion_chat_id: Some(9001),
            },
            EditorialBotProfile {
                bot_user_id: 880_002,
                agent_id: "writer-bot".to_string(),
                display_name: "改写小秘书（已改名）".to_string(),
                handle: "writer_bot".to_string(),
                avatar_shape: "plush:vita".to_string(),
                avatar_color: "#26c473".to_string(),
                avatar_url: None,
                companion_chat_id: Some(9002),
            },
        ];

        // 1. Live Bot match by author_bot_id supersedes stale persisted name/avatar after rename.
        let mut renamed_post = sample_editorial_post("p1");
        renamed_post.author_bot_id = Some(880_002);
        renamed_post.author_name = "旧名字".to_string();
        renamed_post.author_avatar_shape = Some("blob".to_string());
        let resolved_live = resolve_editorial_post_author(&renamed_post, &bots, None, None, true);
        assert!(resolved_live.is_bot);
        assert_eq!(resolved_live.bot_user_id, Some(880_002));
        assert_eq!(resolved_live.display_name, "改写小秘书（已改名）");
        assert_eq!(resolved_live.handle.as_deref(), Some("writer_bot"));
        assert_eq!(resolved_live.avatar_shape.as_deref(), Some("plush:vita"));
        assert_eq!(resolved_live.avatar_color.as_deref(), Some("#26c473"));

        // 2. Unattributed legacy post maps cleanly to primary official Bot (never a generic bubble).
        let legacy_post = sample_editorial_post("p-legacy");
        let resolved_legacy = resolve_editorial_post_author(&legacy_post, &bots, None, None, true);
        assert!(resolved_legacy.is_bot);
        assert_eq!(
            resolved_legacy.bot_user_id,
            Some(fabushi_agent::fabushi_bot::OFFICIAL_DEFAULT_BOT_USER_ID)
        );
        assert_eq!(resolved_legacy.display_name, "法布施主助手");
        assert_eq!(resolved_legacy.avatar_shape.as_deref(), Some("plush:nexo"));

        // 3. Manual user-created post resolves to logged-in human actor without BOT pill.
        let mut user_post = sample_editorial_post("p-user");
        user_post.is_user_created = true;
        user_post.author_name = "You".to_string();
        let resolved_user = resolve_editorial_post_author(
            &user_post,
            &bots,
            Some("Alice"),
            Some("@alice"),
            true,
        );
        assert!(!resolved_user.is_bot);
        assert_eq!(resolved_user.bot_user_id, None);
        assert_eq!(resolved_user.display_name, "Alice");
        assert_eq!(resolved_user.handle.as_deref(), Some("alice"));

        // 4. Cold-start fallback with empty bot list still returns a deterministic Fabushi Bot.
        let resolved_cold = resolve_editorial_post_author(&legacy_post, &[], None, None, true);
        assert!(resolved_cold.is_bot);
        assert_eq!(resolved_cold.display_name, "Fabushi");
        assert_eq!(resolved_cold.handle.as_deref(), Some("fabushi_ai_bot"));
        assert_eq!(resolved_cold.avatar_seed, "fabushi-ai-bot");
    }

    #[std::prelude::v1::test]
    fn filters_bookmarked_posts_cleanly() {
        let p1 = sample_editorial_post("p1");
        let mut p2 = sample_editorial_post("p2");
        p2.is_bookmarked = true;
        let posts = vec![p1, p2];

        let saved = filtered_editorial_posts(&posts, EditorialFeedFilter::Bookmarked);
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].id, "p2");
    }

    #[std::prelude::v1::test]
    fn resolves_editorial_avatar_urls_safely() {
        assert_eq!(
            resolve_editorial_avatar_url("https://cdn.example.com/bot.png", None).as_deref(),
            Some("https://cdn.example.com/bot.png")
        );
        assert_eq!(
            resolve_editorial_avatar_url(
                "/api/v1/files/bot_avatar_1.png",
                Some("https://api.fabushi.com/")
            )
            .as_deref(),
            Some("https://api.fabushi.com/api/v1/files/bot_avatar_1.png")
        );
        assert_eq!(
            resolve_editorial_avatar_url(
                "/api/v1/files/../secret.png",
                Some("https://api.fabushi.com")
            ),
            None
        );
        assert_eq!(
            resolve_editorial_avatar_url("/api/v1/files/bot.png", None),
            None
        );
        assert_eq!(
            resolve_editorial_avatar_url("javascript:alert(1)", Some("https://api.fabushi.com")),
            None
        );
        assert_eq!(
            resolve_editorial_avatar_url("/other/path.png", Some("https://api.fabushi.com")),
            None
        );
    }
}
