//! Feature BSKY-F26 / F20-Profile — Bluesky `ProfileScreen` for Standard, Labeler, and
//! First-Class AI Bot `@handle` profiles (150px 3:1 banner, 90px overlapping avatar in 94px cutout
//! frame at top:104px left:10px, 12px labeler radius, #E91646 live ring, ⚠Invalid Handle,
//! RichText bio, blocked profile isolation, 20-labeler cap + CantSubscribePrompt, dynamic tabs,
//! Telegram DM bridge, and UAX #29 64/256/20 grapheme Edit Profile modal).

use std::collections::HashSet;

use atproto_core::richtext::grapheme_len;
use atproto_core::syntax::Handle;
use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_client::net::api_atproto::{extract_bsky_facets, AcceptLabelerSpec};
use gpui_telegram_proto::community_contracts::{
    BotAutonomyMode, CommunityActorDto, CommunityPostDto, FeedItemDto, MuteBlockActionKind,
    MuteBlockRequest, MuteBlockTargetKind, PostStatus, UpdateCommunityActorRequest,
};
use gpui_telegram_proto::miniapp_contracts::GROK_AVATAR_SHAPES;

use crate::components::avatar::parse_fabushi_hex_color;
use crate::components::grok_bot_avatar::{
    render_grok_bot_avatar, GrokBotAvatarProps, GROK_COLOR_PALETTE,
};
use crate::i18n::tr_str;
use crate::theme::{tg_icon, IconName, TdesktopThemePalette};
use crate::views::app_shell::modal_container::{
    macos_modal_backdrop_rgba, macos_modal_card, macos_primary_pill_btn, macos_secondary_pill_btn,
};
use crate::views::stage::entities_render::render_rich_message_body;
use crate::views::stage::rich_meta::resolve_image_source;

use super::post_card::{
    bsky_slice_richtext_segments, render_post_card, BskyRichTextSegmentKind,
};
use super::shared_widgets::{
    format_compact_count, format_relative_time, linkify_community_slugs, render_bsky_profile_badges,
    render_bsky_user_avatar, render_empty_state, render_flair_chip, render_input_display,
    render_loading_skeleton, resolve_community_media_url, BlueskyPalette, BskyAvatarKind,
};
use super::state::{
    ActiveCommunityInput, ActorProfileTab, CommunityModal, CommunityRoute,
    CommunityWorkspaceAction, EditProfileDraft,
};
use super::workspace::{run_on_community_tokio, CommunityWorkspace};

/// Bluesky 3:1 desktop profile banner height (`150px`).
pub const BSKY_PROFILE_BANNER_HEIGHT_PX: f32 = 150.0;
/// Bluesky overlapping profile avatar diameter (`90px`).
pub const BSKY_PROFILE_AVATAR_PX: f32 = 90.0;
/// Bluesky profile avatar cutout frame diameter (`94px`, 2px `bsky.bg` ring).
pub const BSKY_PROFILE_AVATAR_FRAME_PX: f32 = 94.0;
/// Bluesky profile avatar cutout top offset over the `150px` banner (`104px`).
pub const BSKY_PROFILE_AVATAR_TOP_PX: f32 = 104.0;
/// Bluesky profile avatar cutout left inset (`10px`).
pub const BSKY_PROFILE_AVATAR_LEFT_PX: f32 = 10.0;
/// Bluesky Labeler rounded-square avatar corner radius (`12px`).
pub const BSKY_LABELER_AVATAR_RADIUS_PX: f32 = 12.0;
/// Bluesky live-actor avatar ring color (`#E91646`).
pub const BSKY_PROFILE_LIVE_RING_HEX: &str = "#E91646";
/// Bluesky live-actor avatar ring RGB hex literal (`0xE91646`).
pub const BSKY_PROFILE_LIVE_RING_RGB: u32 = 0xE91646;
/// Maximum subscribed ATProto moderation labelers per user (`20`).
pub const BSKY_LABELER_SUB_CAP: usize = 20;
/// Exact Bluesky invalid-handle warning badge (U+26A0, no variation selector, no space).
pub const BSKY_INVALID_HANDLE_BADGE: &str = "⚠Invalid Handle";
/// Maximum ATProto `app.bsky.actor.profile` `displayName` length in UAX #29 graphemes (`64`).
pub const BSKY_MAX_DISPLAY_NAME_G: usize = 64;
/// Maximum ATProto `app.bsky.actor.profile` `description` (bio) length in UAX #29 graphemes (`256`).
pub const BSKY_MAX_BIO_G: usize = 256;
/// Maximum ATProto `app.bsky.actor.profile` `pronouns` length in UAX #29 graphemes (`20`).
pub const BSKY_MAX_PRONOUNS_G: usize = 20;

/// Desktop geometry specification driving `render_actor_profile_view` (`BSKY-F26`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BskyProfileHeaderGeometry {
    pub banner_height_px: f32,
    pub avatar_px: f32,
    pub avatar_frame_px: f32,
    pub avatar_top_px: f32,
    pub avatar_left_px: f32,
    pub labeler_avatar_radius_px: f32,
    pub live_ring_hex: &'static str,
    pub live_ring_rgb: u32,
}

impl BskyProfileHeaderGeometry {
    pub const fn desktop_default() -> Self {
        Self {
            banner_height_px: BSKY_PROFILE_BANNER_HEIGHT_PX,
            avatar_px: BSKY_PROFILE_AVATAR_PX,
            avatar_frame_px: BSKY_PROFILE_AVATAR_FRAME_PX,
            avatar_top_px: BSKY_PROFILE_AVATAR_TOP_PX,
            avatar_left_px: BSKY_PROFILE_AVATAR_LEFT_PX,
            labeler_avatar_radius_px: BSKY_LABELER_AVATAR_RADIUS_PX,
            live_ring_hex: BSKY_PROFILE_LIVE_RING_HEX,
            live_ring_rgb: BSKY_PROFILE_LIVE_RING_RGB,
        }
    }
}

/// Profile archetype driving dynamic Bluesky tab resolution and avatar shape (`BSKY-F26`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BskyProfileKind {
    Standard,
    Labeler,
    AiBot,
}

/// Resolves whether a profile renders as a Standard Human, Moderation Labeler, or First-Class AI Bot.
pub fn resolve_bsky_profile_kind(actor: &CommunityActorDto, is_labeler: bool) -> BskyProfileKind {
    if is_labeler
        || actor
            .bot_badge
            .as_deref()
            .is_some_and(|b| b.eq_ignore_ascii_case("labeler"))
    {
        BskyProfileKind::Labeler
    } else if actor.actor_kind.is_bot_like() {
        BskyProfileKind::AiBot
    } else {
        BskyProfileKind::Standard
    }
}

/// Resolves the canonical ordered Bluesky profile tab labels for `kind` (`BSKY-F26`).
pub fn resolve_bsky_profile_tabs(kind: BskyProfileKind) -> Vec<&'static str> {
    match kind {
        BskyProfileKind::Standard => vec![
            "Posts",
            "Replies",
            "Media",
            "Videos",
            "Likes",
            "Feeds",
            "Starter Packs",
            "Lists",
        ],
        BskyProfileKind::Labeler => vec![
            "Labels",
            "Lists",
            "Posts",
            "Replies",
            "Media",
            "Videos",
            "Feeds",
            "Starter Packs",
        ],
        BskyProfileKind::AiBot => vec![
            "Posts",
            "Replies",
            "Media",
            "Videos",
            "Feeds",
            "Starter Packs",
            "Lists",
            "Bot Capabilities & Creations",
        ],
    }
}

/// Validates an ATProto handle with `atproto_core::syntax::Handle::parse`, returning
/// `"⚠Invalid Handle"` on `"handle.invalid"` or invalid syntax, else `"@<handle>"`.
pub fn format_bsky_handle_or_invalid_badge(handle: &str) -> String {
    let trimmed = handle.trim().trim_start_matches('@');
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("handle.invalid") {
        return BSKY_INVALID_HANDLE_BADGE.to_string();
    }
    if Handle::parse(trimmed).is_err() {
        return BSKY_INVALID_HANDLE_BADGE.to_string();
    }
    format!("@{trimmed}")
}

/// Visibility guard computed for blocked vs normal profiles (`BSKY-F26`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BskyProfileVisibility {
    pub show_bio: bool,
    pub show_tabs: bool,
    pub show_unblock_prompt: bool,
}

/// Hides bio and all profile tabs when `is_blocked` is true, showing the neutral unblock prompt.
pub const fn compute_bsky_profile_visibility(is_blocked: bool) -> BskyProfileVisibility {
    if is_blocked {
        BskyProfileVisibility {
            show_bio: false,
            show_tabs: false,
            show_unblock_prompt: true,
        }
    } else {
        BskyProfileVisibility {
            show_bio: true,
            show_tabs: true,
            show_unblock_prompt: false,
        }
    }
}

/// Builds the cross-app DM bridge action for `"Chat with Bot"` / `"Message"` when `linked_user_id > 0`.
pub fn build_chat_with_bot_action(actor: &CommunityActorDto) -> Option<CommunityWorkspaceAction> {
    actor
        .linked_user_id
        .filter(|&uid| uid > 0)
        .map(|linked_user_id| CommunityWorkspaceAction::OpenDmWithActor { linked_user_id })
}

/// ATProto UTF-8 byte caps matching `atproto_core::lexicon::app_bsky::actor::ProfileRecord::validate`.
pub const BSKY_MAX_DISPLAY_NAME_BYTES: usize = 640;
pub const BSKY_MAX_BIO_BYTES: usize = 2_560;
pub const BSKY_MAX_PRONOUNS_BYTES: usize = 200;

/// Enforces valid ATProto DID syntax, case-insensitive deduplication, and the 20-labeler
/// subscription cap; the 21st returns an error driving `CantSubscribePrompt`.
pub fn try_subscribe_bsky_labeler(
    subscribed_dids: &mut Vec<String>,
    labeler_did: &str,
) -> Result<(), &'static str> {
    let did = labeler_did.trim();
    if atproto_core::syntax::Did::parse(did).is_err() {
        return Err("Invalid labeler DID");
    }
    if subscribed_dids
        .iter()
        .any(|existing| existing.eq_ignore_ascii_case(did))
    {
        return Ok(());
    }
    if subscribed_dids.len() >= BSKY_LABELER_SUB_CAP {
        return Err("Can't subscribe: maximum 20 labelers reached");
    }
    subscribed_dids.push(did.to_string());
    Ok(())
}

/// Validates Edit Profile fields strictly against ATProto UAX #29 grapheme limits (`64` / `256` / `20`)
/// AND UTF-8 byte limits (`640` / `2560` / `200`).
pub fn validate_bsky_profile_edit_limits(
    display_name: &str,
    bio: &str,
    pronouns: &str,
) -> Result<(), String> {
    let dn = display_name.trim();
    let dn_g = grapheme_len(dn);
    if dn_g == 0 || dn_g > BSKY_MAX_DISPLAY_NAME_G {
        return Err(format!(
            "Display name must be 1–{BSKY_MAX_DISPLAY_NAME_G} graphemes (got {dn_g})"
        ));
    }
    if dn.len() > BSKY_MAX_DISPLAY_NAME_BYTES {
        return Err(format!(
            "Display name cannot exceed {BSKY_MAX_DISPLAY_NAME_BYTES} UTF-8 bytes (got {})",
            dn.len()
        ));
    }
    let bio_t = bio.trim();
    let bio_g = grapheme_len(bio_t);
    if bio_g > BSKY_MAX_BIO_G {
        return Err(format!(
            "Bio cannot exceed {BSKY_MAX_BIO_G} graphemes (got {bio_g})"
        ));
    }
    if bio_t.len() > BSKY_MAX_BIO_BYTES {
        return Err(format!(
            "Bio cannot exceed {BSKY_MAX_BIO_BYTES} UTF-8 bytes (got {})",
            bio_t.len()
        ));
    }
    let pr_t = pronouns.trim();
    let pr_g = grapheme_len(pr_t);
    if pr_g > BSKY_MAX_PRONOUNS_G {
        return Err(format!(
            "Pronouns cannot exceed {BSKY_MAX_PRONOUNS_G} graphemes (got {pr_g})"
        ));
    }
    if pr_t.len() > BSKY_MAX_PRONOUNS_BYTES {
        return Err(format!(
            "Pronouns cannot exceed {BSKY_MAX_PRONOUNS_BYTES} UTF-8 bytes (got {})",
            pr_t.len()
        ));
    }
    Ok(())
}

fn actor_profile_tab_for_label(label: &str) -> ActorProfileTab {
    match label {
        "Posts" => ActorProfileTab::Posts,
        "Replies" => ActorProfileTab::Replies,
        "Media" => ActorProfileTab::Media,
        "Videos" => ActorProfileTab::Videos,
        "Likes" => ActorProfileTab::Likes,
        "Feeds" => ActorProfileTab::Feeds,
        "Starter Packs" => ActorProfileTab::StarterPacks,
        "Lists" => ActorProfileTab::Lists,
        "Labels" => ActorProfileTab::Labels,
        "Bot Capabilities & Creations" => ActorProfileTab::BotActivity,
        _ => ActorProfileTab::Posts,
    }
}

fn localized_bsky_profile_tab_label(label: &'static str, lang: &str) -> &'static str {
    if !lang.starts_with("zh") {
        return label;
    }
    match label {
        "Posts" => "帖子",
        "Replies" => "回复",
        "Media" => "媒体",
        "Videos" => "视频",
        "Likes" => "喜欢",
        "Feeds" => "信息流",
        "Starter Packs" => "新手包",
        "Lists" => "列表",
        "Labels" => "标签策略",
        "Bot Capabilities & Creations" => "Bot 能力与作品",
        other => other,
    }
}

fn derive_actor_did(ws: &CommunityWorkspace, actor: &CommunityActorDto) -> String {
    if let Some(did) = ws.state.bsky_profile_dids.get(&actor.actor_id) {
        if !did.trim().is_empty() {
            return did.clone();
        }
    }
    let clean: String = actor
        .actor_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase();
    let suffix = if clean.is_empty() {
        "citizen000000000000".to_string()
    } else {
        clean
    };
    format!("did:plc:fabushi{suffix}")
}

fn resolve_actor_banner_rgb(avatar_color: &str, pal: &TdesktopThemePalette) -> u32 {
    if let Some(spec) = GROK_COLOR_PALETTE
        .iter()
        .find(|s| s.id.eq_ignore_ascii_case(avatar_color.trim()))
    {
        return spec.swatch_rgb;
    }
    parse_fabushi_hex_color(avatar_color).unwrap_or(pal.accent)
}

/// Formats `created_at_ms` as a clean UTC calendar date (`YYYY-MM-DD`) without external deps.
fn format_cake_day(created_at_ms: i64) -> String {
    if created_at_ms <= 0 {
        return "2026-01-01".to_string();
    }
    let days = (created_at_ms / 86_400_000).max(0);
    // Howard Hinnant's civil_from_days algorithm (exact Gregorian calendar)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02}")
}

fn autonomy_label(mode: BotAutonomyMode, lang: &str) -> &'static str {
    match mode {
        BotAutonomyMode::Manual => tr_str(lang, "手动控制 (Manual)", "Manual"),
        BotAutonomyMode::MentionOnly => tr_str(lang, "仅 @提及触发 (MentionOnly)", "MentionOnly"),
        BotAutonomyMode::Reactive => tr_str(lang, "话题响应 (Reactive)", "Reactive"),
        BotAutonomyMode::Autonomous => tr_str(lang, "自主活跃 (Autonomous)", "Autonomous"),
    }
}

impl CommunityWorkspace {
    pub fn set_profile_tab(&mut self, tab: ActorProfileTab, cx: &mut Context<Self>) {
        if self.state.profile_tab != tab {
            self.state.profile_tab = tab;
            cx.notify();
        }
    }

    pub fn toggle_mute_actor(
        &mut self,
        actor_id: String,
        currently_muted: bool,
        cx: &mut Context<Self>,
    ) {
        if actor_id == self.state.active_actor_id {
            return;
        }
        let effective_current = self
            .state
            .actor_mute_pending_target
            .get(&actor_id)
            .copied()
            .unwrap_or(currently_muted);
        let next_muted = !effective_current;
        if !self.state.actor_mute_last_synced.contains_key(&actor_id) {
            let orig_muted = self
                .state
                .find_actor(&actor_id)
                .map(|a| a.is_muted)
                .unwrap_or(effective_current);
            self.state
                .actor_mute_last_synced
                .insert(actor_id.clone(), orig_muted);
        }
        self.state
            .actor_mute_pending_target
            .insert(actor_id.clone(), next_muted);
        self.state
            .reconcile_mute_block(&actor_id, Some(next_muted), None);
        cx.notify();
        if self.state.actor_mute_in_flight.contains_key(&actor_id) {
            self.state.actor_mute_dirty.insert(actor_id);
            return;
        }
        self.flush_actor_mute_sync(actor_id, cx);
    }

    fn flush_actor_mute_sync(&mut self, actor_id: String, cx: &mut Context<Self>) {
        let Some(target_muted) = self.state.actor_mute_pending_target.get(&actor_id).copied()
        else {
            self.state.actor_mute_dirty.remove(&actor_id);
            self.state.actor_mute_last_synced.remove(&actor_id);
            return;
        };
        self.state.actor_mute_dirty.remove(&actor_id);
        self.state.actor_mute_flight_seq = self.state.actor_mute_flight_seq.wrapping_add(1);
        let my_flight_seq = self.state.actor_mute_flight_seq;
        let my_actor_gen = self.state.actor_switch_gen;
        let expected_actor_id = self.state.active_actor_id.clone();
        let expected_facade_actor = self.facade.active_actor_id();
        self.state
            .actor_mute_in_flight
            .insert(actor_id.clone(), my_flight_seq);
        let req = MuteBlockRequest {
            target_kind: MuteBlockTargetKind::Actor,
            target_value: actor_id.clone(),
            action: MuteBlockActionKind::Mute,
            reason: None,
        };
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let still_same_actor = weak
                .read_with(app, |this, _| {
                    this.state.actor_switch_gen == my_actor_gen
                        && this.state.active_actor_id == expected_actor_id
                })
                .unwrap_or(false);
            if !still_same_actor {
                return;
            }
            let raw_res = run_on_community_tokio(&handle, async move {
                if facade.active_actor_id() != expected_facade_actor {
                    return None;
                }
                Some(if target_muted {
                    facade.set_mute_block(&req).await.map(|_| ())
                } else {
                    facade.remove_mute_block(&req).await.map(|_| ())
                })
            })
            .await;
            let res = match raw_res {
                Ok(Some(inner)) => Ok(inner),
                Ok(None) => return,
                Err(e) => Err(e),
            };
            let _ = weak.update(app, |this, cx| {
                if this.state.actor_switch_gen != my_actor_gen
                    || this.state.active_actor_id != expected_actor_id
                {
                    return;
                }
                if this.state.actor_mute_in_flight.get(&actor_id).copied() != Some(my_flight_seq) {
                    return;
                }
                this.state.actor_mute_in_flight.remove(&actor_id);
                let lang = this.language_id.clone();
                match res {
                    Ok(Ok(())) => {
                        this.state
                            .actor_mute_last_synced
                            .insert(actor_id.clone(), target_muted);
                        let is_dirty = this.state.actor_mute_dirty.remove(&actor_id);
                        if is_dirty
                            && this
                                .state
                                .actor_mute_pending_target
                                .get(&actor_id)
                                .copied()
                                .is_some_and(|want| want != target_muted)
                        {
                            this.flush_actor_mute_sync(actor_id, cx);
                            return;
                        }
                        this.state.actor_mute_pending_target.remove(&actor_id);
                        this.state.actor_mute_last_synced.remove(&actor_id);
                        this.state
                            .reconcile_mute_block(&actor_id, Some(target_muted), None);
                        this.reload_actor_route_if_loading(cx);
                        this.emit_action(
                            CommunityWorkspaceAction::ShowToast {
                                text: if target_muted {
                                    tr_str(&lang, "已静音该公民", "Actor muted").to_string()
                                } else {
                                    tr_str(&lang, "已取消静音", "Actor unmuted").to_string()
                                },
                                is_error: false,
                            },
                            cx,
                        );
                        cx.notify();
                    }
                    Ok(Err(e)) => {
                        this.state.actor_mute_dirty.remove(&actor_id);
                        this.state.actor_mute_pending_target.remove(&actor_id);
                        let orig_muted = this
                            .state
                            .actor_mute_last_synced
                            .remove(&actor_id)
                            .unwrap_or(!target_muted);
                        this.state
                            .reconcile_mute_block(&actor_id, Some(orig_muted), None);
                        this.reload_actor_route_if_loading(cx);
                        this.emit_action(
                            CommunityWorkspaceAction::ShowToast {
                                text: e.to_string(),
                                is_error: true,
                            },
                            cx,
                        );
                        cx.notify();
                    }
                    Err(_) => {
                        this.state.actor_mute_dirty.remove(&actor_id);
                        this.state.actor_mute_pending_target.remove(&actor_id);
                        let orig_muted = this
                            .state
                            .actor_mute_last_synced
                            .remove(&actor_id)
                            .unwrap_or(!target_muted);
                        this.state
                            .reconcile_mute_block(&actor_id, Some(orig_muted), None);
                        this.reload_actor_route_if_loading(cx);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub fn toggle_block_actor(
        &mut self,
        actor_id: String,
        currently_blocked: bool,
        cx: &mut Context<Self>,
    ) {
        if actor_id == self.state.active_actor_id {
            return;
        }
        let effective_current = self
            .state
            .actor_block_pending_target
            .get(&actor_id)
            .copied()
            .unwrap_or(currently_blocked);
        let next_blocked = !effective_current;
        if !self.state.actor_block_last_synced.contains_key(&actor_id) {
            let (orig_following, orig_followers) = self
                .state
                .actor_follow_last_synced
                .get(&actor_id)
                .copied()
                .unwrap_or_else(|| {
                    self.state
                        .find_actor(&actor_id)
                        .map(|a| (a.is_following, a.followers_count))
                        .unwrap_or((false, 0))
                });
            let orig_blocked = self
                .state
                .find_actor(&actor_id)
                .map(|a| a.is_blocked)
                .unwrap_or(effective_current);
            self.state.actor_block_last_synced.insert(
                actor_id.clone(),
                (orig_blocked, orig_following, orig_followers),
            );
        }
        self.state
            .actor_block_pending_target
            .insert(actor_id.clone(), next_blocked);
        if next_blocked {
            self.state
                .actor_block_chain_had_block
                .insert(actor_id.clone());
            // Cross-lane Follow -> Block serialization: suppress queued follow retriggers
            // while keeping any active `actor_follow_in_flight` token intact so its settlement
            // updates `actor_block_last_synced` and strictly serializes Block afterward.
            self.state.actor_follow_dirty.remove(&actor_id);
            self.state.actor_follow_pending_target.remove(&actor_id);
            if !self.state.actor_follow_in_flight.contains_key(&actor_id) {
                self.state.actor_follow_last_synced.remove(&actor_id);
            }
        }
        self.state
            .reconcile_mute_block(&actor_id, None, Some(next_blocked));
        cx.notify();
        if self.state.actor_block_in_flight.contains_key(&actor_id)
            || self.state.actor_follow_in_flight.contains_key(&actor_id)
        {
            self.state.actor_block_dirty.insert(actor_id);
            return;
        }
        self.flush_actor_block_sync(actor_id, cx);
    }

    pub(super) fn flush_actor_block_sync(&mut self, actor_id: String, cx: &mut Context<Self>) {
        let Some(target_blocked) = self.state.actor_block_pending_target.get(&actor_id).copied()
        else {
            self.state.actor_block_dirty.remove(&actor_id);
            self.state.actor_block_chain_had_block.remove(&actor_id);
            self.state.actor_block_last_synced.remove(&actor_id);
            return;
        };
        if target_blocked {
            self.state
                .actor_block_chain_had_block
                .insert(actor_id.clone());
        }
        self.state.actor_block_dirty.remove(&actor_id);
        self.state.actor_block_flight_seq = self.state.actor_block_flight_seq.wrapping_add(1);
        let my_flight_seq = self.state.actor_block_flight_seq;
        let my_actor_gen = self.state.actor_switch_gen;
        let expected_actor_id = self.state.active_actor_id.clone();
        let expected_facade_actor = self.facade.active_actor_id();
        self.state
            .actor_block_in_flight
            .insert(actor_id.clone(), my_flight_seq);
        let req = MuteBlockRequest {
            target_kind: MuteBlockTargetKind::Actor,
            target_value: actor_id.clone(),
            action: MuteBlockActionKind::Block,
            reason: None,
        };
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let still_same_actor = weak
                .read_with(app, |this, _| {
                    this.state.actor_switch_gen == my_actor_gen
                        && this.state.active_actor_id == expected_actor_id
                })
                .unwrap_or(false);
            if !still_same_actor {
                return;
            }
            let raw_res = run_on_community_tokio(&handle, async move {
                if facade.active_actor_id() != expected_facade_actor {
                    return None;
                }
                Some(if target_blocked {
                    facade.set_mute_block(&req).await.map(|_| ())
                } else {
                    facade.remove_mute_block(&req).await.map(|_| ())
                })
            })
            .await;
            let res = match raw_res {
                Ok(Some(inner)) => Ok(inner),
                Ok(None) => return,
                Err(e) => Err(e),
            };
            let _ = weak.update(app, |this, cx| {
                if this.state.actor_switch_gen != my_actor_gen
                    || this.state.active_actor_id != expected_actor_id
                {
                    if res.as_ref().is_ok_and(Result::is_ok) {
                        this.reload_actor_route_if_loading(cx);
                    }
                    return;
                }
                if this.state.actor_block_in_flight.get(&actor_id).copied() != Some(my_flight_seq)
                {
                    return;
                }
                this.state.actor_block_in_flight.remove(&actor_id);
                let lang = this.language_id.clone();
                match res {
                    Ok(Ok(())) => {
                        let (prev_following, prev_followers) = this
                            .state
                            .actor_block_last_synced
                            .get(&actor_id)
                            .map(|&(_, f, c)| (f, c))
                            .unwrap_or((false, 0));
                        let (committed_following, committed_followers) = if target_blocked {
                            (
                                false,
                                if prev_following {
                                    prev_followers.saturating_sub(1)
                                } else {
                                    prev_followers
                                },
                            )
                        } else {
                            (prev_following, prev_followers)
                        };
                        this.state.actor_block_last_synced.insert(
                            actor_id.clone(),
                            (target_blocked, committed_following, committed_followers),
                        );
                        let is_dirty = this.state.actor_block_dirty.remove(&actor_id);
                        if is_dirty
                            && this
                                .state
                                .actor_block_pending_target
                                .get(&actor_id)
                                .copied()
                                .is_some_and(|want| want != target_blocked)
                        {
                            this.flush_actor_block_sync(actor_id, cx);
                            return;
                        }
                        this.state.actor_block_pending_target.remove(&actor_id);
                        this.state.actor_block_chain_had_block.remove(&actor_id);
                        this.state.actor_block_last_synced.remove(&actor_id);
                        // Symmetric Unblock -> Follow serialization: launch deferred Follow strictly
                        // after Unblock commits without wiping optimistic Follow UI mid-flight.
                        let deferred_follow_target = if !target_blocked
                            && this.state.actor_follow_dirty.contains(&actor_id)
                            && !this.state.actor_follow_in_flight.contains_key(&actor_id)
                        {
                            this.state
                                .actor_follow_pending_target
                                .get(&actor_id)
                                .copied()
                        } else {
                            None
                        };
                        if let Some(want_follow) = deferred_follow_target {
                            if want_follow != committed_following {
                                this.state.reconcile_mute_block(&actor_id, None, Some(false));
                                this.state.actor_follow_last_synced.insert(
                                    actor_id.clone(),
                                    (committed_following, committed_followers),
                                );
                                this.flush_actor_follow_sync(actor_id.clone(), cx);
                                this.reload_actor_route_if_loading(cx);
                                this.emit_action(
                                    CommunityWorkspaceAction::ShowToast {
                                        text: tr_str(&lang, "已解除屏蔽", "Actor unblocked")
                                            .to_string(),
                                        is_error: false,
                                    },
                                    cx,
                                );
                                cx.notify();
                                return;
                            }
                            // Deferred Follow + Unfollow canceled back to committed post-Unblock truth.
                            this.state.actor_follow_dirty.remove(&actor_id);
                            this.state.actor_follow_pending_target.remove(&actor_id);
                            this.state.actor_follow_last_synced.remove(&actor_id);
                        }
                        this.state.restore_block_and_follow(
                            &actor_id,
                            target_blocked,
                            committed_following,
                            committed_followers,
                        );
                        this.reload_actor_route_if_loading(cx);
                        this.emit_action(
                            CommunityWorkspaceAction::ShowToast {
                                text: if target_blocked {
                                    tr_str(&lang, "已屏蔽该公民并取消互关", "Actor blocked")
                                        .to_string()
                                } else {
                                    tr_str(&lang, "已解除屏蔽", "Actor unblocked").to_string()
                                },
                                is_error: false,
                            },
                            cx,
                        );
                        cx.notify();
                    }
                    Ok(Err(e)) => {
                        this.state.actor_block_dirty.remove(&actor_id);
                        this.state.actor_block_pending_target.remove(&actor_id);
                        this.state.actor_block_chain_had_block.remove(&actor_id);
                        this.state.actor_follow_dirty.remove(&actor_id);
                        this.state.actor_follow_pending_target.remove(&actor_id);
                        this.state.actor_follow_last_synced.remove(&actor_id);
                        let (orig_blocked, orig_following, orig_followers) = this
                            .state
                            .actor_block_last_synced
                            .remove(&actor_id)
                            .unwrap_or_else(|| {
                                let c = this
                                    .state
                                    .find_actor(&actor_id)
                                    .map(|a| a.followers_count)
                                    .unwrap_or(0);
                                (!target_blocked, false, c)
                            });
                        this.state.restore_block_and_follow(
                            &actor_id,
                            orig_blocked,
                            orig_following,
                            orig_followers,
                        );
                        this.reload_actor_route_if_loading(cx);
                        this.emit_action(
                            CommunityWorkspaceAction::ShowToast {
                                text: e.to_string(),
                                is_error: true,
                            },
                            cx,
                        );
                        cx.notify();
                    }
                    Err(_) => {
                        this.state.actor_block_dirty.remove(&actor_id);
                        this.state.actor_block_pending_target.remove(&actor_id);
                        this.state.actor_block_chain_had_block.remove(&actor_id);
                        this.state.actor_follow_dirty.remove(&actor_id);
                        this.state.actor_follow_pending_target.remove(&actor_id);
                        this.state.actor_follow_last_synced.remove(&actor_id);
                        let (orig_blocked, orig_following, orig_followers) = this
                            .state
                            .actor_block_last_synced
                            .remove(&actor_id)
                            .unwrap_or_else(|| {
                                let c = this
                                    .state
                                    .find_actor(&actor_id)
                                    .map(|a| a.followers_count)
                                    .unwrap_or(0);
                                (!target_blocked, false, c)
                            });
                        this.state.restore_block_and_follow(
                            &actor_id,
                            orig_blocked,
                            orig_following,
                            orig_followers,
                        );
                        this.reload_actor_route_if_loading(cx);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub fn open_edit_profile_modal(&mut self, actor: CommunityActorDto, cx: &mut Context<Self>) {
        if self.state.edit_profile.submitting {
            return;
        }
        let existing_pronouns = self
            .state
            .bsky_profile_pronouns
            .get(&actor.actor_id)
            .cloned()
            .unwrap_or_default();
        self.state.edit_profile = EditProfileDraft {
            actor_id: actor.actor_id,
            is_bot: actor.actor_kind.is_bot_like(),
            display_name: actor.display_name,
            bio: actor.bio,
            pronouns: existing_pronouns,
            location: actor.location.unwrap_or_default(),
            website: actor.website.unwrap_or_default(),
            avatar_shape: actor.avatar_shape,
            avatar_color: actor.avatar_color,
            bot_badge: actor.bot_badge.unwrap_or_default(),
            bot_model: actor.bot_model.unwrap_or_default(),
            bot_autonomy_mode: actor.bot_autonomy_mode,
            bot_persona: actor.bot_persona.unwrap_or_default(),
            submitting: false,
            error: None,
        };
        self.state.active_popover = None;
        self.state.active_modal = Some(CommunityModal::EditProfile);
        self.state.focus_input(ActiveCommunityInput::ProfileEditDisplayName);
        cx.notify();
    }

    pub fn close_edit_profile_modal(&mut self, cx: &mut Context<Self>) {
        if self.state.active_modal == Some(CommunityModal::EditProfile) {
            self.state.active_modal = None;
        }
        if self.state.active_input.is_profile_edit_input() {
            self.state.blur_input();
        }
        cx.notify();
    }

    pub fn toggle_subscribe_bsky_labeler(&mut self, labeler_did: String, cx: &mut Context<Self>) {
        let did = labeler_did.trim().to_string();
        if did.is_empty() {
            return;
        }
        let lang = self.language_id.clone();
        if let Some(pos) = self
            .state
            .bsky_subscribed_labelers
            .iter()
            .position(|d| d == &did)
        {
            self.state.bsky_subscribed_labelers.remove(pos);
            let specs: Vec<AcceptLabelerSpec> = self
                .state
                .bsky_subscribed_labelers
                .iter()
                .filter_map(|d| {
                    atproto_core::syntax::Did::parse(d)
                        .ok()
                        .map(|parsed| AcceptLabelerSpec {
                            did: parsed,
                            redact: false,
                        })
                })
                .collect();
            let _ = self.facade.set_accepted_labelers(specs);
            self.emit_action(
                CommunityWorkspaceAction::ShowToast {
                    text: tr_str(&lang, "已取消订阅该标签服务", "Unsubscribed from labeler")
                        .to_string(),
                    is_error: false,
                },
                cx,
            );
            cx.notify();
            return;
        }
        match try_subscribe_bsky_labeler(&mut self.state.bsky_subscribed_labelers, &did) {
            Ok(()) => {
                let specs: Vec<AcceptLabelerSpec> = self
                    .state
                    .bsky_subscribed_labelers
                    .iter()
                    .filter_map(|d| {
                        atproto_core::syntax::Did::parse(d)
                            .ok()
                            .map(|parsed| AcceptLabelerSpec {
                                did: parsed,
                                redact: false,
                            })
                    })
                    .collect();
                let _ = self.facade.set_accepted_labelers(specs);
                self.emit_action(
                    CommunityWorkspaceAction::ShowToast {
                        text: tr_str(&lang, "已订阅该标签服务", "Subscribed to labeler")
                            .to_string(),
                        is_error: false,
                    },
                    cx,
                );
            }
            Err(_) => {
                self.state.active_popover = None;
                self.state.active_modal = Some(CommunityModal::CantSubscribePrompt);
            }
        }
        cx.notify();
    }

    pub fn close_cant_subscribe_prompt_modal(&mut self, cx: &mut Context<Self>) {
        if self.state.active_modal == Some(CommunityModal::CantSubscribePrompt) {
            self.state.active_modal = None;
        }
        cx.notify();
    }

    pub fn submit_edit_profile(&mut self, cx: &mut Context<Self>) {
        if self.state.edit_profile.submitting {
            return;
        }
        let d = self.state.edit_profile.clone();
        if let Err(err_msg) =
            validate_bsky_profile_edit_limits(&d.display_name, &d.bio, &d.pronouns)
        {
            self.state.edit_profile.error = Some(err_msg);
            cx.notify();
            return;
        }
        let display_name = d.display_name.trim().to_string();
        let pronouns_trimmed = d.pronouns.trim().to_string();
        if pronouns_trimmed.is_empty() {
            self.state.bsky_profile_pronouns.remove(&d.actor_id);
        } else {
            self.state
                .bsky_profile_pronouns
                .insert(d.actor_id.clone(), pronouns_trimmed);
        }
        // Empty strings `Some("".into())` explicitly clear optional fields on server & local store.
        let req = UpdateCommunityActorRequest {
            display_name: Some(display_name),
            bio: Some(d.bio.trim().to_string()),
            location: Some(d.location.trim().to_string()),
            website: Some(d.website.trim().to_string()),
            avatar_media_id: None,
            banner_media_id: None,
            avatar_shape: d.is_bot.then_some(d.avatar_shape),
            avatar_color: d.is_bot.then_some(d.avatar_color),
            bot_badge: d.is_bot.then_some(d.bot_badge.trim().to_string()),
            bot_model: d.is_bot.then_some(d.bot_model.trim().to_string()),
            bot_capabilities: None,
            bot_autonomy_mode: d.is_bot.then_some(d.bot_autonomy_mode),
            bot_persona: d.is_bot.then_some(d.bot_persona.trim().to_string()),
        };
        let aid = d.actor_id.clone();
        let aid_cb = aid.clone();
        self.state.edit_profile.submitting = true;
        self.state.edit_profile.error = None;
        let actor_edit_entry = self.state.actor_edit_seq.entry(aid.clone()).or_insert(0);
        *actor_edit_entry = actor_edit_entry.wrapping_add(1);
        let my_actor_edit_seq = *actor_edit_entry;
        let my_actor_gen = self.state.actor_switch_gen;
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        cx.notify();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_community_tokio(&handle, async move {
                facade.update_actor(&aid, &req).await
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                let is_latest_actor_edit = this
                    .state
                    .actor_edit_seq
                    .get(&aid_cb)
                    .copied()
                    == Some(my_actor_edit_seq);
                if this.state.actor_switch_gen != my_actor_gen {
                    if let Ok(Ok(updated)) = res {
                        if is_latest_actor_edit {
                            this.state.patch_edited_actor_metadata(&updated);
                            this.sync_bot_studio_edit_metadata_if_matching(&updated);
                        }
                        this.ensure_bot_studio_selected_hydrated(cx);
                        this.reload_identities_if_loading_or_empty(cx);
                        this.reload_actor_route_if_loading(cx);
                        cx.notify();
                    }
                    return;
                }
                this.state.edit_profile.submitting = false;
                let lang = this.language_id.clone();
                match res {
                    Ok(Ok(updated)) => {
                        if is_latest_actor_edit {
                            this.state.patch_edited_actor_metadata(&updated);
                            this.sync_bot_studio_edit_metadata_if_matching(&updated);
                        }
                        this.ensure_bot_studio_selected_hydrated(cx);
                        this.reload_identities_if_loading_or_empty(cx);
                        this.reload_actor_route_if_loading(cx);
                        this.close_edit_profile_modal(cx);
                        this.emit_action(
                            CommunityWorkspaceAction::ShowToast {
                                text: tr_str(&lang, "个人资料已更新！", "Profile updated!").to_string(),
                                is_error: false,
                            },
                            cx,
                        );
                    }
                    Ok(Err(e)) => {
                        this.state.edit_profile.error = Some(e.to_string());
                        cx.notify();
                    }
                    Err(e) => {
                        this.state.edit_profile.error = Some(e);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }
}

pub fn render_actor_profile_view(
    ws: &CommunityWorkspace,
    handle: &str,
    _cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    div()
        .id("community-actor-profile")
        .flex_1()
        .p(px(20.0))
        .flex()
        .flex_col()
        .gap(px(12.0))
        .child(
            div()
                .p(px(16.0))
                .rounded(px(12.0))
                .bg(rgb(pal.card_bg))
                .border_1()
                .border_color(rgb(pal.border_fg))
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(17.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(pal.text_primary))
                        .child(format!("@{handle}")),
                )
                .child(
                    div()
                        .text_size(px(13.0))
                        .text_color(rgb(pal.text_secondary))
                        .child(tr_str(&ws.language_id, "Fabushi 社区成员主页", "Fabushi Community Profile")),
                ),
        )
        .into_any_element()
}

pub fn render_edit_profile_modal(
    ws: &CommunityWorkspace,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    div()
        .id("community-edit-profile-modal")
        .p(px(20.0))
        .rounded(px(12.0))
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
                .child(tr_str(&ws.language_id, "编辑资料", "Edit Profile")),
        )
        .child(
            div()
                .id("community-edit-profile-close")
                .px(px(10.0))
                .py(px(6.0))
                .rounded(px(8.0))
                .bg(rgb(pal.card_bg))
                .cursor_pointer()
                .text_size(px(12.0))
                .text_color(rgb(pal.text_primary))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.state.active_modal = None;
                    cx.notify();
                }))
                .child(tr_str(&ws.language_id, "关闭", "Close")),
        )
        .into_any_element()
}

pub fn render_cant_subscribe_prompt_modal(
    ws: &CommunityWorkspace,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    div()
        .id("community-cant-subscribe-modal")
        .p(px(18.0))
        .rounded(px(12.0))
        .bg(rgb(pal.modal_bg))
        .border_1()
        .border_color(rgb(pal.border_fg))
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(
            div()
                .text_size(px(14.0))
                .text_color(rgb(pal.text_primary))
                .child(tr_str(&ws.language_id, "已达标注器订阅上限", "Labeler subscription limit reached")),
        )
        .child(
            div()
                .id("community-cant-subscribe-close")
                .cursor_pointer()
                .text_size(px(12.0))
                .text_color(rgb(pal.text_secondary))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.state.active_modal = None;
                    cx.notify();
                }))
                .child(tr_str(&ws.language_id, "知道了", "Dismiss")),
        )
        .into_any_element()
}
