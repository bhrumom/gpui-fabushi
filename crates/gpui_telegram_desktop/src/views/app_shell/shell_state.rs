//! Grouped domain state structs and pure reconciliation helpers for `AppShell`.
//!
//! Splits session/sync tracking, Mini App registry state, WebRTC/AI talk state,
//! floating overlay handles, and theme/locale visual state into cohesive sub-structs
//! so `AppShell` stays concise and modular.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gpui::Entity;
use gpui_telegram_agent::TalkCoordinator;
use gpui_telegram_client::net::hermes_client::HermesRichChatDto;
use gpui_telegram_client::net::m2_dtos::GroupCallStateDto;
use gpui_telegram_media::{AudioPlaybackEngine, VoiceRecorder};
use gpui_telegram_proto::computer_contracts::{
    BotComputerProfileDto, ComputerNodeDto, PendingComputerCommandDto,
};
use gpui_telegram_proto::contracts::auth::ContactDto;
use gpui_telegram_proto::miniapp_contracts::{
    BotPublicProfileDto, BotRegistryEntry, FabushiBotSummaryDto, MiniAppEntry, MiniAppLaunchMode,
};
use gpui_telegram_proto::remote_control_contracts::{
    McpOAuthGrantSummaryDto, RemoteAssistConfigDto, RemoteSessionDto,
};
use gpui_telegram_webrtc::WebRtcCallEngine;
use gpui_telegram_webrtc::calls::WebRtcPeerTransport;
use gpui_telegram_webrtc::calls::group::{CallsGroupController, CallsGroupSpeakRequestsQueue};
use gpui_telegram_webrtc::media::DefaultAiMediaTap;

use crate::app::session::send_as_peers::SendAsPeersSession;
use crate::app::updater::DesktopUpdateState;
use crate::components::bots::bot_attach_web_view::BotAttachWebView;
use crate::theme::{TdesktopThemeMode, TdesktopThemePalette};
use crate::views::boxes::peers::bot_profile_box::BotProfileBox;
use crate::views::boxes::peers::create_managed_bot_box::CreateManagedBotBoxPeers;
use crate::views::iv::IvViewer;
use crate::views::stage::cards::{DeliveryStatus, MessageItemModel, ReactionItem};
use crate::views::{CallOverlay, ComputerWorkbench, MediaViewer};

/// Strictly FIFO per-chat async commit ticket returned synchronously at UI emission time.
/// Holding a ticket guarantees that all earlier enqueued commits (e.g. an outgoing user message
/// or an earlier commentary bubble) finish or time out before this commit dispatches to the server.
pub struct ChatCommitTicket {
    prev: Option<tokio::sync::watch::Receiver<bool>>,
    done_tx: Option<tokio::sync::watch::Sender<bool>>,
}

impl ChatCommitTicket {
    /// Waits for the immediately preceding commit in the same chat (bounded by 15s when running
    /// on a Tokio reactor, and safely awaiting the watch channel directly on non-Tokio executors).
    pub async fn wait_turn(&mut self) {
        if let Some(mut prev) = self.prev.take() {
            if tokio::runtime::Handle::try_current().is_ok() {
                let _ = tokio::time::timeout(
                    std::time::Duration::from_secs(15),
                    prev.wait_for(|&done| done),
                )
                .await;
            } else {
                let _ = prev.wait_for(|&done| done).await;
            }
        }
    }
}

impl Drop for ChatCommitTicket {
    fn drop(&mut self) {
        if let Some(tx) = self.done_tx.take() {
            let _ = tx.send(true);
        }
    }
}

/// Per-chat FIFO async commit chain preventing HTTP races between outgoing user messages
/// and local bot reply archives (`archive_local_bot_reply`).
#[derive(Default)]
pub struct ChatCommitChain {
    tails: parking_lot::Mutex<HashMap<u64, tokio::sync::watch::Receiver<bool>>>,
}

impl ChatCommitChain {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn enqueue(&self, chat_id: u64) -> ChatCommitTicket {
        let (tx, rx) = tokio::sync::watch::channel(false);
        let prev = self.tails.lock().insert(chat_id, rx);
        ChatCommitTicket {
            prev,
            done_tx: Some(tx),
        }
    }

    pub fn clear(&self) {
        self.tails.lock().clear();
    }
}

/// Session identity, generation fencing counters, contact/chat caches, and optimistic send/reaction maps.
pub struct ShellSessionSyncState {
    pub session_token: Option<String>,
    pub session_id: Option<String>,
    pub user_id: Option<u64>,
    pub username: Option<String>,
    pub ws_stream_started: bool,
    pub auth_generation: u64,
    pub chat_list_request_generation: u64,
    pub history_request_generation: u64,
    pub last_dispatched_search_seq: u64,
    pub next_message_id: u64,
    pub contacts_list: Vec<ContactDto>,
    pub rich_chats_by_id: HashMap<u64, HermesRichChatDto>,
    pub chat_peer_user_ids: HashMap<u64, u64>,
    pub chat_members_by_chat:
        HashMap<u64, Vec<gpui_telegram_client::net::http_client::ChatMemberItem>>,
    pub channel_lead_by_chat: HashMap<u64, u64>,
    pub pending_outgoing_nonces: HashMap<u64, u64>,
    pub pending_side_chat_nonces: HashMap<u64, (u64, String)>,
    pub resolved_outgoing_nonces: HashMap<u64, u64>,
    pub chat_commit_chain: Arc<ChatCommitChain>,
    pub pending_nonce_reactions: HashMap<u64, Vec<(String, bool)>>,
    pub in_flight_reactions: HashMap<(u64, u64), usize>,
    pub reaction_pts_by_msg: HashMap<(u64, u64), u64>,
    pub latest_http_reaction_by_msg: HashMap<(u64, u64), (u64, Option<Vec<ReactionItem>>)>,
    pub send_as_peers: SendAsPeersSession,
    pub draft_debounce_gen: u64,
    pub next_draft_op_gen: u64,
    pub draft_op_gen_by_chat: HashMap<u64, u64>,
    pub in_flight_send_draft_gen_by_chat: HashMap<u64, u64>,
    pub last_draft_text_by_chat: HashMap<u64, String>,
    pub last_saved_draft_by_chat: HashMap<u64, String>,
    pub chat_list_in_flight_since: Option<std::time::Instant>,
    pub history_in_flight_chat: Option<(u64, std::time::Instant)>,
    pub prefetched_history_chats: HashSet<u64>,
    pub has_connected_ws_once: bool,
    pub active_topic_by_chat: HashMap<u64, i64>,
    pub forum_topics_by_chat:
        HashMap<u64, Vec<gpui_telegram_client::net::http_client::ForumTopicItem>>,
    pub chat_details_by_id: HashMap<u64, gpui_telegram_client::net::http_client::ChatDetails>,
    pub topic_histories: HashMap<(u64, i64), Vec<MessageItemModel>>,
    pub last_draft_by_chat_topic: HashMap<(u64, i64), String>,
    pub slowmode_until_by_chat: HashMap<u64, std::time::Instant>,
    pub pending_jump_message: Option<(u64, u64)>,
    pub webpage_preview_attempted: HashSet<String>,
    pub my_avatar_media_id: Option<String>,
    pub active_stories: Vec<gpui_telegram_proto::contracts::StoryDto>,
    pub reply_markup_by_chat: HashMap<u64, gpui_telegram_proto::message::ReplyMarkup>,
    pub inline_query_debounce_gen: u64,
    pub bot_privacy_mode_by_id: HashMap<u64, bool>,
}

impl Default for ShellSessionSyncState {
    fn default() -> Self {
        Self::new()
    }
}

impl ShellSessionSyncState {
    /// Creates an unauthenticated session/sync state with `next_message_id` starting at `900`.
    pub fn new() -> Self {
        Self {
            session_token: None,
            session_id: None,
            user_id: None,
            username: None,
            ws_stream_started: false,
            auth_generation: 0,
            chat_list_request_generation: 0,
            history_request_generation: 0,
            last_dispatched_search_seq: 0,
            next_message_id: 900,
            contacts_list: Vec::new(),
            rich_chats_by_id: HashMap::new(),
            chat_peer_user_ids: HashMap::new(),
            chat_members_by_chat: HashMap::new(),
            channel_lead_by_chat: HashMap::new(),
            pending_outgoing_nonces: HashMap::new(),
            pending_side_chat_nonces: HashMap::new(),
            resolved_outgoing_nonces: HashMap::new(),
            chat_commit_chain: Arc::new(ChatCommitChain::new()),
            pending_nonce_reactions: HashMap::new(),
            in_flight_reactions: HashMap::new(),
            reaction_pts_by_msg: HashMap::new(),
            latest_http_reaction_by_msg: HashMap::new(),
            send_as_peers: SendAsPeersSession::default(),
            draft_debounce_gen: 0,
            next_draft_op_gen: 0,
            draft_op_gen_by_chat: HashMap::new(),
            in_flight_send_draft_gen_by_chat: HashMap::new(),
            last_draft_text_by_chat: HashMap::new(),
            last_saved_draft_by_chat: HashMap::new(),
            chat_list_in_flight_since: None,
            history_in_flight_chat: None,
            prefetched_history_chats: HashSet::new(),
            has_connected_ws_once: false,
            active_topic_by_chat: HashMap::new(),
            forum_topics_by_chat: HashMap::new(),
            chat_details_by_id: HashMap::new(),
            topic_histories: HashMap::new(),
            last_draft_by_chat_topic: HashMap::new(),
            slowmode_until_by_chat: HashMap::new(),
            pending_jump_message: None,
            webpage_preview_attempted: HashSet::new(),
            my_avatar_media_id: None,
            active_stories: Vec::new(),
            reply_markup_by_chat: HashMap::new(),
            inline_query_debounce_gen: 0,
            bot_privacy_mode_by_id: HashMap::new(),
        }
    }

    /// Enqueues a FIFO server-commit ticket for `chat_id` synchronously at emission time.
    pub fn enqueue_chat_commit(&self, chat_id: u64) -> ChatCommitTicket {
        self.chat_commit_chain.enqueue(chat_id)
    }

    /// Advances auth, chat-list, and history request generation fences to invalidate stale async responses.
    pub fn bump_generations(&mut self) {
        self.auth_generation = self.auth_generation.wrapping_add(1);
        self.chat_list_request_generation = self.chat_list_request_generation.wrapping_add(1);
        self.history_request_generation = self.history_request_generation.wrapping_add(1);
    }

    /// Monotonic per-account generation fence used to discard stale async responses after account switches.
    pub fn account_generation(&self) -> u64 {
        self.auth_generation
    }

    /// Returns `true` iff `captured_gen` still matches the active account generation fence.
    pub fn is_account_generation_current(&self, captured_gen: u64) -> bool {
        self.auth_generation == captured_gen
    }

    /// Binds an authenticated session identity and advances request generation fences.
    pub fn begin_session(
        &mut self,
        token: String,
        session_id: String,
        user_id: u64,
        username: String,
    ) {
        self.bump_generations();
        self.session_token = Some(token);
        self.session_id = Some(session_id);
        self.user_id = Some(user_id);
        self.username = Some(username);
        self.send_as_peers = SendAsPeersSession::new(user_id);
        self.draft_debounce_gen = self.draft_debounce_gen.wrapping_add(1);
        self.inline_query_debounce_gen = self.inline_query_debounce_gen.wrapping_add(1);
        self.reply_markup_by_chat.clear();
        self.draft_op_gen_by_chat.clear();
        self.in_flight_send_draft_gen_by_chat.clear();
        self.chat_list_in_flight_since = None;
        self.history_in_flight_chat = None;
        self.prefetched_history_chats.clear();
        self.has_connected_ws_once = false;
    }

    /// Clears per-message optimistic nonce and reaction tracking maps.
    pub fn clear_message_tracking(&mut self) {
        self.pending_outgoing_nonces.clear();
        self.pending_side_chat_nonces.clear();
        self.resolved_outgoing_nonces.clear();
        self.chat_commit_chain.clear();
        self.pending_nonce_reactions.clear();
        self.in_flight_reactions.clear();
        self.reaction_pts_by_msg.clear();
        self.latest_http_reaction_by_msg.clear();
    }

    /// Clears cached peer lists, chat metadata, search cursor, and per-chat draft maps.
    pub fn clear_peer_and_draft_caches(&mut self) {
        self.last_dispatched_search_seq = 0;
        self.contacts_list.clear();
        self.rich_chats_by_id.clear();
        self.chat_peer_user_ids.clear();
        self.chat_members_by_chat.clear();
        self.channel_lead_by_chat.clear();
        self.draft_op_gen_by_chat.clear();
        self.in_flight_send_draft_gen_by_chat.clear();
        self.last_draft_text_by_chat.clear();
        self.last_saved_draft_by_chat.clear();
        self.active_topic_by_chat.clear();
        self.forum_topics_by_chat.clear();
        self.chat_details_by_id.clear();
        self.topic_histories.clear();
        self.last_draft_by_chat_topic.clear();
        self.slowmode_until_by_chat.clear();
        self.pending_jump_message = None;
        self.webpage_preview_attempted.clear();
        self.active_stories.clear();
        self.reply_markup_by_chat.clear();
        self.bot_privacy_mode_by_id.clear();
    }

    /// Resets account-bound session identity, cached peer maps, and optimistic tracking on logout.
    pub fn reset_on_logout(&mut self) {
        self.bump_generations();
        self.session_token = None;
        self.session_id = None;
        self.user_id = None;
        self.username = None;
        self.ws_stream_started = false;
        self.clear_peer_and_draft_caches();
        self.send_as_peers = SendAsPeersSession::default();
        self.draft_debounce_gen = self.draft_debounce_gen.wrapping_add(1);
        self.inline_query_debounce_gen = self.inline_query_debounce_gen.wrapping_add(1);
        self.clear_message_tracking();
        self.chat_list_in_flight_since = None;
        self.history_in_flight_chat = None;
        self.prefetched_history_chats.clear();
        self.has_connected_ws_once = false;
        self.my_avatar_media_id = None;
    }

    pub fn draft_op_gen(&self, chat_id: u64) -> u64 {
        self.draft_op_gen_by_chat
            .get(&chat_id)
            .copied()
            .unwrap_or(0)
    }

    fn alloc_draft_op_gen(&mut self) -> u64 {
        let g = self.next_draft_op_gen.wrapping_add(1).max(1);
        self.next_draft_op_gen = g;
        g
    }

    pub fn bump_draft_op_gen_and_clear_in_flight(&mut self, chat_id: u64) -> u64 {
        let g = self.alloc_draft_op_gen();
        self.draft_op_gen_by_chat.insert(chat_id, g);
        self.in_flight_send_draft_gen_by_chat.remove(&chat_id);
        g
    }

    pub fn begin_in_flight_send_draft(&mut self, chat_id: u64) -> u64 {
        let g = self.alloc_draft_op_gen();
        self.draft_op_gen_by_chat.insert(chat_id, g);
        self.in_flight_send_draft_gen_by_chat.insert(chat_id, g);
        g
    }

    pub fn is_current_draft_op_gen(&self, chat_id: u64, op_gen: u64) -> bool {
        self.draft_op_gen_by_chat.get(&chat_id).copied() == Some(op_gen)
    }

    pub fn has_unmodified_in_flight_send_draft(&self, chat_id: u64) -> bool {
        self.in_flight_send_draft_gen_by_chat
            .get(&chat_id)
            .is_some_and(|g| self.draft_op_gen_by_chat.get(&chat_id) == Some(g))
    }

    pub fn finish_in_flight_send_draft(&mut self, chat_id: u64, send_gen: u64) -> bool {
        let owns = self.is_current_draft_op_gen(chat_id, send_gen);
        if self.in_flight_send_draft_gen_by_chat.get(&chat_id) == Some(&send_gen) {
            self.in_flight_send_draft_gen_by_chat.remove(&chat_id);
            if owns {
                let next = self.alloc_draft_op_gen();
                self.draft_op_gen_by_chat.insert(chat_id, next);
            }
        }
        owns
    }
}

/// Pending Mini App launch waiting for first-time ToS confirmation modal.
#[derive(Clone, Debug)]
pub struct PendingMiniAppConfirm {
    pub bot_id: u64,
    pub bot_username: String,
    pub bot_display_name: String,
    pub app_id: Option<String>,
    pub short_name: String,
    pub app_title: String,
    pub source_chat_id: Option<u64>,
    pub launch_mode: MiniAppLaunchMode,
    pub start_param: Option<String>,
    pub custom_url: Option<String>,
}

/// Pending dual-mode launch choice modal when a Mini App supports both Online (Web) and Offline (`.fapp`).
#[derive(Clone, Debug)]
pub struct PendingMiniAppLaunchChoice {
    pub title: String,
    pub description: String,
    pub bot_username: String,
    pub short_name: String,
    pub source_chat_id: Option<u64>,
    pub launch_mode: MiniAppLaunchMode,
    pub start_param: Option<String>,
    pub online_url: Option<String>,
    pub fapp_app_id: String,
    pub fapp_version: String,
    pub fapp_installed: bool,
}

/// Virtual pre-start bot conversation state before a DB DM chat is created on click of `开始`.
#[derive(Clone, Debug)]
pub struct PrestartBotTarget {
    pub bot_id: u64,
    pub bot_username: String,
    pub display_name: String,
    pub description: String,
    pub is_viewer_owner_fabushi: bool,
}

#[derive(Clone, Debug)]
pub struct FloatingPipStatus {
    pub bot_username: String,
    pub short_name: String,
    pub chat_id: i64,
    pub bot_user_id: u64,
    pub app_title: String,
    pub mode: gpui_telegram_proto::miniapp_contracts::MiniAppControlMode,
    pub status_text: String,
    pub active_tool: Option<String>,
}

/// SQLite `cache_meta` key storing per-bot local OpenBot avatar overrides when an older
/// backend strips `plush:*`/`bloub:*` shapes or ignores explicit Auto (`""`) color resets.
pub const BOT_AVATAR_OVERRIDES_META_KEY: &str = "bot_avatar_overrides_v1";

/// Persisted per-bot local avatar appearance override for compatibility with older backends
/// that do not yet recognize `plush:*` / `bloub:*` specs or explicit Auto color resets.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, Default)]
pub struct BotAvatarLocalOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_shape: Option<String>,
    /// `Some("")` means explicit Auto color; `Some("#rrggbb")` means explicit hex color.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_color: Option<String>,
    /// The `avatar_shape` returned by the server at save time so newer remote edits can still win.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_shape_at_save: Option<String>,
    /// The `avatar_color` returned by the server at save time so newer remote edits can still win.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_color_at_save: Option<String>,
}

/// Monotonically fenced in-flight identity/avatar patch preventing concurrent catalog refreshes or
/// out-of-order HTTP responses from reverting an in-progress save.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InFlightBotAvatarPatch {
    pub generation: u64,
    pub display_name: Option<String>,
    pub avatar_shape: Option<String>,
    pub avatar_color: Option<String>,
}

/// Normalized cache key (`"<bot_username_lower>/<short_name_lower>"`) for Mini App state & capabilities.
pub fn miniapp_cache_key(bot_username: &str, short_name: &str) -> String {
    format!(
        "{}/{}",
        bot_username
            .trim()
            .trim_start_matches('@')
            .to_ascii_lowercase(),
        short_name.trim().to_ascii_lowercase()
    )
}

/// Dispatch channel for in-process Local Fabushi Bot WebMCP commands (`discover` / `call_tool` / `read_resource`).
pub type LocalWebMcpDispatchTx = tokio::sync::mpsc::UnboundedSender<(
    gpui_telegram_proto::miniapp_contracts::MiniAppWebMcpCommand,
    tokio::sync::oneshot::Sender<gpui_telegram_proto::miniapp_contracts::MiniAppWebMcpResponse>,
)>;

/// Dispatch channel for in-process Local Fabushi Bot human takeover requests (`miniapp_request_takeover`).
pub type LocalTakeoverDispatchTx = tokio::sync::mpsc::UnboundedSender<(
    gpui_telegram_proto::miniapp_contracts::MiniAppWebMcpCommand,
    tokio::sync::oneshot::Sender<gpui_telegram_proto::miniapp_contracts::MiniAppTakeoverEvent>,
)>;

/// Lightweight state-invalidation notification emitted after a Tier-1 Headless WASM tool call
/// mutates shared `.fapp` SQLite state (`AppStorageStore`), enabling `AppShell` to push
/// `host.stateInvalidated` ONLY to already-open offline `BotAttachWebView` instances.
#[derive(Debug, Clone)]
pub struct LocalFappStateInvalidation {
    pub app_id: String,
    pub bot_username: String,
    pub short_name: String,
    pub tool_name: String,
    pub mutated_keys: Vec<String>,
    pub revision: u64,
    pub state_summary: Option<serde_json::Value>,
}

/// Notification channel from `LocalDesktopMiniAppBridge` to `AppShell` for live offline `.fapp` UI sync.
pub type LocalFappStateInvalidatedTx =
    tokio::sync::mpsc::UnboundedSender<LocalFappStateInvalidation>;

/// Snapshot of a single open Mini App (online Web App) or Plugin (offline `.fapp`) tab
/// inside a chat's right sidebar or floating windows, exposed to chat-bound bots for
/// autonomous tab selection (`webmcp_tabs`, `open_in`, `tab_id`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct OpenMiniAppTabSnapshot {
    /// Stable tab identifier (docked `SidePanelMiniAppTab.instance_id` or floating `window_id`).
    pub tab_id: String,
    /// Optional floating window ID if detached from the right sidebar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<String>,
    /// Where the tab is hosted: `"side_panel"`, `"floating"`, or `"modal"`.
    pub placement: String,
    /// Product category: `"miniapp"` (online Web App) or `"plugin"` (offline `.fapp` package).
    pub kind: String,
    /// Runtime execution mode: `"online_web"` or `"offline_fapp"`.
    pub runtime_mode: String,
    /// `true` if this tab is currently the active tab in its chat's right sidebar (or focused).
    pub is_active: bool,
    /// `true` if the tab has active background work (e.g., audio/agent task/dirty state).
    pub has_active_work: bool,
    /// Optional reverse-DNS app ID (present for offline `.fapp` plugins and registered hosted apps).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    /// Associated bot username (without leading `@`, if any).
    pub bot_username: String,
    /// Associated short name (if any).
    pub short_name: String,
    /// Human-readable tab title.
    pub title: String,
    /// Live or launch URL (`https://...` or `fabushi-app://...`).
    pub url: String,
    /// Observed WebView origin if available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_origin: Option<String>,
}

/// Runtime filter when locating an existing Mini App / Plugin tab so online Web Apps
/// and offline `.fapp` Plugins never accidentally match or overwrite each other.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MiniAppTabRuntimeFilter {
    #[default]
    Any,
    /// Only match online Web App tabs (`!fapp_offline_mode`).
    OnlineMiniAppOnly,
    /// Only match offline `.fapp` Plugin tabs (`fapp_offline_mode`).
    OfflinePluginOnly,
}

/// Explicit tab placement policy chosen by a user or bot when opening a Mini App or Plugin.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum MiniAppTabOpenPolicy {
    /// Safe default: reuse an existing tab of the SAME app and SAME kind (online vs offline plugin),
    /// otherwise open a new tab alongside existing tabs (NEVER overwrites another app or another kind).
    #[default]
    ReuseSameKindOrNew,
    /// Always open a fresh, independent tab even if the same app is already open.
    NewTab,
    /// Target or replace a specific existing tab (strictly scoped to the caller's chat).
    SpecificTab(String),
    /// Explicitly replace the currently active Mini App / Plugin tab in this chat (or open a new tab if none).
    CurrentTab,
}

/// Thread-safe snapshot + dispatch channels shared with [`LocalDesktopMiniAppBridge`].
#[derive(Default)]
pub struct LocalMiniAppBridgeState {
    pub miniapps: Vec<MiniAppEntry>,
    pub live_state_summaries: HashMap<String, serde_json::Value>,
    pub observed_origins: HashMap<String, (Option<String>, Option<String>)>,
    pub active_overlay_key: Option<String>,
    /// MiniApp cache keys (`bot_username/short_name`) currently open in each chat's isolated right
    /// sidebar or floating windows.
    pub open_miniapps_by_chat: HashMap<u64, HashSet<String>>,
    /// Per-chat ordered list of open Mini App (online) and Plugin (offline `.fapp`) tabs.
    pub open_tabs_by_chat: HashMap<u64, Vec<OpenMiniAppTabSnapshot>>,
    /// Per-chat currently active Mini App / Plugin `tab_id` (if a Mini App or Plugin tab is active).
    pub active_tab_id_by_chat: HashMap<u64, String>,
    /// MiniApp cache keys (`bot_username/short_name`) explicitly dragged into each chat as floating
    /// windows (granting that chat's bot visibility & WebMCP access).
    pub floating_miniapps_by_chat: HashMap<u64, HashSet<String>>,
    /// Per-chat currently open offline `.fapp` tabs mapped from `chat_id` -> (`miniapp_cache_key` -> reverse-DNS `app_id`).
    pub open_offline_fapp_ids_by_chat: HashMap<u64, HashMap<String, String>>,
    /// All currently open Mini-App overlay keys (`bot_username/short_name`, lowercased).
    pub open_overlay_keys: HashSet<String>,
    /// Currently open offline `.fapp` tabs mapped from `miniapp_cache_key` -> reverse-DNS `app_id`.
    pub open_offline_fapp_ids: HashMap<String, String>,
    /// Active installed offline `.fapp` packages mapped from `miniapp_cache_key` -> reverse-DNS `app_id`.
    pub installed_fapp_ids: HashMap<String, String>,
    /// Shared Desktop `.fapp` host enabling Tier-1 Headless WASM direct invocation without WebView launch.
    pub fapp_host: Option<Arc<crate::components::bots::fapp_host::DesktopFappHost>>,
    pub webmcp_tx: Option<LocalWebMcpDispatchTx>,
    pub webmcp_cancel_tx: Option<tokio::sync::mpsc::UnboundedSender<String>>,
    pub takeover_tx: Option<LocalTakeoverDispatchTx>,
    pub state_invalidated_tx: Option<LocalFappStateInvalidatedTx>,
}

/// Active Mini App WebView sheets, NL bot creator modal, and catalog/bot registry caches.
#[derive(Default)]
pub struct ShellMiniAppState {
    pub miniapp_overlay: Option<Entity<BotAttachWebView>>,
    pub miniapp_launch_generation: u64,
    pub is_miniapp_minimized: bool,
    pub floating_pip_status: Option<FloatingPipStatus>,
    pub pending_webmcp_commands:
        std::collections::VecDeque<gpui_telegram_proto::miniapp_contracts::MiniAppWebMcpCommand>,
    pub live_state_summaries: HashMap<String, serde_json::Value>,
    pub observed_origins: HashMap<String, (Option<String>, Option<String>)>,
    pub local_webmcp_waiters: HashMap<
        String,
        tokio::sync::oneshot::Sender<gpui_telegram_proto::miniapp_contracts::MiniAppWebMcpResponse>,
    >,
    pub local_takeover_waiters: HashMap<
        String,
        tokio::sync::oneshot::Sender<gpui_telegram_proto::miniapp_contracts::MiniAppTakeoverEvent>,
    >,
    pub local_bridge_state: Arc<parking_lot::RwLock<LocalMiniAppBridgeState>>,
    pub local_webmcp_listener_generation: u64,
    pub create_bot_box: Option<Entity<CreateManagedBotBoxPeers>>,
    pub bot_profile_box: Option<Entity<BotProfileBox>>,
    pub catalog_miniapps: Vec<MiniAppEntry>,
    pub installed_miniapps: Vec<MiniAppEntry>,
    pub recent_mini_apps: Vec<MiniAppEntry>,
    pub attach_menu_bots: Vec<BotRegistryEntry>,
    pub my_bots: Vec<BotRegistryEntry>,
    pub fabushi_bots: Vec<FabushiBotSummaryDto>,
    pub bot_profiles_cache: HashMap<String, BotPublicProfileDto>,
    pub pending_miniapp_confirm: Option<PendingMiniAppConfirm>,
    pub pending_launch_mode_choice: Option<PendingMiniAppLaunchChoice>,
    pub miniapp_tos_modal_open: bool,
    pub accepted_app_tos_bots: HashSet<u64>,
    pub pending_prestart_bot: Option<PrestartBotTarget>,
    pub bot_avatar_patch_gen: u64,
    pub in_flight_bot_avatar_patches: HashMap<u64, InFlightBotAvatarPatch>,
    /// Single Desktop `.fapp` host wrapping `fabushi_harness::apps`.
    pub fapp_host: Option<Arc<crate::components::bots::fapp_host::DesktopFappHost>>,
    /// Latest projected contributions (NavRail, SlashCommands, ContextInspector, AI Tools).
    pub fapp_contributions:
        crate::components::bots::fapp_host::DesktopFappContributionsSnapshot,
    /// Pending upgrade awaiting explicit Permission Diff Gate user confirmation.
    pub pending_fapp_permission_diff:
        Option<crate::components::bots::fapp_host::PendingPermissionDiffGate>,
    /// Cached installed `.fapp` records for Catalog / Management UI rendering.
    pub fapp_installed_records: Vec<fabushi_harness::apps::InstalledAppRecord>,
    /// Optional status banner/toast emitted by `.fapp` install/rollback/quarantine operations.
    pub fapp_status_notice: Option<String>,
}

impl ShellMiniAppState {
    /// Creates an empty Mini App and bot registry state.
    pub fn new() -> Self {
        Self::default()
    }

    /// Advances the launch generation fence to invalidate any stale in-flight `/launch` completions.
    pub fn bump_launch_generation(&mut self) -> u64 {
        self.miniapp_launch_generation = self.miniapp_launch_generation.wrapping_add(1);
        self.miniapp_launch_generation
    }

    /// Clears active Mini App overlays and account-scoped bot/app registries.
    pub fn reset(&mut self) {
        let next_gen = self.miniapp_launch_generation.wrapping_add(1);
        let next_listener_gen = self.local_webmcp_listener_generation.wrapping_add(1);
        *self.local_bridge_state.write() = LocalMiniAppBridgeState::default();
        *self = Self::default();
        self.miniapp_launch_generation = next_gen;
        self.local_webmcp_listener_generation = next_listener_gen;
    }
}

/// Voice/video call engines, active call state, and AI Talk Mode session coordination.
pub struct ShellRtcTalkState {
    pub talk_mode_overlay: Option<Entity<CallOverlay>>,
    pub audio_player: AudioPlaybackEngine,
    pub voice_recorder: VoiceRecorder,
    pub call_mic_recorder: VoiceRecorder,
    pub webrtc_engine: WebRtcCallEngine,
    pub active_call_id: Option<String>,
    pub active_call_peer_id: Option<u64>,
    pub active_call_is_video: bool,
    pub active_call_is_incoming: bool,
    pub active_call_generation: u64,
    pub live_call_transport: Option<Arc<WebRtcPeerTransport>>,
    pub pending_remote_offer_sdp: Option<String>,
    pub pending_remote_ice_candidates: Vec<(String, Option<String>, Option<u16>)>,
    pub active_group_call_chat_id: Option<u64>,
    pub active_group_call_room_id: Option<String>,
    pub group_call_controller: Option<CallsGroupController>,
    pub group_call_speak_queue: CallsGroupSpeakRequestsQueue,
    pub group_calls_by_chat: HashMap<u64, GroupCallStateDto>,
    pub active_output_device: Option<String>,
    pub talk_coordinator: TalkCoordinator,
    pub active_talk_session_is_ai: bool,
    pub active_talk_bot_chat_id: Option<u64>,
    pub active_talk_session_id: Option<String>,
    pub ai_media_tap: Arc<DefaultAiMediaTap>,
    pub ai_peer_transport: Option<Arc<WebRtcPeerTransport>>,
}

impl Default for ShellRtcTalkState {
    fn default() -> Self {
        Self::new()
    }
}

impl ShellRtcTalkState {
    /// Initializes audio playback, 16kHz voice recorder, 48kHz call recorder, WebRTC engine, and Talk Mode coordinator.
    pub fn new() -> Self {
        Self {
            talk_mode_overlay: None,
            audio_player: AudioPlaybackEngine::new(),
            voice_recorder: VoiceRecorder::new(16_000),
            call_mic_recorder: VoiceRecorder::new(48_000),
            webrtc_engine: WebRtcCallEngine::default(),
            active_call_id: None,
            active_call_peer_id: None,
            active_call_is_video: false,
            active_call_is_incoming: false,
            active_call_generation: 0,
            live_call_transport: None,
            pending_remote_offer_sdp: None,
            pending_remote_ice_candidates: Vec::new(),
            active_group_call_chat_id: None,
            active_group_call_room_id: None,
            group_call_controller: None,
            group_call_speak_queue: CallsGroupSpeakRequestsQueue::new(),
            group_calls_by_chat: HashMap::new(),
            active_output_device: None,
            talk_coordinator: TalkCoordinator::new(),
            active_talk_session_is_ai: false,
            active_talk_bot_chat_id: None,
            active_talk_session_id: None,
            ai_media_tap: Arc::new(DefaultAiMediaTap::new(48_000, 1, 0.05)),
            ai_peer_transport: None,
        }
    }

    /// Tears down active WebRTC/AI talk sessions, stops media capture/playback, and closes the call overlay.
    pub fn reset_on_logout(&mut self) {
        self.active_call_generation = self.active_call_generation.wrapping_add(1);
        self.active_call_id = None;
        self.active_call_peer_id = None;
        self.active_call_is_video = false;
        self.active_call_is_incoming = false;
        self.live_call_transport = None;
        self.pending_remote_offer_sdp = None;
        self.pending_remote_ice_candidates.clear();
        self.active_group_call_chat_id = None;
        self.active_group_call_room_id = None;
        self.group_call_controller = None;
        self.group_call_speak_queue = CallsGroupSpeakRequestsQueue::new();
        self.group_calls_by_chat.clear();
        self.webrtc_engine.hangup_local("logout");
        let _ = self.webrtc_engine.drain_outbound_frames();
        let _ = self.voice_recorder.stop();
        let _ = self.call_mic_recorder.stop();
        self.audio_player.stop();
        self.talk_mode_overlay = None;
        self.active_talk_session_is_ai = false;
        self.active_talk_bot_chat_id = None;
        self.active_talk_session_id = None;
        self.ai_media_tap.reset_barge_in();
        self.ai_peer_transport = None;
    }
}

/// Full unsaved `MediaEditor` modal draft preserved across local passcode lock/unlock boundaries.
#[derive(Debug, Clone)]
pub struct StashedMediaEditorModal {
    pub initial_caption: String,
    pub is_video: bool,
    pub crop_aspect: String,
    pub rotation_deg: u32,
    pub media_spoiler: bool,
    pub send_uncompressed: bool,
    pub primary_input: String,
    pub media_editor_confirm_discard: bool,
}

/// Unsent media/editor state stashed across local passcode lock/unlock boundaries (EC-08).
#[derive(Debug, Clone, Default)]
pub struct StashedPendingMedia {
    pub editor_source: Option<(String, bool, Option<String>)>,
    pub composer_attachments: Vec<std::path::PathBuf>,
    pub media_editor_modal: Option<StashedMediaEditorModal>,
}

impl StashedPendingMedia {
    pub fn is_empty(&self) -> bool {
        self.editor_source.is_none()
            && self.composer_attachments.is_empty()
            && self.media_editor_modal.is_none()
    }
}

/// Monotonic exponential unlock backoff (seconds) after consecutive wrong local passcode attempts.
pub fn passcode_backoff_seconds(bad_tries: u32) -> u64 {
    if bad_tries <= 2 {
        return 0;
    }
    let exp = (bad_tries - 3).min(6);
    (5u64 << exp).min(300)
}

/// Media/experience kind managed by the Global 3-State Floating Dock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GlobalFloatingMediaKind {
    Music,
    Book,
    Game,
}

/// Three-state display progression of the Global Floating Dock:
/// `Hidden` -> `EdgeButton` (right-edge floating button)
///          -> `ExpandedBar` (floating horizontal control bar)
///          -> `FullView` (full Music Player / Book Reader / Game overlay).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum GlobalFloatingDockMode {
    #[default]
    Hidden,
    EdgeButton,
    ExpandedBar,
    FullView,
}

/// Launch/resume target descriptor for a Game hosted inside the Global Floating Dock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FloatingGameTarget {
    /// Installed offline `.fapp` MiniApp (`category == "game"`).
    InstalledFapp {
        app_id: String,
        version: Option<String>,
    },
    /// Hosted URL MiniApp (`hostedUrl` distribution track).
    HostedUrl {
        app_id: String,
        launch_url: String,
    },
    /// Remote App Store MiniApp item (downloaded/installed on demand).
    RemoteStoreApp {
        app_id: String,
        version: String,
        is_hosted_url: bool,
        launch_url: Option<String>,
    },
    /// Online bot-backed MiniApp.
    OnlineMiniApp {
        bot_username: String,
        short_name: String,
        web_url: Option<String>,
    },
    /// Legacy `CreationKind::Game` driven by `ActiveGameSession` (`MiniGameRuntime`).
    LegacyCreation { creation_id: String },
}

/// Session metadata, UI toggles, and active WebView handle for the Global 3-State Floating Dock.
/// Persists globally across ALL workspace panels/tabs (`Chats`, `Community`, `ContentHub`, etc.).
#[derive(Clone)]
pub struct GlobalFloatingDockState {
    pub mode: GlobalFloatingDockMode,
    pub kind: Option<GlobalFloatingMediaKind>,
    /// Active item identifier (`creation_id` for Music/Book/LegacyGame or `app_id`/`bot/short` for Game MiniApp).
    pub active_item_id: Option<String>,
    /// Active track ID when `kind == Some(GlobalFloatingMediaKind::Music)`.
    pub active_track_id: Option<String>,
    pub title: String,
    pub subtitle: String,
    pub cover_emoji: String,
    pub cover_start_hex: String,
    pub cover_end_hex: String,
    pub cover_accent_hex: String,
    pub cover_image_url: Option<String>,
    pub is_playing_or_active: bool,
    pub music_lyrics_open: bool,
    pub music_queue_open: bool,
    pub game_target: Option<FloatingGameTarget>,
    /// Dedicated embedded `BotAttachWebView` rendering MiniApp Games inside `FullView`.
    pub game_webview: Option<Entity<BotAttachWebView>>,
    /// Identifier currently loaded inside `game_webview` so reopening resumes live state.
    pub game_webview_loaded_id: Option<String>,
    /// Status notice while installing/loading a remote game MiniApp.
    pub game_status_notice: Option<String>,
}

impl Default for GlobalFloatingDockState {
    fn default() -> Self {
        Self::new()
    }
}

impl GlobalFloatingDockState {
    pub fn new() -> Self {
        Self {
            mode: GlobalFloatingDockMode::Hidden,
            kind: None,
            active_item_id: None,
            active_track_id: None,
            title: String::new(),
            subtitle: String::new(),
            cover_emoji: String::new(),
            cover_start_hex: "#16A34A".to_string(),
            cover_end_hex: "#0F172A".to_string(),
            cover_accent_hex: "#22C55E".to_string(),
            cover_image_url: None,
            is_playing_or_active: false,
            music_lyrics_open: false,
            music_queue_open: false,
            game_target: None,
            game_webview: None,
            game_webview_loaded_id: None,
            game_status_notice: None,
        }
    }

    pub fn is_visible(&self) -> bool {
        self.mode != GlobalFloatingDockMode::Hidden && self.kind.is_some()
    }

    pub fn is_edge_button(&self) -> bool {
        self.mode == GlobalFloatingDockMode::EdgeButton && self.kind.is_some()
    }

    pub fn is_expanded_bar(&self) -> bool {
        self.mode == GlobalFloatingDockMode::ExpandedBar && self.kind.is_some()
    }

    pub fn is_full_view(&self) -> bool {
        self.mode == GlobalFloatingDockMode::FullView && self.kind.is_some()
    }

    pub fn is_same_active_session(&self, kind: GlobalFloatingMediaKind, item_id: &str) -> bool {
        self.is_visible()
            && self.kind == Some(kind)
            && self.active_item_id.as_deref() == Some(item_id)
    }

    /// Activates (or switches) the global floating dock session to `kind` and enters `initial_mode`
    /// (`EdgeButton`, `ExpandedBar`, or `FullView`). Passing `Hidden` defaults to `EdgeButton`.
    #[allow(clippy::too_many_arguments)]
    pub fn activate_session(
        &mut self,
        kind: GlobalFloatingMediaKind,
        item_id: impl Into<String>,
        track_id: Option<String>,
        title: impl Into<String>,
        subtitle: impl Into<String>,
        cover_emoji: impl Into<String>,
        cover_start_hex: impl Into<String>,
        cover_end_hex: impl Into<String>,
        cover_accent_hex: impl Into<String>,
        cover_image_url: Option<String>,
        initial_mode: GlobalFloatingDockMode,
    ) {
        let switched_kind = self.kind != Some(kind);
        self.kind = Some(kind);
        self.active_item_id = Some(item_id.into());
        self.active_track_id = track_id;
        self.title = title.into();
        self.subtitle = subtitle.into();
        self.cover_emoji = cover_emoji.into();
        self.cover_start_hex = cover_start_hex.into();
        self.cover_end_hex = cover_end_hex.into();
        self.cover_accent_hex = cover_accent_hex.into();
        self.cover_image_url = cover_image_url;
        self.is_playing_or_active = true;
        self.mode = match initial_mode {
            GlobalFloatingDockMode::Hidden => GlobalFloatingDockMode::EdgeButton,
            other => other,
        };
        if switched_kind {
            self.music_lyrics_open = false;
            self.music_queue_open = false;
            self.game_status_notice = None;
        }
    }

    /// Transitions `EdgeButton -> ExpandedBar`. Returns `true` when state changed.
    pub fn expand_from_edge(&mut self) -> bool {
        if self.kind.is_some() && self.mode == GlobalFloatingDockMode::EdgeButton {
            self.mode = GlobalFloatingDockMode::ExpandedBar;
            true
        } else {
            false
        }
    }

    /// Transitions `EdgeButton | ExpandedBar -> FullView`. Returns `true` when state changed.
    pub fn open_full_view(&mut self) -> bool {
        if self.kind.is_some()
            && matches!(
                self.mode,
                GlobalFloatingDockMode::EdgeButton | GlobalFloatingDockMode::ExpandedBar
            )
        {
            self.mode = GlobalFloatingDockMode::FullView;
            true
        } else {
            false
        }
    }

    /// Transitions `FullView | ExpandedBar -> EdgeButton`. Returns `true` when state changed.
    pub fn collapse_to_edge(&mut self) -> bool {
        if self.kind.is_some()
            && matches!(
                self.mode,
                GlobalFloatingDockMode::FullView | GlobalFloatingDockMode::ExpandedBar
            )
        {
            self.mode = GlobalFloatingDockMode::EdgeButton;
            true
        } else {
            false
        }
    }

    /// Handles `Escape`: folds `FullView -> EdgeButton` or `ExpandedBar -> EdgeButton`.
    pub fn handle_escape(&mut self) -> bool {
        self.collapse_to_edge()
    }

    /// Clears the floating dock back to `Hidden` and returns any mounted game WebView for cleanup.
    pub fn dismiss(&mut self) -> Option<Entity<BotAttachWebView>> {
        self.mode = GlobalFloatingDockMode::Hidden;
        self.kind = None;
        self.active_item_id = None;
        self.active_track_id = None;
        self.title.clear();
        self.subtitle.clear();
        self.cover_emoji.clear();
        self.cover_image_url = None;
        self.is_playing_or_active = false;
        self.music_lyrics_open = false;
        self.music_queue_open = false;
        self.game_target = None;
        self.game_webview_loaded_id = None;
        self.game_status_notice = None;
        self.game_webview.take()
    }
}

/// Floating fullscreen/lightbox overlays, passcode lock state, and sidebar/viewport revision watermarks.
pub struct ShellOverlayState {
    pub computer_overlay: Option<Entity<ComputerWorkbench>>,
    pub media_viewer_overlay: Option<Entity<MediaViewer>>,
    pub iv_viewer_overlay: Option<Entity<IvViewer>>,
    pub video_pip_state: Option<crate::views::media_viewer::VideoPipState>,
    pub floating_dock: GlobalFloatingDockState,
    pub pending_media_editor_source: Option<(String, bool, Option<String>)>,
    pub stashed_pending_media: Option<StashedPendingMedia>,
    pub download_controls:
        std::collections::HashMap<String, gpui_telegram_client::media_transfer::TransferControl>,
    pub audio_progress_ticker_gen: u64,
    pub voice_recording_ticker_gen: u64,
    pub active_voice_msg_id: Option<(u64, u64)>,
    pub is_passcode_locked: bool,
    pub passcode_unlock_input: String,
    pub passcode_unlock_error: Option<String>,
    pub passcode_bad_tries: u32,
    pub passcode_lockout_until: Option<std::time::Instant>,
    pub last_user_activity: std::time::Instant,
    pub mic_test_loop_gen: u64,
    pub last_viewport_width: f32,
    pub last_sidebar_selection_revision: u64,
    pub last_sidebar_collapse_revision: u64,
    pub updater_state: DesktopUpdateState,
    pub update_banner_dismissed_version: Option<String>,
    pub update_op_in_flight: bool,
    pub pending_update_release_notes: Option<String>,
    pub whats_new: crate::views::app_shell::shell_whats_new::ShellWhatsNewState,
    pub login_modal_open: bool,
    pub login_modal_title: Option<String>,
    pub login_modal_subtitle: Option<String>,
    pub content_report_modal:
        Option<crate::views::content_hub::content_report_modal::ContentReportModalState>,
}

impl Default for ShellOverlayState {
    fn default() -> Self {
        Self::new()
    }
}

impl ShellOverlayState {
    /// Creates overlay state with an initial `1280.0` viewport width watermark.
    pub fn new() -> Self {
        Self {
            computer_overlay: None,
            media_viewer_overlay: None,
            iv_viewer_overlay: None,
            video_pip_state: None,
            floating_dock: GlobalFloatingDockState::new(),
            pending_media_editor_source: None,
            stashed_pending_media: None,
            download_controls: std::collections::HashMap::new(),
            audio_progress_ticker_gen: 0,
            voice_recording_ticker_gen: 0,
            active_voice_msg_id: None,
            is_passcode_locked: false,
            passcode_unlock_input: String::new(),
            passcode_unlock_error: None,
            passcode_bad_tries: 0,
            passcode_lockout_until: None,
            last_user_activity: std::time::Instant::now(),
            mic_test_loop_gen: 0,
            last_viewport_width: 1280.0,
            last_sidebar_selection_revision: 0,
            last_sidebar_collapse_revision: 0,
            updater_state: DesktopUpdateState::default(),
            update_banner_dismissed_version: None,
            update_op_in_flight: false,
            pending_update_release_notes: None,
            whats_new: crate::views::app_shell::shell_whats_new::ShellWhatsNewState::default(),
            login_modal_open: false,
            login_modal_title: None,
            login_modal_subtitle: None,
            content_report_modal: None,
        }
    }

    /// Dismisses remote computer, media lightbox, instant-view, video PiP, global floating dock, and passcode lock overlays.
    pub fn clear_overlays(&mut self) {
        self.computer_overlay = None;
        self.media_viewer_overlay = None;
        self.iv_viewer_overlay = None;
        if let Some(mut pip) = self.video_pip_state.take() {
            pip.audio_player.stop();
        }
        let _ = self.floating_dock.dismiss();
        self.pending_media_editor_source = None;
        self.stashed_pending_media = None;
        for ctrl in self.download_controls.values() {
            ctrl.cancel();
        }
        self.download_controls.clear();
        self.audio_progress_ticker_gen = self.audio_progress_ticker_gen.wrapping_add(1);
        self.voice_recording_ticker_gen = self.voice_recording_ticker_gen.wrapping_add(1);
        self.active_voice_msg_id = None;
        self.is_passcode_locked = false;
        self.passcode_unlock_input.clear();
        self.passcode_unlock_error = None;
        self.passcode_bad_tries = 0;
        self.passcode_lockout_until = None;
        self.mic_test_loop_gen = self.mic_test_loop_gen.wrapping_add(1);
        self.login_modal_open = false;
        self.login_modal_title = None;
        self.login_modal_subtitle = None;
        self.content_report_modal = None;
    }
}

/// Resolved desktop theme palette, accent/wallpaper overrides, bubble radius, and active locale flag.
#[derive(Debug, Clone)]
pub struct ShellThemeVisualState {
    pub palette: TdesktopThemePalette,
    pub theme_mode: TdesktopThemeMode,
    pub accent_color: Option<u32>,
    pub bubble_radius_px: u32,
    pub wallpaper_id: Option<String>,
    pub is_chinese_locale: bool,
}

impl Default for ShellThemeVisualState {
    fn default() -> Self {
        Self::new(
            TdesktopThemePalette::default(),
            TdesktopThemeMode::Night,
            false,
        )
    }
}

impl ShellThemeVisualState {
    /// Creates theme visual state with default `12px` bubble radius and no explicit accent/wallpaper overrides.
    pub fn new(
        palette: TdesktopThemePalette,
        theme_mode: TdesktopThemeMode,
        is_chinese_locale: bool,
    ) -> Self {
        Self {
            palette,
            theme_mode,
            accent_color: None,
            bubble_radius_px: 12,
            wallpaper_id: None,
            is_chinese_locale,
        }
    }

    /// Returns `"zh-CN"` when Chinese locale is active, otherwise `"en"`.
    pub fn active_lang_id(&self) -> &'static str {
        if self.is_chinese_locale {
            "zh-CN"
        } else {
            "en"
        }
    }
}

/// Multi-device & cloud computer registry, Bot computer profiles, pending approval queue,
/// remote assist configuration, active control sessions, MCP grants, and CLI status.
#[derive(Debug, Clone, Default)]
pub struct ShellComputersState {
    pub computers: Vec<ComputerNodeDto>,
    pub bot_profiles: HashMap<u64, BotComputerProfileDto>,
    pub pending_approvals: Vec<PendingComputerCommandDto>,
    pub current_host_node_id: Option<String>,
    pub relay_loop_started: bool,
    pub relay_generation: u64,
    pub tailnet_status: Option<gpui_telegram_proto::TailnetNodeStatus>,
    pub assist_config: Option<RemoteAssistConfigDto>,
    pub active_sessions: Vec<RemoteSessionDto>,
    pub mcp_grants: Vec<McpOAuthGrantSummaryDto>,
    pub mcp_endpoint_url: Option<String>,
    pub cli_status: Option<crate::app::cli_installer::CliInstallStatus>,
}

impl ShellComputersState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset_on_logout(&mut self) {
        self.computers.clear();
        self.bot_profiles.clear();
        self.pending_approvals.clear();
        self.current_host_node_id = None;
        self.relay_loop_started = false;
        self.relay_generation = self.relay_generation.wrapping_add(1);
        self.tailnet_status = None;
        self.assist_config = None;
        self.active_sessions.clear();
        self.mcp_grants.clear();
        self.mcp_endpoint_url = None;
    }
}

/// Live local IPC host and system tray icons.
#[derive(Default)]
pub struct ShellRemoteHostRuntime {
    pub ipc_server: Option<fabushi_remote_engine::ipc::LocalIpcServer>,
    pub ipc_handler: Option<Arc<crate::views::app_shell::desktop_ipc_host::DesktopLocalIpcHandler>>,
    pub tray_mac: crate::platform::mac::tray_mac::TrayMacMac,
    pub tray_win: crate::platform::win::tray_win::TrayWinWin,
    pub tray_linux: crate::platform::linux::tray_linux::TrayLinuxLinux,
    pub services_bootstrapped: bool,
    pub hub_events_started: bool,
}

impl ShellRemoteHostRuntime {
    pub fn new() -> Self {
        Self::default()
    }
}

/// Local Coding Agent Host runtime handle, probed CLI providers, and WS host registration fence.
#[derive(Default)]
pub struct ShellCodingHostState {
    pub runtime: Option<Arc<crate::views::app_shell::local_coding_runtime::LocalCodingHostRuntime>>,
    pub detected_providers: Vec<gpui_telegram_proto::DetectedCodingProvider>,
    pub registered_for_auth_gen: Option<u64>,
}

impl ShellCodingHostState {
    /// Creates an empty local coding host state.
    pub fn new() -> Self {
        Self::default()
    }

    /// Clears detected providers and registration fence, returning any active runtime for async shutdown.
    pub fn reset_on_logout(
        &mut self,
    ) -> Option<Arc<crate::views::app_shell::local_coding_runtime::LocalCodingHostRuntime>> {
        self.detected_providers.clear();
        self.registered_for_auth_gen = None;
        self.runtime.take()
    }
}

/// Raw captured PNG payloads keyed by `AttachedScreenRegion.id` so multimodal Bot turns can encode
/// vision attachments and persist cropped screenshots into the target Bot's DM chat.
#[derive(Clone, Debug)]
pub struct PointAndChatCapturedRaw {
    pub region_id: String,
    pub target_png: Vec<u8>,
    pub target_width: u32,
    pub target_height: u32,
    pub context_png: Option<Vec<u8>>,
}

/// Live orchestration state for **Fabushi Point and Chat (指向提问)** held on `AppShell`.
pub struct PointAndChatShellState {
    pub hotkey_manager: Arc<crate::platform::global_hotkey::GlobalHotkeyManager>,
    pub hotkey_status: crate::platform::global_hotkey::GlobalHotkeyStatus,
    pub shared: Arc<parking_lot::RwLock<crate::views::point_and_chat::PointAndChatSharedState>>,
    pub machine: fabushi_ui_specs::point_and_chat::PointAndChatMachine,
    pub overlay_windows: Vec<gpui::WindowHandle<crate::views::point_and_chat::PointOverlayView>>,
    pub popover_window: Option<gpui::WindowHandle<crate::views::point_and_chat::PointPopoverView>>,
    pub action_tx:
        tokio::sync::mpsc::UnboundedSender<crate::views::point_and_chat::PointAndChatAction>,
    pub action_rx:
        Option<tokio::sync::mpsc::UnboundedReceiver<crate::views::point_and_chat::PointAndChatAction>>,
    pub hover_gen: Arc<std::sync::atomic::AtomicU64>,
    pub capture_gen: u64,
    pub next_region_seq: u64,
    pub next_turn_item_seq: u64,
    pub last_hover_inspect: Option<(usize, fabushi_remote_engine::PointInspectResult)>,
    pub active_displays:
        Vec<(fabushi_ui_specs::point_and_chat::DisplayViewport, Option<gpui::DisplayId>)>,
    pub captured_raw_images: Vec<PointAndChatCapturedRaw>,
    pub sent_region_ids: HashSet<String>,
    pub replace_regions_on_next_capture: bool,
    pub active_chat_id: Option<u64>,
    pub active_turn_mirror: Option<(u64, u64, String)>,
    pub pending_bootstrap_turn: Option<(u64, String)>,
    pub ipc_bot_override: Option<i64>,
    pub last_popover_anchor: Option<(
        fabushi_ui_specs::point_and_chat::ScreenRect,
        fabushi_ui_specs::point_and_chat::DisplayViewport,
        Option<gpui::DisplayId>,
    )>,
    pub initialized: bool,
}

impl PointAndChatShellState {
    /// Initializes an idle Point and Chat state bound to the initial theme palette, locale, and hotkey label.
    pub fn new(
        is_zh: bool,
        palette: TdesktopThemePalette,
        hotkey_label: impl Into<String>,
    ) -> Self {
        let (action_tx, action_rx) = tokio::sync::mpsc::unbounded_channel();
        let hotkey_manager = Arc::new(crate::platform::global_hotkey::GlobalHotkeyManager::new());
        let hotkey_status = hotkey_manager.status();
        Self {
            hotkey_manager,
            hotkey_status,
            shared: Arc::new(parking_lot::RwLock::new(
                crate::views::point_and_chat::PointAndChatSharedState::new(
                    is_zh,
                    palette,
                    hotkey_label,
                ),
            )),
            machine: fabushi_ui_specs::point_and_chat::PointAndChatMachine::new(),
            overlay_windows: Vec::new(),
            popover_window: None,
            action_tx,
            action_rx: Some(action_rx),
            hover_gen: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            capture_gen: 0,
            next_region_seq: 0,
            next_turn_item_seq: 0,
            last_hover_inspect: None,
            active_displays: Vec::new(),
            captured_raw_images: Vec::new(),
            sent_region_ids: HashSet::new(),
            replace_regions_on_next_capture: false,
            active_chat_id: None,
            active_turn_mirror: None,
            pending_bootstrap_turn: None,
            ipc_bot_override: None,
            last_popover_anchor: None,
            initialized: false,
        }
    }

    /// Resets transient session-bound pointers (e.g. on logout or popover dismissal).
    pub fn clear_turn_tracking(&mut self) {
        self.active_turn_mirror = None;
        self.pending_bootstrap_turn = None;
        self.sent_region_ids.clear();
        self.captured_raw_images.clear();
        self.last_hover_inspect = None;
        self.replace_regions_on_next_capture = false;
        self.ipc_bot_override = None;
    }
}

/// Returns `true` when `sidebar.selection_revision` advances with a selected dialog,
/// preventing hover or background notifications at an unchanged revision from switching panels.
pub fn should_switch_to_chats_on_sidebar_selection(
    current_revision: u64,
    last_seen_revision: &mut u64,
    has_selected_dialog: bool,
) -> bool {
    if current_revision == *last_seen_revision {
        return false;
    }
    *last_seen_revision = current_revision;
    has_selected_dialog
}

fn delivery_status_rank(status: DeliveryStatus) -> u8 {
    match status {
        DeliveryStatus::Failed => 0,
        DeliveryStatus::Sending => 0,
        DeliveryStatus::Sent => 1,
        DeliveryStatus::Read => 2,
    }
}

fn max_delivery_status(a: DeliveryStatus, b: DeliveryStatus) -> DeliveryStatus {
    if delivery_status_rank(a) >= delivery_status_rank(b) {
        a
    } else {
        b
    }
}

/// Heuristic threshold distinguishing provisional client-nonce message IDs (seeded from epoch ms,
/// `>= 1_000_000_000_000`) from authoritative monotonic server `message_id`s (`1, 2, 3, ...`).
const PROVISIONAL_CLIENT_NONCE_MIN_ID: u64 = 1_000_000_000_000;

fn is_confirmed_server_message(m: &MessageItemModel) -> bool {
    m.id > 0
        && !m.is_local_only()
        && m.delivery_status != DeliveryStatus::Sending
        && m.id < PROVISIONAL_CLIENT_NONCE_MIN_ID
}

fn ensure_confirmed_message_order(list: &mut Vec<MessageItemModel>, target_idx: usize) {
    let Some(target) = list.get(target_idx) else {
        return;
    };
    if !is_confirmed_server_message(target) {
        return;
    }
    let target_id = target.id;
    // 1. If a confirmed server message with a larger ID already precedes `target_idx`,
    //    relocate `target` immediately before the earliest such message.
    if let Some(first_larger_idx) = list[..target_idx]
        .iter()
        .position(|m| is_confirmed_server_message(m) && m.id > target_id)
    {
        let item = list.remove(target_idx);
        list.insert(first_larger_idx, item);
    } else if let Some(rel) = list[target_idx + 1..]
        .iter()
        .rposition(|m| is_confirmed_server_message(m) && m.id < target_id)
    {
        // 2. Conversely, if a confirmed server message with a smaller ID sits after `target_idx`
        //    (e.g. a provisional bubble at an earlier slot was confirmed with a higher server_id
        //    after an earlier-ID WS message landed below it), relocate `target` immediately after it.
        let insert_idx = target_idx + 1 + rel;
        let item = list.remove(target_idx);
        list.insert(insert_idx, item);
    }
}

/// Promotes an optimistic message (`local_id`) to authoritative `server_id` in place,
/// preserving the highest delivery status, collapsing any duplicate with `server_id` into
/// its chronological slot, and maintaining monotonic `server_id` ordering among confirmed messages.
pub fn reconcile_stage_message_list(
    list: &mut Vec<MessageItemModel>,
    local_id: u64,
    server_id: u64,
    min_status: DeliveryStatus,
) -> bool {
    let existing_server_idx = (server_id > 0)
        .then(|| list.iter().position(|m| m.id == server_id))
        .flatten();
    let local_idx = list.iter().position(|m| m.id == local_id);

    match (local_idx, existing_server_idx) {
        (Some(l_idx), Some(s_idx)) if l_idx != s_idx => {
            let local_status = list[l_idx].delivery_status;
            let local_reactions = list[l_idx].reactions.clone();
            let merged_status = max_delivery_status(
                max_delivery_status(list[s_idx].delivery_status, local_status),
                min_status,
            );
            list[s_idx].delivery_status = merged_status;
            if list[s_idx].reactions.is_empty() && !local_reactions.is_empty() {
                list[s_idx].reactions = local_reactions;
            }
            let final_idx = if l_idx < s_idx {
                let server_item = list.remove(s_idx);
                list[l_idx] = server_item;
                l_idx
            } else {
                list.remove(l_idx);
                s_idx
            };
            ensure_confirmed_message_order(list, final_idx);
            true
        }
        (Some(l_idx), _) => {
            if server_id > 0 {
                list[l_idx].id = server_id;
            }
            list[l_idx].delivery_status =
                max_delivery_status(list[l_idx].delivery_status, min_status);
            ensure_confirmed_message_order(list, l_idx);
            true
        }
        (None, Some(s_idx)) => {
            list[s_idx].delivery_status =
                max_delivery_status(list[s_idx].delivery_status, min_status);
            ensure_confirmed_message_order(list, s_idx);
            true
        }
        (None, None) => false,
    }
}

#[cfg(test)]
mod commit_order_and_reconcile_tests {
    use super::*;
    use crate::views::stage::cards::{MessageContent, MessageDirection};

    fn make_msg(id: u64, dir: MessageDirection, status: DeliveryStatus, text: &str) -> MessageItemModel {
        MessageItemModel {
            id,
            sender_id: if dir == MessageDirection::Outgoing { 1 } else { 2 },
            sender_name: "Test".to_string(),
            avatar_initials: "T".to_string(),
            avatar_color: 0x3B82F6,
            direction: dir,
            timestamp: "12:00".to_string(),
            delivery_status: status,
            reply_to: None,
            reactions: Vec::new(),
            content: MessageContent::Text {
                text: text.to_string(),
                is_edited: false,
            },
            bot_keyboard: None,
            is_pinned: false,
        }
    }

    #[test]
    fn reconcile_stage_message_list_preserves_chronological_slot_and_monotonic_server_order() {
        // Case 1: duplicate (local_id before commentary, server_id pushed after commentary)
        // must collapse into the earlier chronological slot BEFORE commentary.
        let nonce_user = 1_733_555_000_001u64;
        let nonce_comm = 1_733_555_000_002u64;
        let mut list = vec![
            make_msg(100, MessageDirection::Incoming, DeliveryStatus::Read, "prev"),
            make_msg(nonce_user, MessageDirection::Outgoing, DeliveryStatus::Sending, "user q"),
            make_msg(nonce_comm, MessageDirection::Incoming, DeliveryStatus::Read, "commentary"),
            make_msg(101, MessageDirection::Outgoing, DeliveryStatus::Sent, "user q"),
        ];
        assert!(reconcile_stage_message_list(
            &mut list,
            nonce_user,
            101,
            DeliveryStatus::Sent
        ));
        let ids: Vec<u64> = list.iter().map(|m| m.id).collect();
        assert_eq!(ids, vec![100, 101, nonce_comm]);

        // Case 2: out-of-order confirmed ACK (101 confirmed after 102) relocates 101 before 102.
        let mut list2 = vec![
            make_msg(100, MessageDirection::Incoming, DeliveryStatus::Read, "prev"),
            make_msg(102, MessageDirection::Incoming, DeliveryStatus::Read, "final"),
            make_msg(nonce_comm, MessageDirection::Incoming, DeliveryStatus::Read, "commentary"),
        ];
        assert!(reconcile_stage_message_list(
            &mut list2,
            nonce_comm,
            101,
            DeliveryStatus::Read
        ));
        let ids2: Vec<u64> = list2.iter().map(|m| m.id).collect();
        assert_eq!(ids2, vec![100, 101, 102]);

        // Case 3: earlier provisional slot promoted to a higher server_id (102) while an
        // earlier-ID confirmed message (101) sits after it -> relocates 102 after 101.
        let mut list3 = vec![
            make_msg(100, MessageDirection::Incoming, DeliveryStatus::Read, "prev"),
            make_msg(nonce_user, MessageDirection::Outgoing, DeliveryStatus::Sending, "user q"),
            make_msg(101, MessageDirection::Incoming, DeliveryStatus::Read, "earlier server"),
        ];
        assert!(reconcile_stage_message_list(
            &mut list3,
            nonce_user,
            102,
            DeliveryStatus::Sent
        ));
        let ids3: Vec<u64> = list3.iter().map(|m| m.id).collect();
        assert_eq!(ids3, vec![100, 101, 102]);
    }

    #[test]
    fn chat_commit_chain_enforces_strict_fifo_across_concurrent_commits() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let chain = Arc::new(ChatCommitChain::new());
            let mut t1 = chain.enqueue(77);
            let mut t2 = chain.enqueue(77);
            let mut t3 = chain.enqueue(77);
            let order = Arc::new(parking_lot::Mutex::new(Vec::<&'static str>::new()));

            let o1 = Arc::clone(&order);
            let h1 = tokio::spawn(async move {
                t1.wait_turn().await;
                tokio::time::sleep(std::time::Duration::from_millis(40)).await;
                o1.lock().push("user_msg");
                drop(t1);
            });
            let o2 = Arc::clone(&order);
            let h2 = tokio::spawn(async move {
                t2.wait_turn().await;
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                o2.lock().push("commentary");
                drop(t2);
            });
            let o3 = Arc::clone(&order);
            let h3 = tokio::spawn(async move {
                t3.wait_turn().await;
                o3.lock().push("final_answer");
                drop(t3);
            });

            let _ = tokio::join!(h1, h2, h3);
            assert_eq!(*order.lock(), vec!["user_msg", "commentary", "final_answer"]);
        });
    }

    #[test]
    fn chat_commit_ticket_wait_turn_is_safe_outside_tokio_reactor() {
        let chain = ChatCommitChain::new();
        let t1 = chain.enqueue(88);
        let mut t2 = chain.enqueue(88);
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(15));
            drop(t1);
        });
        // Execute on a non-Tokio executor (no Tokio runtime entered on this thread).
        futures::executor::block_on(async {
            t2.wait_turn().await;
        });
        releaser.join().unwrap();
    }
}
