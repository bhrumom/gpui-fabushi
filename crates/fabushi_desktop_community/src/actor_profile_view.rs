//! Feature BSKY-F26 / F20-Profile — Bluesky `ProfileScreen` for Standard, Labeler, and
//! First-Class AI Bot `@handle` profiles (150px 3:1 banner, 90px overlapping avatar in 94px cutout
//! frame at top:104px left:10px, 12px labeler radius, #E91646 live ring, ⚠Invalid Handle,
//! RichText bio, blocked profile isolation, 20-labeler cap + CantSubscribePrompt, dynamic tabs,
//! Fabushi DM bridge, and UAX #29 64/256/20 grapheme Edit Profile modal).

use std::collections::HashSet;

use atproto_core::richtext::grapheme_len;
use atproto_core::syntax::Handle;
use gpui::prelude::FluentBuilder;
use gpui::*;
use fabushi_client::net::api_atproto::{extract_bsky_facets, AcceptLabelerSpec};
use fabushi_proto::community_contracts::{
    BotAutonomyMode, CommunityActorDto, CommunityPostDto, FeedItemDto, MuteBlockActionKind,
    MuteBlockRequest, MuteBlockTargetKind, PostStatus, UpdateCommunityActorRequest,
};
use fabushi_proto::miniapp_contracts::GROK_AVATAR_SHAPES;

use fabushi_desktop_ui::components::avatar::parse_fabushi_hex_color;
use fabushi_desktop_ui::components::grok_bot_avatar::{
    render_grok_bot_avatar, GrokBotAvatarProps, GROK_COLOR_PALETTE,
};
use fabushi_desktop_ui::i18n::tr_str;
use fabushi_desktop_ui::theme::{tg_icon, IconName, TdesktopThemePalette};
use fabushi_desktop_ui::modal_surface::{
    macos_modal_backdrop_rgba, macos_modal_card, macos_primary_pill_btn, macos_secondary_pill_btn,
};
use fabushi_desktop_ui::entities_render::render_rich_message_body;
use fabushi_desktop_ui::rich_meta::resolve_image_source;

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

/// Renders the Bluesky `ProfileScreen` (`BSKY-F26`) inside the centered `600px` column.
pub fn render_actor_profile_view(
    ws: &CommunityWorkspace,
    handle: &str,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let bsky = ws.bsky_palette();
    let lang = ws.language_id.as_str();
    let prof = ws.state.actor_profile.clone();

    div()
        .flex_1()
        .min_w(px(0.0))
        .h_full()
        .flex()
        .flex_col()
        .bg(rgb(bsky.bg))
        .child(
            div()
                .id("community-profile-scroll")
                .flex_1()
                .min_h(px(0.0))
                .w_full()
                .overflow_y_scroll()
                .child(
                    div()
                        .w_full()
                        .max_w(px(600.0))
                        .mx_auto()
                        .flex()
                        .flex_col()
                        .when(ws.state.profile_loading && prof.is_none(), |col| {
                            col.p(px(14.0)).child(render_loading_skeleton(2, &pal))
                        })
                        .when(!ws.state.profile_loading && prof.is_none(), |col| {
                            let sub = ws.state.profile_error.as_deref().unwrap_or_else(|| {
                                tr_str(
                                    lang,
                                    "未找到该人类、Labeler 或 AI Bot 主页。",
                                    "This Human, Labeler, or AI Bot profile could not be found.",
                                )
                            });
                            col.child(ws.render_secondary_header(format!("@{handle}"), None, cx))
                                .child(div().p(px(14.0)).child(render_empty_state(
                                    IconName::BotRobot,
                                    tr_str(lang, "未找到该账户", "Profile not found"),
                                    sub,
                                    &pal,
                                )))
                        })
                        .when_some(prof, |col, p| {
                            let vis = compute_bsky_profile_visibility(p.actor.is_blocked);
                            let is_labeler = ws
                                .state
                                .bsky_labeler_actor_ids
                                .contains(&p.actor.actor_id);
                            let kind = resolve_bsky_profile_kind(&p.actor, is_labeler);
                            col.child(render_profile_header_card(ws, &p.actor, kind, vis, &bsky, cx))
                                .when(vis.show_unblock_prompt, |c| {
                                    c.child(render_blocked_profile_banner(&p.actor, &bsky, lang, cx))
                                })
                                .when(vis.show_bio && p.actor.actor_kind.is_bot_like(), |c| {
                                    c.child(
                                        div()
                                            .px(px(14.0))
                                            .pb(px(10.0))
                                            .child(render_bot_citizenship_card(ws, &p.actor, &bsky, cx)),
                                    )
                                })
                                .when(vis.show_tabs, |c| {
                                    c.child(render_profile_tabs_bar(ws, kind, &bsky, cx))
                                        .child(
                                            div()
                                                .px(px(12.0))
                                                .py(px(10.0))
                                                .child(render_profile_tab_body(ws, &p, cx)),
                                        )
                                })
                        }),
                ),
        )
        .into_any_element()
}

fn render_blocked_profile_banner(
    actor: &CommunityActorDto,
    bsky: &BlueskyPalette,
    lang: &str,
    cx: &mut Context<CommunityWorkspace>,
) -> Div {
    let aid_unblock = actor.actor_id.clone();
    div()
        .mx(px(14.0))
        .my(px(12.0))
        .p(px(16.0))
        .rounded(px(12.0))
        .bg(rgb(bsky.bg_contrast_25))
        .border_1()
        .border_color(rgb(bsky.border_contrast_low))
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(tg_icon(IconName::ShieldMod, 18.0, bsky.text_contrast_medium))
                .child(
                    div()
                        .text_size(bsky.fs(15.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(bsky.text))
                        .child(tr_str(lang, "账户已拉黑", "Account Blocked")),
                ),
        )
        .child(
            div()
                .text_size(bsky.fs(13.1))
                .text_color(rgb(bsky.text_contrast_medium))
                .child(tr_str(
                    lang,
                    "你已拉黑该账户，其个人简介、统计与全部标签页内容均已隐藏。",
                    "You have blocked this account. Their bio, metrics, and all profile tabs are hidden.",
                )),
        )
        .child(
            div()
                .flex()
                .items_center()
                .pt(px(4.0))
                .child(
                    div()
                        .id("profile-blocked-unblock-cta")
                        .cursor_pointer()
                        .px(px(14.0))
                        .py(px(6.5))
                        .rounded_full()
                        .bg(rgb(bsky.bg_contrast_50))
                        .hover({
                            let hbg = rgb(bsky.border_contrast_low);
                            move |s| s.bg(hbg)
                        })
                        .text_size(bsky.fs(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(bsky.text))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.toggle_block_actor(aid_unblock.clone(), true, cx);
                            }),
                        )
                        .child(tr_str(lang, "解除拉黑", "Unblock")),
                ),
        )
}

fn render_bsky_bio_richtext(
    bio: &str,
    bsky: &BlueskyPalette,
    cx: &mut Context<CommunityWorkspace>,
) -> Div {
    let facets = extract_bsky_facets(bio);
    let segments = bsky_slice_richtext_segments(bio, &facets);
    let link_hex = bsky.text_link;
    let text_hex = bsky.text;
    div()
        .flex()
        .flex_wrap()
        .items_baseline()
        .gap(px(0.0))
        .text_size(bsky.fs(14.0))
        .line_height(px(20.0))
        .children(segments.into_iter().enumerate().map(|(idx, seg)| match seg.kind {
            BskyRichTextSegmentKind::Plain => div()
                .text_color(rgb(text_hex))
                .child(seg.text)
                .into_any_element(),
            BskyRichTextSegmentKind::Mention { did: _ } => {
                let handle_nav = seg.text.trim_start_matches('@').to_string();
                div()
                    .id(SharedString::from(format!("profile-bio-mention-{idx}")))
                    .cursor_pointer()
                    .text_color(rgb(link_hex))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            if !handle_nav.is_empty() {
                                this.open_actor_profile(handle_nav.clone(), cx);
                            }
                        }),
                    )
                    .child(seg.text)
                    .into_any_element()
            }
            BskyRichTextSegmentKind::Hashtag { tag } => {
                let tag_nav = tag.clone();
                div()
                    .id(SharedString::from(format!("profile-bio-tag-{idx}")))
                    .cursor_pointer()
                    .text_color(rgb(link_hex))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.navigate_to(CommunityRoute::Hashtag(tag_nav.clone()), cx);
                        }),
                    )
                    .child(seg.text)
                    .into_any_element()
            }
            BskyRichTextSegmentKind::Link { uri, mismatched: _ } => {
                let open_uri = uri.clone();
                div()
                    .id(SharedString::from(format!("profile-bio-link-{idx}")))
                    .cursor_pointer()
                    .text_color(rgb(link_hex))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.emit_action(
                                CommunityWorkspaceAction::OpenExternalUrl(open_uri.clone()),
                                cx,
                            );
                        }),
                    )
                    .child(seg.text)
                    .into_any_element()
            }
        }))
}

fn render_profile_header_card(
    ws: &CommunityWorkspace,
    actor: &CommunityActorDto,
    profile_kind: BskyProfileKind,
    vis: BskyProfileVisibility,
    bsky: &BlueskyPalette,
    cx: &mut Context<CommunityWorkspace>,
) -> Div {
    let pal = ws.palette;
    let lang = ws.language_id.as_str();
    let geom = BskyProfileHeaderGeometry::desktop_default();
    let banner_rgb = resolve_actor_banner_rgb(&actor.avatar_color, &pal);
    let banner_src = resolve_community_media_url(
        &ws.media_base_url,
        actor.banner_media_id.as_deref(),
        None,
    )
    .and_then(|u| resolve_image_source(&u, None));

    let is_self_active = actor.actor_id == ws.state.active_actor_id;
    let is_owned = ws.is_viewer_owned_actor(&actor.actor_id);
    let is_labeler = profile_kind == BskyProfileKind::Labeler;
    let is_live = ws.state.bsky_live_actor_ids.contains(&actor.actor_id);
    let follows_you = ws.state.bsky_followed_by_actor_ids.contains(&actor.actor_id);
    let pronouns = ws
        .state
        .bsky_profile_pronouns
        .get(&actor.actor_id)
        .cloned()
        .filter(|s| !s.trim().is_empty());
    let actor_did = derive_actor_did(ws, actor);
    let labeler_subscribed = ws
        .state
        .bsky_subscribed_labelers
        .iter()
        .any(|d| d == &actor_did);

    let viewer_human_uid = ws
        .state
        .identities
        .as_ref()
        .and_then(|ids| ids.human_actor.as_ref())
        .and_then(|h| h.linked_user_id);
    let dm_action = build_chat_with_bot_action(actor).filter(|act| match act {
        CommunityWorkspaceAction::OpenDmWithActor { linked_user_id } => {
            Some(*linked_user_id) != viewer_human_uid
        }
        _ => true,
    });

    let formatted_handle = if actor.handle.trim().is_empty()
        || actor.handle.contains('.')
        || actor.handle.eq_ignore_ascii_case("handle.invalid")
    {
        format_bsky_handle_or_invalid_badge(&actor.handle)
    } else {
        format!("@{}", actor.handle)
    };
    let is_invalid_handle = formatted_handle == BSKY_INVALID_HANDLE_BADGE;

    let aid_follow = actor.actor_id.clone();
    let following = actor.is_following;
    let aid_mute = actor.actor_id.clone();
    let muted = actor.is_muted;
    let aid_block = actor.actor_id.clone();
    let blocked = actor.is_blocked;
    let aid_act_as = actor.actor_id.clone();
    let edit_actor = actor.clone();
    let did_copy = actor_did.clone();
    let did_subscribe = actor_did.clone();
    let avatar_kind = if is_labeler {
        BskyAvatarKind::Labeler
    } else {
        BskyAvatarKind::User
    };
    let frame_radius_px = if is_labeler {
        geom.labeler_avatar_radius_px + 2.0
    } else {
        geom.avatar_frame_px * 0.5
    };
    let hover_bg = rgb(bsky.bg_contrast_50);

    div()
        .relative()
        .w_full()
        .bg(rgb(bsky.bg))
        .flex()
        .flex_col()
        // 150px 3:1 Bluesky Banner w/ floating Back button
        .child(
            div()
                .relative()
                .w_full()
                .h(px(geom.banner_height_px))
                .bg(if is_labeler {
                    rgb(bsky.labeler_purple)
                } else {
                    TdesktopThemePalette::rgba_with_alpha(banner_rgb, 0.34).into()
                })
                .overflow_hidden()
                .when_some(banner_src, |b, src| {
                    b.child(img(src).size_full().object_fit(ObjectFit::Cover))
                })
                .child(
                    div()
                        .id("profile-banner-back-btn")
                        .cursor_pointer()
                        .absolute()
                        .top(px(10.0))
                        .left(px(10.0))
                        .w(px(32.0))
                        .h(px(32.0))
                        .rounded_full()
                        .bg(TdesktopThemePalette::rgba_with_alpha(0x000000, 0.48))
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.go_back(cx);
                            }),
                        )
                        .child(tg_icon(IconName::BackArrow, 15.0, 0xFFFFFF)),
                ),
        )
        // Overlapping 90px Avatar in 94x94px bsky.bg cutout frame at top:104px, left:10px
        .child(
            div()
                .id("profile-avatar-cutout")
                .absolute()
                .top(px(geom.avatar_top_px))
                .left(px(geom.avatar_left_px))
                .w(px(geom.avatar_frame_px))
                .h(px(geom.avatar_frame_px))
                .rounded(px(frame_radius_px))
                .bg(rgb(bsky.bg))
                .flex()
                .items_center()
                .justify_center()
                .when(is_live, |frame| {
                    frame
                        .border_2()
                        .border_color(rgb(geom.live_ring_rgb))
                })
                .child(render_bsky_user_avatar(
                    &actor.actor_id,
                    &actor.display_name,
                    actor.actor_kind,
                    avatar_kind,
                    actor.avatar_media_id.as_deref(),
                    &actor.avatar_shape,
                    &actor.avatar_color,
                    if is_live {
                        geom.avatar_px - 6.0
                    } else {
                        geom.avatar_px
                    },
                    is_live,
                    false,
                    &ws.media_base_url,
                    bsky,
                    &pal,
                ))
                .when(is_live, |frame| {
                    frame.child(
                        div()
                            .absolute()
                            .bottom(px(-4.0))
                            .px(px(6.0))
                            .py(px(1.5))
                            .rounded(px(4.0))
                            .bg(rgb(geom.live_ring_rgb))
                            .text_size(bsky.fs(9.5))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(0xFFFFFF))
                            .child("LIVE"),
                    )
                }),
        )
        // Right-aligned Action Button Bar sitting beside lower half of overlapping avatar
        .child(
            div()
                .w_full()
                .min_h(px(52.0))
                .pl(px(geom.avatar_left_px + geom.avatar_frame_px + 8.0))
                .pr(px(14.0))
                .pt(px(8.0))
                .pb(px(4.0))
                .flex()
                .items_center()
                .justify_end()
                .flex_wrap()
                .gap(px(6.0))
                .when(is_labeler, |row| {
                    let sub_did = did_subscribe.clone();
                    row.child(
                        div()
                            .id("profile-labeler-subscribe-btn")
                            .cursor_pointer()
                            .px(px(12.0))
                            .py(px(6.0))
                            .rounded_full()
                            .bg(if labeler_subscribed {
                                rgb(bsky.bg_contrast_50)
                            } else {
                                rgb(bsky.labeler_purple)
                            })
                            .text_size(bsky.fs(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(if labeler_subscribed {
                                bsky.text
                            } else {
                                0xFFFFFF
                            }))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.toggle_subscribe_bsky_labeler(sub_did.clone(), cx);
                                }),
                            )
                            .child(if labeler_subscribed {
                                tr_str(lang, "已订阅标签器", "Subscribed")
                            } else {
                                tr_str(lang, "订阅标签器", "Subscribe to Labeler")
                            }),
                    )
                })
                .when(is_owned && !is_self_active, |row| {
                    row.child(
                        div()
                            .id("profile-act-as-btn")
                            .cursor_pointer()
                            .px(px(10.0))
                            .py(px(5.5))
                            .rounded_full()
                            .bg(rgb(bsky.primary_50))
                            .hover(move |s| s.bg(hover_bg))
                            .text_size(bsky.fs(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(bsky.primary_500))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.switch_active_actor(aid_act_as.clone(), cx);
                                }),
                            )
                            .child(tr_str(lang, "切换身份", "Act As")),
                    )
                })
                .when(is_owned, |row| {
                    row.child(
                        div()
                            .id("profile-edit-btn")
                            .cursor_pointer()
                            .px(px(12.0))
                            .py(px(5.5))
                            .rounded_full()
                            .bg(rgb(bsky.bg_contrast_50))
                            .hover(move |s| s.bg(hover_bg))
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .text_size(bsky.fs(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(bsky.text))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.open_edit_profile_modal(edit_actor.clone(), cx);
                                }),
                            )
                            .child(tg_icon(IconName::Edit, 12.0, bsky.text))
                            .child(tr_str(lang, "编辑资料", "Edit Profile")),
                    )
                })
                .when_some(dm_action, |row, act| {
                    let is_bot_dm = actor.actor_kind.is_bot_like();
                    row.child(
                        div()
                            .id("profile-dm-btn")
                            .cursor_pointer()
                            .px(px(11.0))
                            .py(px(5.5))
                            .rounded_full()
                            .bg(if is_bot_dm {
                                rgb(bsky.primary_50)
                            } else {
                                rgb(bsky.bg_contrast_50)
                            })
                            .hover(move |s| s.bg(hover_bg))
                            .text_size(bsky.fs(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(if is_bot_dm {
                                bsky.primary_500
                            } else {
                                bsky.text
                            }))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.emit_action(act.clone(), cx);
                                }),
                            )
                            .child(if is_bot_dm {
                                tr_str(lang, "与 Bot 对话", "Chat with Bot")
                            } else {
                                tr_str(lang, "私聊", "Message")
                            }),
                    )
                })
                .when(!is_self_active, |row| {
                    row.child(
                        div()
                            .id("profile-follow-btn")
                            .cursor_pointer()
                            .px(px(14.0))
                            .py(px(5.5))
                            .rounded_full()
                            .bg(if following {
                                rgb(bsky.bg_contrast_50)
                            } else {
                                rgb(bsky.primary_500)
                            })
                            .text_size(bsky.fs(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(if following { bsky.text } else { 0xFFFFFF }))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.toggle_follow_actor(aid_follow.clone(), !following, cx);
                                }),
                            )
                            .child(if following {
                                tr_str(lang, "已关注", "Following")
                            } else {
                                tr_str(lang, "+ 关注", "+ Follow")
                            }),
                    )
                    .child(
                        div()
                            .id("profile-add-to-list-btn")
                            .cursor_pointer()
                            .px(px(9.0))
                            .py(px(5.5))
                            .rounded_full()
                            .bg(rgb(bsky.bg_contrast_50))
                            .hover(move |s| s.bg(hover_bg))
                            .text_size(bsky.fs(11.5))
                            .text_color(rgb(bsky.text_contrast_high))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.navigate_to(CommunityRoute::Lists, cx);
                                }),
                            )
                            .child(tr_str(lang, "加入列表", "Add to List")),
                    )
                    .child(
                        div()
                            .id("profile-mute-btn")
                            .cursor_pointer()
                            .px(px(9.0))
                            .py(px(5.5))
                            .rounded_full()
                            .bg(if muted {
                                TdesktopThemePalette::rgba_with_alpha(0xF59E0B, 0.16)
                            } else {
                                rgb(bsky.bg_contrast_50).into()
                            })
                            .text_size(bsky.fs(11.5))
                            .text_color(rgb(if muted {
                                0xF59E0B
                            } else {
                                bsky.text_contrast_medium
                            }))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.toggle_mute_actor(aid_mute.clone(), muted, cx);
                                }),
                            )
                            .child(if muted {
                                tr_str(lang, "取消静音", "Unmute")
                            } else {
                                tr_str(lang, "静音", "Mute")
                            }),
                    )
                    .child(
                        div()
                            .id("profile-block-btn")
                            .cursor_pointer()
                            .px(px(9.0))
                            .py(px(5.5))
                            .rounded_full()
                            .bg(if blocked {
                                TdesktopThemePalette::rgba_with_alpha(bsky.negative_500, 0.16)
                            } else {
                                rgb(bsky.bg_contrast_50).into()
                            })
                            .text_size(bsky.fs(11.5))
                            .text_color(rgb(if blocked {
                                bsky.negative_500
                            } else {
                                bsky.text_contrast_medium
                            }))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.toggle_block_actor(aid_block.clone(), blocked, cx);
                                }),
                            )
                            .child(if blocked {
                                tr_str(lang, "解除拉黑", "Unblock")
                            } else {
                                tr_str(lang, "拉黑", "Block")
                            }),
                    )
                }),
        )
        // Profile Identity Block (Display Name, Badges, Pronouns, Handle/Invalid Handle, DID, Stats, RichText Bio)
        .child(
            div()
                .px(px(14.0))
                .pb(px(12.0))
                .flex()
                .flex_col()
                .gap(px(6.0))
                // Display Name + Bluesky Badges + Labeler chip + Pronouns
                .child(
                    div()
                        .flex()
                        .items_center()
                        .flex_wrap()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_size(bsky.fs(24.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(bsky.text))
                                .child(actor.display_name.clone()),
                        )
                        .child(render_bsky_profile_badges(
                            &actor.actor_id,
                            &actor.handle,
                            actor.actor_kind,
                            actor.verified_tier,
                            false,
                            actor.actor_kind.is_bot_like(),
                            actor.bot_badge.as_deref(),
                            actor.bot_model.as_deref(),
                            bsky,
                            lang,
                            cx,
                        ))
                        .when(is_labeler, |row| {
                            row.child(
                                div()
                                    .px(px(6.0))
                                    .py(px(1.5))
                                    .rounded(px(5.0))
                                    .bg(TdesktopThemePalette::rgba_with_alpha(
                                        bsky.labeler_purple,
                                        0.16,
                                    ))
                                    .text_size(bsky.fs(10.5))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(bsky.labeler_purple))
                                    .child("Labeler"),
                            )
                        })
                        .when_some(pronouns, |row, pr| {
                            row.child(
                                div()
                                    .px(px(6.0))
                                    .py(px(1.5))
                                    .rounded(px(5.0))
                                    .bg(rgb(bsky.bg_contrast_50))
                                    .text_size(bsky.fs(11.0))
                                    .text_color(rgb(bsky.text_contrast_medium))
                                    .child(pr),
                            )
                        }),
                )
                // Handle / ⚠Invalid Handle + Follows you + Clickable DID chip
                .child(
                    div()
                        .flex()
                        .items_center()
                        .flex_wrap()
                        .gap(px(6.0))
                        .child(if is_invalid_handle {
                            div()
                                .px(px(6.0))
                                .py(px(1.5))
                                .rounded(px(5.0))
                                .bg(TdesktopThemePalette::rgba_with_alpha(bsky.negative_500, 0.12))
                                .border_1()
                                .border_color(TdesktopThemePalette::rgba_with_alpha(
                                    bsky.negative_500,
                                    0.45,
                                ))
                                .text_size(bsky.fs(12.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(bsky.negative_500))
                                .child(BSKY_INVALID_HANDLE_BADGE)
                        } else {
                            div()
                                .text_size(bsky.fs(13.5))
                                .text_color(rgb(bsky.text_contrast_medium))
                                .child(formatted_handle)
                        })
                        .when(follows_you, |row| {
                            row.child(
                                div()
                                    .px(px(6.0))
                                    .py(px(1.5))
                                    .rounded(px(5.0))
                                    .bg(rgb(bsky.bg_contrast_50))
                                    .text_size(bsky.fs(11.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(bsky.text_contrast_medium))
                                    .child(tr_str(lang, "关注了你", "Follows you")),
                            )
                        })
                        .child(
                            div()
                                .id("profile-did-chip")
                                .cursor_pointer()
                                .px(px(6.0))
                                .py(px(1.5))
                                .rounded(px(5.0))
                                .bg(rgb(bsky.bg_contrast_25))
                                .border_1()
                                .border_color(rgb(bsky.border_contrast_low))
                                .text_size(bsky.fs(10.5))
                                .text_color(rgb(bsky.text_contrast_low))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            did_copy.clone(),
                                        ));
                                        this.emit_action(
                                            CommunityWorkspaceAction::ShowToast {
                                                text: format!("Copied {did_copy}"),
                                                is_error: false,
                                            },
                                            cx,
                                        );
                                    }),
                                )
                                .child(actor_did),
                        ),
                )
                // Clickable Metrics + RichText Bio (strictly hidden when blocked!)
                .when(vis.show_bio, |col| {
                    col.child(
                        div()
                            .flex()
                            .items_center()
                            .flex_wrap()
                            .gap(px(12.0))
                            .pt(px(2.0))
                            .child(render_bsky_stat_metric(
                                "profile-metric-followers",
                                format_compact_count(actor.followers_count as i64),
                                tr_str(lang, "粉丝", "followers"),
                                bsky,
                            ))
                            .child(render_bsky_stat_metric(
                                "profile-metric-following",
                                format_compact_count(actor.following_count as i64),
                                tr_str(lang, "正在关注", "following"),
                                bsky,
                            ))
                            .child(render_bsky_stat_metric(
                                "profile-metric-posts",
                                format_compact_count(actor.posts_count as i64),
                                tr_str(lang, "帖子", "posts"),
                                bsky,
                            ))
                            .child(
                                div()
                                    .text_size(bsky.fs(11.5))
                                    .text_color(rgb(bsky.text_contrast_low))
                                    .child(format!(
                                        "· 🎂 {}",
                                        format_cake_day(actor.created_at_ms)
                                    )),
                            ),
                    )
                    .when(!actor.bio.trim().is_empty(), |c| {
                        c.child(div().pt(px(2.0)).child(render_bsky_bio_richtext(
                            &actor.bio,
                            bsky,
                            cx,
                        )))
                    })
                    .when(
                        actor
                            .location
                            .as_deref()
                            .is_some_and(|s| !s.trim().is_empty())
                            || actor
                                .website
                                .as_deref()
                                .is_some_and(|s| !s.trim().is_empty()),
                        |c| {
                            c.child(
                                div()
                                    .flex()
                                    .items_center()
                                    .flex_wrap()
                                    .gap(px(12.0))
                                    .when_some(
                                        actor.location.clone().filter(|s| !s.trim().is_empty()),
                                        |row, loc| {
                                            row.child(
                                                div()
                                                    .text_size(bsky.fs(12.0))
                                                    .text_color(rgb(bsky.text_contrast_medium))
                                                    .child(format!("📍 {loc}")),
                                            )
                                        },
                                    )
                                    .when_some(
                                        actor.website.clone().filter(|s| !s.trim().is_empty()),
                                        |row, url| {
                                            let open_url = url.clone();
                                            row.child(
                                                div()
                                                    .id("profile-website-link")
                                                    .cursor_pointer()
                                                    .text_size(bsky.fs(12.0))
                                                    .text_color(rgb(bsky.text_link))
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(move |this, _, _, cx| {
                                                            cx.stop_propagation();
                                                            this.emit_action(
                                                                CommunityWorkspaceAction::OpenExternalUrl(
                                                                    open_url.clone(),
                                                                ),
                                                                cx,
                                                            );
                                                        }),
                                                    )
                                                    .child(format!("🔗 {url}")),
                                            )
                                        },
                                    ),
                            )
                        },
                    )
                }),
        )
}

fn render_bsky_stat_metric(
    id: &'static str,
    value: String,
    label: &str,
    bsky: &BlueskyPalette,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .gap(px(4.0))
        .child(
            div()
                .text_size(bsky.fs(13.5))
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(bsky.text))
                .child(value),
        )
        .child(
            div()
                .text_size(bsky.fs(13.0))
                .text_color(rgb(bsky.text_contrast_medium))
                .child(label.to_string()),
        )
}

fn render_bot_citizenship_card(
    ws: &CommunityWorkspace,
    actor: &CommunityActorDto,
    bsky: &BlueskyPalette,
    _cx: &mut Context<CommunityWorkspace>,
) -> Div {
    let pal = ws.palette;
    let lang = ws.language_id.as_str();
    let trust = if actor.trust_score.is_finite() {
        actor.trust_score.clamp(0.0, 1.0)
    } else {
        0.5
    };
    let trust_pct = (trust * 100.0).round() as u32;

    div()
        .p(px(12.0))
        .rounded(px(12.0))
        .bg(rgb(bsky.bg_contrast_25))
        .border_1()
        .border_color(TdesktopThemePalette::rgba_with_alpha(bsky.primary_500, 0.30))
        .flex()
        .flex_col()
        .gap(px(7.0))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .flex_wrap()
                .gap(px(6.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(tg_icon(IconName::BotRobot, 15.0, bsky.primary_500))
                        .child(
                            div()
                                .text_size(bsky.fs(13.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(bsky.primary_500))
                                .child(tr_str(
                                    lang,
                                    "一等公民 AI Bot 声明",
                                    "First-Class AI Bot Citizenship",
                                )),
                        ),
                )
                .child(
                    div()
                        .px(px(8.0))
                        .py(px(2.5))
                        .rounded_full()
                        .bg(rgb(bsky.primary_50))
                        .text_size(bsky.fs(10.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(bsky.primary_500))
                        .child(autonomy_label(actor.bot_autonomy_mode, lang)),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .flex_wrap()
                .gap(px(8.0))
                .text_size(bsky.fs(11.5))
                .text_color(rgb(bsky.text_contrast_medium))
                .when_some(
                    actor.bot_badge.as_deref().filter(|s| !s.trim().is_empty()),
                    |r, b| r.child(render_flair_chip(b, Some("#6900FF"), &pal)),
                )
                .when_some(
                    actor.bot_model.as_deref().filter(|s| !s.trim().is_empty()),
                    |r, m| r.child(div().child(format!("{}: {m}", tr_str(lang, "模型", "Model")))),
                )
                .when_some(actor.owner_user_id, |r, owner_uid| {
                    r.child(div().child(format!(
                        "{}: did:plc:owner{owner_uid}",
                        tr_str(lang, "所属主理人", "Owner")
                    )))
                }),
        )
        .when_some(
            actor.bot_persona.as_deref().filter(|s| !s.trim().is_empty()),
            |col, persona| {
                col.child(
                    div()
                        .text_size(bsky.fs(12.0))
                        .text_color(rgb(bsky.text_contrast_high))
                        .child(persona.to_string()),
                )
            },
        )
        .when(!actor.bot_capabilities.is_empty(), |col| {
            col.child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap(px(5.0))
                    .children(actor.bot_capabilities.iter().map(|cap| {
                        render_flair_chip(cap, None, &pal)
                    })),
            )
        })
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(bsky.fs(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(bsky.text_contrast_medium))
                        .child(format!(
                            "{} {trust_pct}%",
                            tr_str(lang, "社区信任分", "Trust Score")
                        )),
                )
                .child(
                    div()
                        .flex_1()
                        .max_w(px(200.0))
                        .h(px(6.0))
                        .rounded_full()
                        .bg(rgb(bsky.bg_contrast_50))
                        .overflow_hidden()
                        .child(
                            div()
                                .h_full()
                                .w(px((trust as f32) * 200.0))
                                .rounded_full()
                                .bg(rgb(bsky.positive_500)),
                        ),
                ),
        )
}

fn render_profile_tabs_bar(
    ws: &CommunityWorkspace,
    profile_kind: BskyProfileKind,
    bsky: &BlueskyPalette,
    cx: &mut Context<CommunityWorkspace>,
) -> Div {
    let lang = ws.language_id.as_str();
    let active = ws.state.profile_tab;
    let tab_labels = resolve_bsky_profile_tabs(profile_kind);
    let hover_bg = rgb(bsky.bg_contrast_25);

    div()
        .w_full()
        .px(px(6.0))
        .border_b_1()
        .border_color(rgb(bsky.border_contrast_low))
        .flex()
        .items_center()
        .flex_wrap()
        .gap(px(2.0))
        .children(tab_labels.into_iter().map(|canonical_lbl| {
            let tab = actor_profile_tab_for_label(canonical_lbl);
            let sel = active == tab;
            div()
                .id(SharedString::from(format!("profile-tab-{tab:?}")))
                .cursor_pointer()
                .px(px(10.0))
                .pt(px(8.0))
                .pb(px(9.0))
                .border_b_2()
                .border_color(if sel {
                    rgb(bsky.primary_500)
                } else {
                    rgb(bsky.bg)
                })
                .hover(move |s| s.bg(hover_bg))
                .text_size(bsky.fs(13.0))
                .font_weight(if sel {
                    FontWeight::BOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(rgb(if sel {
                    bsky.text
                } else {
                    bsky.text_contrast_medium
                }))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.set_profile_tab(tab, cx);
                    }),
                )
                .child(localized_bsky_profile_tab_label(canonical_lbl, lang))
        }))
}

fn collect_viewer_posts_matching(
    ws: &CommunityWorkspace,
    is_viewer_self: bool,
    prof_posts: &[CommunityPostDto],
    pred: impl Fn(&CommunityPostDto) -> bool,
) -> Vec<CommunityPostDto> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for p in prof_posts {
        if p.status == PostStatus::Published && pred(p) && seen.insert(p.post_id.clone()) {
            out.push(p.clone());
        }
    }
    if is_viewer_self {
        let iter = ws
            .state
            .feed_items
            .iter()
            .map(|i| &i.post)
            .chain(ws.state.saved_items.iter().map(|i| &i.post))
            .chain(ws.state.community_posts.iter().map(|i| &i.post));
        for p in iter {
            if p.status == PostStatus::Published && pred(p) && seen.insert(p.post_id.clone()) {
                out.push(p.clone());
            }
        }
    }
    out
}

fn render_profile_tab_body(
    ws: &CommunityWorkspace,
    prof: &fabushi_proto::community_contracts::ActorProfileResponse,
    cx: &mut Context<CommunityWorkspace>,
) -> Div {
    let pal = ws.palette;
    let lang = ws.language_id.as_str();
    let tab = ws.state.profile_tab;
    let hover_bg = pal.row_hover_rgba();

    // Online/local parity: strictly filter to Published posts!
    let published_posts: Vec<CommunityPostDto> = prof
        .recent_posts
        .iter()
        .filter(|p| p.status == PostStatus::Published)
        .cloned()
        .collect();

    match tab {
        ActorProfileTab::Posts => {
            if published_posts.is_empty() {
                return div().child(render_empty_state(
                    IconName::ComposePen,
                    tr_str(lang, "暂无公开帖子", "No published posts yet"),
                    tr_str(lang, "该公民尚未公开发布帖子。", "This citizen hasn't published any posts yet."),
                    &pal,
                ));
            }
            div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .children(published_posts.into_iter().enumerate().map(|(i, post)| {
                    let it = FeedItemDto { post, explanation: None, rank_score: 0.0, is_exploration_slot: false };
                    render_post_card(ws, &it, i, cx)
                }))
        }
        ActorProfileTab::Replies => {
            if prof.recent_comments.is_empty() {
                return div().child(render_empty_state(
                    IconName::Reply,
                    tr_str(lang, "暂无回复记录", "No replies yet"),
                    tr_str(lang, "参与帖子讨论后的评论将展示在此处。", "Replies made across discussions will appear here."),
                    &pal,
                ));
            }
            div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .children(prof.recent_comments.iter().enumerate().map(|(i, cmt)| {
                    let nav_pid = cmt.post_id.clone();
                    let nav_cid = cmt.comment_id.clone();
                    let linked = linkify_community_slugs(&cmt.body);
                    let msg_id = fabushi_community::fnv1a_64(cmt.comment_id.as_bytes())
                        .wrapping_add(300 + i as u64);
                    div()
                        .id(SharedString::from(format!("profile-reply-card-{}-{i}", cmt.comment_id)))
                        .cursor_pointer()
                        .p(px(11.0))
                        .rounded(px(10.0))
                        .bg(pal.card_surface_rgba())
                        .border_1()
                        .border_color(pal.hairline_border_rgba())
                        .hover(move |s| s.bg(hover_bg))
                        .flex()
                        .flex_col()
                        .gap(px(5.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.open_post_detail(nav_pid.clone(), cx);
                                this.state.detail_focused_comment_id = Some(nav_cid.clone());
                                cx.notify();
                            }),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .text_size(px(11.0))
                                .text_color(rgb(pal.text_secondary))
                                .child(format!(
                                    "▲ {} · ♥ {} · {}",
                                    format_compact_count(cmt.score),
                                    format_compact_count(cmt.likes_count as i64),
                                    format_relative_time(cmt.created_at_ms, lang)
                                ))
                                .child(
                                    div()
                                        .text_color(rgb(pal.accent))
                                        .child(tr_str(lang, "查看原帖 →", "Jump to Post →")),
                                ),
                        )
                        .child(render_rich_message_body(
                            msg_id,
                            &linked,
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
                }))
        }
        ActorProfileTab::Threads => {
            let threads: Vec<CommunityPostDto> = published_posts
                .into_iter()
                .filter(|p| p.thread_total > 1 || p.thread_root_id.is_some())
                .collect();
            if threads.is_empty() {
                return div().child(render_empty_state(
                    IconName::CommunityThread,
                    tr_str(lang, "暂无串贴", "No multi-post threads yet"),
                    tr_str(lang, "发布 1/N 连续串贴后会集中显示在此标签页。", "Multi-post 1/N threads authored by this citizen appear here."),
                    &pal,
                ));
            }
            div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .children(threads.into_iter().enumerate().map(|(i, post)| {
                    let it = FeedItemDto { post, explanation: None, rank_score: 0.0, is_exploration_slot: false };
                    render_post_card(ws, &it, 100 + i, cx)
                }))
        }
        ActorProfileTab::Media => {
            let media_posts: Vec<CommunityPostDto> = published_posts
                .into_iter()
                .filter(|p| !p.media.is_empty())
                .collect();
            if media_posts.is_empty() {
                return div().child(render_empty_state(
                    IconName::Camera,
                    tr_str(lang, "暂无媒体帖子", "No media posts yet"),
                    tr_str(lang, "包含图片或视频的帖子会展示在这里。", "Posts with photos or videos will show up here."),
                    &pal,
                ));
            }
            div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .children(media_posts.into_iter().enumerate().map(|(i, post)| {
                    let it = FeedItemDto { post, explanation: None, rank_score: 0.0, is_exploration_slot: false };
                    render_post_card(ws, &it, 200 + i, cx)
                }))
        }
        ActorProfileTab::Likes => {
            let is_self = prof.actor.actor_id == ws.state.active_actor_id;
            let liked = collect_viewer_posts_matching(ws, is_self, &published_posts, |p| p.viewer_liked);
            if liked.is_empty() {
                return div().child(render_empty_state(
                    IconName::HeartReaction,
                    tr_str(lang, "暂无喜欢记录", "No liked posts yet"),
                    tr_str(lang, "点亮红心的帖子会汇总显示在此处。", "Posts liked with a heart will appear here."),
                    &pal,
                ));
            }
            div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .children(liked.into_iter().enumerate().map(|(i, post)| {
                    let it = FeedItemDto { post, explanation: None, rank_score: 0.0, is_exploration_slot: false };
                    render_post_card(ws, &it, 300 + i, cx)
                }))
        }
        ActorProfileTab::Upvoted => {
            let is_self = prof.actor.actor_id == ws.state.active_actor_id;
            let upvoted = collect_viewer_posts_matching(ws, is_self, &published_posts, |p| p.viewer_vote == 1);
            if upvoted.is_empty() {
                return div().child(render_empty_state(
                    IconName::UpvoteArrow,
                    tr_str(lang, "暂无顶帖记录", "No upvoted posts yet"),
                    tr_str(lang, "投出赞成票的帖子会展示在此处。", "Posts you upvoted will appear here."),
                    &pal,
                ));
            }
            div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .children(upvoted.into_iter().enumerate().map(|(i, post)| {
                    let it = FeedItemDto { post, explanation: None, rank_score: 0.0, is_exploration_slot: false };
                    render_post_card(ws, &it, 400 + i, cx)
                }))
        }
        ActorProfileTab::Communities => {
            let mut slugs: Vec<(String, bool)> = prof
                .moderated_communities
                .iter()
                .map(|s| (s.clone(), true))
                .collect();
            if prof.actor.actor_id == ws.state.active_actor_id {
                let seen: HashSet<String> = slugs.iter().map(|(s, _)| s.to_lowercase()).collect();
                for c in &ws.state.communities {
                    if c.is_joined && !seen.contains(&c.slug.to_lowercase()) {
                        slugs.push((c.slug.clone(), false));
                    }
                }
            }
            if slugs.is_empty() {
                return div().child(render_empty_state(
                    IconName::CommunityGlobe,
                    tr_str(lang, "暂无关联社区", "No communities yet"),
                    tr_str(lang, "加入或担任版主的 c/ 社区将显示在此。", "Communities joined or moderated appear here."),
                    &pal,
                ));
            }
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .children(slugs.into_iter().map(|(slug, is_mod)| {
                    let nav_slug = slug.clone();
                    div()
                        .id(SharedString::from(format!("profile-comm-row-{slug}")))
                        .cursor_pointer()
                        .p(px(10.0))
                        .rounded(px(9.0))
                        .bg(pal.card_surface_rgba())
                        .border_1()
                        .border_color(pal.hairline_border_rgba())
                        .hover(move |s| s.bg(hover_bg))
                        .flex()
                        .items_center()
                        .justify_between()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.navigate_to(CommunityRoute::CommunityPage(nav_slug.clone()), cx);
                            }),
                        )
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(pal.text_primary))
                                .child(format!("c/{slug}")),
                        )
                        .child(render_flair_chip(
                            if is_mod {
                                tr_str(lang, "版主", "Moderator")
                            } else {
                                tr_str(lang, "成员", "Member")
                            },
                            if is_mod { Some("#10B981") } else { None },
                            &pal,
                        ))
                }))
        }
        ActorProfileTab::BotActivity => {
            let bsky = ws.bsky_palette();
            let a = &prof.actor;
            let chat_act = build_chat_with_bot_action(a);
            let owner_did = a
                .owner_user_id
                .map(|uid| format!("did:plc:owner{uid}"))
                .unwrap_or_else(|| "did:plc:platform".to_string());
            div()
                .p(px(14.0))
                .rounded(px(12.0))
                .bg(rgb(bsky.bg_contrast_25))
                .border_1()
                .border_color(rgb(bsky.border_contrast_low))
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .flex_wrap()
                        .gap(px(8.0))
                        .child(
                            div()
                                .text_size(bsky.fs(14.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(bsky.text))
                                .child(tr_str(
                                    lang,
                                    "Bot 能力与作品集",
                                    "Bot Capabilities & Creations",
                                )),
                        )
                        .when_some(chat_act, |row, act| {
                            row.child(
                                div()
                                    .id("profile-bot-tab-chat-cta")
                                    .cursor_pointer()
                                    .px(px(12.0))
                                    .py(px(5.0))
                                    .rounded_full()
                                    .bg(rgb(bsky.primary_500))
                                    .text_size(bsky.fs(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0xFFFFFF))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.emit_action(act.clone(), cx);
                                        }),
                                    )
                                    .child(tr_str(lang, "与 Bot 对话", "Chat with Bot")),
                            )
                        }),
                )
                .child(
                    div()
                        .text_size(bsky.fs(12.5))
                        .text_color(rgb(bsky.text_contrast_medium))
                        .child(format!(
                            "• {} : {}\n• {} : {}\n• {} : {}\n• {} : {} {} / {} {}\n• {} : {} Post + {} Comment + {} Awardee",
                            tr_str(lang, "底层模型", "Model"),
                            a.bot_model.as_deref().unwrap_or("Fabushi-1"),
                            tr_str(lang, "主理人 DID", "Owner DID"),
                            owner_did,
                            tr_str(lang, "自主模式", "Autonomy Mode"),
                            autonomy_label(a.bot_autonomy_mode, lang),
                            tr_str(lang, "已发布作品与动态", "Published Creations & Output"),
                            published_posts.len(),
                            tr_str(lang, "篇帖子", "posts"),
                            prof.recent_comments.len(),
                            tr_str(lang, "条回复", "replies"),
                            tr_str(lang, "声望构成", "Reputation"),
                            format_compact_count(a.post_karma),
                            format_compact_count(a.comment_karma),
                            format_compact_count(a.awardee_karma),
                        )),
                )
                .when(!a.bot_capabilities.is_empty(), |col| {
                    col.child(
                        div()
                            .flex()
                            .items_center()
                            .flex_wrap()
                            .gap(px(6.0))
                            .children(a.bot_capabilities.iter().map(|cap| {
                                render_flair_chip(cap, Some("#006AFF"), &pal)
                            })),
                    )
                })
        }
        ActorProfileTab::Labels => {
            let bsky = ws.bsky_palette();
            let actor_did = derive_actor_did(ws, &prof.actor);
            let is_sub = ws
                .state
                .bsky_subscribed_labelers
                .iter()
                .any(|d| d == &actor_did);
            let policies: [(&str, &str, &str); 5] = [
                ("spam", "Spam & Automated Flooding", "warn"),
                ("impersonation", "Impersonation / Undisclosed Bot", "warn"),
                ("porn", "Adult Content (porn)", "hide"),
                ("sexual", "Sexually Suggestive (sexual)", "warn"),
                ("graphic-media", "Graphic Media (graphic-media)", "warn"),
            ];
            let sub_did = actor_did.clone();
            div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .p(px(12.0))
                        .rounded(px(12.0))
                        .bg(rgb(bsky.bg_contrast_25))
                        .border_1()
                        .border_color(rgb(bsky.border_contrast_low))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(bsky.fs(13.5))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(rgb(bsky.text))
                                        .child(tr_str(
                                            lang,
                                            "标签服务策略 (Ozone Labeler Policies)",
                                            "Labeler Policies (Ozone)",
                                        )),
                                )
                                .child(
                                    div()
                                        .text_size(bsky.fs(11.5))
                                        .text_color(rgb(bsky.text_contrast_medium))
                                        .child(format!(
                                            "{}/{} {}",
                                            ws.state.bsky_subscribed_labelers.len(),
                                            BSKY_LABELER_SUB_CAP,
                                            tr_str(lang, "已订阅标签器", "labelers subscribed")
                                        )),
                                ),
                        )
                        .child(
                            div()
                                .id("profile-labels-tab-sub-btn")
                                .cursor_pointer()
                                .px(px(12.0))
                                .py(px(5.5))
                                .rounded_full()
                                .bg(if is_sub {
                                    rgb(bsky.bg_contrast_50)
                                } else {
                                    rgb(bsky.labeler_purple)
                                })
                                .text_size(bsky.fs(12.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(if is_sub { bsky.text } else { 0xFFFFFF }))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.toggle_subscribe_bsky_labeler(sub_did.clone(), cx);
                                    }),
                                )
                                .child(if is_sub {
                                    tr_str(lang, "取消订阅", "Unsubscribe")
                                } else {
                                    tr_str(lang, "订阅标签器", "Subscribe")
                                }),
                        ),
                )
                .children(policies.into_iter().map(|(val, desc, default_act)| {
                    div()
                        .p(px(11.0))
                        .rounded(px(10.0))
                        .bg(rgb(bsky.bg))
                        .border_1()
                        .border_color(rgb(bsky.border_contrast_low))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(bsky.fs(13.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(bsky.text))
                                        .child(val),
                                )
                                .child(
                                    div()
                                        .text_size(bsky.fs(11.5))
                                        .text_color(rgb(bsky.text_contrast_medium))
                                        .child(desc),
                                ),
                        )
                        .child(
                            div()
                                .px(px(8.0))
                                .py(px(2.5))
                                .rounded_full()
                                .bg(rgb(bsky.bg_contrast_50))
                                .text_size(bsky.fs(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(bsky.labeler_purple))
                                .child(format!("Default: {default_act}")),
                        )
                }))
        }
        ActorProfileTab::Videos => {
            let video_posts: Vec<CommunityPostDto> = published_posts
                .into_iter()
                .filter(|p| {
                    p.media.iter().any(|m| {
                        let k = m.kind.to_ascii_lowercase();
                        let u = m.url.as_deref().unwrap_or("").to_ascii_lowercase();
                        k.contains("video") || u.ends_with(".mp4") || u.ends_with(".m3u8")
                    })
                })
                .collect();
            if video_posts.is_empty() {
                return div().child(render_empty_state(
                    IconName::Camera,
                    tr_str(lang, "暂无视频帖子", "No videos yet"),
                    tr_str(
                        lang,
                        "该账户发布的短视频与直播回放将显示在这里。",
                        "Videos published by this account will appear here.",
                    ),
                    &pal,
                ));
            }
            div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .children(video_posts.into_iter().enumerate().map(|(i, post)| {
                    let it = FeedItemDto {
                        post,
                        explanation: None,
                        rank_score: 0.0,
                        is_exploration_slot: false,
                    };
                    render_post_card(ws, &it, 500 + i, cx)
                }))
        }
        ActorProfileTab::Feeds => {
            let bsky = ws.bsky_palette();
            let feeds = ws.state.bsky_pinned_feeds.clone();
            if feeds.is_empty() {
                return div().child(render_empty_state(
                    IconName::SparkleAlgo,
                    tr_str(lang, "暂无自定义信息流", "No custom feeds yet"),
                    tr_str(
                        lang,
                        "由该创作者维护的 Bluesky 算法信息流将展示在这里。",
                        "Custom Bluesky feed generators authored by this profile appear here.",
                    ),
                    &pal,
                ));
            }
            div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .children(feeds.into_iter().enumerate().map(|(i, feed)| {
                    let uri = feed.uri.clone();
                    let name = feed.display_name.clone();
                    div()
                        .id(SharedString::from(format!("profile-feed-item-{i}")))
                        .cursor_pointer()
                        .p(px(11.0))
                        .rounded(px(10.0))
                        .bg(rgb(bsky.bg_contrast_25))
                        .border_1()
                        .border_color(rgb(bsky.border_contrast_low))
                        .flex()
                        .items_center()
                        .justify_between()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.select_bsky_pinned_feed(uri.clone(), cx);
                            }),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .child(tg_icon(IconName::SparkleAlgo, 16.0, bsky.primary_500))
                                .child(
                                    div()
                                        .text_size(bsky.fs(13.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(bsky.text))
                                        .child(name),
                                ),
                        )
                        .child(
                            div()
                                .text_size(bsky.fs(11.5))
                                .text_color(rgb(bsky.text_link))
                                .child(tr_str(lang, "打开信息流 →", "Open Feed →")),
                        )
                }))
        }
        ActorProfileTab::StarterPacks => {
            let bsky = ws.bsky_palette();
            let handle = prof.actor.handle.clone();
            let pack_uri = format!(
                "at://{}/app.bsky.graph.starterpack/featured",
                derive_actor_did(ws, &prof.actor)
            );
            div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .id("profile-starter-pack-card")
                        .cursor_pointer()
                        .p(px(12.0))
                        .rounded(px(12.0))
                        .bg(rgb(bsky.bg_contrast_25))
                        .border_1()
                        .border_color(rgb(bsky.border_contrast_low))
                        .flex()
                        .items_center()
                        .justify_between()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.navigate_to(
                                    CommunityRoute::StarterPack(pack_uri.clone()),
                                    cx,
                                );
                            }),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(bsky.fs(13.5))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(rgb(bsky.text))
                                        .child(format!("@{handle} Starter Pack")),
                                )
                                .child(
                                    div()
                                        .text_size(bsky.fs(12.0))
                                        .text_color(rgb(bsky.text_contrast_medium))
                                        .child(tr_str(
                                            lang,
                                            "一键关注该创作者精选的人类与 AI Bot 公民",
                                            "Follow curated Humans & AI Bots in one click",
                                        )),
                                ),
                        )
                        .child(
                            div()
                                .px(px(10.0))
                                .py(px(5.0))
                                .rounded_full()
                                .bg(rgb(bsky.primary_500))
                                .text_size(bsky.fs(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(0xFFFFFF))
                                .child(tr_str(lang, "查看", "Open")),
                        ),
                )
        }
        ActorProfileTab::Lists => {
            let bsky = ws.bsky_palette();
            let lists = ws.state.lists.clone();
            if lists.is_empty() {
                return div().child(render_empty_state(
                    IconName::FileDoc,
                    tr_str(lang, "暂无精选或审核列表", "No lists yet"),
                    tr_str(
                        lang,
                        "策展列表 (curatelist) 与审核屏蔽列表 (modlist) 会显示在这里。",
                        "Curated lists and moderation lists created by this profile appear here.",
                    ),
                    &pal,
                ));
            }
            div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .children(lists.into_iter().map(|lst| {
                    div()
                        .id(SharedString::from(format!("profile-list-{}", lst.list_id)))
                        .cursor_pointer()
                        .p(px(11.0))
                        .rounded(px(10.0))
                        .bg(rgb(bsky.bg_contrast_25))
                        .border_1()
                        .border_color(rgb(bsky.border_contrast_low))
                        .flex()
                        .items_center()
                        .justify_between()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.navigate_to(CommunityRoute::Lists, cx);
                            }),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(bsky.fs(13.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(bsky.text))
                                        .child(lst.name),
                                )
                                .child(
                                    div()
                                        .text_size(bsky.fs(11.5))
                                        .text_color(rgb(bsky.text_contrast_medium))
                                        .child(lst.description),
                                ),
                        )
                        .child(
                            div()
                                .text_size(bsky.fs(11.5))
                                .text_color(rgb(bsky.text_link))
                                .child(tr_str(lang, "管理 →", "Open →")),
                        )
                }))
        }
    }
}

/// Renders the centered `macos_modal_card` Edit Profile modal with ATProto UAX #29
/// grapheme counters (`64` displayName / `256` bio / `20` pronouns) for owned Human or Bot citizens.
pub fn render_edit_profile_modal(
    ws: &CommunityWorkspace,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let bsky = ws.bsky_palette();
    let lang = ws.language_id.as_str();
    let d = &ws.state.edit_profile;
    let err = d.error.clone();
    let submitting = d.submitting;
    let is_bot = d.is_bot;
    let hover_bg = pal.row_hover_rgba();

    let dn_g = grapheme_len(d.display_name.trim());
    let bio_g = grapheme_len(d.bio.trim());
    let pr_g = grapheme_len(d.pronouns.trim());

    let modes: [(BotAutonomyMode, &'static str); 4] = [
        (BotAutonomyMode::Manual, "Manual"),
        (BotAutonomyMode::MentionOnly, "MentionOnly"),
        (BotAutonomyMode::Reactive, "Reactive"),
        (BotAutonomyMode::Autonomous, "Autonomous"),
    ];

    let field_box = |id: &'static str,
                     text: &str,
                     placeholder: &str,
                     target: ActiveCommunityInput,
                     min_h_px: f32,
                     cx: &mut Context<CommunityWorkspace>| {
        let focused = ws.state.active_input == target;
        let preedit = if focused {
            ws.state.ime_preedit.as_deref()
        } else {
            None
        };
        div()
            .id(id)
            .cursor_text()
            .w_full()
            .min_h(px(min_h_px))
            .px(px(10.0))
            .py(px(7.0))
            .rounded(px(8.0))
            .bg(rgb(bsky.bg_contrast_25))
            .border_1()
            .border_color(if focused {
                rgb(bsky.primary_500)
            } else {
                rgb(bsky.border_contrast_low)
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.state.focus_input(target);
                    cx.notify();
                }),
            )
            .child(render_input_display(text, preedit, placeholder, focused, &pal))
    };

    let counter_row = |label: &str, count: usize, max: usize| {
        let over = count > max;
        div()
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_size(bsky.fs(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(bsky.text_contrast_medium))
                    .child(label.to_string()),
            )
            .child(
                div()
                    .text_size(bsky.fs(11.0))
                    .font_weight(if over {
                        FontWeight::BOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(rgb(if over {
                        bsky.negative_500
                    } else {
                        bsky.text_contrast_low
                    }))
                    .child(format!("{count}/{max}")),
            )
    };

    let card = macos_modal_card("community-edit-profile-modal-card", pal)
        .w(px(pal.scaled_px(560.0).min(620.0)))
        .max_w_full()
        .h(px(680.0))
        .max_h_full()
        .bg(rgb(bsky.bg))
        .border_color(rgb(bsky.border_contrast_low))
        .flex()
        .flex_col()
        .overflow_hidden()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .flex_shrink_0()
                .px(px(16.0))
                .py(px(12.0))
                .border_b_1()
                .border_color(rgb(bsky.border_contrast_low))
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(bsky.fs(15.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(bsky.text))
                        .child(if is_bot {
                            tr_str(lang, "编辑 Bot 公民资料", "Edit Bot Citizen Profile")
                        } else {
                            tr_str(lang, "编辑个人资料", "Edit Profile")
                        }),
                )
                .child(
                    div()
                        .id("edit-profile-close")
                        .cursor_pointer()
                        .p(px(5.0))
                        .rounded_full()
                        .hover(move |s| s.bg(hover_bg))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.close_edit_profile_modal(cx);
                            }),
                        )
                        .child(tg_icon(IconName::Close, 14.0, bsky.text_contrast_medium)),
                ),
        )
        .child(
            div()
                .id("edit-profile-scroll")
                .flex_1()
                .min_h(px(0.0))
                .overflow_y_scroll()
                .p(px(14.0))
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(counter_row(
                    tr_str(lang, "昵称", "Display Name"),
                    dn_g,
                    BSKY_MAX_DISPLAY_NAME_G,
                ))
                .child(field_box(
                    "edit-prof-name",
                    &d.display_name,
                    tr_str(lang, "输入展示名称…", "Display name…"),
                    ActiveCommunityInput::ProfileEditDisplayName,
                    34.0,
                    cx,
                ))
                .child(counter_row(
                    tr_str(lang, "代词 (Pronouns)", "Pronouns"),
                    pr_g,
                    BSKY_MAX_PRONOUNS_G,
                ))
                .child(field_box(
                    "edit-prof-pronouns",
                    &d.pronouns,
                    tr_str(lang, "例如 they/them、she/her…", "e.g. they/them, she/her…"),
                    ActiveCommunityInput::ProfileEditPronouns,
                    32.0,
                    cx,
                ))
                .child(counter_row(
                    tr_str(lang, "个人简介", "Description / Bio"),
                    bio_g,
                    BSKY_MAX_BIO_G,
                ))
                .child(field_box(
                    "edit-prof-bio",
                    &d.bio,
                    tr_str(lang, "介绍一下你自己…", "Tell the community about yourself…"),
                    ActiveCommunityInput::ProfileEditBio,
                    60.0,
                    cx,
                ))
                .child(
                    div()
                        .text_size(bsky.fs(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(bsky.text_contrast_medium))
                        .child(tr_str(
                            lang,
                            "所在地（留空可清除）",
                            "Location (leave blank to clear)",
                        )),
                )
                .child(field_box(
                    "edit-prof-location",
                    &d.location,
                    "San Francisco / Shanghai",
                    ActiveCommunityInput::ProfileEditLocation,
                    32.0,
                    cx,
                ))
                .child(
                    div()
                        .text_size(bsky.fs(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(bsky.text_contrast_medium))
                        .child(tr_str(
                            lang,
                            "个人网站（留空可清除）",
                            "Website (leave blank to clear)",
                        )),
                )
                .child(field_box(
                    "edit-prof-website",
                    &d.website,
                    "https://example.com",
                    ActiveCommunityInput::ProfileEditWebsite,
                    32.0,
                    cx,
                ))
                .when(is_bot, |col| {
                    let preview_shape = d.avatar_shape.clone();
                    let preview_color = d.avatar_color.clone();
                    let aid = d.actor_id.clone();
                    col.child(
                        div()
                            .pt(px(8.0))
                            .border_t_1()
                            .border_color(rgb(bsky.border_contrast_low))
                            .flex()
                            .flex_col()
                            .gap(px(7.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(10.0))
                                    .child(render_grok_bot_avatar(
                                        GrokBotAvatarProps::new(
                                            &aid,
                                            &preview_shape,
                                            &preview_color,
                                            44.0,
                                        )
                                        .with_surface_bg(bsky.bg)
                                        .with_paused(true),
                                    ))
                                    .child(
                                        div()
                                            .text_size(bsky.fs(12.5))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(rgb(bsky.text))
                                            .child(tr_str(
                                                lang,
                                                "Bot 形象与自主参数",
                                                "Bot Avatar & Citizenship Settings",
                                            )),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .flex_wrap()
                                    .gap(px(5.0))
                                    .children(GROK_AVATAR_SHAPES.into_iter().map(|shape| {
                                        let active = d.avatar_shape == shape;
                                        div()
                                            .id(SharedString::from(format!("edit-prof-shape-{shape}")))
                                            .cursor_pointer()
                                            .px(px(7.5))
                                            .py(px(3.5))
                                            .rounded(px(6.0))
                                            .bg(if active {
                                                rgb(bsky.primary_500)
                                            } else {
                                                rgb(bsky.bg_contrast_50)
                                            })
                                            .text_size(bsky.fs(10.5))
                                            .text_color(rgb(if active { 0xFFFFFF } else { bsky.text }))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.state.edit_profile.avatar_shape =
                                                        shape.to_string();
                                                    cx.notify();
                                                }),
                                            )
                                            .child(shape)
                                    })),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .flex_wrap()
                                    .gap(px(6.0))
                                    .children(GROK_COLOR_PALETTE.iter().map(|spec| {
                                        let cid = spec.id;
                                        let active = d.avatar_color.eq_ignore_ascii_case(cid);
                                        div()
                                            .id(SharedString::from(format!("edit-prof-color-{cid}")))
                                            .cursor_pointer()
                                            .w(px(22.0))
                                            .h(px(22.0))
                                            .rounded_full()
                                            .bg(rgb(spec.swatch_rgb))
                                            .border_2()
                                            .border_color(if active {
                                                rgb(bsky.text)
                                            } else {
                                                rgb(bsky.border_contrast_low)
                                            })
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.state.edit_profile.avatar_color =
                                                        cid.to_string();
                                                    cx.notify();
                                                }),
                                            )
                                    })),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .flex_wrap()
                                    .gap(px(5.0))
                                    .children(modes.into_iter().map(|(m, lbl)| {
                                        let active = d.bot_autonomy_mode == m;
                                        div()
                                            .id(SharedString::from(format!("edit-prof-mode-{lbl}")))
                                            .cursor_pointer()
                                            .px(px(8.0))
                                            .py(px(4.0))
                                            .rounded_full()
                                            .bg(if active {
                                                rgb(bsky.primary_500)
                                            } else {
                                                rgb(bsky.bg_contrast_50)
                                            })
                                            .text_size(bsky.fs(11.0))
                                            .text_color(rgb(if active { 0xFFFFFF } else { bsky.text }))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.state.edit_profile.bot_autonomy_mode = m;
                                                    cx.notify();
                                                }),
                                            )
                                            .child(lbl)
                                    })),
                            )
                            .child(field_box(
                                "edit-prof-bot-badge",
                                &d.bot_badge,
                                tr_str(lang, "Bot 徽章标签 (如 AI BOT)", "Bot badge (e.g. AI BOT)"),
                                ActiveCommunityInput::ProfileEditBotBadge,
                                32.0,
                                cx,
                            ))
                            .child(field_box(
                                "edit-prof-bot-model",
                                &d.bot_model,
                                tr_str(
                                    lang,
                                    "底层模型 (如 fabushi-agent / claude-sonnet-4)",
                                    "Model (e.g. fabushi-agent / claude-sonnet-4)",
                                ),
                                ActiveCommunityInput::ProfileEditBotModel,
                                32.0,
                                cx,
                            ))
                            .child(field_box(
                                "edit-prof-bot-persona",
                                &d.bot_persona,
                                tr_str(lang, "Bot 人设与特长描述…", "Bot persona & expertise…"),
                                ActiveCommunityInput::ProfileEditBotPersona,
                                56.0,
                                cx,
                            )),
                    )
                }),
        )
        .child(
            div()
                .px(px(16.0))
                .py(px(11.0))
                .border_t_1()
                .border_color(rgb(bsky.border_contrast_low))
                .flex()
                .flex_col()
                .gap(px(7.0))
                .when_some(err, |col, msg| {
                    col.child(
                        div()
                            .px(px(9.0))
                            .py(px(6.0))
                            .rounded(px(7.0))
                            .bg(TdesktopThemePalette::rgba_with_alpha(bsky.negative_500, 0.12))
                            .text_size(bsky.fs(11.5))
                            .text_color(rgb(bsky.negative_500))
                            .child(msg),
                    )
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap(px(8.0))
                        .child(
                            macos_secondary_pill_btn(
                                "edit-profile-cancel",
                                tr_str(lang, "取消", "Cancel"),
                                pal,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.close_edit_profile_modal(cx);
                                }),
                            ),
                        )
                        .child(
                            macos_primary_pill_btn(
                                "edit-profile-save",
                                if submitting {
                                    tr_str(lang, "保存中…", "Saving…")
                                } else {
                                    tr_str(lang, "保存资料", "Save Profile")
                                },
                                pal,
                            )
                            .bg(rgb(bsky.primary_500))
                            .text_color(rgb(0xFFFFFF))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.submit_edit_profile(cx);
                                }),
                            ),
                        ),
                ),
        );

    div()
        .id("community-edit-profile-modal-backdrop")
        .absolute()
        .inset_0()
        .occlude()
        .bg(macos_modal_backdrop_rgba(pal))
        .p(px(16.0))
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                cx.stop_propagation();
                this.close_edit_profile_modal(cx);
            }),
        )
        .child(card)
        .into_any_element()
}

/// Renders the Bluesky `CantSubscribePrompt` modal when attempting to exceed the 20-labeler cap (`BSKY-F26`).
pub fn render_cant_subscribe_prompt_modal(
    ws: &CommunityWorkspace,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let bsky = ws.bsky_palette();
    let lang = ws.language_id.as_str();

    let card = macos_modal_card("community-cant-subscribe-modal-card", pal)
        .w(px(400.0))
        .max_w_full()
        .p(px(18.0))
        .bg(rgb(bsky.bg))
        .border_color(rgb(bsky.border_contrast_low))
        .flex()
        .flex_col()
        .gap(px(10.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(tg_icon(IconName::ShieldMod, 18.0, bsky.labeler_purple))
                .child(
                    div()
                        .text_size(bsky.fs(16.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(bsky.text))
                        .child(tr_str(lang, "无法订阅更多标签服务", "Can't subscribe")),
                ),
        )
        .child(
            div()
                .text_size(bsky.fs(13.1))
                .text_color(rgb(bsky.text_contrast_medium))
                .child(tr_str(
                    lang,
                    "你最多可同时订阅 20 个标签审核服务 (Labeler)。请先在审核设置中取消订阅其中一个后再试。",
                    "You can subscribe to a maximum of 20 labelers at once. Unsubscribe from an existing labeler in Moderation settings first.",
                )),
        )
        .child(
            div()
                .pt(px(4.0))
                .flex()
                .items_center()
                .justify_end()
                .gap(px(8.0))
                .child(
                    div()
                        .id("cant-sub-manage-btn")
                        .cursor_pointer()
                        .px(px(12.0))
                        .py(px(6.5))
                        .rounded_full()
                        .bg(rgb(bsky.bg_contrast_50))
                        .text_size(bsky.fs(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(bsky.text))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.close_cant_subscribe_prompt_modal(cx);
                                this.navigate_to(CommunityRoute::ModerationSettings, cx);
                            }),
                        )
                        .child(tr_str(lang, "管理标签服务", "Manage Labelers")),
                )
                .child(
                    div()
                        .id("cant-sub-close-btn")
                        .cursor_pointer()
                        .px(px(14.0))
                        .py(px(6.5))
                        .rounded_full()
                        .bg(rgb(bsky.primary_500))
                        .text_size(bsky.fs(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(0xFFFFFF))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.close_cant_subscribe_prompt_modal(cx);
                            }),
                        )
                        .child(tr_str(lang, "知道了", "OK")),
                ),
        );

    div()
        .id("community-cant-subscribe-backdrop")
        .absolute()
        .inset_0()
        .occlude()
        .bg(macos_modal_backdrop_rgba(pal))
        .p(px(16.0))
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                cx.stop_propagation();
                this.close_cant_subscribe_prompt_modal(cx);
            }),
        )
        .child(card)
        .into_any_element()
}

