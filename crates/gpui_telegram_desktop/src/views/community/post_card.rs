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

/// Renders a single feed post card respecting the active `FeedDensity` (`Card | Compact | Classic`).
pub fn render_post_card(
    ws: &CommunityWorkspace,
    item: &FeedItemDto,
    idx: usize,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    render_post_card_inner(ws, item, idx, false, cx)
}

/// Renders a post in expanded full-detail mode (always full Markdown body, media gallery,
/// interactive poll, embeds, and engagement bar regardless of feed density).
pub fn render_post_card_expanded(
    ws: &CommunityWorkspace,
    item: &FeedItemDto,
    idx: usize,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    render_post_card_inner(ws, item, idx, true, cx)
}

fn render_post_card_inner(
    ws: &CommunityWorkspace,
    item: &FeedItemDto,
    idx: usize,
    force_expanded: bool,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let bsky = ws.bsky_palette();
    let lang = ws.language_id.as_str();
    let post = &item.post;
    let pid = post.post_id.clone();
    let overlay = ws.state.bsky_post_overlay(&pid);
    let density = if force_expanded {
        FeedDensity::Card
    } else {
        ws.state.density
    };
    let veil_locked = (post.is_nsfw || post.is_spoiler)
        && !ws.state.revealed_post_veils.contains(&post.post_id);
    let hider_decision = overlay.and_then(|o| {
        evaluate_bsky_content_hider(
            &o.labels,
            &ws.state.bsky_label_prefs,
            ws.state.is_bsky_hider_revealed(&pid),
        )
    });
    let hider_blocks_body = hider_decision.as_ref().is_some_and(|d| d.hidden);

    if density == FeedDensity::Compact {
        return render_compact_post_row(ws, item, idx, veil_locked, hider_decision.as_ref(), cx);
    }

    let show_explain = item.explanation.is_some() && ws.state.algo_prefs.show_explanations;
    let is_thread_child = overlay.is_some_and(|o| o.is_thread_child);
    let is_thread_parent = overlay.is_some_and(|o| o.is_thread_parent);
    let feed_reason = overlay.and_then(|o| o.reason.clone()).or_else(|| {
        post.is_pinned.then_some(BskyPostFeedReason::Pinned)
    });
    let author_handle_avi = post.author_handle.clone();
    let thread_line_hex = bsky.thread_line_color();

    let header = render_post_header(ws, post, overlay, idx, show_explain, cx);
    let body_section = if let Some(ref dec) = hider_decision {
        let hider_el = render_content_hider(&pid, dec, &bsky, lang, cx);
        if hider_blocks_body {
            hider_el.into_any_element()
        } else {
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(hider_el)
                .child(render_post_body_and_attachments(ws, post, overlay, idx, force_expanded, cx))
                .into_any_element()
        }
    } else if veil_locked {
        let reveal_id = pid.clone();
        render_spoiler_veil(
            SharedString::from(format!("post-veil-{pid}-{idx}")),
            post.is_nsfw,
            &pal,
            lang,
            cx,
            move |this, cx| {
                this.state.card_child_click_consumed = true;
                this.state.revealed_post_veils.insert(reveal_id.clone());
                cx.notify();
            },
        )
        .into_any_element()
    } else {
        render_post_body_and_attachments(ws, post, overlay, idx, force_expanded, cx)
    };
    let footer = render_engagement_bar(ws, post, overlay, idx, density == FeedDensity::Classic, cx);

    let card_id = SharedString::from(format!("post-card-{pid}-{idx}"));
    let open_pid = pid.clone();
    let row_hover = rgb(bsky.bg_contrast_25);

    let avatar_gutter = div()
        .w(px(BSKY_POST_AVATAR_PX + 12.0))
        .flex_shrink_0()
        .flex()
        .flex_col()
        .items_center()
        .when(is_thread_child, |g| {
            g.child(
                div()
                    .w(px(BSKY_THREAD_LINE_PX))
                    .h(px(10.0))
                    .mb(px(2.0))
                    .bg(rgb(thread_line_hex)),
            )
        })
        .child(
            div()
                .id(SharedString::from(format!("post-avatar-{pid}-{idx}")))
                .cursor_pointer()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.state.card_child_click_consumed = true;
                        this.open_actor_profile(author_handle_avi.clone(), cx);
                    }),
                )
                .child(render_bsky_user_avatar(
                    &post.author_actor_id,
                    &post.author_display_name,
                    post.author_kind,
                    BskyAvatarKind::User,
                    post.author_avatar_media_id.as_deref(),
                    &post.author_avatar_shape,
                    &post.author_avatar_color,
                    BSKY_POST_AVATAR_PX,
                    false,
                    hider_blocks_body,
                    &ws.media_base_url,
                    &bsky,
                    &pal,
                )),
        )
        .when(is_thread_parent, |g| {
            g.child(
                div()
                    .flex_1()
                    .w(px(BSKY_THREAD_LINE_PX))
                    .min_h(px(16.0))
                    .mt(px(4.0))
                    .bg(rgb(thread_line_hex)),
            )
        });

    let inner = div()
        .flex_1()
        .min_w(px(0.0))
        .flex()
        .flex_col()
        .gap(px(5.0))
        .child(header)
        .when_some(overlay.and_then(|o| o.reply_parent_handle.as_deref()), |col, parent_h| {
            col.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .text_size(bsky.fs(12.0))
                    .text_color(rgb(bsky.text_contrast_medium))
                    .child(tg_icon(IconName::Reply, 11.5, bsky.text_contrast_low))
                    .child(format!("{} @{parent_h}", tr_str(lang, "回复给", "Reply to"))),
            )
        })
        .when_some(overlay.filter(|o| !o.labels.is_empty() || o.is_hidden_reply), |col, o| {
            col.child(render_post_alerts(&o.labels, o.is_hidden_reply, &bsky, lang))
        })
        .child(body_section)
        .child(footer);

    div()
        .id(card_id)
        .w_full()
        .px(px(12.0))
        .pt(px(10.0))
        .pb(px(8.0))
        .bg(rgb(bsky.bg))
        .border_b_1()
        .border_color(rgb(bsky.border_contrast_low))
        .hover(move |s| s.bg(row_hover))
        .flex()
        .flex_col()
        .gap(px(4.0))
        .when_some(feed_reason, |row, reason| {
            let (icon, text) = match reason {
                BskyPostFeedReason::Pinned => (
                    IconName::Pin,
                    tr_str(lang, "置顶帖子", "Pinned").to_string(),
                ),
                BskyPostFeedReason::RepostedBy { display_name, handle, .. } => (
                    IconName::Repost,
                    format!(
                        "{} {} (@{handle})",
                        tr_str(lang, "转发自", "Reposted by"),
                        display_name
                    ),
                ),
            };
            row.child(
                div()
                    .pl(px(36.0))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .text_size(bsky.fs(12.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(bsky.text_contrast_medium))
                    .child(tg_icon(icon, 13.0, bsky.text_contrast_medium))
                    .child(text),
            )
        })
        .child(
            div()
                .w_full()
                .flex()
                .gap(px(8.0))
                .when(density == FeedDensity::Classic, |row| {
                    let vote_pid = pid.clone();
                    row.child(
                        div()
                            .flex_shrink_0()
                            .pt(px(2.0))
                            .child(render_vote_stepper_pill(
                                format!("classic-vote-{pid}-{idx}"),
                                post.score,
                                post.viewer_vote,
                                &pal,
                                cx,
                                move |this, dir, cx| {
                                    this.state.card_child_click_consumed = true;
                                    this.vote_post(vote_pid.clone(), dir, cx);
                                },
                            )),
                    )
                })
                .child(avatar_gutter)
                .child(inner),
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _, _| {
                this.state.card_child_click_consumed = false;
            }),
        )
        .on_click(cx.listener(move |this, _, _, cx| {
            if std::mem::take(&mut this.state.card_child_click_consumed) {
                return;
            }
            if matches!(&this.state.route, CommunityRoute::PostDetail(cur) if cur == &open_pid) {
                return;
            }
            this.open_post_detail(open_pid.clone(), cx);
        }))
        .into_any_element()
}

fn render_compact_post_row(
    ws: &CommunityWorkspace,
    item: &FeedItemDto,
    idx: usize,
    veil_locked: bool,
    hider_decision: Option<&BskyContentHiderDecision>,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let bsky = ws.bsky_palette();
    let lang = ws.language_id.as_str();
    let post = &item.post;
    let pid = post.post_id.clone();
    let vote_pid = pid.clone();
    let open_pid = pid.clone();
    let reveal_pid = pid.clone();
    let preview = compact_post_preview_text_with_hider(post, veil_locked, hider_decision, lang);
    let hider_hidden = hider_decision.filter(|d| d.hidden);
    let veil_accent = if post.is_nsfw { pal.danger } else { 0x8B5CF6 };

    div()
        .id(SharedString::from(format!("post-compact-{pid}-{idx}")))
        .cursor_pointer()
        .w_full()
        .px(px(12.0))
        .py(px(9.0))
        .rounded(px(10.0))
        .bg(pal.card_surface_rgba())
        .border_1()
        .border_color(pal.hairline_border_rgba())
        .hover(move |s| s.bg(pal.row_hover_rgba()))
        .flex()
        .items_center()
        .gap(px(10.0))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _, _| {
                this.state.card_child_click_consumed = false;
            }),
        )
        .on_click(cx.listener(move |this, _, _, cx| {
            if std::mem::take(&mut this.state.card_child_click_consumed) {
                return;
            }
            if matches!(&this.state.route, CommunityRoute::PostDetail(cur) if cur == &open_pid) {
                return;
            }
            this.open_post_detail(open_pid.clone(), cx);
        }))
        .child(render_vote_stepper_pill(
            format!("compact-vote-{pid}-{idx}"),
            post.score,
            post.viewer_vote,
            &pal,
            cx,
            move |this, dir, cx| {
                this.state.card_child_click_consumed = true;
                this.vote_post(vote_pid.clone(), dir, cx);
            },
        ))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .flex_col()
                .gap(px(3.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .flex_wrap()
                        .gap(px(6.0))
                        .when_some(post.community_slug.clone(), |row, slug| {
                            row.child(
                                div()
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(pal.accent))
                                    .child(format!("c/{slug}")),
                            )
                        })
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(rgb(pal.text_secondary))
                                .child(format!("@{}", post.author_handle)),
                        )
                        .child(render_actor_badge_row(
                            post.author_kind,
                            post.author_verified_tier,
                            post.author_bot_badge.as_deref(),
                            post.is_mod_distinguished,
                            false,
                            &post.author_avatar_color,
                            &pal,
                            lang,
                        ))
                        .when(post.is_nsfw, |row| {
                            row.child(render_flair_chip("18+ NSFW", Some("#EF4444"), &pal))
                        })
                        .when(post.is_spoiler, |row| {
                            row.child(render_flair_chip(
                                tr_str(lang, "剧透", "SPOILER"),
                                Some("#8B5CF6"),
                                &pal,
                            ))
                        })
                        .child(
                            div()
                                .text_size(px(10.5))
                                .text_color(rgb(pal.text_secondary))
                                .child(format_relative_time(post.created_at_ms, lang)),
                        ),
                )
                .child(if let Some(dec) = hider_hidden {
                    let hider_pid = pid.clone();
                    let hider_lbl_val = dec.label_val.clone();
                    let hider_lbl_src = dec.labeler_name.clone();
                    let hider_no_override = dec.no_override;
                    let hider_accent = if hider_no_override {
                        pal.danger
                    } else {
                        bsky.labeler_purple
                    };
                    div()
                        .id(SharedString::from(format!("post-compact-hider-{pid}-{idx}")))
                        .cursor_pointer()
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded(px(6.0))
                        .bg(TdesktopThemePalette::rgba_with_alpha(hider_accent, 0.12))
                        .border_1()
                        .border_color(TdesktopThemePalette::rgba_with_alpha(hider_accent, 0.30))
                        .hover(move |s| {
                            s.bg(TdesktopThemePalette::rgba_with_alpha(hider_accent, 0.20))
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.state.card_child_click_consumed = true;
                                if hider_no_override {
                                    this.toggle_popover(
                                        CommunityPopover::ModerationDetails {
                                            post_id: hider_pid.clone(),
                                            label_val: hider_lbl_val.clone(),
                                            labeler: hider_lbl_src.clone(),
                                        },
                                        cx,
                                    );
                                } else {
                                    this.state.toggle_bsky_content_hider_reveal(&hider_pid);
                                    cx.notify();
                                }
                            }),
                        )
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(hider_accent))
                        .truncate()
                        .child(preview)
                        .into_any_element()
                } else if veil_locked {
                    div()
                        .id(SharedString::from(format!("post-compact-veil-{pid}-{idx}")))
                        .cursor_pointer()
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded(px(6.0))
                        .bg(TdesktopThemePalette::rgba_with_alpha(veil_accent, 0.12))
                        .border_1()
                        .border_color(TdesktopThemePalette::rgba_with_alpha(veil_accent, 0.30))
                        .hover(move |s| {
                            s.bg(TdesktopThemePalette::rgba_with_alpha(veil_accent, 0.20))
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.state.card_child_click_consumed = true;
                                this.state.revealed_post_veils.insert(reveal_pid.clone());
                                cx.notify();
                            }),
                        )
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(veil_accent))
                        .truncate()
                        .child(preview)
                        .into_any_element()
                } else {
                    div()
                        .truncate()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(pal.text_primary))
                        .child(preview)
                        .into_any_element()
                }),
        )
        .child(
            div()
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap(px(8.0))
                .text_size(px(11.5))
                .text_color(rgb(pal.text_secondary))
                .child(format!("💬 {}", format_compact_count(post.comments_count as i64)))
                .child(format!("♥ {}", format_compact_count(post.likes_count as i64))),
        )
        .into_any_element()
}

fn render_post_header(
    ws: &CommunityWorkspace,
    post: &CommunityPostDto,
    overlay: Option<&BskyPostMetaOverlay>,
    card_idx: usize,
    show_explain: bool,
    cx: &mut Context<CommunityWorkspace>,
) -> Div {
    let pal = ws.palette;
    let bsky = ws.bsky_palette();
    let lang = ws.language_id.as_str();
    let author_handle = post.author_handle.clone();
    let pid = post.post_id.clone();
    let is_verifier = overlay.is_some_and(|o| o.author_is_verifier);
    let has_bot_label = overlay.is_some_and(|o| o.author_has_bot_label);
    let display_handle = if overlay.is_some_and(|o| o.author_is_invalid_handle) {
        "handle.invalid"
    } else {
        post.author_handle.as_str()
    };
    let thread_badge = overlay
        .and_then(|o| o.post_numbering)
        .or_else(|| (post.thread_total > 1).then_some((post.thread_index as usize + 1, post.thread_total as usize)));

    div()
        .w_full()
        .flex()
        .items_start()
        .justify_between()
        .gap(px(6.0))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .flex_wrap()
                        .gap(px(5.0))
                        .child(
                            div()
                                .id(SharedString::from(format!("post-author-{pid}-{card_idx}")))
                                .cursor_pointer()
                                .text_size(bsky.fs(15.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(bsky.text))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.state.card_child_click_consumed = true;
                                        this.open_actor_profile(author_handle.clone(), cx);
                                    }),
                                )
                                .child(post.author_display_name.clone()),
                        )
                        .child(render_bsky_profile_badges(
                            &post.author_actor_id,
                            display_handle,
                            post.author_kind,
                            post.author_verified_tier,
                            is_verifier,
                            has_bot_label,
                            post.author_bot_badge.as_deref(),
                            None,
                            &bsky,
                            lang,
                            cx,
                        ))
                        .child(
                            div()
                                .text_size(bsky.fs(13.1))
                                .text_color(rgb(bsky.text_contrast_medium))
                                .child(format!("@{display_handle}")),
                        )
                        .child(
                            div()
                                .text_size(bsky.fs(13.1))
                                .text_color(rgb(bsky.text_contrast_low))
                                .child(format!("· {}", format_relative_time(post.created_at_ms, lang))),
                        )
                        .when_some(thread_badge, |row, (part_num, total_parts)| {
                            row.child(
                                div()
                                    .px(px(6.0))
                                    .py(px(1.0))
                                    .rounded_full()
                                    .bg(rgb(bsky.primary_50))
                                    .text_size(bsky.fs(11.3))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(bsky.primary_500))
                                    .child(format!("{part_num}/{total_parts}")),
                            )
                        }),
                )
                .when(
                    post.community_slug.is_some()
                        || post.flair.is_some()
                        || post.is_locked
                        || post.is_nsfw
                        || post.is_spoiler,
                    |col| {
                        col.child(
                            div()
                                .flex()
                                .items_center()
                                .flex_wrap()
                                .gap(px(5.0))
                                .when_some(post.community_slug.clone(), |row, slug| {
                                    let nav_slug = slug.clone();
                                    row.child(
                                        div()
                                            .id(SharedString::from(format!(
                                                "post-comm-{pid}-{slug}-{card_idx}"
                                            )))
                                            .cursor_pointer()
                                            .px(px(6.0))
                                            .py(px(1.0))
                                            .rounded_full()
                                            .bg(rgb(bsky.primary_50))
                                            .text_size(bsky.fs(11.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(bsky.primary_500))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.state.card_child_click_consumed = true;
                                                    this.navigate_to(
                                                        CommunityRoute::CommunityPage(nav_slug.clone()),
                                                        cx,
                                                    );
                                                }),
                                            )
                                            .child(format!("c/{slug}")),
                                    )
                                })
                                .when_some(post.flair.as_deref(), |row, fl| {
                                    row.child(render_flair_chip(fl, None, &pal))
                                })
                                .when(post.is_locked, |row| {
                                    row.child(render_flair_chip(tr_str(lang, "已锁定", "Locked"), Some("#F59E0B"), &pal))
                                })
                                .when(post.is_nsfw, |row| {
                                    row.child(render_flair_chip("NSFW", Some("#EF4444"), &pal))
                                })
                                .when(post.is_spoiler, |row| {
                                    row.child(render_flair_chip(tr_str(lang, "剧透", "Spoiler"), Some("#8B5CF6"), &pal))
                                }),
                        )
                    },
                ),
        )
        .when(show_explain, |row| {
            let exp_pid = pid.clone();
            let hbg = rgb(bsky.bg_contrast_50);
            row.child(
                div()
                    .id(SharedString::from(format!("post-why-{pid}-{card_idx}")))
                    .cursor_pointer()
                    .flex_shrink_0()
                    .px(px(7.0))
                    .py(px(2.5))
                    .rounded_full()
                    .bg(rgb(bsky.bg_contrast_25))
                    .hover(move |s| s.bg(hbg))
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .text_size(bsky.fs(11.0))
                    .text_color(rgb(bsky.text_contrast_medium))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.state.card_child_click_consumed = true;
                            this.toggle_popover(CommunityPopover::ExplainPost(exp_pid.clone()), cx);
                        }),
                    )
                    .child(tg_icon(IconName::SparkleAlgo, 11.5, bsky.primary_500))
                    .child(tr_str(lang, "为何推荐?", "Why this?")),
            )
        })
}

/// Renders UTF-8 byte-sliced Bluesky RichText facets (`@mention`, `#hashtag`, URL w/ `LinkWarning`).
pub(crate) fn render_bsky_faceted_text(
    post_id: &str,
    card_idx: usize,
    text: &str,
    facets: &[Facet],
    font_size_px: f32,
    bsky: &BlueskyPalette,
    cx: &mut Context<CommunityWorkspace>,
) -> Div {
    let segs = bsky_slice_richtext_segments(text, facets);
    div()
        .w_full()
        .flex()
        .flex_wrap()
        .items_baseline()
        .text_size(bsky.fs(font_size_px))
        .line_height(bsky.fs(font_size_px * 1.35))
        .children(segs.into_iter().enumerate().map(|(si, seg)| match seg.kind {
            BskyRichTextSegmentKind::Plain => div()
                .text_color(rgb(bsky.text))
                .child(seg.text)
                .into_any_element(),
            BskyRichTextSegmentKind::Mention { did } => {
                let handle = seg.text.trim_start_matches('@').to_string();
                let target = if handle.is_empty() { did } else { handle };
                div()
                    .id(SharedString::from(format!("bsky-facet-m-{post_id}-{card_idx}-{si}")))
                    .cursor_pointer()
                    .text_color(rgb(bsky.text_link))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.state.card_child_click_consumed = true;
                            this.open_actor_profile(target.clone(), cx);
                        }),
                    )
                    .child(seg.text)
                    .into_any_element()
            }
            BskyRichTextSegmentKind::Hashtag { tag } => div()
                .id(SharedString::from(format!("bsky-facet-t-{post_id}-{card_idx}-{si}")))
                .cursor_pointer()
                .text_color(rgb(bsky.text_link))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.state.card_child_click_consumed = true;
                        this.navigate_to(CommunityRoute::Hashtag(tag.clone()), cx);
                    }),
                )
                .child(seg.text)
                .into_any_element(),
            BskyRichTextSegmentKind::Link { uri, mismatched } => {
                let disp = seg.text.clone();
                div()
                    .id(SharedString::from(format!("bsky-facet-l-{post_id}-{card_idx}-{si}")))
                    .cursor_pointer()
                    .text_color(rgb(bsky.text_link))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.state.card_child_click_consumed = true;
                            if mismatched {
                                this.toggle_popover(
                                    CommunityPopover::LinkWarning {
                                        url: uri.clone(),
                                        display_text: disp.clone(),
                                    },
                                    cx,
                                );
                            } else {
                                this.emit_action(
                                    CommunityWorkspaceAction::OpenExternalUrl(uri.clone()),
                                    cx,
                                );
                            }
                        }),
                    )
                    .child(seg.text)
                    .into_any_element()
            }
        }))
}

fn render_post_body_and_attachments(
    ws: &CommunityWorkspace,
    post: &CommunityPostDto,
    overlay: Option<&BskyPostMetaOverlay>,
    idx: usize,
    force_expanded: bool,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let bsky = ws.bsky_palette();
    let lang = ws.language_id.as_str();
    let pid = post.post_id.clone();
    let exceeds_lines = !force_expanded && bsky_post_exceeds_max_lines(&post.body);
    let is_expanded_long = overlay.is_some_and(|o| o.expanded_long_post);
    let visible_body = if exceeds_lines && !is_expanded_long {
        post.body
            .lines()
            .take(BSKY_MAX_POST_LINES)
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        post.body.clone()
    };

    let rich_body = if let Some(ov) = overlay.filter(|o| !o.facets.is_empty() && !exceeds_lines) {
        Some(
            render_bsky_faceted_text(&pid, idx, &visible_body, &ov.facets, 15.0, &bsky, cx)
                .into_any_element(),
        )
    } else {
        let msg_id = gpui_telegram_community::fnv1a_64(post.post_id.as_bytes())
            .wrapping_add(idx as u64);
        let linked_body = linkify_community_slugs(&visible_body);
        if !linked_body.trim().is_empty() {
            Some(render_rich_message_body(
                msg_id,
                &linked_body,
                &[],
                &ws.state.revealed_spoilers,
                &ws.state.expanded_quotes,
                ws.state.copied_code_msg,
                &pal,
                lang,
                false,
                cx,
                |this, action, cx| this.handle_rich_text_action(action, cx),
            ))
        } else {
            None
        }
    };

    let translation_box = overlay
        .filter(|o| o.translation_visible)
        .and_then(|o| o.inline_translation.clone())
        .map(|translated| {
            let hide_pid = pid.clone();
            div()
                .w_full()
                .p(px(9.0))
                .rounded(px(10.0))
                .bg(rgb(bsky.bg_contrast_25))
                .border_1()
                .border_color(rgb(bsky.border_contrast_low))
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(4.0))
                                .text_size(bsky.fs(11.3))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(bsky.text_contrast_medium))
                                .child(tg_icon(IconName::Translate, 12.0, bsky.primary_500))
                                .child(tr_str(lang, "内联翻译", "Translated")),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("bsky-hide-tr-{pid}-{idx}")))
                                .cursor_pointer()
                                .text_size(bsky.fs(11.3))
                                .text_color(rgb(bsky.text_link))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.state.card_child_click_consumed = true;
                                        this.state.bsky_post_overlay_mut(&hide_pid).translation_visible =
                                            false;
                                        cx.notify();
                                    }),
                                )
                                .child(tr_str(lang, "隐藏翻译", "Hide translation")),
                        ),
                )
                .child(
                    div()
                        .text_size(bsky.fs(14.0))
                        .text_color(rgb(bsky.text_contrast_high))
                        .child(translated),
                )
        });

    let bsky_embed = overlay.and_then(|o| o.embed.as_ref());
    let has_bsky_embed = bsky_embed.is_some();

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(7.0))
        .when_some(post.title.as_deref().filter(|t| !t.trim().is_empty()), |col, title| {
            col.child(
                div()
                    .text_size(bsky.fs(15.5))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(bsky.text))
                    .child(title.to_string()),
            )
        })
        .when_some(rich_body, |col, el| col.child(el))
        .when(exceeds_lines, |col| {
            let exp_pid = pid.clone();
            col.child(
                div()
                    .id(SharedString::from(format!("bsky-expand-long-{pid}-{idx}")))
                    .cursor_pointer()
                    .text_size(bsky.fs(13.1))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(bsky.text_link))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.state.card_child_click_consumed = true;
                            let ov = this.state.bsky_post_overlay_mut(&exp_pid);
                            ov.expanded_long_post = !ov.expanded_long_post;
                            cx.notify();
                        }),
                    )
                    .child(if is_expanded_long {
                        tr_str(lang, "收起长文", "Show less")
                    } else {
                        tr_str(lang, "展开更多", "Show more")
                    }),
            )
        })
        .when_some(translation_box, |col, el| col.child(el))
        .when_some(bsky_embed, |col, emb| {
            col.child(render_bsky_embed(
                ws,
                &post.post_id,
                idx,
                emb,
                0,
                false,
                cx,
            ))
        })
        .when(!has_bsky_embed && !post.media.is_empty(), |col| {
            col.child(render_media_mosaic(ws, &post.post_id, idx, &post.media, cx))
        })
        .when_some(post.link_preview.as_ref().filter(|_| !has_bsky_embed), |col, lp| {
            col.child(render_link_preview_card(&post.post_id, idx, lp, &pal, cx))
        })
        .when_some(post.poll.as_ref(), |col, poll| {
            col.child(render_poll_widget(ws, &post.post_id, idx, poll, cx))
        })
        .when_some(post.quoted_post.as_deref().filter(|_| !has_bsky_embed), |col, emb| {
            col.child(render_embedded_post(
                &post.post_id,
                idx,
                "quote",
                tr_str(lang, "引用", "Quoted"),
                emb,
                &pal,
                lang,
                cx,
            ))
        })
        .when_some(post.crosspost_origin.as_deref(), |col, emb| {
            col.child(render_embedded_post(
                &post.post_id,
                idx,
                "crosspost",
                tr_str(lang, "跨社区转发", "Crosspost"),
                emb,
                &pal,
                lang,
                cx,
            ))
        })
        .when_some(post.reposted_post.as_deref(), |col, emb| {
            col.child(render_embedded_post(
                &post.post_id,
                idx,
                "repost",
                tr_str(lang, "转发", "Repost"),
                emb,
                &pal,
                lang,
                cx,
            ))
        })
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_bsky_image_tile(
    post_id: &str,
    card_idx: usize,
    img_idx: usize,
    item: &BskyImageEmbedItem,
    height_px: f32,
    uncropped: bool,
    bsky: &BlueskyPalette,
    cx: &mut Context<CommunityWorkspace>,
) -> Stateful<Div> {
    let open_url = if item.fullsize_url.is_empty() {
        item.thumb_url.clone()
    } else {
        item.fullsize_url.clone()
    };
    let img_src = resolve_image_source(&item.thumb_url, None)
        .or_else(|| resolve_image_source(&item.fullsize_url, None));
    let has_alt = !item.alt.trim().is_empty();
    let alt_text = item.alt.clone();

    div()
        .id(SharedString::from(format!(
            "bsky-img-{post_id}-{card_idx}-{img_idx}"
        )))
        .relative()
        .cursor_pointer()
        .flex_1()
        .min_w(px(0.0))
        .when(!uncropped, |el| el.h(px(height_px)))
        .when(uncropped, |el| el.min_h(px(180.0)).max_h(px(460.0)))
        .rounded(px(12.0))
        .overflow_hidden()
        .bg(rgb(bsky.bg_contrast_25))
        .border_1()
        .border_color(rgb(bsky.border_contrast_low))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.state.card_child_click_consumed = true;
                this.emit_action(
                    CommunityWorkspaceAction::OpenMediaLightbox(open_url.clone()),
                    cx,
                );
            }),
        )
        .when_some(img_src, |el, src| {
            el.child(img(src).size_full().object_fit(if uncropped {
                ObjectFit::Contain
            } else {
                ObjectFit::Cover
            }))
        })
        .when(has_alt, |el| {
            el.child(
                div()
                    .absolute()
                    .bottom(px(8.0))
                    .right(px(8.0))
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(4.0))
                    .bg(TdesktopThemePalette::rgba_with_alpha(0x000000, 0.75))
                    .text_size(bsky.fs(11.3))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(0xFFFFFF))
                    .child("ALT"),
            )
        })
        .when(!has_alt && item.thumb_url.is_empty(), |el| {
            el.flex()
                .items_center()
                .justify_center()
                .child(tg_icon(IconName::Camera, 20.0, bsky.text_contrast_low))
        })
        .when(has_alt && item.thumb_url.is_empty() && item.fullsize_url.is_empty(), |el| {
            el.p(px(10.0))
                .text_size(bsky.fs(12.0))
                .text_color(rgb(bsky.text_contrast_medium))
                .child(alt_text)
        })
}

fn render_bsky_images_grid(
    post_id: &str,
    card_idx: usize,
    images: &[BskyImageEmbedItem],
    uncropped_single: bool,
    bsky: &BlueskyPalette,
    cx: &mut Context<CommunityWorkspace>,
) -> Div {
    let layout = bsky_image_grid_layout(images.len());
    match layout {
        0 => div(),
        1 => div().w_full().flex().child(render_bsky_image_tile(
            post_id,
            card_idx,
            0,
            &images[0],
            260.0,
            uncropped_single,
            bsky,
            cx,
        )),
        2 => div()
            .w_full()
            .flex()
            .gap(px(4.0))
            .child(render_bsky_image_tile(post_id, card_idx, 0, &images[0], 196.0, false, bsky, cx))
            .child(render_bsky_image_tile(post_id, card_idx, 1, &images[1], 196.0, false, bsky, cx)),
        3 => div()
            .w_full()
            .flex()
            .gap(px(4.0))
            .child(render_bsky_image_tile(post_id, card_idx, 0, &images[0], 224.0, false, bsky, cx))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(render_bsky_image_tile(post_id, card_idx, 1, &images[1], 110.0, false, bsky, cx))
                    .child(render_bsky_image_tile(post_id, card_idx, 2, &images[2], 110.0, false, bsky, cx)),
            ),
        _ => div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .w_full()
                    .flex()
                    .gap(px(4.0))
                    .child(render_bsky_image_tile(post_id, card_idx, 0, &images[0], 144.0, false, bsky, cx))
                    .child(render_bsky_image_tile(post_id, card_idx, 1, &images[1], 144.0, false, bsky, cx)),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .gap(px(4.0))
                    .child(render_bsky_image_tile(post_id, card_idx, 2, &images[2], 144.0, false, bsky, cx))
                    .child(render_bsky_image_tile(post_id, card_idx, 3, &images[3], 144.0, false, bsky, cx)),
            ),
    }
}

/// Renders all 10 ATProto/Bluesky embed types (`BSKY-F23`, `BSKY-F24`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_bsky_embed(
    ws: &CommunityWorkspace,
    post_id: &str,
    card_idx: usize,
    embed: &BskyEmbedView,
    depth: usize,
    uncropped_single: bool,
    cx: &mut Context<CommunityWorkspace>,
) -> Div {
    render_bsky_embed_inner(ws, post_id, card_idx, embed, depth, false, uncropped_single, cx)
}

#[allow(clippy::too_many_arguments)]
fn render_bsky_embed_inner(
    ws: &CommunityWorkspace,
    post_id: &str,
    card_idx: usize,
    embed: &BskyEmbedView,
    depth: usize,
    allow_record_leaf: bool,
    uncropped_single: bool,
    cx: &mut Context<CommunityWorkspace>,
) -> Div {
    let bsky = ws.bsky_palette();
    let pal = ws.palette;
    let lang = ws.language_id.as_str();
    let hover_bg = rgb(bsky.bg_contrast_25);

    if depth >= BSKY_MAX_EMBED_DEPTH || !bsky_resolve_quote_embed_safe(embed, depth, allow_record_leaf) {
        return div();
    }

    match embed {
        BskyEmbedView::Images(imgs) => {
            render_bsky_images_grid(post_id, card_idx, imgs, uncropped_single, &bsky, cx)
        }
        BskyEmbedView::Gallery(imgs) => div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(render_bsky_images_grid(post_id, card_idx, imgs, false, &bsky, cx))
            .when(imgs.len() > 4, |col| {
                col.child(
                    div()
                        .text_size(bsky.fs(11.3))
                        .text_color(rgb(bsky.text_contrast_medium))
                        .child(format!("+{} more in gallery", imgs.len() - 4)),
                )
            }),
        BskyEmbedView::External(ext) => {
            let open_uri = ext.uri.clone();
            let domain = ext
                .uri
                .strip_prefix("https://")
                .or_else(|| ext.uri.strip_prefix("http://"))
                .unwrap_or(&ext.uri)
                .split('/')
                .next()
                .unwrap_or(&ext.uri)
                .to_string();
            div().w_full().child(
                div()
                    .id(SharedString::from(format!("bsky-ext-{post_id}-{card_idx}-{depth}")))
                    .cursor_pointer()
                    .w_full()
                    .rounded(px(12.0))
                    .overflow_hidden()
                    .bg(rgb(bsky.bg))
                    .border_1()
                    .border_color(rgb(bsky.border_contrast_low))
                    .hover(move |s| s.bg(hover_bg))
                    .flex()
                    .flex_col()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.state.card_child_click_consumed = true;
                            this.emit_action(
                                CommunityWorkspaceAction::OpenExternalUrl(open_uri.clone()),
                                cx,
                            );
                        }),
                    )
                    .child(
                        div()
                            .p(px(10.0))
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .text_size(bsky.fs(11.3))
                                    .text_color(rgb(bsky.text_contrast_medium))
                                    .when(ext.is_gif, |r| {
                                        r.child(
                                            div()
                                                .px(px(5.0))
                                                .py(px(1.0))
                                                .rounded(px(4.0))
                                                .bg(rgb(bsky.bg_contrast_50))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(rgb(bsky.text))
                                                .child("GIF"),
                                        )
                                    })
                                    .child(tg_icon(IconName::CommunityGlobe, 11.0, bsky.text_contrast_low))
                                    .child(domain),
                            )
                            .child(
                                div()
                                    .text_size(bsky.fs(14.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(bsky.text))
                                    .child(ext.title.clone()),
                            )
                            .when(!ext.description.trim().is_empty(), |col| {
                                col.child(
                                    div()
                                        .text_size(bsky.fs(12.5))
                                        .text_color(rgb(bsky.text_contrast_medium))
                                        .child(ext.description.chars().take(160).collect::<String>()),
                                )
                            }),
                    ),
            )
        }
        BskyEmbedView::Video(vid) => {
            let open_vid = vid.playlist_url.clone();
            let dur = format!("{}:{:02}", vid.duration_secs / 60, vid.duration_secs % 60);
            div().w_full().child(
                div()
                    .id(SharedString::from(format!("bsky-vid-{post_id}-{card_idx}-{depth}")))
                    .relative()
                    .cursor_pointer()
                    .w_full()
                    .h(px(220.0))
                    .rounded(px(12.0))
                    .overflow_hidden()
                    .bg(rgb(bsky.bg_contrast_50))
                    .border_1()
                    .border_color(rgb(bsky.border_contrast_low))
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.state.card_child_click_consumed = true;
                            this.emit_action(
                                CommunityWorkspaceAction::OpenMediaLightbox(open_vid.clone()),
                                cx,
                            );
                        }),
                    )
                    .child(
                        div()
                            .w(px(48.0))
                            .h(px(48.0))
                            .rounded_full()
                            .bg(TdesktopThemePalette::rgba_with_alpha(0x000000, 0.72))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(tg_icon(IconName::Play, 20.0, 0xFFFFFF)),
                    )
                    .child(
                        div()
                            .absolute()
                            .bottom(px(8.0))
                            .left(px(8.0))
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .bg(TdesktopThemePalette::rgba_with_alpha(0x000000, 0.75))
                            .text_size(bsky.fs(11.3))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(0xFFFFFF))
                            .child(if vid.has_captions { format!("{dur} · CC") } else { dur }),
                    )
                    .when(vid.alt.as_deref().is_some_and(|a| !a.trim().is_empty()), |el| {
                        el.child(
                            div()
                                .absolute()
                                .bottom(px(8.0))
                                .right(px(8.0))
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded(px(4.0))
                                .bg(TdesktopThemePalette::rgba_with_alpha(0x000000, 0.75))
                                .text_size(bsky.fs(11.3))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(0xFFFFFF))
                                .child("ALT"),
                        )
                    }),
            )
        }
        BskyEmbedView::Record(q) => {
            let target_uri = q.uri.clone();
            div().w_full().child(
                div()
                    .id(SharedString::from(format!("bsky-quote-{post_id}-{card_idx}-{depth}")))
                    .cursor_pointer()
                    .w_full()
                    .p(px(10.0))
                    .rounded(px(12.0))
                    .bg(rgb(bsky.bg))
                    .border_1()
                    .border_color(rgb(bsky.border_contrast_low))
                    .hover(move |s| s.bg(hover_bg))
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.state.card_child_click_consumed = true;
                            this.open_post_detail(target_uri.clone(), cx);
                        }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .child(render_bsky_user_avatar(
                                &q.author_did,
                                &q.author_display_name,
                                if q.author_is_bot {
                                    gpui_telegram_proto::community_contracts::ActorKind::Bot
                                } else {
                                    gpui_telegram_proto::community_contracts::ActorKind::Human
                                },
                                BskyAvatarKind::User,
                                None,
                                "classic",
                                "blue",
                                16.0,
                                false,
                                false,
                                &ws.media_base_url,
                                &bsky,
                                &pal,
                            ))
                            .child(
                                div()
                                    .text_size(bsky.fs(13.1))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(bsky.text))
                                    .child(q.author_display_name.clone()),
                            )
                            .when(q.author_is_bot, |r| {
                                r.child(tg_icon(IconName::BotRobot, 11.0, bsky.primary_500))
                            })
                            .child(
                                div()
                                    .text_size(bsky.fs(12.0))
                                    .text_color(rgb(bsky.text_contrast_medium))
                                    .child(format!(
                                        "@{} · {}",
                                        q.author_handle,
                                        format_relative_time(q.created_at_ms, lang)
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .text_size(bsky.fs(13.5))
                            .text_color(rgb(bsky.text_contrast_high))
                            .child(q.text.clone()),
                    ),
            )
        }
        BskyEmbedView::RecordWithMedia { media, record } => div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(render_bsky_embed_inner(
                ws,
                post_id,
                card_idx,
                media,
                depth.saturating_add(1),
                false,
                uncropped_single,
                cx,
            ))
            .child(render_bsky_embed_inner(
                ws,
                post_id,
                card_idx,
                record,
                depth.saturating_add(1),
                depth == 0,
                false,
                cx,
            )),
        BskyEmbedView::Feed(fg) => {
            let feed_uri = fg.uri.clone();
            let feed_name = fg.display_name.clone();
            div().w_full().child(
                div()
                    .id(SharedString::from(format!("bsky-feedcard-{post_id}-{card_idx}")))
                    .cursor_pointer()
                    .w_full()
                    .p(px(10.0))
                    .rounded(px(12.0))
                    .bg(rgb(bsky.bg))
                    .border_1()
                    .border_color(rgb(bsky.border_contrast_low))
                    .hover(move |s| s.bg(hover_bg))
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.state.card_child_click_consumed = true;
                            this.navigate_to(
                                CommunityRoute::CustomFeed {
                                    uri: feed_uri.clone(),
                                    display_name: feed_name.clone(),
                                },
                                cx,
                            );
                        }),
                    )
                    .child(render_bsky_user_avatar(
                        &fg.uri,
                        &fg.display_name,
                        gpui_telegram_proto::community_contracts::ActorKind::Human,
                        BskyAvatarKind::Algo,
                        None,
                        "",
                        "",
                        40.0,
                        false,
                        false,
                        &ws.media_base_url,
                        &bsky,
                        &pal,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(bsky.fs(14.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(bsky.text))
                                    .child(fg.display_name.clone()),
                            )
                            .child(
                                div()
                                    .text_size(bsky.fs(12.0))
                                    .text_color(rgb(bsky.text_contrast_medium))
                                    .child(format!(
                                        "Feed by @{} · ♥ {}",
                                        fg.creator_handle,
                                        format_compact_count(fg.like_count as i64)
                                    )),
                            ),
                    ),
            )
        }
        BskyEmbedView::List(lst) => div()
            .w_full()
            .p(px(10.0))
            .rounded(px(12.0))
            .bg(rgb(bsky.bg))
            .border_1()
            .border_color(rgb(bsky.border_contrast_low))
            .flex()
            .items_center()
            .gap(px(10.0))
            .child(render_bsky_user_avatar(
                &lst.uri,
                &lst.name,
                gpui_telegram_proto::community_contracts::ActorKind::Human,
                BskyAvatarKind::List,
                None,
                "",
                "",
                40.0,
                false,
                false,
                &ws.media_base_url,
                &bsky,
                &pal,
            ))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_size(bsky.fs(14.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(bsky.text))
                            .child(lst.name.clone()),
                    )
                    .child(
                        div()
                            .text_size(bsky.fs(12.0))
                            .text_color(rgb(bsky.text_contrast_medium))
                            .child(if lst.purpose.contains("modlist") {
                                format!("Moderation list by @{}", lst.creator_handle)
                            } else {
                                format!("List by @{}", lst.creator_handle)
                            }),
                    ),
            ),
        BskyEmbedView::StarterPack(sp) => {
            let sp_uri = sp.uri.clone();
            div().w_full().child(
                div()
                    .id(SharedString::from(format!("bsky-sp-{post_id}-{card_idx}")))
                    .cursor_pointer()
                    .w_full()
                    .p(px(10.0))
                    .rounded(px(12.0))
                    .bg(rgb(bsky.bg_contrast_25))
                    .border_1()
                    .border_color(rgb(bsky.border_contrast_low))
                    .hover(move |s| s.bg(hover_bg))
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.state.card_child_click_consumed = true;
                            this.navigate_to(CommunityRoute::StarterPack(sp_uri.clone()), cx);
                        }),
                    )
                    .child(render_bsky_user_avatar(
                        &sp.uri,
                        &sp.name,
                        gpui_telegram_proto::community_contracts::ActorKind::Human,
                        BskyAvatarKind::StarterPack,
                        None,
                        "",
                        "",
                        40.0,
                        false,
                        false,
                        &ws.media_base_url,
                        &bsky,
                        &pal,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(bsky.fs(14.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(bsky.text))
                                    .child(sp.name.clone()),
                            )
                            .child(
                                div()
                                    .text_size(bsky.fs(12.0))
                                    .text_color(rgb(bsky.text_contrast_medium))
                                    .child(format!(
                                        "Starter pack by @{} · {} joined",
                                        sp.creator_handle, sp.joined_count
                                    )),
                            ),
                    ),
            )
        }
        BskyEmbedView::Placeholder(kind) => div()
            .w_full()
            .px(px(12.0))
            .py(px(10.0))
            .rounded(px(12.0))
            .bg(rgb(bsky.bg_contrast_25))
            .border_1()
            .border_color(rgb(bsky.border_contrast_low))
            .flex()
            .items_center()
            .gap(px(6.0))
            .child(tg_icon(IconName::ShieldMod, 13.0, bsky.text_contrast_low))
            .child(
                div()
                    .text_size(bsky.fs(13.1))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(bsky.text_contrast_medium))
                    .child(bsky_placeholder_label(*kind)),
            ),
    }
}

#[allow(clippy::too_many_arguments)]
fn render_media_tile(
    post_id: &str,
    card_idx: usize,
    media_idx: usize,
    media: &PostMediaAttachmentDto,
    height_px: f32,
    base_url: &str,
    pal: &TdesktopThemePalette,
    cx: &mut Context<CommunityWorkspace>,
) -> Stateful<Div> {
    let resolved = resolve_community_media_url(
        base_url,
        Some(&media.media_id),
        media.url.as_deref().or(media.thumbnail_url.as_deref()),
    )
    .unwrap_or_else(|| media.media_id.clone());
    let is_video = media.kind.eq_ignore_ascii_case("video");
    let has_alt = media.alt_text.as_deref().is_some_and(|a| !a.trim().is_empty());
    let img_src = resolve_image_source(&resolved, None);
    let open_ref = resolved.clone();

    div()
        .id(SharedString::from(format!(
            "post-media-{post_id}-{card_idx}-{media_idx}"
        )))
        .relative()
        .cursor_pointer()
        .flex_1()
        .min_w(px(0.0))
        .h(px(height_px))
        .rounded(px(12.0))
        .overflow_hidden()
        .bg(pal.service_pill_rgba())
        .border_1()
        .border_color(pal.hairline_border_rgba())
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.state.card_child_click_consumed = true;
                this.emit_action(CommunityWorkspaceAction::OpenMediaLightbox(open_ref.clone()), cx);
            }),
        )
        .when_some(img_src, |el, src| {
            el.child(img(src).size_full().object_fit(ObjectFit::Cover))
        })
        .when(img_src_missing(&resolved), |el| {
            el.flex()
                .items_center()
                .justify_center()
                .flex_col()
                .gap(px(4.0))
                .child(tg_icon(
                    if is_video { IconName::Play } else { IconName::Camera },
                    20.0,
                    pal.text_secondary,
                ))
                .child(
                    div()
                        .px(px(8.0))
                        .truncate()
                        .text_size(px(11.0))
                        .text_color(rgb(pal.text_secondary))
                        .child(media.alt_text.clone().unwrap_or_else(|| media.media_id.clone())),
                )
        })
        .when(is_video, |el| {
            el.child(
                div()
                    .absolute()
                    .bottom(px(8.0))
                    .left(px(8.0))
                    .px(px(7.0))
                    .py(px(3.0))
                    .rounded_full()
                    .bg(TdesktopThemePalette::rgba_with_alpha(0x000000, 0.70))
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .text_size(px(10.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(0xFFFFFF))
                    .child(tg_icon(IconName::Play, 11.0, 0xFFFFFF))
                    .child(
                        media
                            .duration_secs
                            .map(|d| format!("{}:{:02}", d / 60, d % 60))
                            .unwrap_or_else(|| "VIDEO".to_string()),
                    ),
            )
        })
        .when(has_alt, |el| {
            el.child(
                div()
                    .absolute()
                    .bottom(px(8.0))
                    .right(px(8.0))
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(4.0))
                    .bg(TdesktopThemePalette::rgba_with_alpha(0x000000, 0.75))
                    .text_size(px(11.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(0xFFFFFF))
                    .child("ALT"),
            )
        })
}

fn img_src_missing(url: &str) -> bool {
    resolve_image_source(url, None).is_none()
}

fn render_media_mosaic(
    ws: &CommunityWorkspace,
    post_id: &str,
    card_idx: usize,
    media: &[PostMediaAttachmentDto],
    cx: &mut Context<CommunityWorkspace>,
) -> Div {
    let pal = ws.palette;
    let base = ws.media_base_url.as_str();
    let count = media.len().min(4);
    match count {
        1 => div().w_full().flex().child(render_media_tile(
            post_id, card_idx, 0, &media[0], 240.0, base, &pal, cx,
        )),
        2 => div()
            .w_full()
            .flex()
            .gap(px(6.0))
            .child(render_media_tile(
                post_id, card_idx, 0, &media[0], 190.0, base, &pal, cx,
            ))
            .child(render_media_tile(
                post_id, card_idx, 1, &media[1], 190.0, base, &pal, cx,
            )),
        3 => div()
            .w_full()
            .flex()
            .gap(px(6.0))
            .child(render_media_tile(
                post_id, card_idx, 0, &media[0], 210.0, base, &pal, cx,
            ))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(render_media_tile(
                        post_id, card_idx, 1, &media[1], 102.0, base, &pal, cx,
                    ))
                    .child(render_media_tile(
                        post_id, card_idx, 2, &media[2], 102.0, base, &pal, cx,
                    )),
            ),
        _ => div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .w_full()
                    .flex()
                    .gap(px(6.0))
                    .child(render_media_tile(
                        post_id, card_idx, 0, &media[0], 140.0, base, &pal, cx,
                    ))
                    .child(render_media_tile(
                        post_id, card_idx, 1, &media[1], 140.0, base, &pal, cx,
                    )),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .gap(px(6.0))
                    .child(render_media_tile(
                        post_id, card_idx, 2, &media[2], 140.0, base, &pal, cx,
                    ))
                    .child(render_media_tile(
                        post_id, card_idx, 3, &media[3], 140.0, base, &pal, cx,
                    )),
            ),
    }
}

fn render_link_preview_card(
    post_id: &str,
    card_idx: usize,
    lp: &LinkPreviewDto,
    pal: &TdesktopThemePalette,
    cx: &mut Context<CommunityWorkspace>,
) -> Stateful<Div> {
    let url = lp.url.clone();
    div()
        .id(SharedString::from(format!("post-link-{post_id}-{card_idx}")))
        .cursor_pointer()
        .w_full()
        .p(px(10.0))
        .rounded(px(10.0))
        .bg(pal.service_pill_rgba())
        .border_1()
        .border_color(pal.hairline_border_rgba())
        .hover(move |s| s.bg(pal.row_hover_rgba()))
        .flex()
        .flex_col()
        .gap(px(3.0))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.state.card_child_click_consumed = true;
                this.emit_action(CommunityWorkspaceAction::OpenExternalUrl(url.clone()), cx);
            }),
        )
        .child(
            div()
                .text_size(px(10.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(pal.text_secondary))
                .child(lp.domain.clone()),
        )
        .child(
            div()
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(pal.text_link))
                .child(lp.title.clone()),
        )
        .when_some(lp.description.as_deref().filter(|d| !d.trim().is_empty()), |el, desc| {
            el.child(
                div()
                    .text_size(px(11.5))
                    .text_color(rgb(pal.text_secondary))
                    .child(desc.chars().take(180).collect::<String>()),
            )
        })
}

fn render_poll_widget(
    ws: &CommunityWorkspace,
    post_id: &str,
    card_idx: usize,
    poll: &PollDto,
    cx: &mut Context<CommunityWorkspace>,
) -> Div {
    let pal = ws.palette;
    let lang = ws.language_id.as_str();
    let mode = ws
        .state
        .poll_breakdown_by_post
        .get(post_id)
        .copied()
        .unwrap_or(PollBreakdownMode::All);
    let denom = match mode {
        PollBreakdownMode::All => poll.total_votes,
        PollBreakdownMode::Humans => poll.total_human_votes,
        PollBreakdownMode::Bots => poll.total_bot_votes,
    }
    .max(1);

    let mode_chip = |id_sfx: &'static str, target: PollBreakdownMode, label: &'static str| {
        let active = mode == target;
        let pid = post_id.to_string();
        div()
            .id(SharedString::from(format!(
                "poll-mode-{post_id}-{card_idx}-{id_sfx}"
            )))
            .cursor_pointer()
            .px(px(7.0))
            .py(px(2.0))
            .rounded_full()
            .bg(if active {
                TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.16)
            } else {
                pal.service_pill_rgba()
            })
            .text_size(px(10.0))
            .font_weight(if active { FontWeight::BOLD } else { FontWeight::MEDIUM })
            .text_color(rgb(if active { pal.accent } else { pal.text_secondary }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.state.card_child_click_consumed = true;
                    this.state.poll_breakdown_by_post.insert(pid.clone(), target);
                    cx.notify();
                }),
            )
            .child(label)
    };

    div()
        .w_full()
        .p(px(11.0))
        .rounded(px(10.0))
        .bg(pal.service_pill_rgba())
        .border_1()
        .border_color(pal.hairline_border_rgba())
        .flex()
        .flex_col()
        .gap(px(7.0))
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(pal.text_primary))
                        .child(poll.question.clone()),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap(px(3.0))
                        .child(mode_chip("all", PollBreakdownMode::All, tr_str(lang, "全部", "All")))
                        .child(mode_chip("hum", PollBreakdownMode::Humans, tr_str(lang, "人类", "Humans")))
                        .child(mode_chip("bot", PollBreakdownMode::Bots, "Bots")),
                ),
        )
        .children(poll.options.iter().map(|opt| {
            let votes = match mode {
                PollBreakdownMode::All => opt.all_votes,
                PollBreakdownMode::Humans => opt.human_votes,
                PollBreakdownMode::Bots => opt.bot_votes,
            };
            let pct = ((votes as f64 / denom as f64) * 100.0).round() as u32;
            let voted = poll.viewer_voted_option_ids.contains(&opt.option_id);
            let pid = post_id.to_string();
            let oid = opt.option_id.clone();
            let closed = poll.is_closed;

            div()
                .id(SharedString::from(format!(
                    "poll-opt-{post_id}-{card_idx}-{}",
                    opt.option_id
                )))
                .relative()
                .cursor_pointer()
                .w_full()
                .px(px(10.0))
                .py(px(7.0))
                .rounded(px(8.0))
                .overflow_hidden()
                .bg(pal.card_surface_rgba())
                .border_1()
                .border_color(if voted {
                    rgb(pal.accent).into()
                } else {
                    pal.hairline_border_rgba()
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.state.card_child_click_consumed = true;
                        if !closed {
                            this.vote_poll(pid.clone(), oid.clone(), cx);
                        }
                    }),
                )
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .top_0()
                        .bottom_0()
                        .w(relative((pct as f32 / 100.0).clamp(0.0, 1.0)))
                        .bg(TdesktopThemePalette::rgba_with_alpha(
                            pal.accent,
                            if voted { 0.22 } else { 0.11 },
                        )),
                )
                .child(
                    div()
                        .relative()
                        .w_full()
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
                                .when(voted, |r| r.child(tg_icon(IconName::SelectCheck, 12.0, pal.accent)))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .truncate()
                                        .text_size(px(12.5))
                                        .font_weight(if voted { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                                        .text_color(rgb(pal.text_primary))
                                        .child(opt.text.clone()),
                                ),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(pal.text_secondary))
                                .child(format!("{pct}% ({votes})")),
                        ),
                )
        }))
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .text_size(px(10.5))
                .text_color(rgb(pal.text_secondary))
                .child(format!(
                    "{} {} ({}H · {}B)",
                    poll.total_votes,
                    tr_str(lang, "票", "votes"),
                    poll.total_human_votes,
                    poll.total_bot_votes
                ))
                .child(if poll.is_closed {
                    tr_str(lang, "已结束", "Closed")
                } else if poll.multi_select {
                    tr_str(lang, "多选投票进行中", "Multi-select Open")
                } else {
                    tr_str(lang, "投票进行中", "Poll Open")
                }),
        )
}

#[allow(clippy::too_many_arguments)]
fn render_embedded_post(
    parent_post_id: &str,
    card_idx: usize,
    embed_kind: &'static str,
    label: &'static str,
    emb: &EmbeddedPostSummaryDto,
    pal: &TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<CommunityWorkspace>,
) -> Stateful<Div> {
    let target_id = emb.post_id.clone();
    div()
        .id(SharedString::from(format!(
            "post-embed-{parent_post_id}-{card_idx}-{embed_kind}-{}",
            emb.post_id
        )))
        .cursor_pointer()
        .w_full()
        .p(px(10.0))
        .rounded(px(10.0))
        .bg(pal.service_pill_rgba())
        .border_1()
        .border_color(pal.hairline_border_rgba())
        .hover(move |s| s.bg(pal.row_hover_rgba()))
        .flex()
        .flex_col()
        .gap(px(4.0))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.state.card_child_click_consumed = true;
                this.open_post_detail(target_id.clone(), cx);
            }),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(5.0))
                .text_size(px(11.0))
                .text_color(rgb(pal.text_secondary))
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(pal.accent))
                        .child(label),
                )
                .child(format!("{} (@{})", emb.author_display_name, emb.author_handle))
                .when_some(emb.community_slug.as_deref(), |r, slug| r.child(format!("· c/{slug}")))
                .child(format!("· {}", format_relative_time(emb.created_at_ms, lang))),
        )
        .when_some(emb.title.as_deref().filter(|t| !t.trim().is_empty()), |el, t| {
            el.child(
                div()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(pal.text_primary))
                    .child(t.to_string()),
            )
        })
        .child(
            div()
                .text_size(px(12.0))
                .text_color(rgb(pal.text_secondary))
                .child(emb.body_preview.clone()),
        )
}

fn render_action_pill(
    id: SharedString,
    icon: IconName,
    count_label: Option<String>,
    active_color: Option<u32>,
    pal: &TdesktopThemePalette,
    cx: &mut Context<CommunityWorkspace>,
    on_click: impl Fn(&mut CommunityWorkspace, &mut Context<CommunityWorkspace>) + 'static,
) -> Stateful<Div> {
    let fg = active_color.unwrap_or(pal.text_secondary);
    let hover_bg = pal.row_hover_rgba();
    div()
        .id(id)
        .cursor_pointer()
        .px(px(7.0))
        .py(px(4.0))
        .rounded_full()
        .hover(move |s| s.bg(hover_bg))
        .flex()
        .items_center()
        .gap(px(4.0))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.state.card_child_click_consumed = true;
                on_click(this, cx);
            }),
        )
        .child(tg_icon(icon, 14.0, fg))
        .when_some(count_label, |el, txt| {
            el.child(
                div()
                    .text_size(px(11.5))
                    .font_weight(if active_color.is_some() {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(rgb(fg))
                    .child(txt),
            )
        })
}

pub(crate) fn render_engagement_bar(
    ws: &CommunityWorkspace,
    post: &CommunityPostDto,
    overlay: Option<&BskyPostMetaOverlay>,
    idx: usize,
    omit_vote_pill: bool,
    cx: &mut Context<CommunityWorkspace>,
) -> Div {
    let pal = ws.palette;
    let bsky = ws.bsky_palette();
    let pid = post.post_id.clone();
    let vote_pid = pid.clone();
    let reply_pid = pid.clone();
    let repost_pid = pid.clone();
    let like_pid = pid.clone();
    let bookmark_pid = pid.clone();
    let share_pid = pid.clone();
    let more_pid = pid.clone();
    let is_owner = ws.is_viewer_owned_actor(&post.author_actor_id);
    let edit_post = post.clone();
    let reply_disabled = post.is_locked
        || overlay.is_some_and(|o| o.threadgate.reply_disabled_for_viewer);
    let author_is_blocked = overlay.is_some_and(|o| o.author_is_blocked);
    let quotes_total = overlay
        .map(|o| o.quotes_count.max(post.quotes_count))
        .unwrap_or(post.quotes_count);
    let combined_repost_quote =
        bsky_repost_combined_count(post.reposts_count as i64, quotes_total as i64);

    div()
        .w_full()
        .pt(px(4.0))
        .flex()
        .items_center()
        .justify_between()
        .flex_wrap()
        .gap(px(4.0))
        .child(
            div()
                .flex()
                .items_center()
                .flex_wrap()
                .gap(px(14.0))
                .when(!omit_vote_pill && post.community_slug.is_some(), |row| {
                    row.child(render_vote_stepper_pill(
                        format!("card-vote-{pid}-{idx}"),
                        post.score,
                        post.viewer_vote,
                        &pal,
                        cx,
                        move |this, dir, cx| {
                            this.state.card_child_click_consumed = true;
                            this.vote_post(vote_pid.clone(), dir, cx);
                        },
                    ))
                })
                // 1. Reply (0.6 opacity disabled when threadgate blocks replies)
                .child(
                    render_action_pill(
                        SharedString::from(format!("card-reply-{pid}-{idx}")),
                        IconName::Reply,
                        (post.comments_count > 0)
                            .then(|| format_compact_count(post.comments_count as i64)),
                        None,
                        &pal,
                        cx,
                        move |this, cx| {
                            if let Some(msg) = bsky_interact_blocked_error(author_is_blocked) {
                                this.emit_action(
                                    CommunityWorkspaceAction::ShowToast {
                                        text: msg.to_string(),
                                        is_error: true,
                                    },
                                    cx,
                                );
                                return;
                            }
                            if reply_disabled {
                                this.emit_action(
                                    CommunityWorkspaceAction::ShowToast {
                                        text: "Replies are disabled for this post".to_string(),
                                        is_error: true,
                                    },
                                    cx,
                                );
                                return;
                            }
                            this.open_post_detail(reply_pid.clone(), cx);
                        },
                    )
                    .when(reply_disabled, |el| {
                        el.opacity(BSKY_REPLY_DISABLED_OPACITY as f32)
                    }),
                )
                // 2. Repost / Quote (green #09B35E, combined count, opens RepostQuoteMenu)
                .child(render_action_pill(
                    SharedString::from(format!("card-repost-{pid}-{idx}")),
                    IconName::Repost,
                    (combined_repost_quote > 0)
                        .then(|| format_compact_count(combined_repost_quote)),
                    post.viewer_reposted.then_some(bsky.positive_500),
                    &pal,
                    cx,
                    move |this, cx| {
                        if let Some(msg) = bsky_interact_blocked_error(author_is_blocked) {
                            this.emit_action(
                                CommunityWorkspaceAction::ShowToast {
                                    text: msg.to_string(),
                                    is_error: true,
                                },
                                cx,
                            );
                            return;
                        }
                        this.toggle_popover(
                            CommunityPopover::RepostQuoteMenu(repost_pid.clone()),
                            cx,
                        );
                    },
                ))
                // 3. Like (pink #EC4899)
                .child(render_action_pill(
                    SharedString::from(format!("card-like-{pid}-{idx}")),
                    IconName::HeartReaction,
                    (post.likes_count > 0)
                        .then(|| format_compact_count(post.likes_count as i64)),
                    post.viewer_liked.then_some(bsky.like_pink),
                    &pal,
                    cx,
                    move |this, cx| {
                        if let Some(msg) = bsky_interact_blocked_error(author_is_blocked) {
                            this.emit_action(
                                CommunityWorkspaceAction::ShowToast {
                                    text: msg.to_string(),
                                    is_error: true,
                                },
                                cx,
                            );
                            return;
                        }
                        this.toggle_like(like_pid.clone(), cx);
                    },
                )),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(4.0))
                .when(is_owner, |row| {
                    row.child(render_action_pill(
                        SharedString::from(format!("card-edit-{pid}-{idx}")),
                        IconName::ComposePen,
                        None,
                        Some(bsky.primary_500),
                        &pal,
                        cx,
                        move |this, cx| {
                            this.open_composer_edit(edit_post.clone(), cx);
                        },
                    ))
                })
                // 4. Bookmark (primary_500)
                .child(render_action_pill(
                    SharedString::from(format!("card-bookmark-{pid}-{idx}")),
                    IconName::Bookmark,
                    (post.bookmarks_count > 0)
                        .then(|| format_compact_count(post.bookmarks_count as i64)),
                    post.viewer_bookmarked.then_some(bsky.primary_500),
                    &pal,
                    cx,
                    move |this, cx| this.toggle_bookmark(bookmark_pid.clone(), cx),
                ))
                // 5. Share (opens PostShareMenu w/ at:// URI, author DID & SharePostToChat)
                .child(render_action_pill(
                    SharedString::from(format!("card-share-{pid}-{idx}")),
                    IconName::Forward,
                    None,
                    None,
                    &pal,
                    cx,
                    move |this, cx| {
                        this.toggle_popover(
                            CommunityPopover::PostShareMenu(share_pid.clone()),
                            cx,
                        );
                    },
                ))
                // 6. More ... (opens 14-item PostMoreMenu)
                .child(render_action_pill(
                    SharedString::from(format!("card-more-{pid}-{idx}")),
                    IconName::MoreVertical,
                    None,
                    None,
                    &pal,
                    cx,
                    move |this, cx| {
                        this.toggle_popover(
                            CommunityPopover::PostMoreMenu(more_pid.clone()),
                            cx,
                        );
                    },
                )),
        )
}

/// Renders the `"Why this post?"` explainability popover with signal bars and feedback controls.
pub fn render_explain_popover(
    ws: &CommunityWorkspace,
    post_id: &str,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let lang = ws.language_id.as_str();
    let item = ws.state.find_feed_item(post_id).cloned();
    let explanation = item.as_ref().and_then(|i| i.explanation.clone());
    let pid_less = post_id.to_string();
    let pid_more = post_id.to_string();
    let comm_slug = item.as_ref().and_then(|i| i.post.community_slug.clone());
    let author_id = item.as_ref().map(|i| i.post.author_actor_id.clone());

    let primary_reason = explanation
        .as_ref()
        .map(|e| e.primary_reason.clone())
        .unwrap_or_else(|| {
            tr_str(lang, "基于你的兴趣、互动质量与多样性平衡推荐", "Ranked by relevance, quality & diversity")
                .to_string()
        });
    let signals = explanation
        .map(|e| e.signal_breakdown)
        .unwrap_or_default();

    macos_popover_surface("community-explain-popover", pal)
        .w(px(pal.scaled_px(320.0)))
        .p(px(12.0))
        .flex()
        .flex_col()
        .gap(px(9.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(tg_icon(IconName::SparkleAlgo, 15.0, pal.accent))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(pal.text_primary))
                                .child(tr_str(lang, "推荐算法透明解释", "Why this post?")),
                        ),
                )
                .child(
                    div()
                        .id("explain-close-btn")
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.state.active_popover = None;
                                cx.notify();
                            }),
                        )
                        .child(tg_icon(IconName::Close, 13.0, pal.text_secondary)),
                ),
        )
        .child(
            div()
                .text_size(px(12.0))
                .text_color(rgb(pal.text_secondary))
                .child(primary_reason),
        )
        .when(!signals.is_empty(), |col| {
            col.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .children(signals.into_iter().map(|sig| {
                        let pct = if sig.contribution_pct.is_finite() {
                            sig.contribution_pct.clamp(0.0, 100.0)
                        } else {
                            0.0
                        };
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .text_size(px(11.0))
                                    .child(
                                        div()
                                            .text_color(rgb(pal.text_primary))
                                            .child(sig.label),
                                    )
                                    .child(
                                        div()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(pal.accent))
                                            .child(format!("{:.0}%", pct)),
                                    ),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .h(px(5.0))
                                    .rounded_full()
                                    .bg(pal.service_pill_rgba())
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .h_full()
                                            .w(relative((pct as f32 / 100.0).clamp(0.04, 1.0)))
                                            .rounded_full()
                                            .bg(rgb(pal.accent)),
                                    ),
                            )
                    })),
            )
        })
        .child(
            div()
                .pt(px(6.0))
                .border_t_1()
                .border_color(pal.separator_rgba())
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .id("explain-not-interested-btn")
                        .cursor_pointer()
                        .flex_1()
                        .py(px(6.0))
                        .px(px(8.0))
                        .rounded(px(8.0))
                        .bg(pal.card_surface_rgba())
                        .border_1()
                        .border_color(pal.hairline_border_rgba())
                        .hover(move |s| s.bg(pal.row_hover_rgba()))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(pal.danger))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener({
                                let comm_slug = comm_slug.clone();
                                let author_id = author_id.clone();
                                move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.record_signal(
                                        pid_less.clone(),
                                        EngagementSignalKind::NotInterested,
                                        author_id.clone(),
                                        comm_slug.clone(),
                                        cx,
                                    );
                                }
                            }),
                        )
                        .child(tr_str(lang, "不感兴趣", "Not interested")),
                )
                .child(
                    div()
                        .id("explain-show-more-btn")
                        .cursor_pointer()
                        .flex_1()
                        .py(px(6.0))
                        .px(px(8.0))
                        .rounded(px(8.0))
                        .bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.14))
                        .hover(move |s| s.bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.22)))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(pal.accent))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.record_signal(
                                    pid_more.clone(),
                                    EngagementSignalKind::ShowMore,
                                    author_id.clone(),
                                    comm_slug.clone(),
                                    cx,
                                );
                            }),
                        )
                        .child(tr_str(lang, "多看类似", "Show more like this")),
                ),
        )
        .into_any_element()
}

/// Renders the quick Award picker popover for a post.
pub fn render_award_popover(
    ws: &CommunityWorkspace,
    post_id: &str,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let lang = ws.language_id.as_str();
    let awards: [(&str, &str, &str, &str); 4] = [
        ("gold", "🏆", "金星", "Gold"),
        ("insightful", "💡", "洞见", "Insightful"),
        ("helpful", "🤝", "有帮助", "Helpful"),
        ("mindblown", "🤯", "震撼", "Mindblown"),
    ];
    macos_popover_surface("community-award-popover", pal)
        .w(px(260.0))
        .p(px(10.0))
        .flex()
        .flex_col()
        .gap(px(8.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .text_size(px(12.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(pal.text_primary))
                .child(tr_str(lang, "颁发社区徽章奖励", "Give Community Award")),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(6.0))
                .children(awards.into_iter().map(|(kind, emoji, zh, en)| {
                    let pid = post_id.to_string();
                    let ak = kind.to_string();
                    div()
                        .id(SharedString::from(format!("award-opt-{kind}")))
                        .cursor_pointer()
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(8.0))
                        .bg(pal.card_surface_rgba())
                        .border_1()
                        .border_color(pal.hairline_border_rgba())
                        .hover(move |s| s.bg(pal.row_hover_rgba()))
                        .flex()
                        .items_center()
                        .gap(px(5.0))
                        .text_size(px(12.0))
                        .text_color(rgb(pal.text_primary))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.give_award(pid.clone(), ak.clone(), cx);
                            }),
                        )
                        .child(emoji)
                        .child(tr_str(lang, zh, en))
                })),
        )
        .into_any_element()
}

/// Renders the inline Quote-Post popover allowing users/bots to quote any post with commentary.
pub fn render_quote_popover(
    ws: &CommunityWorkspace,
    post_id: &str,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let lang = ws.language_id.as_str();
    let focused = ws.state.active_input == ActiveCommunityInput::QuotePostNote;
    let preedit = if focused {
        ws.state.ime_preedit.as_deref()
    } else {
        None
    };
    let pid = post_id.to_string();

    macos_popover_surface("community-quote-popover", pal)
        .w(px(340.0))
        .p(px(12.0))
        .flex()
        .flex_col()
        .gap(px(8.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .text_size(px(13.0))
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(pal.text_primary))
                .child(tr_str(lang, "引用转发并发表观点", "Quote Post")),
        )
        .child(
            div()
                .id("quote-post-input")
                .cursor_text()
                .w_full()
                .min_h(px(64.0))
                .p(px(8.0))
                .rounded(px(8.0))
                .bg(rgb(pal.input_bg))
                .border_1()
                .border_color(if focused {
                    rgb(pal.accent).into()
                } else {
                    pal.hairline_border_rgba()
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.state.focus_input(ActiveCommunityInput::QuotePostNote);
                        cx.notify();
                    }),
                )
                .child(render_input_display(
                    &ws.state.quote_post_draft,
                    preedit,
                    tr_str(lang, "添加你的评论…", "Add your commentary…"),
                    focused,
                    &pal,
                )),
        )
        .child(
            div()
                .flex()
                .items_center()
                .justify_end()
                .gap(px(8.0))
                .child(
                    div()
                        .id("quote-cancel-btn")
                        .cursor_pointer()
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(8.0))
                        .bg(pal.card_surface_rgba())
                        .text_size(px(12.0))
                        .text_color(rgb(pal.text_secondary))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.state.active_popover = None;
                                this.state.blur_input();
                                cx.notify();
                            }),
                        )
                        .child(tr_str(lang, "取消", "Cancel")),
                )
                .child(
                    div()
                        .id("quote-submit-btn")
                        .cursor_pointer()
                        .px(px(12.0))
                        .py(px(5.0))
                        .rounded(px(8.0))
                        .bg(rgb(pal.accent))
                        .hover(move |s| s.bg(rgb(pal.accent_hover)))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(pal.active_button_fg))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.submit_quote_post(pid.clone(), cx);
                            }),
                        )
                        .child(tr_str(lang, "发布引用", "Publish Quote")),
                ),
        )
        .into_any_element()
}
