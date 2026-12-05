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

pub fn render_bookmarks_lists_view(
    ws: &CommunityWorkspace,
    _cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    div()
        .id("community-bookmarks-lists")
        .flex_1()
        .p(px(20.0))
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(
            div()
                .text_size(px(16.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(pal.text_primary))
                .child(tr_str(&ws.language_id, "收藏、订阅源与列表", "Bookmarks, Feeds & Lists")),
        )
        .child(
            div()
                .text_size(px(13.0))
                .text_color(rgb(pal.text_secondary))
                .child(format!(
                    "{} · {}",
                    ws.state.lists.len(),
                    ws.state.communities.len()
                )),
        )
        .into_any_element()
}

pub fn render_custom_feed_register_modal(
    ws: &CommunityWorkspace,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    div()
        .id("community-custom-feed-modal")
        .p(px(18.0))
        .rounded(px(12.0))
        .bg(rgb(pal.modal_bg))
        .border_1()
        .border_color(rgb(pal.border_fg))
        .child(
            div()
                .id("community-custom-feed-close")
                .cursor_pointer()
                .text_color(rgb(pal.text_primary))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.state.active_modal = None;
                    cx.notify();
                }))
                .child(tr_str(&ws.language_id, "注册自定义信息流", "Register Custom Feed")),
        )
        .into_any_element()
}

pub fn render_starter_pack_wizard_modal(
    ws: &CommunityWorkspace,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    div()
        .id("community-starter-pack-wizard")
        .p(px(18.0))
        .rounded(px(12.0))
        .bg(rgb(pal.modal_bg))
        .border_1()
        .border_color(rgb(pal.border_fg))
        .child(
            div()
                .id("community-starter-pack-close")
                .cursor_pointer()
                .text_color(rgb(pal.text_primary))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.state.active_modal = None;
                    cx.notify();
                }))
                .child(tr_str(&ws.language_id, "创建新人推荐包", "Starter Pack Wizard")),
        )
        .into_any_element()
}
