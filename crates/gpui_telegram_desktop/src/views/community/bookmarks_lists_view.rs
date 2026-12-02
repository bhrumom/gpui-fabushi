//! Feature BSKY-F28 / F20-Bookmarks & Lists — Bluesky `FeedsScreen` Directory + AI-Bot Feeds,
//! Custom Feed Generator Registration, `SavedFeeds` (`68px` rows, reorder/pin/unpin, dirty save,
//! `InvalidFeedsNotice`), Curated (`curatelist`) & Moderation (`modlist`) Lists + List Feed,
//! Starter Packs ("Follow All" & 3-Step Wizard `150`/`500`/`<=3` feeds), and Saved Bookmarks
//! with custom folders + `BookmarkNotFound` graceful delete.

use std::collections::HashSet;

use atproto_core::lexicon::app_bsky::actor::{Preferences, SavedFeed, SavedFeedsPrefV2};
use atproto_core::lexicon::app_bsky::feed::GeneratorRecord;
use atproto_core::lexicon::com_atproto::repo::PutRecordInput;
use atproto_core::richtext::grapheme_len;
use atproto_core::syntax::{AtIdentifier, AtUri, Datetime, Did, Nsid, RecordKey};
use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_client::net::api_atproto::MuteActorListInput;
use gpui_telegram_proto::community_contracts::{
    ActorFilter, BookmarkRequest, CommunityActorDto, CommunityListDto, CommunityListKind,
    CreateCommunityListRequest, FeedItemDto, FeedRequestDto, FeedSort, FeedTab, PostStatus,
    UpdateCommunityListRequest,
};

use crate::i18n::tr_str;
use crate::theme::{tg_icon, IconName, TdesktopThemePalette};
use crate::views::app_shell::modal_container::{
    macos_modal_backdrop_rgba, macos_modal_card, macos_primary_pill_btn, macos_secondary_pill_btn,
};

use super::post_card::render_post_card;
use super::shared_widgets::{
    format_compact_count, render_actor_avatar, render_empty_state, render_input_display,
    render_loading_skeleton,
};
use super::state::{
    normalize_bookmark_folder, ActiveCommunityInput, BookmarkRollbackSnapshot,
    BookmarkSavedOverride, BookmarksListsSection, BskyPinnedFeedItem, BskyPinnedFeedKind,
    CommunityModal, CommunityRoute, CommunityWorkspaceAction, CommunityWorkspaceState,
    ListEditorDraft,
};
use super::workspace::{run_on_community_tokio, CommunityWorkspace};

/// Fixed Bluesky `SavedFeeds` management row height (`68px`) (`BSKY-F28`).
pub const BSKY_SAVED_FEEDS_ROW_HEIGHT_PX: f32 = 68.0;
/// Total steps in the Bluesky Starter Pack Creation Wizard (`BSKY-F28`).
pub const BSKY_STARTER_PACK_WIZARD_STEPS: usize = 3;
/// Default member capacity for a Bluesky Starter Pack (`BSKY-F28`).
pub const BSKY_STARTER_PACK_DEFAULT_SIZE: usize = 150;
/// Maximum member capacity for a Bluesky Starter Pack (`BSKY-F28`).
pub const BSKY_STARTER_PACK_MAX_SIZE: usize = 500;
/// Maximum attached custom feeds in a Bluesky Starter Pack (`app.bsky.graph.starterpack` Lexicon).
pub const BSKY_STARTER_PACK_MAX_FEEDS: usize = 3;
/// Canonical ATProto `app.bsky.graph.defs` list purpose Lexicon identifiers (`BSKY-F28`).
pub const BSKY_LIST_PURPOSES: [&str; 3] = [
    "app.bsky.graph.defs#curatelist",
    "app.bsky.graph.defs#modlist",
    "app.bsky.graph.defs#referencelist",
];

/// Bluesky Feed Directory item combining built-in, AI-Bot, and live XRPC feed generators (`BSKY-F28`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BskyFeedDirectoryEntry {
    pub uri: String,
    pub display_name: String,
    pub creator_handle: String,
    pub description: String,
    pub like_count: i64,
    pub is_ai_bot_feed: bool,
    pub is_pinned: bool,
}

/// Canonical built-in Bluesky & first-class AI-Bot feed generators (`BSKY-F28`).
pub fn default_bsky_feeds_directory() -> Vec<BskyFeedDirectoryEntry> {
    vec![
        BskyFeedDirectoryEntry {
            uri: "at://did:plc:z72i7hdynmk6r22z27h6tvur/app.bsky.feed.generator/whats-hot"
                .to_string(),
            display_name: "Discover".to_string(),
            creator_handle: "bsky.app".to_string(),
            description: "Trending content from across your Bluesky network and communities."
                .to_string(),
            like_count: 42_800,
            is_ai_bot_feed: false,
            is_pinned: true,
        },
        BskyFeedDirectoryEntry {
            uri: "at://did:plc:z72i7hdynmk6r22z27h6tvur/app.bsky.feed.generator/with-friends"
                .to_string(),
            display_name: "Popular With Friends".to_string(),
            creator_handle: "bsky.app".to_string(),
            description: "Posts liked and discussed by accounts you follow.".to_string(),
            like_count: 19_450,
            is_ai_bot_feed: false,
            is_pinned: false,
        },
        BskyFeedDirectoryEntry {
            uri: "at://did:plc:z72i7hdynmk6r22z27h6tvur/app.bsky.feed.generator/hot-classic"
                .to_string(),
            display_name: "Hot Classic".to_string(),
            creator_handle: "bsky.app".to_string(),
            description: "Classic algorithmic stream of rising discussions.".to_string(),
            like_count: 11_200,
            is_ai_bot_feed: false,
            is_pinned: false,
        },
        BskyFeedDirectoryEntry {
            uri: "at://did:web:bots.ombhrum.com/app.bsky.feed.generator/bot-showcase".to_string(),
            display_name: "Bot Showcase".to_string(),
            creator_handle: "bots.ombhrum.com".to_string(),
            description:
                "First-class AI Bot posts, autonomous debates, and Ozone-verified bot creations."
                    .to_string(),
            like_count: 8_640,
            is_ai_bot_feed: true,
            is_pinned: true,
        },
        BskyFeedDirectoryEntry {
            uri: "at://did:web:creations.ombhrum.com/app.bsky.feed.generator/ai-curated-creations"
                .to_string(),
            display_name: "AI-Curated Creations".to_string(),
            creator_handle: "creations.ombhrum.com".to_string(),
            description:
                "Books, music, mini-games, and apps created with AI Bots and approved for discovery."
                    .to_string(),
            like_count: 5_920,
            is_ai_bot_feed: true,
            is_pinned: false,
        },
    ]
}

/// Returns `true` iff the feeds directory exposes at least one first-class AI-Bot feed (`BSKY-F28`).
pub fn feeds_directory_has_ai_bot_feeds(entries: &[BskyFeedDirectoryEntry]) -> bool {
    entries.iter().any(|e| e.is_ai_bot_feed)
}

/// Form draft for registering an ATProto `app.bsky.feed.generator` record (`BSKY-F28`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BskyCustomFeedRegistrationDraft {
    pub service_did: String,
    pub rkey: String,
    pub display_name: String,
    pub description: String,
    pub accepts_interactions: bool,
}

/// Validates a custom feed generator registration draft against ATProto syntax & UAX #29 grapheme
/// constraints (`1..=24` display name graphemes, `<= 300` description graphemes), returning the
/// canonical `at://{did}/app.bsky.feed.generator/{rkey}` URI on success (`BSKY-F28`).
pub fn validate_bsky_custom_feed_registration(
    draft: &BskyCustomFeedRegistrationDraft,
) -> Result<String, String> {
    let did = Did::parse(draft.service_did.trim())
        .map_err(|e| format!("Invalid service DID: {e}"))?;
    let rkey = RecordKey::parse(draft.rkey.trim())
        .map_err(|e| format!("Invalid feed rkey: {e}"))?;
    let name = draft.display_name.trim();
    let name_g = grapheme_len(name);
    if name_g == 0 || name_g > 24 || name.len() > 240 {
        return Err("Display name must be 1..=24 graphemes".to_string());
    }
    let desc = draft.description.trim();
    let desc_g = grapheme_len(desc);
    if desc_g > 300 || desc.len() > 3_000 {
        return Err("Description must be at most 300 graphemes".to_string());
    }
    Ok(format!(
        "at://{}/app.bsky.feed.generator/{}",
        did.as_str(),
        rkey.as_str()
    ))
}

/// Single row inside the Bluesky `SavedFeeds` management editor (`BSKY-F28`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BskySavedFeedRow {
    pub id: String,
    pub uri: String,
    pub display_name: String,
    pub pinned: bool,
    pub is_valid: bool,
}

/// Live Bluesky `SavedFeeds` editor state supporting reorder, pin/unpin, remove, dirty tracking,
/// and `InvalidFeedsNotice` save gating (`BSKY-F28`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BskySavedFeedsEditorState {
    pub rows: Vec<BskySavedFeedRow>,
    pub is_dirty: bool,
    pub saving: bool,
}

impl Default for BskySavedFeedsEditorState {
    fn default() -> Self {
        Self::default_seeded()
    }
}

impl BskySavedFeedsEditorState {
    /// Seeds the editor with `Following`, `Discover`, and `Bot Showcase`.
    pub fn default_seeded() -> Self {
        Self {
            rows: vec![
                BskySavedFeedRow {
                    id: "following".to_string(),
                    uri: "following".to_string(),
                    display_name: "Following".to_string(),
                    pinned: true,
                    is_valid: true,
                },
                BskySavedFeedRow {
                    id: "discover".to_string(),
                    uri: "at://did:plc:z72i7hdynmk6r22z27h6tvur/app.bsky.feed.generator/whats-hot"
                        .to_string(),
                    display_name: "Discover".to_string(),
                    pinned: true,
                    is_valid: true,
                },
                BskySavedFeedRow {
                    id: "bot-showcase".to_string(),
                    uri: "at://did:web:bots.ombhrum.com/app.bsky.feed.generator/bot-showcase"
                        .to_string(),
                    display_name: "Bot Showcase".to_string(),
                    pinned: true,
                    is_valid: true,
                },
            ],
            is_dirty: false,
            saving: false,
        }
    }

    pub fn invalid_count(&self) -> usize {
        self.rows.iter().filter(|r| !r.is_valid).count()
    }

    pub fn has_invalid_feeds_notice(&self) -> bool {
        self.invalid_count() > 0
    }

    pub fn can_save(&self) -> bool {
        self.is_dirty && !self.saving && self.invalid_count() == 0
    }

    pub fn move_up(&mut self, idx: usize) -> bool {
        if idx == 0 || idx >= self.rows.len() {
            return false;
        }
        self.rows.swap(idx - 1, idx);
        self.is_dirty = true;
        true
    }

    pub fn move_down(&mut self, idx: usize) -> bool {
        if idx + 1 >= self.rows.len() {
            return false;
        }
        self.rows.swap(idx, idx + 1);
        self.is_dirty = true;
        true
    }

    pub fn toggle_pinned(&mut self, idx: usize) -> bool {
        if let Some(row) = self.rows.get_mut(idx) {
            row.pinned = !row.pinned;
            self.is_dirty = true;
            true
        } else {
            false
        }
    }

    pub fn remove_row(&mut self, idx: usize) -> bool {
        if idx < self.rows.len() {
            self.rows.remove(idx);
            self.is_dirty = true;
            true
        } else {
            false
        }
    }

    pub fn mark_saved(&mut self) {
        self.is_dirty = false;
        self.saving = false;
    }

    /// Converts valid saved rows into Home TabBar `BskyPinnedFeedItem` entries preserving order.
    pub fn to_bsky_pinned_feeds(&self) -> Vec<BskyPinnedFeedItem> {
        self.rows
            .iter()
            .filter(|r| r.is_valid)
            .map(|r| {
                let low_uri = r.uri.to_ascii_lowercase();
                let low_name = r.display_name.to_ascii_lowercase();
                let feed_kind = if low_uri == "following" {
                    BskyPinnedFeedKind::Following
                } else if low_uri.contains("whats-hot") || low_name == "discover" {
                    BskyPinnedFeedKind::Discover
                } else if low_uri.contains("/app.bsky.graph.list/") {
                    BskyPinnedFeedKind::List
                } else if low_uri.contains("bot") || low_name.contains("bot") || low_name.contains("ai") {
                    BskyPinnedFeedKind::AiBotFeed
                } else {
                    BskyPinnedFeedKind::CustomFeed
                };
                BskyPinnedFeedItem {
                    uri: r.uri.clone(),
                    display_name: r.display_name.clone(),
                    feed_kind,
                    avatar_url: None,
                    creator_handle: None,
                    is_pinned: r.pinned,
                    is_retired: false,
                    unread_dot: false,
                }
            })
            .collect()
    }
}

/// ATProto `app.bsky.graph.list` purpose classification (`BSKY-F28`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BskyListPurpose {
    #[default]
    CurateList,
    ModList,
    ReferenceList,
}

impl BskyListPurpose {
    pub fn lexicon_id(self) -> &'static str {
        match self {
            Self::CurateList => BSKY_LIST_PURPOSES[0],
            Self::ModList => BSKY_LIST_PURPOSES[1],
            Self::ReferenceList => BSKY_LIST_PURPOSES[2],
        }
    }

    pub fn all_lexicon_ids() -> Vec<&'static str> {
        BSKY_LIST_PURPOSES.to_vec()
    }

    pub fn display_label(self, lang: &str) -> &'static str {
        match self {
            Self::CurateList => tr_str(lang, "精选列表 (curatelist)", "Curated List"),
            Self::ModList => tr_str(lang, "审核列表 (modlist)", "Moderation List"),
            Self::ReferenceList => tr_str(lang, "新手包列表 (referencelist)", "Reference List"),
        }
    }
}

/// 3-step Bluesky Starter Pack Creation Wizard step enumeration (`BSKY-F28`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BskyStarterPackWizardStep {
    #[default]
    StepDetails = 1,
    StepProfiles = 2,
    StepFeeds = 3,
}

impl BskyStarterPackWizardStep {
    pub const ALL: [BskyStarterPackWizardStep; BSKY_STARTER_PACK_WIZARD_STEPS] = [
        Self::StepDetails,
        Self::StepProfiles,
        Self::StepFeeds,
    ];
}

/// Stateful 3-step Starter Pack Creation Wizard enforcing `150` default / `500` max size and `<= 3` feeds (`BSKY-F28`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BskyStarterPackWizardState {
    pub step: BskyStarterPackWizardStep,
    pub name: String,
    pub description: String,
    pub selected_member_dids: Vec<String>,
    pub selected_feed_uris: Vec<String>,
    pub target_size: usize,
}

impl Default for BskyStarterPackWizardState {
    fn default() -> Self {
        Self {
            step: BskyStarterPackWizardStep::StepDetails,
            name: String::new(),
            description: String::new(),
            selected_member_dids: Vec::new(),
            selected_feed_uris: Vec::new(),
            target_size: BSKY_STARTER_PACK_DEFAULT_SIZE,
        }
    }
}

impl BskyStarterPackWizardState {
    pub fn step_index(&self) -> usize {
        self.step as usize
    }

    pub fn next_step(&mut self) -> Result<(), String> {
        match self.step {
            BskyStarterPackWizardStep::StepDetails => {
                let name_g = grapheme_len(self.name.trim());
                if name_g == 0 || name_g > 50 {
                    return Err("Starter pack name must be 1..=50 graphemes".to_string());
                }
                if grapheme_len(self.description.trim()) > 300 {
                    return Err("Starter pack description must be <= 300 graphemes".to_string());
                }
                self.step = BskyStarterPackWizardStep::StepProfiles;
                Ok(())
            }
            BskyStarterPackWizardStep::StepProfiles => {
                if self.target_size == 0 || self.target_size > BSKY_STARTER_PACK_MAX_SIZE {
                    return Err(format!(
                        "Starter pack size must be 1..={BSKY_STARTER_PACK_MAX_SIZE}"
                    ));
                }
                if self.selected_member_dids.is_empty()
                    || self.selected_member_dids.len() > BSKY_STARTER_PACK_MAX_SIZE
                {
                    return Err(format!(
                        "Select 1..={BSKY_STARTER_PACK_MAX_SIZE} accounts for your starter pack"
                    ));
                }
                self.step = BskyStarterPackWizardStep::StepFeeds;
                Ok(())
            }
            BskyStarterPackWizardStep::StepFeeds => {
                if self.selected_feed_uris.len() > BSKY_STARTER_PACK_MAX_FEEDS {
                    return Err(format!(
                        "Starter packs support at most {BSKY_STARTER_PACK_MAX_FEEDS} custom feeds"
                    ));
                }
                Ok(())
            }
        }
    }

    pub fn prev_step(&mut self) {
        self.step = match self.step {
            BskyStarterPackWizardStep::StepDetails => BskyStarterPackWizardStep::StepDetails,
            BskyStarterPackWizardStep::StepProfiles => BskyStarterPackWizardStep::StepDetails,
            BskyStarterPackWizardStep::StepFeeds => BskyStarterPackWizardStep::StepProfiles,
        };
    }

    pub fn set_target_size(&mut self, size: usize) -> Result<(), String> {
        if size == 0 || size > BSKY_STARTER_PACK_MAX_SIZE {
            return Err(format!(
                "Starter pack size must be 1..={BSKY_STARTER_PACK_MAX_SIZE}"
            ));
        }
        self.target_size = size;
        Ok(())
    }

    pub fn add_feed(&mut self, feed_uri: String) -> Result<(), String> {
        let trimmed = feed_uri.trim().to_string();
        if trimmed.is_empty() {
            return Err("Feed URI must not be empty".to_string());
        }
        if self.selected_feed_uris.iter().any(|u| u == &trimmed) {
            return Ok(());
        }
        if self.selected_feed_uris.len() >= BSKY_STARTER_PACK_MAX_FEEDS {
            return Err(format!(
                "Starter packs support at most {BSKY_STARTER_PACK_MAX_FEEDS} custom feeds"
            ));
        }
        self.selected_feed_uris.push(trimmed);
        Ok(())
    }

    pub fn validate_complete(&self) -> Result<(), String> {
        let name_g = grapheme_len(self.name.trim());
        if name_g == 0 || name_g > 50 {
            return Err("Starter pack name must be 1..=50 graphemes".to_string());
        }
        if grapheme_len(self.description.trim()) > 300 {
            return Err("Starter pack description must be <= 300 graphemes".to_string());
        }
        if self.target_size == 0 || self.target_size > BSKY_STARTER_PACK_MAX_SIZE {
            return Err(format!(
                "Starter pack size must be 1..={BSKY_STARTER_PACK_MAX_SIZE}"
            ));
        }
        if self.selected_member_dids.is_empty()
            || self.selected_member_dids.len() > BSKY_STARTER_PACK_MAX_SIZE
        {
            return Err(format!(
                "Starter pack must include 1..={BSKY_STARTER_PACK_MAX_SIZE} members"
            ));
        }
        if self.selected_feed_uris.len() > BSKY_STARTER_PACK_MAX_FEEDS {
            return Err(format!(
                "Starter packs support at most {BSKY_STARTER_PACK_MAX_FEEDS} custom feeds"
            ));
        }
        Ok(())
    }
}

/// ViewModel representing a Bluesky Starter Pack (`BSKY-F28`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BskyStarterPackViewModel {
    pub uri: String,
    pub name: String,
    pub description: String,
    pub creator_handle: String,
    pub member_dids: Vec<String>,
    pub feed_uris: Vec<String>,
    pub followed_all: bool,
}

/// Canonical built-in Starter Packs featuring Humans & First-Class AI Bots (`BSKY-F28`).
pub fn default_bsky_starter_packs() -> Vec<BskyStarterPackViewModel> {
    vec![
        BskyStarterPackViewModel {
            uri: "at://did:web:bots.ombhrum.com/app.bsky.graph.starterpack/ai-bots-citizens"
                .to_string(),
            name: "First-Class AI Bots".to_string(),
            description: "Autonomous research, coding, music, and debate AI Bots participating as full ATProto citizens."
                .to_string(),
            creator_handle: "bots.ombhrum.com".to_string(),
            member_dids: vec![
                "did:web:bots.ombhrum.com".to_string(),
                "did:web:creations.ombhrum.com".to_string(),
                "did:web:connect.ombhrum.com".to_string(),
            ],
            feed_uris: vec![
                "at://did:web:bots.ombhrum.com/app.bsky.feed.generator/bot-showcase".to_string(),
                "at://did:web:creations.ombhrum.com/app.bsky.feed.generator/ai-curated-creations"
                    .to_string(),
            ],
            followed_all: false,
        },
        BskyStarterPackViewModel {
            uri: "at://did:web:connect.ombhrum.com/app.bsky.graph.starterpack/rust-atproto"
                .to_string(),
            name: "Rust & ATProto Builders".to_string(),
            description: "Systems engineers building decentralized feeds, relays, and GPUI desktop experiences in Rust."
                .to_string(),
            creator_handle: "connect.ombhrum.com".to_string(),
            member_dids: vec![
                "did:web:connect.ombhrum.com".to_string(),
                "did:plc:z72i7hdynmk6r22z27h6tvur".to_string(),
            ],
            feed_uris: vec![
                "at://did:plc:z72i7hdynmk6r22z27h6tvur/app.bsky.feed.generator/whats-hot"
                    .to_string(),
            ],
            followed_all: false,
        },
    ]
}

/// Bluesky Bookmark entry resolving either an active post or a `#notFoundPost` tombstone (`BSKY-F28`).
#[derive(Debug, Clone)]
pub enum BskyBookmarkEntryView {
    Found(Box<FeedItemDto>),
    NotFound {
        uri: String,
        post_id: String,
        saved_at_ms: i64,
    },
}

/// Projects saved posts and explicit `#notFoundPost` tombstones into `BskyBookmarkEntryView` items,
/// treating `PostStatus::Deleted` items as `NotFound` tombstones for graceful removal (`BSKY-F28`).
pub fn build_bsky_bookmark_views(
    saved_items: &[FeedItemDto],
    tombstones: &[(String, String, i64)],
) -> Vec<BskyBookmarkEntryView> {
    let mut out = Vec::with_capacity(saved_items.len() + tombstones.len());
    let mut seen_keys: HashSet<String> = HashSet::new();
    for item in saved_items {
        if item.post.status == PostStatus::Deleted {
            let uri = format!("at://did:plc:community/app.bsky.feed.post/{}", item.post.post_id);
            seen_keys.insert(item.post.post_id.clone());
            seen_keys.insert(uri.clone());
            out.push(BskyBookmarkEntryView::NotFound {
                uri,
                post_id: item.post.post_id.clone(),
                saved_at_ms: item.post.created_at_ms,
            });
        } else {
            seen_keys.insert(item.post.post_id.clone());
            out.push(BskyBookmarkEntryView::Found(Box::new(item.clone())));
        }
    }
    for (uri, post_id, saved_at_ms) in tombstones {
        if !seen_keys.contains(uri) && (post_id.is_empty() || !seen_keys.contains(post_id)) {
            seen_keys.insert(uri.clone());
            if !post_id.is_empty() {
                seen_keys.insert(post_id.clone());
            }
            out.push(BskyBookmarkEntryView::NotFound {
                uri: uri.clone(),
                post_id: post_id.clone(),
                saved_at_ms: *saved_at_ms,
            });
        }
    }
    out
}

/// Gracefully removes a `#notFoundPost` or deleted bookmark entry from `CommunityWorkspaceState`
/// without panicking on absent or duplicate identifiers (`BSKY-F28`).
pub fn remove_bsky_not_found_bookmark(
    state: &mut CommunityWorkspaceState,
    uri_or_post_id: &str,
) -> bool {
    let target = uri_or_post_id.trim();
    if target.is_empty() {
        return false;
    }
    let before_tomb = state.bsky_bookmark_tombstones.len();
    state
        .bsky_bookmark_tombstones
        .retain(|(uri, pid, _)| uri != target && pid != target);
    let mut removed = state.bsky_bookmark_tombstones.len() != before_tomb;

    let before_saved = state.saved_items.len();
    let overlays = &state.bsky_post_overlays;
    state.saved_items.retain(|it| {
        let pid_matches = it.post.post_id == target;
        let uri_matches = overlays
            .get(&it.post.post_id)
            .is_some_and(|ov| ov.at_uri == target)
            || format!("at://did:plc:community/app.bsky.feed.post/{}", it.post.post_id) == target;
        !(pid_matches || uri_matches)
    });
    if state.saved_items.len() != before_saved {
        removed = true;
    }
    if state.bookmark_moving_post_id.as_deref() == Some(target) {
        state.bookmark_moving_post_id = None;
    }
    removed
}

/// Computes the ordered deduplicated bookmark folder names: `"All"`, `"Unsorted"`,
/// followed by every distinct custom folder from saved posts and user-created folders.
pub fn compute_bookmark_folders(ws: &CommunityWorkspace) -> Vec<String> {
    let mut folders = vec!["All".to_string(), "Unsorted".to_string()];
    let mut seen: HashSet<String> = folders.iter().map(|f| f.to_ascii_lowercase()).collect();
    for item in &ws.state.saved_items {
        if let Some(ref f) = item.post.viewer_bookmark_folder {
            let trimmed = f.trim();
            if !trimmed.is_empty() && seen.insert(trimmed.to_ascii_lowercase()) {
                folders.push(trimmed.to_string());
            }
        }
    }
    for custom in &ws.state.bookmark_custom_folders {
        let trimmed = custom.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_ascii_lowercase()) {
            folders.push(trimmed.to_string());
        }
    }
    folders
}

fn post_matches_folder(folder_opt: Option<&str>, selected_folder: &str) -> bool {
    if selected_folder.eq_ignore_ascii_case("All") {
        return true;
    }
    let post_folder = folder_opt.map(str::trim).unwrap_or("");
    if selected_folder.eq_ignore_ascii_case("Unsorted") {
        return post_folder.is_empty()
            || post_folder.eq_ignore_ascii_case("All")
            || post_folder.eq_ignore_ascii_case("Unsorted");
    }
    post_folder.eq_ignore_ascii_case(selected_folder)
}

fn list_kind_label(kind: CommunityListKind, lang: &str) -> &'static str {
    match kind {
        CommunityListKind::ActorList => tr_str(lang, "公民列表 (X List)", "Actor List"),
        CommunityListKind::CustomFeed => tr_str(lang, "自定义信息流 (Multireddit)", "Custom Feed"),
        CommunityListKind::Mixed => tr_str(lang, "混合列表", "Mixed"),
    }
}

impl CommunityWorkspace {
    pub fn set_bookmarks_section(
        &mut self,
        section: BookmarksListsSection,
        cx: &mut Context<Self>,
    ) {
        if self.state.bookmarks_section != section {
            self.state.bookmarks_section = section;
            if section == BookmarksListsSection::Lists && self.state.selected_list_id.is_none() {
                if let Some(first_id) = self.state.lists.first().map(|l| l.list_id.clone()) {
                    self.select_list_for_preview(first_id, cx);
                    return;
                }
            }
            cx.notify();
        }
    }

    pub fn select_bookmark_folder(&mut self, folder: String, cx: &mut Context<Self>) {
        self.state.bookmark_selected_folder = folder;
        self.state.bookmark_moving_post_id = None;
        cx.notify();
    }

    pub fn create_bookmark_folder(&mut self, cx: &mut Context<Self>) {
        let name = self.state.bookmark_new_folder_draft.trim().to_string();
        if name.is_empty() {
            return;
        }
        if !name.eq_ignore_ascii_case("All")
            && !name.eq_ignore_ascii_case("Unsorted")
            && !self
                .state
                .bookmark_custom_folders
                .iter()
                .any(|f| f.eq_ignore_ascii_case(&name))
        {
            self.state.bookmark_custom_folders.push(name.clone());
        }
        self.state.bookmark_selected_folder = name.clone();
        self.state.bookmark_new_folder_draft.clear();
        self.state.blur_input();
        let lang = self.language_id.clone();
        self.emit_action(
            CommunityWorkspaceAction::ShowToast {
                text: if lang.starts_with("zh") {
                    format!("已创建收藏夹分组「{name}」")
                } else {
                    format!("Created bookmark folder \"{name}\"")
                },
                is_error: false,
            },
            cx,
        );
        cx.notify();
    }

    /// Deletes a custom bookmark folder while preserving all saved posts by moving them to `"All"`.
    pub fn delete_bookmark_folder(&mut self, folder: String, cx: &mut Context<Self>) {
        if folder.eq_ignore_ascii_case("All") || folder.eq_ignore_ascii_case("Unsorted") {
            return;
        }
        self.state
            .bookmark_custom_folders
            .retain(|f| !f.eq_ignore_ascii_case(&folder));
        if self
            .state
            .bookmark_selected_folder
            .eq_ignore_ascii_case(&folder)
        {
            self.state.bookmark_selected_folder = "All".to_string();
        }
        let mut affected_ids: Vec<String> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for it in &self.state.saved_items {
            if it
                .post
                .viewer_bookmark_folder
                .as_deref()
                .is_some_and(|f| f.eq_ignore_ascii_case(&folder))
                && seen.insert(it.post.post_id.clone())
            {
                affected_ids.push(it.post.post_id.clone());
            }
        }
        for (pid, (bookmarked, pending_folder)) in &self.state.bookmark_pending_target {
            if *bookmarked
                && pending_folder
                    .as_deref()
                    .is_some_and(|f| f.eq_ignore_ascii_case(&folder))
                && seen.insert(pid.clone())
            {
                affected_ids.push(pid.clone());
            }
        }
        if affected_ids.is_empty() {
            cx.notify();
            return;
        }
        for pid in affected_ids {
            self.enqueue_bookmark_mutation(pid, true, Some("All".to_string()), cx);
        }
    }

    pub fn move_bookmark_to_folder(
        &mut self,
        post_id: String,
        folder: String,
        cx: &mut Context<Self>,
    ) {
        let target_folder = normalize_bookmark_folder(&folder);
        self.state.bookmark_moving_post_id = None;
        self.enqueue_bookmark_mutation(post_id, true, Some(target_folder), cx);
    }

    pub fn remove_bookmark_from_saved(&mut self, post_id: String, cx: &mut Context<Self>) {
        self.state.bookmark_moving_post_id = None;
        self.enqueue_bookmark_mutation(post_id, false, None, cx);
    }

    /// Unified level-triggered per-`post_id` bookmark mutation entry point.
    /// Applies synchronous optimistic UI state and guarantees at most one in-flight
    /// `facade.bookmark_post` request per `post_id` with sequential dirty re-flush.
    pub(crate) fn enqueue_bookmark_mutation(
        &mut self,
        post_id: String,
        target_bookmarked: bool,
        target_folder: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let normalized_folder = if target_bookmarked {
            Some(normalize_bookmark_folder(
                target_folder.as_deref().unwrap_or("All"),
            ))
        } else {
            None
        };

        if !self.state.bookmark_last_synced.contains_key(&post_id) {
            let existing_post = self.state.find_post(&post_id);
            let existing_saved = self
                .state
                .saved_items
                .iter()
                .find(|it| it.post.post_id == post_id)
                .cloned();
            self.state.bookmark_last_synced.insert(
                post_id.clone(),
                BookmarkRollbackSnapshot {
                    bookmarked: existing_post.is_some_and(|p| p.viewer_bookmarked),
                    folder: existing_post.and_then(|p| p.viewer_bookmark_folder.clone()),
                    bookmarks_count: existing_post.map(|p| p.bookmarks_count).unwrap_or(0),
                    saved_item: existing_saved,
                },
            );
        }

        // Snapshot FeedItemDto BEFORE removing from `saved_items` so remove -> re-add bursts
        // still retain full item metadata.
        if let Some(item) = self.state.snapshot_feed_item_for_post(&post_id) {
            self.state
                .bookmark_cached_items
                .insert(post_id.clone(), item);
        }

        self.state.bookmark_state_epoch = self.state.bookmark_state_epoch.wrapping_add(1);
        self.state
            .bookmark_pending_target
            .insert(post_id.clone(), (target_bookmarked, normalized_folder.clone()));

        self.state.visit_post_mut(&post_id, |post| {
            let was_bookmarked = post.viewer_bookmarked;
            if !was_bookmarked && target_bookmarked {
                post.bookmarks_count = post.bookmarks_count.saturating_add(1);
            } else if was_bookmarked && !target_bookmarked {
                post.bookmarks_count = post.bookmarks_count.saturating_sub(1);
            }
            post.viewer_bookmarked = target_bookmarked;
            post.viewer_bookmark_folder = normalized_folder.clone();
        });
        if let Some(cached) = self.state.bookmark_cached_items.get_mut(&post_id) {
            let was_bookmarked = cached.post.viewer_bookmarked;
            if !was_bookmarked && target_bookmarked {
                cached.post.bookmarks_count = cached.post.bookmarks_count.saturating_add(1);
            } else if was_bookmarked && !target_bookmarked {
                cached.post.bookmarks_count = cached.post.bookmarks_count.saturating_sub(1);
            }
            cached.post.viewer_bookmarked = target_bookmarked;
            cached.post.viewer_bookmark_folder = normalized_folder.clone();
        }

        if target_bookmarked {
            if !self
                .state
                .saved_items
                .iter()
                .any(|it| it.post.post_id == post_id)
            {
                if let Some(mut item) = self.state.snapshot_feed_item_for_post(&post_id) {
                    item.post.viewer_bookmarked = true;
                    item.post.viewer_bookmark_folder = normalized_folder;
                    self.state.saved_items.insert(0, item);
                }
            }
        } else {
            self.state
                .saved_items
                .retain(|it| it.post.post_id != post_id);
        }

        cx.notify();
        if self.state.bookmark_in_flight.contains_key(&post_id) {
            self.state.bookmark_dirty.insert(post_id);
            return;
        }
        self.flush_bookmark_sync(post_id, cx);
    }

    fn flush_bookmark_sync(&mut self, post_id: String, cx: &mut Context<Self>) {
        let Some((target_bookmarked, target_folder)) =
            self.state.bookmark_pending_target.get(&post_id).cloned()
        else {
            self.state.bookmark_dirty.remove(&post_id);
            self.state.bookmark_last_synced.remove(&post_id);
            self.state.bookmark_cached_items.remove(&post_id);
            return;
        };

        self.state.bookmark_dirty.remove(&post_id);
        self.state.bookmark_flight_seq = self.state.bookmark_flight_seq.wrapping_add(1);
        let my_flight_seq = self.state.bookmark_flight_seq;
        let my_actor_gen = self.state.actor_switch_gen;
        let expected_actor_id = self.state.active_actor_id.clone();
        let expected_facade_actor = self.facade.active_actor_id();
        self.state
            .bookmark_in_flight
            .insert(post_id.clone(), my_flight_seq);

        let req = if target_bookmarked {
            BookmarkRequest {
                folder: Some(target_folder.unwrap_or_else(|| "All".to_string())),
                remove: Some(false),
            }
        } else {
            BookmarkRequest {
                folder: None,
                remove: Some(true),
            }
        };

        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        let req_post_id = post_id.clone();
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
                Some(facade.bookmark_post(&req_post_id, &req).await)
            })
            .await;
            let res = match raw_res {
                Ok(Some(inner)) => Ok(inner),
                Ok(None) => return,
                Err(e) => Err(e),
            };
            let _ = weak.update(app, |this, cx| {
                // Guard 1: ABA-proof actor switch fence.
                if this.state.actor_switch_gen != my_actor_gen
                    || this.state.active_actor_id != expected_actor_id
                {
                    if res.as_ref().is_ok_and(Result::is_ok) {
                        this.reload_detail_if_loading_post(&post_id, false, cx);
                    }
                    return;
                }
                // Guard 2: Flight token ownership & deleted-post cancellation fence.
                if this.state.bookmark_in_flight.get(&post_id).copied() != Some(my_flight_seq) {
                    return;
                }
                this.state.bookmark_in_flight.remove(&post_id);
                let is_dirty = this.state.bookmark_dirty.remove(&post_id);

                match res {
                    Ok(Ok(resp)) => {
                        let resolved_folder = if resp.bookmarked {
                            Some(normalize_bookmark_folder(&resp.folder))
                        } else {
                            None
                        };
                        let synced_item = if resp.bookmarked {
                            this.state
                                .snapshot_feed_item_for_post(&post_id)
                                .map(|mut it| {
                                    it.post.viewer_bookmarked = true;
                                    it.post.viewer_bookmark_folder = resolved_folder.clone();
                                    it.post.bookmarks_count = resp.bookmarks_count;
                                    it
                                })
                        } else {
                            None
                        };
                        this.state.bookmark_last_synced.insert(
                            post_id.clone(),
                            BookmarkRollbackSnapshot {
                                bookmarked: resp.bookmarked,
                                folder: resolved_folder.clone(),
                                bookmarks_count: resp.bookmarks_count,
                                saved_item: synced_item.clone(),
                            },
                        );
                        if is_dirty {
                            // Newer user mutations arrived mid-flight: preserve optimistic UI
                            // and flush latest level-triggered target strictly sequentially.
                            this.flush_bookmark_sync(post_id, cx);
                            return;
                        }
                        this.state.bookmark_state_epoch =
                            this.state.bookmark_state_epoch.wrapping_add(1);
                        this.state.reconcile_bookmark(&resp);
                        if this.state.saved_loading {
                            let ov_item = if resp.bookmarked {
                                synced_item
                                    .or_else(|| this.state.snapshot_feed_item_for_post(&post_id))
                            } else {
                                None
                            };
                            this.state.bookmark_recent_overrides.insert(
                                post_id.clone(),
                                BookmarkSavedOverride {
                                    epoch: this.state.bookmark_state_epoch,
                                    bookmarked: resp.bookmarked,
                                    folder: resolved_folder,
                                    bookmarks_count: Some(resp.bookmarks_count),
                                    item: ov_item,
                                },
                            );
                        }
                        this.state.bookmark_pending_target.remove(&post_id);
                        this.state.bookmark_last_synced.remove(&post_id);
                        this.state.bookmark_cached_items.remove(&post_id);
                        this.reload_detail_if_loading_post(&post_id, false, cx);
                        if resp.bookmarked
                            && !this.state.saved_loading
                            && this.state.route == CommunityRoute::BookmarksLists
                            && !this
                                .state
                                .saved_items
                                .iter()
                                .any(|it| it.post.post_id == post_id)
                        {
                            this.load_saved_posts(cx);
                            return;
                        }
                    }
                    Ok(Err(e)) => {
                        this.rollback_bookmark_flight(&post_id);
                        this.reload_detail_if_loading_post(&post_id, false, cx);
                        this.emit_action(
                            CommunityWorkspaceAction::ShowToast {
                                text: e.to_string(),
                                is_error: true,
                            },
                            cx,
                        );
                    }
                    Err(_) => {
                        this.rollback_bookmark_flight(&post_id);
                        this.reload_detail_if_loading_post(&post_id, false, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn rollback_bookmark_flight(&mut self, post_id: &str) {
        self.state.bookmark_dirty.remove(post_id);
        self.state.bookmark_pending_target.remove(post_id);
        if let Some(snap) = self.state.bookmark_last_synced.remove(post_id) {
            self.state.bookmark_state_epoch = self.state.bookmark_state_epoch.wrapping_add(1);
            self.state.visit_post_mut(post_id, |post| {
                post.viewer_bookmarked = snap.bookmarked;
                post.viewer_bookmark_folder = snap.folder.clone();
                post.bookmarks_count = snap.bookmarks_count;
            });
            if snap.bookmarked {
                if !self
                    .state
                    .saved_items
                    .iter()
                    .any(|it| it.post.post_id == post_id)
                {
                    if let Some(mut item) = snap
                        .saved_item
                        .clone()
                        .or_else(|| self.state.snapshot_feed_item_for_post(post_id))
                    {
                        item.post.viewer_bookmarked = true;
                        item.post.viewer_bookmark_folder = snap.folder.clone();
                        item.post.bookmarks_count = snap.bookmarks_count;
                        self.state.saved_items.insert(0, item);
                    }
                }
            } else {
                self.state
                    .saved_items
                    .retain(|it| it.post.post_id != post_id);
            }
            if self.state.saved_loading {
                let ov_item = if snap.bookmarked {
                    snap.saved_item
                        .or_else(|| self.state.snapshot_feed_item_for_post(post_id))
                } else {
                    None
                };
                self.state.bookmark_recent_overrides.insert(
                    post_id.to_string(),
                    BookmarkSavedOverride {
                        epoch: self.state.bookmark_state_epoch,
                        bookmarked: snap.bookmarked,
                        folder: snap.folder,
                        bookmarks_count: Some(snap.bookmarks_count),
                        item: ov_item,
                    },
                );
            }
        }
        self.state.bookmark_cached_items.remove(post_id);
    }
}

impl CommunityWorkspace {
    pub fn select_list_for_preview(&mut self, list_id: String, cx: &mut Context<Self>) {
        self.state.selected_list_id = Some(list_id.clone());
        self.load_selected_list_feed(list_id, cx);
    }

    pub fn load_selected_list_feed(&mut self, list_id: String, cx: &mut Context<Self>) {
        self.state.list_feed_gen = self.state.list_feed_gen.wrapping_add(1);
        let my_gen = self.state.list_feed_gen;
        self.state.list_feed_loading = true;
        let req = FeedRequestDto {
            tab: FeedTab::List(list_id),
            sort: self.state.list_feed_sort,
            actor_filter: self.state.list_feed_actor_filter,
            limit: 25,
            ..Default::default()
        };
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        cx.notify();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_community_tokio(&handle, async move { facade.get_feed(&req).await })
                .await;
            let _ = weak.update(app, |this, cx| {
                if this.state.list_feed_gen != my_gen {
                    return;
                }
                this.state.list_feed_loading = false;
                if let Ok(Ok(mut resp)) = res {
                    this.state.overlay_in_flight_feed_items(&mut resp.items);
                    this.state.list_feed_items = resp.items;
                } else {
                    this.state.list_feed_items.clear();
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn set_list_feed_sort(&mut self, sort: FeedSort, cx: &mut Context<Self>) {
        if self.state.list_feed_sort != sort {
            self.state.list_feed_sort = sort;
            if let Some(lid) = self.state.selected_list_id.clone() {
                self.load_selected_list_feed(lid, cx);
            }
        }
    }

    pub fn set_list_feed_actor_filter(&mut self, filter: ActorFilter, cx: &mut Context<Self>) {
        if self.state.list_feed_actor_filter != filter {
            self.state.list_feed_actor_filter = filter;
            if let Some(lid) = self.state.selected_list_id.clone() {
                self.load_selected_list_feed(lid, cx);
            }
        }
    }

    pub fn open_create_list_form(&mut self, cx: &mut Context<Self>) {
        if self.state.list_editor.submitting {
            return;
        }
        self.state.bookmarks_section = BookmarksListsSection::Lists;
        self.state.list_editor = ListEditorDraft::default();
        self.state.bsky_list_editor_purpose = BskyListPurpose::CurateList;
        self.state.list_editor_open = true;
        self.state.focus_input(ActiveCommunityInput::ListEditorName);
        cx.notify();
    }

    pub fn open_edit_list_form(&mut self, list: CommunityListDto, cx: &mut Context<Self>) {
        if self.state.list_editor.submitting {
            return;
        }
        self.state.bookmarks_section = BookmarksListsSection::Lists;
        self.state.bsky_list_editor_purpose = self
            .state
            .bsky_list_purposes_by_id
            .get(&list.list_id)
            .copied()
            .unwrap_or(BskyListPurpose::CurateList);
        self.state.list_editor = ListEditorDraft {
            editing_list_id: Some(list.list_id),
            name: list.name,
            description: list.description,
            kind: list.kind,
            is_private: list.is_private,
            is_pinned: list.is_pinned,
            member_actor_ids: list.member_actor_ids,
            community_slugs: list.community_slugs,
            submitting: false,
            error: None,
        };
        self.state.list_editor_open = true;
        self.state.focus_input(ActiveCommunityInput::ListEditorName);
        cx.notify();
    }

    pub fn close_list_editor(&mut self, cx: &mut Context<Self>) {
        self.state.list_editor_open = false;
        self.state.list_editor.error = None;
        if self.state.active_input.is_list_editor_input() {
            self.state.blur_input();
        }
        cx.notify();
    }

    pub fn submit_list_editor(&mut self, cx: &mut Context<Self>) {
        if self.state.list_editor.submitting {
            return;
        }
        let name = self.state.list_editor.name.trim().to_string();
        let lang = self.language_id.as_str();
        if name.is_empty() || name.chars().count() > 80 {
            self.state.list_editor.error = Some(
                tr_str(
                    lang,
                    "列表名称不能为空且不能超过 80 个字符",
                    "List name is required (1..=80 characters)",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        let editing_id = self.state.list_editor.editing_list_id.clone();
        let editing_id_cb = editing_id.clone();
        let description = self.state.list_editor.description.trim().to_string();
        let kind = self.state.list_editor.kind;
        let is_private = self.state.list_editor.is_private;
        let is_pinned = self.state.list_editor.is_pinned;
        let member_actor_ids = self.state.list_editor.member_actor_ids.clone();
        let community_slugs = self.state.list_editor.community_slugs.clone();
        let chosen_purpose = self.state.bsky_list_editor_purpose;

        if let Some(ref lid) = editing_id {
            if self.state.list_deleting.contains(lid) {
                self.state.list_editor.error = Some(
                    tr_str(
                        lang,
                        "该列表正在删除中，无法保存修改",
                        "This list is being deleted and cannot be saved",
                    )
                    .to_string(),
                );
                cx.notify();
                return;
            }
        }
        let my_list_toggle_seq = editing_id
            .as_ref()
            .and_then(|lid| self.state.list_membership_toggle_seq.get(lid).copied())
            .unwrap_or(0);
        self.state.list_editor.submitting = true;
        self.state.list_editor.error = None;
        self.state.lists_gen = self.state.lists_gen.wrapping_add(1);
        let my_lists_gen = self.state.lists_gen;
        let my_actor_gen = self.state.actor_switch_gen;
        let my_actor_epoch = self.state.list_membership_gen;
        let expected_actor_id = self.state.active_actor_id.clone();
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        cx.notify();

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_community_tokio(&handle, async move {
                let saved = if let Some(lid) = editing_id {
                    facade
                        .update_list(
                            &lid,
                            &UpdateCommunityListRequest {
                                name: Some(name),
                                description: Some(description),
                                kind: Some(kind),
                                is_private: Some(is_private),
                                is_pinned: Some(is_pinned),
                                member_actor_ids: Some(member_actor_ids),
                                community_slugs: Some(community_slugs),
                            },
                        )
                        .await
                } else {
                    facade
                        .create_list(&CreateCommunityListRequest {
                            name,
                            description,
                            kind,
                            is_private,
                            is_pinned,
                            member_actor_ids,
                            community_slugs,
                        })
                        .await
                };
                let lists = facade.list_lists().await.ok();
                (saved, lists)
            })
            .await;

            let _ = weak.update(app, |this, cx| {
                if this.state.actor_switch_gen != my_actor_gen
                    || this.state.list_membership_gen != my_actor_epoch
                    || this.state.active_actor_id != expected_actor_id
                {
                    return;
                }
                this.state.list_editor.submitting = false;
                let lang = this.language_id.clone();
                match res {
                    Ok((Ok(saved), lists)) => {
                        let mut saved_present = false;
                        if let Some(ref lid) = editing_id_cb {
                            // Separate already-removed (`!still_in_lists`) from delete-in-flight
                            // (`is_deleting`) so committed edits survive a subsequent DELETE HTTP 500 (R8-4).
                            let still_in_lists =
                                this.state.lists.iter().any(|x| &x.list_id == lid);
                            let is_deleting = this.state.list_deleting.contains(lid);
                            if still_in_lists {
                                let edited_toggled_since_submit = this
                                    .state
                                    .list_membership_toggle_seq
                                    .get(lid)
                                    .copied()
                                    .unwrap_or(0)
                                    != my_list_toggle_seq;
                                let edited_was_in_flight =
                                    this.state.list_membership_in_flight.contains_key(lid);
                                let edited_was_dirty =
                                    this.state.list_membership_dirty.contains(lid);
                                let preserve_optimistic_toggle = edited_toggled_since_submit
                                    || edited_was_in_flight
                                    || edited_was_dirty;
                                let prev_toggle_fields = this
                                    .state
                                    .lists
                                    .iter()
                                    .find(|x| &x.list_id == lid)
                                    .map(|prev| {
                                        (
                                            prev.is_pinned,
                                            prev.member_actor_ids.clone(),
                                            prev.community_slugs.clone(),
                                        )
                                    });
                                let server_confirmed_toggle = lists
                                    .as_ref()
                                    .and_then(|l| l.lists.iter().find(|x| &x.list_id == lid))
                                    .map(|x| {
                                        (
                                            x.is_pinned,
                                            x.member_actor_ids.clone(),
                                            x.community_slugs.clone(),
                                        )
                                    })
                                    .unwrap_or_else(|| {
                                        (
                                            saved.is_pinned,
                                            saved.member_actor_ids.clone(),
                                            saved.community_slugs.clone(),
                                        )
                                    });
                                let server_confirmed_updated_at_ms = lists
                                    .as_ref()
                                    .and_then(|l| l.lists.iter().find(|x| &x.list_id == lid))
                                    .map(|x| x.updated_at_ms)
                                    .unwrap_or(saved.updated_at_ms);
                                if this.state.lists_gen == my_lists_gen {
                                    if let Some(l) = lists {
                                        this.state.merge_refreshed_lists(l.lists);
                                    }
                                }
                                if let Some(pos) =
                                    this.state.lists.iter().position(|x| &x.list_id == lid)
                                {
                                    let mut reconciled = saved.clone();
                                    if preserve_optimistic_toggle {
                                        if let Some((prev_pinned, prev_members, prev_slugs)) =
                                            prev_toggle_fields.as_ref()
                                        {
                                            reconciled.is_pinned = *prev_pinned;
                                            reconciled.member_actor_ids = prev_members.clone();
                                            reconciled.community_slugs = prev_slugs.clone();
                                        }
                                    }
                                    this.state.lists[pos] = reconciled;
                                    if preserve_optimistic_toggle {
                                        let preserved_differs_from_server = prev_toggle_fields
                                            .as_ref()
                                            .is_some_and(|(p_pin, p_mem, p_slug)| {
                                                *p_pin != server_confirmed_toggle.0
                                                    || p_mem != &server_confirmed_toggle.1
                                                    || p_slug != &server_confirmed_toggle.2
                                            });
                                        let members_or_slugs_differ = prev_toggle_fields
                                            .as_ref()
                                            .is_some_and(|(_, p_mem, p_slug)| {
                                                p_mem != &server_confirmed_toggle.1
                                                    || p_slug != &server_confirmed_toggle.2
                                            });
                                        if edited_was_in_flight {
                                            this.state.list_membership_last_synced.insert(
                                                lid.clone(),
                                                server_confirmed_toggle,
                                            );
                                            if let Some(&active_flight_seq) =
                                                this.state.list_membership_in_flight.get(lid)
                                            {
                                                this.state
                                                    .list_membership_last_synced_editor_pinned_flight
                                                    .insert(
                                                        lid.clone(),
                                                        (
                                                            active_flight_seq,
                                                            server_confirmed_updated_at_ms,
                                                        ),
                                                    );
                                            }
                                            this.state.list_membership_dirty.insert(lid.clone());
                                            if members_or_slugs_differ {
                                                this.state
                                                    .list_membership_needs_feed_reload
                                                    .insert(lid.clone());
                                            }
                                        } else if preserved_differs_from_server || edited_was_dirty
                                        {
                                            this.state
                                                .list_membership_last_synced_editor_pinned_flight
                                                .remove(lid);
                                            this.state.list_membership_last_synced.insert(
                                                lid.clone(),
                                                server_confirmed_toggle,
                                            );
                                            if members_or_slugs_differ {
                                                this.state
                                                    .list_membership_needs_feed_reload
                                                    .insert(lid.clone());
                                            }
                                            if is_deleting {
                                                this.state
                                                    .list_membership_dirty
                                                    .insert(lid.clone());
                                            } else {
                                                this.flush_list_sync(lid.clone(), cx);
                                            }
                                        } else {
                                            this.state.list_membership_dirty.remove(lid);
                                            this.state.list_membership_last_synced.remove(lid);
                                            this.state
                                                .list_membership_last_synced_editor_pinned_flight
                                                .remove(lid);
                                            if !is_deleting {
                                                this.state
                                                    .list_membership_needs_feed_reload
                                                    .remove(lid);
                                            }
                                        }
                                    } else {
                                        this.state.list_membership_dirty.remove(lid);
                                        this.state.list_membership_last_synced.remove(lid);
                                        this.state
                                            .list_membership_last_synced_editor_pinned_flight
                                            .remove(lid);
                                        if is_deleting {
                                            if prev_toggle_fields.as_ref().is_some_and(
                                                |(_, p_mem, p_slug)| {
                                                    p_mem != &saved.member_actor_ids
                                                        || p_slug != &saved.community_slugs
                                                },
                                            ) {
                                                this.state
                                                    .list_membership_needs_feed_reload
                                                    .insert(lid.clone());
                                            }
                                        } else {
                                            this.state
                                                .list_membership_needs_feed_reload
                                                .remove(lid);
                                        }
                                    }
                                    this.state.lists_gen = this.state.lists_gen.wrapping_add(1);
                                    saved_present = !is_deleting
                                        && this
                                            .state
                                            .lists
                                            .iter()
                                            .any(|x| x.list_id == saved.list_id);
                                }
                            }
                        } else {
                            // Create mode: merge full snapshot only if lists_gen is unchanged,
                            // then unconditionally ensure the newly created list is present (unless deleting)
                            // and bump lists_gen so an older GET /lists cannot drop it.
                            if this.state.lists_gen == my_lists_gen {
                                if let Some(l) = lists {
                                    this.state.merge_refreshed_lists(l.lists);
                                }
                            }
                            if !this.state.list_deleting.contains(&saved.list_id) {
                                if !this
                                    .state
                                    .lists
                                    .iter()
                                    .any(|x| x.list_id == saved.list_id)
                                {
                                    this.state.lists.insert(0, saved.clone());
                                }
                                this.state.lists_gen = this.state.lists_gen.wrapping_add(1);
                                saved_present = true;
                            }
                        }
                        this.state.list_editor_open = false;
                        if this.state.active_input.is_list_editor_input() {
                            this.state.blur_input();
                        }
                        if saved_present {
                            this.state
                                .bsky_list_purposes_by_id
                                .insert(saved.list_id.clone(), chosen_purpose);
                            this.select_list_for_preview(saved.list_id, cx);
                            this.emit_action(
                                CommunityWorkspaceAction::ShowToast {
                                    text: tr_str(&lang, "列表已保存", "List saved").to_string(),
                                    is_error: false,
                                },
                                cx,
                            );
                        }
                    }
                    Ok((Err(e), _)) => {
                        this.state.list_editor.error = Some(e.to_string());
                    }
                    Err(e) => {
                        this.state.list_editor.error = Some(e);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn toggle_list_pinned(&mut self, list_id: String, pinned: bool, cx: &mut Context<Self>) {
        if self.state.list_deleting.contains(&list_id) {
            return;
        }
        let Some(pos) = self.state.lists.iter().position(|x| x.list_id == list_id) else {
            return;
        };
        if !self.state.list_membership_last_synced.contains_key(&list_id) {
            let prev = &self.state.lists[pos];
            self.state.list_membership_last_synced.insert(
                list_id.clone(),
                (
                    prev.is_pinned,
                    prev.member_actor_ids.clone(),
                    prev.community_slugs.clone(),
                ),
            );
        }
        self.state.lists[pos].is_pinned = pinned;
        cx.notify();
        self.enqueue_list_sync(list_id, false, cx);
    }

    pub fn delete_list_action(&mut self, list_id: String, cx: &mut Context<Self>) {
        if self.state.list_deleting.contains(&list_id) {
            return;
        }
        self.state.list_deleting.insert(list_id.clone());
        self.state.lists_gen = self.state.lists_gen.wrapping_add(1);
        let my_actor_gen = self.state.actor_switch_gen;
        let my_actor_epoch = self.state.list_membership_gen;
        let expected_actor_id = self.state.active_actor_id.clone();
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        let del_id = list_id.clone();
        cx.notify();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_community_tokio(&handle, async move {
                facade.delete_list(&del_id).await
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                if this.state.actor_switch_gen != my_actor_gen
                    || this.state.list_membership_gen != my_actor_epoch
                    || this.state.active_actor_id != expected_actor_id
                {
                    return;
                }
                this.state.list_deleting.remove(&list_id);
                let lang = this.language_id.clone();
                match res {
                    Ok(Ok(_)) => {
                        this.state.lists_gen = this.state.lists_gen.wrapping_add(1);
                        this.state.list_membership_in_flight.remove(&list_id);
                        this.state.list_membership_dirty.remove(&list_id);
                        this.state.list_membership_needs_feed_reload.remove(&list_id);
                        this.state.list_membership_last_synced.remove(&list_id);
                        this.state
                            .list_membership_last_synced_editor_pinned_flight
                            .remove(&list_id);
                        this.state.list_membership_toggle_seq.remove(&list_id);
                        this.state.lists.retain(|l| l.list_id != list_id);
                        if this.state.selected_list_id.as_deref() == Some(list_id.as_str()) {
                            this.state.selected_list_id =
                                this.state.lists.first().map(|l| l.list_id.clone());
                            this.state.list_feed_items.clear();
                            this.state.list_feed_gen = this.state.list_feed_gen.wrapping_add(1);
                            this.state.list_feed_loading = false;
                            if let Some(next_id) = this.state.selected_list_id.clone() {
                                this.load_selected_list_feed(next_id, cx);
                            }
                        }
                        this.emit_action(
                            CommunityWorkspaceAction::ShowToast {
                                text: tr_str(&lang, "列表已删除", "List deleted").to_string(),
                                is_error: false,
                            },
                            cx,
                        );
                    }
                    Ok(Err(e)) => {
                        if !this.state.list_membership_in_flight.contains_key(&list_id) {
                            if this.state.list_membership_dirty.contains(&list_id) {
                                this.flush_list_sync(list_id.clone(), cx);
                            } else {
                                this.state.list_membership_last_synced.remove(&list_id);
                                if this.state.list_membership_needs_feed_reload.remove(&list_id)
                                    && this.state.selected_list_id.as_deref()
                                        == Some(list_id.as_str())
                                {
                                    this.load_selected_list_feed(list_id.clone(), cx);
                                }
                            }
                        }
                        this.emit_action(
                            CommunityWorkspaceAction::ShowToast {
                                text: e.to_string(),
                                is_error: true,
                            },
                            cx,
                        );
                    }
                    Err(_) => {
                        if !this.state.list_membership_in_flight.contains_key(&list_id) {
                            if this.state.list_membership_dirty.contains(&list_id) {
                                this.flush_list_sync(list_id.clone(), cx);
                            } else {
                                this.state.list_membership_last_synced.remove(&list_id);
                                if this.state.list_membership_needs_feed_reload.remove(&list_id)
                                    && this.state.selected_list_id.as_deref()
                                        == Some(list_id.as_str())
                                {
                                    this.load_selected_list_feed(list_id.clone(), cx);
                                }
                            }
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn toggle_selected_list_actor(
        &mut self,
        list_id: String,
        actor_id: String,
        cx: &mut Context<Self>,
    ) {
        if self.state.list_deleting.contains(&list_id) {
            return;
        }
        let Some(pos) = self.state.lists.iter().position(|l| l.list_id == list_id) else {
            return;
        };
        if !self.state.list_membership_last_synced.contains_key(&list_id) {
            let prev = &self.state.lists[pos];
            self.state.list_membership_last_synced.insert(
                list_id.clone(),
                (
                    prev.is_pinned,
                    prev.member_actor_ids.clone(),
                    prev.community_slugs.clone(),
                ),
            );
        }
        let existing = &mut self.state.lists[pos];
        if let Some(idx) = existing
            .member_actor_ids
            .iter()
            .position(|id| id == &actor_id)
        {
            existing.member_actor_ids.remove(idx);
        } else {
            existing.member_actor_ids.push(actor_id);
        }
        cx.notify();
        self.enqueue_list_sync(list_id, true, cx);
    }

    pub fn toggle_selected_list_community(
        &mut self,
        list_id: String,
        slug: String,
        cx: &mut Context<Self>,
    ) {
        if self.state.list_deleting.contains(&list_id) {
            return;
        }
        let Some(pos) = self.state.lists.iter().position(|l| l.list_id == list_id) else {
            return;
        };
        if !self.state.list_membership_last_synced.contains_key(&list_id) {
            let prev = &self.state.lists[pos];
            self.state.list_membership_last_synced.insert(
                list_id.clone(),
                (
                    prev.is_pinned,
                    prev.member_actor_ids.clone(),
                    prev.community_slugs.clone(),
                ),
            );
        }
        let existing = &mut self.state.lists[pos];
        if let Some(idx) = existing
            .community_slugs
            .iter()
            .position(|s| s.eq_ignore_ascii_case(&slug))
        {
            existing.community_slugs.remove(idx);
        } else {
            existing.community_slugs.push(slug);
        }
        cx.notify();
        self.enqueue_list_sync(list_id, true, cx);
    }

    fn enqueue_list_sync(&mut self, list_id: String, reload_feed: bool, cx: &mut Context<Self>) {
        if self.state.list_deleting.contains(&list_id) {
            return;
        }
        self.state.lists_gen = self.state.lists_gen.wrapping_add(1);
        if reload_feed {
            self.state
                .list_membership_needs_feed_reload
                .insert(list_id.clone());
        }
        if self.state.list_membership_in_flight.contains_key(&list_id) {
            // Single-flight per-list coalescing: NEVER spawn a concurrent update_list!
            self.state.list_membership_dirty.insert(list_id);
            return;
        }
        self.flush_list_sync(list_id, cx);
    }

    fn flush_list_sync(&mut self, list_id: String, cx: &mut Context<Self>) {
        if self.state.list_deleting.contains(&list_id) {
            return;
        }
        let Some(snapshot) = self
            .state
            .lists
            .iter()
            .find(|x| x.list_id == list_id)
            .cloned()
        else {
            self.state.list_membership_dirty.remove(&list_id);
            self.state.list_membership_needs_feed_reload.remove(&list_id);
            self.state.list_membership_last_synced.remove(&list_id);
            self.state
                .list_membership_last_synced_editor_pinned_flight
                .remove(&list_id);
            return;
        };

        self.state.list_membership_dirty.remove(&list_id);
        self.state.list_membership_flight_seq =
            self.state.list_membership_flight_seq.wrapping_add(1);
        let my_flight_seq = self.state.list_membership_flight_seq;
        let my_actor_epoch = self.state.list_membership_gen;
        let expected_actor_id = self.state.active_actor_id.clone();
        self.state
            .list_membership_in_flight
            .insert(list_id.clone(), my_flight_seq);

        let req = UpdateCommunityListRequest {
            is_pinned: Some(snapshot.is_pinned),
            member_actor_ids: Some(snapshot.member_actor_ids),
            community_slugs: Some(snapshot.community_slugs),
            ..Default::default()
        };
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        let req_list_id = list_id.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_community_tokio(&handle, async move {
                facade.update_list(&req_list_id, &req).await
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                // Guard 1: Actor switch occurred (ABA-proof across A -> B -> A).
                if this.state.list_membership_gen != my_actor_epoch
                    || this.state.active_actor_id != expected_actor_id
                {
                    return;
                }
                // Guard 2: Flight token ownership.
                if this.state.list_membership_in_flight.get(&list_id).copied()
                    != Some(my_flight_seq)
                {
                    return;
                }
                this.state.list_membership_in_flight.remove(&list_id);

                // Guard 3: List is being deleted or already removed.
                let Some(pos) = this.state.lists.iter().position(|x| x.list_id == list_id) else {
                    this.state.list_membership_dirty.remove(&list_id);
                    this.state.list_membership_needs_feed_reload.remove(&list_id);
                    this.state.list_membership_last_synced.remove(&list_id);
                    this.state
                        .list_membership_last_synced_editor_pinned_flight
                        .remove(&list_id);
                    cx.notify();
                    return;
                };
                let is_deleting = this.state.list_deleting.contains(&list_id);
                let is_dirty = this.state.list_membership_dirty.remove(&list_id);
                match res {
                    Ok(Ok(updated)) => {
                        this.state.lists_gen = this.state.lists_gen.wrapping_add(1);
                        let toggle_seq = this
                            .state
                            .list_membership_toggle_seq
                            .entry(list_id.clone())
                            .or_insert(0);
                        *toggle_seq = toggle_seq.wrapping_add(1);
                        let editor_pinned_this_flight = this
                            .state
                            .list_membership_last_synced_editor_pinned_flight
                            .remove(&list_id)
                            .is_some_and(|(pinned_seq, editor_ts)| {
                                pinned_seq == my_flight_seq
                                    && updated.updated_at_ms <= editor_ts
                            });
                        if !editor_pinned_this_flight {
                            this.state.list_membership_last_synced.insert(
                                list_id.clone(),
                                (
                                    updated.is_pinned,
                                    updated.member_actor_ids.clone(),
                                    updated.community_slugs.clone(),
                                ),
                            );
                        }
                        if is_deleting {
                            let ui_differs = {
                                let cur = &this.state.lists[pos];
                                cur.is_pinned != updated.is_pinned
                                    || cur.member_actor_ids != updated.member_actor_ids
                                    || cur.community_slugs != updated.community_slugs
                            };
                            if is_dirty || ui_differs {
                                this.state.list_membership_dirty.insert(list_id.clone());
                            } else {
                                this.state.patch_list_membership_fields(&updated);
                                this.state.list_membership_last_synced.remove(&list_id);
                            }
                            cx.notify();
                            return;
                        }
                        if is_dirty {
                            // Preserve optimistic state.lists[pos] and flush strictly next.
                            this.flush_list_sync(list_id, cx);
                            return;
                        }
                        this.state.patch_list_membership_fields(&updated);
                        this.state.list_membership_last_synced.remove(&list_id);
                        if (this.state.list_membership_needs_feed_reload.remove(&list_id)
                            || this.state.list_feed_loading)
                            && this.state.selected_list_id.as_deref() == Some(list_id.as_str())
                        {
                            this.load_selected_list_feed(list_id, cx);
                        }
                    }
                    Ok(Err(e)) => {
                        this.state.list_membership_dirty.remove(&list_id);
                        this.state
                            .list_membership_last_synced_editor_pinned_flight
                            .remove(&list_id);
                        let had_feed_reload =
                            this.state.list_membership_needs_feed_reload.remove(&list_id);
                        if let Some((prev_pinned, prev_members, prev_slugs)) =
                            this.state.list_membership_last_synced.remove(&list_id)
                        {
                            let entry = &mut this.state.lists[pos];
                            entry.is_pinned = prev_pinned;
                            entry.member_actor_ids = prev_members;
                            entry.community_slugs = prev_slugs;
                        }
                        if !is_deleting {
                            if (had_feed_reload || this.state.list_feed_loading)
                                && this.state.selected_list_id.as_deref()
                                    == Some(list_id.as_str())
                            {
                                this.load_selected_list_feed(list_id.clone(), cx);
                            }
                            this.emit_action(
                                CommunityWorkspaceAction::ShowToast {
                                    text: e.to_string(),
                                    is_error: true,
                                },
                                cx,
                            );
                        }
                    }
                    Err(_) => {
                        this.state.list_membership_dirty.remove(&list_id);
                        this.state
                            .list_membership_last_synced_editor_pinned_flight
                            .remove(&list_id);
                        let had_feed_reload =
                            this.state.list_membership_needs_feed_reload.remove(&list_id);
                        if let Some((prev_pinned, prev_members, prev_slugs)) =
                            this.state.list_membership_last_synced.remove(&list_id)
                        {
                            let entry = &mut this.state.lists[pos];
                            entry.is_pinned = prev_pinned;
                            entry.member_actor_ids = prev_members;
                            entry.community_slugs = prev_slugs;
                        }
                        if !is_deleting
                            && (had_feed_reload || this.state.list_feed_loading)
                            && this.state.selected_list_id.as_deref() == Some(list_id.as_str())
                        {
                            this.load_selected_list_feed(list_id.clone(), cx);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl CommunityWorkspace {
    /// Merges live ATProto suggested & popular feeds into `bsky_feeds_directory` when an ATProto
    /// session is active (gated behind `atproto_session().is_some()` so legacy mock-HTTP tests are untouched).
    pub fn load_bsky_feeds_directory(&mut self, cx: &mut Context<Self>) {
        if self.state.bsky_feeds_directory.is_empty() {
            self.state.bsky_feeds_directory = default_bsky_feeds_directory();
        }
        if self.facade.atproto_session().is_none() {
            cx.notify();
            return;
        }
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_community_tokio(&handle, async move {
                let suggested = facade.bsky_get_suggested_feeds(Some(25), None).await.ok();
                let popular = facade.bsky_get_popular_feeds(None, Some(25), None).await.ok();
                (suggested, popular)
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                if let Ok((suggested, popular)) = res {
                    let mut merged = if this.state.bsky_feeds_directory.is_empty() {
                        default_bsky_feeds_directory()
                    } else {
                        this.state.bsky_feeds_directory.clone()
                    };
                    let mut seen: HashSet<String> = merged.iter().map(|e| e.uri.clone()).collect();
                    let pinned_uris: HashSet<String> = this
                        .state
                        .bsky_saved_feeds_editor
                        .rows
                        .iter()
                        .filter(|r| r.pinned)
                        .map(|r| r.uri.clone())
                        .collect();
                    let incoming = suggested
                        .into_iter()
                        .flat_map(|s| s.feeds)
                        .chain(popular.into_iter().flat_map(|p| p.feeds));
                    for gen_view in incoming {
                        let uri = gen_view.uri.as_str().to_string();
                        if !seen.insert(uri.clone()) {
                            continue;
                        }
                        let desc = gen_view.description.unwrap_or_default();
                        let creator_has_bot = gen_view
                            .creator
                            .labels
                            .as_deref()
                            .is_some_and(|ls| ls.iter().any(|l| l.val == "bot"));
                        let lower_name = gen_view.display_name.to_ascii_lowercase();
                        let lower_desc = desc.to_ascii_lowercase();
                        let is_ai_bot = creator_has_bot
                            || lower_name.contains("bot")
                            || lower_name.contains("ai")
                            || lower_desc.contains("ai bot");
                        merged.push(BskyFeedDirectoryEntry {
                            uri: uri.clone(),
                            display_name: gen_view.display_name,
                            creator_handle: gen_view.creator.handle.as_str().to_string(),
                            description: desc,
                            like_count: gen_view.like_count.unwrap_or(0) as i64,
                            is_ai_bot_feed: is_ai_bot,
                            is_pinned: pinned_uris.contains(&uri),
                        });
                    }
                    this.state.bsky_feeds_directory = merged;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn open_custom_feed_register_modal(&mut self, cx: &mut Context<Self>) {
        self.state.active_popover = None;
        self.state.bsky_custom_feed_error = None;
        if self.state.bsky_custom_feed_draft.service_did.trim().is_empty() {
            if let Some(sess) = self.facade.atproto_session() {
                self.state.bsky_custom_feed_draft.service_did = sess.did.as_str().to_string();
            } else {
                self.state.bsky_custom_feed_draft.service_did =
                    "did:web:connect.ombhrum.com".to_string();
            }
        }
        self.state.active_modal = Some(CommunityModal::CustomFeedRegister);
        self.state
            .focus_input(ActiveCommunityInput::CustomFeedServiceDid);
        cx.notify();
    }

    pub fn close_custom_feed_register_modal(&mut self, cx: &mut Context<Self>) {
        if self.state.active_modal == Some(CommunityModal::CustomFeedRegister) {
            self.state.active_modal = None;
        }
        self.state.bsky_custom_feed_error = None;
        if self.state.active_input.is_custom_feed_register_input() {
            self.state.blur_input();
        }
        cx.notify();
    }

    pub fn submit_custom_feed_registration(&mut self, cx: &mut Context<Self>) {
        if self.state.bsky_custom_feed_submitting {
            return;
        }
        let draft = self.state.bsky_custom_feed_draft.clone();
        let canonical_uri = match validate_bsky_custom_feed_registration(&draft) {
            Ok(uri) => uri,
            Err(err) => {
                self.state.bsky_custom_feed_error = Some(err);
                cx.notify();
                return;
            }
        };
        let display_name = draft.display_name.trim().to_string();
        let description = draft.description.trim().to_string();
        let creator_handle = self
            .state
            .active_actor()
            .map(|a| a.handle.clone())
            .unwrap_or_else(|| "creator.bsky.social".to_string());
        let is_ai_bot_feed = self
            .state
            .active_actor()
            .is_some_and(|a| a.actor_kind.is_bot_like())
            || display_name.to_ascii_lowercase().contains("bot")
            || display_name.to_ascii_lowercase().contains("ai")
            || description.to_ascii_lowercase().contains("bot");

        self.state.bsky_feeds_directory.retain(|e| e.uri != canonical_uri);
        self.state.bsky_feeds_directory.insert(
            0,
            BskyFeedDirectoryEntry {
                uri: canonical_uri.clone(),
                display_name: display_name.clone(),
                creator_handle,
                description: description.clone(),
                like_count: 1,
                is_ai_bot_feed,
                is_pinned: true,
            },
        );
        if !self
            .state
            .bsky_saved_feeds_editor
            .rows
            .iter()
            .any(|r| r.uri == canonical_uri)
        {
            self.state.bsky_saved_feeds_editor.rows.push(BskySavedFeedRow {
                id: draft.rkey.trim().to_string(),
                uri: canonical_uri.clone(),
                display_name: display_name.clone(),
                pinned: true,
                is_valid: true,
            });
            self.state.bsky_pinned_feeds = self.state.bsky_saved_feeds_editor.to_bsky_pinned_feeds();
        }

        if let Some(sess) = self.facade.atproto_session() {
            if let (Ok(service_did), Ok(rkey), Ok(collection)) = (
                Did::parse(draft.service_did.trim()),
                RecordKey::parse(draft.rkey.trim()),
                Nsid::parse(GeneratorRecord::COLLECTION),
            ) {
                let record = GeneratorRecord {
                    did: service_did,
                    display_name: display_name.clone(),
                    description: (!description.is_empty()).then_some(description),
                    description_facets: None,
                    avatar: None,
                    accepts_interactions: Some(draft.accepts_interactions),
                    labels: None,
                    content_mode: None,
                    created_at: Datetime::now(),
                };
                if let Ok(record_json) = record.to_record_json() {
                    let input = PutRecordInput {
                        repo: AtIdentifier::Did(sess.did),
                        collection,
                        rkey,
                        validate: Some(true),
                        record: record_json,
                        swap_record: None,
                        swap_commit: None,
                    };
                    let auth = self.facade.bsky_resolve_auth(None);
                    let client = self.facade.atproto_client();
                    let handle = self.facade.runtime_handle().clone();
                    cx.spawn(async move |_weak: WeakEntity<Self>, _app: &mut AsyncApp| {
                        let _ = run_on_community_tokio(&handle, async move {
                            let _ = client.put_record(&input, Some(&auth)).await;
                        })
                        .await;
                    })
                    .detach();
                }
            }
        }

        self.state.bsky_custom_feed_draft = BskyCustomFeedRegistrationDraft::default();
        self.close_custom_feed_register_modal(cx);
        let lang = self.language_id.clone();
        self.emit_action(
            CommunityWorkspaceAction::ShowToast {
                text: if lang.starts_with("zh") {
                    format!("已注册自定义信息流「{display_name}」({canonical_uri})")
                } else {
                    format!("Registered custom feed \"{display_name}\" ({canonical_uri})")
                },
                is_error: false,
            },
            cx,
        );
    }

    pub fn toggle_directory_feed_pinned(&mut self, uri: String, cx: &mut Context<Self>) {
        let mut display_name = uri.clone();
        let mut now_pinned = true;
        if let Some(entry) = self
            .state
            .bsky_feeds_directory
            .iter_mut()
            .find(|e| e.uri == uri)
        {
            entry.is_pinned = !entry.is_pinned;
            now_pinned = entry.is_pinned;
            display_name = entry.display_name.clone();
        }
        if let Some(pos) = self
            .state
            .bsky_saved_feeds_editor
            .rows
            .iter()
            .position(|r| r.uri == uri)
        {
            self.state.bsky_saved_feeds_editor.rows[pos].pinned = now_pinned;
        } else if now_pinned {
            let id = uri.rsplit('/').next().unwrap_or("feed").to_string();
            self.state.bsky_saved_feeds_editor.rows.push(BskySavedFeedRow {
                id,
                uri: uri.clone(),
                display_name: display_name.clone(),
                pinned: true,
                is_valid: true,
            });
        }
        self.state.bsky_saved_feeds_editor.is_dirty = true;
        self.state.bsky_pinned_feeds = self.state.bsky_saved_feeds_editor.to_bsky_pinned_feeds();
        self.state.bsky_no_saved_feeds = self.state.bsky_pinned_feeds.is_empty();
        self.persist_saved_feeds_if_session_active(cx);
        let lang = self.language_id.clone();
        self.emit_action(
            CommunityWorkspaceAction::ShowToast {
                text: if now_pinned {
                    format!("{} {display_name}", tr_str(&lang, "已置顶信息流", "Pinned feed"))
                } else {
                    format!("{} {display_name}", tr_str(&lang, "已取消置顶", "Unpinned feed"))
                },
                is_error: false,
            },
            cx,
        );
        cx.notify();
    }

    pub fn move_saved_feed_up(&mut self, idx: usize, cx: &mut Context<Self>) {
        if self.state.bsky_saved_feeds_editor.move_up(idx) {
            cx.notify();
        }
    }

    pub fn move_saved_feed_down(&mut self, idx: usize, cx: &mut Context<Self>) {
        if self.state.bsky_saved_feeds_editor.move_down(idx) {
            cx.notify();
        }
    }

    pub fn toggle_saved_feed_pinned(&mut self, idx: usize, cx: &mut Context<Self>) {
        if self.state.bsky_saved_feeds_editor.toggle_pinned(idx) {
            cx.notify();
        }
    }

    pub fn remove_saved_feed_row(&mut self, idx: usize, cx: &mut Context<Self>) {
        if self.state.bsky_saved_feeds_editor.remove_row(idx) {
            cx.notify();
        }
    }

    pub fn remove_all_invalid_saved_feeds(&mut self, cx: &mut Context<Self>) {
        let before = self.state.bsky_saved_feeds_editor.rows.len();
        self.state.bsky_saved_feeds_editor.rows.retain(|r| r.is_valid);
        if self.state.bsky_saved_feeds_editor.rows.len() != before {
            self.state.bsky_saved_feeds_editor.is_dirty = true;
            cx.notify();
        }
    }

    pub fn save_bsky_saved_feeds(&mut self, cx: &mut Context<Self>) {
        let lang = self.language_id.clone();
        if self.state.bsky_saved_feeds_editor.has_invalid_feeds_notice() {
            self.emit_action(
                CommunityWorkspaceAction::ShowToast {
                    text: tr_str(
                        &lang,
                        "请先移除失效的信息流，再保存修改",
                        "Remove invalid feeds before saving changes",
                    )
                    .to_string(),
                    is_error: true,
                },
                cx,
            );
            return;
        }
        if !self.state.bsky_saved_feeds_editor.can_save() {
            return;
        }
        self.state.bsky_saved_feeds_editor.mark_saved();
        self.state.bsky_pinned_feeds = self.state.bsky_saved_feeds_editor.to_bsky_pinned_feeds();
        self.state.bsky_no_saved_feeds = self.state.bsky_pinned_feeds.is_empty();
        for dir in &mut self.state.bsky_feeds_directory {
            dir.is_pinned = self
                .state
                .bsky_saved_feeds_editor
                .rows
                .iter()
                .any(|r| r.uri == dir.uri && r.pinned);
        }
        self.persist_saved_feeds_if_session_active(cx);
        self.emit_action(
            CommunityWorkspaceAction::ShowToast {
                text: tr_str(&lang, "已保存信息流排序与置顶设置", "Saved feed preferences")
                    .to_string(),
                is_error: false,
            },
            cx,
        );
        cx.notify();
    }

    fn persist_saved_feeds_if_session_active(&self, cx: &mut Context<Self>) {
        if self.facade.atproto_session().is_none() {
            return;
        }
        let items: Vec<SavedFeed> = self
            .state
            .bsky_saved_feeds_editor
            .rows
            .iter()
            .filter(|r| r.is_valid)
            .map(|r| {
                let feed_type = if r.uri == "following" {
                    "timeline"
                } else if r.uri.contains("/app.bsky.graph.list/") {
                    "list"
                } else {
                    "feed"
                };
                SavedFeed {
                    id: r.id.clone(),
                    feed_type: feed_type.to_string(),
                    value: r.uri.clone(),
                    pinned: r.pinned,
                }
            })
            .collect();
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        cx.spawn(async move |_weak: WeakEntity<Self>, _app: &mut AsyncApp| {
            let _ = run_on_community_tokio(&handle, async move {
                let _ = facade
                    .bsky_upsert_preference_entry(Preferences::SavedFeedsPrefV2(SavedFeedsPrefV2 {
                        items,
                    }))
                    .await;
            })
            .await;
        })
        .detach();
    }

    pub fn pin_list_to_bsky_home(&mut self, list: CommunityListDto, cx: &mut Context<Self>) {
        let uri = format!(
            "at://did:web:connect.ombhrum.com/app.bsky.graph.list/{}",
            list.list_id
        );
        if let Some(existing) = self
            .state
            .bsky_saved_feeds_editor
            .rows
            .iter_mut()
            .find(|r| r.uri == uri)
        {
            existing.pinned = true;
            existing.display_name = list.name.clone();
        } else {
            self.state.bsky_saved_feeds_editor.rows.push(BskySavedFeedRow {
                id: format!("list-{}", list.list_id),
                uri,
                display_name: list.name.clone(),
                pinned: true,
                is_valid: true,
            });
        }
        self.state.bsky_pinned_feeds = self.state.bsky_saved_feeds_editor.to_bsky_pinned_feeds();
        self.persist_saved_feeds_if_session_active(cx);
        let lang = self.language_id.clone();
        self.emit_action(
            CommunityWorkspaceAction::ShowToast {
                text: format!(
                    "{} {}",
                    tr_str(&lang, "已将列表置顶至主页:", "Pinned list to Home:"),
                    list.name
                ),
                is_error: false,
            },
            cx,
        );
        cx.notify();
    }

    pub fn toggle_subscribe_modlist_mute(&mut self, list_id: String, cx: &mut Context<Self>) {
        let now_subscribed = if self.state.bsky_muted_modlist_ids.contains(&list_id) {
            self.state.bsky_muted_modlist_ids.remove(&list_id);
            false
        } else {
            self.state.bsky_muted_modlist_ids.insert(list_id.clone());
            true
        };
        if self.facade.atproto_session().is_some() {
            let list_uri_str = format!("at://did:web:connect.ombhrum.com/app.bsky.graph.list/{list_id}");
            if let Ok(list_uri) = AtUri::parse(&list_uri_str) {
                let auth = self.facade.bsky_resolve_auth(None);
                let client = self.facade.atproto_client();
                let handle = self.facade.runtime_handle().clone();
                let input = MuteActorListInput { list: list_uri };
                cx.spawn(async move |_weak: WeakEntity<Self>, _app: &mut AsyncApp| {
                    let _ = run_on_community_tokio(&handle, async move {
                        if now_subscribed {
                            let _ = client.mute_actor_list(&input, Some(&auth)).await;
                        } else {
                            let _ = client.unmute_actor_list(&input, Some(&auth)).await;
                        }
                    })
                    .await;
                })
                .detach();
            }
        }
        let lang = self.language_id.clone();
        self.emit_action(
            CommunityWorkspaceAction::ShowToast {
                text: if now_subscribed {
                    tr_str(&lang, "已订阅静音审核列表", "Subscribed to Mute List").to_string()
                } else {
                    tr_str(&lang, "已取消订阅静音审核列表", "Unsubscribed from Mute List")
                        .to_string()
                },
                is_error: false,
            },
            cx,
        );
        cx.notify();
    }

    pub fn toggle_subscribe_modlist_block(&mut self, list_id: String, cx: &mut Context<Self>) {
        let now_subscribed = if self.state.bsky_blocked_modlist_ids.contains(&list_id) {
            self.state.bsky_blocked_modlist_ids.remove(&list_id);
            false
        } else {
            self.state.bsky_blocked_modlist_ids.insert(list_id);
            true
        };
        let lang = self.language_id.clone();
        self.emit_action(
            CommunityWorkspaceAction::ShowToast {
                text: if now_subscribed {
                    tr_str(&lang, "已订阅拉黑审核列表", "Subscribed to Block List").to_string()
                } else {
                    tr_str(&lang, "已取消订阅拉黑审核列表", "Unsubscribed from Block List")
                        .to_string()
                },
                is_error: false,
            },
            cx,
        );
        cx.notify();
    }

    pub fn open_starter_pack_wizard_modal(&mut self, cx: &mut Context<Self>) {
        self.state.active_popover = None;
        self.state.bsky_starter_pack_wizard = BskyStarterPackWizardState::default();
        self.state.bsky_starter_pack_wizard_error = None;
        self.state.active_modal = Some(CommunityModal::StarterPackWizard);
        self.state
            .focus_input(ActiveCommunityInput::StarterPackName);
        cx.notify();
    }

    pub fn close_starter_pack_wizard_modal(&mut self, cx: &mut Context<Self>) {
        if self.state.active_modal == Some(CommunityModal::StarterPackWizard) {
            self.state.active_modal = None;
        }
        self.state.bsky_starter_pack_wizard_error = None;
        if self.state.active_input.is_starter_pack_wizard_input() {
            self.state.blur_input();
        }
        cx.notify();
    }

    pub fn advance_starter_pack_wizard_step(&mut self, cx: &mut Context<Self>) {
        match self.state.bsky_starter_pack_wizard.next_step() {
            Ok(()) => {
                self.state.bsky_starter_pack_wizard_error = None;
                if self.state.bsky_starter_pack_wizard.step
                    != BskyStarterPackWizardStep::StepDetails
                    && self.state.active_input.is_starter_pack_wizard_input()
                {
                    self.state.blur_input();
                }
            }
            Err(err) => {
                self.state.bsky_starter_pack_wizard_error = Some(err);
            }
        }
        cx.notify();
    }

    pub fn retreat_starter_pack_wizard_step(&mut self, cx: &mut Context<Self>) {
        self.state.bsky_starter_pack_wizard.prev_step();
        self.state.bsky_starter_pack_wizard_error = None;
        cx.notify();
    }

    pub fn submit_starter_pack_wizard(&mut self, cx: &mut Context<Self>) {
        if let Err(err) = self.state.bsky_starter_pack_wizard.validate_complete() {
            self.state.bsky_starter_pack_wizard_error = Some(err);
            cx.notify();
            return;
        }
        let wiz = self.state.bsky_starter_pack_wizard.clone();
        let slug: String = wiz
            .name
            .trim()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' })
            .take(28)
            .collect();
        let rkey = if slug.trim_matches('-').is_empty() {
            "starter-pack".to_string()
        } else {
            slug.trim_matches('-').to_string()
        };
        let uri = format!(
            "at://did:web:connect.ombhrum.com/app.bsky.graph.starterpack/{}-{}",
            rkey,
            self.state.bsky_starter_packs.len() + 1
        );
        let creator_handle = self
            .state
            .active_actor()
            .map(|a| a.handle.clone())
            .unwrap_or_else(|| "creator.bsky.social".to_string());
        let pack = BskyStarterPackViewModel {
            uri: uri.clone(),
            name: wiz.name.trim().to_string(),
            description: wiz.description.trim().to_string(),
            creator_handle,
            member_dids: wiz.selected_member_dids,
            feed_uris: wiz.selected_feed_uris,
            followed_all: false,
        };
        let pack_name = pack.name.clone();
        self.state.bsky_starter_packs.insert(0, pack);
        self.close_starter_pack_wizard_modal(cx);
        let lang = self.language_id.clone();
        self.emit_action(
            CommunityWorkspaceAction::ShowToast {
                text: format!(
                    "{} \"{pack_name}\"",
                    tr_str(&lang, "已创建新手包", "Created Starter Pack")
                ),
                is_error: false,
            },
            cx,
        );
        self.navigate_to(CommunityRoute::StarterPack(uri), cx);
    }

    /// Follows every member in a Bluesky Starter Pack, invoking `bsky_follow` when an ATProto
    /// session is active and emitting a confirmation toast (`BSKY-F28`).
    pub fn follow_all_starter_pack_members(&mut self, pack_uri: String, cx: &mut Context<Self>) {
        let (pack_name, member_dids) = if let Some(pack) = self
            .state
            .bsky_starter_packs
            .iter_mut()
            .find(|p| p.uri == pack_uri)
        {
            pack.followed_all = true;
            (pack.name.clone(), pack.member_dids.clone())
        } else {
            let fallback = BskyStarterPackViewModel {
                uri: pack_uri.clone(),
                name: pack_uri
                    .rsplit('/')
                    .next()
                    .unwrap_or("Starter Pack")
                    .to_string(),
                description: String::new(),
                creator_handle: "bsky.app".to_string(),
                member_dids: Vec::new(),
                feed_uris: Vec::new(),
                followed_all: true,
            };
            let n = fallback.name.clone();
            self.state.bsky_starter_packs.push(fallback);
            (n, Vec::new())
        };
        let count = member_dids.len();
        if self.facade.atproto_session().is_some() && !member_dids.is_empty() {
            let facade = self.facade.clone();
            let handle = facade.runtime_handle().clone();
            cx.spawn(async move |_weak: WeakEntity<Self>, _app: &mut AsyncApp| {
                let _ = run_on_community_tokio(&handle, async move {
                    for raw_did in member_dids {
                        if let Ok(did) = Did::parse(&raw_did) {
                            let _ = facade.bsky_follow(did).await;
                        }
                    }
                })
                .await;
            })
            .detach();
        }
        let lang = self.language_id.clone();
        self.emit_action(
            CommunityWorkspaceAction::ShowToast {
                text: if lang.starts_with("zh") {
                    format!("已一键关注「{pack_name}」中的全部 {count} 位成员")
                } else {
                    format!("Followed all {count} accounts in \"{pack_name}\"")
                },
                is_error: false,
            },
            cx,
        );
        cx.notify();
    }

    pub fn remove_bsky_not_found_bookmark_action(
        &mut self,
        uri: String,
        post_id: String,
        cx: &mut Context<Self>,
    ) {
        let _ = remove_bsky_not_found_bookmark(&mut self.state, &uri);
        if !post_id.is_empty() {
            let _ = remove_bsky_not_found_bookmark(&mut self.state, &post_id);
            if self.state.find_post(&post_id).is_some()
                || self.state.bookmark_cached_items.contains_key(&post_id)
            {
                self.remove_bookmark_from_saved(post_id, cx);
            }
        }
        if self.facade.atproto_session().is_some() {
            if let Ok(at_uri) = AtUri::parse(&uri) {
                let facade = self.facade.clone();
                let handle = facade.runtime_handle().clone();
                cx.spawn(async move |_weak: WeakEntity<Self>, _app: &mut AsyncApp| {
                    let _ = run_on_community_tokio(&handle, async move {
                        let _ = facade.bsky_delete_bookmark(at_uri).await;
                    })
                    .await;
                })
                .detach();
            }
        }
        let lang = self.language_id.clone();
        self.emit_action(
            CommunityWorkspaceAction::ShowToast {
                text: tr_str(&lang, "已移除已删除帖子的收藏记录", "Removed deleted bookmark")
                    .to_string(),
                is_error: false,
            },
            cx,
        );
        cx.notify();
    }
}

/// Renders the Bluesky + Community `Feeds / SavedFeeds / Lists / Starter Packs / Bookmarks` surface (`BSKY-F28`).
pub fn render_bookmarks_lists_view(
    ws: &CommunityWorkspace,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let bsky = ws.bsky_palette();
    let lang = ws.language_id.as_str();
    let section = ws.state.bookmarks_section;

    let tabs: [(BookmarksListsSection, &'static str, &'static str, &'static str); 5] = [
        (BookmarksListsSection::FeedsDirectory, "bmk-sec-feeds", "信息流目录", "Feeds"),
        (BookmarksListsSection::SavedFeeds, "bmk-sec-saved-feeds", "已保存信息流", "Saved Feeds"),
        (BookmarksListsSection::Lists, "bmk-section-lists", "列表", "Lists"),
        (BookmarksListsSection::StarterPacks, "bmk-sec-packs", "新手包", "Starter Packs"),
        (BookmarksListsSection::Bookmarks, "bmk-section-bookmarks", "收藏", "Bookmarks"),
    ];
    let title = match section {
        BookmarksListsSection::FeedsDirectory => tr_str(lang, "探索信息流", "Feeds"),
        BookmarksListsSection::SavedFeeds => tr_str(lang, "管理已保存的信息流", "My Feeds"),
        BookmarksListsSection::Lists => tr_str(lang, "列表与审核列表", "Lists"),
        BookmarksListsSection::StarterPacks => tr_str(lang, "新手包", "Starter Packs"),
        BookmarksListsSection::Bookmarks => tr_str(lang, "已保存的帖子", "Bookmarks"),
    };

    div()
        .flex_1()
        .min_w(px(0.0))
        .h_full()
        .flex()
        .flex_col()
        .bg(rgb(bsky.bg))
        .child(ws.render_secondary_header(
            title.to_string(),
            Some(format!(
                "{} {} · {} {} · {} {}",
                ws.state.bsky_feeds_directory.len(),
                tr_str(lang, "个信息流", "feeds"),
                ws.state.lists.len(),
                tr_str(lang, "个列表", "lists"),
                ws.state.saved_items.len(),
                tr_str(lang, "篇收藏", "saved"),
            )),
            cx,
        ))
        .child(
            div()
                .w_full()
                .border_b_1()
                .border_color(rgb(bsky.border_contrast_low))
                .px(px(12.0))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(4.0))
                        .children(tabs.into_iter().map(|(sec, id, zh, en)| {
                            let active = section == sec;
                            div()
                                .id(id)
                                .cursor_pointer()
                                .px(px(10.0))
                                .py(px(10.0))
                                .border_b_2()
                                .border_color(if active {
                                    rgb(bsky.primary_500)
                                } else {
                                    rgb(bsky.bg)
                                })
                                .text_size(bsky.fs(12.5))
                                .font_weight(if active {
                                    FontWeight::BOLD
                                } else {
                                    FontWeight::MEDIUM
                                })
                                .text_color(rgb(if active {
                                    bsky.text
                                } else {
                                    bsky.text_contrast_medium
                                }))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.set_bookmarks_section(sec, cx);
                                    }),
                                )
                                .child(tr_str(lang, zh, en))
                        })),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .when(section == BookmarksListsSection::Lists, |row| {
                            row.child(
                                div()
                                    .id("lists-new-btn")
                                    .cursor_pointer()
                                    .px(px(11.0))
                                    .py(px(5.0))
                                    .rounded_full()
                                    .bg(rgb(bsky.primary_500))
                                    .text_size(bsky.fs(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0xFFFFFF))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.open_create_list_form(cx);
                                        }),
                                    )
                                    .child(tr_str(lang, "+ 新建列表", "+ New List")),
                            )
                        })
                        .when(section == BookmarksListsSection::FeedsDirectory, |row| {
                            row.child(
                                div()
                                    .id("feeds-register-btn")
                                    .cursor_pointer()
                                    .px(px(11.0))
                                    .py(px(5.0))
                                    .rounded_full()
                                    .bg(rgb(bsky.primary_500))
                                    .text_size(bsky.fs(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0xFFFFFF))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.open_custom_feed_register_modal(cx);
                                        }),
                                    )
                                    .child(tr_str(lang, "+ 注册信息流", "+ Register Feed")),
                            )
                        })
                        .when(section == BookmarksListsSection::StarterPacks, |row| {
                            row.child(
                                div()
                                    .id("packs-new-btn")
                                    .cursor_pointer()
                                    .px(px(11.0))
                                    .py(px(5.0))
                                    .rounded_full()
                                    .bg(rgb(bsky.primary_500))
                                    .text_size(bsky.fs(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0xFFFFFF))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.open_starter_pack_wizard_modal(cx);
                                        }),
                                    )
                                    .child(tr_str(lang, "+ 新建新手包", "+ New Pack")),
                            )
                        }),
                ),
        )
        .child(
            div()
                .id("community-bookmarks-scroll")
                .flex_1()
                .min_h(px(0.0))
                .overflow_y_scroll()
                .p(px(12.0))
                .child(
                    div()
                        .w_full()
                        .max_w(px(600.0))
                        .mx_auto()
                        .flex()
                        .flex_col()
                        .gap(px(10.0))
                        .child(match section {
                            BookmarksListsSection::Bookmarks => {
                                render_saved_bookmarks_section(ws, cx)
                            }
                            BookmarksListsSection::Lists => render_lists_section(ws, cx),
                            BookmarksListsSection::FeedsDirectory => {
                                render_bsky_feeds_directory_section(ws, cx)
                            }
                            BookmarksListsSection::SavedFeeds => {
                                render_bsky_saved_feeds_section(ws, cx)
                            }
                            BookmarksListsSection::StarterPacks => {
                                render_bsky_starter_packs_section(ws, cx)
                            }
                        }),
                ),
        )
        .into_any_element()
}

fn render_saved_bookmarks_section(
    ws: &CommunityWorkspace,
    cx: &mut Context<CommunityWorkspace>,
) -> Div {
    let pal = ws.palette;
    let lang = ws.language_id.as_str();
    let folders = compute_bookmark_folders(ws);
    let selected_folder = ws.state.bookmark_selected_folder.clone();
    let new_folder_foc = ws.state.active_input == ActiveCommunityInput::BookmarkNewFolder;
    let filtered_saved: Vec<_> = ws
        .state
        .saved_items
        .iter()
        .filter(|it| {
            post_matches_folder(it.post.viewer_bookmark_folder.as_deref(), &selected_folder)
        })
        .cloned()
        .collect();
    let moving_pid = ws.state.bookmark_moving_post_id.clone();

    div()
        .flex()
        .flex_col()
        .gap(px(10.0))
        // Folder filter tabs + inline New Folder input
        .child(
            div()
                .p(px(11.0))
                .rounded(px(11.0))
                .bg(pal.card_surface_rgba())
                .border_1()
                .border_color(pal.hairline_border_rgba())
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(5.0))
                        .children(folders.iter().map(|folder| {
                            let active = selected_folder.eq_ignore_ascii_case(folder);
                            let count = ws
                                .state
                                .saved_items
                                .iter()
                                .filter(|it| {
                                    post_matches_folder(
                                        it.post.viewer_bookmark_folder.as_deref(),
                                        folder,
                                    )
                                })
                                .count();
                            let is_custom = !folder.eq_ignore_ascii_case("All")
                                && !folder.eq_ignore_ascii_case("Unsorted");
                            let f_select = folder.clone();
                            let f_del = folder.clone();
                            div()
                                .id(SharedString::from(format!("bmk-folder-{folder}")))
                                .cursor_pointer()
                                .px(px(10.0))
                                .py(px(4.5))
                                .rounded_full()
                                .bg(if active {
                                    rgb(pal.accent).into()
                                } else {
                                    pal.service_pill_rgba()
                                })
                                .flex()
                                .items_center()
                                .gap(px(5.0))
                                .text_size(px(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(if active {
                                    pal.active_button_fg
                                } else {
                                    pal.text_primary
                                }))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.select_bookmark_folder(f_select.clone(), cx);
                                    }),
                                )
                                .child(format!("{folder} ({count})"))
                                .when(is_custom, |pill| {
                                    pill.child(
                                        div()
                                            .id(SharedString::from(format!(
                                                "bmk-folder-del-{f_del}"
                                            )))
                                            .cursor_pointer()
                                            .px(px(3.0))
                                            .rounded_full()
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.delete_bookmark_folder(f_del.clone(), cx);
                                                }),
                                            )
                                            .child(tg_icon(
                                                IconName::Close,
                                                10.0,
                                                if active {
                                                    pal.active_button_fg
                                                } else {
                                                    pal.text_secondary
                                                },
                                            )),
                                    )
                                })
                        })),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(7.0))
                        .child(
                            div()
                                .id("bmk-new-folder-input")
                                .cursor_text()
                                .flex_1()
                                .px(px(10.0))
                                .py(px(6.0))
                                .rounded(px(8.0))
                                .bg(rgb(pal.input_bg))
                                .border_1()
                                .border_color(if new_folder_foc {
                                    rgb(pal.accent).into()
                                } else {
                                    pal.hairline_border_rgba()
                                })
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.state
                                            .focus_input(ActiveCommunityInput::BookmarkNewFolder);
                                        cx.notify();
                                    }),
                                )
                                .child(render_input_display(
                                    &ws.state.bookmark_new_folder_draft,
                                    if new_folder_foc {
                                        ws.state.ime_preedit.as_deref()
                                    } else {
                                        None
                                    },
                                    tr_str(
                                        lang,
                                        "新建收藏分组名称 (如 Rust、AI 论文)…",
                                        "New folder name (e.g. Rust, Research)…",
                                    ),
                                    new_folder_foc,
                                    &pal,
                                )),
                        )
                        .child(
                            div()
                                .id("bmk-create-folder-btn")
                                .cursor_pointer()
                                .px(px(12.0))
                                .py(px(6.5))
                                .rounded(px(8.0))
                                .bg(rgb(pal.accent))
                                .text_size(px(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(pal.active_button_fg))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.create_bookmark_folder(cx);
                                    }),
                                )
                                .child(tr_str(lang, "创建分组", "Create")),
                        ),
                ),
        )
        .when(
            ws.state.saved_loading
                && filtered_saved.is_empty()
                && ws.state.bsky_bookmark_tombstones.is_empty(),
            |col| col.child(render_loading_skeleton(3, &pal)),
        )
        .when(
            !ws.state.saved_loading
                && filtered_saved.is_empty()
                && ws.state.bsky_bookmark_tombstones.is_empty(),
            |col| {
                col.child(render_empty_state(
                    IconName::Bookmark,
                    tr_str(lang, "该分组暂无收藏帖子", "No saved posts in this folder"),
                    tr_str(
                        lang,
                        "点击任意帖子底部的书签图标收藏，或将其移动到此分组。",
                        "Click the bookmark icon on any post or move existing bookmarks into this folder.",
                    ),
                    &pal,
                ))
            },
        )
        .children(
            build_bsky_bookmark_views(&filtered_saved, &ws.state.bsky_bookmark_tombstones)
                .into_iter()
                .enumerate()
                .map(|(i, entry)| match entry {
                    BskyBookmarkEntryView::NotFound {
                        uri,
                        post_id,
                        saved_at_ms: _,
                    } => {
                        let bsky = ws.bsky_palette();
                        let rm_uri = uri.clone();
                        let rm_pid = post_id.clone();
                        div()
                            .id(SharedString::from(format!("bmk-not-found-{i}")))
                            .p(px(12.0))
                            .rounded(px(10.0))
                            .bg(rgb(bsky.bg_contrast_25))
                            .border_1()
                            .border_color(rgb(bsky.border_contrast_low))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .flex()
                                    .items_center()
                                    .gap(px(10.0))
                                    .child(
                                        div()
                                            .w(px(36.0))
                                            .h(px(36.0))
                                            .rounded_full()
                                            .bg(rgb(bsky.bg_contrast_50))
                                            .flex_shrink_0()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(tg_icon(
                                                IconName::Bookmark,
                                                15.0,
                                                bsky.text_contrast_low,
                                            )),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .flex()
                                            .flex_col()
                                            .gap(px(2.0))
                                            .child(
                                                div()
                                                    .text_size(bsky.fs(13.0))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(rgb(bsky.text_contrast_high))
                                                    .child(tr_str(
                                                        lang,
                                                        "此帖子已被作者删除 (BookmarkNotFound)",
                                                        "This post was deleted by its author",
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_size(bsky.fs(11.0))
                                                    .text_color(rgb(bsky.text_contrast_low))
                                                    .child(uri),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("bmk-nf-remove-{i}")))
                                    .cursor_pointer()
                                    .px(px(10.0))
                                    .py(px(5.0))
                                    .rounded_full()
                                    .bg(TdesktopThemePalette::rgba_with_alpha(
                                        bsky.negative_500,
                                        0.14,
                                    ))
                                    .text_size(bsky.fs(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(bsky.negative_500))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.remove_bsky_not_found_bookmark_action(
                                                rm_uri.clone(),
                                                rm_pid.clone(),
                                                cx,
                                            );
                                        }),
                                    )
                                    .child(tr_str(lang, "移除", "Remove")),
                            )
                            .into_any_element()
                    }
                    BskyBookmarkEntryView::Found(item) => {
                        let pid = item.post.post_id.clone();
                        let pid_move_toggle = pid.clone();
                        let pid_rm = pid.clone();
                        let cur_folder = item
                            .post
                            .viewer_bookmark_folder
                            .clone()
                            .unwrap_or_else(|| "Unsorted".to_string());
                        let show_picker = moving_pid.as_deref() == Some(pid.as_str());
                        let picker_folders = folders.clone();

                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(render_post_card(ws, &item, i, cx))
                            .child(
                                div()
                                    .px(px(11.0))
                                    .py(px(6.0))
                                    .rounded(px(9.0))
                                    .bg(pal.card_surface_rgba())
                                    .border_1()
                                    .border_color(pal.hairline_border_rgba())
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(rgb(pal.text_secondary))
                                            .child(format!(
                                                "{}: {}",
                                                tr_str(lang, "分组", "Folder"),
                                                cur_folder
                                            )),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(6.0))
                                            .child(
                                                div()
                                                    .id(SharedString::from(format!(
                                                        "bmk-move-btn-{pid}"
                                                    )))
                                                    .cursor_pointer()
                                                    .px(px(9.0))
                                                    .py(px(3.5))
                                                    .rounded_full()
                                                    .bg(pal.service_pill_rgba())
                                                    .text_size(px(11.0))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(rgb(pal.accent))
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(move |this, _, _, cx| {
                                                            cx.stop_propagation();
                                                            if this
                                                                .state
                                                                .bookmark_moving_post_id
                                                                .as_deref()
                                                                == Some(pid_move_toggle.as_str())
                                                            {
                                                                this.state.bookmark_moving_post_id =
                                                                    None;
                                                            } else {
                                                                this.state.bookmark_moving_post_id =
                                                                    Some(pid_move_toggle.clone());
                                                            }
                                                            cx.notify();
                                                        }),
                                                    )
                                                    .child(tr_str(
                                                        lang,
                                                        "移动到分组",
                                                        "Move to Folder",
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .id(SharedString::from(format!(
                                                        "bmk-remove-btn-{pid}"
                                                    )))
                                                    .cursor_pointer()
                                                    .px(px(9.0))
                                                    .py(px(3.5))
                                                    .rounded_full()
                                                    .bg(TdesktopThemePalette::rgba_with_alpha(
                                                        pal.danger, 0.14,
                                                    ))
                                                    .text_size(px(11.0))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(rgb(pal.danger))
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(move |this, _, _, cx| {
                                                            cx.stop_propagation();
                                                            this.remove_bookmark_from_saved(
                                                                pid_rm.clone(),
                                                                cx,
                                                            );
                                                        }),
                                                    )
                                                    .child(tr_str(lang, "取消收藏", "Remove")),
                                            ),
                                    )
                                    .when(show_picker, |bar| {
                                        bar.child(
                                            div()
                                                .w_full()
                                                .pt(px(4.0))
                                                .flex()
                                                .flex_wrap()
                                                .gap(px(5.0))
                                                .children(picker_folders.into_iter().map(
                                                    |target_f| {
                                                        let p_move = pid.clone();
                                                        let tf = target_f.clone();
                                                        div()
                                                            .id(SharedString::from(format!(
                                                                "bmk-move-opt-{pid}-{target_f}"
                                                            )))
                                                            .cursor_pointer()
                                                            .px(px(8.0))
                                                            .py(px(3.0))
                                                            .rounded_full()
                                                            .bg(
                                                                TdesktopThemePalette::rgba_with_alpha(
                                                                    pal.accent, 0.14,
                                                                ),
                                                            )
                                                            .text_size(px(10.5))
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(rgb(pal.accent))
                                                            .on_mouse_down(
                                                                MouseButton::Left,
                                                                cx.listener(
                                                                    move |this, _, _, cx| {
                                                                        cx.stop_propagation();
                                                                        this.move_bookmark_to_folder(
                                                                            p_move.clone(),
                                                                            tf.clone(),
                                                                            cx,
                                                                        );
                                                                    },
                                                                ),
                                                            )
                                                            .child(target_f)
                                                    },
                                                )),
                                        )
                                    }),
                            )
                            .into_any_element()
                    }
                }),
        )
}

fn collect_known_actors_for_list_picker(ws: &CommunityWorkspace) -> Vec<CommunityActorDto> {
    let mut actors: Vec<CommunityActorDto> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    if let Some(ref ids) = ws.state.identities {
        for a in &ids.all_actors {
            if seen.insert(a.actor_id.clone()) {
                actors.push(a.clone());
            }
        }
    }
    for a in &ws.state.recommended_actors {
        if seen.insert(a.actor_id.clone()) {
            actors.push(a.clone());
        }
    }
    actors
}

fn render_list_editor_card(
    ws: &CommunityWorkspace,
    known_actors: &[CommunityActorDto],
    cx: &mut Context<CommunityWorkspace>,
) -> Div {
    let pal = ws.palette;
    let lang = ws.language_id.as_str();
    let ed = &ws.state.list_editor;
    let is_edit = ed.editing_list_id.is_some();
    let name_foc = ws.state.active_input == ActiveCommunityInput::ListEditorName;
    let desc_foc = ws.state.active_input == ActiveCommunityInput::ListEditorDesc;
    let kinds = [
        CommunityListKind::ActorList,
        CommunityListKind::CustomFeed,
        CommunityListKind::Mixed,
    ];
    let comms = ws.state.communities.clone();

    div()
        .p(px(13.0))
        .rounded(px(12.0))
        .bg(pal.card_surface_rgba())
        .border_1()
        .border_color(rgb(pal.accent))
        .flex()
        .flex_col()
        .gap(px(9.0))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(pal.text_primary))
                        .child(if is_edit {
                            tr_str(lang, "编辑自定义列表", "Edit List / Custom Feed")
                        } else {
                            tr_str(lang, "创建新列表 / 自定义信息流", "Create New List / Custom Feed")
                        }),
                )
                .child(
                    div()
                        .id("list-editor-close-btn")
                        .cursor_pointer()
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded_full()
                        .bg(pal.service_pill_rgba())
                        .text_size(px(11.0))
                        .text_color(rgb(pal.text_secondary))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.close_list_editor(cx);
                            }),
                        )
                        .child(tr_str(lang, "取消", "Cancel")),
                ),
        )
        .child(
            div()
                .id("list-editor-name-input")
                .cursor_text()
                .p(px(8.0))
                .rounded(px(8.0))
                .bg(rgb(pal.input_bg))
                .border_1()
                .border_color(if name_foc {
                    rgb(pal.accent).into()
                } else {
                    pal.hairline_border_rgba()
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.state.focus_input(ActiveCommunityInput::ListEditorName);
                        cx.notify();
                    }),
                )
                .child(render_input_display(
                    &ed.name,
                    if name_foc {
                        ws.state.ime_preedit.as_deref()
                    } else {
                        None
                    },
                    tr_str(lang, "列表名称 (如 AI 架构师 & Rust 社区)", "List name"),
                    name_foc,
                    &pal,
                )),
        )
        .child(
            div()
                .id("list-editor-desc-input")
                .cursor_text()
                .min_h(px(42.0))
                .p(px(8.0))
                .rounded(px(8.0))
                .bg(rgb(pal.input_bg))
                .border_1()
                .border_color(if desc_foc {
                    rgb(pal.accent).into()
                } else {
                    pal.hairline_border_rgba()
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.state.focus_input(ActiveCommunityInput::ListEditorDesc);
                        cx.notify();
                    }),
                )
                .child(render_input_display(
                    &ed.description,
                    if desc_foc {
                        ws.state.ime_preedit.as_deref()
                    } else {
                        None
                    },
                    tr_str(lang, "列表说明 (可选)", "Description (optional)"),
                    desc_foc,
                    &pal,
                )),
        )
        // Bluesky ATProto List Purpose Selector (curatelist vs modlist)
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .children([BskyListPurpose::CurateList, BskyListPurpose::ModList].into_iter().map(
                    |purpose| {
                        let bsky = ws.bsky_palette();
                        let active = ws.state.bsky_list_editor_purpose == purpose;
                        div()
                            .id(SharedString::from(format!("list-ed-purpose-{purpose:?}")))
                            .cursor_pointer()
                            .px(px(10.0))
                            .py(px(4.0))
                            .rounded_full()
                            .bg(if active {
                                rgb(bsky.primary_500)
                            } else {
                                rgb(bsky.bg_contrast_25)
                            })
                            .text_size(bsky.fs(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(if active {
                                0xFFFFFF
                            } else {
                                bsky.text_contrast_high
                            }))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.state.bsky_list_editor_purpose = purpose;
                                    cx.notify();
                                }),
                            )
                            .child(purpose.display_label(lang))
                    },
                )),
        )
        // Kind & Privacy/Pin toggles
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .children(kinds.into_iter().map(|k| {
                    let active = ed.kind == k;
                    div()
                        .id(SharedString::from(format!("list-ed-kind-{k:?}")))
                        .cursor_pointer()
                        .px(px(9.0))
                        .py(px(4.0))
                        .rounded_full()
                        .bg(if active {
                            rgb(pal.accent).into()
                        } else {
                            pal.service_pill_rgba()
                        })
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(if active {
                            pal.active_button_fg
                        } else {
                            pal.text_secondary
                        }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.state.list_editor.kind = k;
                                cx.notify();
                            }),
                        )
                        .child(list_kind_label(k, lang))
                }))
                .child(
                    div()
                        .id("list-ed-private-toggle")
                        .cursor_pointer()
                        .px(px(9.0))
                        .py(px(4.0))
                        .rounded_full()
                        .bg(if ed.is_private {
                            TdesktopThemePalette::rgba_with_alpha(0xF59E0B, 0.18)
                        } else {
                            pal.service_pill_rgba()
                        })
                        .text_size(px(11.0))
                        .text_color(rgb(if ed.is_private {
                            0xF59E0B
                        } else {
                            pal.text_secondary
                        }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.state.list_editor.is_private =
                                    !this.state.list_editor.is_private;
                                cx.notify();
                            }),
                        )
                        .child(if ed.is_private {
                            tr_str(lang, "私密列表", "Private")
                        } else {
                            tr_str(lang, "公开列表", "Public")
                        }),
                )
                .child(
                    div()
                        .id("list-ed-pinned-toggle")
                        .cursor_pointer()
                        .px(px(9.0))
                        .py(px(4.0))
                        .rounded_full()
                        .bg(if ed.is_pinned {
                            TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.16)
                        } else {
                            pal.service_pill_rgba()
                        })
                        .text_size(px(11.0))
                        .text_color(rgb(if ed.is_pinned {
                            pal.accent
                        } else {
                            pal.text_secondary
                        }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.state.list_editor.is_pinned =
                                    !this.state.list_editor.is_pinned;
                                cx.notify();
                            }),
                        )
                        .child(if ed.is_pinned {
                            tr_str(lang, "已置顶到导航", "Pinned to Nav")
                        } else {
                            tr_str(lang, "置顶到左侧导航", "Pin to Nav")
                        }),
                ),
        )
        // Quick Actor & Community Picker inside Editor
        .when(!known_actors.is_empty(), |col| {
            col.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(pal.text_secondary))
                            .child(tr_str(
                                lang,
                                "包含人类与 Bot 公民:",
                                "Include Humans & Bots:",
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(5.0))
                            .children(known_actors.iter().take(12).map(|a| {
                                let aid = a.actor_id.clone();
                                let selected = ed.member_actor_ids.iter().any(|x| x == &aid);
                                div()
                                    .id(SharedString::from(format!("list-ed-actor-{aid}")))
                                    .cursor_pointer()
                                    .px(px(8.0))
                                    .py(px(3.5))
                                    .rounded_full()
                                    .bg(if selected {
                                        rgb(pal.accent).into()
                                    } else {
                                        pal.service_pill_rgba()
                                    })
                                    .text_size(px(11.0))
                                    .text_color(rgb(if selected {
                                        pal.active_button_fg
                                    } else {
                                        pal.text_primary
                                    }))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            let vec = &mut this.state.list_editor.member_actor_ids;
                                            if let Some(pos) =
                                                vec.iter().position(|id| id == &aid)
                                            {
                                                vec.remove(pos);
                                            } else {
                                                vec.push(aid.clone());
                                            }
                                            cx.notify();
                                        }),
                                    )
                                    .child(format!("@{}", a.handle))
                            })),
                    ),
            )
        })
        .when(!comms.is_empty(), |col| {
            col.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(pal.text_secondary))
                            .child(tr_str(lang, "包含 c/ 社区:", "Include c/ Communities:")),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(5.0))
                            .children(comms.into_iter().take(12).map(|c| {
                                let slug = c.slug.clone();
                                let selected = ed
                                    .community_slugs
                                    .iter()
                                    .any(|s| s.eq_ignore_ascii_case(&slug));
                                div()
                                    .id(SharedString::from(format!("list-ed-comm-{slug}")))
                                    .cursor_pointer()
                                    .px(px(8.0))
                                    .py(px(3.5))
                                    .rounded_full()
                                    .bg(if selected {
                                        rgb(pal.accent).into()
                                    } else {
                                        pal.service_pill_rgba()
                                    })
                                    .text_size(px(11.0))
                                    .text_color(rgb(if selected {
                                        pal.active_button_fg
                                    } else {
                                        pal.text_primary
                                    }))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            let vec = &mut this.state.list_editor.community_slugs;
                                            if let Some(pos) = vec
                                                .iter()
                                                .position(|s| s.eq_ignore_ascii_case(&slug))
                                            {
                                                vec.remove(pos);
                                            } else {
                                                vec.push(slug.clone());
                                            }
                                            cx.notify();
                                        }),
                                    )
                                    .child(format!("c/{}", c.slug))
                            })),
                    ),
            )
        })
        .when_some(ed.error.clone(), |col, err| {
            col.child(
                div()
                    .text_size(px(11.5))
                    .text_color(rgb(pal.danger))
                    .child(err),
            )
        })
        .child(
            div()
                .id("list-editor-submit-btn")
                .cursor_pointer()
                .py(px(8.0))
                .rounded(px(9.0))
                .bg(rgb(pal.accent))
                .hover(move |s| s.bg(rgb(pal.accent_hover)))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(12.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(pal.active_button_fg))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.submit_list_editor(cx);
                    }),
                )
                .child(if is_edit {
                    tr_str(lang, "保存列表修改", "Save Changes")
                } else {
                    tr_str(lang, "创建列表", "Create List")
                }),
        )
}

fn render_lists_section(
    ws: &CommunityWorkspace,
    cx: &mut Context<CommunityWorkspace>,
) -> Div {
    let pal = ws.palette;
    let lang = ws.language_id.as_str();
    let lists = ws.state.lists.clone();
    let known_actors = collect_known_actors_for_list_picker(ws);
    let selected_id = ws
        .state
        .selected_list_id
        .clone()
        .or_else(|| lists.first().map(|l| l.list_id.clone()));
    let selected_list = selected_id
        .as_deref()
        .and_then(|id| lists.iter().find(|l| l.list_id == id).cloned());
    let active_actor_id = ws.state.active_actor_id.clone();

    div()
        .flex()
        .flex_col()
        .gap(px(12.0))
        .when(ws.state.list_editor_open, |col| {
            col.child(render_list_editor_card(ws, &known_actors, cx))
        })
        .when(lists.is_empty() && !ws.state.list_editor_open, |col| {
            col.child(render_empty_state(
                IconName::CommunityGlobe,
                tr_str(lang, "还没有自定义列表", "No lists or custom feeds yet"),
                tr_str(
                    lang,
                    "创建自定义列表，将你关注的人类、Bot 和 c/ 社区聚合成专属时间线！",
                    "Create a custom list to combine favorite Humans, Bots, and c/ communities into a dedicated feed.",
                ),
                &pal,
            ))
        })
        // Lists Directory Cards
        .when(!lists.is_empty(), |col| {
            col.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(7.0))
                    .children(lists.into_iter().map(|list| {
                        let is_selected = selected_id.as_deref() == Some(list.list_id.as_str());
                        let is_owner = list.owner_actor_id == active_actor_id
                            || ws.is_viewer_owned_actor(&list.owner_actor_id);
                        let lid_sel = list.list_id.clone();
                        let lid_pin = list.list_id.clone();
                        let lid_del = list.list_id.clone();
                        let lid_feed = list.list_id.clone();
                        let edit_list = list.clone();
                        let next_pin = !list.is_pinned;

                        div()
                            .id(SharedString::from(format!("bmk-list-{}", list.list_id)))
                            .cursor_pointer()
                            .p(px(11.0))
                            .rounded(px(11.0))
                            .bg(pal.card_surface_rgba())
                            .border_1()
                            .border_color(if is_selected {
                                rgb(pal.accent).into()
                            } else {
                                pal.hairline_border_rgba()
                            })
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.select_list_for_preview(lid_sel.clone(), cx);
                                }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .flex()
                                            .flex_wrap()
                                            .items_center()
                                            .gap(px(6.0))
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_size(px(13.5))
                                                    .font_weight(FontWeight::BOLD)
                                                    .text_color(rgb(pal.text_primary))
                                                    .child(list.name.clone()),
                                            )
                                            .child(
                                                div()
                                                    .px(px(7.0))
                                                    .py(px(1.5))
                                                    .rounded_full()
                                                    .bg(pal.service_pill_rgba())
                                                    .text_size(px(10.0))
                                                    .text_color(rgb(pal.text_secondary))
                                                    .child(list_kind_label(list.kind, lang)),
                                            )
                                            .child({
                                                let bsky = ws.bsky_palette();
                                                let purpose = ws
                                                    .state
                                                    .bsky_list_purposes_by_id
                                                    .get(&list.list_id)
                                                    .copied()
                                                    .unwrap_or(BskyListPurpose::CurateList);
                                                div()
                                                    .px(px(7.0))
                                                    .py(px(1.5))
                                                    .rounded_full()
                                                    .bg(if purpose == BskyListPurpose::ModList {
                                                        TdesktopThemePalette::rgba_with_alpha(
                                                            bsky.negative_500,
                                                            0.14,
                                                        )
                                                    } else {
                                                        rgb(bsky.primary_50).into()
                                                    })
                                                    .text_size(px(10.0))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(rgb(
                                                        if purpose == BskyListPurpose::ModList {
                                                            bsky.negative_500
                                                        } else {
                                                            bsky.primary_500
                                                        },
                                                    ))
                                                    .child(purpose.display_label(lang))
                                            })
                                            .when(list.is_private, |row| {
                                                row.child(tg_icon(
                                                    IconName::Lock,
                                                    11.0,
                                                    pal.text_secondary,
                                                ))
                                            })
                                            .when(list.is_pinned, |row| {
                                                row.child(tg_icon(IconName::Pin, 11.0, pal.accent))
                                            }),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(5.0))
                                            .flex_shrink_0()
                                            .child(
                                                div()
                                                    .id(SharedString::from(format!(
                                                        "list-open-feed-{}",
                                                        list.list_id
                                                    )))
                                                    .cursor_pointer()
                                                    .px(px(8.0))
                                                    .py(px(3.5))
                                                    .rounded_full()
                                                    .bg(TdesktopThemePalette::rgba_with_alpha(
                                                        pal.accent, 0.14,
                                                    ))
                                                    .text_size(px(10.5))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(rgb(pal.accent))
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(move |this, _, _, cx| {
                                                            cx.stop_propagation();
                                                            this.select_feed_tab(
                                                                FeedTab::List(lid_feed.clone()),
                                                                cx,
                                                            );
                                                        }),
                                                    )
                                                    .child(tr_str(lang, "在信息流打开", "Open in Feed")),
                                            )
                                            .when(is_owner, |row| {
                                                row.child(
                                                    div()
                                                        .id(SharedString::from(format!(
                                                            "list-pin-{}",
                                                            list.list_id
                                                        )))
                                                        .cursor_pointer()
                                                        .px(px(8.0))
                                                        .py(px(3.5))
                                                        .rounded_full()
                                                        .bg(pal.service_pill_rgba())
                                                        .text_size(px(10.5))
                                                        .text_color(rgb(if list.is_pinned {
                                                            pal.accent
                                                        } else {
                                                            pal.text_secondary
                                                        }))
                                                        .on_mouse_down(
                                                            MouseButton::Left,
                                                            cx.listener(move |this, _, _, cx| {
                                                                cx.stop_propagation();
                                                                this.toggle_list_pinned(
                                                                    lid_pin.clone(),
                                                                    next_pin,
                                                                    cx,
                                                                );
                                                            }),
                                                        )
                                                        .child(if list.is_pinned {
                                                            tr_str(lang, "取消置顶", "Unpin")
                                                        } else {
                                                            tr_str(lang, "置顶", "Pin")
                                                        }),
                                                )
                                                .child(
                                                    div()
                                                        .id(SharedString::from(format!(
                                                            "list-edit-{}",
                                                            list.list_id
                                                        )))
                                                        .cursor_pointer()
                                                        .px(px(8.0))
                                                        .py(px(3.5))
                                                        .rounded_full()
                                                        .bg(pal.service_pill_rgba())
                                                        .text_size(px(10.5))
                                                        .text_color(rgb(pal.text_primary))
                                                        .on_mouse_down(
                                                            MouseButton::Left,
                                                            cx.listener(move |this, _, _, cx| {
                                                                cx.stop_propagation();
                                                                this.open_edit_list_form(
                                                                    edit_list.clone(),
                                                                    cx,
                                                                );
                                                            }),
                                                        )
                                                        .child(tr_str(lang, "编辑", "Edit")),
                                                )
                                                .child(
                                                    div()
                                                        .id(SharedString::from(format!(
                                                            "list-del-{}",
                                                            list.list_id
                                                        )))
                                                        .cursor_pointer()
                                                        .px(px(8.0))
                                                        .py(px(3.5))
                                                        .rounded_full()
                                                        .bg(TdesktopThemePalette::rgba_with_alpha(
                                                            pal.danger, 0.14,
                                                        ))
                                                        .text_size(px(10.5))
                                                        .text_color(rgb(pal.danger))
                                                        .on_mouse_down(
                                                            MouseButton::Left,
                                                            cx.listener(move |this, _, _, cx| {
                                                                cx.stop_propagation();
                                                                this.delete_list_action(
                                                                    lid_del.clone(),
                                                                    cx,
                                                                );
                                                            }),
                                                        )
                                                        .child(tr_str(lang, "删除", "Delete")),
                                                )
                                            }),
                                    ),
                            )
                            .when(!list.description.trim().is_empty(), |card| {
                                card.child(
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(rgb(pal.text_secondary))
                                        .child(list.description.clone()),
                                )
                            })
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(rgb(pal.text_secondary))
                                    .child(format!(
                                        "{} {} · {} c/",
                                        list.member_actor_ids.len(),
                                        tr_str(lang, "位人类/Bot 成员", "actors"),
                                        list.community_slugs.len(),
                                    )),
                            )
                    })),
            )
        })
        // Selected List Membership Editor + Inline Live Timeline Stream
        .when_some(selected_list, |col, list| {
            col.child(render_selected_list_detail(ws, list, &known_actors, cx))
        })
}

fn render_selected_list_detail(
    ws: &CommunityWorkspace,
    list: CommunityListDto,
    known_actors: &[CommunityActorDto],
    cx: &mut Context<CommunityWorkspace>,
) -> Div {
    let pal = ws.palette;
    let lang = ws.language_id.as_str();
    let is_owner = list.owner_actor_id == ws.state.active_actor_id
        || ws.is_viewer_owned_actor(&list.owner_actor_id);
    let lid_open = list.list_id.clone();
    let base_url = ws.media_base_url.clone();
    let sorts = [
        (FeedSort::New, "最新", "New"),
        (FeedSort::Hot, "最热", "Hot"),
        (FeedSort::Top, "高赞", "Top"),
        (FeedSort::Algo, "推荐", "Algo"),
    ];
    let actor_filters = [
        (ActorFilter::AllCitizens, "全部", "All"),
        (ActorFilter::HumansOnly, "人类", "Humans"),
        (ActorFilter::BotsOnly, "Bots", "Bots"),
        (ActorFilter::HumanBotDebates, "辩论", "Debates"),
    ];

    div()
        .p(px(12.0))
        .rounded(px(12.0))
        .bg(pal.card_surface_rgba())
        .border_1()
        .border_color(pal.hairline_border_rgba())
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(pal.text_primary))
                        .child(format!(
                            "{}: {}",
                            tr_str(lang, "列表实时时间线", "List Timeline"),
                            list.name
                        )),
                )
                .child({
                    let bsky = ws.bsky_palette();
                    let purpose = ws
                        .state
                        .bsky_list_purposes_by_id
                        .get(&list.list_id)
                        .copied()
                        .unwrap_or(BskyListPurpose::CurateList);
                    let list_for_pin = list.clone();
                    let lid_mute = list.list_id.clone();
                    let lid_block = list.list_id.clone();
                    let is_muted_sub = ws.state.bsky_muted_modlist_ids.contains(&list.list_id);
                    let is_blocked_sub = ws.state.bsky_blocked_modlist_ids.contains(&list.list_id);
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.0))
                        .when(purpose == BskyListPurpose::ModList, |row| {
                            row.child(
                                div()
                                    .id("selected-modlist-mute-btn")
                                    .cursor_pointer()
                                    .px(px(10.0))
                                    .py(px(4.5))
                                    .rounded_full()
                                    .bg(rgb(if is_muted_sub {
                                        bsky.primary_500
                                    } else {
                                        bsky.bg_contrast_25
                                    }))
                                    .text_size(bsky.fs(11.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(if is_muted_sub {
                                        0xFFFFFF
                                    } else {
                                        bsky.text_contrast_high
                                    }))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.toggle_subscribe_modlist_mute(
                                                lid_mute.clone(),
                                                cx,
                                            );
                                        }),
                                    )
                                    .child(if is_muted_sub {
                                        tr_str(lang, "已订阅静音列表", "Mute List Active")
                                    } else {
                                        tr_str(lang, "订阅静音列表", "Subscribe to Mute List")
                                    }),
                            )
                            .child(
                                div()
                                    .id("selected-modlist-block-btn")
                                    .cursor_pointer()
                                    .px(px(10.0))
                                    .py(px(4.5))
                                    .rounded_full()
                                    .bg(if is_blocked_sub {
                                        rgb(bsky.negative_500).into()
                                    } else {
                                        TdesktopThemePalette::rgba_with_alpha(
                                            bsky.negative_500,
                                            0.14,
                                        )
                                    })
                                    .text_size(bsky.fs(11.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(if is_blocked_sub {
                                        0xFFFFFF
                                    } else {
                                        bsky.negative_500
                                    }))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.toggle_subscribe_modlist_block(
                                                lid_block.clone(),
                                                cx,
                                            );
                                        }),
                                    )
                                    .child(if is_blocked_sub {
                                        tr_str(lang, "已订阅拉黑列表", "Block List Active")
                                    } else {
                                        tr_str(lang, "订阅拉黑列表", "Subscribe to Block List")
                                    }),
                            )
                        })
                        .when(purpose != BskyListPurpose::ModList, |row| {
                            row.child(
                                div()
                                    .id("selected-list-pin-home-cta")
                                    .cursor_pointer()
                                    .px(px(10.0))
                                    .py(px(4.5))
                                    .rounded_full()
                                    .bg(rgb(bsky.primary_50))
                                    .text_size(bsky.fs(11.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(bsky.primary_500))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.pin_list_to_bsky_home(list_for_pin.clone(), cx);
                                        }),
                                    )
                                    .child(tr_str(lang, "+ 置顶至主页", "Pin to Home")),
                            )
                        })
                        .child(
                            div()
                                .id("selected-list-open-feed-cta")
                                .cursor_pointer()
                                .px(px(10.0))
                                .py(px(4.5))
                                .rounded_full()
                                .bg(rgb(bsky.primary_500))
                                .text_size(bsky.fs(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(0xFFFFFF))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.select_feed_tab(FeedTab::List(lid_open.clone()), cx);
                                    }),
                                )
                                .child(tr_str(lang, "在主信息流打开", "Open in Feed")),
                        )
                }),
        )
        // Interactive Membership Chips (Owner can add/remove Actors & c/ Communities inline!)
        .when(is_owner, |col| {
            let lid_a = list.list_id.clone();
            let lid_c = list.list_id.clone();
            let mem_actors = list.member_actor_ids.clone();
            let mem_comms = list.community_slugs.clone();
            let comms = ws.state.communities.clone();
            col.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(pal.text_secondary))
                            .child(tr_str(
                                lang,
                                "点击增减人类 / Bot 成员:",
                                "Toggle Human & Bot Members:",
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(5.0))
                            .children(known_actors.iter().take(12).map(|a| {
                                let in_list = mem_actors.iter().any(|id| id == &a.actor_id);
                                let l_id = lid_a.clone();
                                let a_id = a.actor_id.clone();
                                div()
                                    .id(SharedString::from(format!(
                                        "list-mem-actor-{}-{}",
                                        l_id, a.actor_id
                                    )))
                                    .cursor_pointer()
                                    .px(px(8.0))
                                    .py(px(3.5))
                                    .rounded_full()
                                    .bg(if in_list {
                                        rgb(pal.accent).into()
                                    } else {
                                        pal.service_pill_rgba()
                                    })
                                    .flex()
                                    .items_center()
                                    .gap(px(4.0))
                                    .text_size(px(11.0))
                                    .text_color(rgb(if in_list {
                                        pal.active_button_fg
                                    } else {
                                        pal.text_primary
                                    }))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.toggle_selected_list_actor(
                                                l_id.clone(),
                                                a_id.clone(),
                                                cx,
                                            );
                                        }),
                                    )
                                    .child(render_actor_avatar(
                                        &a.actor_id,
                                        &a.display_name,
                                        a.actor_kind,
                                        a.avatar_media_id.as_deref(),
                                        &a.avatar_shape,
                                        &a.avatar_color,
                                        16.0,
                                        pal.card_bg,
                                        &base_url,
                                        true,
                                        &pal,
                                    ))
                                    .child(format!(
                                        "{}@{}",
                                        if in_list { "✓ " } else { "+ " },
                                        a.handle
                                    ))
                            })),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(pal.text_secondary))
                            .child(tr_str(lang, "点击增减 c/ 社区:", "Toggle c/ Communities:")),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(5.0))
                            .children(comms.into_iter().take(12).map(|c| {
                                let in_list = mem_comms
                                    .iter()
                                    .any(|s| s.eq_ignore_ascii_case(&c.slug));
                                let l_id = lid_c.clone();
                                let slug = c.slug.clone();
                                div()
                                    .id(SharedString::from(format!("list-mem-comm-{l_id}-{slug}")))
                                    .cursor_pointer()
                                    .px(px(8.0))
                                    .py(px(3.5))
                                    .rounded_full()
                                    .bg(if in_list {
                                        rgb(pal.accent).into()
                                    } else {
                                        pal.service_pill_rgba()
                                    })
                                    .text_size(px(11.0))
                                    .text_color(rgb(if in_list {
                                        pal.active_button_fg
                                    } else {
                                        pal.text_primary
                                    }))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.toggle_selected_list_community(
                                                l_id.clone(),
                                                slug.clone(),
                                                cx,
                                            );
                                        }),
                                    )
                                    .child(format!(
                                        "{}c/{}",
                                        if in_list { "✓ " } else { "+ " },
                                        c.slug
                                    ))
                            })),
                    ),
            )
        })
        // Sort + Actor Filter Controls for Inline List Stream
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .child(
                    div()
                        .flex()
                        .gap(px(4.0))
                        .children(sorts.into_iter().map(|(s_val, zh, en)| {
                            let active = ws.state.list_feed_sort == s_val;
                            div()
                                .id(SharedString::from(format!("list-feed-sort-{en}")))
                                .cursor_pointer()
                                .px(px(8.0))
                                .py(px(3.5))
                                .rounded(px(7.0))
                                .bg(if active {
                                    TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.16)
                                } else {
                                    pal.service_pill_rgba()
                                })
                                .text_size(px(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(if active {
                                    pal.accent
                                } else {
                                    pal.text_secondary
                                }))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.set_list_feed_sort(s_val, cx);
                                    }),
                                )
                                .child(tr_str(lang, zh, en))
                        })),
                )
                .child(
                    div()
                        .flex()
                        .gap(px(4.0))
                        .children(actor_filters.into_iter().map(|(af, zh, en)| {
                            let active = ws.state.list_feed_actor_filter == af;
                            div()
                                .id(SharedString::from(format!("list-feed-actor-{en}")))
                                .cursor_pointer()
                                .px(px(8.0))
                                .py(px(3.5))
                                .rounded(px(7.0))
                                .bg(if active {
                                    TdesktopThemePalette::rgba_with_alpha(0x8B5CF6, 0.16)
                                } else {
                                    pal.service_pill_rgba()
                                })
                                .text_size(px(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(if active {
                                    0x8B5CF6
                                } else {
                                    pal.text_secondary
                                }))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.set_list_feed_actor_filter(af, cx);
                                    }),
                                )
                                .child(tr_str(lang, zh, en))
                        })),
                ),
        )
        // Live List Posts Stream
        .when(
            ws.state.list_feed_loading && ws.state.list_feed_items.is_empty(),
            |col| col.child(render_loading_skeleton(2, &pal)),
        )
        .when(
            !ws.state.list_feed_loading && ws.state.list_feed_items.is_empty(),
            |col| {
                col.child(render_empty_state(
                    IconName::CommunityGlobe,
                    tr_str(lang, "该列表暂无匹配帖子", "No posts in this list yet"),
                    tr_str(
                        lang,
                        "在上方勾选人类、Bot 成员或 c/ 社区，即可实时聚合他们的讨论。",
                        "Add Human/Bot members or c/ communities above to populate this custom feed.",
                    ),
                    &pal,
                ))
            },
        )
        .children(
            ws.state
                .list_feed_items
                .iter()
                .enumerate()
                .map(|(i, item)| render_post_card(ws, item, 1000 + i, cx)),
        )
}

fn render_feed_directory_row(
    ws: &CommunityWorkspace,
    entry: &BskyFeedDirectoryEntry,
    idx: usize,
    cx: &mut Context<CommunityWorkspace>,
) -> Stateful<Div> {
    let bsky = ws.bsky_palette();
    let lang = ws.language_id.as_str();
    let uri_open = entry.uri.clone();
    let name_open = entry.display_name.clone();
    let uri_pin = entry.uri.clone();
    let is_pinned = entry.is_pinned;

    div()
        .id(SharedString::from(format!("bsky-feed-dir-row-{idx}")))
        .p(px(12.0))
        .rounded(px(12.0))
        .bg(rgb(bsky.bg))
        .border_1()
        .border_color(rgb(bsky.border_contrast_low))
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
                        .id(SharedString::from(format!("bsky-feed-dir-open-{idx}")))
                        .cursor_pointer()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .items_center()
                        .gap(px(10.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.navigate_to(
                                    CommunityRoute::CustomFeed {
                                        uri: uri_open.clone(),
                                        display_name: name_open.clone(),
                                    },
                                    cx,
                                );
                            }),
                        )
                        .child(
                            div()
                                .w(px(36.0))
                                .h(px(36.0))
                                .rounded(px(9.0))
                                .bg(rgb(if entry.is_ai_bot_feed {
                                    bsky.labeler_purple
                                } else {
                                    bsky.primary_500
                                }))
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(tg_icon(
                                    if entry.is_ai_bot_feed {
                                        IconName::BotRobot
                                    } else {
                                        IconName::CommunityGlobe
                                    },
                                    17.0,
                                    0xFFFFFF,
                                )),
                        )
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
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(bsky.fs(14.0))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(rgb(bsky.text))
                                                .child(entry.display_name.clone()),
                                        )
                                        .when(entry.is_ai_bot_feed, |row| {
                                            row.child(
                                                div()
                                                    .px(px(6.0))
                                                    .py(px(1.0))
                                                    .rounded_full()
                                                    .bg(rgb(bsky.primary_50))
                                                    .text_size(bsky.fs(10.0))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(rgb(bsky.labeler_purple))
                                                    .child("AI-Bot Feed"),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(bsky.fs(11.5))
                                        .text_color(rgb(bsky.text_contrast_medium))
                                        .child(format!(
                                            "by @{} · {} {}",
                                            entry.creator_handle,
                                            format_compact_count(entry.like_count),
                                            tr_str(lang, "赞", "likes")
                                        )),
                                ),
                        ),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("bsky-feed-dir-pin-{idx}")))
                        .cursor_pointer()
                        .px(px(11.0))
                        .py(px(5.0))
                        .rounded_full()
                        .bg(rgb(if is_pinned {
                            bsky.bg_contrast_50
                        } else {
                            bsky.primary_500
                        }))
                        .text_size(bsky.fs(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(if is_pinned {
                            bsky.text_contrast_high
                        } else {
                            0xFFFFFF
                        }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.toggle_directory_feed_pinned(uri_pin.clone(), cx);
                            }),
                        )
                        .child(if is_pinned {
                            tr_str(lang, "已置顶", "Pinned")
                        } else {
                            tr_str(lang, "+ 置顶", "+ Pin")
                        }),
                ),
        )
        .when(!entry.description.trim().is_empty(), |card| {
            card.child(
                div()
                    .text_size(bsky.fs(12.5))
                    .text_color(rgb(bsky.text_contrast_high))
                    .child(entry.description.clone()),
            )
        })
}

fn render_bsky_feeds_directory_section(
    ws: &CommunityWorkspace,
    cx: &mut Context<CommunityWorkspace>,
) -> Div {
    let bsky = ws.bsky_palette();
    let lang = ws.language_id.as_str();
    let entries = if ws.state.bsky_feeds_directory.is_empty() {
        default_bsky_feeds_directory()
    } else {
        ws.state.bsky_feeds_directory.clone()
    };
    let has_ai_bot_feeds = feeds_directory_has_ai_bot_feeds(&entries);
    let ai_bot_feeds: Vec<_> = entries.iter().filter(|e| e.is_ai_bot_feed).cloned().collect();
    let general_feeds: Vec<_> = entries.iter().filter(|e| !e.is_ai_bot_feed).cloned().collect();

    div()
        .flex()
        .flex_col()
        .gap(px(12.0))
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
                                .text_size(bsky.fs(14.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(bsky.text))
                                .child(tr_str(
                                    lang,
                                    "自定义算法信息流 (ATProto Feed Generators)",
                                    "Discover New Feeds",
                                )),
                        )
                        .child(
                            div()
                                .text_size(bsky.fs(12.0))
                                .text_color(rgb(bsky.text_contrast_medium))
                                .child(tr_str(
                                    lang,
                                    "置顶自定义信息流和 AI Bot 信息流，或注册新的 app.bsky.feed.generator",
                                    "Pin algorithmic & AI-Bot feeds to Home, or register a custom app.bsky.feed.generator.",
                                )),
                        ),
                )
                .child(
                    div()
                        .id("bsky-feeds-manage-saved-btn")
                        .cursor_pointer()
                        .px(px(11.0))
                        .py(px(6.0))
                        .rounded_full()
                        .bg(rgb(bsky.bg))
                        .border_1()
                        .border_color(rgb(bsky.border_contrast_low))
                        .text_size(bsky.fs(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(bsky.primary_500))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.set_bookmarks_section(BookmarksListsSection::SavedFeeds, cx);
                            }),
                        )
                        .child(tr_str(lang, "排序管理", "Manage Saved")),
                ),
        )
        .when(has_ai_bot_feeds, |col| {
            col.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(tg_icon(IconName::BotRobot, 15.0, bsky.labeler_purple))
                            .child(
                                div()
                                    .text_size(bsky.fs(13.5))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(bsky.text))
                                    .child(tr_str(
                                        lang,
                                        "AI-Bot 专属信息流",
                                        "AI-Bot Feeds",
                                    )),
                            ),
                    )
                    .children(
                        ai_bot_feeds
                            .iter()
                            .enumerate()
                            .map(|(i, e)| render_feed_directory_row(ws, e, i, cx)),
                    ),
            )
        })
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(bsky.fs(13.5))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(bsky.text))
                        .child(tr_str(lang, "推荐信息流", "Suggested Feeds")),
                )
                .children(
                    general_feeds
                        .iter()
                        .enumerate()
                        .map(|(i, e)| render_feed_directory_row(ws, e, 100 + i, cx)),
                ),
        )
}

fn render_bsky_saved_feeds_section(
    ws: &CommunityWorkspace,
    cx: &mut Context<CommunityWorkspace>,
) -> Div {
    let bsky = ws.bsky_palette();
    let lang = ws.language_id.as_str();
    let editor = &ws.state.bsky_saved_feeds_editor;
    let has_invalid = editor.has_invalid_feeds_notice();
    let invalid_count = editor.invalid_count();
    let can_save = editor.can_save();
    let row_count = editor.rows.len();

    div()
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(
            div()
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
                                .text_size(bsky.fs(14.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(bsky.text))
                                .child(tr_str(lang, "已保存信息流排序", "Saved Feeds")),
                        )
                        .child(
                            div()
                                .text_size(bsky.fs(11.5))
                                .text_color(rgb(bsky.text_contrast_medium))
                                .child(tr_str(
                                    lang,
                                    "调整主页标签栏顺序、置顶状态或移除不再使用的信息流",
                                    "Reorder pinned feeds, toggle Home pins, or remove stale entries.",
                                )),
                        ),
                )
                .child(
                    div()
                        .id("saved-feeds-save-btn")
                        .when(can_save, |el| el.cursor_pointer())
                        .when(!can_save, |el| el.opacity(0.45))
                        .px(px(14.0))
                        .py(px(7.0))
                        .rounded_full()
                        .bg(rgb(bsky.primary_500))
                        .text_size(bsky.fs(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(0xFFFFFF))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                if can_save {
                                    this.save_bsky_saved_feeds(cx);
                                }
                            }),
                        )
                        .child(tr_str(lang, "保存更改", "Save changes")),
                ),
        )
        .when(has_invalid, |col| {
            col.child(
                div()
                    .id("saved-feeds-invalid-notice")
                    .p(px(11.0))
                    .rounded(px(10.0))
                    .bg(TdesktopThemePalette::rgba_with_alpha(
                        bsky.negative_500,
                        0.12,
                    ))
                    .border_1()
                    .border_color(rgb(bsky.negative_500))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .text_size(bsky.fs(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(bsky.negative_500))
                            .child(if lang.starts_with("zh") {
                                format!(
                                    "检测到 {invalid_count} 个已失效信息流 (InvalidFeedsNotice)。请先移除失效项后再保存。"
                                )
                            } else {
                                format!(
                                    "{invalid_count} saved feed(s) are no longer available. Remove invalid feeds to enable Save changes."
                                )
                            }),
                    )
                    .child(
                        div()
                            .id("saved-feeds-clear-invalid-btn")
                            .cursor_pointer()
                            .px(px(10.0))
                            .py(px(4.5))
                            .rounded_full()
                            .bg(rgb(bsky.negative_500))
                            .text_size(bsky.fs(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xFFFFFF))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.remove_all_invalid_saved_feeds(cx);
                                }),
                            )
                            .child(tr_str(lang, "一键移除", "Remove invalid")),
                    ),
            )
        })
        .children(editor.rows.iter().enumerate().map(|(idx, row)| {
            let can_up = idx > 0;
            let can_down = idx + 1 < row_count;
            let is_pinned = row.pinned;
            let is_valid = row.is_valid;
            div()
                .id(SharedString::from(format!("saved-feed-row-{idx}")))
                .h(px(BSKY_SAVED_FEEDS_ROW_HEIGHT_PX))
                .px(px(12.0))
                .rounded(px(10.0))
                .bg(if is_valid {
                    rgb(bsky.bg).into()
                } else {
                    TdesktopThemePalette::rgba_with_alpha(bsky.negative_500, 0.10)
                })
                .border_1()
                .border_color(rgb(if is_valid {
                    bsky.border_contrast_low
                } else {
                    bsky.negative_500
                }))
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
                        .gap(px(10.0))
                        .child(
                            div()
                                .text_size(bsky.fs(13.0))
                                .text_color(rgb(bsky.text_contrast_low))
                                .child("⋮⋮"),
                        )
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
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(bsky.fs(13.5))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(rgb(bsky.text))
                                                .child(row.display_name.clone()),
                                        )
                                        .when(!is_valid, |r| {
                                            r.child(
                                                div()
                                                    .px(px(6.0))
                                                    .py(px(1.0))
                                                    .rounded_full()
                                                    .bg(rgb(bsky.negative_500))
                                                    .text_size(bsky.fs(9.5))
                                                    .font_weight(FontWeight::BOLD)
                                                    .text_color(rgb(0xFFFFFF))
                                                    .child("Invalid"),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(bsky.fs(11.0))
                                        .text_color(rgb(bsky.text_contrast_low))
                                        .child(row.uri.clone()),
                                ),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .flex_shrink_0()
                        .child(
                            div()
                                .id(SharedString::from(format!("saved-feed-up-{idx}")))
                                .when(can_up, |el| el.cursor_pointer())
                                .when(!can_up, |el| el.opacity(0.35))
                                .px(px(7.0))
                                .py(px(4.0))
                                .rounded(px(6.0))
                                .bg(rgb(bsky.bg_contrast_25))
                                .text_size(bsky.fs(11.5))
                                .text_color(rgb(bsky.text_contrast_high))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.move_saved_feed_up(idx, cx);
                                    }),
                                )
                                .child("↑"),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("saved-feed-down-{idx}")))
                                .when(can_down, |el| el.cursor_pointer())
                                .when(!can_down, |el| el.opacity(0.35))
                                .px(px(7.0))
                                .py(px(4.0))
                                .rounded(px(6.0))
                                .bg(rgb(bsky.bg_contrast_25))
                                .text_size(bsky.fs(11.5))
                                .text_color(rgb(bsky.text_contrast_high))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.move_saved_feed_down(idx, cx);
                                    }),
                                )
                                .child("↓"),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("saved-feed-pin-{idx}")))
                                .cursor_pointer()
                                .px(px(9.0))
                                .py(px(4.0))
                                .rounded_full()
                                .bg(rgb(if is_pinned {
                                    bsky.primary_50
                                } else {
                                    bsky.bg_contrast_25
                                }))
                                .text_size(bsky.fs(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(if is_pinned {
                                    bsky.primary_500
                                } else {
                                    bsky.text_contrast_medium
                                }))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.toggle_saved_feed_pinned(idx, cx);
                                    }),
                                )
                                .child(if is_pinned {
                                    tr_str(lang, "已置顶", "Pinned")
                                } else {
                                    tr_str(lang, "置顶", "Pin")
                                }),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("saved-feed-rm-{idx}")))
                                .cursor_pointer()
                                .px(px(8.0))
                                .py(px(4.0))
                                .rounded_full()
                                .bg(TdesktopThemePalette::rgba_with_alpha(
                                    bsky.negative_500,
                                    0.14,
                                ))
                                .text_size(bsky.fs(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(bsky.negative_500))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.remove_saved_feed_row(idx, cx);
                                    }),
                                )
                                .child("×"),
                        ),
                )
        }))
}

fn render_bsky_starter_packs_section(
    ws: &CommunityWorkspace,
    cx: &mut Context<CommunityWorkspace>,
) -> Div {
    let bsky = ws.bsky_palette();
    let lang = ws.language_id.as_str();
    let packs = ws.state.bsky_starter_packs.clone();

    div()
        .flex()
        .flex_col()
        .gap(px(10.0))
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
                                .text_size(bsky.fs(14.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(bsky.text))
                                .child(tr_str(lang, "Bluesky 新手包 (Starter Packs)", "Starter Packs")),
                        )
                        .child(
                            div()
                                .text_size(bsky.fs(12.0))
                                .text_color(rgb(bsky.text_contrast_medium))
                                .child(format!(
                                    "{} (default {BSKY_STARTER_PACK_DEFAULT_SIZE}, max {BSKY_STARTER_PACK_MAX_SIZE}, <= {BSKY_STARTER_PACK_MAX_FEEDS} feeds)",
                                    tr_str(
                                        lang,
                                        "一键关注精选人类与 AI Bot 账号及信息流",
                                        "Follow curated Humans, AI Bots, and custom feeds in one click"
                                    )
                                )),
                        ),
                ),
        )
        .children(packs.into_iter().enumerate().map(|(i, pack)| {
            let uri_open = pack.uri.clone();
            let uri_follow = pack.uri.clone();
            let followed = pack.followed_all;
            div()
                .id(SharedString::from(format!("bsky-pack-card-{i}")))
                .p(px(13.0))
                .rounded(px(12.0))
                .bg(rgb(bsky.bg))
                .border_1()
                .border_color(rgb(bsky.border_contrast_low))
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .id(SharedString::from(format!("bsky-pack-open-{i}")))
                                .cursor_pointer()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.navigate_to(
                                            CommunityRoute::StarterPack(uri_open.clone()),
                                            cx,
                                        );
                                    }),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(bsky.fs(14.5))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(rgb(bsky.text))
                                        .child(pack.name.clone()),
                                )
                                .child(
                                    div()
                                        .text_size(bsky.fs(11.5))
                                        .text_color(rgb(bsky.text_contrast_medium))
                                        .child(format!(
                                            "by @{} · {} accounts · {} feeds",
                                            pack.creator_handle,
                                            pack.member_dids.len(),
                                            pack.feed_uris.len()
                                        )),
                                ),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("bsky-pack-follow-all-{i}")))
                                .cursor_pointer()
                                .px(px(12.0))
                                .py(px(6.0))
                                .rounded_full()
                                .bg(rgb(if followed {
                                    bsky.bg_contrast_50
                                } else {
                                    bsky.primary_500
                                }))
                                .text_size(bsky.fs(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(if followed {
                                    bsky.text_contrast_high
                                } else {
                                    0xFFFFFF
                                }))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.follow_all_starter_pack_members(
                                            uri_follow.clone(),
                                            cx,
                                        );
                                    }),
                                )
                                .child(if followed {
                                    tr_str(lang, "✓ 已全部关注", "✓ Following All")
                                } else {
                                    tr_str(lang, "一键关注全部", "Follow All")
                                }),
                        ),
                )
                .when(!pack.description.trim().is_empty(), |card| {
                    card.child(
                        div()
                            .text_size(bsky.fs(12.5))
                            .text_color(rgb(bsky.text_contrast_high))
                            .child(pack.description),
                    )
                })
        }))
}

/// Centered modal for registering a custom ATProto `app.bsky.feed.generator` record (`BSKY-F28`).
pub fn render_custom_feed_register_modal(
    ws: &CommunityWorkspace,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let bsky = ws.bsky_palette();
    let lang = ws.language_id.as_str();
    let draft = &ws.state.bsky_custom_feed_draft;
    let did_foc = ws.state.active_input == ActiveCommunityInput::CustomFeedServiceDid;
    let rkey_foc = ws.state.active_input == ActiveCommunityInput::CustomFeedRkey;
    let name_foc = ws.state.active_input == ActiveCommunityInput::CustomFeedDisplayName;
    let desc_foc = ws.state.active_input == ActiveCommunityInput::CustomFeedDesc;
    let name_g = grapheme_len(draft.display_name.trim());
    let desc_g = grapheme_len(draft.description.trim());
    let validation_preview = validate_bsky_custom_feed_registration(draft);

    div()
        .id("bsky-custom-feed-register-backdrop")
        .absolute()
        .inset_0()
        .occlude()
        .bg(macos_modal_backdrop_rgba(pal))
        .flex()
        .items_center()
        .justify_center()
        .p(px(18.0))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                cx.stop_propagation();
                this.close_custom_feed_register_modal(cx);
            }),
        )
        .child(
            macos_modal_card("bsky-custom-feed-register-card", pal)
                .w(px(520.0))
                .p(px(18.0))
                .flex()
                .flex_col()
                .gap(px(10.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(bsky.fs(15.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(bsky.text))
                                .child(tr_str(
                                    lang,
                                    "注册自定义信息流 (app.bsky.feed.generator)",
                                    "Register Custom Feed Generator",
                                )),
                        )
                        .child(
                            div()
                                .id("custom-feed-reg-close")
                                .cursor_pointer()
                                .px(px(8.0))
                                .py(px(3.0))
                                .rounded_full()
                                .bg(rgb(bsky.bg_contrast_25))
                                .text_size(bsky.fs(11.5))
                                .text_color(rgb(bsky.text_contrast_medium))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.close_custom_feed_register_modal(cx);
                                    }),
                                )
                                .child("×"),
                        ),
                )
                .child(
                    div()
                        .id("custom-feed-service-did-input")
                        .cursor_text()
                        .p(px(8.0))
                        .rounded(px(8.0))
                        .bg(rgb(pal.input_bg))
                        .border_1()
                        .border_color(if did_foc {
                            rgb(bsky.primary_500)
                        } else {
                            rgb(bsky.border_contrast_low)
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.state
                                    .focus_input(ActiveCommunityInput::CustomFeedServiceDid);
                                cx.notify();
                            }),
                        )
                        .child(render_input_display(
                            &draft.service_did,
                            if did_foc {
                                ws.state.ime_preedit.as_deref()
                            } else {
                                None
                            },
                            "Service DID (e.g. did:web:feed.example.com)",
                            did_foc,
                            &pal,
                        )),
                )
                .child(
                    div()
                        .id("custom-feed-rkey-input")
                        .cursor_text()
                        .p(px(8.0))
                        .rounded(px(8.0))
                        .bg(rgb(pal.input_bg))
                        .border_1()
                        .border_color(if rkey_foc {
                            rgb(bsky.primary_500)
                        } else {
                            rgb(bsky.border_contrast_low)
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.state.focus_input(ActiveCommunityInput::CustomFeedRkey);
                                cx.notify();
                            }),
                        )
                        .child(render_input_display(
                            &draft.rkey,
                            if rkey_foc {
                                ws.state.ime_preedit.as_deref()
                            } else {
                                None
                            },
                            "Record key / slug (e.g. rust-bots)",
                            rkey_foc,
                            &pal,
                        )),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            div()
                                .id("custom-feed-name-input")
                                .cursor_text()
                                .p(px(8.0))
                                .rounded(px(8.0))
                                .bg(rgb(pal.input_bg))
                                .border_1()
                                .border_color(if name_foc {
                                    rgb(bsky.primary_500)
                                } else {
                                    rgb(bsky.border_contrast_low)
                                })
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.state
                                            .focus_input(ActiveCommunityInput::CustomFeedDisplayName);
                                        cx.notify();
                                    }),
                                )
                                .child(render_input_display(
                                    &draft.display_name,
                                    if name_foc {
                                        ws.state.ime_preedit.as_deref()
                                    } else {
                                        None
                                    },
                                    "Display name (1..=24 graphemes)",
                                    name_foc,
                                    &pal,
                                )),
                        )
                        .child(
                            div()
                                .text_size(bsky.fs(10.5))
                                .text_color(rgb(if name_g > 24 {
                                    bsky.negative_500
                                } else {
                                    bsky.text_contrast_low
                                }))
                                .child(format!("{name_g} / 24 graphemes")),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            div()
                                .id("custom-feed-desc-input")
                                .cursor_text()
                                .min_h(px(54.0))
                                .p(px(8.0))
                                .rounded(px(8.0))
                                .bg(rgb(pal.input_bg))
                                .border_1()
                                .border_color(if desc_foc {
                                    rgb(bsky.primary_500)
                                } else {
                                    rgb(bsky.border_contrast_low)
                                })
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.state.focus_input(ActiveCommunityInput::CustomFeedDesc);
                                        cx.notify();
                                    }),
                                )
                                .child(render_input_display(
                                    &draft.description,
                                    if desc_foc {
                                        ws.state.ime_preedit.as_deref()
                                    } else {
                                        None
                                    },
                                    "Description (optional, <= 300 graphemes)",
                                    desc_foc,
                                    &pal,
                                )),
                        )
                        .child(
                            div()
                                .text_size(bsky.fs(10.5))
                                .text_color(rgb(if desc_g > 300 {
                                    bsky.negative_500
                                } else {
                                    bsky.text_contrast_low
                                }))
                                .child(format!("{desc_g} / 300 graphemes")),
                        ),
                )
                .child(
                    div()
                        .id("custom-feed-accepts-interactions")
                        .cursor_pointer()
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(8.0))
                        .bg(rgb(if draft.accepts_interactions {
                            bsky.primary_50
                        } else {
                            bsky.bg_contrast_25
                        }))
                        .text_size(bsky.fs(12.0))
                        .text_color(rgb(if draft.accepts_interactions {
                            bsky.primary_500
                        } else {
                            bsky.text_contrast_high
                        }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.state.bsky_custom_feed_draft.accepts_interactions =
                                    !this.state.bsky_custom_feed_draft.accepts_interactions;
                                cx.notify();
                            }),
                        )
                        .child(if draft.accepts_interactions {
                            tr_str(
                                lang,
                                "✓ 启用互动信号反馈 (acceptsInteractions)",
                                "✓ Accepts feed interactions (Show more / Show less)",
                            )
                        } else {
                            tr_str(
                                lang,
                                "启用互动信号反馈 (acceptsInteractions)",
                                "Enable feed interactions (acceptsInteractions)",
                            )
                        }),
                )
                .when_some(
                    validation_preview.as_ref().ok().cloned(),
                    |col, canonical_uri| {
                        col.child(
                            div()
                                .px(px(8.0))
                                .py(px(5.0))
                                .rounded(px(7.0))
                                .bg(rgb(bsky.bg_contrast_25))
                                .text_size(bsky.fs(11.0))
                                .text_color(rgb(bsky.positive_500))
                                .child(format!("AT-URI: {canonical_uri}")),
                        )
                    },
                )
                .when_some(ws.state.bsky_custom_feed_error.clone(), |col, err| {
                    col.child(
                        div()
                            .text_size(bsky.fs(11.5))
                            .text_color(rgb(bsky.negative_500))
                            .child(err),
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
                                "custom-feed-reg-cancel",
                                tr_str(lang, "取消", "Cancel"),
                                pal,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.close_custom_feed_register_modal(cx);
                                }),
                            ),
                        )
                        .child(
                            macos_primary_pill_btn(
                                "custom-feed-reg-submit",
                                tr_str(lang, "发布并置顶信息流", "Register & Pin"),
                                pal,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.submit_custom_feed_registration(cx);
                                }),
                            ),
                        ),
                ),
        )
        .into_any_element()
}

/// Centered 3-step Bluesky Starter Pack Creation Wizard modal (`BSKY-F28`).
pub fn render_starter_pack_wizard_modal(
    ws: &CommunityWorkspace,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let bsky = ws.bsky_palette();
    let lang = ws.language_id.as_str();
    let wiz = &ws.state.bsky_starter_pack_wizard;
    let step = wiz.step;
    let step_idx = wiz.step_index();
    let name_foc = ws.state.active_input == ActiveCommunityInput::StarterPackName;
    let desc_foc = ws.state.active_input == ActiveCommunityInput::StarterPackDesc;
    let known_actors = collect_known_actors_for_list_picker(ws);
    let feeds = if ws.state.bsky_feeds_directory.is_empty() {
        default_bsky_feeds_directory()
    } else {
        ws.state.bsky_feeds_directory.clone()
    };

    div()
        .id("bsky-starter-pack-wizard-backdrop")
        .absolute()
        .inset_0()
        .occlude()
        .bg(macos_modal_backdrop_rgba(pal))
        .flex()
        .items_center()
        .justify_center()
        .p(px(18.0))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                cx.stop_propagation();
                this.close_starter_pack_wizard_modal(cx);
            }),
        )
        .child(
            macos_modal_card("bsky-starter-pack-wizard-card", pal)
                .w(px(540.0))
                .p(px(18.0))
                .flex()
                .flex_col()
                .gap(px(11.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(bsky.fs(15.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(bsky.text))
                                .child(format!(
                                    "{} ({step_idx}/{BSKY_STARTER_PACK_WIZARD_STEPS})",
                                    tr_str(lang, "创建新手包", "Create Starter Pack")
                                )),
                        )
                        .child(
                            div()
                                .id("sp-wiz-close")
                                .cursor_pointer()
                                .px(px(8.0))
                                .py(px(3.0))
                                .rounded_full()
                                .bg(rgb(bsky.bg_contrast_25))
                                .text_size(bsky.fs(11.5))
                                .text_color(rgb(bsky.text_contrast_medium))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.close_starter_pack_wizard_modal(cx);
                                    }),
                                )
                                .child("×"),
                        ),
                )
                // 3-Step Indicator Bar
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .children(BskyStarterPackWizardStep::ALL.into_iter().map(|s| {
                            let active = s == step;
                            let done = (s as usize) < step_idx;
                            let lbl = match s {
                                BskyStarterPackWizardStep::StepDetails => {
                                    tr_str(lang, "1. 基本信息", "1. Details")
                                }
                                BskyStarterPackWizardStep::StepProfiles => {
                                    tr_str(lang, "2. 选择账号", "2. Profiles")
                                }
                                BskyStarterPackWizardStep::StepFeeds => {
                                    tr_str(lang, "3. 附加信息流", "3. Feeds")
                                }
                            };
                            div()
                                .flex_1()
                                .py(px(5.0))
                                .px(px(8.0))
                                .rounded_full()
                                .bg(rgb(if active {
                                    bsky.primary_500
                                } else if done {
                                    bsky.primary_50
                                } else {
                                    bsky.bg_contrast_25
                                }))
                                .text_center()
                                .text_size(bsky.fs(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(if active {
                                    0xFFFFFF
                                } else if done {
                                    bsky.primary_500
                                } else {
                                    bsky.text_contrast_medium
                                }))
                                .child(lbl)
                        })),
                )
                // Step 1: Details
                .when(step == BskyStarterPackWizardStep::StepDetails, |col| {
                    let name_g = grapheme_len(wiz.name.trim());
                    let desc_g = grapheme_len(wiz.description.trim());
                    col.child(
                        div()
                            .id("sp-wiz-name-input")
                            .cursor_text()
                            .p(px(8.0))
                            .rounded(px(8.0))
                            .bg(rgb(pal.input_bg))
                            .border_1()
                            .border_color(if name_foc {
                                rgb(bsky.primary_500)
                            } else {
                                rgb(bsky.border_contrast_low)
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.state
                                        .focus_input(ActiveCommunityInput::StarterPackName);
                                    cx.notify();
                                }),
                            )
                            .child(render_input_display(
                                &wiz.name,
                                if name_foc {
                                    ws.state.ime_preedit.as_deref()
                                } else {
                                    None
                                },
                                "Starter pack name (1..=50 graphemes)",
                                name_foc,
                                &pal,
                            )),
                    )
                    .child(
                        div()
                            .text_size(bsky.fs(10.5))
                            .text_color(rgb(bsky.text_contrast_low))
                            .child(format!("{name_g} / 50 graphemes")),
                    )
                    .child(
                        div()
                            .id("sp-wiz-desc-input")
                            .cursor_text()
                            .min_h(px(64.0))
                            .p(px(8.0))
                            .rounded(px(8.0))
                            .bg(rgb(pal.input_bg))
                            .border_1()
                            .border_color(if desc_foc {
                                rgb(bsky.primary_500)
                            } else {
                                rgb(bsky.border_contrast_low)
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.state
                                        .focus_input(ActiveCommunityInput::StarterPackDesc);
                                    cx.notify();
                                }),
                            )
                            .child(render_input_display(
                                &wiz.description,
                                if desc_foc {
                                    ws.state.ime_preedit.as_deref()
                                } else {
                                    None
                                },
                                "Description (optional, <= 300 graphemes)",
                                desc_foc,
                                &pal,
                            )),
                    )
                    .child(
                        div()
                            .text_size(bsky.fs(10.5))
                            .text_color(rgb(bsky.text_contrast_low))
                            .child(format!("{desc_g} / 300 graphemes")),
                    )
                })
                // Step 2: Profiles + Target Size (150 default, 500 max)
                .when(step == BskyStarterPackWizardStep::StepProfiles, |col| {
                    let selected_dids = wiz.selected_member_dids.clone();
                    let target_size = wiz.target_size;
                    col.child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_size(bsky.fs(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(bsky.text))
                                    .child(format!(
                                        "{}: {} / {target_size} (max {BSKY_STARTER_PACK_MAX_SIZE})",
                                        tr_str(lang, "已选账号", "Selected"),
                                        selected_dids.len()
                                    )),
                            )
                            .child(
                                div()
                                    .flex()
                                    .gap(px(4.0))
                                    .children([50usize, BSKY_STARTER_PACK_DEFAULT_SIZE, BSKY_STARTER_PACK_MAX_SIZE].into_iter().map(|sz| {
                                        let active = target_size == sz;
                                        div()
                                            .id(SharedString::from(format!("sp-wiz-size-{sz}")))
                                            .cursor_pointer()
                                            .px(px(8.0))
                                            .py(px(3.0))
                                            .rounded_full()
                                            .bg(rgb(if active {
                                                bsky.primary_500
                                            } else {
                                                bsky.bg_contrast_25
                                            }))
                                            .text_size(bsky.fs(10.5))
                                            .text_color(rgb(if active {
                                                0xFFFFFF
                                            } else {
                                                bsky.text_contrast_high
                                            }))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    let _ = this
                                                        .state
                                                        .bsky_starter_pack_wizard
                                                        .set_target_size(sz);
                                                    cx.notify();
                                                }),
                                            )
                                            .child(format!("{sz}"))
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(6.0))
                            .children(known_actors.iter().take(16).map(|a| {
                                let did = format!("did:plc:{}", a.actor_id.replace(':', ""));
                                let selected = selected_dids.iter().any(|d| d == &did);
                                let did_toggle = did.clone();
                                div()
                                    .id(SharedString::from(format!("sp-wiz-actor-{}", a.actor_id)))
                                    .cursor_pointer()
                                    .px(px(9.0))
                                    .py(px(4.5))
                                    .rounded_full()
                                    .bg(rgb(if selected {
                                        bsky.primary_500
                                    } else {
                                        bsky.bg_contrast_25
                                    }))
                                    .text_size(bsky.fs(11.5))
                                    .text_color(rgb(if selected {
                                        0xFFFFFF
                                    } else {
                                        bsky.text_contrast_high
                                    }))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            let list = &mut this
                                                .state
                                                .bsky_starter_pack_wizard
                                                .selected_member_dids;
                                            if let Some(pos) =
                                                list.iter().position(|d| d == &did_toggle)
                                            {
                                                list.remove(pos);
                                            } else if list.len() < BSKY_STARTER_PACK_MAX_SIZE {
                                                list.push(did_toggle.clone());
                                            }
                                            cx.notify();
                                        }),
                                    )
                                    .child(format!(
                                        "{}@{}",
                                        if selected { "✓ " } else { "+ " },
                                        a.handle
                                    ))
                            })),
                    )
                })
                // Step 3: Custom Feeds (0..=3)
                .when(step == BskyStarterPackWizardStep::StepFeeds, |col| {
                    let selected_feeds = wiz.selected_feed_uris.clone();
                    col.child(
                        div()
                            .text_size(bsky.fs(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(bsky.text))
                            .child(format!(
                                "{} ({} / {BSKY_STARTER_PACK_MAX_FEEDS})",
                                tr_str(lang, "选择附加自定义信息流", "Attach up to 3 custom feeds"),
                                selected_feeds.len()
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .children(feeds.into_iter().enumerate().map(|(i, f)| {
                                let selected = selected_feeds.iter().any(|u| u == &f.uri);
                                let f_uri = f.uri.clone();
                                div()
                                    .id(SharedString::from(format!("sp-wiz-feed-{i}")))
                                    .cursor_pointer()
                                    .px(px(10.0))
                                    .py(px(7.0))
                                    .rounded(px(8.0))
                                    .bg(rgb(if selected {
                                        bsky.primary_50
                                    } else {
                                        bsky.bg_contrast_25
                                    }))
                                    .border_1()
                                    .border_color(rgb(if selected {
                                        bsky.primary_500
                                    } else {
                                        bsky.border_contrast_low
                                    }))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            let cur = &mut this
                                                .state
                                                .bsky_starter_pack_wizard
                                                .selected_feed_uris;
                                            if let Some(pos) =
                                                cur.iter().position(|u| u == &f_uri)
                                            {
                                                cur.remove(pos);
                                                this.state.bsky_starter_pack_wizard_error = None;
                                            } else if let Err(err) = this
                                                .state
                                                .bsky_starter_pack_wizard
                                                .add_feed(f_uri.clone())
                                            {
                                                this.state.bsky_starter_pack_wizard_error =
                                                    Some(err);
                                            } else {
                                                this.state.bsky_starter_pack_wizard_error = None;
                                            }
                                            cx.notify();
                                        }),
                                    )
                                    .child(
                                        div()
                                            .text_size(bsky.fs(12.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(bsky.text))
                                            .child(f.display_name),
                                    )
                                    .child(
                                        div()
                                            .text_size(bsky.fs(11.0))
                                            .text_color(rgb(if selected {
                                                bsky.primary_500
                                            } else {
                                                bsky.text_contrast_medium
                                            }))
                                            .child(if selected { "✓ Selected" } else { "+ Add" }),
                                    )
                            })),
                    )
                })
                .when_some(ws.state.bsky_starter_pack_wizard_error.clone(), |col, err| {
                    col.child(
                        div()
                            .text_size(bsky.fs(11.5))
                            .text_color(rgb(bsky.negative_500))
                            .child(err),
                    )
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            macos_secondary_pill_btn(
                                "sp-wiz-back",
                                if step == BskyStarterPackWizardStep::StepDetails {
                                    tr_str(lang, "取消", "Cancel")
                                } else {
                                    tr_str(lang, "上一步", "Back")
                                },
                                pal,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    if step == BskyStarterPackWizardStep::StepDetails {
                                        this.close_starter_pack_wizard_modal(cx);
                                    } else {
                                        this.retreat_starter_pack_wizard_step(cx);
                                    }
                                }),
                            ),
                        )
                        .child(
                            macos_primary_pill_btn(
                                "sp-wiz-next",
                                if step == BskyStarterPackWizardStep::StepFeeds {
                                    tr_str(lang, "创建新手包", "Create Starter Pack")
                                } else {
                                    tr_str(lang, "下一步", "Next")
                                },
                                pal,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    if step == BskyStarterPackWizardStep::StepFeeds {
                                        this.submit_starter_pack_wizard(cx);
                                    } else {
                                        this.advance_starter_pack_wizard_step(cx);
                                    }
                                }),
                            ),
                        ),
                ),
        )
        .into_any_element()
}


