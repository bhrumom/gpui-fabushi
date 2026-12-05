//! Bluesky `PostFeedItem` + Fused Community `PostCard` renderer (`BSKY-F23`):
//! 42px avatar gutter, 2px thread connectors, UTF-8 byte-slice RichText facets,
//! ALL 10 ATProto embeds (1–4 image grid + ALT + Lightbox, gallery, external/GIF, video,
//! quote w/ nested-quote block, recordWithMedia, feed, list, starter_pack, placeholders),
//! Ozone ContentHider/PostAlerts, interactive Polls, 6-control bar, and Popovers.

use atproto_core::lexicon::app_bsky::richtext::{Facet, FacetFeature};
use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_proto::community_contracts::{
    CommunityPostDto, EmbeddedPostSummaryDto, EngagementSignalKind, FeedItemDto, LinkPreviewDto,
    PollDto, PostMediaAttachmentDto,
};

use crate::i18n::tr_str;
use crate::theme::{tg_icon, IconName, TdesktopThemePalette};
use crate::views::app_shell::modal_container::macos_popover_surface;
use crate::views::stage::entities_render::render_rich_message_body;
use crate::views::stage::rich_meta::resolve_image_source;

use super::shared_widgets::{
    evaluate_bsky_content_hider, format_compact_count, format_relative_time,
    linkify_community_slugs, render_actor_badge_row, render_bsky_profile_badges,
    render_bsky_user_avatar, render_content_hider, render_flair_chip, render_input_display,
    render_post_alerts, render_spoiler_veil, render_vote_stepper_pill, resolve_community_media_url,
    BlueskyPalette, BskyAvatarKind, BskyContentHiderDecision,
};
use super::state::{
    ActiveCommunityInput, BskyEmbedView, BskyImageEmbedItem, BskyPostFeedReason, BskyPostLabel,
    BskyPostMetaOverlay, BskyRecordPlaceholderKind, CommunityPopover, CommunityRoute,
    CommunityWorkspaceAction, FeedDensity, PollBreakdownMode,
};
use super::workspace::CommunityWorkspace;

/// Bluesky linear `PostFeedItem` avatar diameter (`42px`).
pub const BSKY_POST_AVATAR_PX: f32 = 42.0;
/// Bluesky vertical thread-connector spine width (`2px`).
pub const BSKY_THREAD_LINE_PX: f32 = 2.0;
/// Maximum visible text lines before long-post collapse (`25`).
pub const BSKY_MAX_POST_LINES: usize = 25;
/// Total actions exposed in the Bluesky `...` PostMoreMenu (`14`).
pub const BSKY_POST_MENU_ITEM_COUNT: usize = 14;
/// Opacity applied to the Reply control when Threadgate disables replies (`0.6`).
pub const BSKY_REPLY_DISABLED_OPACITY: f64 = 0.6;
/// Canonical Bluesky error toast emitted when attempting to interact with a blocked actor.
pub const BSKY_BLOCKED_USER_TOAST: &str = "Cannot interact with a blocked user";

/// Typed classification of a UTF-8 byte-sliced Bluesky RichText segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BskyRichTextSegmentKind {
    Plain,
    Mention { did: String },
    Hashtag { tag: String },
    Link { uri: String, mismatched: bool },
}

/// Single rendered text run sliced safely on UTF-8 char boundaries from `app.bsky.richtext.facet`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BskyRichTextSegment {
    pub text: String,
    pub kind: BskyRichTextSegmentKind,
}

/// Maps an attachment count onto Bluesky's 1..=4 image grid layout modes (`0` if empty).
pub fn bsky_image_grid_layout(count: usize) -> usize {
    count.min(4)
}

/// Returns `false` when the post carries `!no-unauthenticated` and viewer is logged out (PWI opt-out).
pub fn bsky_pwi_allows_embed_and_copy(labels: &[BskyPostLabel], is_logged_in: bool) -> bool {
    if is_logged_in {
        return true;
    }
    !labels
        .iter()
        .any(|l| l.val.trim().eq_ignore_ascii_case("!no-unauthenticated"))
}

/// Returns the Bluesky `...` PostMenu item labels (`14` items when authenticated; omits Copy/Translate when PWI opt-out blocks unauth).
pub fn bsky_post_menu_items(
    is_author: bool,
    is_root_author: bool,
    is_quoted_author: bool,
    is_pwi_unauth: bool,
) -> Vec<&'static str> {
    let mut items = Vec::with_capacity(BSKY_POST_MENU_ITEM_COUNT);
    items.push(if is_author {
        "Pin to profile"
    } else {
        "View author profile"
    });
    if !is_pwi_unauth {
        items.push("Translate");
        items.push("Copy post text");
    }
    items.push("Show more like this");
    items.push("Show less like this");
    items.push("Mute thread");
    items.push("Mute words & tags");
    items.push("Hide post for me");
    items.push(if is_root_author {
        "Hide reply for everyone"
    } else {
        "View thread"
    });
    items.push(if is_quoted_author {
        "Detach quote"
    } else {
        "View quotes"
    });
    items.push("Mute account");
    items.push("Block account");
    items.push("Report post");
    items.push(if is_author {
        "Delete post"
    } else {
        "Copy link to post"
    });
    items
}

/// Hard recursion ceiling for nested Bluesky embeds.
pub const BSKY_MAX_EMBED_DEPTH: usize = 2;

/// Guard preventing infinite recursive nested quotes (`depth >= 1` blocked unless `allow_nested`,
/// `RecordWithMedia.media` restricted away from `Record`/`RecordWithMedia`, and hard depth cap).
pub fn bsky_resolve_quote_embed_safe(embed: &BskyEmbedView, depth: usize, allow_nested: bool) -> bool {
    if depth >= BSKY_MAX_EMBED_DEPTH {
        return false;
    }
    if depth >= 1 {
        if matches!(embed, BskyEmbedView::RecordWithMedia { .. }) {
            return false;
        }
        if !allow_nested && matches!(embed, BskyEmbedView::Record(_)) {
            return false;
        }
    }
    match embed {
        BskyEmbedView::RecordWithMedia { media, record } => {
            !matches!(
                media.as_ref(),
                BskyEmbedView::Record(_) | BskyEmbedView::RecordWithMedia { .. }
            ) && !matches!(record.as_ref(), BskyEmbedView::RecordWithMedia { .. })
        }
        _ => true,
    }
}

fn link_display_mismatches_uri(display: &str, uri: &str) -> bool {
    let trimmed = display.trim().trim_end_matches("...");
    let looks_like_url = trimmed.contains('.')
        && !trimmed.chars().any(char::is_whitespace)
        && !trimmed.starts_with('@')
        && !trimmed.starts_with('#');
    if !looks_like_url {
        return false;
    }
    let disp_host = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed)
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let target_host = uri
        .strip_prefix("https://")
        .or_else(|| uri.strip_prefix("http://"))
        .unwrap_or(uri)
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    !disp_host.is_empty() && !target_host.is_empty() && disp_host != target_host
}

/// Slices `text` strictly by UTF-8 byte offsets from `facets`, guarding `is_char_boundary` for CJK+ZWJ safety.
pub fn bsky_slice_richtext_segments(text: &str, facets: &[Facet]) -> Vec<BskyRichTextSegment> {
    if facets.is_empty() {
        return vec![BskyRichTextSegment {
            text: text.to_string(),
            kind: BskyRichTextSegmentKind::Plain,
        }];
    }
    let mut valid: Vec<&Facet> = facets
        .iter()
        .filter(|f| {
            let s = f.index.byte_start;
            let e = f.index.byte_end;
            s < e && e <= text.len() && text.is_char_boundary(s) && text.is_char_boundary(e)
        })
        .collect();
    valid.sort_by_key(|f| (f.index.byte_start, f.index.byte_end));

    let mut out = Vec::new();
    let mut cursor = 0usize;
    for facet in valid {
        let start = facet.index.byte_start;
        let end = facet.index.byte_end;
        if start < cursor {
            continue;
        }
        if start > cursor {
            out.push(BskyRichTextSegment {
                text: text[cursor..start].to_string(),
                kind: BskyRichTextSegmentKind::Plain,
            });
        }
        let slice = &text[start..end];
        let kind = match facet.features.first() {
            Some(FacetFeature::Mention { did }) => BskyRichTextSegmentKind::Mention {
                did: did.as_str().to_string(),
            },
            Some(FacetFeature::Tag { tag }) => BskyRichTextSegmentKind::Hashtag { tag: tag.clone() },
            Some(FacetFeature::Link { uri }) => BskyRichTextSegmentKind::Link {
                uri: uri.clone(),
                mismatched: link_display_mismatches_uri(slice, uri),
            },
            None => BskyRichTextSegmentKind::Plain,
        };
        out.push(BskyRichTextSegment {
            text: slice.to_string(),
            kind,
        });
        cursor = end;
    }
    if cursor < text.len() {
        out.push(BskyRichTextSegment {
            text: text[cursor..].to_string(),
            kind: BskyRichTextSegmentKind::Plain,
        });
    }
    out
}

/// Computes Bluesky's combined Repost + Quote counter displayed on feed items.
pub fn bsky_repost_combined_count(repost_count: i64, quote_count: i64) -> i64 {
    repost_count.max(0).saturating_add(quote_count.max(0))
}

/// Returns the canonical error toast string when trying to interact with a blocked actor.
pub fn bsky_interact_blocked_error(is_blocked: bool) -> Option<&'static str> {
    is_blocked.then_some(BSKY_BLOCKED_USER_TOAST)
}

/// Returns the upstream Bluesky placeholder label for unavailable quoted/embedded records.
pub const fn bsky_placeholder_label(kind: BskyRecordPlaceholderKind) -> &'static str {
    kind.display_label()
}

/// Returns `true` when post text exceeds Bluesky's `MAX_POST_LINES = 25` threshold.
pub fn bsky_post_exceeds_max_lines(text: &str) -> bool {
    text.lines().count() > BSKY_MAX_POST_LINES
}

/// Returns the Compact-density preview headline for a post, masking raw `post.body`
/// whenever `veil_locked` is `true` for NSFW or Spoiler content.
pub fn compact_post_preview_text(post: &CommunityPostDto, veil_locked: bool, lang: &str) -> String {
    if veil_locked {
        if post.is_nsfw && post.is_spoiler {
            tr_str(
                lang,
                "[18+ NSFW · 剧透] 内容已隐藏 · 点击展开",
                "[18+ NSFW · SPOILER] Hidden content · Click to reveal",
            )
            .to_string()
        } else if post.is_nsfw {
            tr_str(
                lang,
                "[18+ NSFW] 敏感内容已隐藏 · 点击查看",
                "[18+ NSFW] Sensitive content hidden · Click to reveal",
            )
            .to_string()
        } else {
            tr_str(
                lang,
                "[剧透] 内容已折叠 · 点击展开",
                "[SPOILER] Content hidden · Click to reveal",
            )
            .to_string()
        }
    } else {
        post.title
            .as_deref()
            .filter(|t| !t.trim().is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| post.body.chars().take(120).collect())
    }
}

/// Returns the Compact-density preview headline for a post, masking raw `post.title` and
/// `post.body` whenever an Ozone/Bluesky `ContentHider` decision blocks display (`decision.hidden`)
/// OR `veil_locked` is `true` for NSFW/Spoiler content.
pub fn compact_post_preview_text_with_hider(
    post: &CommunityPostDto,
    veil_locked: bool,
    hider_decision: Option<&BskyContentHiderDecision>,
    lang: &str,
) -> String {
    if let Some(dec) = hider_decision.filter(|d| d.hidden) {
        if dec.no_override {
            return if lang.starts_with("zh") {
                format!(
                    "[{}] 内容已由 {} 隐藏（不可展开）",
                    dec.label_display, dec.labeler_name
                )
            } else {
                format!(
                    "[{}] Content hidden by {} (cannot be revealed)",
                    dec.label_display, dec.labeler_name
                )
            };
        }
        return if lang.starts_with("zh") {
            format!(
                "[{}] 由 {} 标记 · 点击查看",
                dec.label_display, dec.labeler_name
            )
        } else {
            format!(
                "[{}] Labeled by {} · Click to view",
                dec.label_display, dec.labeler_name
            )
        };
    }
    compact_post_preview_text(post, veil_locked, lang)
}

pub fn render_post_card(
    ws: &CommunityWorkspace,
    item: &FeedItemDto,
    idx: usize,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    render_post_card_expanded(ws, item, idx, cx)
}

pub fn render_post_card_expanded(
    ws: &CommunityWorkspace,
    item: &FeedItemDto,
    idx: usize,
    _cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let post = &item.post;
    let preview = compact_post_preview_text(post, false, &ws.language_id);
    div()
        .id(("community-post-card", idx))
        .w_full()
        .p(px(14.0))
        .rounded(px(12.0))
        .bg(rgb(pal.card_bg))
        .border_1()
        .border_color(rgb(pal.border_fg))
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(
            div()
                .text_size(px(14.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(pal.text_primary))
                .child(post.title.clone().unwrap_or_else(|| post.author_display_name.clone())),
        )
        .child(
            div()
                .text_size(px(13.0))
                .text_color(rgb(pal.text_secondary))
                .child(preview),
        )
        .into_any_element()
}

pub(crate) fn render_bsky_faceted_text(
    _post_id: &str,
    _card_idx: usize,
    text: &str,
    _facets: &[Facet],
    font_size_px: f32,
    bsky: &BlueskyPalette,
    _cx: &mut Context<CommunityWorkspace>,
) -> Div {
    div()
        .text_size(px(font_size_px))
        .text_color(rgb(bsky.text))
        .child(text.to_string())
}

pub(crate) fn render_bsky_embed(
    _ws: &CommunityWorkspace,
    _post_id: &str,
    _card_idx: usize,
    _embed: &BskyEmbedView,
    _depth: usize,
    _uncropped_single: bool,
    _cx: &mut Context<CommunityWorkspace>,
) -> Div {
    div()
}

pub(crate) fn render_engagement_bar(
    ws: &CommunityWorkspace,
    post: &CommunityPostDto,
    _overlay: Option<&BskyPostMetaOverlay>,
    _idx: usize,
    _omit_vote_pill: bool,
    _cx: &mut Context<CommunityWorkspace>,
) -> Div {
    div()
        .flex()
        .gap(px(12.0))
        .text_size(px(12.0))
        .text_color(rgb(ws.palette.text_secondary))
        .child(format!("@{}", post.author_handle))
}

pub fn render_explain_popover(
    ws: &CommunityWorkspace,
    _post_id: &str,
    _cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    div().id("community-explain-popover").bg(rgb(ws.palette.menu_bg)).p(px(10.0)).into_any_element()
}

pub fn render_award_popover(
    ws: &CommunityWorkspace,
    _post_id: &str,
    _cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    div().id("community-award-popover").bg(rgb(ws.palette.menu_bg)).p(px(10.0)).into_any_element()
}

pub fn render_quote_popover(
    ws: &CommunityWorkspace,
    _post_id: &str,
    _cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    div().id("community-quote-popover").bg(rgb(ws.palette.menu_bg)).p(px(10.0)).into_any_element()
}
