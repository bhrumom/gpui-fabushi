//! `AppShell` coordinator for Apple Content Hub, `AppleAppSidebar`, Cloud Creations sync,
//! `PublishReviewModal`, live WS updates, `@CreatorStudioBot` launch, and `tg://apple/*` deep-links.

use gpui::{
    AnyElement, AsyncApp, Context, InteractiveElement, IntoElement, MouseButton, ParentElement,
    Styled, WeakEntity, div, px,
};
use gpui_telegram_client::net::http_client::HttpClientError;
use gpui_telegram_core::core::deep_links::parse_apple_deep_link;
use gpui_telegram_media::media::audio::{MusicPlaybackState, MusicTrackEntry};
use gpui_telegram_proto::contracts::chats::CreateChatRequest;
use gpui_telegram_proto::creations::{
    AppStoreMiniAppEntry, CREATOR_STUDIO_BOT_USER_ID, CREATOR_STUDIO_BOT_USERNAME, CatalogSortMode,
    CreateCreationReviewRequest, CreationKind, CreationPayload, CreationReviewStatus,
    CreationVisibility, MusicUserState, ReviewDecision, ReviewDecisionRequest,
    SubmitGameScoreRequest, SubmitReviewRequest, UpdateCreationRequest, UpsertCreationStateRequest,
    UserCreationDto,
};
use gpui_telegram_proto::fabushi_shop_contracts::FabushiShopGoodsDto;
use gpui_telegram_proto::miniapp_contracts::MiniAppLaunchMode;

use crate::i18n::tr_str;
use crate::views::app_shell::modal_container::{macos_modal_backdrop_rgba, macos_modal_card};
use crate::views::app_shell::shell_state::{
    FloatingGameTarget, GlobalFloatingDockMode, GlobalFloatingMediaKind,
};
use crate::views::app_shell::shell_truth::SessionRequestFence;
use crate::views::apple_sidebar::{
    AppleSidebarEvent, AppleSidebarSection, RailHelpAction, save_page_rail_pins,
};
use crate::views::community::MomentsFeedTab;
use crate::views::content_hub::{
    ContentHubEvent, ContentHubInputTarget, ContentHubSection, GameStatus, MarketplaceNavTab,
    PublishModalField, ReviewerAccessState, build_music_track_entries_from_creation,
    render_publish_review_modal_body, render_quick_creations_drawer,
};
use crate::views::main_menu_drawer::MainMenuCommand;
use crate::views::modal_boxes_suite::ModalDialogKind;
use crate::views::nav_rail::NavDestination;
use crate::views::openbot::shell_state::OpenBotPage;
use crate::views::settings::{
    SettingsAppItem, SettingsAssistantItem, SettingsMcpItem, SettingsPluginItem,
    SettingsPluginsSnapshot, SettingsSkillItem,
};
use crate::views::settings::settings_type::SettingsSectionType;
use crate::views::shell::{ActiveWorkspacePanel, AppShell};

/// Per-domain monotonic request generation fences for Content Hub async RPCs.
#[derive(Debug, Clone, Default)]
pub struct ShellContentHubState {
    pub creations_request_gen: u64,
    pub books_catalog_gen: u64,
    pub music_catalog_gen: u64,
    pub games_catalog_gen: u64,
    pub appstore_catalog_gen: u64,
    pub shop_goods_request_gen: u64,
    pub shop_goods_cache: Vec<FabushiShopGoodsDto>,
    pub review_queue_request_gen: u64,
    pub detail_request_gen: u64,
    pub audit_request_gen: u64,
    pub reviews_request_gen: u64,
    pub leaderboard_request_gen: u64,
    pub music_tick_gen: u64,
    pub game_tick_gen: u64,
    pub creator_bot_chat_in_flight: bool,
    pub marketplace_oauth_cancel:
        std::sync::Arc<std::sync::Mutex<Option<tokio::sync::watch::Sender<bool>>>>,
    pub marketplace_oauth_manual_cb:
        std::sync::Arc<std::sync::Mutex<Option<tokio::sync::oneshot::Sender<String>>>>,
}

impl ShellContentHubState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel_active_marketplace_oauth(&self) {
        if let Ok(mut guard) = self.marketplace_oauth_cancel.lock() {
            if let Some(tx) = guard.take() {
                let _ = tx.send(true);
            }
        }
        if let Ok(mut guard) = self.marketplace_oauth_manual_cb.lock() {
            guard.take();
        }
    }

    pub fn set_marketplace_oauth_cancel(&self, tx: tokio::sync::watch::Sender<bool>) {
        self.cancel_active_marketplace_oauth();
        if let Ok(mut guard) = self.marketplace_oauth_cancel.lock() {
            *guard = Some(tx);
        }
    }

    pub fn set_marketplace_oauth_manual_cb(&self, tx: tokio::sync::oneshot::Sender<String>) {
        if let Ok(mut guard) = self.marketplace_oauth_manual_cb.lock() {
            *guard = Some(tx);
        }
    }

    pub fn submit_marketplace_oauth_manual_cb(&self, url: String) -> bool {
        if let Ok(mut guard) = self.marketplace_oauth_manual_cb.lock() {
            if let Some(tx) = guard.take() {
                return tx.send(url).is_ok();
            }
        }
        false
    }

    pub fn bump_creations_gen(&mut self) -> u64 {
        self.creations_request_gen = self.creations_request_gen.wrapping_add(1);
        self.creations_request_gen
    }

    pub fn bump_catalog_gen_for(&mut self, section: ContentHubSection) -> u64 {
        let slot = match section {
            ContentHubSection::Marketplace => &mut self.appstore_catalog_gen,
            ContentHubSection::Books => &mut self.books_catalog_gen,
            ContentHubSection::Music => &mut self.music_catalog_gen,
            ContentHubSection::Games => &mut self.games_catalog_gen,
            ContentHubSection::AppStore => &mut self.appstore_catalog_gen,
            ContentHubSection::MyCreations => &mut self.creations_request_gen,
        };
        *slot = slot.wrapping_add(1);
        *slot
    }

    pub fn catalog_gen_for(&self, section: ContentHubSection) -> u64 {
        match section {
            ContentHubSection::Marketplace => self.appstore_catalog_gen,
            ContentHubSection::Books => self.books_catalog_gen,
            ContentHubSection::Music => self.music_catalog_gen,
            ContentHubSection::Games => self.games_catalog_gen,
            ContentHubSection::AppStore => self.appstore_catalog_gen,
            ContentHubSection::MyCreations => self.creations_request_gen,
        }
    }

    pub fn bump_review_queue_gen(&mut self) -> u64 {
        self.review_queue_request_gen = self.review_queue_request_gen.wrapping_add(1);
        self.review_queue_request_gen
    }

    pub fn bump_detail_gen(&mut self) -> u64 {
        self.detail_request_gen = self.detail_request_gen.wrapping_add(1);
        self.detail_request_gen
    }

    pub fn bump_audit_gen(&mut self) -> u64 {
        self.audit_request_gen = self.audit_request_gen.wrapping_add(1);
        self.audit_request_gen
    }

    pub fn bump_reviews_gen(&mut self) -> u64 {
        self.reviews_request_gen = self.reviews_request_gen.wrapping_add(1);
        self.reviews_request_gen
    }

    pub fn bump_leaderboard_gen(&mut self) -> u64 {
        self.leaderboard_request_gen = self.leaderboard_request_gen.wrapping_add(1);
        self.leaderboard_request_gen
    }

    pub fn bump_music_tick_gen(&mut self) -> u64 {
        self.music_tick_gen = self.music_tick_gen.wrapping_add(1);
        self.music_tick_gen
    }

    pub fn bump_game_tick_gen(&mut self) -> u64 {
        self.game_tick_gen = self.game_tick_gen.wrapping_add(1);
        self.game_tick_gen
    }

    pub fn bump_shop_goods_gen(&mut self) -> u64 {
        self.shop_goods_request_gen = self.shop_goods_request_gen.wrapping_add(1);
        self.shop_goods_request_gen
    }

    pub fn reset_generations(&mut self) {
        self.cancel_active_marketplace_oauth();
        self.bump_creations_gen();
        self.bump_catalog_gen_for(ContentHubSection::Books);
        self.bump_catalog_gen_for(ContentHubSection::Music);
        self.bump_catalog_gen_for(ContentHubSection::Games);
        self.bump_catalog_gen_for(ContentHubSection::AppStore);
        self.bump_shop_goods_gen();
        self.shop_goods_cache.clear();
        self.bump_review_queue_gen();
        self.bump_detail_gen();
        self.bump_audit_gen();
        self.bump_reviews_gen();
        self.bump_leaderboard_gen();
        self.bump_music_tick_gen();
        self.bump_game_tick_gen();
        self.creator_bot_chat_in_flight = false;
    }
}

fn strip_ascii_prefix_ignore_case<'a>(input: &'a str, prefix: &str) -> Option<&'a str> {
    if input.len() >= prefix.len()
        && input.is_char_boundary(prefix.len())
        && input[..prefix.len()].eq_ignore_ascii_case(prefix)
    {
        Some(&input[prefix.len()..])
    } else {
        None
    }
}

/// Unwraps AT MOST ONE optional leading case-insensitive `"url:"` prefix, trimming
/// ONLY ASCII spaces (`' '`) so control/invisible smuggling characters remain intact
/// and are rejected by `parse_apple_deep_link`, while double-wrapped `"url:url:..."`
/// fails parsing and is swallowed by `is_apple_deep_link_candidate`.
pub fn unwrap_apple_callback_uri(raw: &str) -> &str {
    let trimmed = raw.trim_matches(' ');
    if let Some(after) = strip_ascii_prefix_ignore_case(trimmed, "url:") {
        after.trim_matches(' ')
    } else {
        trimmed
    }
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Leniently decodes valid `%XX` byte sequences (leaving malformed `%` literals intact)
/// and converts the resulting bytes via `String::from_utf8_lossy`.
pub(crate) fn lenient_percent_decode_once(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

const MAX_PERCENT_DECODE_PASSES: usize = 16;

/// Collapses arbitrary-depth repeated `%25` chains (`%252525...61` -> `%2561`) in a single O(N)
/// scan so even 100x-nested percent-encoding converges in <= 2 decode passes with zero DoS risk.
/// Safe for UTF-8 because `%`, `2`, and `5` are single-byte ASCII (`< 0x80`).
pub(crate) fn collapse_repeated_percent25_chains(input: &str) -> String {
    if !input.contains("%25") {
        return input.to_string();
    }
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 4 < bytes.len()
            && bytes[i + 1] == b'2'
            && bytes[i + 2] == b'5'
            && bytes[i + 3] == b'2'
            && bytes[i + 4] == b'5'
        {
            out.extend_from_slice(b"%25");
            i += 3;
            while i + 1 < bytes.len() && bytes[i] == b'2' && bytes[i + 1] == b'5' {
                i += 2;
            }
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

fn strip_candidate_noise(input: &str) -> String {
    input
        .chars()
        .filter(|&c| {
            !c.is_control()
                && c != '\u{FFFD}'
                && !crate::views::content_hub::publish_review_modal::is_invisible_format_char(c)
        })
        .map(crate::views::content_hub::publish_review_modal::fold_fullwidth_ascii)
        .collect()
}

/// Matches `<expected_scheme><optional Unicode whitespace>:<optional Unicode whitespace>`
/// (also tolerating inline Unicode whitespace inside the scheme token, e.g. `"t\u{00A0}g ://"`),
/// strictly rejecting prefixes containing `/`, `\`, `?`, or `#` before `:`.
fn strip_scheme_colon_ignore_case<'a>(input: &'a str, expected_scheme: &str) -> Option<&'a str> {
    let (head, rest) = input.split_once(':')?;
    if head.contains('/') || head.contains('\\') || head.contains('?') || head.contains('#') {
        return None;
    }
    let mut iter = head.chars().filter(|c| !c.is_whitespace());
    for exp in expected_scheme.bytes() {
        let ch = iter.next()?;
        if !ch.is_ascii() || !(ch as u8).eq_ignore_ascii_case(&exp) {
            return None;
        }
    }
    if iter.next().is_some() {
        return None;
    }
    Some(rest.trim_start())
}

fn matches_apple_host_prefix(s: &str) -> bool {
    if let Some(rest) = strip_ascii_prefix_ignore_case(s, "apple") {
        return match rest.chars().next() {
            None => true,
            Some(ch) => !ch.is_ascii_alphanumeric() && ch != '_' && ch != '-',
        };
    }
    false
}

fn matches_apple_deep_link_candidate_view(clean: &str) -> bool {
    let mut trimmed = clean.trim();
    while let Some(after_url_prefix) = strip_scheme_colon_ignore_case(trimmed, "url") {
        trimmed = after_url_prefix;
    }
    if let Some(after_creation) = strip_scheme_colon_ignore_case(trimmed, "creation") {
        if let Some(rest) = strip_ascii_prefix_ignore_case(after_creation, "open") {
            return match rest.chars().next() {
                None => true,
                Some(ch) => !ch.is_ascii_alphanumeric() && ch != '_' && ch != '-',
            };
        }
        let seg_end = after_creation
            .find([':', '/', '\\', '?', '#'])
            .unwrap_or(after_creation.len());
        let compact_seg: String = after_creation[..seg_end]
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        return compact_seg.eq_ignore_ascii_case("open");
    }
    let Some(mut normalized) = strip_scheme_colon_ignore_case(trimmed, "tg") else {
        return false;
    };
    loop {
        normalized = normalized.trim_start();
        if let Some(after_scheme) = strip_scheme_colon_ignore_case(normalized, "tg") {
            normalized = after_scheme;
            continue;
        }
        let after_slash = normalized.trim_start_matches(['/', '\\']);
        if after_slash.len() != normalized.len() {
            normalized = after_slash;
            continue;
        }
        break;
    }
    // Extract RFC 3986 authority strictly before the first '/', '\', '?', or '#'.
    let auth_end = normalized
        .find(['/', '\\', '?', '#'])
        .unwrap_or(normalized.len());
    let authority = &normalized[..auth_end];
    // Strip RFC 3986 userinfo up to the last '@' strictly within the authority segment.
    let host_part = match authority.rsplit_once('@') {
        Some((_, after_at)) => after_at.trim_start(),
        None => authority.trim_start(),
    };
    if matches_apple_host_prefix(host_part) {
        return true;
    }
    if host_part.chars().any(char::is_whitespace) {
        let compact_host: String = host_part.chars().filter(|c| !c.is_whitespace()).collect();
        if matches_apple_host_prefix(&compact_host) {
            return true;
        }
    }
    false
}

/// Returns `true` if `uri` targets the Apple Content Hub deep-link namespace (`tg://apple...`
/// or `creation:open:...`), including malformed/XSS/BiDi/invisible/noncharacter/Fullwidth/
/// arbitrary-depth-percent/userinfo/whitespace/backslash/url:-smuggled payloads rejected by
/// `parse_apple_deep_link` so callers never fall through to outgoing chat messages, external
/// `open`, clipboard, MiniApp launch, or `MediaViewer`.
pub fn is_apple_deep_link_candidate(uri: &str) -> bool {
    let mut current = strip_candidate_noise(uri);
    if matches_apple_deep_link_candidate_view(&current) {
        return true;
    }
    for _ in 0..MAX_PERCENT_DECODE_PASSES {
        if !current.contains('%') {
            break;
        }
        let collapsed = collapse_repeated_percent25_chains(&current);
        let decoded = lenient_percent_decode_once(&collapsed);
        let next = strip_candidate_noise(&decoded);
        if next == current {
            break;
        }
        if matches_apple_deep_link_candidate_view(&next) {
            return true;
        }
        current = next;
    }
    false
}

fn build_hub_fence(shell: &AppShell, request_generation: u64) -> Option<SessionRequestFence> {
    if !shell.is_authenticated {
        return None;
    }
    let token = shell.session_sync.session_token.clone()?;
    let user_id = shell.session_sync.user_id?;
    if token.is_empty() || user_id == 0 {
        return None;
    }
    Some(SessionRequestFence {
        auth_generation: shell.session_sync.auth_generation,
        request_generation,
        token,
        user_id,
    })
}

/// Uniform session-identity fence (`is_authenticated`, `auth_generation`, non-empty `token`, `user_id`)
/// for mutations and DM creation callbacks (immune to concurrent read-generation bumps).
fn hub_session_fence_matches(fence: &SessionRequestFence, shell: &AppShell) -> bool {
    fence.matches(
        shell.is_authenticated,
        shell.session_sync.auth_generation,
        fence.request_generation,
        shell.session_sync.session_token.as_deref(),
        shell.session_sync.user_id,
    )
}

/// Full session + monotonic request-generation fence for latest-wins read/fetch callbacks.
fn hub_fence_matches(fence: &SessionRequestFence, shell: &AppShell, current_req_gen: u64) -> bool {
    fence.matches(
        shell.is_authenticated,
        shell.session_sync.auth_generation,
        current_req_gen,
        shell.session_sync.session_token.as_deref(),
        shell.session_sync.user_id,
    )
}

fn format_creation_mutation_error(
    lang: &str,
    err: HttpClientError,
) -> (String, Option<Vec<String>>) {
    match err {
        HttpClientError::Conflict(detail) => (
            format!(
                "{} ({})",
                tr_str(
                    lang,
                    "版本冲突，请先同步最新云端修订号",
                    "Revision conflict (409)"
                ),
                detail
            ),
            None,
        ),
        HttpClientError::Api {
            status: 422,
            message,
        } => {
            let errs = message
                .split("; ")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>();
            (message, (!errs.is_empty()).then_some(errs))
        }
        other => (other.to_string(), None),
    }
}

impl AppShell {
    /// Synchronizes `AppleAppSidebar`'s active highlight to match `self.active_panel`.
    pub fn sync_apple_sidebar_to_active_panel(&mut self, cx: &mut Context<Self>) {
        let (target, highlight) = match self.active_panel {
            ActiveWorkspacePanel::Chats => (AppleSidebarSection::Chats, true),
            ActiveWorkspacePanel::ContentHub(sec) => {
                (AppleSidebarSection::from_content_hub_section(sec), true)
            }
            ActiveWorkspacePanel::Community => (AppleSidebarSection::Community, true),
            ActiveWorkspacePanel::Scenes => (AppleSidebarSection::Scenes, true),
            ActiveWorkspacePanel::RemoteComputers => (AppleSidebarSection::RemoteComputer, true),
            _ => (AppleSidebarSection::Chats, false),
        };
        let is_standalone_computers = self.active_panel == ActiveWorkspacePanel::RemoteComputers
            || (self.active_panel == ActiveWorkspacePanel::Settings && {
                let sr = self.settings_router.read(cx);
                sr.standalone_computers_mode && sr.settings_section == SettingsSectionType::Computers
            });
        let openbot_page = if self.active_panel == ActiveWorkspacePanel::OpenBot {
            self.openbot_workspace
                .as_ref()
                .map(|ws| ws.read(cx).active_page)
        } else {
            None
        };
        let contacts_modal_active = self.sidebar.read(cx).is_contacts_modal_open
            || matches!(
                self.modal_container.read(cx).dialog.kind,
                Some(ModalDialogKind::Contacts)
            );
        let highlighted_dest = if contacts_modal_active {
            Some(AppleSidebarSection::Contacts)
        } else {
            match self.active_panel {
                ActiveWorkspacePanel::Chats => Some(AppleSidebarSection::Chats),
                ActiveWorkspacePanel::ContentHub(sec) => {
                    Some(AppleSidebarSection::from_content_hub_section(sec))
                }
                ActiveWorkspacePanel::Community => Some(AppleSidebarSection::Community),
                ActiveWorkspacePanel::Scenes => Some(AppleSidebarSection::Scenes),
                ActiveWorkspacePanel::Calls => Some(AppleSidebarSection::Calls),
                ActiveWorkspacePanel::TaskCenter => Some(AppleSidebarSection::Tasks),
                ActiveWorkspacePanel::McpTools => None,
                ActiveWorkspacePanel::Browser => Some(AppleSidebarSection::Browser),
                ActiveWorkspacePanel::RemoteComputers => Some(AppleSidebarSection::RemoteComputer),
                ActiveWorkspacePanel::Settings => {
                    is_standalone_computers.then_some(AppleSidebarSection::RemoteComputer)
                }
                ActiveWorkspacePanel::OpenBot => match openbot_page {
                    Some(OpenBotPage::Workflows) => Some(AppleSidebarSection::Marketplace),
                    Some(OpenBotPage::Tasks) => Some(AppleSidebarSection::Tasks),
                    Some(OpenBotPage::Schedule) => None,
                    Some(OpenBotPage::Library) => Some(AppleSidebarSection::Library),
                    Some(OpenBotPage::Usage) => Some(AppleSidebarSection::Usage),
                    Some(OpenBotPage::Marketplace) => Some(AppleSidebarSection::Marketplace),
                    Some(OpenBotPage::Settings) => None,
                    _ => Some(AppleSidebarSection::Chats),
                },
                ActiveWorkspacePanel::OrcaBots | ActiveWorkspacePanel::OrcaIde => None,
            }
        };
        let settings_active = (self.active_panel == ActiveWorkspacePanel::Settings
            && !is_standalone_computers)
            || matches!(openbot_page, Some(OpenBotPage::Settings));
        self.apple_sidebar.update(cx, |sb, scx| {
            if sb.active_section != target
                || sb.highlight_active_section != highlight
                || sb.highlighted_destination != highlighted_dest
                || sb.settings_active != settings_active
            {
                sb.set_active_section(target);
                sb.set_highlight_active_section(highlight);
                sb.set_highlighted_destination(highlighted_dest);
                sb.set_settings_active(settings_active);
                scx.notify();
            }
        });
    }

    /// Synchronizes unread chat count, community unread count, cloud creations count, and pending review count to `AppleAppSidebar`.
    pub fn sync_apple_sidebar_badges(&mut self, cx: &mut Context<Self>) {
        let unread = self.sidebar.read(cx).total_unread_badge();
        let community_unread = self
            .nav_rail
            .read(cx)
            .items
            .iter()
            .find(|i| i.destination == NavDestination::Community)
            .map(|i| i.unread_badge)
            .unwrap_or(0);
        let (creations_count, pending_count) = {
            let h = self.content_hub.read(cx);
            (
                h.my_creations
                    .iter()
                    .filter(|c| c.deleted_at_ms.is_none())
                    .count(),
                h.publish_modal.review_queue.len(),
            )
        };
        self.apple_sidebar.update(cx, |sb, scx| {
            if sb.unread_chats_count != unread
                || sb.community_unread_count != community_unread
                || sb.creations_count != creations_count
                || sb.pending_review_count != pending_count
            {
                sb.set_badges(unread, creations_count, pending_count);
                sb.set_community_unread(community_unread);
                scx.notify();
            }
        });
    }

    /// Switches between `Chats`, `Scenes` ("刷一刷"), `Community`, Apple Content Hub verticals,
    /// and all OpenBot `PageRail` destinations without clearing chat state.
    pub fn select_apple_sidebar_section(
        &mut self,
        section: AppleSidebarSection,
        cx: &mut Context<Self>,
    ) {
        if self.overlays.login_modal_open || self.overlays.is_passcode_locked {
            return;
        }
        if section == AppleSidebarSection::Marketplace {
            self.open_marketplace_tab(MarketplaceNavTab::Plugins, cx);
            return;
        }
        if section == AppleSidebarSection::Scenes {
            self.leave_workspace_modal_panel_for_hub(cx);
            self.dismiss_transient_popovers_for_hub(cx);
            self.content_hub.update(cx, |h, hcx| {
                if h.active_input != ContentHubInputTarget::QuickDrawerSearch {
                    h.active_input = ContentHubInputTarget::None;
                }
                hcx.notify();
            });
            self.open_scenes_workspace(cx);
            return;
        }
        if let Some(moments_tab) = match section {
            AppleSidebarSection::Books => Some(MomentsFeedTab::Books),
            AppleSidebarSection::Music => Some(MomentsFeedTab::Music),
            AppleSidebarSection::Games => Some(MomentsFeedTab::Games),
            _ => None,
        } {
            self.leave_workspace_modal_panel_for_hub(cx);
            self.dismiss_transient_popovers_for_hub(cx);
            self.content_hub.update(cx, |h, hcx| {
                if h.active_input != ContentHubInputTarget::QuickDrawerSearch {
                    h.active_input = ContentHubInputTarget::None;
                }
                hcx.notify();
            });
            self.open_moments_vertical_tab(moments_tab, cx);
            return;
        }
        if section == AppleSidebarSection::Community {
            self.leave_workspace_modal_panel_for_hub(cx);
            self.dismiss_transient_popovers_for_hub(cx);
            self.content_hub.update(cx, |h, hcx| {
                if h.active_input != ContentHubInputTarget::QuickDrawerSearch {
                    h.active_input = ContentHubInputTarget::None;
                }
                hcx.notify();
            });
            self.open_community_workspace(cx);
            return;
        }
        if let Some(hub_section) = section.to_content_hub_section() {
            if hub_section == ContentHubSection::MyCreations
                && !self.require_auth_or_prompt_login(
                    "登录后即可管理云端创作",
                    "Sign in to manage My Creations",
                    cx,
                )
            {
                return;
            }
            self.leave_workspace_modal_panel_for_hub(cx);
            self.dismiss_transient_popovers_for_hub(cx);
            self.switch_to_content_hub(hub_section, cx);
            return;
        }
        match section {
            AppleSidebarSection::Chats => {
                let leaving_openbot = self.active_panel == ActiveWorkspacePanel::OpenBot;
                self.leave_workspace_modal_panel_for_hub(cx);
                self.dismiss_transient_popovers_for_hub(cx);
                self.active_panel = ActiveWorkspacePanel::Chats;
                self.last_handled_nav_dest = Some(NavDestination::Chats);
                self.nav_rail.update(cx, |r, rcx| {
                    r.set_active_destination(NavDestination::Chats);
                    rcx.notify();
                });
                self.apple_sidebar.update(cx, |sb, scx| {
                    sb.set_active_section(AppleSidebarSection::Chats);
                    scx.notify();
                });
                self.content_hub.update(cx, |h, hcx| {
                    if h.active_input != ContentHubInputTarget::QuickDrawerSearch {
                        h.active_input = ContentHubInputTarget::None;
                    }
                    hcx.notify();
                });
                if self.composer.read(cx).is_compose_isolated
                    && !self.is_compose_or_creation_modal_active(cx)
                {
                    self.exit_compose_or_modal_isolation(true, cx);
                }
                if leaving_openbot {
                    self.refresh_active_bot_fusion_snapshot(cx);
                }
                cx.notify();
            }
            AppleSidebarSection::Contacts => {
                self.dismiss_transient_popovers_for_hub(cx);
                self.handle_main_menu_command(MainMenuCommand::Contacts, cx);
                self.sync_apple_sidebar_to_active_panel(cx);
            }
            AppleSidebarSection::Calls => {
                self.dismiss_transient_popovers_for_hub(cx);
                self.handle_main_menu_command(MainMenuCommand::Calls, cx);
            }
            AppleSidebarSection::Tasks => {
                self.dismiss_transient_popovers_for_hub(cx);
                self.handle_main_menu_command(MainMenuCommand::TaskCenter, cx);
            }
            // MCP Tools and Schedule entries have been removed; connectors live in Marketplace -> Plugins/Apps.
            AppleSidebarSection::McpTools | AppleSidebarSection::Schedule => {
                self.dismiss_transient_popovers_for_hub(cx);
            }
            AppleSidebarSection::RemoteComputer => {
                self.dismiss_transient_popovers_for_hub(cx);
                self.open_remote_computers_hub(cx);
            }
            AppleSidebarSection::Browser => {
                self.dismiss_transient_popovers_for_hub(cx);
                self.open_browser_workspace(cx);
            }
            AppleSidebarSection::Workflows => {
                self.leave_workspace_modal_panel_for_hub(cx);
                self.dismiss_transient_popovers_for_hub(cx);
                self.open_marketplace_tab(MarketplaceNavTab::Plugins, cx);
            }
            AppleSidebarSection::Library | AppleSidebarSection::Usage => {
                let page = match section {
                    AppleSidebarSection::Library => OpenBotPage::Library,
                    AppleSidebarSection::Usage => OpenBotPage::Usage,
                    _ => OpenBotPage::Agents,
                };
                self.leave_workspace_modal_panel_for_hub(cx);
                self.dismiss_transient_popovers_for_hub(cx);
                let shared_rt = self.ensure_native_openbot_runtime();
                let ws = self.open_openbot_workspace(cx);
                ws.update(cx, |w, wcx| {
                    if let Some(rt) = shared_rt {
                        w.set_workflow_runtime(rt);
                    }
                    w.select_page(page);
                    wcx.notify();
                });
                if section == AppleSidebarSection::Usage
                    && self.is_authenticated
                    && !ws.read(cx).usage_credits.is_loading
                {
                    self.refresh_openbot_usage_and_credits(cx);
                }
                self.sync_apple_sidebar_to_active_panel(cx);
                cx.notify();
            }
            AppleSidebarSection::Marketplace
            | AppleSidebarSection::Community
            | AppleSidebarSection::Scenes
            | AppleSidebarSection::Books
            | AppleSidebarSection::Music
            | AppleSidebarSection::Games
            | AppleSidebarSection::AppStore
            | AppleSidebarSection::MyCreations => {}
        }
    }

    /// Mounts `ContentHubWorkspace` at `section` while keeping `ChatSidebar`/`ConversationStage` intact.
    /// Books, Music, and Games now live exclusively under Moments (`动态`) tabs and redirect there cleanly.
    pub fn switch_to_content_hub(&mut self, section: ContentHubSection, cx: &mut Context<Self>) {
        if self.overlays.login_modal_open || self.overlays.is_passcode_locked {
            return;
        }
        if section == ContentHubSection::Marketplace {
            self.open_marketplace_tab(MarketplaceNavTab::Plugins, cx);
            return;
        }
        if let Some(moments_tab) = match section {
            ContentHubSection::Books => Some(MomentsFeedTab::Books),
            ContentHubSection::Music => Some(MomentsFeedTab::Music),
            ContentHubSection::Games => Some(MomentsFeedTab::Games),
            _ => None,
        } {
            self.open_moments_vertical_tab(moments_tab, cx);
            return;
        }
        self.leave_workspace_modal_panel_for_hub(cx);
        self.dismiss_transient_popovers_for_hub(cx);
        self.active_panel = ActiveWorkspacePanel::ContentHub(section);
        if self.composer.read(cx).is_compose_isolated
            && !self.is_compose_or_creation_modal_active(cx)
        {
            self.exit_compose_or_modal_isolation(true, cx);
        }
        self.apple_sidebar.update(cx, |sb, scx| {
            sb.set_active_section(AppleSidebarSection::from_content_hub_section(section));
            scx.notify();
        });
        self.content_hub.update(cx, |h, hcx| {
            h.set_section(section);
            hcx.notify();
        });
        self.sync_local_miniapps_to_content_hub(cx);
        if matches!(
            section,
            ContentHubSection::Books | ContentHubSection::Games | ContentHubSection::AppStore
        ) {
            self.sync_marketplace_runtime_state(cx);
        }
        if section == ContentHubSection::MyCreations {
            self.refresh_my_creations(cx);
            if self.content_hub.read(cx).publish_modal.reviewer_access
                == ReviewerAccessState::Unknown
            {
                self.probe_reviewer_queue(cx, false);
            }
        } else {
            self.refresh_content_hub_catalog(section, cx);
        }
        cx.notify();
    }

    pub(crate) fn leave_workspace_modal_panel_for_hub(&mut self, cx: &mut Context<Self>) {
        self.leave_browser_panel_if_active(cx);
        self.leave_community_panel_if_active(cx);
        self.leave_scenes_panel_if_active(cx);
        self.cleanup_settings_panel_if_active(cx);
        if matches!(
            self.active_panel,
            ActiveWorkspacePanel::Settings
                | ActiveWorkspacePanel::Calls
                | ActiveWorkspacePanel::TaskCenter
                | ActiveWorkspacePanel::McpTools
        ) || self.nav_rail.read(cx).active_destination != NavDestination::Chats
        {
            self.last_handled_nav_dest = Some(NavDestination::Chats);
            let nav_trigger = self.nav_rail.update(cx, |r, rcx| {
                if r.active_destination != NavDestination::Chats {
                    r.set_active_destination(NavDestination::Chats);
                    rcx.notify();
                }
                r.trigger_counter
            });
            self.last_handled_nav_trigger = nav_trigger;
        }
    }

    pub(crate) fn dismiss_transient_popovers_for_hub(&mut self, cx: &mut Context<Self>) {
        self.occlude_browser_for_overlay(cx);
        self.blur_community_if_focused(cx);
        self.clear_all_ime_preedits(cx);
        self.apple_sidebar.update(cx, |sb, scx| {
            if sb.close_popovers() {
                scx.notify();
            }
        });
        self.main_menu_drawer.update(cx, |m, mcx| {
            if m.is_open {
                m.close();
                mcx.notify();
            }
        });
        self.sidebar.update(cx, |sb, scx| {
            let changed = sb.is_plus_menu_open
                || !sb.compose_recipient_query.is_empty()
                || sb.compose_title_focused
                || sb.is_account_popover_open
                || sb.search_focused;
            sb.cancel_compose_mode();
            sb.is_account_popover_open = false;
            sb.search_focused = false;
            if changed {
                scx.notify();
            }
        });
        self.stage.update(cx, |st, stcx| {
            let mut changed = st.more_menu_open
                || st.ttl_submenu_open
                || st.search_open
                || st.active_bot_card_field.is_some();
            st.more_menu_open = false;
            st.ttl_submenu_open = false;
            st.search_open = false;
            if st.active_bot_card_field.is_some() {
                st.blur_bot_card_input();
                changed = true;
            }
            if changed {
                stcx.notify();
            }
        });
        self.inspector.update(cx, |ins, icx| {
            if ins.is_bot_input_active() {
                ins.blur_bot_input();
                icx.notify();
            }
        });
        self.composer.update(cx, |c, ccx| {
            let mut changed = c.is_input_focused || c.ime_machine.is_composing();
            c.is_input_focused = false;
            if c.ime_machine.is_composing() {
                c.ime_machine.on_ime_cancel();
                c.sync_autocomplete();
            }
            for _ in 0..3 {
                if !c.handle_hermes_autocomplete_nav("escape", false) {
                    break;
                }
                changed = true;
            }
            if changed {
                ccx.notify();
            }
        });
    }

    /// Toggles the sidebar-adjacent Quick Creations Drawer (works over Chats AND ContentHub).
    pub fn toggle_quick_creations_drawer(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.overlays.login_modal_open || self.overlays.is_passcode_locked {
            return;
        }
        if open
            && !self.require_auth_or_prompt_login(
                "登录后即可查看云端创作",
                "Sign in to view your creations",
                cx,
            )
        {
            return;
        }
        let drawer_owned_ime = !open
            && self.is_content_hub_input_active(cx)
            && self.content_hub.read(cx).active_input == ContentHubInputTarget::QuickDrawerSearch;
        self.apple_sidebar.update(cx, |sb, scx| {
            sb.set_creations_drawer_open(open);
            scx.notify();
        });
        let had_drawer_preedit = self.content_hub.update(cx, |h, hcx| {
            let had_preedit = h.quick_drawer_search.ime_preedit.is_some();
            h.quick_drawer_open = open;
            if !open {
                h.quick_drawer_search.set_ime_preedit(None);
                if h.active_input == ContentHubInputTarget::QuickDrawerSearch {
                    h.active_input = ContentHubInputTarget::None;
                }
            }
            hcx.notify();
            !open && had_preedit
        });
        if drawer_owned_ime || (had_drawer_preedit && !self.has_active_non_composer_ime_owner(cx)) {
            self.clear_all_ime_preedits(cx);
        }
        if open {
            self.refresh_my_creations(cx);
        }
        cx.notify();
    }

    /// Opens the "推送审核上架" modal sheet for a creation DTO.
    pub fn open_publish_review_modal_for_creation(
        &mut self,
        creation: UserCreationDto,
        cx: &mut Context<Self>,
    ) {
        if self.overlays.login_modal_open || self.overlays.is_passcode_locked {
            return;
        }
        if !self.require_auth_or_prompt_login(
            "登录后即可推送审核与发布作品",
            "Sign in to submit creations for review",
            cx,
        ) {
            return;
        }
        self.dismiss_transient_popovers_for_hub(cx);
        self.content_hub.update(cx, |h, hcx| {
            h.open_publish_modal_for_creation(creation, hcx);
        });
        if self.composer.read(cx).is_compose_isolated
            && !self.is_compose_or_creation_modal_active(cx)
        {
            self.exit_compose_or_modal_isolation(true, cx);
        }
        cx.notify();
    }

    /// Opens `PublishReviewModal` for a cached creation ID if present in `my_creations`.
    pub fn open_publish_review_modal_for_id(
        &mut self,
        creation_id: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.overlays.login_modal_open || self.overlays.is_passcode_locked {
            return false;
        }
        if !self.require_auth_or_prompt_login(
            "登录后即可管理作品审核状态",
            "Sign in to manage creation review",
            cx,
        ) {
            return false;
        }
        let found = self
            .content_hub
            .read(cx)
            .find_my_creation(creation_id)
            .cloned();
        if let Some(creation) = found {
            self.open_publish_review_modal_for_creation(creation, cx);
            true
        } else {
            false
        }
    }

    /// Opens the Reviewer Queue tab inside `PublishReviewModal`.
    pub fn open_reviewer_queue_modal(&mut self, cx: &mut Context<Self>) {
        if self.overlays.login_modal_open || self.overlays.is_passcode_locked {
            return;
        }
        if !self.require_auth_or_prompt_login(
            "登录后即可进入审核队列",
            "Sign in to open the Reviewer Queue",
            cx,
        ) {
            return;
        }
        self.dismiss_transient_popovers_for_hub(cx);
        self.content_hub.update(cx, |h, hcx| {
            h.open_reviewer_queue(hcx);
        });
        if self.composer.read(cx).is_compose_isolated
            && !self.is_compose_or_creation_modal_active(cx)
        {
            self.exit_compose_or_modal_isolation(true, cx);
        }
        cx.notify();
    }

    /// Closes `PublishReviewModal` without altering `self.active_panel`.
    pub fn close_publish_review_modal(&mut self, cx: &mut Context<Self>) {
        if self.overlays.login_modal_open || self.overlays.is_passcode_locked {
            return;
        }
        let should_clear_ime = self.content_hub.update(cx, |h, hcx| {
            let was_open = h.publish_modal.is_open;
            let pending_clear = std::mem::take(&mut h.publish_modal.pending_close_ime_clear);
            if was_open {
                h.publish_modal.close();
                h.publish_modal.pending_close_ime_clear = false;
            }
            if was_open || pending_clear {
                hcx.notify();
            }
            was_open || pending_clear
        });
        if should_clear_ime && self.overlays.computer_overlay.is_none() {
            self.clear_all_ime_preedits(cx);
        }
        if should_clear_ime {
            if self.active_panel == ActiveWorkspacePanel::Browser {
                let occluded = self.has_browser_visual_occlusion_overlay(cx);
                if let Some(ref bw) = self.browser_workspace {
                    if bw.read(cx).is_externally_occluded() != occluded {
                        bw.update(cx, |w, wcx| w.set_occluded(occluded, wcx));
                    }
                }
            }
            cx.notify();
        }
    }

    /// Handles events emitted by `AppleAppSidebar`.
    pub fn handle_apple_sidebar_event(&mut self, ev: &AppleSidebarEvent, cx: &mut Context<Self>) {
        if self.overlays.login_modal_open || self.overlays.is_passcode_locked {
            return;
        }
        match ev {
            AppleSidebarEvent::OpenLoginRequested => {
                self.apple_sidebar.update(cx, |sb, scx| {
                    if sb.close_popovers() {
                        scx.notify();
                    }
                });
                self.open_login_modal(None, None, cx);
            }
            AppleSidebarEvent::SelectSection(sec) => {
                self.select_apple_sidebar_section(*sec, cx);
            }
            AppleSidebarEvent::ToggleCreationsDrawer(open) => {
                self.toggle_quick_creations_drawer(*open, cx);
            }
            AppleSidebarEvent::SelectCreationKindFilter(kind_opt) => {
                self.content_hub.update(cx, |h, hcx| {
                    h.creations_kind_filter = *kind_opt;
                    h.quick_drawer_kind_filter = *kind_opt;
                    hcx.notify();
                });
                if !self.content_hub.read(cx).quick_drawer_open
                    && self.active_panel
                        != ActiveWorkspacePanel::ContentHub(ContentHubSection::MyCreations)
                {
                    self.toggle_quick_creations_drawer(true, cx);
                }
                cx.notify();
            }
            AppleSidebarEvent::ToggleCollapsed(_) => {
                let sb_w = self.apple_sidebar.read(cx).effective_width();
                if let Some(cw) = self.community_workspace.clone() {
                    cw.update(cx, |w, wcx| {
                        w.set_host_sidebar_width(sb_w);
                        wcx.notify();
                    });
                }
                cx.notify();
            }
            AppleSidebarEvent::OpenCreatorBot(kind_opt) => {
                if !self.require_auth_or_prompt_login(
                    "登录后即可使用 AI 创作助手",
                    "Sign in to open the AI Creator Bot",
                    cx,
                ) {
                    return;
                }
                let cmd = kind_opt.map(|k| match k {
                    CreationKind::Book => "/newbook ",
                    CreationKind::Music => "/newmusic ",
                    CreationKind::Game => "/newgame ",
                    CreationKind::App => "/newapp ",
                });
                self.open_creator_studio_bot_chat(cmd, cx);
            }
            AppleSidebarEvent::OpenAccountMenu => {
                self.apple_sidebar.update(cx, |sb, scx| {
                    if sb.close_popovers() {
                        scx.notify();
                    }
                });
                self.clear_ime_and_blur_content_hub_for_transition(true, cx);
                self.toggle_account_popover(cx);
                if self.sidebar.read(cx).is_account_popover_open {
                    self.blur_composer_and_cancel_ime(cx);
                    self.blur_community_if_focused(cx);
                }
                cx.notify();
            }
            AppleSidebarEvent::OpenSettings => {
                self.apple_sidebar.update(cx, |sb, scx| {
                    if sb.close_popovers() {
                        scx.notify();
                    }
                });
                self.clear_ime_and_blur_content_hub_for_transition(true, cx);
                self.handle_main_menu_command(MainMenuCommand::Settings, cx);
            }
            AppleSidebarEvent::TogglePin(_) => {
                let pins = self.apple_sidebar.read(cx).pinned_sections.clone();
                let _ = save_page_rail_pins(&self.preferences_dir, &pins);
                cx.notify();
            }
            AppleSidebarEvent::OpenHelp => {
                self.apple_sidebar.update(cx, |sb, scx| {
                    if sb.close_popovers() {
                        scx.notify();
                    }
                });
                self.clear_ime_and_blur_content_hub_for_transition(true, cx);
                self.handle_main_menu_command(MainMenuCommand::ShortcutsLegend, cx);
            }
            AppleSidebarEvent::OpenHelpAction(action) => {
                self.apple_sidebar.update(cx, |sb, scx| {
                    if sb.close_popovers() {
                        scx.notify();
                    }
                });
                self.clear_ime_and_blur_content_hub_for_transition(true, cx);
                match action {
                    RailHelpAction::WhatsNew => {
                        self.open_whats_new_dialog(cx);
                    }
                    RailHelpAction::Shortcuts => {
                        self.handle_main_menu_command(MainMenuCommand::ShortcutsLegend, cx);
                    }
                    RailHelpAction::ExportData => {
                        self.handle_main_menu_command(MainMenuCommand::ExportData, cx);
                    }
                    RailHelpAction::About => {
                        self.handle_main_menu_command(MainMenuCommand::AboutTelegram, cx);
                    }
                }
            }
            AppleSidebarEvent::PreloadWorkflows => {}
            AppleSidebarEvent::RefreshUsageRings => {
                self.refresh_live_provider_usage_rings(cx);
            }
            AppleSidebarEvent::LaunchFapp(app_id) => {
                self.clear_ime_and_blur_content_hub_for_transition(true, cx);
                let _ = self.launch_installed_fapp_offline(app_id, cx);
            }
        }
    }

    pub(crate) fn lookup_bot_dm_chat_id(
        &self,
        bot_uid: Option<i64>,
        username: Option<&str>,
        cx: &gpui::App,
    ) -> Option<i64> {
        if let Some(uid) = bot_uid.filter(|&id| id > 0) {
            let uid_u64 = uid as u64;
            if let Some(rc) = self.session_sync.rich_chats_by_id.values().find(|rc| {
                !rc.is_group
                    && !rc.is_channel
                    && !matches!(rc.chat_type, 1 | 2 | 3)
                    && rc.chat_id > 0
                    && rc.peer_user_id == Some(uid_u64)
            }) {
                return Some(rc.chat_id);
            }
            let sb = self.sidebar.read(cx);
            if let Some((cid, _)) = self.session_sync.chat_peer_user_ids.iter().find(|(cid, pid)| {
                **pid == uid_u64
                    && !sb.group_chat_ids.contains(cid)
                    && !sb.channel_chat_ids.contains(cid)
            }) {
                if *cid > 0 {
                    return Some(*cid as i64);
                }
            }
        }
        if let Some(un) = username
            .map(|s| s.trim().trim_start_matches('@'))
            .filter(|s| !s.is_empty())
        {
            if let Some(rc) = self.session_sync.rich_chats_by_id.values().find(|rc| {
                !rc.is_group
                    && !rc.is_channel
                    && !matches!(rc.chat_type, 1 | 2 | 3)
                    && rc.chat_id > 0
                    && rc.peer_username.as_deref().is_some_and(|u| {
                        u.trim().trim_start_matches('@').eq_ignore_ascii_case(un)
                    })
            }) {
                return Some(rc.chat_id);
            }
        }
        None
    }

    /// Synchronizes the unified `Settings -> Plugins` management snapshot across installed
    /// `.fapp`/`.zip` plugins, Mini-Apps & hosted web apps, assistants/bots, MCP servers, and skills.
    pub fn sync_settings_plugins_snapshot(&mut self, cx: &mut Context<Self>) {
        use std::collections::HashSet;

        use fabushi_harness::apps::InstalledAppStatus;
        use fabushi_harness::marketplace::{McpTransport, openbot_marketplace_catalog};

        let lang = self.active_lang_id().to_string();
        let host = self.ensure_fapp_host();
        let wf_service = self.ensure_fabushi_harness().workflow_service();
        let installed_plugins = host.list_installed();
        let hosted_records = host.list_hosted_installed_records();
        let rt_opt = self.ensure_native_openbot_runtime();
        let rt_agents = rt_opt
            .as_ref()
            .map(|rt| rt.agents().list_agents())
            .unwrap_or_default();

        // 1. Installed `.fapp` / `.zip` Plugins.
        let mut plugins: Vec<SettingsPluginItem> = installed_plugins
            .iter()
            .map(|rec| {
                let bound_workflows = wf_service
                    .list_workflows_by_plugin(&rec.app_id)
                    .unwrap_or_default();
                let mut automation_ids: Vec<String> = bound_workflows
                    .iter()
                    .map(|wf| {
                        wf.source_plugin_automation_id
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or(wf.workflow_id.as_str())
                            .to_string()
                    })
                    .filter(|s| !s.is_empty())
                    .collect();
                automation_ids.sort();
                automation_ids.dedup();

                let companion_bot_user_id = self
                    .resolve_plugin_companion_bot_id(&rec.app_id, Some(rec))
                    .map(|id| id as i64);
                let companion_bot_username = rec
                    .manifest
                    .compat
                    .as_ref()
                    .and_then(|c| c.bot_username.as_deref())
                    .map(|s| s.trim().trim_start_matches('@'))
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .or_else(|| {
                        companion_bot_user_id.and_then(|uid| {
                            self.miniapps
                                .fabushi_bots
                                .iter()
                                .find(|fb| fb.bot_user_id == uid)
                                .map(|fb| fb.username.trim().trim_start_matches('@').to_string())
                                .or_else(|| {
                                    self.miniapps
                                        .my_bots
                                        .iter()
                                        .find(|b| b.bot_user_id == uid)
                                        .map(|b| {
                                            b.username.trim().trim_start_matches('@').to_string()
                                        })
                                })
                                .filter(|s| !s.is_empty())
                        })
                    });

                let description = {
                    let desc = rec.manifest.description.trim();
                    if !desc.is_empty() {
                        desc.to_string()
                    } else {
                        rec.manifest
                            .listing
                            .as_ref()
                            .and_then(|l| l.tagline.as_deref())
                            .map(str::trim)
                            .unwrap_or("")
                            .to_string()
                    }
                };
                let version = if !rec.version.trim().is_empty() {
                    rec.version.trim().to_string()
                } else {
                    rec.manifest.version.trim().to_string()
                };
                let status_label = match rec.status {
                    InstalledAppStatus::Active => tr_str(&lang, "已启用", "Active"),
                    InstalledAppStatus::Disabled => tr_str(&lang, "已停用", "Disabled"),
                    InstalledAppStatus::Quarantined => tr_str(&lang, "已隔离", "Quarantined"),
                    InstalledAppStatus::SafeDisabled => tr_str(&lang, "安全停用", "Safe Disabled"),
                }
                .to_string();
                let has_ui = rec.manifest.entry.web_index.is_some()
                    || rec.manifest.entry.ui_schema.is_some();
                let has_rollback = rec.previous_slot.is_some() && rec.previous_version.is_some();

                SettingsPluginItem {
                    app_id: rec.app_id.clone(),
                    slug: rec.slug.clone(),
                    name: if rec.name.trim().is_empty() {
                        rec.app_id.clone()
                    } else {
                        rec.name.clone()
                    },
                    description,
                    version,
                    enabled: rec.status == InstalledAppStatus::Active,
                    status_label,
                    has_ui,
                    has_rollback,
                    automation_ids,
                    companion_bot_username,
                    companion_bot_user_id,
                    granted_capabilities: rec.granted_capabilities.clone(),
                }
            })
            .collect();
        plugins.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));

        // 2. Installed Mini-Apps & Hosted Web Apps (strictly separated from `.fapp` plugins).
        let mut apps: Vec<SettingsAppItem> = Vec::new();
        let mut seen_app_keys: HashSet<String> = HashSet::new();

        for rec in &hosted_records {
            let id_key = rec.app_id.trim().to_ascii_lowercase();
            let slug_key = rec.slug.trim().to_ascii_lowercase();
            let url_key = rec.launch_url.trim().to_ascii_lowercase();
            if id_key.is_empty() || !seen_app_keys.insert(id_key) {
                continue;
            }
            if !slug_key.is_empty() {
                seen_app_keys.insert(slug_key);
            }
            if !url_key.is_empty() {
                seen_app_keys.insert(url_key);
            }
            let title = if !rec.name.trim().is_empty() {
                rec.name.trim().to_string()
            } else if !rec.slug.trim().is_empty() {
                rec.slug.trim().to_string()
            } else {
                rec.app_id.clone()
            };
            let description = {
                let d = rec.manifest.description.trim();
                if !d.is_empty() {
                    d.to_string()
                } else {
                    rec.attribution_text.trim().to_string()
                }
            };
            let bot_username = rec
                .manifest
                .compat
                .as_ref()
                .and_then(|c| c.bot_username.as_deref())
                .map(|s| s.trim().trim_start_matches('@').to_string())
                .unwrap_or_default();
            apps.push(SettingsAppItem {
                id: rec.app_id.clone(),
                title,
                description,
                category: rec.manifest.category.trim().to_string(),
                bot_username,
                short_name: rec.slug.clone(),
                web_url: rec.launch_url.clone(),
                is_hosted_fapp: true,
                enabled: rec.status == InstalledAppStatus::Active,
            });
        }

        for m in &self.miniapps.installed_miniapps {
            if crate::components::bots::fapp_host::is_fabushi_app_uri(&m.web_url) {
                continue;
            }
            let id = if !m.app_id.trim().is_empty() {
                m.app_id.trim().to_string()
            } else {
                format!("{}:{}", m.bot_username.trim(), m.short_name.trim())
            };
            let id_key = id.to_ascii_lowercase();
            let pair_key = format!(
                "bot:{}:{}",
                m.bot_username.trim().trim_start_matches('@').to_ascii_lowercase(),
                m.short_name.trim().to_ascii_lowercase()
            );
            let url_key = m.web_url.trim().to_ascii_lowercase();
            if seen_app_keys.contains(&id_key)
                || seen_app_keys.contains(&pair_key)
                || (!url_key.is_empty() && seen_app_keys.contains(&url_key))
            {
                continue;
            }
            seen_app_keys.insert(id_key);
            seen_app_keys.insert(pair_key);
            if !url_key.is_empty() {
                seen_app_keys.insert(url_key);
            }
            let title = if !m.title.trim().is_empty() {
                m.title.trim().to_string()
            } else if !m.short_name.trim().is_empty() {
                m.short_name.trim().to_string()
            } else {
                id.clone()
            };
            apps.push(SettingsAppItem {
                id,
                title,
                description: m.description.trim().to_string(),
                category: m.category.trim().to_string(),
                bot_username: m.bot_username.trim().trim_start_matches('@').to_string(),
                short_name: m.short_name.trim().to_string(),
                web_url: m.web_url.trim().to_string(),
                is_hosted_fapp: false,
                enabled: true,
            });
        }
        apps.sort_by(|a, b| a.title.to_lowercase().cmp(&b.title.to_lowercase()));

        // 3. Assistants / Bots (`fabushi_bots` + `my_bots`, deduplicated by `bot_user_id` / username).
        let mut assistants: Vec<SettingsAssistantItem> = Vec::new();
        let mut seen_bot_uids: HashSet<i64> = HashSet::new();
        let mut seen_bot_uns: HashSet<String> = HashSet::new();

        for fb in &self.miniapps.fabushi_bots {
            let un = fb.username.trim().trim_start_matches('@').to_string();
            let un_key = un.to_ascii_lowercase();
            if (fb.bot_user_id > 0 && !seen_bot_uids.insert(fb.bot_user_id))
                || (!un_key.is_empty() && !seen_bot_uns.insert(un_key))
            {
                continue;
            }
            let has_main_app = self.miniapps.my_bots.iter().any(|b| {
                b.has_main_app
                    && ((fb.bot_user_id > 0 && b.bot_user_id == fb.bot_user_id)
                        || (!un.is_empty()
                            && b.username
                                .trim()
                                .trim_start_matches('@')
                                .eq_ignore_ascii_case(&un)))
            });
            let companion_chat_id = fb.companion_chat_id.filter(|&c| c > 0).or_else(|| {
                self.lookup_bot_dm_chat_id(
                    (fb.bot_user_id > 0).then_some(fb.bot_user_id),
                    (!un.is_empty()).then_some(un.as_str()),
                    cx,
                )
            });
            let display_name = if !fb.display_name.trim().is_empty() {
                fb.display_name.trim().to_string()
            } else if !un.is_empty() {
                format!("@{un}")
            } else {
                fb.agent_id.clone()
            };
            assistants.push(SettingsAssistantItem {
                bot_user_id: fb.bot_user_id,
                agent_id: fb.agent_id.clone(),
                username: un,
                display_name,
                description: if !fb.description.trim().is_empty() {
                    fb.description.trim().to_string()
                } else {
                    fb.title.trim().to_string()
                },
                preferred_model: fb.preferred_model.trim().to_string(),
                enabled: !fb.hidden_from_sidebar,
                companion_chat_id,
                has_main_app,
                skills_count: fb.skills_count as u32,
                avatar_shape: fb.avatar_shape.clone(),
                avatar_color: fb.avatar_color.clone(),
            });
        }

        for bot in &self.miniapps.my_bots {
            let un = bot.username.trim().trim_start_matches('@').to_string();
            let un_key = un.to_ascii_lowercase();
            if (bot.bot_user_id > 0 && !seen_bot_uids.insert(bot.bot_user_id))
                || (!un_key.is_empty() && !seen_bot_uns.insert(un_key))
            {
                continue;
            }
            let companion_chat_id = self.lookup_bot_dm_chat_id(
                (bot.bot_user_id > 0).then_some(bot.bot_user_id),
                (!un.is_empty()).then_some(un.as_str()),
                cx,
            );
            let display_name = if !bot.display_name.trim().is_empty() {
                bot.display_name.trim().to_string()
            } else if !un.is_empty() {
                format!("@{un}")
            } else {
                format!("Bot #{}", bot.bot_user_id)
            };
            let skills_count = rt_opt
                .as_ref()
                .and_then(|rt| {
                    let ob_id = self
                        .bot_fusion
                        .agent_map
                        .get(bot.agent_id.trim())
                        .map(String::as_str)
                        .unwrap_or(bot.agent_id.trim());
                    (!ob_id.is_empty())
                        .then(|| rt.skills().list_skills(ob_id).ok())
                        .flatten()
                })
                .map(|list| list.into_iter().filter(|s| s.enabled).count() as u32)
                .unwrap_or(0);
            assistants.push(SettingsAssistantItem {
                bot_user_id: bot.bot_user_id,
                agent_id: bot.agent_id.clone(),
                username: un,
                display_name,
                description: if !bot.description.trim().is_empty() {
                    bot.description.trim().to_string()
                } else {
                    bot.about.trim().to_string()
                },
                preferred_model: bot.preferred_model.trim().to_string(),
                enabled: true,
                companion_chat_id,
                has_main_app: bot.has_main_app,
                skills_count,
                avatar_shape: bot.avatar_shape.clone(),
                avatar_color: bot.avatar_color.clone(),
            });
        }

        // 4. MCP Servers (local removable custom servers + host/panel MCP servers, deduplicated).
        let mut mcp_servers: Vec<SettingsMcpItem> = Vec::new();
        let mut seen_mcp_ids: HashSet<String> = HashSet::new();
        let mut seen_mcp_names: HashSet<String> = HashSet::new();
        let connected_apps = self.content_hub.read(cx).marketplace.connected_apps.clone();

        if let Some(ref rt) = rt_opt {
            if let Ok(local_servers) = rt.mcp().list_servers() {
                for srv in local_servers {
                    let id_key = srv.id.trim().to_ascii_lowercase();
                    let name = if !srv.name.trim().is_empty() {
                        srv.name.trim().to_string()
                    } else {
                        srv.id.clone()
                    };
                    if id_key.is_empty() || !seen_mcp_ids.insert(id_key) {
                        continue;
                    }
                    seen_mcp_names.insert(name.to_ascii_lowercase());
                    let transport = match srv.transport {
                        McpTransport::Http => "http",
                        McpTransport::Stdio => "stdio",
                        McpTransport::Sse => "sse",
                    }
                    .to_string();
                    let endpoint = srv
                        .url
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .or_else(|| {
                            srv.command
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                        })
                        .unwrap_or("")
                        .to_string();
                    let subtitle = if !endpoint.is_empty() {
                        format!("{} · {endpoint}", transport.to_uppercase())
                    } else {
                        transport.to_uppercase()
                    };
                    let custom_app_id = format!("custom:{}", srv.id);
                    let conn = connected_apps
                        .iter()
                        .find(|c| c.app_id == custom_app_id || c.app_id == srv.id);
                    let connected = conn
                        .is_some_and(|c| c.status.eq_ignore_ascii_case("connected"))
                        && srv.enabled;
                    let tool_count = conn.map(|c| c.discovered_tools.len()).unwrap_or(0);
                    mcp_servers.push(SettingsMcpItem {
                        id: srv.id,
                        name,
                        subtitle,
                        transport,
                        endpoint,
                        enabled: srv.enabled,
                        connected,
                        tool_count,
                        removable: true,
                    });
                }
            }
        }

        for row in &self.panel_state.mcp_servers {
            let id = if !row.server_id.trim().is_empty() {
                row.server_id.trim().to_string()
            } else {
                row.name.trim().to_string()
            };
            let name = if !row.name.trim().is_empty() {
                row.name.trim().to_string()
            } else {
                id.clone()
            };
            if id.is_empty() {
                continue;
            }
            let id_key = id.to_ascii_lowercase();
            let name_key = name.to_ascii_lowercase();
            if seen_mcp_ids.contains(&id_key) || seen_mcp_names.contains(&name_key) {
                continue;
            }
            seen_mcp_ids.insert(id_key);
            seen_mcp_names.insert(name_key);
            let tool_count = self
                .panel_state
                .mcp_tools
                .iter()
                .filter(|t| {
                    t.server_name.eq_ignore_ascii_case(&name)
                        || t.server_name.eq_ignore_ascii_case(&id)
                })
                .count();
            let connected = row.status.eq_ignore_ascii_case("connected")
                || row.status.eq_ignore_ascii_case("ready")
                || row.status.eq_ignore_ascii_case("online");
            mcp_servers.push(SettingsMcpItem {
                id,
                name,
                subtitle: row.status.clone(),
                transport: "mcp".to_string(),
                endpoint: String::new(),
                enabled: connected,
                connected,
                tool_count,
                removable: false,
            });
        }

        // 5. Skills (Hermes workspace skills + local agent skills + curated system catalog skills).
        let mut skills: Vec<SettingsSkillItem> = Vec::new();
        let mut seen_skill_keys: HashSet<String> = HashSet::new();
        let catalog_skills = &openbot_marketplace_catalog().skills;
        let catalog_slugs: HashSet<String> = catalog_skills
            .iter()
            .map(|s| s.slug.trim().to_ascii_lowercase())
            .collect();

        let hermes_skills = self.tasks_workspace.read(cx).skills.clone();
        for sk in hermes_skills {
            let name = sk.name.trim().to_string();
            if name.is_empty() || !seen_skill_keys.insert(name.to_ascii_lowercase()) {
                continue;
            }
            let category = if sk.category.trim().is_empty() {
                "personal".to_string()
            } else {
                sk.category.trim().to_string()
            };
            skills.push(SettingsSkillItem {
                name,
                description: sk.description.trim().to_string(),
                category,
                is_system: false,
                enabled: sk.enabled,
                approved: sk.approved,
            });
        }

        let mut installed_catalog_slugs: HashSet<String> = HashSet::new();
        if let Some(ref rt) = rt_opt {
            for ag in &rt_agents {
                if let Ok(local_sks) = rt.skills().list_skills(&ag.id) {
                    for sk in local_sks {
                        let slug_key = sk.slug.trim().to_ascii_lowercase();
                        if sk.enabled && !slug_key.is_empty() {
                            installed_catalog_slugs.insert(slug_key.clone());
                        }
                        if !slug_key.is_empty() && catalog_slugs.contains(&slug_key) {
                            continue;
                        }
                        let name = if !sk.name.trim().is_empty() {
                            sk.name.trim().to_string()
                        } else {
                            sk.slug.trim().to_string()
                        };
                        if name.is_empty() {
                            continue;
                        }
                        let name_key = name.to_ascii_lowercase();
                        if seen_skill_keys.contains(&name_key)
                            || (!slug_key.is_empty() && seen_skill_keys.contains(&slug_key))
                        {
                            continue;
                        }
                        seen_skill_keys.insert(name_key);
                        if !slug_key.is_empty() {
                            seen_skill_keys.insert(slug_key);
                        }
                        skills.push(SettingsSkillItem {
                            name,
                            description: sk.description.trim().to_string(),
                            category: "local".to_string(),
                            is_system: false,
                            enabled: sk.enabled,
                            approved: true,
                        });
                    }
                }
            }
        }

        for cat_sk in catalog_skills {
            let slug_key = cat_sk.slug.trim().to_ascii_lowercase();
            let name_key = cat_sk.name.trim().to_ascii_lowercase();
            if seen_skill_keys.contains(&slug_key) || seen_skill_keys.contains(&name_key) {
                continue;
            }
            seen_skill_keys.insert(slug_key.clone());
            seen_skill_keys.insert(name_key);
            skills.push(SettingsSkillItem {
                name: cat_sk.name.clone(),
                description: cat_sk.description.clone(),
                category: cat_sk.category.clone(),
                is_system: true,
                enabled: installed_catalog_slugs.contains(&slug_key),
                approved: true,
            });
        }

        let snapshot = SettingsPluginsSnapshot {
            plugins,
            apps,
            assistants,
            mcp_servers,
            skills,
        };
        self.settings_router.update(cx, |r, rcx| {
            r.sync_plugins_snapshot(snapshot, rcx);
        });
    }

    /// Toggles a personal (Hermes / local runtime) or system catalog skill and refreshes both
    /// Marketplace (`插件 -> 技能`) and Settings (`设置 -> 插件 -> 技能`).
    pub(crate) fn toggle_personal_or_system_skill(
        &mut self,
        name: String,
        enabled: bool,
        is_system: bool,
        cx: &mut Context<Self>,
    ) {
        let needle = name.trim().to_string();
        if needle.is_empty() {
            return;
        }

        // 1. Optimistic update & server sync for Hermes workspace skills.
        let mut matched_hermes = false;
        self.tasks_workspace.update(cx, |w, wcx| {
            if let Some(sk) = w
                .skills
                .iter_mut()
                .find(|s| s.name.trim().eq_ignore_ascii_case(&needle))
            {
                sk.enabled = enabled;
                matched_hermes = true;
                wcx.notify();
            }
        });
        if matched_hermes && self.is_authenticated {
            self.handle_tasks_workspace_action(
                crate::views::global_tasks_workspace::TasksWorkspaceAction::ToggleSkillEnabled {
                    name: needle.clone(),
                    enabled,
                },
                cx,
            );
        }

        // 2. Local native OpenBot runtime skill toggle (existing local skills across agents).
        let mut matched_local = false;
        if let Some(rt) = self.ensure_native_openbot_runtime() {
            let agents = rt.agents().list_agents();
            for ag in &agents {
                if let Ok(list) = rt.skills().list_skills(&ag.id) {
                    for sk in list {
                        if sk.skill_id == needle
                            || sk.slug.trim().eq_ignore_ascii_case(&needle)
                            || sk.name.trim().eq_ignore_ascii_case(&needle)
                        {
                            let _ = rt.skills().set_skill_enabled(&ag.id, &sk.skill_id, enabled);
                            matched_local = true;
                        }
                    }
                }
            }

            // 3. System catalog skill toggle (install/remove on active or first available agent).
            if is_system || (!matched_hermes && !matched_local) {
                if let Some(cat_sk) = fabushi_harness::marketplace::openbot_marketplace_catalog()
                    .skills
                    .iter()
                    .find(|s| {
                        s.slug.eq_ignore_ascii_case(&needle) || s.name.eq_ignore_ascii_case(&needle)
                    })
                {
                    let target_agent_id = self
                        .content_hub
                        .read(cx)
                        .marketplace
                        .bots
                        .first()
                        .map(|b| b.openbot_agent_id.clone())
                        .or_else(|| agents.first().map(|a| a.id.clone()));
                    if let Some(agent_id) = target_agent_id {
                        self.handle_marketplace_toggle_skill_for_agent(
                            cat_sk.slug.clone(),
                            agent_id,
                            enabled,
                            cx,
                        );
                        return;
                    }
                }
            }
        }

        // 4. Mirror to active bot fusion if relevant.
        if !is_system && !matched_hermes && !matched_local {
            self.bot_fusion_toggle_skill(needle, enabled, cx);
        } else {
            self.refresh_active_bot_fusion_snapshot(cx);
        }

        self.sync_marketplace_bots_and_skills(cx);
        self.sync_settings_plugins_snapshot(cx);
    }

    /// Removes a saved online Mini-App (or locally-projected botless hosted shortcut) and re-syncs
    /// both Content Hub and Settings -> Plugins snapshots.
    pub(crate) fn remove_saved_online_miniapp_and_sync(
        &mut self,
        bot_username: String,
        short_name: String,
        cx: &mut Context<Self>,
    ) {
        let lang_c = self.active_lang_id().to_string();
        let clean_bot =
            crate::views::content_hub::app_store_view::sanitize_miniapp_bot_username(&bot_username)
                .map(str::to_string);
        if clean_bot.is_none() {
            let host = self.ensure_fapp_host();
            let matched_hosted: Vec<String> = host
                .list_hosted_installed_records()
                .into_iter()
                .filter(|r| {
                    r.slug.eq_ignore_ascii_case(short_name.trim())
                        || r.app_id.eq_ignore_ascii_case(short_name.trim())
                })
                .map(|r| r.app_id)
                .collect();
            for aid in matched_hosted {
                let _ = host.uninstall_hosted_app(&aid);
            }
            self.miniapps.installed_miniapps.retain(|m| {
                !(crate::views::content_hub::app_store_view::sanitize_miniapp_bot_username(
                    &m.bot_username,
                )
                .is_none()
                    && m.short_name.eq_ignore_ascii_case(&short_name))
            });
            self.show_toast(
                tr_str(&lang_c, "已移出常用", "Removed from My Apps"),
                2600,
                cx,
            );
            self.sync_fapp_contributions(cx);
            self.sync_settings_plugins_snapshot(cx);
            cx.notify();
            return;
        }
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        let bot_un = bot_username;
        let short = short_name;
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let res = fence
                .client
                .uninstall_mini_app_with_token(&fence.token, fence.client_epoch, &bot_un, &short)
                .await;
            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                match res {
                    Ok(_) => {
                        shell.miniapps.installed_miniapps.retain(|m| {
                            !(m.bot_username.eq_ignore_ascii_case(&bot_un)
                                && m.short_name.eq_ignore_ascii_case(&short))
                        });
                        let msg = tr_str(&lang_c, "已移出常用", "Removed from My Apps").to_string();
                        shell.show_toast(msg, 2600, cx);
                        shell.sync_local_miniapps_to_content_hub(cx);
                        shell.sync_settings_plugins_snapshot(cx);
                        shell.refresh_miniapps_catalog(None, cx);
                    }
                    Err(e) => {
                        let msg = if lang_c.starts_with("zh") {
                            format!("移出常用失败: {e}")
                        } else {
                            format!("Failed to remove from My Apps: {e}")
                        };
                        shell.show_toast(msg, 3200, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Handles events emitted by `ContentHubWorkspace`.
    pub fn handle_content_hub_event(&mut self, ev: &ContentHubEvent, cx: &mut Context<Self>) {
        if self.overlays.is_passcode_locked || self.overlays.login_modal_open {
            return;
        }
        if !self.is_authenticated {
            match ev {
                ContentHubEvent::RefreshMyCreations
                | ContentHubEvent::RefreshReviewQueue
                | ContentHubEvent::OpenCreatorBot(_)
                | ContentHubEvent::OpenCreatorBotWithCommand(_)
                | ContentHubEvent::OpenPublishModalForCreation(_)
                | ContentHubEvent::SaveCreationDraft { .. }
                | ContentHubEvent::SubmitCreationForReview { .. }
                | ContentHubEvent::WithdrawCreationReview { .. }
                | ContentHubEvent::UnpublishCreation { .. }
                | ContentHubEvent::DeleteCreation { .. }
                | ContentHubEvent::SubmitReviewDecision { .. }
                | ContentHubEvent::SubmitCreationReview { .. }
                | ContentHubEvent::SubmitGameScore { .. }
                | ContentHubEvent::RemoveSavedOnlineMiniApp { .. }
                | ContentHubEvent::ReportStoreMiniApp { .. }
                | ContentHubEvent::OpenContentReportModal { .. }
                | ContentHubEvent::ForkStoreMiniAppWithBot { .. }
                | ContentHubEvent::OpenMiniAppPublishStudio { .. }
                | ContentHubEvent::MiniAppStudioInspectWebsite { .. }
                | ContentHubEvent::MiniAppStudioPrepareWebsiteDraft
                | ContentHubEvent::MiniAppStudioCoCreateWithBot
                | ContentHubEvent::MiniAppStudioPrepareFappDraft { .. }
                | ContentHubEvent::MiniAppStudioConfirmOfficialReview { .. }
                | ContentHubEvent::MiniAppStudioRefreshSubmissions
                | ContentHubEvent::MiniAppStudioManageSubmission { .. }
                | ContentHubEvent::MiniAppStudioSendFixToBot { .. }
                | ContentHubEvent::MiniAppStudioContinueWithBot { .. }
                | ContentHubEvent::MiniAppStudioLoadRepoPanel { .. }
                | ContentHubEvent::MiniAppStudioPullRepoToLocal { .. }
                | ContentHubEvent::MiniAppStudioLoadRepoDiff { .. }
                | ContentHubEvent::MiniAppStudioRevertRevision { .. }
                | ContentHubEvent::MiniAppStudioBumpVersion { .. }
                | ContentHubEvent::MiniAppStudioPrepareRepoRelease { .. }
                | ContentHubEvent::MiniAppRefreshMySubmissionsAndDomains
                | ContentHubEvent::MiniAppCreateDomainChallenge { .. }
                | ContentHubEvent::MiniAppVerifyDomainChallenge { .. }
                | ContentHubEvent::MiniAppRefreshAdminQueue { .. }
                | ContentHubEvent::MiniAppSubmitAdminDecision { .. } => {
                    let _ = self.require_auth_or_prompt_login(
                        "登录后即可发布与管理云端创作",
                        "Sign in to publish and manage cloud creations",
                        cx,
                    );
                    return;
                }
                _ => {}
            }
        }
        match ev {
            ContentHubEvent::RefreshMyCreations => self.refresh_my_creations(cx),
            ContentHubEvent::RefreshCatalog(sec) => self.refresh_content_hub_catalog(*sec, cx),
            ContentHubEvent::RefreshMarketplaceState => {
                self.sync_marketplace_runtime_state(cx);
                self.refresh_marketplace_from_server(cx);
            }
            ContentHubEvent::RefreshReviewQueue => self.probe_reviewer_queue(cx, true),
            ContentHubEvent::OpenCreatorBot(kind_opt) => {
                let cmd = kind_opt.map(|k| match k {
                    CreationKind::Book => "/newbook ",
                    CreationKind::Music => "/newmusic ",
                    CreationKind::Game => "/newgame ",
                    CreationKind::App => "/mycreations",
                });
                self.open_creator_studio_bot_chat(cmd, cx);
            }
            ContentHubEvent::OpenCreatorBotWithCommand(cmd) => {
                self.open_creator_studio_bot_chat(Some(cmd.as_str()), cx);
            }
            ContentHubEvent::OpenPublishModalForCreation(creation) => {
                self.open_publish_review_modal_for_creation(creation.clone(), cx);
            }
            ContentHubEvent::OpenCreationDetail {
                section,
                creation_id,
                action,
            } => {
                if action.as_deref() == Some("open_in_swipe_feed") {
                    self.leave_workspace_modal_panel_for_hub(cx);
                    self.dismiss_transient_popovers_for_hub(cx);
                    self.open_scenes_workspace_focused(Some(creation_id.clone()), cx);
                    return;
                }
                let redirected_moments_tab = match section {
                    ContentHubSection::Books => Some(MomentsFeedTab::Books),
                    ContentHubSection::Music => Some(MomentsFeedTab::Music),
                    ContentHubSection::Games => Some(MomentsFeedTab::Games),
                    _ => None,
                };
                self.leave_workspace_modal_panel_for_hub(cx);
                self.dismiss_transient_popovers_for_hub(cx);
                if let Some(tab) = redirected_moments_tab {
                    self.open_moments_vertical_tab(tab, cx);
                } else {
                    self.active_panel = ActiveWorkspacePanel::ContentHub(*section);
                    if self.composer.read(cx).is_compose_isolated
                        && !self.is_compose_or_creation_modal_active(cx)
                    {
                        self.exit_compose_or_modal_isolation(true, cx);
                    }
                    self.sync_apple_sidebar_to_active_panel(cx);
                }
                let effective_action = action.clone().or_else(|| {
                    match section {
                        ContentHubSection::Books => Some("read".to_string()),
                        ContentHubSection::Music | ContentHubSection::Games => {
                            Some("play".to_string())
                        }
                        _ => None,
                    }
                });
                self.content_hub.update(cx, |h, hcx| {
                    h.blur_input();
                    if redirected_moments_tab.is_none() {
                        h.set_section(*section);
                    }
                    h.selected_creation_id = Some(creation_id.clone());
                    h.active_action_hint = effective_action;
                    h.active_reviews.clear();
                    h.active_leaderboard.clear();
                    h.review_status_notice = None;
                    if h.selected_catalog_item
                        .as_ref()
                        .is_none_or(|c| c.creation_id != *creation_id)
                    {
                        h.selected_catalog_item = h.find_catalog_item(creation_id).cloned();
                    }
                    if h.selected_detail_creation
                        .as_ref()
                        .is_none_or(|d| d.creation_id != *creation_id)
                    {
                        h.selected_detail_creation = h.find_my_creation(creation_id).cloned();
                    }
                    hcx.notify();
                });
                self.maybe_apply_hub_action_hint(cx);
                self.fetch_creation_detail_fenced(creation_id.clone(), cx);
                self.fetch_creation_reviews_fenced(creation_id.clone(), cx);
                if *section == ContentHubSection::Games {
                    self.fetch_game_leaderboard_fenced(creation_id.clone(), cx);
                }
                cx.notify();
            }
            ContentHubEvent::SaveCreationDraft { creation_id, req } => {
                self.save_creation_draft_fenced(creation_id.clone(), req.clone(), cx);
            }
            ContentHubEvent::SubmitCreationForReview {
                creation_id,
                update_req,
                submit_req,
            } => {
                self.submit_creation_for_review_fenced(
                    creation_id.clone(),
                    update_req.clone(),
                    submit_req.clone(),
                    cx,
                );
            }
            ContentHubEvent::WithdrawCreationReview { creation_id } => {
                self.withdraw_creation_review_fenced(creation_id.clone(), cx);
            }
            ContentHubEvent::UnpublishCreation { creation_id } => {
                self.unpublish_creation_fenced(creation_id.clone(), cx);
            }
            ContentHubEvent::DeleteCreation { creation_id } => {
                self.delete_creation_fenced(creation_id.clone(), cx);
            }
            ContentHubEvent::LoadCreationAudit { creation_id } => {
                self.fetch_creation_audit_fenced(creation_id.clone(), cx);
            }
            ContentHubEvent::SubmitReviewDecision { creation_id, req } => {
                self.submit_review_decision_fenced(creation_id.clone(), req.clone(), cx);
            }
            ContentHubEvent::UpsertCreationState { creation_id, req } => {
                self.upsert_creation_state_fenced(creation_id.clone(), req.clone(), cx);
            }
            ContentHubEvent::LoadCreationReviews { creation_id } => {
                self.fetch_creation_reviews_fenced(creation_id.clone(), cx);
            }
            ContentHubEvent::SubmitCreationReview { creation_id, req } => {
                self.submit_creation_review_fenced(creation_id.clone(), req.clone(), cx);
            }
            ContentHubEvent::LoadGameLeaderboard { creation_id } => {
                self.fetch_game_leaderboard_fenced(creation_id.clone(), cx);
            }
            ContentHubEvent::SubmitGameScore { creation_id, req } => {
                self.submit_game_score_fenced(creation_id.clone(), req.clone(), cx);
            }
            ContentHubEvent::PlayMusicCreation {
                creation,
                track_index,
                shuffle,
            } => {
                self.play_music_creation_in_hub(creation.clone(), *track_index, *shuffle, cx);
            }
            ContentHubEvent::PlayMusicRadio { genre_filter } => {
                self.play_music_radio_in_hub(genre_filter.clone(), cx);
            }
            ContentHubEvent::MusicTransportChanged => {
                self.sync_music_playback_loop(cx);
            }
            ContentHubEvent::LaunchGameSession { creation } => {
                self.launch_game_session_in_hub(creation.clone(), cx);
            }
            ContentHubEvent::CloseGameSession => {
                self.content_hub_state.bump_game_tick_gen();
            }
            ContentHubEvent::LaunchMiniApp {
                bot_username,
                short_name,
                web_url,
            } => {
                if web_url
                    .as_deref()
                    .is_some_and(|u| self.try_launch_fapp_uri(u, cx))
                {
                    return;
                }
                if web_url
                    .as_deref()
                    .is_some_and(|u| self.try_handle_or_swallow_apple_deep_link(u, false, cx))
                {
                    return;
                }
                self.clear_ime_and_blur_content_hub_for_transition(true, cx);
                if let Some(url) = web_url.as_deref().filter(|u| !u.trim().is_empty()) {
                    self.launch_miniapp_with_url(
                        bot_username,
                        short_name,
                        None,
                        MiniAppLaunchMode::DirectLink,
                        None,
                        Some(url.to_string()),
                        cx,
                    );
                } else {
                    self.launch_miniapp(
                        bot_username,
                        short_name,
                        None,
                        MiniAppLaunchMode::DirectLink,
                        None,
                        cx,
                    );
                }
            }
            ContentHubEvent::LaunchMiniAppOnline {
                bot_username,
                short_name,
                web_url,
            } => {
                if web_url
                    .as_deref()
                    .is_some_and(|u| self.try_handle_or_swallow_apple_deep_link(u, false, cx))
                {
                    return;
                }
                self.clear_ime_and_blur_content_hub_for_transition(true, cx);
                let online_url = web_url
                    .as_deref()
                    .filter(|u| {
                        !u.trim().is_empty()
                            && !crate::components::bots::fapp_host::is_fabushi_app_uri(u)
                    })
                    .map(ToString::to_string);
                self.launch_miniapp_online_explicit(
                    bot_username,
                    short_name,
                    None,
                    MiniAppLaunchMode::DirectLink,
                    None,
                    online_url,
                    cx,
                );
            }
            ContentHubEvent::LaunchMiniAppOnlineNewTab {
                bot_username,
                short_name,
                web_url,
            } => {
                if web_url
                    .as_deref()
                    .is_some_and(|u| self.try_handle_or_swallow_apple_deep_link(u, false, cx))
                {
                    return;
                }
                self.clear_ime_and_blur_content_hub_for_transition(true, cx);
                let online_url = web_url
                    .as_deref()
                    .filter(|u| {
                        !u.trim().is_empty()
                            && !crate::components::bots::fapp_host::is_fabushi_app_uri(u)
                    })
                    .map(ToString::to_string);
                self.launch_miniapp_online_new_tab(
                    bot_username,
                    short_name,
                    None,
                    MiniAppLaunchMode::DirectLink,
                    None,
                    online_url,
                    cx,
                );
            }
            ContentHubEvent::RemoveSavedOnlineMiniApp {
                bot_username,
                short_name,
            } => {
                self.remove_saved_online_miniapp_and_sync(
                    bot_username.clone(),
                    short_name.clone(),
                    cx,
                );
            }
            ContentHubEvent::FappManage(action) => {
                self.clear_ime_and_blur_content_hub_for_transition(true, cx);
                self.handle_fapp_manage_action(action.clone(), cx);
            }
            ContentHubEvent::InstallRemoteFapp { app_id, version } => {
                self.download_and_install_remote_fapp(app_id.clone(), version.clone(), true, cx);
            }
            ContentHubEvent::InstallFappAndLaunch { app_id, version } => {
                self.clear_ime_and_blur_content_hub_for_transition(true, cx);
                self.download_and_install_remote_fapp_with_launch(
                    app_id.clone(),
                    version.clone(),
                    true,
                    true,
                    cx,
                );
            }
            ContentHubEvent::LaunchStoreMiniAppItem(item) => {
                self.clear_ime_and_blur_content_hub_for_transition(true, cx);
                self.launch_store_miniapp_item(item, cx);
            }
            ContentHubEvent::ReportStoreMiniApp { app_id, name } => {
                self.miniapp_studio_report_app(app_id.clone(), name.clone(), cx);
            }
            ContentHubEvent::OpenContentReportModal {
                domain,
                target_id,
                target_title,
            } => {
                self.open_content_report_modal(
                    *domain,
                    target_id.clone(),
                    target_title.clone(),
                    cx,
                );
            }
            ContentHubEvent::ForkStoreMiniAppWithBot {
                app_id,
                slug,
                name,
                version,
            } => {
                self.miniapp_studio_fork_store_app(
                    app_id.clone(),
                    slug.clone(),
                    name.clone(),
                    version.clone(),
                    cx,
                );
            }
            ContentHubEvent::OpenMiniAppPublishStudio { initial_tab } => {
                self.miniapp_studio_open_chat_publish_flow(*initial_tab, cx);
            }
            ContentHubEvent::CloseMiniAppPublishStudio => {
                self.content_hub.update(cx, |h, hcx| {
                    h.miniapp_publish_modal.is_open = false;
                    h.miniapp_publish_modal.focused_field = None;
                    h.miniapp_publish_modal.clear_all_preedits();
                    hcx.notify();
                });
            }
            ContentHubEvent::MiniAppStudioInspectWebsite { url } => {
                let is_zh = self.active_lang_id().starts_with("zh");
                let prompt = if is_zh {
                    format!("帮我把网站 {url} 预检、官方 AI 审核并上架到 Fabushi 应用商店")
                } else {
                    format!("Inspect, run Official AI Review, and publish {url} to Fabushi App Store")
                };
                self.miniapp_studio_open_bot_chat_with_prompt(Some(prompt), true, cx);
            }
            ContentHubEvent::MiniAppStudioPrepareWebsiteDraft => {
                self.miniapp_studio_open_chat_publish_flow(
                    crate::views::content_hub::MiniAppStudioTab::Website,
                    cx,
                );
            }
            ContentHubEvent::MiniAppStudioScanLocalProjects => {
                self.miniapp_studio_scan_local_projects(cx);
            }
            ContentHubEvent::MiniAppStudioCoCreateWithBot => {
                self.miniapp_studio_open_chat_publish_flow(
                    crate::views::content_hub::MiniAppStudioTab::FappPackage,
                    cx,
                );
            }
            ContentHubEvent::MiniAppStudioPreviewProject { path } => {
                self.miniapp_studio_preview_project(path.clone(), cx);
            }
            ContentHubEvent::MiniAppStudioPrepareFappDraft { path } => {
                self.miniapp_studio_prepare_fapp_draft(path.clone(), cx);
            }
            ContentHubEvent::PickAndImportPluginArchive => {
                self.pick_and_inspect_plugin_archive(cx);
            }
            ContentHubEvent::ConfirmImportPluginArchive { publish_to_store } => {
                self.confirm_import_plugin_archive(*publish_to_store, cx);
            }
            ContentHubEvent::CancelImportPluginArchive => {
                self.content_hub.update(cx, |h, hcx| {
                    h.pending_plugin_archive_import = None;
                    h.plugin_archive_import_error = None;
                    hcx.notify();
                });
            }
            ContentHubEvent::MiniAppStudioConfirmOfficialReview { draft_id } => {
                self.run_headless_miniapp_review_and_publish(draft_id.clone(), None, cx);
            }
            ContentHubEvent::MiniAppStudioDeclineBotConsent => {
                if let Some(pending) = self.bot_browser.miniapp_studio_pending_consent.take() {
                    let _ = pending.resolve(false);
                }
            }
            ContentHubEvent::MiniAppStudioRefreshSubmissions => {
                self.miniapp_studio_refresh_submissions(cx);
            }
            ContentHubEvent::MiniAppStudioManageSubmission { app_id, action } => {
                self.miniapp_studio_manage_submission(app_id.clone(), action.clone(), cx);
            }
            ContentHubEvent::MiniAppStudioOpenSettingsProviders => {
                self.miniapp_studio_open_settings_providers(cx);
            }
            ContentHubEvent::MiniAppStudioSendFixToBot { prompt } => {
                self.miniapp_studio_open_bot_chat_with_prompt(Some(prompt.clone()), false, cx);
            }
            ContentHubEvent::MiniAppStudioOpenPublishedApp { app_id, slug } => {
                self.miniapp_studio_open_published_app(app_id.clone(), slug.clone(), cx);
            }
            ContentHubEvent::MiniAppStudioCopyText { text, label } => {
                self.miniapp_studio_copy_text(text.clone(), label.clone(), cx);
            }
            ContentHubEvent::SavePersonalWebShortcut { url, title } => {
                self.miniapp_studio_save_personal_web_shortcut(url.clone(), title.clone(), cx);
            }
            ContentHubEvent::MiniAppRefreshMySubmissionsAndDomains => {
                self.miniapp_studio_refresh_submissions_and_domains(cx);
            }
            ContentHubEvent::MiniAppCreateDomainChallenge { host_or_url } => {
                self.miniapp_studio_create_domain_challenge(host_or_url.clone(), cx);
            }
            ContentHubEvent::MiniAppVerifyDomainChallenge {
                challenge_id,
                method,
            } => {
                self.miniapp_studio_verify_domain_challenge(
                    challenge_id.clone(),
                    method.clone(),
                    cx,
                );
            }
            ContentHubEvent::MiniAppRefreshAdminQueue { status } => {
                self.miniapp_studio_refresh_admin_queue(status.clone(), true, cx);
            }
            ContentHubEvent::MiniAppSubmitAdminDecision {
                app_id,
                version,
                decision,
                reason_codes,
                notes,
            } => {
                self.miniapp_studio_submit_admin_decision(
                    app_id.clone(),
                    version.clone(),
                    decision.clone(),
                    reason_codes.clone(),
                    notes.clone(),
                    cx,
                );
            }
            ContentHubEvent::MiniAppStudioContinueWithBot {
                app_id,
                slug,
                name,
                version,
                distribution_kind,
                head_rev_id,
            } => {
                self.miniapp_studio_continue_with_bot(
                    app_id.clone(),
                    slug.clone(),
                    name.clone(),
                    version.clone(),
                    *distribution_kind,
                    head_rev_id.clone(),
                    cx,
                );
            }
            ContentHubEvent::MiniAppStudioLoadRepoPanel { app_id, slug } => {
                self.miniapp_studio_load_repo_panel(app_id.clone(), slug.clone(), cx);
            }
            ContentHubEvent::MiniAppStudioPullRepoToLocal {
                app_id,
                slug,
                fallback_version,
                rev_id,
            } => {
                self.miniapp_studio_pull_repo_to_local(
                    app_id.clone(),
                    slug.clone(),
                    fallback_version.clone(),
                    rev_id.clone(),
                    cx,
                );
            }
            ContentHubEvent::MiniAppStudioLoadRepoDiff {
                app_id,
                from_rev_id,
                to_rev_id,
            } => {
                self.miniapp_studio_load_repo_diff(
                    app_id.clone(),
                    from_rev_id.clone(),
                    to_rev_id.clone(),
                    cx,
                );
            }
            ContentHubEvent::MiniAppStudioRevertRevision {
                app_id,
                slug,
                target_rev_id,
                expected_parent_rev_id,
            } => {
                self.miniapp_studio_revert_revision(
                    app_id.clone(),
                    slug.clone(),
                    target_rev_id.clone(),
                    expected_parent_rev_id.clone(),
                    cx,
                );
            }
            ContentHubEvent::MiniAppStudioRevertLocalCheckpoint {
                app_id,
                slug,
                commit_id,
            } => {
                self.miniapp_studio_revert_local_checkpoint(
                    app_id.clone(),
                    slug.clone(),
                    commit_id.clone(),
                    cx,
                );
            }
            ContentHubEvent::MiniAppStudioBumpVersion {
                app_id,
                slug,
                bump,
                release_notes,
                channel,
                expected_parent_rev_id,
            } => {
                self.miniapp_studio_bump_version(
                    app_id.clone(),
                    slug.clone(),
                    *bump,
                    release_notes.clone(),
                    *channel,
                    expected_parent_rev_id.clone(),
                    cx,
                );
            }
            ContentHubEvent::MiniAppStudioPrepareRepoRelease {
                app_id,
                slug,
                fallback_version,
                channel,
                source_rev_id,
            } => {
                self.miniapp_studio_prepare_repo_release(
                    app_id.clone(),
                    slug.clone(),
                    fallback_version.clone(),
                    *channel,
                    source_rev_id.clone(),
                    cx,
                );
            }
            ContentHubEvent::MiniAppStudioUpdateChannel {
                app_id,
                channel,
                version,
                reason,
            } => {
                self.miniapp_studio_update_channel(
                    app_id.clone(),
                    *channel,
                    version.clone(),
                    reason.clone(),
                    cx,
                );
            }
            ContentHubEvent::MiniAppStudioSaveGitHubSettings {
                app_id,
                repository_url,
                allow_remix,
            } => {
                self.miniapp_studio_save_github_settings(
                    app_id.clone(),
                    repository_url.clone(),
                    *allow_remix,
                    cx,
                );
            }
            ContentHubEvent::MiniAppStudioSetupGitHubWorkflow {
                app_id,
                slug,
                repository_url,
                push,
            } => {
                self.miniapp_studio_setup_github_workflow(
                    app_id.clone(),
                    slug.clone(),
                    repository_url.clone(),
                    *push,
                    cx,
                );
            }
            ContentHubEvent::MiniAppStudioSyncDeveloperKey { direction } => {
                self.miniapp_studio_sync_developer_key(direction.clone(), cx);
            }
            ContentHubEvent::MarketplaceConnectPlugin {
                slug,
                auth_values,
                override_url,
            } => {
                self.handle_marketplace_connect_plugin(
                    slug.clone(),
                    auth_values.clone(),
                    override_url.clone(),
                    cx,
                );
            }
            ContentHubEvent::MarketplaceConnectPublished {
                app_id,
                auth_values,
                override_url,
            } => {
                self.handle_marketplace_connect_published(
                    app_id.clone(),
                    auth_values.clone(),
                    override_url.clone(),
                    cx,
                );
            }
            ContentHubEvent::MarketplaceStartOAuth { slug, override_url } => {
                self.handle_marketplace_start_oauth(slug.clone(), override_url.clone(), cx);
            }
            ContentHubEvent::MarketplaceStartGitHubConnect => {
                self.handle_marketplace_start_github_connect(cx);
            }
            ContentHubEvent::MarketplaceStartGitHubDeviceFlow => {
                self.handle_marketplace_start_github_device_flow(cx);
            }
            ContentHubEvent::MarketplaceCancelConnectorWizard => {
                self.handle_marketplace_cancel_connector_wizard(cx);
            }
            ContentHubEvent::MarketplaceStartConnectorOAuth {
                connector_id,
                place,
                custom_client_id,
                custom_client_secret,
            } => {
                self.handle_marketplace_start_connector_oauth(
                    connector_id.clone(),
                    place.clone(),
                    custom_client_id.clone(),
                    custom_client_secret.clone(),
                    cx,
                );
            }
            ContentHubEvent::MarketplaceSubmitOAuthCallbackUrl { url } => {
                self.handle_marketplace_submit_oauth_callback_url(url.clone(), cx);
            }
            ContentHubEvent::MarketplaceProbeVaultCli { connector_id } => {
                self.handle_marketplace_probe_vault_cli(connector_id.clone(), cx);
            }
            ContentHubEvent::MarketplaceStartProtonPassBrowserLogin => {
                self.handle_marketplace_start_proton_pass_browser_login(cx);
            }
            ContentHubEvent::MarketplaceSetupXConnector => {
                self.handle_marketplace_setup_x_connector(cx);
            }
            ContentHubEvent::MarketplaceCopyText { text, label } => {
                self.handle_marketplace_copy_text(text.clone(), label.clone(), cx);
            }
            ContentHubEvent::MarketplaceProbeApp { app_id } => {
                self.handle_marketplace_probe_app(app_id.clone(), cx);
            }
            ContentHubEvent::MarketplaceConnectNative {
                connector_id,
                account_label,
                credential,
                metadata,
            } => {
                self.handle_marketplace_connect_native(
                    connector_id.clone(),
                    account_label.clone(),
                    credential.clone(),
                    metadata.clone(),
                    cx,
                );
            }
            ContentHubEvent::MarketplaceDisconnectApp { app_id } => {
                self.handle_marketplace_disconnect_app(app_id.clone(), cx);
            }
            ContentHubEvent::MarketplaceSaveCustomMcp {
                edit_server_id,
                name,
                transport,
                command,
                args,
                env,
                working_dir,
                url,
                headers,
            } => {
                self.handle_marketplace_save_custom_mcp(
                    edit_server_id.clone(),
                    name.clone(),
                    *transport,
                    command.clone(),
                    args.clone(),
                    env.clone(),
                    working_dir.clone(),
                    url.clone(),
                    headers.clone(),
                    cx,
                );
            }
            ContentHubEvent::MarketplacePublishCustomApp {
                name,
                tagline,
                category,
                transport,
                command,
                args,
                env,
                url,
                headers,
            } => {
                self.handle_marketplace_publish_custom_app(
                    name.clone(),
                    tagline.clone(),
                    category.clone(),
                    *transport,
                    command.clone(),
                    args.clone(),
                    env.clone(),
                    url.clone(),
                    headers.clone(),
                    cx,
                );
            }
            ContentHubEvent::MarketplaceTestCustomMcp {
                name,
                transport,
                command,
                args,
                env,
                working_dir,
                url,
                headers,
            } => {
                self.handle_marketplace_test_custom_mcp(
                    name.clone(),
                    *transport,
                    command.clone(),
                    args.clone(),
                    env.clone(),
                    working_dir.clone(),
                    url.clone(),
                    headers.clone(),
                    cx,
                );
            }
            ContentHubEvent::MarketplaceRemoveCustomMcp { server_id } => {
                self.handle_marketplace_remove_custom_mcp(server_id.clone(), cx);
            }
            ContentHubEvent::MarketplaceToggleServerAgentAccess {
                server_id,
                agent_id,
                allowed,
            } => {
                self.handle_marketplace_toggle_server_agent_access(
                    server_id.clone(),
                    agent_id.clone(),
                    *allowed,
                    cx,
                );
            }
            ContentHubEvent::MarketplaceAddAgent { slug } => {
                self.handle_marketplace_add_agent(slug.clone(), cx);
            }
            ContentHubEvent::MarketplaceOpenAgentChat { slug } => {
                self.handle_marketplace_open_agent_chat(slug.clone(), cx);
            }
            ContentHubEvent::MarketplaceToggleSkillForAgent {
                slug,
                agent_id,
                install,
            } => {
                self.handle_marketplace_toggle_skill_for_agent(
                    slug.clone(),
                    agent_id.clone(),
                    *install,
                    cx,
                );
            }
            ContentHubEvent::MarketplaceRunPrompt { app_name, prompt } => {
                self.handle_marketplace_run_prompt(app_name.clone(), prompt.clone(), cx);
            }
            ContentHubEvent::MarketplaceOpenExternalUrl { url } => {
                self.open_external_url_with_toast(url, cx);
            }
            ContentHubEvent::MarketplaceCopyLink { url } => {
                self.handle_marketplace_copy_link(url.clone(), cx);
            }
            ContentHubEvent::OpenPluginsSettings { initial_tab } => {
                self.navigate_settings_to(SettingsSectionType::Plugins, cx);
                self.settings_router.update(cx, |r, rcx| {
                    r.set_plugins_tab(*initial_tab, rcx);
                });
                self.sync_settings_plugins_snapshot(cx);
            }
            ContentHubEvent::OpenCreateAssistantModal => {
                self.open_fabushi_creator_modal(cx);
            }
            ContentHubEvent::TogglePersonalSkill { name, enabled } => {
                self.toggle_personal_or_system_skill(name.clone(), *enabled, false, cx);
            }
            ContentHubEvent::OpenBotChatByUsername { bot_username } => {
                self.leave_workspace_modal_panel_for_hub(cx);
                self.dismiss_transient_popovers_for_hub(cx);
                self.open_bot_chat_by_username(bot_username, cx);
            }
            ContentHubEvent::CloseQuickDrawer => {
                self.toggle_quick_creations_drawer(false, cx);
            }
            ContentHubEvent::ClosePublishReviewModal => {
                self.close_publish_review_modal(cx);
            }
            ContentHubEvent::NavigateSection(sec) => {
                self.switch_to_content_hub(*sec, cx);
            }
            ContentHubEvent::FocusInputTaken => {
                let hub_focus_unoccluded = if self.is_publish_review_modal_active(cx) {
                    self.overlays.computer_overlay.is_none()
                } else if matches!(self.active_panel, ActiveWorkspacePanel::ContentHub(_)) {
                    self.is_content_hub_input_active(cx)
                } else if matches!(
                    self.active_panel,
                    ActiveWorkspacePanel::Browser | ActiveWorkspacePanel::Community
                ) {
                    self.is_base_workspace_unoccluded(cx)
                        && self.content_hub.read(cx).has_focused_input(false)
                } else {
                    self.is_chats_inline_unoccluded(cx)
                        && self.content_hub.read(cx).has_focused_input(false)
                };
                if !hub_focus_unoccluded {
                    return;
                }
                self.clear_all_ime_preedits(cx);
                self.blur_composer_and_cancel_ime(cx);
                self.blur_community_if_focused(cx);
                self.sidebar.update(cx, |sb, scx| {
                    if sb.search_focused {
                        sb.search_focused = false;
                        scx.notify();
                    }
                });
                self.stage.update(cx, |st, stcx| {
                    let mut changed = false;
                    if st.active_bot_card_field.is_some() {
                        st.blur_bot_card_input();
                        changed = true;
                    }
                    if st.search_open {
                        st.search_open = false;
                        changed = true;
                    }
                    if changed {
                        stcx.notify();
                    }
                });
                self.inspector.update(cx, |ins, icx| {
                    if ins.is_bot_input_active() {
                        ins.blur_bot_input();
                        icx.notify();
                    }
                });
                cx.notify();
            }
        }
    }

    /// Renders the sidebar-adjacent Quick Creations Drawer sibling pane.
    pub fn render_quick_creations_drawer_pane(&self, cx: &mut Context<Self>) -> AnyElement {
        render_quick_creations_drawer(self.content_hub.clone(), cx)
    }

    /// Renders the centered `PublishReviewModal` sheet overlay without forcing `Chats` on backdrop close.
    pub fn render_publish_review_modal_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        let pal = self.theme_state.palette;
        let modal_w = pal.scaled_px(640.0).min(780.0);
        let modal_h = pal.scaled_px(680.0).min(760.0);
        div()
            .id("publish-review-modal-backdrop")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .p(px(16.0))
            .occlude()
            .bg(macos_modal_backdrop_rgba(pal))
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.close_publish_review_modal(cx)),
            )
            .child(
                macos_modal_card("publish-review-modal-box", pal)
                    .w(px(modal_w))
                    .h(px(modal_h))
                    .max_w_full()
                    .max_h_full()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(render_publish_review_modal_body(
                        self.content_hub.clone(),
                        cx,
                    )),
            )
            .into_any_element()
    }
}

impl AppShell {
    pub(crate) fn sync_local_miniapps_to_content_hub(&mut self, cx: &mut Context<Self>) {
        let format_deep_link = |m: &gpui_telegram_proto::miniapp_contracts::MiniAppEntry| {
            if let Some(handle) =
                crate::views::content_hub::app_store_view::sanitize_miniapp_bot_username(
                    &m.bot_username,
                )
            {
                format!("tg://miniapp/{handle}/{}", m.short_name)
            } else if !m.short_name.trim().is_empty() {
                format!("fabushi://apps/{}", m.short_name.trim())
            } else {
                m.web_url.clone()
            }
        };
        let fallback: Vec<AppStoreMiniAppEntry> = self
            .miniapps
            .catalog_miniapps
            .iter()
            .map(|m| AppStoreMiniAppEntry {
                bot_user_id: m.bot_user_id,
                bot_username: m.bot_username.clone(),
                short_name: m.short_name.clone(),
                title: m.title.clone(),
                description: m.description.clone(),
                web_url: m.web_url.clone(),
                icon_url: None,
                deep_link: format_deep_link(m),
            })
            .collect();
        let installed: Vec<AppStoreMiniAppEntry> = self
            .miniapps
            .installed_miniapps
            .iter()
            .map(|m| AppStoreMiniAppEntry {
                bot_user_id: m.bot_user_id,
                bot_username: m.bot_username.clone(),
                short_name: m.short_name.clone(),
                title: m.title.clone(),
                description: m.description.clone(),
                web_url: m.web_url.clone(),
                icon_url: None,
                deep_link: format_deep_link(m),
            })
            .collect();
        let fapp_records = self.miniapps.fapp_installed_records.clone();
        self.content_hub.update(cx, |h, hcx| {
            h.local_miniapps_fallback = fallback;
            h.installed_miniapps = installed;
            h.installed_fapp_records = fapp_records;
            hcx.notify();
        });
        self.sync_moments_vertical_snapshots(cx);
    }

    /// Hydrates cached cloud creations/catalog synchronously on login and launches fenced network syncs.
    pub fn refresh_content_hub_on_login(&mut self, cx: &mut Context<Self>) {
        if !self.is_authenticated {
            return;
        }
        self.content_hub_state.creator_bot_chat_in_flight = false;
        let cached_creations = self.client.load_cached_my_creations(None, None);
        let cached_states = self.client.load_cached_my_creation_states();
        let cached_books = self
            .client
            .load_cached_public_catalog(Some(CreationKind::Book));
        let cached_music = self
            .client
            .load_cached_public_catalog(Some(CreationKind::Music));
        let cached_games = self
            .client
            .load_cached_public_catalog(Some(CreationKind::Game));
        let cached_apps = self
            .client
            .load_cached_public_catalog(Some(CreationKind::App));
        self.content_hub.update(cx, |h, hcx| {
            if !cached_creations.is_empty() {
                h.set_my_creations(cached_creations);
            }
            for st in cached_states {
                h.my_creation_states.insert(st.creation_id.clone(), st);
            }
            if !cached_books.is_empty() {
                h.books_catalog = cached_books;
            }
            if !cached_music.is_empty() {
                h.music_catalog = cached_music;
            }
            if !cached_games.is_empty() {
                h.games_catalog = cached_games;
            }
            if !cached_apps.is_empty() {
                h.appstore_catalog.apps = cached_apps;
            }
            hcx.notify();
        });
        self.sync_local_miniapps_to_content_hub(cx);
        self.sync_apple_sidebar_badges(cx);
        self.refresh_my_creations(cx);
        self.probe_reviewer_queue(cx, false);
    }

    /// Runs a fenced cloud delta sync for the current user's creations and creation states.
    pub fn refresh_my_creations(&mut self, cx: &mut Context<Self>) {
        if !self.is_authenticated {
            return;
        }
        let req_gen = self.content_hub_state.bump_creations_gen();
        let Some(fence) = build_hub_fence(self, req_gen) else {
            return;
        };
        self.content_hub.update(cx, |h, hcx| {
            h.is_loading_creations = true;
            hcx.notify();
        });
        let client = self.client.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let creations_res = client.sync_my_creations_with_cache().await;
            let states_res = client.sync_my_creation_states_with_cache(None).await;
            let _ = weak.update(app, |shell, cx| {
                if !hub_fence_matches(&fence, shell, shell.content_hub_state.creations_request_gen)
                {
                    return;
                }
                let modal_closed_by_delete = shell.content_hub.update(cx, |h, hcx| {
                    let was_modal_open = h.publish_modal.is_open;
                    h.is_loading_creations = false;
                    match creations_res {
                        Ok(items) => {
                            h.set_my_creations(items);
                            h.error_message = None;
                        }
                        Err(err) => {
                            h.error_message = Some(err.to_string());
                        }
                    }
                    if let Ok(states) = states_res {
                        h.my_creation_states.clear();
                        for st in states {
                            h.my_creation_states.insert(st.creation_id.clone(), st);
                        }
                    }
                    hcx.notify();
                    was_modal_open && !h.publish_modal.is_open
                });
                if modal_closed_by_delete
                    && !shell.overlays.is_passcode_locked
                    && shell.overlays.computer_overlay.is_none()
                {
                    shell.clear_all_ime_preedits(cx);
                }
                shell.sync_apple_sidebar_badges(cx);
                shell.sync_moments_vertical_snapshots(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Refreshes the public catalog feed for `section` using `SessionRequestFence`.
    pub fn refresh_content_hub_catalog(
        &mut self,
        section: ContentHubSection,
        cx: &mut Context<Self>,
    ) {
        if !self.is_authenticated {
            return;
        }
        if section == ContentHubSection::Marketplace {
            self.sync_marketplace_runtime_state(cx);
            return;
        }
        if section == ContentHubSection::MyCreations {
            self.refresh_my_creations(cx);
            return;
        }
        let req_gen = self.content_hub_state.bump_catalog_gen_for(section);
        let Some(fence) = build_hub_fence(self, req_gen) else {
            return;
        };
        let is_section_visible_in_hub = |shell: &AppShell, cx: &gpui::App| {
            shell.active_panel == ActiveWorkspacePanel::ContentHub(section)
                || (shell.active_panel
                    == ActiveWorkspacePanel::ContentHub(ContentHubSection::Marketplace)
                    && matches!(
                        (shell.content_hub.read(cx).marketplace.active_tab, section),
                        (
                            MarketplaceNavTab::Apps
                                | MarketplaceNavTab::MiniApps
                                | MarketplaceNavTab::Plugins,
                            ContentHubSection::AppStore
                        )
                            | (MarketplaceNavTab::Books, ContentHubSection::Books)
                            | (MarketplaceNavTab::Games, ContentHubSection::Games)
                    ))
        };
        let is_active_section = is_section_visible_in_hub(self, cx);
        let (query_opt, sort_mode) = if is_active_section {
            let h = self.content_hub.read(cx);
            let q = h.catalog_search.text.trim().to_string();
            ((!q.is_empty()).then_some(q), h.sort_mode)
        } else {
            // Background WS or post-approval refresh of an inactive vertical MUST NOT inherit
            // another vertical's search query or flip the active vertical's loading spinner.
            (None, CatalogSortMode::Featured)
        };
        if is_active_section {
            self.content_hub.update(cx, |h, hcx| {
                h.is_loading_catalog = true;
                hcx.notify();
            });
        }
        let client = self.client.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let q_ref = query_opt.as_deref();
            if section == ContentHubSection::AppStore {
                let fapp_query = gpui_telegram_client::net::FappCatalogQuery {
                    q: query_opt.clone(),
                    category: None,
                    platform: Some(
                        gpui_telegram_proto::miniapp_package_contracts::AppPlatform::Desktop,
                    ),
                    trust_tier: None,
                };
                let (res, fapp_res) = futures::future::join(
                    client.list_catalog_appstore(q_ref, None, Some(sort_mode), Some(50), Some(0)),
                    client.list_fapp_catalog(&fapp_query),
                )
                .await;
                let _ = weak.update(app, |shell, cx| {
                    if !hub_fence_matches(
                        &fence,
                        shell,
                        shell.content_hub_state.catalog_gen_for(section),
                    ) {
                        return;
                    }
                    let still_active = shell.active_panel
                        == ActiveWorkspacePanel::ContentHub(section)
                        || (shell.active_panel
                            == ActiveWorkspacePanel::ContentHub(ContentHubSection::Marketplace)
                            && matches!(
                                shell.content_hub.read(cx).marketplace.active_tab,
                                MarketplaceNavTab::Apps
                                    | MarketplaceNavTab::MiniApps
                                    | MarketplaceNavTab::Plugins
                            ));
                    shell.sync_fapp_contributions(cx);
                    shell.content_hub.update(cx, |h, hcx| {
                        if still_active {
                            h.is_loading_catalog = false;
                        }
                        if let Ok(resp) = res {
                            h.appstore_catalog = resp;
                            if let Some(sel_id) = h.selected_creation_id.clone() {
                                if let Some(found) = h.find_catalog_item(&sel_id).cloned() {
                                    h.selected_catalog_item = Some(found);
                                }
                            }
                            if still_active {
                                h.error_message = None;
                            }
                        }
                        if let Ok(fapp_catalog) = fapp_res {
                            h.remote_fapp_catalog = fapp_catalog.items;
                        }
                        hcx.notify();
                    });
                    if shell.community_workspace.is_some() {
                        shell.sync_moments_vertical_snapshots(cx);
                    } else if shell.scenes_workspace.is_some() {
                        shell.push_moments_items_to_scenes_workspace(cx);
                    }
                    if shell.is_authenticated
                        && shell.content_hub.read(cx).miniapp_gov.admin_access
                            == ReviewerAccessState::Unknown
                    {
                        shell.miniapp_studio_refresh_admin_queue(
                            Some("published".to_string()),
                            false,
                            cx,
                        );
                    }
                    cx.notify();
                });
            } else {
                let kind = section.creation_kind();
                let res = client
                    .sync_public_catalog_with_cache(
                        kind,
                        q_ref,
                        None,
                        Some(sort_mode),
                        Some(50),
                        Some(0),
                    )
                    .await;
                let _ = weak.update(app, |shell, cx| {
                    if !hub_fence_matches(
                        &fence,
                        shell,
                        shell.content_hub_state.catalog_gen_for(section),
                    ) {
                        return;
                    }
                    let still_active = shell.active_panel
                        == ActiveWorkspacePanel::ContentHub(section)
                        || (shell.active_panel
                            == ActiveWorkspacePanel::ContentHub(ContentHubSection::Marketplace)
                            && matches!(
                                (shell.content_hub.read(cx).marketplace.active_tab, section),
                                (MarketplaceNavTab::Books, ContentHubSection::Books)
                                    | (MarketplaceNavTab::Games, ContentHubSection::Games)
                            ));
                    shell.content_hub.update(cx, |h, hcx| {
                        if still_active {
                            h.is_loading_catalog = false;
                        }
                        if let Ok(items) = res {
                            match section {
                                ContentHubSection::Books => h.books_catalog = items,
                                ContentHubSection::Music => h.music_catalog = items,
                                ContentHubSection::Games => h.games_catalog = items,
                                _ => {}
                            }
                            if let Some(sel_id) = h.selected_creation_id.clone() {
                                if let Some(found) = h.find_catalog_item(&sel_id).cloned() {
                                    h.selected_catalog_item = Some(found);
                                }
                            }
                            if still_active {
                                h.error_message = None;
                            }
                        }
                        hcx.notify();
                    });
                    shell.sync_moments_vertical_snapshots(cx);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Probes `/api/v1/creations/review-queue` (silently setting `Forbidden` on HTTP 403).
    pub fn probe_reviewer_queue(&mut self, cx: &mut Context<Self>, user_initiated: bool) {
        if !self.is_authenticated {
            return;
        }
        let req_gen = self.content_hub_state.bump_review_queue_gen();
        let Some(fence) = build_hub_fence(self, req_gen) else {
            return;
        };
        self.content_hub.update(cx, |h, hcx| {
            h.publish_modal.is_loading_queue = true;
            hcx.notify();
        });
        let client = self.client.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = client
                .list_review_queue(Some(CreationReviewStatus::PendingReview), None)
                .await;
            let _ = weak.update(app, |shell, cx| {
                if !hub_fence_matches(
                    &fence,
                    shell,
                    shell.content_hub_state.review_queue_request_gen,
                ) {
                    return;
                }
                let mut toast_err: Option<String> = None;
                let switched_field = shell.content_hub.update(cx, |h, hcx| {
                    let mut switched = false;
                    h.publish_modal.is_loading_queue = false;
                    match res {
                        Ok(list) => {
                            h.publish_modal.reviewer_access = ReviewerAccessState::Allowed;
                            h.apply_review_queue_snapshot(list.items);
                            h.publish_modal.reviewer_error = None;
                            if user_initiated
                                && h.publish_modal.is_open
                                && h.publish_modal.pending_open_reviewer_queue
                            {
                                h.publish_modal.open_reviewer_queue();
                                switched = true;
                            }
                        }
                        Err(HttpClientError::Api { status: 403, .. }) => {
                            h.publish_modal.reviewer_access = ReviewerAccessState::Forbidden;
                            h.publish_modal.review_queue.clear();
                            h.publish_modal.selected_review_id = None;
                            h.publish_modal.show_reviewer_queue_tab = false;
                            h.publish_modal.pending_open_reviewer_queue = false;
                            h.publish_modal.reviewer_error = None;
                            if h.publish_modal.focused_field
                                == Some(PublishModalField::RejectReason)
                            {
                                h.publish_modal.clear_all_preedits();
                                h.publish_modal.focused_field = Some(PublishModalField::Title);
                                switched = h.publish_modal.is_open;
                            }
                        }
                        Err(err) => {
                            if user_initiated {
                                let msg = err.to_string();
                                h.publish_modal.reviewer_error = Some(msg.clone());
                                toast_err = Some(msg);
                            }
                        }
                    }
                    hcx.notify();
                    switched
                });
                if switched_field
                    && !shell.overlays.is_passcode_locked
                    && shell.overlays.computer_overlay.is_none()
                {
                    shell.clear_all_ime_preedits(cx);
                }
                shell.sync_apple_sidebar_badges(cx);
                if let Some(msg) = toast_err {
                    shell.show_toast(msg, 2600, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn fetch_creation_detail_fenced(&mut self, creation_id: String, cx: &mut Context<Self>) {
        if !self.is_authenticated || self.overlays.is_passcode_locked {
            return;
        }
        let req_gen = self.content_hub_state.bump_detail_gen();
        let Some(fence) = build_hub_fence(self, req_gen) else {
            return;
        };
        let client = self.client.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = client.get_creation(&creation_id).await;
            let _ = weak.update(app, |shell, cx| {
                if !hub_fence_matches(&fence, shell, shell.content_hub_state.detail_request_gen) {
                    return;
                }
                if let Ok(dto) = res {
                    let is_owner =
                        Some(dto.owner_user_id) == shell.session_sync.user_id.map(|u| u as i64);
                    let redirect_section = (dto.deleted_at_ms.is_none()
                        && shell.active_panel
                            == ActiveWorkspacePanel::ContentHub(ContentHubSection::MyCreations)
                        && shell.content_hub.read(cx).selected_creation_id.as_deref()
                            == Some(dto.creation_id.as_str()))
                    .then(|| ContentHubSection::from_creation_kind(dto.kind));
                    let modal_closed_by_delete = shell.content_hub.update(cx, |h, hcx| {
                        let was_modal_open = h.publish_modal.is_open;
                        if dto.deleted_at_ms.is_some() {
                            h.evict_public_catalog_item(&dto.creation_id);
                        }
                        if is_owner {
                            h.upsert_my_creation(dto);
                        } else if dto.deleted_at_ms.is_some() {
                            h.record_deleted_creation(&dto.creation_id, dto.cloud_revision);
                            h.publish_modal.prune_review_queue_item(&dto.creation_id);
                            if h.selected_creation_id.as_deref() == Some(dto.creation_id.as_str()) {
                                h.selected_creation_id = None;
                            }
                            if h.selected_detail_creation
                                .as_ref()
                                .is_some_and(|d| d.creation_id == dto.creation_id)
                            {
                                h.selected_detail_creation = None;
                            }
                        } else if !h.is_deleted_at_or_above(&dto.creation_id, dto.cloud_revision) {
                            if dto.review_status != CreationReviewStatus::PendingReview {
                                let stale_for_queue = h
                                    .publish_modal
                                    .review_queue
                                    .iter()
                                    .find(|q| q.creation_id == dto.creation_id)
                                    .is_some_and(|q| dto.cloud_revision < q.cloud_revision);
                                if !stale_for_queue {
                                    h.record_resolved_review(&dto.creation_id, dto.cloud_revision);
                                    h.publish_modal.prune_review_queue_item(&dto.creation_id);
                                }
                            }
                            if h.selected_creation_id.as_deref() == Some(dto.creation_id.as_str())
                                && h.selected_detail_creation.as_ref().is_none_or(|cur| {
                                    cur.creation_id != dto.creation_id
                                        || dto.cloud_revision >= cur.cloud_revision
                                })
                            {
                                h.selected_detail_creation = Some(dto);
                            }
                        }
                        if let Some(target_sec) = redirect_section {
                            h.active_section = target_sec;
                            h.active_sub_tab = target_sec.default_sub_tab().to_string();
                        }
                        hcx.notify();
                        was_modal_open && !h.publish_modal.is_open
                    });
                    if let Some(target_sec) = redirect_section {
                        shell.active_panel = ActiveWorkspacePanel::ContentHub(target_sec);
                        shell.sync_apple_sidebar_to_active_panel(cx);
                    }
                    if modal_closed_by_delete
                        && !shell.overlays.is_passcode_locked
                        && shell.overlays.computer_overlay.is_none()
                    {
                        shell.clear_all_ime_preedits(cx);
                    }
                    shell.sync_apple_sidebar_badges(cx);
                    shell.maybe_apply_hub_action_hint(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn fetch_creation_audit_fenced(&mut self, creation_id: String, cx: &mut Context<Self>) {
        if !self.is_authenticated || self.overlays.is_passcode_locked {
            return;
        }
        let req_gen = self.content_hub_state.bump_audit_gen();
        let Some(fence) = build_hub_fence(self, req_gen) else {
            return;
        };
        let client = self.client.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = client.get_creation_audit(&creation_id).await;
            let _ = weak.update(app, |shell, cx| {
                if !hub_fence_matches(&fence, shell, shell.content_hub_state.audit_request_gen) {
                    return;
                }
                if let Ok(audit) = res {
                    shell.content_hub.update(cx, |h, hcx| {
                        if h.publish_modal.target_creation_id.as_deref()
                            == Some(creation_id.as_str())
                        {
                            h.publish_modal.audit_trail = audit.items;
                            hcx.notify();
                        }
                    });
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn bump_catalog_fences_for_kind(&mut self, kind: CreationKind) -> bool {
        let vertical = ContentHubSection::from_creation_kind(kind);
        self.content_hub_state.bump_catalog_gen_for(vertical);
        let mut bumped_active = self.active_panel == ActiveWorkspacePanel::ContentHub(vertical);
        if vertical != ContentHubSection::AppStore {
            self.content_hub_state
                .bump_catalog_gen_for(ContentHubSection::AppStore);
            bumped_active |=
                self.active_panel == ActiveWorkspacePanel::ContentHub(ContentHubSection::AppStore);
        }
        bumped_active
    }

    pub fn save_creation_draft_fenced(
        &mut self,
        creation_id: String,
        req: UpdateCreationRequest,
        cx: &mut Context<Self>,
    ) {
        if !self.is_authenticated || self.overlays.is_passcode_locked {
            return;
        }
        let req_gen = self.content_hub_state.creations_request_gen;
        let Some(fence) = build_hub_fence(self, req_gen) else {
            self.content_hub.update(cx, |h, hcx| {
                if h.publish_modal.target_creation_id.as_deref() == Some(creation_id.as_str()) {
                    h.publish_modal.is_submitting = false;
                    hcx.notify();
                }
            });
            return;
        };
        let switching_to_private =
            req.visibility == Some(gpui_telegram_proto::creations::CreationVisibility::Private);
        let client = self.client.clone();
        let lang = self.active_lang_id().to_string();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let mut did_unpublish = false;
            let res = match client.update_creation(&creation_id, &req).await {
                Ok(updated)
                    if switching_to_private
                        && (updated.review_status == CreationReviewStatus::Published
                            || updated.has_live_published_version) =>
                {
                    match client.unpublish_creation(&creation_id).await {
                        Ok(unpub) => {
                            did_unpublish = true;
                            Ok(unpub)
                        }
                        Err(err) => Err(err),
                    }
                }
                other => other,
            };
            let _ = weak.update(app, |shell, cx| {
                if !hub_session_fence_matches(&fence, shell) {
                    return;
                }
                match res {
                    Ok(updated) => {
                        let cid = updated.creation_id.clone();
                        let updated_kind = updated.kind;
                        let (was_selected, was_in_review_queue) = {
                            let h = shell.content_hub.read(cx);
                            let selected = h.selected_creation_id.as_deref() == Some(cid.as_str())
                                || h.selected_detail_creation
                                    .as_ref()
                                    .is_some_and(|d| d.creation_id == cid);
                            let in_queue = h
                                .publish_modal
                                .review_queue
                                .iter()
                                .any(|q| q.creation_id == cid);
                            (selected, in_queue)
                        };
                        shell.content_hub_state.bump_creations_gen();
                        if was_in_review_queue || did_unpublish {
                            shell.content_hub_state.bump_review_queue_gen();
                        }
                        let bumped_active_catalog = if did_unpublish {
                            shell.bump_catalog_fences_for_kind(updated_kind)
                        } else {
                            false
                        };
                        if was_selected {
                            shell.content_hub_state.bump_detail_gen();
                        }
                        shell.content_hub.update(cx, |h, hcx| {
                            h.is_loading_creations = false;
                            if was_in_review_queue || did_unpublish {
                                h.publish_modal.is_loading_queue = false;
                            }
                            if bumped_active_catalog {
                                h.is_loading_catalog = false;
                            }
                            if did_unpublish {
                                h.evict_public_catalog_item(&cid);
                            }
                            h.upsert_my_creation(updated);
                            let same_modal = h.publish_modal.is_open
                                && h.publish_modal.target_creation_id.as_deref()
                                    == Some(creation_id.as_str());
                            if same_modal {
                                h.publish_modal.is_submitting = false;
                                h.publish_modal.server_error = None;
                                h.publish_modal.status_notice = Some(if did_unpublish {
                                    tr_str(
                                        &lang,
                                        "已下架并转为私密 · 仅自己可见（免审核）",
                                        "Unpublished & switched to Private — Only visible to you (no review)",
                                    )
                                    .to_string()
                                } else if switching_to_private {
                                    tr_str(
                                        &lang,
                                        "私密发布 · 仅自己可见（免审核）",
                                        "Private publish · Only visible to you (no review)",
                                    )
                                    .to_string()
                                } else {
                                    tr_str(&lang, "云端草稿已保存", "Cloud draft saved")
                                        .to_string()
                                });
                            }
                            hcx.notify();
                        });
                        if did_unpublish {
                            shell.sync_moments_vertical_snapshots(cx);
                        }
                        shell.sync_apple_sidebar_badges(cx);
                    }
                    Err(err) => {
                        let (msg, parsed_errs) = format_creation_mutation_error(&lang, err);
                        shell.content_hub.update(cx, |h, hcx| {
                            let same_modal = h.publish_modal.is_open
                                && h.publish_modal.target_creation_id.as_deref()
                                    == Some(creation_id.as_str());
                            if same_modal {
                                h.publish_modal.is_submitting = false;
                                h.publish_modal.server_error = Some(msg.clone());
                                if let Some(errs) = parsed_errs {
                                    h.publish_modal.validation_errors = errs;
                                }
                                hcx.notify();
                            }
                        });
                        shell.show_toast(msg, 3000, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn submit_creation_for_review_fenced(
        &mut self,
        creation_id: String,
        update_req: Option<UpdateCreationRequest>,
        submit_req: SubmitReviewRequest,
        cx: &mut Context<Self>,
    ) {
        if !self.is_authenticated || self.overlays.is_passcode_locked {
            return;
        }
        let req_gen = self.content_hub_state.creations_request_gen;
        let Some(fence) = build_hub_fence(self, req_gen) else {
            self.content_hub.update(cx, |h, hcx| {
                if h.publish_modal.target_creation_id.as_deref() == Some(creation_id.as_str()) {
                    h.publish_modal.is_submitting = false;
                    hcx.notify();
                }
            });
            return;
        };
        let client = self.client.clone();
        let lang = self.active_lang_id().to_string();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let mut updated_draft: Option<UserCreationDto> = None;
            if let Some(upd) = update_req {
                match client.update_creation(&creation_id, &upd).await {
                    Ok(dto) => {
                        updated_draft = Some(dto);
                    }
                    Err(err) => {
                        let _ = weak.update(app, |shell, cx| {
                            if !hub_session_fence_matches(&fence, shell) {
                                return;
                            }
                            let (msg, parsed_errs) = format_creation_mutation_error(&lang, err);
                            shell.content_hub.update(cx, |h, hcx| {
                                let same_modal = h.publish_modal.is_open
                                    && h.publish_modal.target_creation_id.as_deref()
                                        == Some(creation_id.as_str());
                                if same_modal {
                                    h.publish_modal.is_submitting = false;
                                    h.publish_modal.server_error = Some(msg.clone());
                                    if let Some(errs) = parsed_errs {
                                        h.publish_modal.validation_errors = errs;
                                    }
                                    hcx.notify();
                                }
                            });
                            shell.show_toast(msg, 3000, cx);
                            cx.notify();
                        });
                        return;
                    }
                }
            }
            let res = client
                .submit_creation_for_review(&creation_id, Some(&submit_req))
                .await;
            let _ = weak.update(app, |shell, cx| {
                if !hub_session_fence_matches(&fence, shell) {
                    return;
                }
                match res {
                    Ok(submitted) => {
                        let cid = submitted.creation.creation_id.clone();
                        let was_selected = {
                            let h = shell.content_hub.read(cx);
                            h.selected_creation_id.as_deref() == Some(cid.as_str())
                                || h.selected_detail_creation
                                    .as_ref()
                                    .is_some_and(|d| d.creation_id == cid)
                        };
                        shell.content_hub_state.bump_creations_gen();
                        if was_selected {
                            shell.content_hub_state.bump_detail_gen();
                        }
                        let is_published = submitted.creation.review_status
                            == CreationReviewStatus::Published;
                        let is_private = submitted.creation.visibility
                            == gpui_telegram_proto::creations::CreationVisibility::Private;
                        let verdict_summary = submitted
                            .moderation_verdict
                            .as_ref()
                            .map(|v| {
                                if lang.starts_with("zh") {
                                    format!("{}（{}，{}/100）", v.summary_zh, v.model_id, v.overall_score)
                                } else {
                                    format!("{} ({}, {}/100)", v.summary_en, v.model_id, v.overall_score)
                                }
                            });
                        let creation_kind = submitted.creation.kind;
                        let same_modal = shell.content_hub.update(cx, |h, hcx| {
                            h.is_loading_creations = false;
                            h.upsert_my_creation(submitted.creation);
                            let same_modal = h.publish_modal.is_open
                                && h.publish_modal.target_creation_id.as_deref()
                                    == Some(cid.as_str());
                            if same_modal {
                                h.publish_modal.is_submitting = false;
                                h.publish_modal.server_error = None;
                                h.publish_modal.validation_errors = submitted.validation_errors;
                                h.publish_modal.status_notice = Some(if is_private {
                                    tr_str(
                                        &lang,
                                        "私密发布 · 仅自己可见（免审核）",
                                        "Published privately — Only visible to you (no AI review required)",
                                    )
                                    .to_string()
                                } else if is_published {
                                    if let Some(ref sum) = verdict_summary {
                                        if lang.starts_with("zh") {
                                            format!("官方订阅模型 AI 审核通过 · 已自动上架：{sum}")
                                        } else {
                                            format!("Approved by Official AI Reviewer · Auto-Published: {sum}")
                                        }
                                    } else {
                                        tr_str(
                                            &lang,
                                            "官方订阅模型 AI 审核通过 · 已自动上架",
                                            "Approved by Official Subscription AI Reviewer · Auto-Published",
                                        )
                                        .to_string()
                                    }
                                } else {
                                    verdict_summary.unwrap_or_else(|| {
                                        tr_str(
                                            &lang,
                                            "AI 审核未通过 · 请按建议修改后重新提交",
                                            "AI review did not pass — please revise according to feedback",
                                        )
                                        .to_string()
                                    })
                                });
                            }
                            hcx.notify();
                            same_modal
                        });
                        if same_modal {
                            shell.fetch_creation_audit_fenced(cid, cx);
                        }
                        if is_published {
                            shell.refresh_content_hub_catalog(
                                ContentHubSection::from_creation_kind(creation_kind),
                                cx,
                            );
                            shell.sync_moments_vertical_snapshots(cx);
                        }
                        if shell.content_hub.read(cx).publish_modal.reviewer_access
                            == ReviewerAccessState::Allowed
                        {
                            shell.probe_reviewer_queue(cx, false);
                        }
                        shell.sync_apple_sidebar_badges(cx);
                    }
                    Err(err) => {
                        let (msg, parsed_errs) = format_creation_mutation_error(&lang, err);
                        let applied_updated_draft = updated_draft.is_some();
                        let mut was_in_review_queue = false;
                        if let Some(ref dto) = updated_draft {
                            let cid = dto.creation_id.as_str();
                            let (was_selected, in_queue) = {
                                let h = shell.content_hub.read(cx);
                                let selected = h.selected_creation_id.as_deref() == Some(cid)
                                    || h.selected_detail_creation
                                        .as_ref()
                                        .is_some_and(|d| d.creation_id == cid);
                                let q = h
                                    .publish_modal
                                    .review_queue
                                    .iter()
                                    .any(|item| item.creation_id == cid);
                                (selected, q)
                            };
                            was_in_review_queue = in_queue;
                            shell.content_hub_state.bump_creations_gen();
                            if was_in_review_queue {
                                shell.content_hub_state.bump_review_queue_gen();
                            }
                            if was_selected {
                                shell.content_hub_state.bump_detail_gen();
                            }
                        }
                        shell.content_hub.update(cx, |h, hcx| {
                            if let Some(dto) = updated_draft {
                                h.is_loading_creations = false;
                                if was_in_review_queue {
                                    h.publish_modal.is_loading_queue = false;
                                }
                                // Syncs cloud_revision (R -> R+1) in my_creations and matching
                                // base_creation WITHOUT clobbering user's review_notes or form edits.
                                h.upsert_my_creation(dto);
                            }
                            let same_modal = h.publish_modal.is_open
                                && h.publish_modal.target_creation_id.as_deref()
                                    == Some(creation_id.as_str());
                            if same_modal {
                                h.publish_modal.is_submitting = false;
                                h.publish_modal.server_error = Some(msg.clone());
                                // Applied AFTER upsert_my_creation so server 422 errors win over local recompute.
                                if let Some(errs) = parsed_errs {
                                    h.publish_modal.validation_errors = errs;
                                }
                            }
                            hcx.notify();
                        });
                        if applied_updated_draft {
                            shell.sync_apple_sidebar_badges(cx);
                        }
                        shell.show_toast(msg, 3200, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn withdraw_creation_review_fenced(&mut self, creation_id: String, cx: &mut Context<Self>) {
        if !self.is_authenticated || self.overlays.is_passcode_locked {
            return;
        }
        let Some(fence) = build_hub_fence(self, self.content_hub_state.creations_request_gen)
        else {
            return;
        };
        let client = self.client.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = client.withdraw_creation_review(&creation_id).await;
            let _ = weak.update(app, |shell, cx| {
                if !hub_session_fence_matches(&fence, shell) {
                    return;
                }
                match res {
                    Ok(dto) => {
                        let cid = dto.creation_id.clone();
                        let was_selected = {
                            let h = shell.content_hub.read(cx);
                            h.selected_creation_id.as_deref() == Some(cid.as_str())
                                || h.selected_detail_creation
                                    .as_ref()
                                    .is_some_and(|d| d.creation_id == cid)
                        };
                        shell.content_hub_state.bump_creations_gen();
                        shell.content_hub_state.bump_review_queue_gen();
                        if was_selected {
                            shell.content_hub_state.bump_detail_gen();
                        }
                        shell.content_hub.update(cx, |h, hcx| {
                            h.is_loading_creations = false;
                            h.publish_modal.is_loading_queue = false;
                            h.upsert_my_creation(dto);
                            hcx.notify();
                        });
                        shell.sync_apple_sidebar_badges(cx);
                    }
                    Err(err) => shell.show_toast(err.to_string(), 2600, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn unpublish_creation_fenced(&mut self, creation_id: String, cx: &mut Context<Self>) {
        if !self.is_authenticated || self.overlays.is_passcode_locked {
            return;
        }
        let Some(fence) = build_hub_fence(self, self.content_hub_state.creations_request_gen)
        else {
            return;
        };
        let client = self.client.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = client.unpublish_creation(&creation_id).await;
            let _ = weak.update(app, |shell, cx| {
                if !hub_session_fence_matches(&fence, shell) {
                    return;
                }
                match res {
                    Ok(dto) => {
                        let cid = dto.creation_id.clone();
                        let was_selected = {
                            let h = shell.content_hub.read(cx);
                            h.selected_creation_id.as_deref() == Some(cid.as_str())
                                || h.selected_detail_creation
                                    .as_ref()
                                    .is_some_and(|d| d.creation_id == cid)
                        };
                        shell.content_hub_state.bump_creations_gen();
                        shell.content_hub_state.bump_review_queue_gen();
                        let bumped_active_catalog = shell.bump_catalog_fences_for_kind(dto.kind);
                        if was_selected {
                            shell.content_hub_state.bump_detail_gen();
                        }
                        shell.content_hub.update(cx, |h, hcx| {
                            h.is_loading_creations = false;
                            h.publish_modal.is_loading_queue = false;
                            if bumped_active_catalog {
                                h.is_loading_catalog = false;
                            }
                            h.evict_public_catalog_item(&dto.creation_id);
                            h.upsert_my_creation(dto);
                            hcx.notify();
                        });
                        shell.sync_apple_sidebar_badges(cx);
                    }
                    Err(err) => shell.show_toast(err.to_string(), 2600, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn delete_creation_fenced(&mut self, creation_id: String, cx: &mut Context<Self>) {
        if !self.is_authenticated || self.overlays.is_passcode_locked {
            return;
        }
        let Some(fence) = build_hub_fence(self, self.content_hub_state.creations_request_gen)
        else {
            return;
        };
        let client = self.client.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = client.delete_creation(&creation_id).await;
            let _ = weak.update(app, |shell, cx| {
                if !hub_session_fence_matches(&fence, shell) {
                    return;
                }
                match res {
                    Ok(dto) => {
                        let cid = dto.creation_id.clone();
                        let (was_selected, was_modal_target) = {
                            let h = shell.content_hub.read(cx);
                            let selected = h.selected_creation_id.as_deref() == Some(cid.as_str())
                                || h.selected_detail_creation
                                    .as_ref()
                                    .is_some_and(|d| d.creation_id == cid);
                            let modal_target =
                                h.publish_modal.target_creation_id.as_deref() == Some(cid.as_str());
                            (selected, modal_target)
                        };
                        shell.content_hub_state.bump_creations_gen();
                        shell.content_hub_state.bump_review_queue_gen();
                        let bumped_active_catalog = shell.bump_catalog_fences_for_kind(dto.kind);
                        if was_selected {
                            shell.content_hub_state.bump_detail_gen();
                        }
                        if was_modal_target {
                            shell.content_hub_state.bump_audit_gen();
                        }
                        let modal_closed_by_delete = shell.content_hub.update(cx, |h, hcx| {
                            let was_modal_open = h.publish_modal.is_open;
                            h.is_loading_creations = false;
                            h.publish_modal.is_loading_queue = false;
                            if bumped_active_catalog {
                                h.is_loading_catalog = false;
                            }
                            h.evict_public_catalog_item(&dto.creation_id);
                            h.upsert_my_creation(dto);
                            hcx.notify();
                            was_modal_open && !h.publish_modal.is_open
                        });
                        if modal_closed_by_delete
                            && !shell.overlays.is_passcode_locked
                            && shell.overlays.computer_overlay.is_none()
                        {
                            shell.clear_all_ime_preedits(cx);
                        }
                        shell.sync_apple_sidebar_badges(cx);
                    }
                    Err(err) => shell.show_toast(err.to_string(), 2600, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn submit_review_decision_fenced(
        &mut self,
        creation_id: String,
        mut req: ReviewDecisionRequest,
        cx: &mut Context<Self>,
    ) {
        if !self.is_authenticated || self.overlays.is_passcode_locked {
            return;
        }
        if req.decision == ReviewDecision::Reject {
            let Some(cleaned_reason) = req.reason.as_deref().and_then(
                crate::views::content_hub::publish_review_modal::normalize_non_empty_reason,
            ) else {
                let lang = self.active_lang_id();
                let err = tr_str(
                    lang,
                    "拒绝上架时必须填写退回原因",
                    "Rejection reason is mandatory",
                )
                .to_string();
                self.content_hub.update(cx, |h, hcx| {
                    h.publish_modal.is_submitting = false;
                    h.publish_modal.reviewer_error = Some(err.clone());
                    hcx.notify();
                });
                return;
            };
            req.reason = Some(cleaned_reason);
        }
        let Some(fence) = build_hub_fence(self, self.content_hub_state.review_queue_request_gen)
        else {
            self.content_hub.update(cx, |h, hcx| {
                h.publish_modal.is_submitting = false;
                hcx.notify();
            });
            return;
        };
        let client = self.client.clone();
        let lang = self.active_lang_id().to_string();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = client.submit_review_decision(&creation_id, &req).await;
            let _ = weak.update(app, |shell, cx| {
                if !hub_session_fence_matches(&fence, shell) {
                    return;
                }
                match res {
                    Ok(dto) => {
                        let kind = dto.kind;
                        let reviewed_id = dto.creation_id.clone();
                        let is_owner =
                            Some(dto.owner_user_id) == shell.session_sync.user_id.map(|u| u as i64);
                        let was_selected = {
                            let h = shell.content_hub.read(cx);
                            h.selected_creation_id.as_deref() == Some(reviewed_id.as_str())
                                || h.selected_detail_creation
                                    .as_ref()
                                    .is_some_and(|d| d.creation_id == reviewed_id)
                        };
                        let evict_catalog = dto.deleted_at_ms.is_some()
                            || !dto.has_live_published_version
                            || dto.visibility != CreationVisibility::Public;
                        shell.content_hub_state.bump_review_queue_gen();
                        if is_owner {
                            shell.content_hub_state.bump_creations_gen();
                        }
                        let bumped_active_catalog = if evict_catalog {
                            shell.bump_catalog_fences_for_kind(kind)
                        } else {
                            false
                        };
                        if was_selected {
                            shell.content_hub_state.bump_detail_gen();
                        }
                        let was_modal_target = !shell.overlays.is_passcode_locked
                            && shell.overlays.computer_overlay.is_none()
                            && shell.resolve_input_target(cx)
                                == crate::views::app_shell::shell_input_ime::ShellInputTarget::PublishReviewModal;
                        shell.content_hub.update(cx, |h, hcx| {
                            h.publish_modal.is_submitting = false;
                            h.publish_modal.is_loading_queue = false;
                            if is_owner {
                                h.is_loading_creations = false;
                            }
                            if evict_catalog {
                                if bumped_active_catalog {
                                    h.is_loading_catalog = false;
                                }
                                h.evict_public_catalog_item(&reviewed_id);
                            }
                            if dto.review_status != CreationReviewStatus::PendingReview {
                                h.record_resolved_review(&reviewed_id, dto.cloud_revision);
                            }
                            h.publish_modal.prune_review_queue_item(&reviewed_id);
                            h.publish_modal.reject_reason.clear();
                            h.publish_modal.clear_all_preedits();
                            h.publish_modal.reviewer_error = None;
                            if is_owner {
                                h.upsert_my_creation(dto);
                            } else if dto.deleted_at_ms.is_some() {
                                h.record_deleted_creation(&reviewed_id, dto.cloud_revision);
                                if h.selected_creation_id.as_deref() == Some(reviewed_id.as_str()) {
                                    h.selected_creation_id = None;
                                }
                                if h.selected_detail_creation
                                    .as_ref()
                                    .is_some_and(|d| d.creation_id == reviewed_id)
                                {
                                    h.selected_detail_creation = None;
                                }
                            } else if h.selected_creation_id.as_deref()
                                == Some(reviewed_id.as_str())
                                && h.selected_detail_creation.as_ref().is_none_or(|cur| {
                                    cur.creation_id != reviewed_id
                                        || dto.cloud_revision >= cur.cloud_revision
                                })
                            {
                                h.selected_detail_creation = Some(dto);
                            }
                            hcx.notify();
                        });
                        if was_modal_target {
                            shell.clear_all_ime_preedits(cx);
                        }
                        shell.sync_apple_sidebar_badges(cx);
                        if req.decision == ReviewDecision::Approve {
                            let vertical = ContentHubSection::from_creation_kind(kind);
                            shell.refresh_content_hub_catalog(vertical, cx);
                            if shell.active_panel
                                == ActiveWorkspacePanel::ContentHub(ContentHubSection::AppStore)
                                && vertical != ContentHubSection::AppStore
                            {
                                shell.refresh_content_hub_catalog(ContentHubSection::AppStore, cx);
                            }
                        }
                        let toast = if req.decision == ReviewDecision::Approve {
                            tr_str(&lang, "已审核通过并更新公开板块", "Approved and published")
                        } else {
                            tr_str(&lang, "已退回修改并记录审计原因", "Rejected with reason")
                        };
                        shell.show_toast(toast, 2400, cx);
                    }
                    Err(err) => {
                        let msg = err.to_string();
                        shell.content_hub.update(cx, |h, hcx| {
                            h.publish_modal.is_submitting = false;
                            h.publish_modal.reviewer_error = Some(msg.clone());
                            hcx.notify();
                        });
                        shell.show_toast(msg, 2800, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl AppShell {
    /// Applies an inbound WS `UpdateEvent::UserCreationChanged` frame with monotonic revision guards.
    pub fn handle_ws_user_creation_changed(
        &mut self,
        creation_id: String,
        owner_user_id: i64,
        _kind: CreationKind,
        review_status: CreationReviewStatus,
        cloud_revision: i64,
        cx: &mut Context<Self>,
    ) {
        if !self.is_authenticated {
            return;
        }
        let is_current_owner = self
            .session_sync
            .user_id
            .is_some_and(|uid| uid as i64 == owner_user_id);
        let (is_stale, was_in_review_queue, reviewer_allowed, modal_open) = {
            let h = self.content_hub.read(cx);
            let stale_deleted = h.is_deleted_at_or_above(&creation_id, cloud_revision);
            let stale_resolved = if review_status == CreationReviewStatus::PendingReview {
                h.is_resolved_review_at_or_above(&creation_id, cloud_revision)
            } else {
                h.resolved_review_revisions
                    .get(&creation_id)
                    .is_some_and(|&r| cloud_revision < r)
            };
            let stale_own = is_current_owner
                && h.my_creations
                    .iter()
                    .find(|c| c.creation_id == creation_id)
                    .is_some_and(|existing| {
                        cloud_revision < existing.cloud_revision
                            || (cloud_revision == existing.cloud_revision
                                && review_status != existing.review_status)
                    });
            let stale_base = is_current_owner
                && h.publish_modal.base_creation.as_ref().is_some_and(|b| {
                    b.creation_id == creation_id
                        && (cloud_revision < b.cloud_revision
                            || (cloud_revision == b.cloud_revision
                                && review_status != b.review_status))
                });
            let queue_entry = h
                .publish_modal
                .review_queue
                .iter()
                .find(|q| q.creation_id == creation_id);
            let stale_queue = queue_entry.is_some_and(|q| {
                cloud_revision < q.cloud_revision
                    || (cloud_revision == q.cloud_revision && review_status != q.review_status)
            });
            let stale_detail = h.selected_detail_creation.as_ref().is_some_and(|d| {
                d.creation_id == creation_id
                    && (cloud_revision < d.cloud_revision
                        || (cloud_revision == d.cloud_revision && review_status != d.review_status))
            });
            (
                stale_deleted
                    || stale_resolved
                    || stale_own
                    || stale_base
                    || stale_queue
                    || stale_detail,
                queue_entry.is_some(),
                h.publish_modal.reviewer_access == ReviewerAccessState::Allowed,
                h.publish_modal.is_open,
            )
        };
        if is_stale {
            return;
        }
        let will_probe_queue = reviewer_allowed
            && (review_status == CreationReviewStatus::PendingReview
                || was_in_review_queue
                || modal_open);
        let prune_queue_without_probe = was_in_review_queue
            && review_status != CreationReviewStatus::PendingReview
            && !will_probe_queue;
        if prune_queue_without_probe {
            self.content_hub_state.bump_review_queue_gen();
        }
        self.content_hub.update(cx, |h, hcx| {
            if is_current_owner {
                h.my_creations_revision = h.my_creations_revision.max(cloud_revision);
                if let Some(existing) = h
                    .my_creations
                    .iter_mut()
                    .find(|c| c.creation_id == creation_id)
                {
                    existing.review_status = review_status;
                    existing.cloud_revision = existing.cloud_revision.max(cloud_revision);
                }
                if let Some(base) = h.publish_modal.base_creation.as_mut() {
                    if base.creation_id == creation_id && cloud_revision >= base.cloud_revision {
                        base.review_status = review_status;
                        base.cloud_revision = base.cloud_revision.max(cloud_revision);
                    }
                }
            }
            if let Some(detail) = h.selected_detail_creation.as_mut() {
                if detail.creation_id == creation_id && cloud_revision >= detail.cloud_revision {
                    detail.review_status = review_status;
                    detail.cloud_revision = detail.cloud_revision.max(cloud_revision);
                }
            }
            if review_status != CreationReviewStatus::PendingReview {
                h.record_resolved_review(&creation_id, cloud_revision);
            } else {
                h.clear_resolved_review_if_newer(&creation_id, cloud_revision);
            }
            if was_in_review_queue && review_status != CreationReviewStatus::PendingReview {
                if prune_queue_without_probe {
                    h.publish_modal.is_loading_queue = false;
                }
                h.publish_modal.prune_review_queue_item(&creation_id);
            } else if let Some(q) = h
                .publish_modal
                .review_queue
                .iter_mut()
                .find(|item| item.creation_id == creation_id)
            {
                q.review_status = review_status;
                q.cloud_revision = q.cloud_revision.max(cloud_revision);
            }
            hcx.notify();
        });
        if is_current_owner {
            self.refresh_my_creations(cx);
        }
        if will_probe_queue {
            self.probe_reviewer_queue(cx, false);
        }
        self.sync_apple_sidebar_badges(cx);
        cx.notify();
    }

    /// Applies an inbound WS `UpdateEvent::PublicCatalogChanged` frame with immediate eviction on `"removed"`.
    pub fn handle_ws_public_catalog_changed(
        &mut self,
        creation_id: String,
        kind: CreationKind,
        action: String,
        cx: &mut Context<Self>,
    ) {
        if !self.is_authenticated {
            return;
        }
        let is_removed = action.trim().eq_ignore_ascii_case("removed");
        if is_removed {
            let _ = self
                .client
                .local_store
                .remove_public_catalog_item(&creation_id);
            self.content_hub.update(cx, |h, hcx| {
                h.evict_public_catalog_item(&creation_id);
                hcx.notify();
            });
        }
        let target_section = ContentHubSection::from_creation_kind(kind);
        self.refresh_content_hub_catalog(target_section, cx);
        if self.active_panel == ActiveWorkspacePanel::ContentHub(ContentHubSection::AppStore)
            && target_section != ContentHubSection::AppStore
        {
            self.refresh_content_hub_catalog(ContentHubSection::AppStore, cx);
        } else if is_removed && target_section != ContentHubSection::AppStore {
            self.content_hub_state
                .bump_catalog_gen_for(ContentHubSection::AppStore);
        }
        cx.notify();
    }

    /// Stops playback, wipes in-memory creations/catalogs/review queue, closes modals/drawer,
    /// dismisses the Global Floating Dock, and resets `AppleAppSidebar` on logout or account switch.
    pub fn reset_content_hub_for_logout_or_account_switch(&mut self, cx: &mut Context<Self>) {
        self.content_hub_state.reset_generations();
        if let Some(wv) = self.overlays.floating_dock.dismiss() {
            wv.update(cx, |w, _| w.close());
        }
        self.apple_sidebar.update(cx, |sb, scx| {
            sb.reset_for_logout_or_account_switch();
            scx.notify();
        });
        self.content_hub.update(cx, |h, hcx| {
            h.reset_for_logout_or_account_switch();
            hcx.notify();
        });
    }

    /// Single-point Apple deep-link router + zero-leak smuggling swallow guard.
    /// Returns `true` if `raw` was routed OR swallowed as a malformed/smuggled/unauth Apple payload.
    pub fn try_handle_or_swallow_apple_deep_link(
        &mut self,
        raw: &str,
        allow_url_prefix: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let candidate = if allow_url_prefix {
            unwrap_apple_callback_uri(raw)
        } else {
            raw
        };
        if parse_apple_deep_link(candidate).is_some() {
            let _ = self.handle_apple_deep_link(candidate, cx);
            return true;
        }
        is_apple_deep_link_candidate(raw)
    }

    /// Unified Chat-to-Hub deep-link router for `tg://apple/*` and `creation:open:<kind>:<id>`.
    /// Books, Music, and Games deep links route cleanly into Moments (`动态`) vertical tabs.
    pub fn handle_apple_deep_link(&mut self, uri: &str, cx: &mut Context<Self>) -> bool {
        if !self.is_authenticated || self.overlays.is_passcode_locked {
            return false;
        }
        let Some(link) = parse_apple_deep_link(uri) else {
            return false;
        };
        let section = ContentHubSection::from_deep_link_section(link.section);
        // Dismiss ALL blocking layers strictly top-down (Z #15 -> Z #2) after parse succeeds:
        // Z #15: ComputerWorkbench
        if self.overlays.computer_overlay.is_some() {
            self.hide_remote_computer(cx);
        }
        // Z #14: PublishReviewModal
        self.close_publish_review_modal(cx);
        // Z #13: ModalContainer
        self.community_pending_share = None;
        self.modal_container.update(cx, |m, mcx| {
            if m.is_modal_active() {
                m.hide_all();
                mcx.notify();
            }
        });
        // Z #11..#8: McpTools / TaskCenter / Settings / Calls + NavRail sync
        self.leave_workspace_modal_panel_for_hub(cx);
        // Z #7 & Z #6: CreationModal & ContactsModal
        self.sidebar.update(cx, |sb, scx| {
            let had_modals = sb.active_creation_modal.is_some() || sb.is_contacts_modal_open;
            if sb.active_creation_modal.is_some() {
                sb.close_creation_modal();
            }
            if sb.is_contacts_modal_open {
                sb.close_contacts_modal();
            }
            if had_modals {
                scx.notify();
            }
        });
        // Z #5e / #5d / #5c / #5b: BotProfileBox / MiniAppToS / PendingMiniAppConfirm / CreateManagedBotBox
        if let Some(bx) = self.miniapps.bot_profile_box.take() {
            bx.update(cx, |b, bcx| {
                let was_vis = b.is_visible;
                b.close();
                if was_vis {
                    bcx.notify();
                }
            });
        }
        self.miniapps.miniapp_tos_modal_open = false;
        self.miniapps.pending_miniapp_confirm = None;
        if let Some(bx) = self.miniapps.create_bot_box.take() {
            bx.update(cx, |b, bcx| {
                if b.is_visible {
                    b.is_visible = false;
                    bcx.notify();
                }
            });
        }
        // Z #5a: MiniAppOverlay (only minimize legacy ModalSheet; hide embedded native WKWebViews)
        for ov in self.all_miniapp_entities() {
            let is_modal_sheet = ov.read(cx).presentation_mode
                == crate::components::bots::bot_attach_web_view::MiniAppPresentationMode::ModalSheet;
            if is_modal_sheet {
                self.miniapps.is_miniapp_minimized = true;
                ov.update(cx, |w, wcx| {
                    w.minimize();
                    w.focused_input = None;
                    wcx.notify();
                });
            } else {
                ov.update(cx, |w, wcx| {
                    w.hide_native_webview();
                    w.focused_input = None;
                    wcx.notify();
                });
            }
        }
        // Z #4 / #3 / #2: IvViewer / MediaViewer / TalkMode
        self.overlays.iv_viewer_overlay = None;
        self.overlays.media_viewer_overlay = None;
        if self.rtc_talk.talk_mode_overlay.is_some() {
            self.hide_talk_mode(cx);
        }
        // Transient popovers (AccountPopover, AppleCompose, MainMenuDrawer, searches, composer blur/IME)
        self.dismiss_transient_popovers_for_hub(cx);

        let redirected_moments_tab = match section {
            ContentHubSection::Books => Some(MomentsFeedTab::Books),
            ContentHubSection::Music => Some(MomentsFeedTab::Music),
            ContentHubSection::Games => Some(MomentsFeedTab::Games),
            _ => None,
        };
        if let Some(tab) = redirected_moments_tab {
            self.open_moments_vertical_tab(tab, cx);
        } else {
            self.active_panel = ActiveWorkspacePanel::ContentHub(section);
            if self.composer.read(cx).is_compose_isolated
                && !self.is_compose_or_creation_modal_active(cx)
            {
                self.exit_compose_or_modal_isolation(true, cx);
            }
            self.apple_sidebar.update(cx, |sb, scx| {
                sb.set_active_section(AppleSidebarSection::from_content_hub_section(section));
                scx.notify();
            });
        }
        let needs_detail_fetch = self.content_hub.update(cx, |h, hcx| {
            if redirected_moments_tab.is_some() {
                h.selected_creation_id = link.creation_id.clone();
                h.active_action_hint = link.action.clone().or_else(|| {
                    link.creation_id.as_ref().map(|_| match section {
                        ContentHubSection::Books => "read".to_string(),
                        _ => "play".to_string(),
                    })
                });
                h.selected_catalog_item = link
                    .creation_id
                    .as_deref()
                    .and_then(|cid| h.find_catalog_item(cid).cloned());
                h.selected_detail_creation = link
                    .creation_id
                    .as_deref()
                    .and_then(|cid| h.find_my_creation(cid).cloned());
            } else {
                h.apply_deep_link(&link);
            }
            hcx.notify();
            link.creation_id
                .as_deref()
                .is_some_and(|_| h.selected_detail_creation.is_none())
        });
        self.sync_local_miniapps_to_content_hub(cx);
        if section == ContentHubSection::MyCreations {
            self.refresh_my_creations(cx);
        } else {
            self.refresh_content_hub_catalog(section, cx);
        }
        if let Some(cid) = link.creation_id {
            self.maybe_apply_hub_action_hint(cx);
            if needs_detail_fetch {
                self.fetch_creation_detail_fenced(cid.clone(), cx);
            }
            self.fetch_creation_reviews_fenced(cid.clone(), cx);
            if section == ContentHubSection::Games {
                self.fetch_game_leaderboard_fenced(cid, cx);
            }
        }
        cx.notify();
        true
    }

    /// Opens (or idempotently creates) the 1:1 DM with `@CreatorStudioBot` (`UID 777_020`)
    /// and optionally prefills a slash command such as `/newbook `, `/newmusic `, or `/newgame `.
    pub fn open_creator_studio_bot_chat(
        &mut self,
        prefill_command: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        if !self.is_authenticated || self.overlays.is_passcode_locked {
            return;
        }
        self.close_publish_review_modal(cx);
        self.toggle_quick_creations_drawer(false, cx);
        self.leave_workspace_modal_panel_for_hub(cx);
        self.dismiss_transient_popovers_for_hub(cx);

        let bot_uid = CREATOR_STUDIO_BOT_USER_ID as u64;
        let prefill_owned = prefill_command
            .map(str::trim_start)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let existing_dm_chat_id = self
            .session_sync
            .rich_chats_by_id
            .values()
            .find(|rc| {
                !rc.is_group
                    && !rc.is_channel
                    && !matches!(rc.chat_type, 1 | 2 | 3)
                    && (rc.peer_user_id == Some(bot_uid)
                        || rc.peer_username.as_deref().is_some_and(|u| {
                            u.trim_start_matches('@')
                                .eq_ignore_ascii_case(CREATOR_STUDIO_BOT_USERNAME)
                        }))
            })
            .filter(|rc| rc.chat_id > 0)
            .map(|rc| rc.chat_id as u64)
            .or_else(|| {
                let sb = self.sidebar.read(cx);
                self.session_sync
                    .chat_peer_user_ids
                    .iter()
                    .find(|(cid, pid)| {
                        **pid == bot_uid
                            && !sb.group_chat_ids.contains(cid)
                            && !sb.channel_chat_ids.contains(cid)
                    })
                    .map(|(cid, _)| *cid)
            })
            .or_else(|| {
                self.session_sync.contacts_list.iter().find_map(|c| {
                    (c.user_id == bot_uid)
                        .then_some(c.chat_id)
                        .flatten()
                        .filter(|&id| id > 0)
                        .map(|id| id as u64)
                })
            });

        if let Some(cid) = existing_dm_chat_id {
            self.open_or_select_chat(cid, Some("Creator Studio".to_string()), true, cx);
            self.sync_apple_sidebar_to_active_panel(cx);
            Self::apply_creator_bot_composer_prefill(self, prefill_owned.as_deref(), cx);
            return;
        }

        self.active_panel = ActiveWorkspacePanel::Chats;
        self.sync_nav_rail_destination_silent(NavDestination::Chats, cx);
        self.sync_apple_sidebar_to_active_panel(cx);
        cx.notify();

        if self.content_hub_state.creator_bot_chat_in_flight {
            return;
        }
        let Some(fence) = build_hub_fence(self, self.content_hub_state.creations_request_gen)
        else {
            return;
        };
        self.content_hub_state.creator_bot_chat_in_flight = true;
        let client = self.client.clone();
        let req = CreateChatRequest {
            title: "Creator Studio".to_string(),
            chat_type: Some(serde_json::json!(4)),
            peer_user_id: Some(bot_uid),
            ..Default::default()
        };
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = client.create_chat(&req).await;
            let _ = weak.update(app, |shell, cx| {
                if !hub_session_fence_matches(&fence, shell) {
                    return;
                }
                shell.content_hub_state.creator_bot_chat_in_flight = false;
                match res {
                    Ok(created) => {
                        let cid = created.chat_id.max(0) as u64;
                        shell.session_sync.chat_peer_user_ids.insert(cid, bot_uid);
                        let title = if created.title.trim().is_empty() {
                            "Creator Studio".to_string()
                        } else {
                            created.title
                        };
                        shell.open_or_select_chat(cid, Some(title), true, cx);
                        shell.sync_apple_sidebar_to_active_panel(cx);
                        Self::apply_creator_bot_composer_prefill(
                            shell,
                            prefill_owned.as_deref(),
                            cx,
                        );
                        shell.refresh_chats(cx);
                    }
                    Err(err) => {
                        shell.show_toast(err.to_string(), 2800, cx);
                    }
                }
            });
        })
        .detach();
    }

    fn apply_creator_bot_composer_prefill(
        shell: &mut Self,
        prefill_command: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        if let Some(cmd) = prefill_command.filter(|s| !s.is_empty()) {
            shell.stage.update(cx, |st, st_cx| {
                st.show_bot_start_bar = false;
                st_cx.notify();
            });
            let focus_composer = shell.can_focus_chat_composer(cx);
            shell.composer.update(cx, |c, c_cx| {
                c.set_text(cmd.to_string());
                c.sync_autocomplete();
                c.is_input_focused = focus_composer;
                c_cx.notify();
            });
            cx.notify();
        }
    }
}

impl AppShell {
    /// Applies a pending deep-link or quick-CTA action hint (`read` / `play` / `install`)
    /// once the full `selected_detail_creation` DTO is available in `ContentHubWorkspace`.
    pub fn maybe_apply_hub_action_hint(&mut self, cx: &mut Context<Self>) {
        let (action_opt, detail_opt) = {
            let h = self.content_hub.read(cx);
            (
                h.active_action_hint.clone(),
                h.selected_detail_creation.clone(),
            )
        };
        let (Some(action), Some(detail)) = (action_opt, detail_opt) else {
            return;
        };
        let normalized = action.trim().to_ascii_lowercase();
        match (detail.kind, normalized.as_str()) {
            (CreationKind::Book, "read") => {
                self.content_hub.update(cx, |h, _| {
                    h.active_action_hint = None;
                });
                let _ = self.activate_floating_book_session(
                    &detail,
                    GlobalFloatingDockMode::FullView,
                    cx,
                );
            }
            (CreationKind::Music, "play") => {
                self.content_hub.update(cx, |h, _| {
                    h.active_action_hint = None;
                });
                self.play_music_creation_in_hub(detail, 0, false, cx);
            }
            (CreationKind::Game, "play") => {
                self.content_hub.update(cx, |h, _| {
                    h.active_action_hint = None;
                });
                self.launch_game_session_in_hub(detail, cx);
            }
            (CreationKind::App, "install") => {
                self.content_hub.update(cx, |h, _| {
                    h.active_action_hint = None;
                });
                self.upsert_creation_state_fenced(
                    detail.creation_id.clone(),
                    UpsertCreationStateRequest {
                        in_library: Some(true),
                        ..Default::default()
                    },
                    cx,
                );
            }
            _ => {}
        }
    }

    /// Persists a user creation state update (reading progress/bookmarks, music loved/position,
    /// game save state, app install state) to the server and local SQLite cache.
    pub fn upsert_creation_state_fenced(
        &mut self,
        creation_id: String,
        req: UpsertCreationStateRequest,
        cx: &mut Context<Self>,
    ) {
        if !self.is_authenticated || self.overlays.is_passcode_locked {
            return;
        }
        // Optimistic local mirror update so UI toggles feel instant
        self.content_hub.update(cx, |h, hcx| {
            let inferred_kind = h
                .find_catalog_item(&creation_id)
                .map(|i| i.kind)
                .or_else(|| h.find_my_creation(&creation_id).map(|c| c.kind))
                .unwrap_or(CreationKind::Book);
            let entry = h
                .my_creation_states
                .entry(creation_id.clone())
                .or_insert_with(|| gpui_telegram_proto::creations::UserCreationStateDto {
                    creation_id: creation_id.clone(),
                    user_id: self.session_sync.user_id.unwrap_or(0) as i64,
                    kind: inferred_kind,
                    in_library: false,
                    favorite: false,
                    progress_percent: 0.0,
                    state_json: serde_json::json!({}),
                    updated_at_ms: chrono::Utc::now().timestamp_millis(),
                });
            if let Some(in_lib) = req.in_library {
                entry.in_library = in_lib;
            }
            if let Some(fav) = req.favorite {
                entry.favorite = fav;
            }
            if let Some(pct) = req.progress_percent {
                entry.progress_percent = pct;
            }
            if let Some(ref sj) = req.state_json {
                entry.state_json = sj.clone();
            }
            entry.updated_at_ms = chrono::Utc::now().timestamp_millis();
            hcx.notify();
        });

        let Some(fence) = build_hub_fence(self, self.content_hub_state.creations_request_gen)
        else {
            return;
        };
        let client = self.client.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = client.upsert_creation_state(&creation_id, &req).await;
            let _ = weak.update(app, |shell, cx| {
                if !hub_session_fence_matches(&fence, shell) {
                    return;
                }
                if let Ok(saved) = res {
                    shell.content_hub.update(cx, |h, hcx| {
                        h.my_creation_states
                            .insert(saved.creation_id.clone(), saved);
                        hcx.notify();
                    });
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Loads published community reviews for `creation_id`.
    pub fn fetch_creation_reviews_fenced(&mut self, creation_id: String, cx: &mut Context<Self>) {
        if !self.is_authenticated || self.overlays.is_passcode_locked {
            return;
        }
        let req_gen = self.content_hub_state.bump_reviews_gen();
        let Some(fence) = build_hub_fence(self, req_gen) else {
            return;
        };
        let client = self.client.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = client
                .list_creation_reviews(&creation_id, Some(50), Some(0))
                .await;
            let _ = weak.update(app, |shell, cx| {
                if !hub_fence_matches(&fence, shell, shell.content_hub_state.reviews_request_gen) {
                    return;
                }
                if let Ok(resp) = res {
                    shell.content_hub.update(cx, |h, hcx| {
                        if h.selected_creation_id.as_deref() == Some(creation_id.as_str()) {
                            h.active_reviews = resp.items;
                            if let Some(ref mut d) = h.selected_detail_creation {
                                if d.creation_id == creation_id {
                                    d.rating_avg = resp.rating_avg;
                                    d.rating_count = resp.rating_count;
                                }
                            }
                            hcx.notify();
                        }
                    });
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Submits a 1–5 star rating and review for a published creation and refreshes its ratings.
    pub fn submit_creation_review_fenced(
        &mut self,
        creation_id: String,
        req: CreateCreationReviewRequest,
        cx: &mut Context<Self>,
    ) {
        if !self.is_authenticated || self.overlays.is_passcode_locked {
            return;
        }
        let Some(fence) = build_hub_fence(self, self.content_hub_state.reviews_request_gen) else {
            return;
        };
        let client = self.client.clone();
        let lang = self.active_lang_id().to_string();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = client.submit_creation_review(&creation_id, &req).await;
            let _ = weak.update(app, |shell, cx| {
                if !hub_session_fence_matches(&fence, shell) {
                    return;
                }
                match res {
                    Ok(saved_rev) => {
                        shell.content_hub.update(cx, |h, hcx| {
                            h.is_submitting_review = false;
                            h.review_draft_title.clear();
                            h.review_draft_body.clear();
                            h.review_status_notice =
                                Some(tr_str(&lang, "评论已发布", "Review submitted").to_string());
                            if let Some(existing) = h
                                .active_reviews
                                .iter_mut()
                                .find(|r| r.user_id == saved_rev.user_id)
                            {
                                *existing = saved_rev;
                            } else {
                                h.active_reviews.insert(0, saved_rev);
                            }
                            hcx.notify();
                        });
                        shell.fetch_creation_reviews_fenced(creation_id.clone(), cx);
                        if let ActiveWorkspacePanel::ContentHub(sec) = shell.active_panel {
                            shell.refresh_content_hub_catalog(sec, cx);
                        }
                    }
                    Err(err) => {
                        let msg = err.to_string();
                        shell.content_hub.update(cx, |h, hcx| {
                            h.is_submitting_review = false;
                            h.review_status_notice = Some(msg.clone());
                            hcx.notify();
                        });
                        shell.show_toast(msg, 2800, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Fetches the cloud high-score leaderboard for a published game creation.
    pub fn fetch_game_leaderboard_fenced(&mut self, creation_id: String, cx: &mut Context<Self>) {
        if !self.is_authenticated || self.overlays.is_passcode_locked {
            return;
        }
        let req_gen = self.content_hub_state.bump_leaderboard_gen();
        let Some(fence) = build_hub_fence(self, req_gen) else {
            return;
        };
        let client = self.client.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = client.get_game_leaderboard(&creation_id, Some(20)).await;
            let _ = weak.update(app, |shell, cx| {
                if !hub_fence_matches(
                    &fence,
                    shell,
                    shell.content_hub_state.leaderboard_request_gen,
                ) {
                    return;
                }
                if let Ok(resp) = res {
                    shell.content_hub.update(cx, |h, hcx| {
                        if h.selected_creation_id.as_deref() == Some(creation_id.as_str()) {
                            h.active_leaderboard = resp.items;
                            hcx.notify();
                        }
                    });
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Submits a game high score to the server leaderboard and refreshes the live table.
    pub fn submit_game_score_fenced(
        &mut self,
        creation_id: String,
        req: SubmitGameScoreRequest,
        cx: &mut Context<Self>,
    ) {
        if !self.is_authenticated || self.overlays.is_passcode_locked {
            return;
        }
        let Some(fence) = build_hub_fence(self, self.content_hub_state.leaderboard_request_gen)
        else {
            return;
        };
        let client = self.client.clone();
        let lang = self.active_lang_id().to_string();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = client.submit_game_score(&creation_id, &req).await;
            let _ = weak.update(app, |shell, cx| {
                if !hub_session_fence_matches(&fence, shell) {
                    return;
                }
                match res {
                    Ok(entry) => {
                        shell.show_toast(
                            format!(
                                "{} #{} ({})",
                                tr_str(&lang, "高分已上榜", "Score ranked"),
                                entry.rank,
                                entry.score
                            ),
                            2400,
                            cx,
                        );
                        shell.fetch_game_leaderboard_fenced(creation_id, cx);
                    }
                    Err(err) => {
                        shell.show_toast(err.to_string(), 2600, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Synthesizes tracks for a music creation via pure-Rust `synthesize_music_track_wav()`,
    /// loads them into `MusicTransportEngine`, starts playback, and starts the progress tick loop.
    pub fn play_music_creation_in_hub(
        &mut self,
        creation: UserCreationDto,
        track_index: usize,
        shuffle: bool,
        cx: &mut Context<Self>,
    ) {
        self.play_music_creation_with_mode(
            creation,
            track_index,
            shuffle,
            if self.overlays.floating_dock.kind == Some(GlobalFloatingMediaKind::Music)
                && self.overlays.floating_dock.is_visible()
            {
                self.overlays.floating_dock.mode
            } else {
                GlobalFloatingDockMode::EdgeButton
            },
            cx,
        );
    }

    /// Synthesizes tracks for a music creation, loads them into `MusicTransportEngine`, starts
    /// playback, activates the Global Floating Dock in `open_mode`, and drives the 150ms tick loop.
    pub fn play_music_creation_with_mode(
        &mut self,
        creation: UserCreationDto,
        track_index: usize,
        shuffle: bool,
        open_mode: GlobalFloatingDockMode,
        cx: &mut Context<Self>,
    ) {
        let entries = build_music_track_entries_from_creation(&creation);
        if entries.is_empty() {
            return;
        }
        let target_idx = track_index.min(entries.len() - 1);
        let cid = creation.creation_id.clone();
        let first_track_id = entries.get(target_idx).map(|t| t.track_id.clone());

        self.content_hub.update(cx, |h, hcx| {
            h.music_engine.set_queue(entries);
            h.music_engine.set_shuffle(shuffle);
            let _ = h.music_engine.play_index(target_idx);
            h.music_now_playing_creation_id = Some(cid.clone());
            hcx.notify();
        });

        // Persist last-played music state
        let prev_loved = self
            .content_hub
            .read(cx)
            .my_creation_states
            .get(&cid)
            .is_some_and(|s| s.favorite);
        let prev_plays = self
            .content_hub
            .read(cx)
            .my_creation_states
            .get(&cid)
            .and_then(|s| serde_json::from_value::<MusicUserState>(s.state_json.clone()).ok())
            .map(|m| m.play_count)
            .unwrap_or(0);
        let music_state = MusicUserState {
            loved: prev_loved,
            in_library: true,
            last_track_id: first_track_id,
            last_position_ms: 0,
            play_count: prev_plays + 1,
            last_played_at_ms: chrono::Utc::now().timestamp_millis(),
        };
        if creation.review_status == CreationReviewStatus::Published {
            self.upsert_creation_state_fenced(
                cid,
                UpsertCreationStateRequest {
                    in_library: Some(true),
                    favorite: None,
                    progress_percent: None,
                    state_json: serde_json::to_value(music_state).ok(),
                },
                cx,
            );
        }
        self.activate_floating_music_from_hub(open_mode, cx);
        cx.notify();
    }

    /// Builds a shuffled radio queue from published public music catalog items and plays immediately.
    pub fn play_music_radio_in_hub(
        &mut self,
        genre_filter: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let mut queue: Vec<MusicTrackEntry> = Vec::new();
        {
            let h = self.content_hub.read(cx);
            for item in &h.music_catalog {
                if let Some(ref gf) = genre_filter {
                    let matched = item
                        .genres
                        .iter()
                        .chain(item.tags.iter())
                        .any(|g| g.to_ascii_lowercase().contains(&gf.to_ascii_lowercase()));
                    if !matched {
                        continue;
                    }
                }
                if let Some(CreationPayload::Music(ref mp)) = item.payload {
                    let artist = if mp.artist.trim().is_empty() {
                        item.author_display_name.as_str()
                    } else {
                        mp.artist.as_str()
                    };
                    for tr in &mp.tracks {
                        queue.push(crate::views::content_hub::synthesize_entry_from_track(
                            &item.creation_id,
                            artist,
                            &item.title,
                            mp.bpm,
                            tr,
                        ));
                    }
                } else {
                    let mut entry = MusicTrackEntry::clock_only(
                        format!("{}_radio", item.creation_id),
                        item.title.clone(),
                        item.author_display_name.clone(),
                        item.title.clone(),
                        45_000,
                        Vec::new(),
                    );
                    entry.creation_id = Some(item.creation_id.clone());
                    queue.push(entry);
                }
            }
        }
        if queue.is_empty() && genre_filter.is_some() {
            // Fall back to all published music when specific genre station has no tracks yet
            self.play_music_radio_in_hub(None, cx);
            return;
        }
        if queue.is_empty() {
            let lang = self.active_lang_id();
            self.show_toast(
                tr_str(
                    lang,
                    "暂无可播放的公开音乐电台曲目",
                    "No published music tracks for radio yet",
                ),
                2200,
                cx,
            );
            return;
        }
        let first_cid = queue.first().and_then(|t| t.creation_id.clone());
        self.content_hub.update(cx, |h, hcx| {
            h.music_engine.set_queue(queue);
            h.music_engine.set_shuffle(true);
            let _ = h.music_engine.play_index(0);
            h.music_now_playing_creation_id = first_cid;
            hcx.notify();
        });
        let target_mode = if self.overlays.floating_dock.kind
            == Some(GlobalFloatingMediaKind::Music)
            && self.overlays.floating_dock.is_visible()
        {
            self.overlays.floating_dock.mode
        } else {
            GlobalFloatingDockMode::EdgeButton
        };
        self.activate_floating_music_from_hub(target_mode, cx);
        cx.notify();
    }

    /// Starts (or stops) the fenced periodic playback clock driving `MusicTransportEngine::tick_ms`.
    /// Continues running globally across ALL workspace panels (including Guest Mode) while music is playing.
    pub fn sync_music_playback_loop(&mut self, cx: &mut Context<Self>) {
        let playing = self.content_hub.read(cx).music_engine.state() == MusicPlaybackState::Playing;
        let tick_gen = self.content_hub_state.bump_music_tick_gen();
        if !playing {
            return;
        }
        let auth_gen = self.session_sync.auth_generation;
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            loop {
                app.background_executor()
                    .timer(std::time::Duration::from_millis(150))
                    .await;
                let keep_going = weak
                    .update(app, |shell, cx| {
                        if shell.session_sync.auth_generation != auth_gen
                            || shell.content_hub_state.music_tick_gen != tick_gen
                        {
                            return false;
                        }
                        let still_playing = shell.content_hub.update(cx, |h, hcx| {
                            if h.music_engine.state() != MusicPlaybackState::Playing {
                                return false;
                            }
                            let next_state = h.music_engine.tick_ms(150);
                            h.music_now_playing_creation_id = h
                                .music_engine
                                .current_track()
                                .and_then(|t| t.creation_id.clone());
                            hcx.notify();
                            next_state == MusicPlaybackState::Playing
                        });
                        shell.refresh_floating_music_metadata_from_hub(cx);
                        if shell.overlays.floating_dock.is_visible() {
                            cx.notify();
                        }
                        still_playing
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        })
        .detach();
    }

    /// Launches a `MiniGameRuntime` session inside `ContentHubWorkspace` (and registers it in the
    /// Global Floating Dock so players can fold/resume globally across tabs).
    pub fn launch_game_session_in_hub(
        &mut self,
        creation: UserCreationDto,
        cx: &mut Context<Self>,
    ) {
        let seed = (chrono::Utc::now().timestamp_millis() as u64).wrapping_add(1337);
        let launched = self.content_hub.update(cx, |h, hcx| {
            let ok = h.launch_game_for_creation(&creation, seed);
            if ok {
                hcx.notify();
            }
            ok
        });
        if launched {
            let subtitle = if !creation.author_display_name.trim().is_empty() {
                creation.author_display_name.clone()
            } else {
                "Fabushi Game".to_string()
            };
            let target_mode = if self.overlays.floating_dock.is_full_view()
                && self.overlays.floating_dock.kind == Some(GlobalFloatingMediaKind::Game)
            {
                GlobalFloatingDockMode::FullView
            } else {
                GlobalFloatingDockMode::EdgeButton
            };
            self.activate_floating_game_session(
                creation.creation_id.clone(),
                creation.title.clone(),
                subtitle,
                creation.cover.icon_emoji.clone(),
                creation.cover.gradient_start_hex.clone(),
                creation.cover.gradient_end_hex.clone(),
                creation.cover.accent_hex.clone(),
                creation.cover.thumbnail_data_url.clone(),
                FloatingGameTarget::LegacyCreation {
                    creation_id: creation.creation_id.clone(),
                },
                target_mode,
                cx,
            );
            self.start_game_tick_loop_if_needed(cx);
        }
        cx.notify();
    }

    /// Drives real-time `MiniGameRuntime::step(dt_ms)` ticks for `ArcadeDodge`, `SnakeGrid`, and timed games
    /// (works locally in Guest Mode; cloud state/leaderboard submission remains auth-gated).
    pub fn start_game_tick_loop_if_needed(&mut self, cx: &mut Context<Self>) {
        let (needs_ticks, tick_ms) = {
            let h = self.content_hub.read(cx);
            match h.active_game.as_ref() {
                Some(s) => (s.needs_realtime_ticks(), s.recommended_tick_ms()),
                None => (false, 100),
            }
        };
        let tick_gen = self.content_hub_state.bump_game_tick_gen();
        if !needs_ticks {
            return;
        }
        let auth_gen = self.session_sync.auth_generation;
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            loop {
                app.background_executor()
                    .timer(std::time::Duration::from_millis(tick_ms))
                    .await;
                let keep_going = weak
                    .update(app, |shell, cx| {
                        if shell.session_sync.auth_generation != auth_gen
                            || shell.content_hub_state.game_tick_gen != tick_gen
                        {
                            return false;
                        }
                        let mut emit_score: Option<(String, SubmitGameScoreRequest)> = None;
                        let mut emit_state: Option<(String, UpsertCreationStateRequest)> = None;
                        let still_running = shell.content_hub.update(cx, |h, hcx| {
                            let Some(ref mut s) = h.active_game else {
                                return false;
                            };
                            if !s.needs_realtime_ticks() {
                                return false;
                            }
                            let prev_status = s.snapshot().status;
                            let next = s.step(tick_ms);
                            if matches!(next.status, GameStatus::Won | GameStatus::GameOver)
                                && prev_status != next.status
                            {
                                emit_state =
                                    Some((s.creation_id.clone(), s.to_upsert_state_request()));
                                if s.is_published && s.supports_leaderboard && !s.score_submitted {
                                    if let Some(req) = s.to_submit_score_request() {
                                        s.score_submitted = true;
                                        emit_score = Some((s.creation_id.clone(), req));
                                    }
                                }
                            }
                            hcx.notify();
                            next.status == GameStatus::Playing
                        });
                        if shell.is_authenticated {
                            if let Some((cid, req)) = emit_state {
                                shell.upsert_creation_state_fenced(cid, req, cx);
                            }
                            if let Some((cid, req)) = emit_score {
                                shell.submit_game_score_fenced(cid, req, cx);
                            }
                        }
                        if shell.overlays.floating_dock.is_full_view()
                            && shell.overlays.floating_dock.kind
                                == Some(GlobalFloatingMediaKind::Game)
                        {
                            cx.notify();
                        }
                        still_running
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        })
        .detach();
    }
}
