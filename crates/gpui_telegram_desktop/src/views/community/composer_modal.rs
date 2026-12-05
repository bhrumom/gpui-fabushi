//! Bluesky Multi-Post `Composer` + First-Class AI Bot Compose Tools (`BSKY-F25`):
//! Live 300-grapheme UAX #29 `CharProgress` ring (`#E60000` pie when >300, 1000-grapheme drafts),
//! `@mention` (Humans + AI Bots) & `#tag` autocomplete, auto-detected Link Card, `+` multi-post
//! threads (`1/N`), up to 4 images + 2000-char ALT + video/GIF, Threadgate & Postgate controls,
//! Self-Labels (`sexual`/`nudity`/`porn`/`graphic-media`), Language picker, Drafts, and AI Bot tools.

use std::collections::HashSet;
use std::time::{SystemTime, UNIX_EPOCH};

use atproto_core::lexicon::app_bsky::richtext::FacetFeature;
use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_community::{validate_create_post_request, DeterministicBotResponder};
use gpui_telegram_proto::community_contracts::{
    ActorKind, AutoModActionKind, CommunityActorDto, CommunityPostDto, CreatePollInputDto,
    CreatePostRequest, CreateThreadPartDto, FeedRequestDto, FeedSort, FeedTab, LinkPreviewDto,
    PostFormat, PostMediaAttachmentDto, PostStatus, SubCommunityDto, UpdatePostRequest,
    VerifiedTier,
};

use crate::i18n::tr_str;
use crate::theme::{tg_icon, IconName, TdesktopThemePalette};
use crate::views::app_shell::modal_container::{
    macos_modal_backdrop_rgba, macos_modal_card, macos_primary_pill_btn, macos_secondary_pill_btn,
};
use crate::views::composer::formatting_bar::{FormattingBar, TextStyleKind};
use crate::views::composer::popups_ui::{render_formatting_toolbar, ComposerPopupAction};
use crate::views::stage::entities_render::render_rich_message_body;

use super::shared_widgets::{
    format_relative_time, linkify_community_slugs, render_bsky_user_avatar, render_flair_chip,
    render_input_display, BlueskyPalette, BskyAvatarKind,
};
use super::state::{
    ActiveCommunityInput, BskyThreadgateConfig, CommunityModal, CommunityPopover, CommunityRoute,
    CommunityWorkspaceAction, CommunityWorkspaceState, ComposerFormatTab, ComposerMediaDraft,
    ComposerModalState,
};
use super::workspace::{run_on_community_tokio, CommunityWorkspace};

/// Maximum UAX #29 graphemes for a published Bluesky post (`300`).
pub const BSKY_COMPOSER_MAX_GRAPHEMES: usize = 300;
/// Maximum UAX #29 graphemes permitted when saving a draft (`1000`).
pub const BSKY_COMPOSER_MAX_DRAFT_GRAPHEMES: usize = 1000;
/// Maximum image attachments in a Bluesky post gallery (`4`).
pub const BSKY_COMPOSER_MAX_GALLERY_IMAGES: usize = 4;
/// Maximum ALT text character count per media attachment (`2000`).
pub const BSKY_COMPOSER_MAX_ALT_TEXT: usize = 2000;
/// Canonical Bluesky over-300-grapheme warning pie fill hex (`#E60000`).
pub const BSKY_COMPOSER_OVER_300_PIE_HEX: u32 = 0xE60000;
/// Supported ATProto composer self-label values.
pub const BSKY_SELF_LABEL_VALUES: [&str; 4] = ["sexual", "nudity", "porn", "graphic-media"];
/// Supported Bluesky Threadgate rule identifiers.
pub const BSKY_THREADGATE_RULE_NAMES: [&str; 6] = [
    "everybody",
    "nobody",
    "mentioned",
    "followers",
    "following",
    "list",
];

/// Counts live Unicode UAX #29 extended grapheme clusters via `atproto_core::richtext::grapheme_len`.
pub fn bsky_composer_grapheme_count(text: &str) -> usize {
    atproto_core::richtext::grapheme_len(text)
}

/// Formats Bluesky multi-post thread numbering (e.g. `(0, 3) => "1/3"`).
pub fn bsky_composer_thread_numbering(part_index: usize, total_parts: usize) -> String {
    format!("{}/{}", part_index.saturating_add(1), total_parts.max(1))
}

/// Returns `true` only when adding another gallery image stays within `<= 4` images.
pub const fn bsky_composer_can_add_image(current_count: usize) -> bool {
    current_count < BSKY_COMPOSER_MAX_GALLERY_IMAGES
}

/// ATProto maximum UTF-8 byte length for a published Bluesky post (`PostRecord::MAX_TEXT_BYTES`).
pub const BSKY_COMPOSER_MAX_BYTES: usize = 3_000;
/// Maximum UTF-8 byte length for a Bluesky draft post.
pub const BSKY_COMPOSER_MAX_DRAFT_BYTES: usize = 10_000;

/// Validates a Bluesky post/draft before publish (`empty`, `>300`/`>1000` graphemes,
/// `>3000`/`>10000` UTF-8 bytes, `>4` images, missing required ALT text, and `>2000` char ALT text).
pub fn bsky_composer_validate_publish(
    text: &str,
    media: &[ComposerMediaDraft],
    require_alt: bool,
    is_draft: bool,
) -> Result<(), &'static str> {
    if media.len() > BSKY_COMPOSER_MAX_GALLERY_IMAGES {
        return Err("max_gallery_images_exceeded");
    }
    let attached: Vec<&ComposerMediaDraft> = media
        .iter()
        .filter(|m| !m.url_or_id.trim().is_empty())
        .collect();
    if text.trim().is_empty() && attached.is_empty() {
        return Err("empty_post");
    }
    let graphemes = bsky_composer_grapheme_count(text);
    let max_g = if is_draft {
        BSKY_COMPOSER_MAX_DRAFT_GRAPHEMES
    } else {
        BSKY_COMPOSER_MAX_GRAPHEMES
    };
    if graphemes > max_g {
        return Err(if is_draft {
            "over_1000_draft_graphemes"
        } else {
            "over_300_graphemes"
        });
    }
    let max_b = if is_draft {
        BSKY_COMPOSER_MAX_DRAFT_BYTES
    } else {
        BSKY_COMPOSER_MAX_BYTES
    };
    if text.len() > max_b {
        return Err(if is_draft {
            "over_10000_draft_bytes"
        } else {
            "over_3000_bytes"
        });
    }
    for m in attached {
        if require_alt && m.alt_text.trim().is_empty() {
            return Err("alt_text_required");
        }
        if m.alt_text.chars().count() > BSKY_COMPOSER_MAX_ALT_TEXT {
            return Err("alt_text_too_long");
        }
    }
    Ok(())
}

/// Strictly guards Act-As-Bot identity switching so non-owned bots are blocked in the UI.
pub fn bsky_composer_can_act_as_bot(actor_id: &str, owned_actor_ids: &HashSet<String>) -> bool {
    let trimmed = actor_id.trim();
    !trimmed.is_empty() && owned_actor_ids.contains(trimmed)
}

/// Extracts the first valid HTTP(S) URL from `text` via `atproto_core::richtext::extract_facets`.
pub fn bsky_detect_first_link_url(text: &str) -> Option<String> {
    atproto_core::richtext::extract_facets(text)
        .into_iter()
        .find_map(|f| {
            f.features.into_iter().find_map(|feat| match feat {
                FacetFeature::Link { uri } => Some(uri),
                _ => None,
            })
        })
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(1_700_000_000_000)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutocompleteKind {
    Mention,
    Hashtag,
    Community,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutocompleteSuggestion {
    pub kind: AutocompleteKind,
    pub insert_token: String,
    pub display_label: String,
    pub subtitle: String,
}

/// Detects an active `@mention`, `#hashtag`, or `c/community` token at the end of `body`
/// using strictly UTF-8 char-boundary-safe slicing (handles English + CJK + ATProto handles).
pub fn detect_autocomplete_trigger(body: &str) -> Option<(usize, AutocompleteKind, String)> {
    if body.is_empty() {
        return None;
    }
    let last_ch = body.chars().last()?;
    if last_ch.is_whitespace() {
        return None;
    }
    let token_start = body
        .char_indices()
        .rev()
        .find(|(_, c)| c.is_whitespace() || matches!(c, '(' | '[' | '{' | ',' | ';' | '：' | '，'))
        .map(|(idx, c)| idx + c.len_utf8())
        .unwrap_or(0);
    let token = body.get(token_start..)?;
    if let Some(rest) = token.strip_prefix('@') {
        if rest
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
        {
            return Some((token_start, AutocompleteKind::Mention, rest.to_lowercase()));
        }
    } else if let Some(rest) = token.strip_prefix('#') {
        if rest.chars().all(|c| c.is_alphanumeric() || c == '_') {
            return Some((token_start, AutocompleteKind::Hashtag, rest.to_lowercase()));
        }
    } else if let Some(rest) = token.strip_prefix("c/").or_else(|| token.strip_prefix("C/")) {
        if rest.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Some((token_start, AutocompleteKind::Community, rest.to_lowercase()));
        }
    }
    None
}

/// Pure state-level autocomplete computation shared by `compute_composer_autocomplete` and UI probes.
pub fn compute_composer_autocomplete_from_state(
    state: &CommunityWorkspaceState,
    lang: &str,
) -> Option<(usize, Vec<AutocompleteSuggestion>)> {
    if state.composer.autocomplete_dismissed {
        return None;
    }
    let (start_idx, kind, query) = detect_autocomplete_trigger(&state.composer.body)?;
    let mut items = Vec::new();
    match kind {
        AutocompleteKind::Mention => {
            let mut seen = HashSet::new();
            let mut pool: Vec<&CommunityActorDto> = Vec::new();
            if let Some(ids) = state.identities.as_ref() {
                pool.extend(ids.all_actors.iter());
                pool.extend(ids.bot_actors.iter());
                if let Some(h) = ids.human_actor.as_ref() {
                    pool.push(h);
                }
            }
            pool.extend(state.recommended_actors.iter());
            for a in pool {
                if !seen.insert(a.handle.to_lowercase()) {
                    continue;
                }
                if query.is_empty()
                    || a.handle.to_lowercase().contains(&query)
                    || a.display_name.to_lowercase().contains(&query)
                {
                    let subtitle = if a.actor_kind.is_bot_like() {
                        let model = a
                            .bot_model
                            .as_deref()
                            .or(a.bot_badge.as_deref())
                            .unwrap_or("AI Bot");
                        format!("{} · BOT ({model})", a.display_name)
                    } else {
                        a.display_name.clone()
                    };
                    items.push(AutocompleteSuggestion {
                        kind: AutocompleteKind::Mention,
                        insert_token: format!("@{} ", a.handle),
                        display_label: format!("@{}", a.handle),
                        subtitle,
                    });
                    if items.len() >= 6 {
                        break;
                    }
                }
            }
        }
        AutocompleteKind::Hashtag => {
            let mut seen = HashSet::new();
            for t in &state.trending {
                let raw = t.slug_or_tag.trim_start_matches('#');
                if raw.is_empty() || !seen.insert(raw.to_lowercase()) {
                    continue;
                }
                if query.is_empty() || raw.to_lowercase().contains(&query) {
                    items.push(AutocompleteSuggestion {
                        kind: AutocompleteKind::Hashtag,
                        insert_token: format!("#{raw} "),
                        display_label: format!("#{raw}"),
                        subtitle: if lang.starts_with("zh") {
                            format!("{} 篇帖子", t.posts_count_24h)
                        } else {
                            format!("{} posts", t.posts_count_24h)
                        },
                    });
                    if items.len() >= 6 {
                        break;
                    }
                }
            }
            if items.is_empty() && !query.is_empty() {
                items.push(AutocompleteSuggestion {
                    kind: AutocompleteKind::Hashtag,
                    insert_token: format!("#{query} "),
                    display_label: format!("#{query}"),
                    subtitle: tr_str(lang, "新建话题标签", "New hashtag").to_string(),
                });
            }
        }
        AutocompleteKind::Community => {
            for c in &state.communities {
                if query.is_empty()
                    || c.slug.to_lowercase().contains(&query)
                    || c.name.to_lowercase().contains(&query)
                {
                    items.push(AutocompleteSuggestion {
                        kind: AutocompleteKind::Community,
                        insert_token: format!("c/{} ", c.slug),
                        display_label: format!("c/{}", c.slug),
                        subtitle: c.name.clone(),
                    });
                    if items.len() >= 6 {
                        break;
                    }
                }
            }
        }
    }
    if items.is_empty() {
        None
    } else {
        Some((start_idx, items))
    }
}

pub fn compute_composer_autocomplete(ws: &CommunityWorkspace) -> Option<(usize, Vec<AutocompleteSuggestion>)> {
    compute_composer_autocomplete_from_state(&ws.state, ws.language_id.as_str())
}

fn apply_markdown_format_snippet(body: &mut String, kind: TextStyleKind) {
    let snippet = match kind {
        TextStyleKind::Bold => "**bold text**",
        TextStyleKind::Italic => "*italic text*",
        TextStyleKind::Underline => "__underlined__",
        TextStyleKind::Strikethrough => "~~strikethrough~~",
        TextStyleKind::Monospace => "`inline_code`",
        TextStyleKind::Spoiler => "||spoiler text||",
        TextStyleKind::Link => "[link label](https://example.com)",
        TextStyleKind::Blockquote => "> quoted text",
        TextStyleKind::PreCode => "```\ncode block\n```",
        TextStyleKind::ClearFormatting => "",
    };
    if !body.is_empty() && !body.ends_with([' ', '\n']) {
        body.push(' ');
    }
    body.push_str(snippet);
}

/// Strictly validates an HTTP(S) Link URL (rejects hostless, empty-authority like `https:///no-host`,
/// whitespace, or control chars) and returns its parsed host domain on success.
pub fn validate_composer_link_url(raw: &str) -> Result<String, &'static str> {
    let url = raw.trim();
    if url.is_empty() || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("invalid_chars");
    }
    let after_scheme = if url
        .as_bytes()
        .get(..8)
        .is_some_and(|b| b.eq_ignore_ascii_case(b"https://"))
    {
        &url[8..]
    } else if url
        .as_bytes()
        .get(..7)
        .is_some_and(|b| b.eq_ignore_ascii_case(b"http://"))
    {
        &url[7..]
    } else {
        return Err("invalid_scheme");
    };
    if after_scheme.is_empty() || after_scheme.starts_with(['/', '?', '#', '\\']) {
        return Err("missing_host");
    }
    let authority = after_scheme.split(['/', '?', '#', '\\']).next().unwrap_or("");
    if authority.is_empty() {
        return Err("missing_host");
    }
    let parsed = reqwest::Url::parse(url).map_err(|_| "parse_error")?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("invalid_scheme");
    }
    let host = parsed
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or("missing_host")?;
    Ok(host.to_string())
}

/// Renders Bluesky's `30px` circular `CharProgress` ring via GPUI `canvas` + `PathBuilder`:
/// - `<= 300` graphemes: `primary_500` progress arc + remaining tabular count
/// - `> 300` graphemes: filled `#E60000` warning pie + negative tabular count.
pub fn render_bsky_char_progress_ring(grapheme_count: usize, bsky: &BlueskyPalette) -> Div {
    let remaining = BSKY_COMPOSER_MAX_GRAPHEMES as isize - grapheme_count as isize;
    let over_limit = remaining < 0;
    let ratio = (grapheme_count as f32 / BSKY_COMPOSER_MAX_GRAPHEMES as f32).clamp(0.0, 1.0);
    let track_hex = bsky.border_contrast_low;
    let arc_hex = if over_limit {
        BSKY_COMPOSER_OVER_300_PIE_HEX
    } else {
        bsky.primary_500
    };
    let text_hex = if over_limit {
        BSKY_COMPOSER_OVER_300_PIE_HEX
    } else if remaining <= 20 {
        bsky.negative_500
    } else {
        bsky.text_contrast_medium
    };

    div()
        .flex()
        .items_center()
        .gap(px(6.0))
        .child(
            div()
                .text_size(bsky.fs(12.5))
                .font_weight(if over_limit {
                    FontWeight::BOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(rgb(text_hex))
                .child(remaining.to_string()),
        )
        .child(
            div().w(px(30.0)).h(px(30.0)).flex_shrink_0().child(
                canvas(
                    |_bounds, _window, _cx| {},
                    move |bounds, _, window, _cx| {
                        let cx_pt = f32::from(bounds.origin.x) + f32::from(bounds.size.width) * 0.5;
                        let cy_pt = f32::from(bounds.origin.y) + f32::from(bounds.size.height) * 0.5;
                        let r = (f32::from(bounds.size.width).min(f32::from(bounds.size.height)) * 0.5 - 3.0)
                            .max(6.0);
                        let segs = 36usize;
                        let start_angle = -std::f32::consts::FRAC_PI_2;
                        let pt_at = |a: f32| point(px(cx_pt + r * a.cos()), px(cy_pt + r * a.sin()));

                        // Track circle
                        let mut track = PathBuilder::stroke(px(2.5));
                        for i in 0..=segs {
                            let a = start_angle + (i as f32 / segs as f32) * std::f32::consts::TAU;
                            let p = pt_at(a);
                            if i == 0 {
                                track.move_to(p);
                            } else {
                                track.line_to(p);
                            }
                        }
                        if let Ok(path) = track.build() {
                            window.paint_path(path, Hsla::from(rgb(track_hex)));
                        }

                        if over_limit {
                            // Filled #E60000 warning pie when > 300 graphemes
                            let mut pie = PathBuilder::fill();
                            pie.move_to(point(px(cx_pt), px(cy_pt)));
                            for i in 0..=segs {
                                let a = start_angle + (i as f32 / segs as f32) * std::f32::consts::TAU;
                                pie.line_to(pt_at(a));
                            }
                            pie.close();
                            if let Ok(path) = pie.build() {
                                window.paint_path(path, Hsla::from(rgb(BSKY_COMPOSER_OVER_300_PIE_HEX)));
                            }
                        } else if ratio > 0.001 {
                            // Progress arc in primary_500
                            let steps = ((segs as f32 * ratio).ceil() as usize).max(2);
                            let mut arc = PathBuilder::stroke(px(2.5));
                            for i in 0..=steps {
                                let frac = i as f32 / steps as f32;
                                let a = start_angle + frac * ratio * std::f32::consts::TAU;
                                let p = pt_at(a);
                                if i == 0 {
                                    arc.move_to(p);
                                } else {
                                    arc.line_to(p);
                                }
                            }
                            if let Ok(path) = arc.build() {
                                window.paint_path(path, Hsla::from(rgb(arc_hex)));
                            }
                        }
                    },
                )
                .size_full(),
            ),
        )
}

impl CommunityWorkspace {
    pub fn open_composer_modal(
        &mut self,
        initial_community: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.state.composer.submitting {
            return;
        }
        let mut st = ComposerModalState::default();
        st.community_slug = initial_community;
        self.state.composer = st;
        self.state.active_popover = None;
        self.state.active_modal = Some(CommunityModal::Composer);
        self.state.focus_input(ActiveCommunityInput::ComposerBody);
        self.load_composer_drafts(cx);
        cx.notify();
    }

    pub fn open_composer_from_quick_post(&mut self, cx: &mut Context<Self>) {
        if self.state.composer.submitting {
            return;
        }
        let mut st = ComposerModalState::default();
        st.title = self.state.quick_post_title.clone();
        st.body = self.state.quick_post_body.clone();
        st.community_slug = self.state.quick_post_community.clone();
        if !st.title.trim().is_empty() {
            st.tab = ComposerFormatTab::Article;
        }
        self.state.composer = st;
        self.state.active_popover = None;
        self.state.active_modal = Some(CommunityModal::Composer);
        self.state.focus_input(ActiveCommunityInput::ComposerBody);
        self.load_composer_drafts(cx);
        cx.notify();
    }

    pub fn open_composer_quote(&mut self, origin: CommunityPostDto, cx: &mut Context<Self>) {
        if self.state.composer.submitting {
            return;
        }
        let mut st = ComposerModalState::default();
        st.tab = ComposerFormatTab::Quote;
        st.quoted_post_id = Some(origin.post_id.clone());
        st.community_slug = origin.community_slug.clone();
        st.origin_preview = Some(origin);
        self.state.composer = st;
        self.state.active_popover = None;
        self.state.active_modal = Some(CommunityModal::Composer);
        self.state.focus_input(ActiveCommunityInput::ComposerBody);
        cx.notify();
    }

    pub fn open_composer_crosspost(&mut self, origin: CommunityPostDto, cx: &mut Context<Self>) {
        if self.state.composer.submitting {
            return;
        }
        let mut st = ComposerModalState::default();
        st.tab = ComposerFormatTab::Crosspost;
        st.crosspost_of_id = Some(origin.post_id.clone());
        st.title = origin.title.clone().unwrap_or_default();
        st.origin_preview = Some(origin);
        self.state.composer = st;
        self.state.active_popover = None;
        self.state.active_modal = Some(CommunityModal::Composer);
        self.state.focus_input(ActiveCommunityInput::ComposerTitle);
        cx.notify();
    }

    pub fn open_composer_edit(&mut self, post: CommunityPostDto, cx: &mut Context<Self>) {
        if self.state.composer.submitting {
            return;
        }
        let mut st = ComposerModalState::default();
        st.editing_post_id = Some(post.post_id.clone());
        st.tab = match post.format {
            PostFormat::Article => ComposerFormatTab::Article,
            PostFormat::Media => ComposerFormatTab::Media,
            PostFormat::Link => ComposerFormatTab::Link,
            PostFormat::Poll => ComposerFormatTab::Poll,
            PostFormat::Quote => ComposerFormatTab::Quote,
            PostFormat::Crosspost => ComposerFormatTab::Crosspost,
            _ => ComposerFormatTab::Micro,
        };
        st.community_slug = post.community_slug.clone();
        st.flair = post.flair.clone();
        st.title = post.title.clone().unwrap_or_default();
        st.body = post.body.clone();
        st.is_nsfw = post.is_nsfw;
        st.is_spoiler = post.is_spoiler;
        st.co_author_bot_id = post.co_author_actor_id.clone();
        if !post.media.is_empty() {
            st.media_items = post
                .media
                .iter()
                .map(|m| ComposerMediaDraft {
                    url_or_id: m.url.clone().unwrap_or_else(|| m.media_id.clone()),
                    kind: if m.kind.trim().is_empty() {
                        "image".to_string()
                    } else {
                        m.kind.clone()
                    },
                    alt_text: m.alt_text.clone().unwrap_or_default(),
                })
                .collect();
        }
        if let Some(ref lp) = post.link_preview {
            st.link_url = lp.url.clone();
            st.link_title = lp.title.clone();
            st.link_description = lp.description.clone().unwrap_or_default();
        }
        if let Some(ref poll) = post.poll {
            st.poll_question = poll.question.clone();
            let mut opts: Vec<String> = poll.options.iter().map(|o| o.text.clone()).collect();
            while opts.len() < 2 {
                opts.push(String::new());
            }
            st.poll_options = opts;
            st.poll_multi_select = poll.multi_select;
            if poll.expires_at_ms > post.created_at_ms {
                st.poll_duration_secs =
                    ((poll.expires_at_ms - post.created_at_ms) / 1000).clamp(300, 2_592_000);
            }
        }
        st.quoted_post_id = post.quoted_post_id.clone();
        st.crosspost_of_id = post.crosspost_of_id.clone();
        let origin_id = post
            .quoted_post_id
            .as_deref()
            .or(post.crosspost_of_id.as_deref());
        st.origin_preview = origin_id.and_then(|oid| self.state.find_post(oid).cloned());
        if let Some(ts) = post.scheduled_at_ms {
            let mins = ((ts - now_unix_ms()) / 60_000).max(5);
            st.schedule_enabled = post.status == PostStatus::Scheduled;
            st.schedule_offset_mins = mins;
            st.schedule_minutes_input = mins.to_string();
        }
        self.state.composer = st;
        self.state.active_popover = None;
        self.state.active_modal = Some(CommunityModal::Composer);
        self.state.focus_input(ActiveCommunityInput::ComposerBody);
        cx.notify();
    }

    pub fn close_composer_modal(&mut self, cx: &mut Context<Self>) {
        if self.state.active_modal == Some(CommunityModal::Composer) {
            self.state.active_modal = None;
        }
        if self.state.active_input.is_composer_input() {
            self.state.blur_input();
        }
        cx.notify();
    }

    pub fn set_composer_tab(&mut self, tab: ComposerFormatTab, cx: &mut Context<Self>) {
        if self.state.composer.editing_post_id.is_some() {
            return;
        }
        self.state.composer.tab = tab;
        self.state.composer.validation_error = None;
        if tab == ComposerFormatTab::Media && self.state.composer.media_items.is_empty() {
            self.state.composer.media_items.push(ComposerMediaDraft::default());
        }
        if tab == ComposerFormatTab::Poll && self.state.composer.poll_options.len() < 2 {
            while self.state.composer.poll_options.len() < 2 {
                self.state.composer.poll_options.push(String::new());
            }
        }
        if tab == ComposerFormatTab::Thread && self.state.composer.thread_parts.is_empty() {
            self.state.composer.thread_parts.push(String::new());
        }
        cx.notify();
    }

    pub fn apply_composer_autocomplete(
        &mut self,
        replace_start: usize,
        insert_token: String,
        cx: &mut Context<Self>,
    ) {
        if replace_start <= self.state.composer.body.len()
            && self.state.composer.body.is_char_boundary(replace_start)
        {
            self.state.composer.body.truncate(replace_start);
            self.state.composer.body.push_str(&insert_token);
            self.state.composer.autocomplete_dismissed = false;
            self.state.composer.validation_error = None;
            self.state.focus_input(ActiveCommunityInput::ComposerBody);
            cx.notify();
        }
    }

    pub fn apply_composer_format(&mut self, kind: TextStyleKind, cx: &mut Context<Self>) {
        if let Some(pos) = self.state.composer.active_formats.iter().position(|k| *k == kind) {
            self.state.composer.active_formats.remove(pos);
        } else {
            self.state.composer.active_formats.push(kind);
        }
        apply_markdown_format_snippet(&mut self.state.composer.body, kind);
        self.state.focus_input(ActiveCommunityInput::ComposerBody);
        cx.notify();
    }

    pub fn insert_composer_markdown_block(&mut self, snippet: &str, cx: &mut Context<Self>) {
        if !self.state.composer.body.is_empty() && !self.state.composer.body.ends_with('\n') {
            self.state.composer.body.push('\n');
        }
        self.state.composer.body.push_str(snippet);
        self.state.focus_input(ActiveCommunityInput::ComposerBody);
        cx.notify();
    }

    pub fn generate_bot_coauthor_suggestion(&mut self, cx: &mut Context<Self>) {
        let lang = self.language_id.clone();
        let bots = self.collect_composer_bots();
        let selected_bot = self
            .state
            .composer
            .co_author_bot_id
            .as_deref()
            .and_then(|bid| bots.iter().find(|b| b.actor_id == bid))
            .or_else(|| bots.first())
            .cloned();
        let Some(bot) = selected_bot else {
            self.emit_action(
                CommunityWorkspaceAction::ShowToast {
                    text: tr_str(&lang, "暂无可用的 Bot 协作者，请在「消息」中与 @BotFather 对话创建", "No Bot co-author available yet. Chat with @BotFather in Messages to create one.")
                        .to_string(),
                    is_error: true,
                },
                cx,
            );
            return;
        };
        self.state.composer.co_author_bot_id = Some(bot.actor_id.clone());
        let seed_title = if self.state.composer.title.trim().is_empty() {
            "Community Discussion".to_string()
        } else {
            self.state.composer.title.clone()
        };
        let seed_body = if self.state.composer.body.trim().is_empty() {
            self.state.composer.bot_prompt.trim().to_string()
        } else {
            self.state.composer.body.clone()
        };
        let prompt = if self.state.composer.bot_prompt.trim().is_empty() {
            format!("Co-author a clear insight on {seed_title}")
        } else {
            self.state.composer.bot_prompt.trim().to_string()
        };
        let synthetic_post = CommunityPostDto {
            post_id: "draft_coauthor".to_string(),
            community_id: None,
            community_slug: self.state.composer.community_slug.clone(),
            author_actor_id: self.state.active_actor_id.clone(),
            author_handle: self
                .state
                .active_actor()
                .map(|a| a.handle.clone())
                .unwrap_or_else(|| "author".to_string()),
            author_display_name: self
                .state
                .active_actor()
                .map(|a| a.display_name.clone())
                .unwrap_or_else(|| "Author".to_string()),
            author_kind: ActorKind::Human,
            author_verified_tier: VerifiedTier::None,
            author_bot_badge: None,
            author_avatar_media_id: None,
            author_avatar_shape: "classic".to_string(),
            author_avatar_color: "blue".to_string(),
            co_author_actor_id: Some(bot.actor_id.clone()),
            format: PostFormat::Article,
            status: PostStatus::Draft,
            title: Some(seed_title.clone()),
            body: if seed_body.is_empty() { seed_title } else { seed_body },
            flair: self.state.composer.flair.clone(),
            tags: Vec::new(),
            mentions: Vec::new(),
            media: Vec::new(),
            link_preview: None,
            poll: None,
            quoted_post_id: None,
            quoted_post: None,
            reposted_post_id: None,
            reposted_post: None,
            crosspost_of_id: None,
            crosspost_origin: None,
            thread_root_id: None,
            parent_post_id: None,
            thread_index: 0,
            thread_total: 1,
            is_nsfw: false,
            is_spoiler: false,
            is_pinned: false,
            is_locked: false,
            is_removed: false,
            is_mod_distinguished: false,
            upvotes: 0,
            downvotes: 0,
            score: 0,
            likes_count: 0,
            reposts_count: 0,
            quotes_count: 0,
            comments_count: 0,
            bookmarks_count: 0,
            views_count: 0,
            awards: Vec::new(),
            viewer_vote: 0,
            viewer_liked: false,
            viewer_reposted: false,
            viewer_bookmarked: false,
            viewer_bookmark_folder: None,
            edit_history: Vec::new(),
            scheduled_at_ms: None,
            created_at_ms: now_unix_ms(),
            updated_at_ms: now_unix_ms(),
        };
        let draft_text = DeterministicBotResponder::generate_reply(
            &bot,
            &synthetic_post,
            &[],
            &prompt,
        )
        .unwrap_or_else(|| {
            format!(
                "**[Co-authored with @{}]** Key takeaway: break the discussion into verifiable claims, surface concrete benchmarks, and invite counterexamples.",
                bot.handle
            )
        });
        self.state.composer.bot_coauthor_suggestion = Some(draft_text);
        cx.notify();
    }

    pub(crate) fn collect_composer_bots(&self) -> Vec<CommunityActorDto> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        if let Some(ids) = self.state.identities.as_ref() {
            for b in &ids.bot_actors {
                if b.actor_kind.is_bot_like() && seen.insert(b.actor_id.clone()) {
                    out.push(b.clone());
                }
            }
            for a in &ids.all_actors {
                if a.actor_kind.is_bot_like() && seen.insert(a.actor_id.clone()) {
                    out.push(a.clone());
                }
            }
        }
        for a in &self.state.recommended_actors {
            if a.actor_kind.is_bot_like() && seen.insert(a.actor_id.clone()) {
                out.push(a.clone());
            }
        }
        out
    }

    pub fn load_composer_drafts(&mut self, cx: &mut Context<Self>) {
        let actor_id = self.state.active_actor_id.clone();
        if actor_id.is_empty() {
            return;
        }
        self.state.composer.drafts_gen = self.state.composer.drafts_gen.wrapping_add(1);
        let my_gen = self.state.composer.drafts_gen;
        self.state.composer.drafts_loading = true;
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let req = FeedRequestDto {
                tab: FeedTab::ActorPosts(actor_id),
                sort: FeedSort::New,
                limit: 100,
                ..Default::default()
            };
            let res = run_on_community_tokio(&handle, async move {
                facade.get_feed(&req).await
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                if this.state.composer.drafts_gen != my_gen {
                    return;
                }
                this.state.composer.drafts_loading = false;
                if let Ok(Ok(feed)) = res {
                    this.state.composer.drafts = feed
                        .items
                        .into_iter()
                        .map(|i| i.post)
                        .filter(|p| matches!(p.status, PostStatus::Draft | PostStatus::Scheduled))
                        .collect();
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn resume_draft_into_composer(&mut self, draft: CommunityPostDto, cx: &mut Context<Self>) {
        if self.state.composer.submitting {
            return;
        }
        let prev_drafts = self.state.composer.drafts.clone();
        self.open_composer_edit(draft, cx);
        self.state.composer.drafts = prev_drafts;
        self.state.composer.show_drafts_drawer = false;
        cx.notify();
    }

    pub fn publish_draft_now(&mut self, post_id: String, cx: &mut Context<Self>) {
        let req = UpdatePostRequest {
            status: Some(PostStatus::Published),
            ..Default::default()
        };
        let post_edit_entry = self
            .state
            .post_edit_entity_save_seq
            .entry(post_id.clone())
            .or_insert(0);
        *post_edit_entry = post_edit_entry.wrapping_add(1);
        let my_post_edit_seq = *post_edit_entry;
        let my_actor_gen = self.state.actor_switch_gen;
        let expected_actor_id = self.state.active_actor_id.clone();
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        let pid = post_id.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_community_tokio(&handle, async move {
                facade.update_post(&pid, &req).await
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                let is_latest_post_edit = this
                    .state
                    .post_edit_entity_save_seq
                    .get(&post_id)
                    .copied()
                    == Some(my_post_edit_seq);
                if this.state.actor_switch_gen != my_actor_gen
                    || this.state.active_actor_id != expected_actor_id
                {
                    if let Ok(Ok(updated)) = res {
                        if is_latest_post_edit {
                            this.state.patch_edited_post_metadata(&updated);
                        }
                        this.reload_routes_after_cross_actor_published_post(&updated, cx);
                    }
                    return;
                }
                match res {
                    Ok(Ok(updated)) => {
                        if is_latest_post_edit {
                            this.state.patch_edited_post_metadata(&updated);
                            this.state.composer.drafts.retain(|d| d.post_id != post_id);
                        }
                        let was_feed_loading =
                            this.state.feed_loading || this.state.feed_loading_more;
                        this.reload_detail_if_loading_post(&post_id, true, cx);
                        if this.state.composer.drafts_loading {
                            this.load_composer_drafts(cx);
                        }
                        let lang = this.language_id.clone();
                        this.emit_action(
                            CommunityWorkspaceAction::ShowToast {
                                text: tr_str(&lang, "草稿已立即发布！", "Draft published!").to_string(),
                                is_error: false,
                            },
                            cx,
                        );
                        if !was_feed_loading {
                            this.load_feed(cx);
                        }
                    }
                    Ok(Err(e)) => {
                        this.emit_action(
                            CommunityWorkspaceAction::ShowToast { text: e.to_string(), is_error: true },
                            cx,
                        );
                    }
                    Err(_) => {}
                }
            });
        })
        .detach();
    }

    fn resolve_community_for_composer(&self, slug: &str) -> Option<SubCommunityDto> {
        let target = slug.trim();
        if target.is_empty() {
            return None;
        }
        if let Some(det) = self.state.community_detail.as_ref() {
            if det.community.slug.eq_ignore_ascii_case(target) {
                return Some(det.community.clone());
            }
        }
        self.state
            .communities
            .iter()
            .find(|cm| cm.slug.eq_ignore_ascii_case(target))
            .cloned()
    }

    /// Builds and pre-validates a [`CreatePostRequest`] from `self.state.composer`.
    pub fn build_composer_create_request(
        &self,
        requested_status: PostStatus,
        now_ms: i64,
    ) -> Result<CreatePostRequest, String> {
        let c = &self.state.composer;
        let lang = self.language_id.as_str();

        // Community bot policy guard (prefers freshest community_detail before cached list)
        if let Some(slug) = c.community_slug.as_deref() {
            let is_bot_actor = self
                .state
                .active_actor()
                .is_some_and(|a| a.actor_kind.is_bot_like());
            if is_bot_actor {
                let disallows_bots = self
                    .resolve_community_for_composer(slug)
                    .is_some_and(|cm| !cm.allow_bots);
                if disallows_bots {
                    return Err(tr_str(
                        lang,
                        "所选社区禁止 Bot 发帖 (allow_bots = false)，请切换为人类身份或更换社区。",
                        "Selected community disallows Bots (allow_bots = false). Switch to Human identity or choose another c/.",
                    )
                    .to_string());
                }
            }
        }

        let scheduled_at_ms = if requested_status == PostStatus::Scheduled {
            let parsed_mins = c.schedule_minutes_input.trim().parse::<i64>().unwrap_or(0);
            if parsed_mins <= 0 {
                return Err(tr_str(
                    lang,
                    "定时发布时间必须在未来（请设置大于 0 分钟的延后时间）。",
                    "Scheduled publish time must be in the future (minutes > 0).",
                )
                .to_string());
            }
            let ts = now_ms.saturating_add(parsed_mins.saturating_mul(60_000));
            if ts <= now_ms {
                return Err(tr_str(
                    lang,
                    "定时发布时间不能早于当前时间。",
                    "Scheduled timestamp cannot be in the past.",
                )
                .to_string());
            }
            Some(ts)
        } else {
            None
        };

        let format = match c.tab {
            ComposerFormatTab::Micro | ComposerFormatTab::Thread => PostFormat::Micro,
            ComposerFormatTab::Article => PostFormat::Article,
            ComposerFormatTab::Media => PostFormat::Media,
            ComposerFormatTab::Link => PostFormat::Link,
            ComposerFormatTab::Poll => PostFormat::Poll,
            ComposerFormatTab::Crosspost => PostFormat::Crosspost,
            ComposerFormatTab::Quote => PostFormat::Quote,
        };

        let media: Vec<PostMediaAttachmentDto> = if c.tab == ComposerFormatTab::Media {
            c.media_items
                .iter()
                .enumerate()
                .filter(|(_, m)| !m.url_or_id.trim().is_empty())
                .map(|(i, m)| {
                    let raw = m.url_or_id.trim().to_string();
                    let is_url = raw.starts_with("http://")
                        || raw.starts_with("https://")
                        || raw.starts_with("file://");
                    PostMediaAttachmentDto {
                        media_id: if is_url { format!("media_{i}") } else { raw.clone() },
                        kind: if m.kind.trim().is_empty() { "image".to_string() } else { m.kind.clone() },
                        url: if is_url { Some(raw) } else { None },
                        thumbnail_url: None,
                        alt_text: Some(m.alt_text.trim().to_string()).filter(|s| !s.is_empty()),
                        width: None,
                        height: None,
                        duration_secs: None,
                    }
                })
                .collect()
        } else {
            Vec::new()
        };

        let link_preview = if c.tab == ComposerFormatTab::Link {
            let url = c.link_url.trim();
            let domain = validate_composer_link_url(url).map_err(|_| {
                tr_str(
                    lang,
                    "请输入有效的 http:// 或 https:// 链接地址（需包含有效主机名且不能含空白字符）。",
                    "Please enter a valid http:// or https:// URL with a non-empty host and no whitespace.",
                )
                .to_string()
            })?;
            let title = if c.link_title.trim().is_empty() {
                domain.clone()
            } else {
                c.link_title.trim().to_string()
            };
            Some(LinkPreviewDto {
                url: url.to_string(),
                domain,
                title,
                description: Some(c.link_description.trim().to_string()).filter(|s| !s.is_empty()),
                image_url: None,
            })
        } else {
            None
        };

        let poll = if c.tab == ComposerFormatTab::Poll {
            if !(2..=6).contains(&c.poll_options.len()) {
                return Err(tr_str(
                    lang,
                    "投票需包含 2 至 6 个选项。",
                    "Polls must have between 2 and 6 options.",
                )
                .to_string());
            }
            let mut opts = Vec::with_capacity(c.poll_options.len());
            for (idx, raw_opt) in c.poll_options.iter().enumerate() {
                let trimmed = raw_opt.trim();
                if trimmed.is_empty() {
                    return Err(format!(
                        "{} #{}",
                        tr_str(lang, "投票选项不能为空：选项", "Poll option cannot be empty: option"),
                        idx + 1
                    ));
                }
                opts.push(trimmed.to_string());
            }
            Some(CreatePollInputDto {
                question: c.poll_question.trim().to_string(),
                options: opts,
                multi_select: c.poll_multi_select,
                duration_secs: c.poll_duration_secs.clamp(300, 2_592_000),
            })
        } else {
            None
        };

        let thread_parts = if c.tab == ComposerFormatTab::Thread {
            if c.thread_parts.is_empty() {
                return Err(tr_str(
                    lang,
                    "串贴至少需要 2 节内容，请添加后续分节。",
                    "A thread requires at least 2 parts. Add a follow-up segment.",
                )
                .to_string());
            }
            let mut parts = Vec::new();
            for (idx, part_body) in c.thread_parts.iter().enumerate() {
                let trimmed = part_body.trim();
                if trimmed.is_empty() {
                    return Err(format!(
                        "{} {}/{}",
                        tr_str(lang, "串贴分节不能为空：第", "Thread segment cannot be empty: part"),
                        idx + 2,
                        c.thread_parts.len() + 1
                    ));
                }
                parts.push(CreateThreadPartDto {
                    body: trimmed.to_string(),
                    media: Vec::new(),
                    link_preview: None,
                });
            }
            parts
        } else {
            Vec::new()
        };

        let req = CreatePostRequest {
            community_slug: c.community_slug.clone(),
            format,
            title: Some(c.title.trim().to_string()).filter(|s| !s.is_empty()),
            body: c.body.trim().to_string(),
            flair: c.flair.clone(),
            tags: Vec::new(),
            media,
            link_preview,
            poll,
            quoted_post_id: if c.tab == ComposerFormatTab::Quote {
                c.quoted_post_id.clone()
            } else {
                None
            },
            reposted_post_id: None,
            crosspost_of_id: if c.tab == ComposerFormatTab::Crosspost {
                c.crosspost_of_id.clone()
            } else {
                None
            },
            thread_parts,
            co_author_actor_id: c.co_author_bot_id.clone(),
            is_nsfw: c.is_nsfw,
            is_spoiler: c.is_spoiler,
            status: requested_status,
            scheduled_at_ms,
        };
        validate_create_post_request(&req, now_ms).map_err(|e| e.to_string())?;
        Ok(req)
    }

    pub fn submit_composer(&mut self, requested_status: PostStatus, cx: &mut Context<Self>) {
        if self.state.composer.submitting {
            return;
        }
        let now_ms = now_unix_ms();
        if let Some(edit_id) = self.state.composer.editing_post_id.clone() {
            let lang = self.language_id.clone();
            let body = self.state.composer.body.trim().to_string();
            let body_chars = body.chars().count();
            let title = Some(self.state.composer.title.trim().to_string()).filter(|s| !s.is_empty());
            if title.as_ref().is_some_and(|t| t.chars().count() > 300) {
                self.state.composer.validation_error = Some(
                    tr_str(
                        &lang,
                        "帖子标题不能超过 300 个字符",
                        "Post title must be <= 300 characters",
                    )
                    .to_string(),
                );
                cx.notify();
                return;
            }
            if body_chars > 40_000 {
                self.state.composer.validation_error = Some(
                    tr_str(
                        &lang,
                        "帖子正文超过最大长度限制 (40000 字符)",
                        "Post body exceeds maximum length (40000 characters)",
                    )
                    .to_string(),
                );
                cx.notify();
                return;
            }
            match self.state.composer.tab {
                ComposerFormatTab::Article => {
                    if title.is_none() || body.is_empty() {
                        self.state.composer.validation_error = Some(
                            tr_str(
                                &lang,
                                "长文必须包含非空标题和正文",
                                "Article posts require both a non-empty title and body",
                            )
                            .to_string(),
                        );
                        cx.notify();
                        return;
                    }
                }
                ComposerFormatTab::Micro | ComposerFormatTab::Thread => {
                    if body.is_empty() || body_chars > 2000 {
                        self.state.composer.validation_error = Some(
                            tr_str(
                                &lang,
                                "短帖正文需为 1–2000 个字符",
                                "Micro post body must be 1–2000 characters",
                            )
                            .to_string(),
                        );
                        cx.notify();
                        return;
                    }
                }
                ComposerFormatTab::Quote => {
                    if body.is_empty() {
                        self.state.composer.validation_error = Some(
                            tr_str(
                                &lang,
                                "引用帖正文不能为空",
                                "Quote post commentary cannot be empty",
                            )
                            .to_string(),
                        );
                        cx.notify();
                        return;
                    }
                }
                ComposerFormatTab::Media
                | ComposerFormatTab::Link
                | ComposerFormatTab::Poll
                | ComposerFormatTab::Crosspost => {
                    let has_payload = match self.state.composer.tab {
                        ComposerFormatTab::Media => self
                            .state
                            .composer
                            .media_items
                            .iter()
                            .any(|m| !m.url_or_id.trim().is_empty()),
                        ComposerFormatTab::Link => !self.state.composer.link_url.trim().is_empty(),
                        ComposerFormatTab::Poll => {
                            !self.state.composer.poll_question.trim().is_empty()
                        }
                        ComposerFormatTab::Crosspost => {
                            self.state.composer.crosspost_of_id.is_some()
                        }
                        _ => false,
                    };
                    if body.is_empty() && title.is_none() && !has_payload {
                        self.state.composer.validation_error = Some(
                            tr_str(
                                &lang,
                                "标题和正文不能同时为空",
                                "Title and body cannot both be empty",
                            )
                            .to_string(),
                        );
                        cx.notify();
                        return;
                    }
                }
            }
            let scheduled_at_ms = if requested_status == PostStatus::Scheduled {
                let mins = self
                    .state
                    .composer
                    .schedule_minutes_input
                    .trim()
                    .parse::<i64>()
                    .unwrap_or(0);
                if mins <= 0 {
                    self.state.composer.validation_error = Some(
                        tr_str(&lang, "定时时间必须大于 0 分钟", "Schedule minutes must be > 0")
                            .to_string(),
                    );
                    cx.notify();
                    return;
                }
                let ts = now_ms.saturating_add(mins.saturating_mul(60_000));
                if ts <= now_ms {
                    self.state.composer.validation_error = Some(
                        tr_str(&lang, "定时发布时间必须在未来", "Scheduled timestamp must be in the future")
                            .to_string(),
                    );
                    cx.notify();
                    return;
                }
                Some(ts)
            } else {
                None
            };
            let req = UpdatePostRequest {
                title,
                body: Some(body),
                flair: self.state.composer.flair.clone(),
                is_nsfw: Some(self.state.composer.is_nsfw),
                is_spoiler: Some(self.state.composer.is_spoiler),
                status: Some(requested_status),
                scheduled_at_ms,
            };
            self.state.composer.submitting = true;
            self.state.composer.validation_error = None;
            let post_edit_entry = self
                .state
                .post_edit_entity_save_seq
                .entry(edit_id.clone())
                .or_insert(0);
            *post_edit_entry = post_edit_entry.wrapping_add(1);
            let my_post_edit_seq = *post_edit_entry;
            let edit_id_cb = edit_id.clone();
            let my_actor_gen = self.state.actor_switch_gen;
            let expected_actor_id = self.state.active_actor_id.clone();
            let facade = self.facade.clone();
            let handle = facade.runtime_handle().clone();
            cx.notify();
            cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                let res = run_on_community_tokio(&handle, async move {
                    facade.update_post(&edit_id, &req).await
                })
                .await;
                let _ = weak.update(app, |this, cx| {
                    let is_latest_post_edit = this
                        .state
                        .post_edit_entity_save_seq
                        .get(&edit_id_cb)
                        .copied()
                        == Some(my_post_edit_seq);
                    if this.state.actor_switch_gen != my_actor_gen
                        || this.state.active_actor_id != expected_actor_id
                    {
                        if let Ok(Ok(updated)) = res {
                            if is_latest_post_edit {
                                this.state.patch_edited_post_metadata(&updated);
                            }
                            this.reload_detail_if_loading_post(&updated.post_id, true, cx);
                            cx.notify();
                        }
                        return;
                    }
                    this.state.composer.submitting = false;
                    let lang = this.language_id.clone();
                    match res {
                        Ok(Ok(updated)) => {
                            let updated_pid = updated.post_id.clone();
                            if is_latest_post_edit {
                                this.state.patch_edited_post_metadata(&updated);
                            }
                            let was_feed_loading =
                                this.state.feed_loading || this.state.feed_loading_more;
                            this.reload_detail_if_loading_post(&updated_pid, true, cx);
                            if this.state.composer.drafts_loading
                                || this.state.composer.show_drafts_drawer
                            {
                                this.load_composer_drafts(cx);
                            }
                            this.close_composer_modal(cx);
                            this.emit_action(
                                CommunityWorkspaceAction::ShowToast {
                                    text: tr_str(&lang, "帖子已保存！", "Post saved!").to_string(),
                                    is_error: false,
                                },
                                cx,
                            );
                            if !was_feed_loading {
                                this.load_feed(cx);
                            }
                        }
                        Ok(Err(e)) => {
                            this.state.composer.validation_error = Some(e.to_string());
                            cx.notify();
                        }
                        Err(e) => {
                            this.state.composer.validation_error = Some(e);
                            cx.notify();
                        }
                    }
                });
            })
            .detach();
            return;
        }

        let req = match self.build_composer_create_request(requested_status, now_ms) {
            Ok(r) => r,
            Err(err) => {
                self.state.composer.validation_error = Some(err);
                cx.notify();
                return;
            }
        };
        self.state.composer.submitting = true;
        self.state.composer.validation_error = None;
        let my_actor_gen = self.state.actor_switch_gen;
        let expected_actor_id = self.state.active_actor_id.clone();
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        cx.notify();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_community_tokio(&handle, async move {
                facade.create_post(&req).await
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                if this.state.actor_switch_gen != my_actor_gen
                    || this.state.active_actor_id != expected_actor_id
                {
                    if let Ok(Ok(resp)) = res {
                        if requested_status == PostStatus::Published {
                            this.reload_routes_after_cross_actor_published_post(&resp.post, cx);
                        }
                    }
                    return;
                }
                this.state.composer.submitting = false;
                let lang = this.language_id.clone();
                match res {
                    Ok(Ok(resp)) => {
                        let toast = match requested_status {
                            PostStatus::Draft => tr_str(&lang, "草稿已保存", "Draft saved").to_string(),
                            PostStatus::Scheduled => {
                                tr_str(&lang, "定时帖子已排期", "Post scheduled").to_string()
                            }
                            _ => match resp.automod_action {
                                AutoModActionKind::FlagForReview => resp.automod_note.unwrap_or_else(|| {
                                    tr_str(&lang, "已发布并进入社区版务复核队列", "Published & flagged for mod review")
                                        .to_string()
                                }),
                                AutoModActionKind::Remove => resp.automod_note.unwrap_or_else(|| {
                                    tr_str(&lang, "内容被 AutoMod 规则拦截", "Blocked by AutoMod rule")
                                        .to_string()
                                }),
                                _ => tr_str(&lang, "帖子已发布到社区！", "Post published to Community!")
                                    .to_string(),
                            },
                        };
                        this.state.quick_post_title.clear();
                        this.state.quick_post_body.clear();
                        this.close_composer_modal(cx);
                        this.emit_action(
                            CommunityWorkspaceAction::ShowToast {
                                text: toast,
                                is_error: resp.automod_action == AutoModActionKind::Remove,
                            },
                            cx,
                        );
                        if requested_status == PostStatus::Published {
                            this.load_feed(cx);
                            if let Some(slug) = resp.post.community_slug.clone() {
                                let viewing_comm = matches!(
                                    &this.state.route,
                                    CommunityRoute::CommunityPage(s) if s.eq_ignore_ascii_case(&slug)
                                ) || this
                                    .state
                                    .community_detail
                                    .as_ref()
                                    .is_some_and(|d| d.community.slug.eq_ignore_ascii_case(&slug));
                                if viewing_comm {
                                    this.load_community_page(slug, cx);
                                }
                            }
                        }
                        if this.state.composer.drafts_loading
                            || this.state.composer.show_drafts_drawer
                        {
                            this.load_composer_drafts(cx);
                        }
                    }
                    Ok(Err(e)) => {
                        this.state.composer.validation_error = Some(e.to_string());
                        cx.notify();
                    }
                    Err(e) => {
                        this.state.composer.validation_error = Some(e);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }
}

pub fn render_composer_modal(
    ws: &CommunityWorkspace,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let body = ws.state.quick_post_body.clone();
    div()
        .id("community-composer-modal")
        .p(px(20.0))
        .rounded(px(14.0))
        .bg(rgb(pal.modal_bg))
        .border_1()
        .border_color(rgb(pal.border_fg))
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(
            div()
                .text_size(px(15.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(pal.text_primary))
                .child(tr_str(&ws.language_id, "发布社区内容", "Compose Community Post")),
        )
        .child(
            div()
                .p(px(10.0))
                .rounded(px(8.0))
                .bg(rgb(pal.card_bg))
                .text_size(px(13.0))
                .text_color(rgb(pal.text_primary))
                .child(if body.is_empty() {
                    tr_str(&ws.language_id, "写点什么…", "What's happening?").to_string()
                } else {
                    body
                }),
        )
        .child(
            div()
                .flex()
                .gap(px(8.0))
                .child(
                    div()
                        .id("community-composer-close")
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(8.0))
                        .bg(rgb(pal.card_bg))
                        .cursor_pointer()
                        .text_size(px(12.0))
                        .text_color(rgb(pal.text_secondary))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.close_composer_modal(cx);
                        }))
                        .child(tr_str(&ws.language_id, "取消", "Cancel")),
                ),
        )
        .into_any_element()
}
