use crate::db::miniapp_store::MiniAppRecord;
use crate::db::moments_store::{OFFICIAL_DEFAULT_BOT_USER_ID, extract_server_media_id};
use crate::db::scenes_store::NewCodeSceneInput;
use crate::db::shop_store::{NewShopGoodsInput, ShopGoodsPatchInput};
use crate::db::{ChatMemberRecord, ChatRecord, CreationOpError, ForumTopicRecord, ServerDatabase};
use crate::media::cas_store::CasStore;
use crate::messaging::pipeline::MessagePipeline;
use crate::miniapp_webmcp::{
    DEFAULT_TAKEOVER_WAIT_TIMEOUT, DEFAULT_WEBMCP_RPC_TIMEOUT, MiniAppWebMcpBroker,
};
use crate::routes::creator_bot::{
    build_default_game_payload, build_default_music_payload, compute_book_word_count,
    default_category_for_engine, default_cover_for_kind, default_engine_for_category,
    detect_language, emit_user_creation_changed_to_hub, ensure_bot_summary,
    parse_book_chapters_or_default, resolve_owner_display_name, sanitize_recommendation_reason,
    synthesize_and_store_music_tracks,
};
use crate::search::PublicCatalogSearchService;
use crate::search::hybrid_memory::HybridMemoryEngine;
use crate::search::schema::{SearchDocument, SearchQueryParams};
use crate::search::tantivy_indexer::TantivyIndexer;
use crate::server::{AppState, extract_message_content_text};
use crate::sync::pts_engine::PtsEngine;
use crate::ws::GatewayHub;
use chrono::Utc;
use fabushi_harness::feed::goods_tools::{
    parse_goods_create_args, parse_goods_delete_args, parse_goods_list_args,
    parse_goods_update_args, validate_goods_image_url,
};
use fabushi_harness::scenes::tools::parse_scene_publish_args;
use fabushi_harness::scenes::sanitize_scene_slug;
use gpui_telegram_agent::hermes::toolsets::{BoxFuture, PlatformImBridge, PlatformImCaller};
use gpui_telegram_core::core::deep_links::{AppleDeepLink, AppleDeepLinkSection};
use gpui_telegram_core::error::TelegramError;
use gpui_telegram_core::types::{ChatId, MsgId, PeerId, TopicId, UserId};
use gpui_telegram_proto::cards::GenerativeCard;
use gpui_telegram_proto::contracts::ForumTopicDto;
use gpui_telegram_proto::creations::{
    BookPayload, CatalogSortMode, ChordEvent, CoverArtwork, CreateCreationRequest, CreationKind,
    CreationPayload, CreationReviewStatus, CreationVisibility, GameAchievementDef, GameCategory,
    GameEngineKind, GamePayload, GameSpec, InstrumentSpec, MAX_CREATION_GENRES, MAX_CREATION_TAGS,
    MusicPayload, MusicTrack, NoteEvent, SubmitReviewRequest, SyncedLyricLine, SynthWaveform,
    UpdateCreationRequest, UserCreationDto,
};
use gpui_telegram_proto::fabushi_scenes_contracts::CodeSceneRuntimeKind;
use gpui_telegram_proto::fabushi_shop_contracts::{
    FabushiShopGoodsStatus, ShopGoodsListQuery, format_price_cny,
};
use gpui_telegram_proto::message::{MessageContent, MessageItem, ReplyHeader};
use gpui_telegram_proto::miniapp_contracts::{
    MiniAppActionRequest, MiniAppExecutionSurface, MiniAppManifestDto, MiniAppResourceSpec,
    MiniAppUiSchema, MiniAppWebMcpCommand, WebMcpToolDescriptor,
};
use gpui_telegram_proto::sync::{PtsUpdate, ReactionEvent, UpdateEvent};
use gpui_telegram_proto::ws::WsServerFrame;
use serde_json::{Value, json};
use std::sync::{Arc, OnceLock, Weak};
use uuid::Uuid;

fn proto_execution_surface_str(surface: MiniAppExecutionSurface) -> &'static str {
    match surface {
        MiniAppExecutionSurface::WebMcp => "web_mcp",
        MiniAppExecutionSurface::ServerAction => "server_action",
        MiniAppExecutionSurface::Hybrid => "hybrid",
        MiniAppExecutionSurface::HeadlessWasm => "headless_wasm",
    }
}

fn desktop_ws_surface_and_mode(
    surface: Option<MiniAppExecutionSurface>,
) -> (&'static str, &'static str) {
    let surface_str = surface.map(proto_execution_surface_str).unwrap_or("web_mcp");
    let mode_str = if surface == Some(MiniAppExecutionSurface::HeadlessWasm) {
        "headless_wasm"
    } else {
        "live_webmcp"
    };
    (surface_str, mode_str)
}

fn revoke_outer_host_file_leases(args: &Value) {
    let key = fabushi_harness::miniapp::WEBMCP_HOST_FILE_LEASES_ARG_KEY;
    if let Some(outer_leases) = args.get(key) {
        let mut map = serde_json::Map::new();
        map.insert(key.to_string(), outer_leases.clone());
        let mut probe = Value::Object(map);
        crate::miniapp_famap::strip_and_revoke_host_file_leases(&mut probe);
    }
}

/// Fails closed when any `_fabushi_files` attachment exceeds the 25 MiB WebMCP browser/remote
/// upload cap (`browser_policy::MAX_UPLOAD_FILE_BYTES`), since files >25 MiB are only permitted
/// for local Desktop Headless WASM streaming via process-local file leases.
fn enforce_remote_file_size_limit(tool_args: &Value) -> Result<(), String> {
    let max_bytes = fabushi_harness::browser_policy::MAX_UPLOAD_FILE_BYTES;
    let Some(files) = tool_args
        .get(fabushi_harness::miniapp::WEBMCP_FILES_ARG_KEY)
        .and_then(Value::as_array)
    else {
        return Ok(());
    };
    for item in files {
        let size = item.get("size_bytes").and_then(Value::as_u64).unwrap_or(0);
        if size > max_bytes {
            let name = item
                .get("file_name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("attachment");
            return Err(format!(
                "WebMCP file '{name}' size ({size} bytes) exceeds remote WebMCP / ServerAction upload limit ({max_bytes} bytes); files >25 MiB require local Desktop Headless WASM streaming"
            ));
        }
    }
    Ok(())
}

fn extract_webmcp_page_error(summary: Option<&Value>) -> Option<String> {
    let obj = summary?.as_object()?;
    if let Some(boot_err) = obj
        .get("boot_error")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(boot_err.to_string());
    }
    if let Some(arr) = obj.get("page_errors").and_then(|v| v.as_array()) {
        let msgs: Vec<&str> = arr
            .iter()
            .filter_map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()))
            .collect();
        if !msgs.is_empty() {
            return Some(msgs.join("; "));
        }
    }
    if let Some(toast) = obj
        .get("visible_toast")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let lower = toast.to_ascii_lowercase();
        const INDICATORS: [&str; 10] = [
            "失败",
            "error",
            "exception",
            "compileerror",
            "wasm",
            "404",
            "500",
            "无法",
            "崩溃",
            "failed",
        ];
        if INDICATORS.iter().any(|ind| lower.contains(ind)) {
            return Some(toast.to_string());
        }
    }
    None
}

fn strip_fabushi_app_uri_prefix(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    let prefix = trimmed.get(..14)?;
    if !prefix.eq_ignore_ascii_case("fabushi-app://") {
        return None;
    }
    let rest = trimmed[14..].trim_start_matches('/');
    let id = rest.split(['/', '?', '#']).next().unwrap_or("").trim();
    (!id.is_empty()).then_some(id)
}

fn start_param_requests_offline(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    let normalized = lower.replace("%3d", "=").replace("%26", "&");
    normalized
        .trim_start_matches(['?', '#'])
        .split(['&', ';', ',', ' '])
        .any(|part| {
            matches!(
                part.trim(),
                "offline"
                    | "offline=true"
                    | "offline=1"
                    | "offlinemode=true"
                    | "offlinemode=1"
                    | "offline_mode=true"
                    | "offline_mode=1"
                    | "mode=offline"
                    | "mode=offline_fapp"
                    | "mode=fapp"
                    | "prefer_offline=true"
                    | "prefer_offline=1"
            )
        })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MiniAppLaunchModeContract {
    pub(crate) launch_mode: &'static str,
    pub(crate) prefer_offline: bool,
    pub(crate) explicit_offline: bool,
    pub(crate) explicit_app_id: bool,
}

/// Computes the shared `(launch_mode, prefer_offline, explicit_offline, explicit_app_id)` wire
/// contract injected into `MiniAppWebMcpCommand.arguments` for `launch_miniapp`,
/// `webmcp_discover`, and `webmcp_call_tool`.
pub(crate) fn resolve_miniapp_launch_mode_contract(args: &Value) -> MiniAppLaunchModeContract {
    let raw_kind = args
        .get("kind")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let kind_plugin = matches!(raw_kind.as_deref(), Some("plugin" | "fapp" | "offline_plugin"));
    let kind_miniapp = matches!(raw_kind.as_deref(), Some("miniapp" | "web" | "online_miniapp"));
    let raw_mode = args
        .get("mode")
        .or_else(|| args.get("launch_mode"))
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let mode_offline = matches!(
        raw_mode.as_deref(),
        Some("offline" | "offline_fapp" | "fapp" | "plugin")
    );
    let mode_online = matches!(
        raw_mode.as_deref(),
        Some("online" | "online_web" | "web" | "miniapp")
    );
    let raw_offline = args
        .get("offline")
        .or_else(|| args.get("prefer_offline"))
        .and_then(Value::as_bool);
    let raw_short = args
        .get("short_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let short_is_fapp_uri = strip_fabushi_app_uri_prefix(raw_short).is_some();
    let raw_app_id = args
        .get("app_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let app_id_is_fapp_uri = strip_fabushi_app_uri_prefix(raw_app_id).is_some();
    let normalized_app_id = strip_fabushi_app_uri_prefix(raw_app_id).unwrap_or(raw_app_id);
    let explicit_app_id = normalized_app_id.contains('.')
        && fabushi_harness::apps::is_valid_app_id(&normalized_app_id.to_ascii_lowercase());
    let start_param_offline = args
        .get("start_param")
        .and_then(Value::as_str)
        .is_some_and(start_param_requests_offline);

    let explicit_online =
        (kind_miniapp || mode_online || raw_offline == Some(false)) && !kind_plugin && !mode_offline;
    let explicit_offline = !explicit_online
        && (kind_plugin
            || raw_offline == Some(true)
            || mode_offline
            || short_is_fapp_uri
            || app_id_is_fapp_uri
            || start_param_offline);
    let prefer_offline = !explicit_online && (explicit_offline || explicit_app_id);
    let launch_mode = if explicit_online {
        "online"
    } else if prefer_offline {
        "offline"
    } else {
        "auto"
    };

    MiniAppLaunchModeContract {
        launch_mode,
        prefer_offline,
        explicit_offline,
        explicit_app_id,
    }
}

fn inject_miniapp_launch_mode_args(args: &Value, cmd_args: &mut Value) {
    let contract = resolve_miniapp_launch_mode_contract(args);
    if let Some(obj) = cmd_args.as_object_mut() {
        obj.insert("prefer_offline".to_string(), json!(contract.prefer_offline));
        obj.insert(
            "explicit_offline".to_string(),
            json!(contract.explicit_offline),
        );
        obj.insert("launch_mode".to_string(), json!(contract.launch_mode));
        obj.insert(
            "explicit_app_id".to_string(),
            json!(contract.explicit_app_id),
        );
        if let Some(kind) = args
            .get("kind")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            obj.insert("tab_kind".to_string(), json!(kind.to_ascii_lowercase()));
        }
        if let Some(open_in) = args
            .get("open_in")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            obj.insert("open_in".to_string(), json!(open_in.to_ascii_lowercase()));
        }
        if let Some(tab_id) = args
            .get("tab_id")
            .or_else(|| args.get("target_tab_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            obj.insert("target_tab_id".to_string(), json!(tab_id));
        }
    }
}

pub struct ServerPlatformImBridge {
    db: Arc<ServerDatabase>,
    pipeline: Arc<MessagePipeline>,
    pts_engine: Arc<PtsEngine>,
    gateway_hub: Weak<GatewayHub>,
    search_indexer: Weak<TantivyIndexer>,
    hybrid_memory: Weak<HybridMemoryEngine>,
    webmcp_broker: Weak<MiniAppWebMcpBroker>,
    community_search: Weak<gpui_telegram_community::CommunitySearchIndexer>,
    community_bot_guard: Weak<gpui_telegram_community::BotLoopGuard>,
    state_weak: Arc<OnceLock<Weak<AppState>>>,
    cas: Option<Weak<CasStore>>,
    webmcp_rpc_timeout: std::time::Duration,
}

impl ServerPlatformImBridge {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        db: Arc<ServerDatabase>,
        pipeline: Arc<MessagePipeline>,
        pts_engine: Arc<PtsEngine>,
        gateway_hub: Weak<GatewayHub>,
        search_indexer: Weak<TantivyIndexer>,
        hybrid_memory: Weak<HybridMemoryEngine>,
        webmcp_broker: Weak<MiniAppWebMcpBroker>,
        community_search: Weak<gpui_telegram_community::CommunitySearchIndexer>,
        community_bot_guard: Weak<gpui_telegram_community::BotLoopGuard>,
        state_weak: Arc<OnceLock<Weak<AppState>>>,
    ) -> Self {
        Self {
            db,
            pipeline,
            pts_engine,
            gateway_hub,
            search_indexer,
            hybrid_memory,
            webmcp_broker,
            community_search,
            community_bot_guard,
            state_weak,
            cas: None,
            webmcp_rpc_timeout: DEFAULT_WEBMCP_RPC_TIMEOUT,
        }
    }

    pub fn with_cas(mut self, cas: Weak<CasStore>) -> Self {
        self.cas = Some(cas);
        self
    }

    pub fn with_webmcp_rpc_timeout(mut self, timeout: std::time::Duration) -> Self {
        self.webmcp_rpc_timeout = timeout;
        self
    }

    fn resolve_cas(&self) -> Option<Arc<CasStore>> {
        self.cas.as_ref().and_then(Weak::upgrade).or_else(|| {
            self.state_weak
                .get()
                .and_then(Weak::upgrade)
                .map(|s| Arc::clone(&s.cas))
        })
    }

    /// Strict owner pinning for private cloud creation mutations/reads:
    /// NEVER falls back to `caller.bot_id` and NEVER trusts an `owner_user_id` argument.
    fn require_authenticated_owner(caller: &PlatformImCaller) -> Result<UserId, String> {
        caller
            .user_id
            .filter(|&u| u > 0)
            .map(UserId)
            .ok_or_else(|| {
                "Authenticated user_id is required for private cloud creation operations".into()
            })
    }

    fn emit_creation_changed(&self, dto: &UserCreationDto) {
        if let Some(hub) = self.gateway_hub.upgrade() {
            emit_user_creation_changed_to_hub(&hub, dto);
        }
    }

    fn resolve_caller_user(&self, caller: &PlatformImCaller) -> Result<UserId, String> {
        if let Some(uid) = caller.user_id.filter(|&u| u > 0) {
            return Ok(UserId(uid));
        }
        if let Some(bid) = caller.bot_id.filter(|&b| b > 0) {
            return Ok(UserId(bid as u64));
        }
        if let Some(ref agent_id) = caller.bound_agent_id {
            if let Ok(bots) = self.db.list_all_bots() {
                if let Some(bot) = bots.into_iter().find(|b| b.agent_id == *agent_id) {
                    return Ok(UserId(bot.bot_user_id as u64));
                }
            }
            if let Ok(Some(bot)) = self.db.get_bot_by_username(agent_id) {
                return Ok(UserId(bot.bot_user_id as u64));
            }
        }
        Err("Authenticated caller user_id or bot_id is required for PlatformIm operations".into())
    }

    fn reject_cross_chat_arg(args: &Value, pinned: i64) -> Result<(), String> {
        if let Some(explicit_val) = args.get("chat_id").filter(|v| !v.is_null()) {
            if explicit_val.as_i64() != Some(pinned) {
                return Err(format!(
                    "Cross-chat target mismatch: caller context is pinned to chat {pinned}, got {explicit_val}"
                ));
            }
        }
        Ok(())
    }

    fn require_chat_id(args: &Value, caller: &PlatformImCaller) -> Result<ChatId, String> {
        if let Some(pinned) = caller.chat_id {
            Self::reject_cross_chat_arg(args, pinned)?;
            if pinned <= 0 {
                return Err("Positive 'chat_id' is required".to_string());
            }
            return Ok(ChatId(pinned));
        }
        args.get("chat_id")
            .and_then(|v| v.as_i64())
            .filter(|&c| c > 0)
            .map(ChatId)
            .ok_or_else(|| "Positive 'chat_id' is required".to_string())
    }

    fn check_membership(
        &self,
        chat_id: ChatId,
        user_id: UserId,
    ) -> Result<(ChatRecord, bool), String> {
        let chat = self
            .db
            .get_chat(chat_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("Chat {} not found", chat_id.0))?;
        let member = self
            .db
            .get_chat_member(chat_id, user_id)
            .map_err(|e| e.to_string())?;
        let is_creator = chat.creator_id == user_id;
        let is_active = is_creator
            || member
                .as_ref()
                .is_some_and(|m| !ServerDatabase::is_inactive_member_role(&m.role));
        if !is_active {
            return Err(format!(
                "User {} is not an active member of chat {}",
                user_id.0, chat_id.0
            ));
        }
        let is_admin = is_creator
            || member.as_ref().is_some_and(|m| {
                ServerDatabase::is_admin_member_role(&m.role) || m.admin_rights != 0
            });
        Ok((chat, is_admin))
    }

    fn check_send_permitted(
        &self,
        chat_id: ChatId,
        user_id: UserId,
    ) -> Result<(ChatRecord, bool), String> {
        let (chat, is_admin) = self.check_membership(chat_id, user_id)?;
        if let Some(m) = self
            .db
            .get_chat_member(chat_id, user_id)
            .map_err(|e| e.to_string())?
        {
            if m.role.trim().eq_ignore_ascii_case("restricted") && (m.banned_rights & 1) != 0 {
                return Err("User is restricted from sending messages".to_string());
            }
        }
        if matches!(chat.chat_type, 0 | 4) {
            if let Ok(members) = self.db.get_chat_members(chat_id) {
                for peer_uid in members {
                    if peer_uid != user_id
                        && (self.db.is_user_blocked(peer_uid, user_id).unwrap_or(false)
                            || self.db.is_user_blocked(user_id, peer_uid).unwrap_or(false))
                    {
                        return Err("Cannot send messages in a blocked direct chat".to_string());
                    }
                }
            }
        }
        Ok((chat, is_admin))
    }

    fn broadcast_pts(&self, chat_id: ChatId, update: PtsUpdate) {
        if let Some(hub) = self.gateway_hub.upgrade() {
            hub.broadcast_to_chat_and_members(chat_id, None, WsServerFrame::PtsPush(update));
        }
    }

    fn broadcast_event(&self, chat_id: ChatId, event: UpdateEvent) {
        if let Ok((_pts, update)) = self.pts_engine.advance_pts(chat_id, 1, event.clone()) {
            self.broadcast_pts(chat_id, update);
        } else if let Some(hub) = self.gateway_hub.upgrade() {
            hub.broadcast_to_chat_and_members(chat_id, None, WsServerFrame::Update(event));
        }
    }

    fn resolve_target_miniapp(
        &self,
        args: &Value,
        caller: &PlatformImCaller,
        caller_uid: UserId,
    ) -> Result<(MiniAppRecord, Option<ChatId>), String> {
        let explicit_bot = args
            .get("bot_username")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().trim_start_matches('@').to_string())
            .filter(|s| !s.is_empty());
        let explicit_short = args
            .get("short_name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| strip_fabushi_app_uri_prefix(s).unwrap_or(s).to_string())
            .filter(|s| !s.is_empty());
        let explicit_app_id = args
            .get("app_id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| strip_fabushi_app_uri_prefix(s).unwrap_or(s).to_string())
            .filter(|s| !s.is_empty());

        let app_from_id = if let Some(app_id) = &explicit_app_id {
            if let Some(rec) = self
                .db
                .get_mini_app_by_id(app_id)
                .map_err(|e| e.to_string())?
            {
                Some(rec)
            } else {
                crate::miniapp_famap::find_miniapp_by_fapp_app_id(&self.db, app_id)
            }
        } else {
            None
        };

        let app = if let (Some(bot_un), Some(short)) = (&explicit_bot, &explicit_short) {
            if let Some(exact) = self
                .db
                .get_mini_app(bot_un, short)
                .map_err(|e| e.to_string())?
            {
                exact
            } else if bot_un.eq_ignore_ascii_case("fabushi_bot")
                && (short.eq_ignore_ascii_case("global-dharma")
                    || short.eq_ignore_ascii_case("com.fabushi.global-dharma")
                    || short.eq_ignore_ascii_case("app"))
            {
                self.db
                    .get_mini_app(bot_un, "fabushi")
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| format!("MiniApp '{bot_un}/{short}' not found"))?
            } else if let Some(by_fapp) =
                crate::miniapp_famap::find_miniapp_by_fapp_app_id(&self.db, short)
                    .filter(|rec| rec.bot_username.eq_ignore_ascii_case(bot_un))
            {
                by_fapp
            } else {
                return Err(format!("MiniApp '{bot_un}/{short}' not found"));
            }
        } else if let Some(bot_un) = &explicit_bot {
            let bot = self
                .db
                .get_bot_by_username(bot_un)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("Bot '@{bot_un}' not found"))?;
            let apps = self
                .db
                .list_mini_apps_for_bot(bot.bot_user_id)
                .map_err(|e| e.to_string())?;
            if let Some(ref by_id) = app_from_id {
                if let Some(matched) = apps.iter().find(|a| a.app_id == by_id.app_id) {
                    matched.clone()
                } else {
                    return Err(format!(
                        "Conflicting Mini-App target: app_id '{}' does not belong to bot '@{bot_un}'",
                        explicit_app_id.as_deref().unwrap_or("")
                    ));
                }
            } else {
                apps.into_iter()
                    .next()
                    .ok_or_else(|| format!("Bot '@{bot_un}' has no attached Mini App"))?
            }
        } else if let Some(app_id) = &explicit_app_id {
            let rec = app_from_id
                .clone()
                .ok_or_else(|| format!("MiniApp '{app_id}' not found"))?;
            if let Some(short) = &explicit_short {
                let paired = crate::miniapp_famap::resolve_paired_fapp_app_id(&self.db, &rec);
                let short_matches = rec.short_name.eq_ignore_ascii_case(short)
                    || rec.app_id.eq_ignore_ascii_case(short)
                    || paired
                        .as_deref()
                        .is_some_and(|fid| fid.eq_ignore_ascii_case(short));
                if !short_matches {
                    return Err(format!(
                        "Conflicting Mini-App target: app_id '{app_id}' belongs to '{}/{}', not short_name '{short}'",
                        rec.bot_username, rec.short_name
                    ));
                }
            }
            rec
        } else if let Some(bot_id) = caller.bot_id.filter(|&id| id > 0) {
            let apps = self
                .db
                .list_mini_apps_for_bot(bot_id)
                .map_err(|e| e.to_string())?;
            if let Some(short) = &explicit_short {
                apps.into_iter()
                    .find(|a| {
                        a.short_name.eq_ignore_ascii_case(short)
                            || (a.bot_username.eq_ignore_ascii_case("fabushi_bot")
                                && a.short_name.eq_ignore_ascii_case("fabushi")
                                && (short.eq_ignore_ascii_case("global-dharma")
                                    || short.eq_ignore_ascii_case("com.fabushi.global-dharma")
                                    || short.eq_ignore_ascii_case("app")))
                    })
                    .or_else(|| crate::miniapp_famap::find_miniapp_by_fapp_app_id(&self.db, short))
                    .ok_or_else(|| format!("MiniApp '{short}' not found on caller bot {bot_id}"))?
            } else {
                apps.into_iter()
                    .next()
                    .ok_or_else(|| format!("Caller bot {bot_id} has no attached Mini App"))?
            }
        } else if let Some(short) = &explicit_short {
            crate::miniapp_famap::find_miniapp_by_fapp_app_id(&self.db, short)
                .ok_or_else(|| format!("MiniApp '{short}' not found"))?
        } else {
            return Err("'bot_username' and 'short_name' are required".to_string());
        };

        if let Some(aid) = &explicit_app_id {
            let paired = crate::miniapp_famap::resolve_paired_fapp_app_id(&self.db, &app);
            let id_matches = app.app_id.eq_ignore_ascii_case(aid)
                || paired
                    .as_deref()
                    .is_some_and(|fid| fid.eq_ignore_ascii_case(aid))
                || app_from_id
                    .as_ref()
                    .is_some_and(|rec| rec.app_id == app.app_id);
            if !id_matches {
                return Err(format!(
                    "Conflicting Mini-App target: app_id '{aid}' does not match '{}/{}'",
                    app.bot_username, app.short_name
                ));
            }
        }

        let explicit_chat = args
            .get("chat_id")
            .and_then(|v| v.as_i64())
            .filter(|&c| c > 0);
        let target_chat = if let Some(pinned) = caller.chat_id {
            Self::reject_cross_chat_arg(args, pinned)?;
            Some(ChatId(pinned)).filter(|c| c.0 > 0)
        } else {
            explicit_chat.map(ChatId)
        };
        if let Some(chat_id) = target_chat {
            let _ = self.check_membership(chat_id, caller_uid)?;
        }
        Ok((app, target_chat))
    }

    fn resolve_command_app_id(&self, app: &MiniAppRecord) -> Option<String> {
        crate::miniapp_famap::resolve_paired_fapp_app_id(&self.db, app).or_else(|| {
            let trimmed = app.app_id.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        })
    }

    fn headless_webmcp_catalog(app: &MiniAppRecord) -> Vec<WebMcpToolDescriptor> {
        vec![
            WebMcpToolDescriptor::basic(
                "get_state",
                format!("读取 {} 小程序当前界面状态与字段", app.title),
                json!({ "type": "object", "properties": {} }),
                true,
            ),
            WebMcpToolDescriptor::basic(
                "page_inspect",
                "探测当前网页可交互元素（按钮、输入框、表单项）",
                json!({ "type": "object", "properties": {} }),
                true,
            ),
            WebMcpToolDescriptor::basic(
                "page_click",
                "点击网页内匹配 selector 或按钮文案的元素",
                json!({
                    "type": "object",
                    "properties": {
                        "selector": { "type": "string" },
                        "text": { "type": "string" }
                    }
                }),
                false,
            ),
            WebMcpToolDescriptor::basic(
                "page_fill",
                "填写输入框或更新指定组件值",
                json!({
                    "type": "object",
                    "required": ["value"],
                    "properties": {
                        "selector": { "type": "string" },
                        "widget_id": { "type": "string" },
                        "value": {}
                    }
                }),
                false,
            ),
            WebMcpToolDescriptor::basic(
                "page_press_main_button",
                "点击 Mini App 底部主操作按钮",
                json!({ "type": "object", "properties": {} }),
                false,
            ),
        ]
    }

    fn merged_offline_webmcp_catalog(
        app: &MiniAppRecord,
    ) -> (Vec<WebMcpToolDescriptor>, Vec<MiniAppResourceSpec>) {
        let declared_proto = crate::miniapp_famap::parse_record_manifest(app);
        let declared_hm = declared_proto
            .as_ref()
            .map(crate::miniapp_famap::proto_manifest_to_harness);
        let rt_tools_hm: Vec<fabushi_harness::miniapp::MiniAppToolSpec> =
            crate::miniapp_famap::parse_record_discovered_tools(app)
                .iter()
                .map(|t| crate::miniapp_famap::proto_tool_to_harness(&t.to_tool_spec()))
                .collect();
        let rt_res_hm: Vec<fabushi_harness::miniapp::MiniAppResourceSpec> =
            crate::miniapp_famap::parse_record_discovered_resources(app)
                .iter()
                .map(crate::miniapp_famap::proto_resource_to_harness)
                .collect();

        let merged = fabushi_harness::miniapp::merge_capabilities(
            declared_hm.as_ref(),
            &rt_tools_hm,
            &rt_res_hm,
        );
        let mut tools: Vec<WebMcpToolDescriptor> = merged
            .tools
            .iter()
            .map(|t| crate::miniapp_famap::harness_tool_to_proto(&t.spec).to_webmcp_descriptor())
            .collect();
        let mut seen: std::collections::HashSet<String> =
            tools.iter().map(|t| t.name.clone()).collect();
        for fallback in Self::headless_webmcp_catalog(app) {
            if seen.insert(fallback.name.clone()) {
                tools.push(fallback);
            }
        }
        let resources: Vec<MiniAppResourceSpec> = merged
            .resources
            .iter()
            .map(|r| crate::miniapp_famap::harness_resource_to_proto(&r.spec))
            .collect();
        (tools, resources)
    }

    fn execute_headless_webmcp_tool(
        &self,
        app: &MiniAppRecord,
        caller_uid: UserId,
        chat_id: i64,
        tool_name: &str,
        args: &Value,
    ) -> Result<Value, String> {
        let uid = caller_uid.0 as i64;
        let latest = self
            .db
            .get_latest_mini_app_state_for_bot_user(uid, app.bot_user_id)
            .ok()
            .flatten();
        let current_state: Value = latest
            .as_ref()
            .and_then(|s| serde_json::from_str(&s.state_json).ok())
            .unwrap_or_else(|| crate::routes::bots_miniapps::initial_state_for_app(app));

        if matches!(tool_name, "get_state" | "page_inspect") {
            return Ok(json!({ "success": true, "mode": "headless_db", "state": current_state, }));
        }

        let mapped_req = match tool_name {
            "page_click" => {
                let selector = args
                    .get("selector")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let text = args
                    .get("text")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let widget_id = args
                    .get("widget_id")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let schema: Option<MiniAppUiSchema> =
                    serde_json::from_str(&app.ui_schema_json).ok();
                let matches_main = selector.is_some_and(|s| {
                    matches!(
                        s.to_ascii_lowercase().as_str(),
                        "#main-btn" | ".main-btn" | "main_button" | "main-button"
                    )
                }) || text.is_some_and(|t| {
                    schema
                        .as_ref()
                        .and_then(|sc| sc.main_button.as_ref())
                        .is_some_and(|mb| {
                            !mb.text.trim().is_empty() && mb.text.trim().eq_ignore_ascii_case(t)
                        })
                });
                let matches_secondary = selector.is_some_and(|s| {
                    matches!(
                        s.to_ascii_lowercase().as_str(),
                        "#secondary-btn"
                            | ".secondary-btn"
                            | "secondary_button"
                            | "secondary-button"
                    )
                }) || text.is_some_and(|t| {
                    schema
                        .as_ref()
                        .and_then(|sc| sc.secondary_button.as_ref())
                        .is_some_and(|sb| {
                            !sb.text.trim().is_empty() && sb.text.trim().eq_ignore_ascii_case(t)
                        })
                });
                if matches_main {
                    MiniAppActionRequest {
                        action_type: "main_button_click".to_string(),
                        chat_id: Some(chat_id),
                        ..Default::default()
                    }
                } else if matches_secondary {
                    MiniAppActionRequest {
                        action_type: "secondary_button_click".to_string(),
                        chat_id: Some(chat_id),
                        ..Default::default()
                    }
                } else if let Some(wid) =
                    widget_id.or_else(|| selector.and_then(|s| s.strip_prefix('#')))
                {
                    MiniAppActionRequest {
                        action_type: "widget_event".to_string(),
                        widget_id: Some(wid.to_string()),
                        value: args
                            .get("value")
                            .cloned()
                            .or_else(|| text.map(|t| json!(t))),
                        chat_id: Some(chat_id),
                        ..Default::default()
                    }
                } else if let Some((wid, opt_val)) = text.and_then(|t| {
                    schema.as_ref().and_then(|sc| {
                        sc.widgets.iter().find_map(|w| {
                            w.options
                                .iter()
                                .find(|opt| opt.trim().eq_ignore_ascii_case(t))
                                .map(|opt| (w.id.clone(), opt.clone()))
                        })
                    })
                }) {
                    MiniAppActionRequest {
                        action_type: "widget_event".to_string(),
                        widget_id: Some(wid),
                        value: Some(json!(opt_val)),
                        chat_id: Some(chat_id),
                        ..Default::default()
                    }
                } else if selector.is_none() && text.is_none() {
                    return Err("page_click 需要提供 'selector' 或 'text' 参数".to_string());
                } else {
                    MiniAppActionRequest {
                        action_type: "page_click".to_string(),
                        widget_id: selector.or(text).map(str::to_string),
                        value: text.or(selector).map(|s| json!(s)),
                        chat_id: Some(chat_id),
                        ..Default::default()
                    }
                }
            }
            "page_fill" => MiniAppActionRequest {
                action_type: "widget_event".to_string(),
                widget_id: args
                    .get("widget_id")
                    .or_else(|| args.get("selector"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                value: args.get("value").cloned(),
                chat_id: Some(chat_id),
                ..Default::default()
            },
            "page_press_main_button" | "main_button_click" => MiniAppActionRequest {
                action_type: "main_button_click".to_string(),
                chat_id: Some(chat_id),
                ..Default::default()
            },
            "page_press_secondary_button" | "secondary_button_click" => MiniAppActionRequest {
                action_type: "secondary_button_click".to_string(),
                chat_id: Some(chat_id),
                ..Default::default()
            },
            other => MiniAppActionRequest {
                action_type: other.to_string(),
                widget_id: args
                    .get("widget_id")
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
                value: args.get("value").cloned(),
                data: args
                    .get("data")
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
                chat_id: Some(chat_id),
                ..Default::default()
            },
        };
        let (next_state, toast, _, _) =
            crate::routes::bots_miniapps::reduce_mini_app_action(app, current_state, &mapped_req);
        let state_str = serde_json::to_string(&next_state).unwrap_or_else(|_| "{}".to_string());
        if let Some(ref existing) = latest {
            let _ = self
                .db
                .update_mini_app_session_state(&existing.query_id, &state_str);
        } else {
            let qid = format!("ma_{}", Uuid::new_v4().simple());
            let _ = self.db.create_mini_app_session(
                &qid,
                uid,
                &app.app_id,
                app.bot_user_id,
                chat_id,
                "inline",
                "",
                "",
                Utc::now().timestamp(),
                &state_str,
            );
        }
        Ok(json!({ "success": true, "mode": "headless_db", "toast": toast, "state": next_state, }))
    }

    fn optional_string_arg<'a>(args: &'a Value, key: &str) -> Result<Option<&'a str>, String> {
        match args.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.as_str())),
            Some(_) => Err(format!("'{key}' must be a string")),
        }
    }

    fn optional_query_alias<'a>(args: &'a Value) -> Result<Option<&'a str>, String> {
        let primary = Self::optional_string_arg(args, "query")?;
        let fallback = Self::optional_string_arg(args, "q")?;
        Ok(primary
            .filter(|s| !s.trim().is_empty())
            .or_else(|| fallback.filter(|s| !s.trim().is_empty()))
            .or(primary)
            .or(fallback))
    }

    fn parse_string_vec(args: &Value, key: &str) -> Result<Option<Vec<String>>, String> {
        let Some(v) = args.get(key).filter(|v| !v.is_null()) else {
            return Ok(None);
        };
        let arr = v
            .as_array()
            .ok_or_else(|| format!("'{key}' must be an array of strings"))?;
        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            let s = item
                .as_str()
                .ok_or_else(|| format!("All items in '{key}' must be strings"))?
                .trim();
            if !s.is_empty() {
                out.push(s.to_string());
            }
        }
        Ok(Some(out))
    }

    fn parse_optional_creation_kind(args: &Value) -> Result<Option<CreationKind>, String> {
        let Some(val) = args.get("kind").filter(|v| !v.is_null()) else {
            return Ok(None);
        };
        let raw = val
            .as_str()
            .ok_or_else(|| "'kind' must be a string".to_string())?
            .trim();
        if raw.is_empty() || raw.eq_ignore_ascii_case("all") {
            return Ok(None);
        }
        if raw.eq_ignore_ascii_case("apps") {
            return Ok(Some(CreationKind::App));
        }
        CreationKind::parse(raw)
            .map(Some)
            .ok_or_else(|| format!("Invalid kind '{raw}'"))
    }

    fn map_creation_op_err(err: CreationOpError) -> String {
        match err {
            CreationOpError::NotFound => "Creation not found".to_string(),
            CreationOpError::Forbidden(msg) => format!("forbidden: {msg}"),
            CreationOpError::RevisionConflict { expected, current } => {
                format!("revision_conflict: expected revision {expected}, current is {current}")
            }
            CreationOpError::InvalidState { code, message } => format!("{code}: {message}"),
            CreationOpError::ValidationFailed(errors) => {
                format!("validation_failed: {}", errors.join("; "))
            }
            CreationOpError::BadRequest { code, message } => format!("{code}: {message}"),
            CreationOpError::Db(e) => format!("database_error: {e}"),
        }
    }

    fn creation_deep_link(creation_id: &str) -> String {
        AppleDeepLink::for_creation(AppleDeepLinkSection::Creations, creation_id).to_uri()
    }

    fn ensure_caller_media_access(
        &self,
        owner_uid: UserId,
        validated_url: &str,
        field_name: &str,
    ) -> Result<(), String> {
        let Some(media_id) = extract_server_media_id(validated_url) else {
            return Ok(());
        };
        let allowed = self
            .db
            .user_can_access_media(owner_uid, media_id)
            .map_err(|e| e.to_string())?;
        if !allowed {
            return Err(format!(
                "forbidden: caller cannot reference {field_name} media file"
            ));
        }
        Ok(())
    }

    fn optional_non_empty_string_any<'a>(
        args: &'a Value,
        keys: &[&str],
    ) -> Result<Option<&'a str>, String> {
        for key in keys {
            if let Some(s) = Self::optional_string_arg(args, key)?
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return Ok(Some(s));
            }
        }
        Ok(None)
    }

    fn parse_server_creation_cover(
        &self,
        args: &Value,
        kind: CreationKind,
        owner_uid: UserId,
    ) -> Result<CoverArtwork, String> {
        let mut cover = match args.get("cover").filter(|v| !v.is_null()) {
            Some(v) => serde_json::from_value::<CoverArtwork>(v.clone())
                .map_err(|e| format!("Invalid 'cover': {e}"))?,
            None => default_cover_for_kind(kind),
        };
        if let Some(raw_url) =
            Self::optional_non_empty_string_any(args, &["cover_image_url", "cover_url"])?
        {
            let validated = validate_goods_image_url(raw_url)
                .map_err(|e| format!("Invalid 'cover_image_url': {e}"))?;
            self.ensure_caller_media_access(owner_uid, &validated, "cover_image_url")?;
            if let Some(media_id) = extract_server_media_id(&validated) {
                if cover.media_file_id.is_none() {
                    cover.media_file_id = Some(media_id.to_string());
                }
            } else if cover.thumbnail_data_url.is_none() {
                cover.thumbnail_data_url = Some(validated);
            }
        }
        Ok(cover)
    }

    fn parse_server_lenient_lyrics(val: &Value) -> Vec<SyncedLyricLine> {
        if let Ok(lines) = serde_json::from_value::<Vec<SyncedLyricLine>>(val.clone()) {
            if !lines.is_empty() {
                return lines;
            }
        }
        if let Some(arr) = val.as_array() {
            let mut out = Vec::new();
            for (idx, item) in arr.iter().enumerate() {
                if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    out.push(SyncedLyricLine {
                        timestamp_ms: (idx as u32).saturating_mul(2500),
                        text: s.to_string(),
                    });
                } else if let Some(obj) = item.as_object() {
                    if let Some(text) = obj
                        .get("text")
                        .or_else(|| obj.get("line"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        let ts = obj
                            .get("timestamp_ms")
                            .and_then(Value::as_u64)
                            .and_then(|n| u32::try_from(n).ok())
                            .unwrap_or_else(|| (idx as u32).saturating_mul(2500));
                        out.push(SyncedLyricLine {
                            timestamp_ms: ts,
                            text: text.to_string(),
                        });
                    }
                }
            }
            return out;
        }
        if let Some(raw) = val.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            return raw
                .lines()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .enumerate()
                .map(|(idx, line)| SyncedLyricLine {
                    timestamp_ms: (idx as u32).saturating_mul(2500),
                    text: line.to_string(),
                })
                .collect();
        }
        Vec::new()
    }

    fn parse_server_lenient_instruments(val: &Value) -> Vec<InstrumentSpec> {
        if let Ok(specs) = serde_json::from_value::<Vec<InstrumentSpec>>(val.clone()) {
            if !specs.is_empty() {
                return specs;
            }
        }
        let Some(arr) = val.as_array() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for (idx, item) in arr.iter().enumerate() {
            if let Some(name) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                let waveform = SynthWaveform::parse(name).unwrap_or(match idx {
                    0 => SynthWaveform::Piano,
                    1 => SynthWaveform::Pad,
                    _ => SynthWaveform::Bass,
                });
                out.push(InstrumentSpec {
                    channel: (idx.min(15)) as u8,
                    name: name.to_string(),
                    waveform,
                    gain: if idx == 0 { 0.80 } else { 0.55 },
                    pan: 0.0,
                });
            } else if let Some(obj) = item.as_object() {
                let name = obj
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Instrument")
                    .to_string();
                let waveform = obj
                    .get("waveform")
                    .and_then(Value::as_str)
                    .and_then(SynthWaveform::parse)
                    .or_else(|| SynthWaveform::parse(&name))
                    .unwrap_or(SynthWaveform::Piano);
                let channel = obj
                    .get("channel")
                    .and_then(Value::as_u64)
                    .map(|c| c.min(15) as u8)
                    .unwrap_or((idx.min(15)) as u8);
                let gain = obj
                    .get("gain")
                    .and_then(Value::as_f64)
                    .map(|g| g as f32)
                    .filter(|g| g.is_finite() && *g >= 0.0)
                    .unwrap_or(0.8);
                let pan = obj
                    .get("pan")
                    .and_then(Value::as_f64)
                    .map(|p| p as f32)
                    .filter(|p| p.is_finite())
                    .map(|p| p.clamp(-1.0, 1.0))
                    .unwrap_or(0.0);
                out.push(InstrumentSpec {
                    channel,
                    name,
                    waveform,
                    gain,
                    pan,
                });
            }
        }
        out
    }

    fn parse_server_lenient_notes(val: &Value) -> Vec<NoteEvent> {
        if let Ok(notes) = serde_json::from_value::<Vec<NoteEvent>>(val.clone()) {
            if !notes.is_empty() {
                return notes
                    .into_iter()
                    .filter(|n| {
                        n.midi_note <= 127
                            && n.start_beat.is_finite()
                            && n.start_beat >= 0.0
                            && n.duration_beats.is_finite()
                            && n.duration_beats > 0.0
                    })
                    .collect();
            }
        }
        let Some(arr) = val.as_array() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for (idx, item) in arr.iter().enumerate() {
            let Some(obj) = item.as_object() else {
                continue;
            };
            let Some(midi_raw) = obj
                .get("midi_note")
                .or_else(|| obj.get("note"))
                .and_then(Value::as_u64)
                .filter(|&n| n <= 127)
            else {
                continue;
            };
            let start_beat = obj
                .get("start_beat")
                .and_then(Value::as_f64)
                .map(|b| b as f32)
                .filter(|b| b.is_finite() && *b >= 0.0)
                .unwrap_or(idx as f32 * 0.75);
            let duration_beats = obj
                .get("duration_beats")
                .and_then(Value::as_f64)
                .map(|b| b as f32)
                .filter(|b| b.is_finite() && *b > 0.0)
                .unwrap_or(0.65);
            let velocity = obj
                .get("velocity")
                .and_then(Value::as_u64)
                .map(|v| v.clamp(1, 127) as u8)
                .unwrap_or(96);
            let channel = obj
                .get("channel")
                .and_then(Value::as_u64)
                .map(|c| c.min(15) as u8)
                .unwrap_or(0);
            out.push(NoteEvent {
                midi_note: midi_raw as u8,
                start_beat,
                duration_beats,
                velocity,
                channel,
            });
        }
        out
    }

    fn parse_server_lenient_chords(val: &Value) -> Vec<ChordEvent> {
        if let Ok(chords) = serde_json::from_value::<Vec<ChordEvent>>(val.clone()) {
            if !chords.is_empty() {
                return chords
                    .into_iter()
                    .filter(|c| {
                        !c.symbol.trim().is_empty()
                            && c.start_beat.is_finite()
                            && c.start_beat >= 0.0
                            && c.duration_beats.is_finite()
                            && c.duration_beats > 0.0
                    })
                    .collect();
            }
        }
        let Some(arr) = val.as_array() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for (idx, item) in arr.iter().enumerate() {
            if let Some(sym) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                out.push(ChordEvent {
                    symbol: sym.to_string(),
                    start_beat: (idx * 2) as f32,
                    duration_beats: 2.0,
                    velocity: 70,
                    channel: Some(1),
                });
            } else if let Some(obj) = item.as_object() {
                let Some(sym) = obj
                    .get("symbol")
                    .or_else(|| obj.get("chord"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let start_beat = obj
                    .get("start_beat")
                    .and_then(Value::as_f64)
                    .map(|b| b as f32)
                    .filter(|b| b.is_finite() && *b >= 0.0)
                    .unwrap_or((idx * 2) as f32);
                let duration_beats = obj
                    .get("duration_beats")
                    .and_then(Value::as_f64)
                    .map(|b| b as f32)
                    .filter(|b| b.is_finite() && *b > 0.0)
                    .unwrap_or(2.0);
                let velocity = obj
                    .get("velocity")
                    .and_then(Value::as_u64)
                    .map(|v| v.clamp(1, 127) as u8)
                    .unwrap_or(68);
                let channel = obj
                    .get("channel")
                    .and_then(Value::as_u64)
                    .map(|c| c.min(15) as u8)
                    .or(Some(1));
                out.push(ChordEvent {
                    symbol: sym.to_string(),
                    start_beat,
                    duration_beats,
                    velocity,
                    channel,
                });
            }
        }
        out
    }

    fn exec_create_book(
        &self,
        args: &Value,
        caller: &PlatformImCaller,
        now_ms: i64,
    ) -> Result<Value, String> {
        let owner_uid = Self::require_authenticated_owner(caller)?;
        let title = Self::optional_string_arg(args, "title")?
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "'title' is required".to_string())?;
        let subtitle = Self::optional_string_arg(args, "subtitle")?
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        let summary = ensure_bot_summary(
            title,
            Self::optional_string_arg(args, "summary")?,
            CreationKind::Book,
        );
        let author =
            Self::optional_non_empty_string_any(args, &["author", "author_display_name"])?
                .map(ToString::to_string)
                .unwrap_or_else(|| resolve_owner_display_name(&self.db, owner_uid));
        let language = Self::optional_string_arg(args, "language")?
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| detect_language(&format!("{title} {summary}")));
        let mut genres = Self::parse_string_vec(args, "genres")?
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| vec!["Fiction".into(), "Originals".into()]);
        genres.truncate(MAX_CREATION_GENRES);
        let mut tags = Self::parse_string_vec(args, "tags")?
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| vec!["bot-created".into(), "book".into()]);
        tags.truncate(MAX_CREATION_TAGS);
        let cover = self.parse_server_creation_cover(args, CreationKind::Book, owner_uid)?;
        let chapters = parse_book_chapters_or_default(
            args.get("chapters"),
            title,
            &summary,
            &author,
            &language,
        )?;
        let (word_count, estimated_read_mins) = compute_book_word_count(&chapters);
        let series_name = Self::optional_string_arg(args, "series_name")?
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let series_index = match args.get("series_index").filter(|v| !v.is_null()) {
            Some(v) => {
                let n = v
                    .as_i64()
                    .filter(|&n| n >= 1)
                    .and_then(|n| u32::try_from(n).ok())
                    .ok_or_else(|| {
                        "'series_index' must be a positive 32-bit integer".to_string()
                    })?;
                Some(n)
            }
            None => None,
        };
        let blurb = Self::optional_string_arg(args, "blurb")?
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| summary.clone());

        let book_payload = BookPayload {
            author: author.clone(),
            series_name,
            series_index,
            blurb,
            estimated_read_mins,
            word_count,
            chapters,
        };
        let req = CreateCreationRequest {
            kind: CreationKind::Book,
            title: title.to_string(),
            subtitle,
            summary,
            author_display_name: author,
            language,
            genres,
            tags,
            cover,
            age_rating: "4+".into(),
            visibility: CreationVisibility::Private,
            creator_bot_user_id: caller.bot_id,
            creator_chat_id: caller.chat_id,
            payload: CreationPayload::Book(book_payload),
        };
        let dto = self
            .db
            .create_user_creation(owner_uid, &req, now_ms)
            .map_err(Self::map_creation_op_err)?;
        self.emit_creation_changed(&dto);
        let deep_link = Self::creation_deep_link(&dto.creation_id);
        Ok(json!({
            "success": true,
            "creation_id": dto.creation_id,
            "kind": dto.kind.as_str(),
            "title": dto.title,
            "review_status": dto.review_status.as_str(),
            "visibility": dto.visibility.as_str(),
            "cloud_revision": dto.cloud_revision,
            "version": dto.version,
            "deep_link": deep_link,
            "creation": dto,
        }))
    }

    async fn exec_create_music(
        &self,
        args: &Value,
        caller: &PlatformImCaller,
        now_ms: i64,
    ) -> Result<Value, String> {
        let owner_uid = Self::require_authenticated_owner(caller)?;
        let title = Self::optional_string_arg(args, "title")?
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "'title' is required".to_string())?;
        let subtitle = Self::optional_string_arg(args, "subtitle")?
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        let summary = ensure_bot_summary(
            title,
            Self::optional_string_arg(args, "summary")?,
            CreationKind::Music,
        );
        let artist = Self::optional_non_empty_string_any(
            args,
            &["artist", "author_display_name", "author"],
        )?
        .map(ToString::to_string)
        .unwrap_or_else(|| resolve_owner_display_name(&self.db, owner_uid));
        let language = Self::optional_string_arg(args, "language")?
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| detect_language(&format!("{title} {summary}")));
        let bpm = match args.get("bpm").filter(|v| !v.is_null()) {
            Some(v) => {
                let n = v
                    .as_i64()
                    .ok_or_else(|| "'bpm' must be an integer between 30 and 300".to_string())?;
                if !(30..=300).contains(&n) {
                    return Err("'bpm' must be between 30 and 300".to_string());
                }
                n as u16
            }
            None => 108,
        };
        let musical_key = Self::optional_non_empty_string_any(args, &["musical_key", "key"])?;
        let primary_genre = Self::optional_non_empty_string_any(args, &["primary_genre", "genre"])?;
        let album_title_opt = Self::optional_non_empty_string_any(args, &["album_title", "album"])?;
        let time_signature_opt = Self::optional_string_arg(args, "time_signature")?
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let release_year_opt = args
            .get("release_year")
            .or_else(|| args.get("year"))
            .filter(|v| !v.is_null())
            .and_then(|v| {
                v.as_i64()
                    .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
            })
            .and_then(|y| u16::try_from(y.clamp(1900, 2100)).ok());
        let default_release_year = release_year_opt.unwrap_or_else(|| {
            Utc::now()
                .format("%Y")
                .to_string()
                .parse::<u16>()
                .unwrap_or(2026)
        });
        let top_level_lyrics = args
            .get("lyrics")
            .filter(|v| !v.is_null())
            .map(Self::parse_server_lenient_lyrics)
            .unwrap_or_default();

        let mut music_payload =
            if let Some(tracks_val) = args.get("tracks").filter(|v| !v.is_null()) {
                let arr = tracks_val
                    .as_array()
                    .ok_or_else(|| "Invalid 'tracks': must be an array".to_string())?;
                let mut tracks: Vec<MusicTrack> = Vec::with_capacity(arr.len());
                let mut resolved_album_key = musical_key.map(ToString::to_string);

                for (idx, item) in arr.iter().enumerate() {
                    let obj = item
                        .as_object()
                        .ok_or_else(|| format!("Invalid 'tracks[{idx}]': must be an object"))?;
                    let track_id = obj
                        .get("track_id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string)
                        .unwrap_or_else(|| format!("trk_{}", idx + 1));
                    let track_number = obj
                        .get("track_number")
                        .and_then(Value::as_u64)
                        .filter(|&n| n >= 1)
                        .and_then(|n| u32::try_from(n).ok())
                        .unwrap_or((idx + 1) as u32);
                    let track_title = obj
                        .get("title")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string)
                        .unwrap_or_else(|| {
                            if arr.len() == 1 {
                                title.to_string()
                            } else {
                                format!("{title} — Track {}", idx + 1)
                            }
                        });
                    let track_bpm = obj
                        .get("bpm")
                        .and_then(Value::as_i64)
                        .map(|n| n.clamp(30, 300) as u16)
                        .unwrap_or(bpm);
                    let track_key_opt = obj
                        .get("musical_key")
                        .or_else(|| obj.get("key"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .or(musical_key);
                    let mut duration_secs = obj
                        .get("duration_secs")
                        .and_then(Value::as_u64)
                        .and_then(|n| u32::try_from(n).ok())
                        .unwrap_or(0);
                    let mut instruments = obj
                        .get("instruments")
                        .filter(|v| !v.is_null())
                        .map(Self::parse_server_lenient_instruments)
                        .unwrap_or_default();
                    let mut melody_notes = obj
                        .get("melody_notes")
                        .filter(|v| !v.is_null())
                        .map(Self::parse_server_lenient_notes)
                        .unwrap_or_default();
                    let mut chord_progression = obj
                        .get("chord_progression")
                        .filter(|v| !v.is_null())
                        .map(Self::parse_server_lenient_chords)
                        .unwrap_or_default();
                    let mut lyrics = obj
                        .get("lyrics")
                        .filter(|v| !v.is_null())
                        .map(Self::parse_server_lenient_lyrics)
                        .unwrap_or_default();
                    if lyrics.is_empty() && idx == 0 && !top_level_lyrics.is_empty() {
                        lyrics = top_level_lyrics.clone();
                    }
                    let audio_media_file_id = obj
                        .get("audio_media_file_id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string);
                    let waveform_5bit: Vec<u8> = obj
                        .get("waveform_5bit")
                        .and_then(Value::as_array)
                        .map(|wf| {
                            wf.iter()
                                .filter_map(|v| v.as_u64().and_then(|n| u8::try_from(n).ok()))
                                .collect()
                        })
                        .unwrap_or_default();

                    let mut resolved_track_key = track_key_opt.unwrap_or("C major").to_string();
                    if melody_notes.is_empty() && chord_progression.is_empty() {
                        let fallback = build_default_music_payload(
                            &track_title,
                            &summary,
                            &artist,
                            track_bpm,
                            track_key_opt,
                            primary_genre,
                            &language,
                            (owner_uid.0 ^ (now_ms as u64))
                                .wrapping_add((idx as u64 + 1).wrapping_mul(97)),
                        );
                        if let Some(gen_track) = fallback.tracks.into_iter().next() {
                            if instruments.is_empty() {
                                instruments = gen_track.instruments;
                            }
                            melody_notes = gen_track.melody_notes;
                            chord_progression = gen_track.chord_progression;
                            if lyrics.is_empty() {
                                lyrics = gen_track.lyrics;
                            }
                            if duration_secs < 3 {
                                duration_secs = gen_track.duration_secs;
                            }
                            resolved_track_key = gen_track.musical_key;
                        }
                    } else {
                        if instruments.is_empty() {
                            let fallback = build_default_music_payload(
                                &track_title,
                                &summary,
                                &artist,
                                track_bpm,
                                track_key_opt,
                                primary_genre,
                                &language,
                                (owner_uid.0 ^ (now_ms as u64)).wrapping_add(idx as u64 + 1),
                            );
                            if let Some(gen_track) = fallback.tracks.into_iter().next() {
                                instruments = gen_track.instruments;
                            }
                        }
                        if duration_secs < 3 {
                            duration_secs = ((9.5_f32 * 60.0 / f32::from(track_bpm.clamp(30, 300)))
                                .ceil() as u32)
                                .max(4);
                        }
                    }

                    if resolved_album_key.is_none() {
                        resolved_album_key = Some(resolved_track_key.clone());
                    }

                    tracks.push(MusicTrack {
                        track_id,
                        track_number,
                        title: track_title,
                        duration_secs,
                        bpm: track_bpm,
                        musical_key: resolved_track_key,
                        instruments,
                        melody_notes,
                        chord_progression,
                        lyrics,
                        audio_media_file_id,
                        waveform_5bit,
                    });
                }

                if tracks.is_empty() {
                    let mut built = build_default_music_payload(
                        title,
                        &summary,
                        &artist,
                        bpm,
                        musical_key,
                        primary_genre,
                        &language,
                        (owner_uid.0 ^ (now_ms as u64)).wrapping_add(31),
                    );
                    if let Some(album) = album_title_opt {
                        built.album_title = album.to_string();
                    }
                    built.release_year = default_release_year;
                    if let Some(ts) = time_signature_opt {
                        built.time_signature = ts.to_string();
                    }
                    if let Some(moods) = Self::parse_string_vec(args, "mood_tags")? {
                        if !moods.is_empty() {
                            built.mood_tags = moods;
                        }
                    }
                    if !top_level_lyrics.is_empty() {
                        if let Some(first) = built.tracks.first_mut() {
                            first.lyrics = top_level_lyrics;
                        }
                    }
                    built
                } else {
                    let total_duration_secs: u32 = tracks
                        .iter()
                        .fold(0u32, |acc, t| acc.saturating_add(t.duration_secs));
                    MusicPayload {
                        artist: artist.clone(),
                        album_title: album_title_opt.unwrap_or(title).to_string(),
                        release_year: default_release_year,
                        primary_genre: primary_genre.unwrap_or("Electronic").to_string(),
                        mood_tags: Self::parse_string_vec(args, "mood_tags")?
                            .filter(|v| !v.is_empty())
                            .unwrap_or_else(|| vec!["Atmospheric".into(), "Original".into()]),
                        bpm,
                        musical_key: resolved_album_key.unwrap_or_else(|| "C major".to_string()),
                        time_signature: time_signature_opt.unwrap_or("4/4").to_string(),
                        total_duration_secs,
                        tracks,
                    }
                }
            } else {
                let mut built = build_default_music_payload(
                    title,
                    &summary,
                    &artist,
                    bpm,
                    musical_key,
                    primary_genre,
                    &language,
                    (owner_uid.0 ^ (now_ms as u64)).wrapping_add(31),
                );
                if let Some(album) = album_title_opt {
                    built.album_title = album.to_string();
                }
                built.release_year = default_release_year;
                if let Some(ts) = time_signature_opt {
                    built.time_signature = ts.to_string();
                }
                if let Some(moods) = Self::parse_string_vec(args, "mood_tags")? {
                    if !moods.is_empty() {
                        built.mood_tags = moods;
                    }
                }
                if !top_level_lyrics.is_empty() {
                    if let Some(first) = built.tracks.first_mut() {
                        first.lyrics = top_level_lyrics;
                    }
                }
                built
            };

        let synthesize_audio = match args.get("synthesize_audio").filter(|v| !v.is_null()) {
            Some(v) => v
                .as_bool()
                .ok_or_else(|| "'synthesize_audio' must be a boolean".to_string())?,
            None => true,
        };
        let cas_opt = self.resolve_cas();
        let audio_media_file_ids = if synthesize_audio {
            synthesize_and_store_music_tracks(
                &self.db,
                cas_opt.as_deref(),
                owner_uid,
                &mut music_payload,
                now_ms,
            )
            .await
        } else {
            Vec::new()
        };

        let mut genres = Self::parse_string_vec(args, "genres")?
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| vec![music_payload.primary_genre.clone(), "Originals".into()]);
        genres.truncate(MAX_CREATION_GENRES);
        let mut tags = Self::parse_string_vec(args, "tags")?
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| vec!["bot-created".into(), "music".into()]);
        tags.truncate(MAX_CREATION_TAGS);
        let cover = self.parse_server_creation_cover(args, CreationKind::Music, owner_uid)?;

        let req = CreateCreationRequest {
            kind: CreationKind::Music,
            title: title.to_string(),
            subtitle,
            summary,
            author_display_name: artist,
            language,
            genres,
            tags,
            cover,
            age_rating: "4+".into(),
            visibility: CreationVisibility::Private,
            creator_bot_user_id: caller.bot_id,
            creator_chat_id: caller.chat_id,
            payload: CreationPayload::Music(music_payload),
        };
        let dto = self
            .db
            .create_user_creation(owner_uid, &req, now_ms)
            .map_err(Self::map_creation_op_err)?;
        self.emit_creation_changed(&dto);
        let deep_link = Self::creation_deep_link(&dto.creation_id);
        Ok(json!({
            "success": true,
            "creation_id": dto.creation_id,
            "kind": dto.kind.as_str(),
            "title": dto.title,
            "review_status": dto.review_status.as_str(),
            "visibility": dto.visibility.as_str(),
            "cloud_revision": dto.cloud_revision,
            "version": dto.version,
            "audio_media_file_ids": audio_media_file_ids,
            "deep_link": deep_link,
            "creation": dto,
        }))
    }

    fn exec_create_game(
        &self,
        args: &Value,
        caller: &PlatformImCaller,
        now_ms: i64,
    ) -> Result<Value, String> {
        let owner_uid = Self::require_authenticated_owner(caller)?;
        let title = Self::optional_string_arg(args, "title")?
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "'title' is required".to_string())?;
        let subtitle = Self::optional_string_arg(args, "subtitle")?
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        let summary = match Self::optional_string_arg(args, "summary")? {
            Some(s) => s.trim().to_string(),
            None => ensure_bot_summary(title, None, CreationKind::Game),
        };
        let developer = Self::optional_string_arg(args, "developer")?
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| resolve_owner_display_name(&self.db, owner_uid));
        let language = Self::optional_string_arg(args, "language")?
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| detect_language(&format!("{title} {summary}")));

        let explicit_category = match args.get("category").filter(|v| !v.is_null()) {
            Some(v) => {
                let raw = v
                    .as_str()
                    .ok_or_else(|| "'category' must be a string".to_string())?
                    .trim();
                if raw.is_empty() {
                    None
                } else {
                    Some(
                        GameCategory::parse(raw)
                            .ok_or_else(|| format!("Invalid game category '{raw}'"))?,
                    )
                }
            }
            None => None,
        };
        let explicit_engine = match args.get("engine_kind").filter(|v| !v.is_null()) {
            Some(v) => {
                let raw = v
                    .as_str()
                    .ok_or_else(|| "'engine_kind' must be a string".to_string())?
                    .trim();
                if raw.is_empty() {
                    None
                } else {
                    Some(
                        GameEngineKind::parse(raw)
                            .ok_or_else(|| format!("Invalid game engine_kind '{raw}'"))?,
                    )
                }
            }
            None => None,
        };

        let mut game_payload: GamePayload =
            if let Some(spec_val) = args.get("spec").filter(|v| !v.is_null()) {
                let spec: GameSpec = serde_json::from_value(spec_val.clone())
                    .map_err(|e| format!("Invalid 'spec': {e}"))?;
                let spec_engine = spec.engine_kind();
                if let Some(exp) = explicit_engine {
                    if exp != spec_engine {
                        return Err(format!(
                            "engine_kind '{}' does not match spec type '{}'",
                            exp.as_str(),
                            spec_engine.as_str()
                        ));
                    }
                }
                let category =
                    explicit_category.unwrap_or_else(|| default_category_for_engine(spec_engine));
                let mut base = build_default_game_payload(
                    title,
                    &summary,
                    &developer,
                    category,
                    spec_engine,
                    &language,
                );
                base.engine_kind = spec_engine;
                base.spec = spec;
                base
            } else {
                let engine_kind = explicit_engine
                    .or_else(|| explicit_category.map(default_engine_for_category))
                    .unwrap_or(GameEngineKind::GridPuzzle);
                let category =
                    explicit_category.unwrap_or_else(|| default_category_for_engine(engine_kind));
                build_default_game_payload(
                    title,
                    &summary,
                    &developer,
                    category,
                    engine_kind,
                    &language,
                )
            };

        if let Some(hint) = Self::optional_string_arg(args, "controls_hint")? {
            game_payload.controls_hint = hint.trim().to_string();
        }
        if let Some(rules) = Self::optional_string_arg(args, "rules_markdown")? {
            game_payload.rules_markdown = rules.trim().to_string();
        }
        if let Some(v) = args.get("supports_leaderboard").filter(|v| !v.is_null()) {
            game_payload.supports_leaderboard = v
                .as_bool()
                .ok_or_else(|| "'supports_leaderboard' must be a boolean".to_string())?;
        }
        if let Some(v) = args.get("estimated_session_mins").filter(|v| !v.is_null()) {
            let mins = v
                .as_i64()
                .filter(|&n| n >= 1)
                .and_then(|n| u32::try_from(n).ok())
                .ok_or_else(|| {
                    "'estimated_session_mins' must be a positive 32-bit integer".to_string()
                })?;
            game_payload.estimated_session_mins = mins;
        }
        if let Some(ach_val) = args.get("achievements").filter(|v| !v.is_null()) {
            let achs: Vec<GameAchievementDef> = serde_json::from_value(ach_val.clone())
                .map_err(|e| format!("Invalid 'achievements': {e}"))?;
            game_payload.achievements = achs;
        }

        let genres = Self::parse_string_vec(args, "genres")?
            .unwrap_or_else(|| vec![game_payload.category.as_str().to_string(), "Arcade".into()]);
        let tags = Self::parse_string_vec(args, "tags")?
            .unwrap_or_else(|| vec!["bot-created".into(), "game".into()]);
        let cover = match args.get("cover").filter(|v| !v.is_null()) {
            Some(v) => serde_json::from_value::<CoverArtwork>(v.clone())
                .map_err(|e| format!("Invalid 'cover': {e}"))?,
            None => default_cover_for_kind(CreationKind::Game),
        };

        let req = CreateCreationRequest {
            kind: CreationKind::Game,
            title: title.to_string(),
            subtitle,
            summary,
            author_display_name: developer,
            language,
            genres,
            tags,
            cover,
            age_rating: "4+".into(),
            visibility: CreationVisibility::Private,
            creator_bot_user_id: caller.bot_id,
            creator_chat_id: caller.chat_id,
            payload: CreationPayload::Game(game_payload),
        };
        let dto = self
            .db
            .create_user_creation(owner_uid, &req, now_ms)
            .map_err(Self::map_creation_op_err)?;
        self.emit_creation_changed(&dto);
        let deep_link = Self::creation_deep_link(&dto.creation_id);
        Ok(json!({
            "success": true,
            "creation_id": dto.creation_id,
            "kind": dto.kind.as_str(),
            "title": dto.title,
            "review_status": dto.review_status.as_str(),
            "visibility": dto.visibility.as_str(),
            "cloud_revision": dto.cloud_revision,
            "version": dto.version,
            "deep_link": deep_link,
            "creation": dto,
        }))
    }

    fn exec_update_my_creation(
        &self,
        args: &Value,
        caller: &PlatformImCaller,
        now_ms: i64,
    ) -> Result<Value, String> {
        let owner_uid = Self::require_authenticated_owner(caller)?;
        let creation_id = Self::optional_string_arg(args, "creation_id")?
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "'creation_id' is required".to_string())?;
        let cover = match args.get("cover").filter(|v| !v.is_null()) {
            Some(v) => Some(
                serde_json::from_value::<CoverArtwork>(v.clone())
                    .map_err(|e| format!("Invalid 'cover': {e}"))?,
            ),
            None => None,
        };
        let visibility = match args.get("visibility").filter(|v| !v.is_null()) {
            Some(v) => {
                let raw = v
                    .as_str()
                    .ok_or_else(|| "'visibility' must be a string".to_string())?
                    .trim();
                if raw.is_empty() {
                    None
                } else {
                    Some(
                        CreationVisibility::parse(raw)
                            .ok_or_else(|| format!("Invalid visibility '{raw}'"))?,
                    )
                }
            }
            None => None,
        };
        let payload = match args.get("payload").filter(|v| !v.is_null()) {
            Some(v) => Some(
                serde_json::from_value::<CreationPayload>(v.clone())
                    .map_err(|e| format!("Invalid 'payload': {e}"))?,
            ),
            None => None,
        };
        let expected_revision = match args.get("expected_revision").filter(|v| !v.is_null()) {
            Some(v) => Some(v.as_i64().filter(|&n| n >= 0).ok_or_else(|| {
                "'expected_revision' must be a non-negative 64-bit integer".to_string()
            })?),
            None => None,
        };
        let req = UpdateCreationRequest {
            expected_revision,
            title: Self::optional_string_arg(args, "title")?.map(|s| s.trim().to_string()),
            subtitle: Self::optional_string_arg(args, "subtitle")?.map(|s| s.trim().to_string()),
            summary: Self::optional_string_arg(args, "summary")?.map(|s| s.trim().to_string()),
            author_display_name: Self::optional_string_arg(args, "author_display_name")?
                .map(|s| s.trim().to_string()),
            language: Self::optional_string_arg(args, "language")?.map(|s| s.trim().to_string()),
            genres: Self::parse_string_vec(args, "genres")?,
            tags: Self::parse_string_vec(args, "tags")?,
            cover,
            age_rating: Self::optional_string_arg(args, "age_rating")?
                .map(|s| s.trim().to_string()),
            visibility,
            payload,
        };
        let dto = self
            .db
            .update_user_creation(creation_id, owner_uid, &req, now_ms)
            .map_err(Self::map_creation_op_err)?;
        self.emit_creation_changed(&dto);
        let deep_link = Self::creation_deep_link(&dto.creation_id);
        Ok(json!({
            "success": true,
            "creation_id": dto.creation_id,
            "cloud_revision": dto.cloud_revision,
            "version": dto.version,
            "review_status": dto.review_status.as_str(),
            "deep_link": deep_link,
            "creation": dto,
        }))
    }

    fn exec_list_my_creations(
        &self,
        args: &Value,
        caller: &PlatformImCaller,
    ) -> Result<Value, String> {
        let owner_uid = Self::require_authenticated_owner(caller)?;
        let kind_opt = Self::parse_optional_creation_kind(args)?;
        let status_opt = match args.get("status").filter(|v| !v.is_null()) {
            Some(v) => {
                let raw = v
                    .as_str()
                    .ok_or_else(|| "'status' must be a string".to_string())?
                    .trim();
                if raw.is_empty() || raw.eq_ignore_ascii_case("all") {
                    None
                } else {
                    Some(
                        CreationReviewStatus::parse(raw)
                            .ok_or_else(|| format!("Invalid status '{raw}'"))?,
                    )
                }
            }
            None => None,
        };
        let query_opt = Self::optional_query_alias(args)?
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let resp = self
            .db
            .list_my_creations(owner_uid, kind_opt, status_opt, query_opt)
            .map_err(|e| e.to_string())?;
        let items_with_links: Vec<Value> = resp
            .items
            .iter()
            .map(|dto| {
                let mut val = serde_json::to_value(dto).unwrap_or_else(|_| json!({}));
                if let Some(obj) = val.as_object_mut() {
                    obj.insert(
                        "deep_link".to_string(),
                        json!(Self::creation_deep_link(&dto.creation_id)),
                    );
                }
                val
            })
            .collect();
        Ok(json!({
            "success": true,
            "count": items_with_links.len(),
            "latest_revision": resp.latest_revision,
            "items": items_with_links,
        }))
    }

    async fn exec_submit_creation_for_review(
        &self,
        args: &Value,
        caller: &PlatformImCaller,
        now_ms: i64,
    ) -> Result<Value, String> {
        let owner_uid = Self::require_authenticated_owner(caller)?;
        let creation_id = Self::optional_string_arg(args, "creation_id")?
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "'creation_id' is required".to_string())?;
        let visibility = match args.get("visibility").filter(|v| !v.is_null()) {
            Some(v) => {
                let raw = v
                    .as_str()
                    .ok_or_else(|| "'visibility' must be a string".to_string())?
                    .trim();
                if raw.is_empty() {
                    Some(CreationVisibility::Public)
                } else {
                    Some(
                        CreationVisibility::parse(raw)
                            .ok_or_else(|| format!("Invalid visibility '{raw}'"))?,
                    )
                }
            }
            None => Some(CreationVisibility::Public),
        };
        let notes = Self::optional_string_arg(args, "notes")?
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let req = SubmitReviewRequest { visibility, notes };

        let (candidate, target_vis) = match self
            .db
            .validate_creation_submission_candidate(creation_id, owner_uid, &req)
        {
            Ok(pair) => pair,
            Err(CreationOpError::ValidationFailed(errors)) => {
                return Ok(json!({
                    "success": false,
                    "submitted": false,
                    "creation_id": creation_id,
                    "error": "validation_failed",
                    "message": "Creation failed review validation",
                    "validation_errors": errors,
                }));
            }
            Err(other) => return Err(Self::map_creation_op_err(other)),
        };

        let content_vis = if target_vis == CreationVisibility::Private {
            gpui_telegram_proto::ContentVisibility::Private
        } else {
            gpui_telegram_proto::ContentVisibility::Public
        };
        let submission = crate::routes::creations::build_creation_moderation_submission(
            &candidate,
            content_vis,
        );

        let verdict = if content_vis.is_private() {
            gpui_telegram_proto::ModerationVerdictDto {
                rubric_version: fabushi_harness::moderation::MODERATION_RUBRIC_VERSION.to_string(),
                domain: submission.domain,
                reviewer_name: "private_exempt".to_string(),
                model_id: "private_exempt".to_string(),
                content_sha256: fabushi_harness::moderation::compute_submission_content_sha256(
                    &submission,
                ),
                outcome: gpui_telegram_proto::ModerationOutcomeStatus::PrivateExempt,
                overall_score: 100,
                confidence: 1.0,
                violations: Vec::new(),
                dimension_scores: Vec::new(),
                summary_zh: "仅自己可见作品免审核，已私密保存。".to_string(),
                summary_en: "Private creation saved without public AI moderation.".to_string(),
                remediation_hints: Vec::new(),
                reviewed_at_ms: now_ms,
            }
        } else {
            let Some(state) = self.state_weak.get().and_then(Weak::upgrade) else {
                return Err(
                    "Moderation service unavailable: server AppState not initialized".to_string(),
                );
            };
            match crate::routes::moderation::moderate_public_content(&state, owner_uid, &submission)
                .await
            {
                Ok(o) => o.verdict().clone(),
                Err(resp) => {
                    let status = resp.status();
                    let bytes = axum::body::to_bytes(resp.into_body(), 16 * 1024)
                        .await
                        .unwrap_or_default();
                    let msg = serde_json::from_slice::<Value>(&bytes)
                        .ok()
                        .and_then(|v| {
                            v.get("message")
                                .or_else(|| v.get("summary_zh"))
                                .and_then(|m| m.as_str())
                                .map(str::to_string)
                        })
                        .unwrap_or_else(|| {
                            format!(
                                "Official AI moderation rejected submission (HTTP {})",
                                status.as_u16()
                            )
                        });
                    return Err(msg);
                }
            }
        };

        match self.db.publish_creation_with_ai_verdict(
            creation_id,
            owner_uid,
            target_vis,
            req.notes.as_deref(),
            &verdict,
            now_ms,
        ) {
            Ok(res) => {
                if res.creation.review_status
                    == gpui_telegram_proto::creations::CreationReviewStatus::Published
                    && res.creation.visibility != CreationVisibility::Private
                {
                    if let Some(state) = self.state_weak.get().and_then(Weak::upgrade) {
                        let _ = crate::atproto_bridge::creations_bridge::on_creation_approved(
                            &state,
                            &res.creation,
                        )
                        .await;
                    }
                }
                self.emit_creation_changed(&res.creation);
                let deep_link = Self::creation_deep_link(&res.creation.creation_id);
                Ok(json!({
                    "success": true,
                    "submitted": true,
                    "creation_id": res.creation.creation_id,
                    "review_status": res.creation.review_status.as_str(),
                    "visibility": res.creation.visibility.as_str(),
                    "cloud_revision": res.creation.cloud_revision,
                    "validation_errors": [],
                    "deep_link": deep_link,
                    "moderation_verdict": verdict,
                    "creation": res.creation,
                }))
            }
            Err(CreationOpError::ValidationFailed(errors)) => Ok(json!({
                "success": false,
                "submitted": false,
                "creation_id": creation_id,
                "error": "validation_failed",
                "message": "Creation failed review validation",
                "validation_errors": errors,
            })),
            Err(other) => Err(Self::map_creation_op_err(other)),
        }
    }

    fn exec_search_public_catalog(&self, args: &Value) -> Result<Value, String> {
        let kind_opt = Self::parse_optional_creation_kind(args)?;
        let query_opt = Self::optional_query_alias(args)?;
        let genre_opt = Self::optional_string_arg(args, "genre")?
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let sort = match args.get("sort").filter(|v| !v.is_null()) {
            Some(v) => {
                let raw = v
                    .as_str()
                    .ok_or_else(|| "'sort' must be a string".to_string())?
                    .trim();
                if raw.is_empty() {
                    CatalogSortMode::Featured
                } else {
                    CatalogSortMode::parse(raw).ok_or_else(|| format!("Invalid sort '{raw}'"))?
                }
            }
            None => CatalogSortMode::Featured,
        };
        let limit = match args.get("limit").filter(|v| !v.is_null()) {
            Some(v) => {
                let n = v
                    .as_i64()
                    .filter(|&n| (1..=100).contains(&n))
                    .ok_or_else(|| "'limit' must be an integer between 1 and 100".to_string())?;
                n as usize
            }
            None => 20,
        };
        let offset = match args.get("offset").filter(|v| !v.is_null()) {
            Some(v) => v
                .as_i64()
                .filter(|&n| n >= 0)
                .and_then(|n| usize::try_from(n).ok())
                .ok_or_else(|| "'offset' must be a non-negative 64-bit integer".to_string())?,
            None => 0,
        };

        // Layer 4 Zero-Leak Guarantee: EXCLUSIVELY query PublicCatalogSearchService.
        let catalog = PublicCatalogSearchService::new(Arc::clone(&self.db));
        let resp = catalog
            .search_catalog(kind_opt, query_opt, genre_opt, sort, limit, offset)
            .map_err(|e| e.to_string())?;
        Ok(
            json!({ "success": true, "total": resp.total, "count": resp.items.len(), "items": resp.items, }),
        )
    }

    fn exec_recommend_public_creations(&self, args: &Value) -> Result<Value, String> {
        let kind_opt = Self::parse_optional_creation_kind(args)?;
        let query_opt = Self::optional_query_alias(args)?;
        let genre_opt = Self::optional_string_arg(args, "genre")?
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let limit = match args.get("limit").filter(|v| !v.is_null()) {
            Some(v) => {
                let n = v
                    .as_i64()
                    .filter(|&n| (1..=50).contains(&n))
                    .ok_or_else(|| "'limit' must be an integer between 1 and 50".to_string())?;
                n as usize
            }
            None => 10,
        };

        // Layer 4 Zero-Leak Guarantee: EXCLUSIVELY query PublicCatalogSearchService.
        let catalog = PublicCatalogSearchService::new(Arc::clone(&self.db));
        let mut resp = catalog
            .recommend(query_opt, kind_opt, genre_opt, limit)
            .map_err(|e| e.to_string())?;
        for item in &mut resp.items {
            item.reason = sanitize_recommendation_reason(&item.reason);
        }
        Ok(json!({ "success": true, "count": resp.items.len(), "items": resp.items, }))
    }

    fn map_shop_db_err(err: TelegramError) -> String {
        match err {
            TelegramError::NotFound(msg) => format!("not_found: {msg}"),
            TelegramError::PermissionDenied(msg) => format!("forbidden: {msg}"),
            other => other.to_string(),
        }
    }

    /// Resolves host-verified seller attribution for Fabushi Shop goods strictly from
    /// `owner_uid` and server DB bot ownership (never trusting untrusted LLM arguments).
    fn resolve_verified_shop_seller(
        &self,
        caller: &PlatformImCaller,
        owner_uid: UserId,
    ) -> (String, String, Option<String>, String, Option<String>) {
        let owner_i64 = owner_uid.0 as i64;
        let candidate_bot_id = caller.bot_id.filter(|&b| b > 0).or_else(|| {
            let aid = caller.bound_agent_id.as_deref()?.trim();
            if aid.is_empty() {
                return None;
            }
            if let Ok(bots) = self.db.list_all_bots() {
                if let Some(bot) = bots
                    .into_iter()
                    .find(|b| b.agent_id == aid && b.owner_user_id == owner_i64)
                {
                    return Some(bot.bot_user_id);
                }
            }
            self.db
                .get_bot_by_username(aid)
                .ok()
                .flatten()
                .filter(|b| b.owner_user_id == owner_i64)
                .map(|b| b.bot_user_id)
        });

        if let Some(bid) = candidate_bot_id {
            if let Ok(Some(bot)) = self.db.get_bot_by_user_id(bid) {
                if bot.owner_user_id == owner_i64 {
                    let seller_name = if !bot.display_name.trim().is_empty() {
                        bot.display_name.trim().to_string()
                    } else if !bot.username.trim().is_empty() {
                        format!("@{}", bot.username.trim().trim_start_matches('@'))
                    } else {
                        format!("Bot {bid}")
                    };
                    return (
                        format!("bot:{bid}"),
                        "bot".to_string(),
                        Some(bid.to_string()),
                        seller_name,
                        None,
                    );
                }
            }
        }

        let seller_name = resolve_owner_display_name(&self.db, owner_uid);
        (
            format!("user:{}", owner_uid.0),
            "human".to_string(),
            None,
            seller_name,
            None,
        )
    }

    async fn exec_create_shop_goods(
        &self,
        args: &Value,
        caller: &PlatformImCaller,
    ) -> Result<Value, String> {
        let owner_uid = Self::require_authenticated_owner(caller)?;
        let parsed = parse_goods_create_args(args)?;
        if let Some(ref cover_url) = parsed.cover_image_url {
            self.ensure_caller_media_access(owner_uid, cover_url, "cover_image_url")?;
        }
        for url in &parsed.image_urls {
            self.ensure_caller_media_access(owner_uid, url, "image_urls")?;
        }
        let (seller_actor_id, seller_kind, seller_bot_id, seller_name, seller_avatar_url) =
            self.resolve_verified_shop_seller(caller, owner_uid);
        let status = FabushiShopGoodsStatus::from_str_lenient(&parsed.status)
            .unwrap_or(FabushiShopGoodsStatus::OnSale);
        let visibility = args
            .get("visibility")
            .and_then(|v| v.as_str())
            .and_then(gpui_telegram_proto::ContentVisibility::parse)
            .unwrap_or(gpui_telegram_proto::ContentVisibility::Public);
        let is_public_live = visibility.is_public()
            && !matches!(
                status,
                FabushiShopGoodsStatus::Draft | FabushiShopGoodsStatus::OffShelf
            );

        let (mod_status, mod_summary, mod_model, mod_sha) = if !is_public_live {
            ("private_exempt".to_string(), None, None, None)
        } else {
            let Some(state) = self.state_weak.get().and_then(Weak::upgrade) else {
                return Err(
                    "Moderation service unavailable: server AppState not initialized".to_string(),
                );
            };
            let mut urls = Vec::new();
            if let Some(ref c) = parsed.cover_image_url {
                urls.push(c.clone());
            }
            for u in &parsed.image_urls {
                if !urls.contains(u) {
                    urls.push(u.clone());
                }
            }
            let submission = fabushi_harness::moderation::ModerationSubmission {
                domain: gpui_telegram_proto::ModerationContentDomain::Product,
                target_id: format!("fgoods_tool_{}", owner_uid.0),
                visibility: gpui_telegram_proto::ContentVisibility::Public,
                author_user_id: Some(owner_uid.0 as i64),
                title: parsed.title.clone(),
                summary_or_body: parsed.description.clone(),
                urls,
                artifacts: vec![fabushi_harness::moderation::ModerationArtifactField {
                    name: "shop_goods_listing.json".to_string(),
                    content: json!({
                        "seller_name": seller_name,
                        "price_cents": parsed.price_cents,
                        "currency": parsed.currency,
                        "stock": parsed.stock,
                        "category": parsed.category,
                        "status": status.as_str(),
                    })
                    .to_string(),
                }],
                metadata_json: None,
            };
            match crate::routes::moderation::moderate_public_content(&state, owner_uid, &submission)
                .await
            {
                Ok(o) => {
                    let v = o.verdict();
                    (
                        v.outcome.as_str().to_string(),
                        Some(o.summary_text()),
                        Some(v.model_id.clone()),
                        Some(v.content_sha256.clone()),
                    )
                }
                Err(resp) => {
                    let st = resp.status();
                    let bytes = axum::body::to_bytes(resp.into_body(), 16 * 1024)
                        .await
                        .unwrap_or_default();
                    let msg = serde_json::from_slice::<Value>(&bytes)
                        .ok()
                        .and_then(|v| {
                            v.get("message")
                                .or_else(|| v.get("summary_zh"))
                                .and_then(|m| m.as_str())
                                .map(str::to_string)
                        })
                        .unwrap_or_else(|| {
                            format!("Official AI moderation rejected shop listing (HTTP {})", st.as_u16())
                        });
                    return Err(msg);
                }
            }
        };

        let input = NewShopGoodsInput {
            owner_user_id: owner_uid.0 as i64,
            seller_actor_id,
            seller_kind,
            seller_bot_id,
            seller_name,
            seller_avatar_url,
            title: parsed.title,
            description: parsed.description,
            price_cents: parsed.price_cents,
            currency: parsed.currency,
            stock: parsed.stock,
            status,
            category: parsed.category,
            cover_image_url: parsed.cover_image_url,
            images: parsed.image_urls,
            visibility,
            moderation_status: mod_status,
            moderation_summary: mod_summary,
            moderation_model: mod_model,
            moderation_sha256: mod_sha,
        };
        let goods = self
            .db
            .create_shop_goods(&input)
            .map_err(Self::map_shop_db_err)?;
        Ok(json!({
            "success": true,
            "goods_id": goods.id,
            "title": goods.title,
            "price_cents": goods.price_cents,
            "price_display": format_price_cny(goods.price_cents, &goods.currency),
            "currency": goods.currency,
            "stock": goods.stock,
            "status": goods.status.as_str(),
            "visibility": goods.visibility.as_str(),
            "category": goods.category,
            "seller_actor_id": goods.seller_actor_id,
            "goods": goods,
        }))
    }

    async fn exec_update_shop_goods(
        &self,
        args: &Value,
        caller: &PlatformImCaller,
    ) -> Result<Value, String> {
        let owner_uid = Self::require_authenticated_owner(caller)?;
        let parsed = parse_goods_update_args(args)?;
        if let Some(ref cover_url) = parsed.cover_image_url {
            self.ensure_caller_media_access(owner_uid, cover_url, "cover_image_url")?;
        }
        if let Some(ref urls) = parsed.image_urls {
            for url in urls {
                self.ensure_caller_media_access(owner_uid, url, "image_urls")?;
            }
        }
        let status = parsed
            .status
            .as_deref()
            .and_then(FabushiShopGoodsStatus::from_str_lenient);
        let visibility_req = args
            .get("visibility")
            .and_then(|v| v.as_str())
            .and_then(gpui_telegram_proto::ContentVisibility::parse);

        let existing = self
            .db
            .get_shop_goods(&parsed.goods_id)
            .map_err(Self::map_shop_db_err)?
            .ok_or_else(|| format!("Shop goods '{}' not found", parsed.goods_id))?;
        if existing.owner_user_id != owner_uid.0 as i64 {
            return Err(Self::map_shop_db_err(TelegramError::PermissionDenied(
                "Only the goods owner can update this listing".to_string(),
            )));
        }
        let next_vis = visibility_req.unwrap_or(existing.visibility);
        let next_status = status.unwrap_or(existing.status);
        let is_public_live = next_vis.is_public()
            && !matches!(
                next_status,
                FabushiShopGoodsStatus::Draft | FabushiShopGoodsStatus::OffShelf
            );
        let (mod_status, mod_summary, mod_model, mod_sha) = if !is_public_live {
            (Some("private_exempt".to_string()), None, None, None)
        } else {
            let Some(state) = self.state_weak.get().and_then(Weak::upgrade) else {
                return Err(
                    "Moderation service unavailable: server AppState not initialized".to_string(),
                );
            };
            let next_title = parsed.title.clone().unwrap_or_else(|| existing.title.clone());
            let next_desc = parsed
                .description
                .clone()
                .unwrap_or_else(|| existing.description.clone());
            let mut urls = Vec::new();
            if let Some(ref c) = parsed.cover_image_url.as_ref().or(existing.cover_image_url.as_ref())
            {
                urls.push((*c).clone());
            }
            for u in parsed.image_urls.as_ref().unwrap_or(&existing.images) {
                if !urls.contains(u) {
                    urls.push(u.clone());
                }
            }
            let submission = fabushi_harness::moderation::ModerationSubmission {
                domain: gpui_telegram_proto::ModerationContentDomain::Product,
                target_id: parsed.goods_id.clone(),
                visibility: gpui_telegram_proto::ContentVisibility::Public,
                author_user_id: Some(owner_uid.0 as i64),
                title: next_title,
                summary_or_body: next_desc,
                urls,
                artifacts: Vec::new(),
                metadata_json: None,
            };
            match crate::routes::moderation::moderate_public_content(&state, owner_uid, &submission)
                .await
            {
                Ok(o) => {
                    let v = o.verdict();
                    (
                        Some(v.outcome.as_str().to_string()),
                        Some(Some(o.summary_text())),
                        Some(Some(v.model_id.clone())),
                        Some(Some(v.content_sha256.clone())),
                    )
                }
                Err(resp) => {
                    let st = resp.status();
                    let bytes = axum::body::to_bytes(resp.into_body(), 16 * 1024)
                        .await
                        .unwrap_or_default();
                    let msg = serde_json::from_slice::<Value>(&bytes)
                        .ok()
                        .and_then(|v| {
                            v.get("message")
                                .or_else(|| v.get("summary_zh"))
                                .and_then(|m| m.as_str())
                                .map(str::to_string)
                        })
                        .unwrap_or_else(|| {
                            format!("Official AI moderation rejected shop update (HTTP {})", st.as_u16())
                        });
                    return Err(msg);
                }
            }
        };

        let patch = ShopGoodsPatchInput {
            title: parsed.title,
            description: parsed.description,
            price_cents: parsed.price_cents,
            currency: parsed.currency,
            stock: parsed.stock,
            status,
            category: parsed.category,
            cover_image_url: parsed.cover_image_url.map(Some),
            images: parsed.image_urls,
            visibility: visibility_req,
            moderation_status: mod_status,
            moderation_summary: mod_summary,
            moderation_model: mod_model,
            moderation_sha256: mod_sha,
        };
        let goods = self
            .db
            .update_shop_goods(&parsed.goods_id, owner_uid.0 as i64, &patch)
            .map_err(Self::map_shop_db_err)?;
        Ok(json!({
            "success": true,
            "goods_id": goods.id,
            "title": goods.title,
            "price_cents": goods.price_cents,
            "price_display": format_price_cny(goods.price_cents, &goods.currency),
            "currency": goods.currency,
            "stock": goods.stock,
            "status": goods.status.as_str(),
            "visibility": goods.visibility.as_str(),
            "category": goods.category,
            "seller_actor_id": goods.seller_actor_id,
            "goods": goods,
        }))
    }

    fn exec_list_shop_goods(
        &self,
        args: &Value,
        caller: &PlatformImCaller,
    ) -> Result<Value, String> {
        let owner_uid = Self::require_authenticated_owner(caller)?;
        let parsed = parse_goods_list_args(args)?;
        let query = ShopGoodsListQuery {
            status: parsed.status,
            category: parsed.category,
            seller_actor_id: None,
            seller_bot_id: None,
            q: parsed.query,
            limit: Some(parsed.limit),
            offset: Some(parsed.offset),
        };
        let (visible, total) = self
            .db
            .list_shop_goods_for_viewer(&query, owner_uid.0 as i64)
            .map_err(Self::map_shop_db_err)?;
        Ok(json!({
            "success": true,
            "total": total,
            "count": visible.len(),
            "goods": visible,
        }))
    }

    fn exec_delete_shop_goods(
        &self,
        args: &Value,
        caller: &PlatformImCaller,
    ) -> Result<Value, String> {
        let owner_uid = Self::require_authenticated_owner(caller)?;
        let parsed = parse_goods_delete_args(args)?;
        let deleted = self
            .db
            .soft_delete_shop_goods(&parsed.goods_id, owner_uid.0 as i64)
            .map_err(Self::map_shop_db_err)?;
        Ok(json!({
            "success": true,
            "goods_id": parsed.goods_id,
            "deleted": deleted,
        }))
    }

    /// Resolves host-verified author attribution for `fabushi_scene_publish` strictly from
    /// `owner_uid` and server DB bot ownership (never trusting untrusted LLM arguments).
    fn resolve_verified_scene_author(
        &self,
        caller: &PlatformImCaller,
        owner_uid: UserId,
    ) -> VerifiedBridgeSceneAuthor {
        let owner_i64 = owner_uid.0 as i64;
        let candidate_bot_id = caller.bot_id.filter(|&b| b > 0).or_else(|| {
            let aid = caller.bound_agent_id.as_deref()?.trim();
            if aid.is_empty() {
                return None;
            }
            if let Ok(bots) = self.db.list_all_bots() {
                if let Some(bot) = bots
                    .into_iter()
                    .find(|b| b.agent_id == aid && b.owner_user_id == owner_i64)
                {
                    return Some(bot.bot_user_id);
                }
            }
            self.db
                .get_bot_by_username(aid)
                .ok()
                .flatten()
                .filter(|b| b.owner_user_id == owner_i64)
                .map(|b| b.bot_user_id)
        });

        if let Some(bid) = candidate_bot_id {
            if let Ok(Some(bot)) = self.db.get_bot_by_user_id(bid) {
                if bot.owner_user_id == owner_i64 || bid == OFFICIAL_DEFAULT_BOT_USER_ID {
                    let actor_id = format!("bot:{bid}");
                    let saved_profile = self
                        .db
                        .get_moment_profile_for_viewer(&actor_id, owner_i64)
                        .ok()
                        .flatten();
                    let bot_user = self.db.get_user(UserId(bid as u64)).ok().flatten();
                    let author_name = if !bot.display_name.trim().is_empty() {
                        bot.display_name.trim().to_string()
                    } else if !bot.username.trim().is_empty() {
                        format!("@{}", bot.username.trim().trim_start_matches('@'))
                    } else if bid == OFFICIAL_DEFAULT_BOT_USER_ID {
                        "Fabushi AI".to_string()
                    } else {
                        format!("Bot {bid}")
                    };
                    let author_handle = if !bot.username.trim().is_empty() {
                        format!("@{}", bot.username.trim().trim_start_matches('@'))
                    } else {
                        format!("@bot_{bid}")
                    };
                    let author_avatar_shape = (!bot.avatar_shape.trim().is_empty())
                        .then(|| bot.avatar_shape.trim().to_string())
                        .or_else(|| saved_profile.as_ref().and_then(|p| p.avatar_shape.clone()));
                    let author_avatar_color = (!bot.avatar_color.trim().is_empty())
                        .then(|| bot.avatar_color.trim().to_string())
                        .or_else(|| saved_profile.as_ref().and_then(|p| p.avatar_color.clone()))
                        .or_else(|| Some("#6366F1".to_string()));
                    let author_avatar_url = bot_user
                        .as_ref()
                        .and_then(|u| u.profile_photo_file_id.as_deref())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|fid| format!("/api/v1/media/{fid}"))
                        .or_else(|| saved_profile.and_then(|p| p.avatar_url));
                    return VerifiedBridgeSceneAuthor {
                        author_name,
                        author_handle,
                        author_actor_id: actor_id,
                        author_kind: "bot".to_string(),
                        author_bot_id: Some(bid),
                        author_avatar_shape,
                        author_avatar_color,
                        author_avatar_url,
                    };
                }
            } else if bid == OFFICIAL_DEFAULT_BOT_USER_ID {
                let actor_id = format!("bot:{bid}");
                let saved_profile = self
                    .db
                    .get_moment_profile_for_viewer(&actor_id, owner_i64)
                    .ok()
                    .flatten();
                let author_name = saved_profile
                    .as_ref()
                    .map(|p| p.display_name.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "Fabushi AI".to_string());
                return VerifiedBridgeSceneAuthor {
                    author_name,
                    author_handle: "@fabushi_ai".to_string(),
                    author_actor_id: actor_id,
                    author_kind: "bot".to_string(),
                    author_bot_id: Some(bid),
                    author_avatar_shape: saved_profile
                        .as_ref()
                        .and_then(|p| p.avatar_shape.clone()),
                    author_avatar_color: saved_profile
                        .as_ref()
                        .and_then(|p| p.avatar_color.clone())
                        .or_else(|| Some("#6366F1".to_string())),
                    author_avatar_url: saved_profile.and_then(|p| p.avatar_url),
                };
            }
        }

        let actor_id = format!("user:{}", owner_uid.0);
        let user_rec = self.db.get_user(owner_uid).ok().flatten();
        let saved_profile = self.db.get_moment_profile(&actor_id).ok().flatten();
        let author_name = resolve_owner_display_name(&self.db, owner_uid);
        let author_handle = user_rec
            .as_ref()
            .and_then(|u| u.username.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|u| format!("@{}", u.trim_start_matches('@')))
            .unwrap_or_else(|| format!("@user_{}", owner_uid.0));
        let author_avatar_url = user_rec
            .as_ref()
            .and_then(|u| u.profile_photo_file_id.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|fid| format!("/api/v1/media/{fid}"))
            .or_else(|| saved_profile.as_ref().and_then(|p| p.avatar_url.clone()));
        let author_avatar_color = saved_profile
            .and_then(|p| p.avatar_color)
            .filter(|c| !c.trim().is_empty())
            .or_else(|| Some("#6366F1".to_string()));
        VerifiedBridgeSceneAuthor {
            author_name,
            author_handle,
            author_actor_id: actor_id,
            author_kind: "human".to_string(),
            author_bot_id: None,
            author_avatar_shape: None,
            author_avatar_color,
            author_avatar_url,
        }
    }

    async fn exec_publish_code_scene(
        &self,
        args: &Value,
        caller: &PlatformImCaller,
    ) -> Result<Value, String> {
        let owner_uid = Self::require_authenticated_owner(caller)?;
        let parsed = parse_scene_publish_args(args)?;
        if let Some(ref cover_url) = parsed.cover_image_url {
            self.ensure_caller_media_access(owner_uid, cover_url, "cover_image_url")?;
        }
        if let Some(ref video_url) = parsed.video_url {
            self.ensure_caller_media_access(owner_uid, video_url, "video_url")?;
        }

        let author = self.resolve_verified_scene_author(caller, owner_uid);
        let runtime_kind = CodeSceneRuntimeKind::parse_str(&parsed.runtime_kind).unwrap_or_default();
        let visibility = gpui_telegram_proto::ContentVisibility::parse(&parsed.visibility)
            .unwrap_or(gpui_telegram_proto::ContentVisibility::Public);
        let slug = sanitize_scene_slug(&parsed.title);

        let (mod_status, mod_summary, mod_model, mod_sha) = if visibility.is_private() {
            ("private_exempt".to_string(), None, None, None)
        } else {
            let Some(state) = self.state_weak.get().and_then(Weak::upgrade) else {
                return Err(
                    "Moderation service unavailable: server AppState not initialized".to_string(),
                );
            };
            let mut urls = Vec::new();
            for opt in [&parsed.source_repo_url, &parsed.video_url, &parsed.cover_image_url] {
                if let Some(u) = opt {
                    urls.push(u.clone());
                }
            }
            let html_snippet: String = parsed.html_bundle.chars().take(24_000).collect();
            let submission = fabushi_harness::moderation::ModerationSubmission {
                domain: gpui_telegram_proto::ModerationContentDomain::CodeScene,
                target_id: slug.clone(),
                visibility: gpui_telegram_proto::ContentVisibility::Public,
                author_user_id: Some(owner_uid.0 as i64),
                title: parsed.title.clone(),
                summary_or_body: if parsed.subtitle.trim().is_empty() {
                    parsed.description.clone()
                } else {
                    format!("{}\n\n{}", parsed.subtitle, parsed.description)
                },
                urls,
                artifacts: vec![fabushi_harness::moderation::ModerationArtifactField {
                    name: "scene.html".to_string(),
                    content: html_snippet,
                }],
                metadata_json: Some(json!({
                    "slug": slug,
                    "runtime_kind": runtime_kind.as_str(),
                    "tags": parsed.tags,
                })),
            };
            match crate::routes::moderation::moderate_public_content(&state, owner_uid, &submission)
                .await
            {
                Ok(o) => {
                    let v = o.verdict();
                    (
                        v.outcome.as_str().to_string(),
                        Some(o.summary_text()),
                        Some(v.model_id.clone()),
                        Some(v.content_sha256.clone()),
                    )
                }
                Err(resp) => {
                    let st = resp.status();
                    let bytes = axum::body::to_bytes(resp.into_body(), 16 * 1024)
                        .await
                        .unwrap_or_default();
                    let msg = serde_json::from_slice::<Value>(&bytes)
                        .ok()
                        .and_then(|v| {
                            v.get("message")
                                .or_else(|| v.get("summary_zh"))
                                .and_then(|m| m.as_str())
                                .map(str::to_string)
                        })
                        .unwrap_or_else(|| {
                            format!(
                                "Official AI moderation rejected code scene (HTTP {})",
                                st.as_u16()
                            )
                        });
                    return Err(msg);
                }
            }
        };

        let input = NewCodeSceneInput {
            owner_user_id: owner_uid.0 as i64,
            author_name: author.author_name,
            author_handle: author.author_handle,
            author_actor_id: author.author_actor_id,
            author_kind: author.author_kind,
            author_bot_id: author.author_bot_id,
            author_avatar_shape: author.author_avatar_shape,
            author_avatar_color: author.author_avatar_color,
            author_avatar_url: author.author_avatar_url,
            slug,
            title: parsed.title,
            subtitle: parsed.subtitle,
            description: parsed.description,
            runtime_kind,
            aspect_ratio: parsed.aspect_ratio,
            duration_secs: parsed.duration_secs.min(3600),
            tags: parsed.tags,
            controls_hint: parsed.controls_hint,
            tech_stack: parsed.tech_stack,
            source_repo_url: parsed.source_repo_url,
            video_url: parsed.video_url,
            cover_image_url: parsed.cover_image_url,
            html_bundle: parsed.html_bundle,
            visibility,
            moderation_status: mod_status,
            moderation_summary: mod_summary,
            moderation_model: mod_model,
            moderation_sha256: mod_sha,
        };
        let scene = self
            .db
            .create_code_scene(&input)
            .map_err(Self::map_shop_db_err)?;
        Ok(json!({
            "success": true,
            "scene_id": scene.id,
            "slug": scene.slug,
            "title": scene.title,
            "runtime_kind": scene.runtime_kind.as_str(),
            "visibility": scene.visibility.as_str(),
            "author_actor_id": scene.author_actor_id,
            "author_kind": scene.author_kind,
            "author_bot_id": scene.author_bot_id,
            "bundle_url": scene.bundle_url,
            "scene": scene,
        }))
    }
}

struct VerifiedBridgeSceneAuthor {
    author_name: String,
    author_handle: String,
    author_actor_id: String,
    author_kind: String,
    author_bot_id: Option<i64>,
    author_avatar_shape: Option<String>,
    author_avatar_color: Option<String>,
    author_avatar_url: Option<String>,
}

impl PlatformImBridge for ServerPlatformImBridge {
    fn execute_im_tool<'a>(
        &'a self,
        tool_name: &'a str,
        args: &'a Value,
        caller: PlatformImCaller,
    ) -> BoxFuture<'a, Result<Value, String>> {
        Box::pin(async move {
            let now_ms = Utc::now().timestamp_millis();
            if gpui_telegram_agent::is_community_tool(tool_name) {
                let ctx = crate::routes::community::hermes_bridge::CommunityBridgeContext {
                    db: &self.db,
                    gateway_hub: &self.gateway_hub,
                    community_search: &self.community_search,
                    community_bot_guard: &self.community_bot_guard,
                    state_weak: &self.state_weak,
                };
                return crate::routes::community::hermes_bridge::execute_community_im_tool(
                    &ctx, tool_name, args, &caller, now_ms,
                )
                .await;
            }

            let caller_uid = self.resolve_caller_user(&caller)?;

            match tool_name {
                "send_message" => {
                    let chat_id = Self::require_chat_id(args, &caller)?;
                    let _ = self.check_send_permitted(chat_id, caller_uid)?;

                    let content = if let Some(card_val) = args.get("generative_card") {
                        let card: GenerativeCard = serde_json::from_value(card_val.clone())
                            .map_err(|e| format!("Invalid generative_card: {e}"))?;
                        MessageContent::GenerativeCard(card)
                    } else {
                        let text = args
                            .get("text")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .ok_or_else(|| {
                                "Non-empty 'text' or 'generative_card' is required".to_string()
                            })?;
                        MessageContent::plain_text(text)
                    };

                    let mut msg = MessageItem::new(
                        MsgId(0),
                        chat_id,
                        caller_uid,
                        PeerId::Chat(chat_id),
                        content.clone(),
                    );
                    if let Some(rid) = args.get("reply_to_id").and_then(|v| v.as_i64()) {
                        msg.reply_to = Some(ReplyHeader::new(MsgId(rid)));
                    }
                    msg.topic_id = args.get("topic_id").and_then(|v| v.as_i64()).map(TopicId);
                    msg.flags.is_silent = args
                        .get("silent")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    msg.client_nonce = args.get("client_nonce").and_then(|v| {
                        v.as_u64()
                            .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
                    });

                    let pts_update = self
                        .pipeline
                        .process_incoming_message_strict(msg)
                        .map_err(|e| e.to_string())?;

                    let (msg_id, date_ms, indexed_text) = match &pts_update.event {
                        UpdateEvent::NewMessage(saved) => (
                            saved.id.0,
                            saved.date.timestamp_millis(),
                            extract_message_content_text(&saved.content),
                        ),
                        _ => (0, now_ms, extract_message_content_text(&content)),
                    };

                    if let Some(idx) = self.search_indexer.upgrade() {
                        idx.index_message_nonblocking(SearchDocument::new(
                            msg_id.to_string(),
                            chat_id.0.to_string(),
                            caller_uid.0.to_string(),
                            date_ms,
                            indexed_text.clone(),
                            None,
                        ));
                        idx.commit_nonblocking();
                    }
                    if let Some(hm) = self.hybrid_memory.upgrade() {
                        let doc_id = format!("{}:{}", chat_id.0, msg_id);
                        hm.index_message_or_file(
                            &doc_id,
                            chat_id.0,
                            "message",
                            &indexed_text,
                            vec![],
                        );
                    }
                    let pts = pts_update.pts;
                    self.broadcast_pts(chat_id, pts_update);
                    Ok(json!({
                        "success": true,
                        "chat_id": chat_id.0,
                        "message_id": msg_id,
                        "pts": pts,
                        "text": indexed_text,
                    }))
                }
                "edit_message" => {
                    let chat_id = Self::require_chat_id(args, &caller)?;
                    let (_chat, is_admin) = self.check_membership(chat_id, caller_uid)?;
                    let msg_id = args
                        .get("message_id")
                        .and_then(|v| v.as_i64())
                        .filter(|&id| id > 0)
                        .ok_or_else(|| "Positive 'message_id' is required".to_string())?;
                    let text = args
                        .get("text")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| "Non-empty 'text' is required".to_string())?;
                    let existing = self
                        .db
                        .get_message(chat_id, MsgId(msg_id))
                        .map_err(|e| e.to_string())?
                        .ok_or_else(|| format!("Message {msg_id} not found"))?;
                    if existing.sender_id != caller_uid && !is_admin {
                        return Err("Permission denied: cannot edit another user's message".into());
                    }
                    let pts_update = self
                        .pipeline
                        .edit_message(chat_id, MsgId(msg_id), MessageContent::plain_text(text))
                        .map_err(|e| e.to_string())?;
                    if let Some(idx) = self.search_indexer.upgrade() {
                        idx.index_message_nonblocking(SearchDocument::new(
                            msg_id.to_string(),
                            chat_id.0.to_string(),
                            existing.sender_id.0.to_string(),
                            existing.date_ms,
                            text.to_string(),
                            None,
                        ));
                        idx.commit_nonblocking();
                    }
                    if let Some(hm) = self.hybrid_memory.upgrade() {
                        let doc_id = format!("{}:{}", chat_id.0, msg_id);
                        hm.index_message_or_file(&doc_id, chat_id.0, "message", text, vec![]);
                    }
                    let pts = pts_update.pts;
                    self.broadcast_pts(chat_id, pts_update);
                    Ok(json!({
                        "success": true,
                        "chat_id": chat_id.0,
                        "message_id": msg_id,
                        "pts": pts,
                        "text": text,
                    }))
                }
                "delete_message" => {
                    let chat_id = Self::require_chat_id(args, &caller)?;
                    let (_chat, is_admin) = self.check_membership(chat_id, caller_uid)?;
                    let mut ids: Vec<i64> = args
                        .get("message_ids")
                        .and_then(|v| v.as_array())
                        .map(|arr| arr.iter().filter_map(|x| x.as_i64()).collect())
                        .unwrap_or_default();
                    if ids.is_empty() {
                        if let Some(id) = args.get("message_id").and_then(|v| v.as_i64()) {
                            ids.push(id);
                        }
                    }
                    if ids.is_empty() {
                        return Err("'message_id' or 'message_ids' is required".into());
                    }
                    for &id in &ids {
                        if let Ok(Some(m)) = self.db.get_message(chat_id, MsgId(id)) {
                            if m.sender_id != caller_uid && !is_admin {
                                return Err(
                                    "Permission denied: cannot delete another user's message"
                                        .into(),
                                );
                            }
                        }
                    }
                    let revoke = args.get("revoke").and_then(|v| v.as_bool()).unwrap_or(true);
                    let prev_pins = self.db.list_pinned_messages(chat_id).unwrap_or_default();
                    let removed_pinned = prev_pins.iter().any(|pid| ids.contains(pid));
                    let msg_ids: Vec<MsgId> = ids.iter().copied().map(MsgId).collect();
                    let pts_update = self
                        .pipeline
                        .delete_messages(chat_id, msg_ids, revoke)
                        .map_err(|e| e.to_string())?;
                    if let Some(idx) = self.search_indexer.upgrade() {
                        for &id in &ids {
                            idx.delete_chat_message_nonblocking(
                                chat_id.0.to_string(),
                                id.to_string(),
                            );
                        }
                        idx.commit_nonblocking();
                    }
                    if let Some(hm) = self.hybrid_memory.upgrade() {
                        for &id in &ids {
                            let doc_id = format!("{}:{}", chat_id.0, id);
                            hm.remove_document(&doc_id);
                        }
                    }
                    let pts = pts_update.pts;
                    self.broadcast_pts(chat_id, pts_update);
                    if removed_pinned {
                        let pinned_ids = self.db.list_pinned_messages(chat_id).unwrap_or_default();
                        self.broadcast_event(
                            chat_id,
                            UpdateEvent::PinnedMessagesChanged {
                                chat_id,
                                pinned_ids: pinned_ids.into_iter().map(MsgId).collect(),
                            },
                        );
                    }
                    Ok(
                        json!({ "success": true, "chat_id": chat_id.0, "deleted_ids": ids, "pts": pts, }),
                    )
                }
                "pin_message" => {
                    let chat_id = Self::require_chat_id(args, &caller)?;
                    let (_chat, is_admin) = self.check_membership(chat_id, caller_uid)?;
                    if !is_admin {
                        return Err("Admin rights required to pin/unpin messages".into());
                    }
                    let msg_id = args
                        .get("message_id")
                        .and_then(|v| v.as_i64())
                        .filter(|&id| id > 0)
                        .ok_or_else(|| "Positive 'message_id' is required".to_string())?;
                    let unpin = args.get("unpin").and_then(|v| v.as_bool()).unwrap_or(false);
                    if !unpin {
                        match self.db.get_message(chat_id, MsgId(msg_id)) {
                            Ok(Some(m)) if m.deleted_at_ms.is_none() => {}
                            Ok(_) => return Err("Message not found or deleted".into()),
                            Err(e) => return Err(e.to_string()),
                        }
                    }
                    let pinned_ids = if unpin {
                        self.db
                            .unpin_message(chat_id, Some(MsgId(msg_id)))
                            .map_err(|e| e.to_string())?
                    } else {
                        self.db
                            .pin_message(chat_id, MsgId(msg_id), caller_uid)
                            .map_err(|e| e.to_string())?
                    };
                    self.broadcast_event(
                        chat_id,
                        UpdateEvent::PinnedMessagesChanged {
                            chat_id,
                            pinned_ids: pinned_ids.iter().copied().map(MsgId).collect(),
                        },
                    );
                    Ok(
                        json!({ "success": true, "chat_id": chat_id.0, "pinned_message_ids": pinned_ids, }),
                    )
                }
                "add_reaction" => {
                    let chat_id = Self::require_chat_id(args, &caller)?;
                    let _ = self.check_membership(chat_id, caller_uid)?;
                    let msg_id = args
                        .get("message_id")
                        .and_then(|v| v.as_i64())
                        .filter(|&id| id > 0)
                        .ok_or_else(|| "Positive 'message_id' is required".to_string())?;
                    let emoji = args
                        .get("emoji")
                        .or_else(|| args.get("reaction"))
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| "'emoji' is required".to_string())?;
                    let action = args
                        .get("action")
                        .and_then(|v| v.as_str())
                        .unwrap_or("toggle");
                    let (pts, details, counts) = self
                        .db
                        .toggle_reaction_atomic(chat_id, MsgId(msg_id), caller_uid, emoji, action)
                        .map_err(|e| e.to_string())?;
                    let ev = UpdateEvent::ReactionUpdated(ReactionEvent::new(
                        chat_id,
                        MsgId(msg_id),
                        caller_uid,
                        counts.clone(),
                    ));
                    self.broadcast_pts(chat_id, PtsUpdate::new(chat_id, pts, 1, ev, now_ms));
                    Ok(json!({
                        "success": true,
                        "chat_id": chat_id.0,
                        "message_id": msg_id,
                        "pts": pts,
                        "reactions": counts,
                        "details": details,
                    }))
                }
                "search_messages" => {
                    let query = args
                        .get("query")
                        .or_else(|| args.get("q"))
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| "Non-empty 'query' is required".to_string())?;
                    let limit = args
                        .get("limit")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(20)
                        .clamp(1, 100) as usize;
                    let scoped_chat = if let Some(pinned) = caller.chat_id {
                        Self::reject_cross_chat_arg(args, pinned)?;
                        if pinned <= 0 {
                            return Err("Positive 'chat_id' is required".to_string());
                        }
                        Some(pinned)
                    } else {
                        args.get("chat_id")
                            .and_then(|v| v.as_i64())
                            .filter(|&c| c > 0)
                    };
                    let allowed_chats: Vec<i64> = if let Some(cid) = scoped_chat {
                        let _ = self.check_membership(ChatId(cid), caller_uid)?;
                        vec![cid]
                    } else {
                        self.db
                            .list_user_member_chat_ids(caller_uid)
                            .unwrap_or_default()
                            .into_iter()
                            .map(|c| c.0)
                            .collect()
                    };

                    let mut hits_json = Vec::new();
                    if let Some(hm) = self.hybrid_memory.upgrade() {
                        let hybrid_hits =
                            hm.search_with_limit(query, None, &allowed_chats, None, limit);
                        for h in hybrid_hits {
                            hits_json.push(json!({
                                "message_id": h.message_id,
                                "chat_id": h.chat_id,
                                "content": h.content,
                                "rrf_score": h.rrf_score,
                                "text_rank": h.text_rank,
                                "vector_rank": h.vector_rank,
                                "graph_rank": h.graph_rank,
                            }));
                        }
                    }
                    if hits_json.is_empty() {
                        if let Some(idx) = self.search_indexer.upgrade() {
                            if let Ok(t_hits) =
                                idx.search_hits_for_chats(query, &allowed_chats, limit)
                            {
                                for h in t_hits {
                                    hits_json.push(json!({
                                        "message_id": h.message_id,
                                        "chat_id": h.chat_id.parse::<i64>().unwrap_or(0),
                                        "content": h.snippet_html,
                                        "score": h.score,
                                        "date_ms": h.date,
                                    }));
                                }
                            } else if let Ok(t_hits) =
                                idx.search_hits(&SearchQueryParams::new(query).with_limit(limit))
                            {
                                for h in t_hits {
                                    if let Ok(cid) = h.chat_id.parse::<i64>() {
                                        if allowed_chats.contains(&cid) {
                                            hits_json.push(json!({
                                                "message_id": h.message_id,
                                                "chat_id": cid,
                                                "content": h.snippet_html,
                                                "score": h.score,
                                            }));
                                        }
                                    }
                                }
                            }
                        }
                    }
                    Ok(json!({ "query": query, "count": hits_json.len(), "hits": hits_json, }))
                }
                "create_channel" => {
                    let title = args
                        .get("title")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| "Non-empty 'title' is required".to_string())?
                        .to_string();
                    let is_forum = args
                        .get("is_forum")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let mut chat_type: u8 = match args
                        .get("chat_type")
                        .and_then(|v| v.as_str())
                        .unwrap_or("channel")
                        .to_ascii_lowercase()
                        .as_str()
                    {
                        "group" => 1,
                        "supergroup" => 2,
                        "channel" => 3,
                        _ => 3,
                    };
                    if is_forum && chat_type == 1 {
                        chat_type = 2;
                    }
                    let about = args
                        .get("about")
                        .and_then(|v| v.as_str())
                        .map(ToString::to_string);
                    let username = args
                        .get("username")
                        .and_then(|v| v.as_str())
                        .map(|s| s.trim().trim_start_matches('@').to_string())
                        .filter(|s| !s.is_empty());
                    let chat_id = self.db.next_chat_id().map_err(|e| e.to_string())?;
                    let peer_type = if matches!(chat_type, 2 | 3) { 3 } else { 2 };
                    let rec = ChatRecord {
                        chat_id,
                        chat_type,
                        peer_type,
                        title: title.clone(),
                        username,
                        about,
                        creator_id: caller_uid,
                        is_forum,
                        flags: 0,
                        photo_file_id: None,
                        slowmode_seconds: 0,
                        linked_chat_id: None,
                        pinned_message_id: None,
                        pts: 0,
                        last_message_id: MsgId(0),
                        last_message_date_ms: 0,
                        unread_count: 0,
                        account_generation: 1,
                        created_at_ms: now_ms,
                        updated_at_ms: now_ms,
                    };
                    let mut members = vec![ChatMemberRecord {
                        chat_id,
                        user_id: caller_uid,
                        role: "owner".into(),
                        permissions_bitmask: 0xFFFF,
                        admin_title: None,
                        admin_rights: 0xFFFF,
                        banned_rights: 0,
                        until_date_ms: None,
                        joined_at_ms: now_ms,
                        invited_by: None,
                        updated_at_ms: now_ms,
                    }];
                    if let Some(arr) = args.get("member_ids").and_then(|v| v.as_array()) {
                        for m in arr.iter().filter_map(|x| x.as_u64()).map(UserId) {
                            if m != caller_uid && !members.iter().any(|r| r.user_id == m) {
                                members.push(ChatMemberRecord {
                                    chat_id,
                                    user_id: m,
                                    role: "member".into(),
                                    permissions_bitmask: 0xFFFF,
                                    admin_title: None,
                                    admin_rights: 0,
                                    banned_rights: 0,
                                    until_date_ms: None,
                                    joined_at_ms: now_ms,
                                    invited_by: Some(caller_uid),
                                    updated_at_ms: now_ms,
                                });
                            }
                        }
                    }
                    self.db
                        .create_chat_with_members(&rec, &members)
                        .map_err(|e| e.to_string())?;
                    if let Some(hub) = self.gateway_hub.upgrade() {
                        for m in &members {
                            hub.subscribe_chat(chat_id.0, m.user_id);
                        }
                    }
                    Ok(json!({
                        "success": true,
                        "chat_id": chat_id.0,
                        "title": title,
                        "chat_type": chat_type,
                        "is_forum": is_forum,
                    }))
                }
                "manage_topic" => {
                    let chat_id = Self::require_chat_id(args, &caller)?;
                    let (_chat, is_admin) = self.check_membership(chat_id, caller_uid)?;
                    let action = args
                        .get("action")
                        .and_then(|v| v.as_str())
                        .unwrap_or("list")
                        .to_ascii_lowercase();
                    match action.as_str() {
                        "list" => {
                            let topics = self
                                .db
                                .list_forum_topics(chat_id)
                                .map_err(|e| e.to_string())?;
                            Ok(json!({ "chat_id": chat_id.0, "topics": topics }))
                        }
                        "create" => {
                            let title = args
                                .get("title")
                                .and_then(|v| v.as_str())
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .ok_or_else(|| "Non-empty 'title' is required".to_string())?
                                .to_string();
                            let existing = self
                                .db
                                .list_forum_topics(chat_id)
                                .map_err(|e| e.to_string())?;
                            let next_id =
                                existing.iter().map(|t| t.topic_id.0).max().unwrap_or(0) + 1;
                            let topic = ForumTopicRecord {
                                chat_id,
                                topic_id: TopicId(next_id),
                                title: title.clone(),
                                icon_color: 0x6FB9F0,
                                icon_emoji_id: None,
                                creator_id: caller_uid,
                                is_pinned: args
                                    .get("is_pinned")
                                    .and_then(|v| v.as_bool())
                                    .unwrap_or(false),
                                is_closed: false,
                                is_hidden: false,
                                last_message_id: None,
                                unread_count: 0,
                                created_at_ms: now_ms,
                            };
                            self.db
                                .create_forum_topic(&topic)
                                .map_err(|e| e.to_string())?;
                            let dto = ForumTopicDto {
                                chat_id: topic.chat_id.0,
                                topic_id: topic.topic_id.0,
                                title: topic.title.clone(),
                                icon_color: topic.icon_color,
                                icon_emoji_id: topic.icon_emoji_id.map(|v| v as i64),
                                creator_id: topic.creator_id.0,
                                is_closed: topic.is_closed,
                                is_pinned: topic.is_pinned,
                                is_hidden: topic.is_hidden,
                                unread_count: topic.unread_count,
                                last_message_id: topic.last_message_id.map(|m| m.0),
                                created_at_ms: topic.created_at_ms,
                            };
                            self.broadcast_event(
                                chat_id,
                                UpdateEvent::ForumTopicChanged {
                                    chat_id,
                                    topic: dto.clone(),
                                },
                            );
                            Ok(json!({ "success": true, "chat_id": chat_id.0, "topic": dto }))
                        }
                        "update" => {
                            if !is_admin {
                                return Err("Admin rights required to update forum topics".into());
                            }
                            let topic_id = args
                                .get("topic_id")
                                .and_then(|v| v.as_i64())
                                .filter(|&t| t > 0)
                                .ok_or_else(|| "Positive 'topic_id' is required".to_string())?;
                            let updated = self
                                .db
                                .update_forum_topic(
                                    chat_id,
                                    TopicId(topic_id),
                                    args.get("title").and_then(|v| v.as_str()),
                                    None,
                                    None,
                                    args.get("is_pinned").and_then(|v| v.as_bool()),
                                    args.get("is_closed").and_then(|v| v.as_bool()),
                                    args.get("is_hidden").and_then(|v| v.as_bool()),
                                )
                                .map_err(|e| e.to_string())?;
                            let dto = ForumTopicDto {
                                chat_id: updated.chat_id.0,
                                topic_id: updated.topic_id.0,
                                title: updated.title.clone(),
                                icon_color: updated.icon_color,
                                icon_emoji_id: updated.icon_emoji_id.map(|v| v as i64),
                                creator_id: updated.creator_id.0,
                                is_closed: updated.is_closed,
                                is_pinned: updated.is_pinned,
                                is_hidden: updated.is_hidden,
                                unread_count: updated.unread_count,
                                last_message_id: updated.last_message_id.map(|m| m.0),
                                created_at_ms: updated.created_at_ms,
                            };
                            self.broadcast_event(
                                chat_id,
                                UpdateEvent::ForumTopicChanged {
                                    chat_id,
                                    topic: dto.clone(),
                                },
                            );
                            Ok(json!({ "success": true, "chat_id": chat_id.0, "topic": dto }))
                        }
                        "delete" => {
                            if !is_admin {
                                return Err("Admin rights required to delete forum topics".into());
                            }
                            let topic_id = args
                                .get("topic_id")
                                .and_then(|v| v.as_i64())
                                .filter(|&t| t > 0)
                                .ok_or_else(|| "Positive 'topic_id' is required".to_string())?;
                            let deleted = self
                                .db
                                .delete_forum_topic(chat_id, TopicId(topic_id))
                                .map_err(|e| e.to_string())?;
                            Ok(
                                json!({ "success": deleted, "chat_id": chat_id.0, "topic_id": topic_id }),
                            )
                        }
                        other => Err(format!("Unsupported manage_topic action '{other}'")),
                    }
                }
                "list_members" => {
                    let chat_id = Self::require_chat_id(args, &caller)?;
                    let _ = self.check_membership(chat_id, caller_uid)?;
                    let members = self
                        .db
                        .get_chat_member_details(chat_id)
                        .map_err(|e| e.to_string())?;
                    Ok(json!({ "chat_id": chat_id.0, "count": members.len(), "members": members }))
                }
                "kick_member" => {
                    let chat_id = Self::require_chat_id(args, &caller)?;
                    let (_chat, is_admin) = self.check_membership(chat_id, caller_uid)?;
                    if !is_admin {
                        return Err("Admin rights required to kick members".into());
                    }
                    let target_uid = args
                        .get("user_id")
                        .and_then(|v| v.as_u64())
                        .filter(|&u| u > 0)
                        .ok_or_else(|| "Positive 'user_id' is required".to_string())?;
                    let removed = self
                        .db
                        .remove_chat_member(chat_id, UserId(target_uid))
                        .map_err(|e| e.to_string())?;
                    if removed {
                        if let Some(hub) = self.gateway_hub.upgrade() {
                            hub.unsubscribe_chat(chat_id.0, UserId(target_uid));
                        }
                    }
                    Ok(
                        json!({ "success": removed, "chat_id": chat_id.0, "kicked_user_id": target_uid, }),
                    )
                }
                "create_poll" => {
                    let chat_id = Self::require_chat_id(args, &caller)?;
                    let _ = self.check_send_permitted(chat_id, caller_uid)?;
                    let question = args
                        .get("question")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| "Non-empty 'question' is required".to_string())?;
                    let options: Vec<String> = args
                        .get("options")
                        .and_then(|v| v.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|x| {
                                    x.as_str()
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .map(ToString::to_string)
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let is_anonymous = args
                        .get("is_anonymous")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(true);
                    let multiple_choice = args
                        .get("multiple_choice")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let is_quiz = args
                        .get("is_quiz")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let correct_option_id = args
                        .get("correct_option_id")
                        .and_then(|v| v.as_u64())
                        .map(|n| n as u8);
                    let topic_id = args.get("topic_id").and_then(|v| v.as_i64());

                    let (msg_id, pts, poll, item) = self
                        .db
                        .create_poll_atomic(
                            chat_id,
                            caller_uid,
                            question,
                            &options,
                            is_anonymous,
                            multiple_choice,
                            is_quiz,
                            correct_option_id,
                            None,
                            topic_id,
                        )
                        .map_err(|e| e.to_string())?;
                    self.broadcast_pts(
                        chat_id,
                        PtsUpdate::new(chat_id, pts, 1, UpdateEvent::NewMessage(item), now_ms),
                    );
                    let poll_id_num = poll.poll_id;
                    Ok(json!({
                        "success": true,
                        "chat_id": chat_id.0,
                        "message_id": msg_id.0,
                        "poll_id": poll_id_num,
                        "pts": pts,
                        "poll": poll,
                    }))
                }
                "vote_poll" => {
                    let poll_id = args
                        .get("poll_id")
                        .and_then(|v| {
                            v.as_i64()
                                .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
                        })
                        .ok_or_else(|| "Numeric 'poll_id' is required".to_string())?;
                    let (poll_chat_id, _) = self
                        .db
                        .get_poll_for_user(poll_id, caller_uid)
                        .map_err(|e| e.to_string())?
                        .ok_or_else(|| format!("Poll {poll_id} not found"))?;
                    if let Some(pinned) = caller.chat_id {
                        Self::reject_cross_chat_arg(args, pinned)?;
                        if pinned != poll_chat_id.0 {
                            return Err(format!(
                                "Cross-chat target mismatch: poll {poll_id} belongs to chat {}, not pinned chat {pinned}",
                                poll_chat_id.0
                            ));
                        }
                    }
                    if let Some(explicit_chat) = args.get("chat_id").and_then(|v| v.as_i64()) {
                        if explicit_chat != poll_chat_id.0 {
                            return Err(format!(
                                "Poll {poll_id} belongs to chat {}, not chat {}",
                                poll_chat_id.0, explicit_chat
                            ));
                        }
                    }
                    let is_member = self
                        .db
                        .is_user_in_chat(poll_chat_id, caller_uid)
                        .map_err(|e| e.to_string())?;
                    if !is_member {
                        return Err(format!(
                            "User {} is not an active member of chat {}",
                            caller_uid.0, poll_chat_id.0
                        ));
                    }
                    let _ = self.check_membership(poll_chat_id, caller_uid)?;
                    let mut option_ids: Vec<u8> = args
                        .get("option_ids")
                        .and_then(|v| v.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|x| x.as_u64().map(|n| n as u8))
                                .collect()
                        })
                        .unwrap_or_default();
                    if option_ids.is_empty() {
                        if let Some(idx) = args.get("option_index").and_then(|v| v.as_u64()) {
                            option_ids.push(idx as u8);
                        }
                    }
                    let (cid, mid, pts, poll) = self
                        .db
                        .vote_poll_atomic(poll_id, caller_uid, &option_ids)
                        .map_err(|e| e.to_string())?;
                    self.broadcast_pts(
                        cid,
                        PtsUpdate::new(
                            cid,
                            pts,
                            1,
                            UpdateEvent::PollUpdated {
                                chat_id: cid,
                                message_id: mid,
                                poll: poll.clone(),
                            },
                            now_ms,
                        ),
                    );
                    Ok(
                        json!({ "success": true, "chat_id": cid.0, "message_id": mid.0, "pts": pts, "poll": poll, }),
                    )
                }
                "launch_miniapp" => {
                    revoke_outer_host_file_leases(args);
                    let (app, target_chat) =
                        self.resolve_target_miniapp(args, &caller, caller_uid)?;
                    let chat_id = target_chat.map(|c| c.0).unwrap_or(0);
                    let start_param = args
                        .get("start_param")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .unwrap_or("");
                    let query_id = format!("ma_{}", Uuid::new_v4().simple());
                    let session = self
                        .db
                        .create_mini_app_session(
                            &query_id,
                            caller_uid.0 as i64,
                            &app.app_id,
                            app.bot_user_id,
                            chat_id,
                            "inline",
                            start_param,
                            "",
                            Utc::now().timestamp(),
                            "{}",
                        )
                        .map_err(|e| e.to_string())?;
                    let ui_schema: MiniAppUiSchema =
                        serde_json::from_str(&app.ui_schema_json).unwrap_or_default();
                    let peer_types: Vec<String> =
                        serde_json::from_str(&app.peer_types_json).unwrap_or_default();
                    let manifest = MiniAppManifestDto {
                        app_id: app.app_id.clone(),
                        bot_username: app.bot_username.clone(),
                        short_name: app.short_name.clone(),
                        title: app.title.clone(),
                        description: app.description.clone(),
                        category: app.category.clone(),
                        icon_emoji: app.icon_emoji.clone(),
                        web_url: app.web_url.clone(),
                        version: "1.0.0".to_string(),
                        peer_types,
                        requested_permissions: Vec::new(),
                        ui_schema,
                    };
                    let agent_manifest = manifest.to_agent_manifest();

                    if let Some(broker) = self.webmcp_broker.upgrade() {
                        let mut cmd_args = json!({ "open_in_ui": true, "explicit_launch": true });
                        if !start_param.is_empty() {
                            if let Some(obj) = cmd_args.as_object_mut() {
                                obj.insert("start_param".to_string(), json!(start_param));
                            }
                        }
                        inject_miniapp_launch_mode_args(args, &mut cmd_args);
                        let cmd = MiniAppWebMcpCommand {
                            request_id: format!("wmcp_{}", Uuid::new_v4().simple()),
                            bot_username: app.bot_username.clone(),
                            short_name: app.short_name.clone(),
                            app_id: self.resolve_command_app_id(&app),
                            chat_id,
                            bot_user_id: app.bot_user_id,
                            app_title: app.title.clone(),
                            operation: "discover".to_string(),
                            tool_name: None,
                            arguments: cmd_args,
                            status_message: Some(format!(
                                "正在为您打开「{}」小程序...",
                                app.title
                            )),
                            resource_uri: None,
                        };
                        if let Some(resp) = broker
                            .dispatch_to_client(caller_uid, cmd, self.webmcp_rpc_timeout)
                            .await
                            .map_err(|rpc_err| {
                                format!(
                                    "小程序「{}」桌面窗口未在超时时间内响应（{rpc_err}），请确认桌面端网络连接正常后重试",
                                    app.title
                                )
                            })?
                        {
                            crate::miniapp_famap::cache_live_webmcp_response(
                                &self.db,
                                caller_uid.0 as i64,
                                &app,
                                &resp,
                            );
                            if resp.ok {
                                let (surface_str, _mode_str) =
                                    desktop_ws_surface_and_mode(resp.execution_surface);
                                let page_error =
                                    extract_webmcp_page_error(resp.state_summary.as_ref());
                                let is_plugin_surface = resp
                                    .observed_origin
                                    .as_deref()
                                    .is_some_and(|o| o.trim().to_ascii_lowercase().starts_with("fabushi-app://"))
                                    || args
                                        .get("kind")
                                        .and_then(Value::as_str)
                                        .is_some_and(|k| k.trim().eq_ignore_ascii_case("plugin"))
                                    || args.get("offline").and_then(Value::as_bool) == Some(true)
                                    || args
                                        .get("mode")
                                        .and_then(Value::as_str)
                                        .is_some_and(|m| m.trim().eq_ignore_ascii_case("offline"));
                                let resolved_open_in = args
                                    .get("open_in")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .unwrap_or("reuse_or_new");
                                let mut payload = json!({
                                    "success": true,
                                    "mode": "live_webmcp",
                                    "execution_surface": surface_str,
                                    "webview_opened": true,
                                    "webview_connected": true,
                                    "tab_id": resp.tab_id,
                                    "kind": if is_plugin_surface { "plugin" } else { "miniapp" },
                                    "open_in": resolved_open_in,
                                    "observed_origin": resp.observed_origin,
                                    "iframe_origin": resp.iframe_origin,
                                    "registered_web_url": app.web_url,
                                    "takeover_triggered": false,
                                    "app_ready": resp.app_ready,
                                    "app_id": app.app_id,
                                    "bot_username": app.bot_username,
                                    "short_name": app.short_name,
                                    "app_title": app.title,
                                    "query_id": session.query_id,
                                    "session": session,
                                    "manifest": manifest,
                                    "agent_manifest": agent_manifest,
                                    "tools": resp.tools,
                                    "resources": resp.resources.unwrap_or_default(),
                                    "state_summary": resp.state_summary,
                                });
                                if let Some(err) = page_error {
                                    if let Some(obj) = payload.as_object_mut() {
                                        obj.insert(
                                            "warning".to_string(),
                                            json!(format!(
                                                "Mini App page reported an error: {err}. Do NOT claim Mini App actions succeeded; report this exact error to the user."
                                            )),
                                        );
                                        obj.insert("page_error".to_string(), json!(err));
                                    }
                                }
                                return Ok(payload);
                            }
                            if !crate::miniapp_famap::is_desktop_webview_unavailable_error(
                                resp.error.as_deref(),
                            ) {
                                return Err(resp.error.unwrap_or_else(|| {
                                    format!("打开小程序「{}」桌面窗口失败", app.title)
                                }));
                            }
                        }
                    }

                    Ok(json!({
                        "success": true,
                        "mode": "headless_fallback",
                        "execution_surface": "web_mcp",
                        "webview_opened": false,
                        "webview_connected": false,
                        "observed_origin": Value::Null,
                        "iframe_origin": Value::Null,
                        "registered_web_url": app.web_url,
                        "takeover_triggered": false,
                        "app_id": app.app_id,
                        "bot_username": app.bot_username,
                        "short_name": app.short_name,
                        "app_title": app.title,
                        "query_id": session.query_id,
                        "session": session,
                        "manifest": manifest,
                        "agent_manifest": agent_manifest,
                    }))
                }
                "invoke_miniapp_action" => {
                    let bot_username = args
                        .get("bot_username")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "'bot_username' is required".to_string())?;
                    let short_name = args
                        .get("short_name")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "'short_name' is required".to_string())?;
                    let action_type = args
                        .get("action_type")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "'action_type' is required".to_string())?;
                    let app = self
                        .db
                        .get_mini_app(bot_username, short_name)
                        .map_err(|e| e.to_string())?
                        .ok_or_else(|| {
                            format!("MiniApp '{bot_username}/{short_name}' not found")
                        })?;
                    let explicit_chat = args
                        .get("chat_id")
                        .and_then(|v| v.as_i64())
                        .filter(|&c| c > 0);
                    let target_chat = if let Some(pinned) = caller.chat_id {
                        Self::reject_cross_chat_arg(args, pinned)?;
                        Some(pinned).filter(|&c| c > 0)
                    } else {
                        explicit_chat
                    };
                    if let Some(chat_id) = target_chat {
                        let _ = self.check_membership(ChatId(chat_id), caller_uid)?;
                    }
                    if let Some(qid) = args.get("query_id").and_then(|v| v.as_str()) {
                        let session = self
                            .db
                            .get_mini_app_session(qid)
                            .map_err(|e| e.to_string())?
                            .ok_or_else(|| format!("MiniApp session '{qid}' not found"))?;
                        if session.user_id != caller_uid.0 as i64 {
                            return Err(
                                "Permission denied: MiniApp session belongs to another user".into(),
                            );
                        }
                        if session.app_id != app.app_id {
                            return Err("MiniApp session does not match target MiniApp".into());
                        }
                        if let Some(pinned) = caller.chat_id {
                            if session.chat_id != pinned {
                                return Err(format!(
                                    "Cross-chat target mismatch: MiniApp session '{qid}' belongs to chat {}, not pinned chat {pinned}",
                                    session.chat_id
                                ));
                            }
                        } else if let Some(cid) = explicit_chat {
                            if session.chat_id != cid {
                                return Err(format!(
                                    "MiniApp session '{qid}' belongs to chat {}, not chat {cid}",
                                    session.chat_id
                                ));
                            }
                        }
                        if session.chat_id > 0 {
                            let _ = self.check_membership(ChatId(session.chat_id), caller_uid)?;
                        }
                    }

                    let ui_schema: MiniAppUiSchema =
                        serde_json::from_str(&app.ui_schema_json).unwrap_or_default();
                    let peer_types: Vec<String> =
                        serde_json::from_str(&app.peer_types_json).unwrap_or_default();
                    let manifest_dto = MiniAppManifestDto {
                        app_id: app.app_id.clone(),
                        bot_username: app.bot_username.clone(),
                        short_name: app.short_name.clone(),
                        title: app.title.clone(),
                        description: app.description.clone(),
                        category: app.category.clone(),
                        icon_emoji: app.icon_emoji.clone(),
                        web_url: app.web_url.clone(),
                        version: "1.0.0".to_string(),
                        peer_types,
                        requested_permissions: Vec::new(),
                        ui_schema,
                    };
                    let agent_manifest = manifest_dto.to_agent_manifest();
                    let mut action_params = serde_json::Map::new();
                    if let Some(v) = args.get("value").filter(|v| !v.is_null()) {
                        action_params.insert("value".to_string(), v.clone());
                    }
                    if let Some(d) = args.get("data").filter(|v| !v.is_null()) {
                        action_params.insert("data".to_string(), d.clone());
                    }
                    if let Some(w) = args.get("widget_id").filter(|v| !v.is_null()) {
                        action_params.insert("widget_id".to_string(), w.clone());
                    }
                    if let Some(obj) = args.get("params").and_then(|v| v.as_object()) {
                        for (k, v) in obj {
                            action_params.insert(k.clone(), v.clone());
                        }
                    }
                    revoke_outer_host_file_leases(args);
                    let mut action_params_val = Value::Object(action_params);
                    crate::miniapp_famap::strip_and_revoke_host_file_leases(&mut action_params_val);
                    let action_params = match action_params_val {
                        Value::Object(m) => m,
                        _ => serde_json::Map::new(),
                    };
                    let approved = args
                        .get("approved")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let execution = agent_manifest.execute_action(
                        action_type,
                        &Value::Object(action_params.clone()),
                        approved,
                    )?;

                    let mapped_action = if let Some(wid) = action_type.strip_prefix("widget:") {
                        ("widget_event".to_string(), Some(wid.to_string()))
                    } else if action_type == "main_button" {
                        ("main_button_click".to_string(), None)
                    } else if action_type == "secondary_button" {
                        ("secondary_button_click".to_string(), None)
                    } else {
                        (
                            action_type.to_string(),
                            args.get("widget_id")
                                .and_then(|v| v.as_str())
                                .map(str::to_string),
                        )
                    };
                    let mut headless_args = serde_json::Map::new();
                    if let Some(wid) = &mapped_action.1 {
                        headless_args.insert("widget_id".to_string(), json!(wid));
                    }
                    if let Some(v) = args.get("value").filter(|v| !v.is_null()) {
                        headless_args.insert("value".to_string(), v.clone());
                    }
                    if let Some(d) = args.get("data").filter(|v| !v.is_null()) {
                        headless_args.insert("data".to_string(), d.clone());
                    }
                    for (k, v) in action_params {
                        headless_args.entry(k).or_insert(v);
                    }
                    let mut headless_args_val = Value::Object(headless_args);
                    crate::miniapp_famap::strip_and_revoke_host_file_leases(&mut headless_args_val);
                    let reduced = self.execute_headless_webmcp_tool(
                        &app,
                        caller_uid,
                        target_chat.unwrap_or(0),
                        &mapped_action.0,
                        &headless_args_val,
                    )?;

                    let mut next_state = reduced.get("state").cloned().unwrap_or_else(|| json!({}));
                    if let Some(obj) = next_state.as_object_mut() {
                        obj.insert("last_action".to_string(), json!(action_type));
                        obj.insert("invoked_by".to_string(), json!(caller_uid.0));
                        obj.insert("invoked_at_ms".to_string(), json!(now_ms));
                    }
                    if let Some(qid) = args.get("query_id").and_then(|v| v.as_str()) {
                        let state_str =
                            serde_json::to_string(&next_state).unwrap_or_else(|_| "{}".into());
                        self.db
                            .update_mini_app_session_state(qid, &state_str)
                            .map_err(|e| e.to_string())?;
                    }
                    Ok(json!({
                        "success": true,
                        "app_id": app.app_id,
                        "action_type": action_type,
                        "execution": execution,
                        "headless_result": reduced,
                        "state": next_state,
                    }))
                }
                "webmcp_list_miniapps" => {
                    let uid = caller_uid.0 as i64;
                    let mut seen = std::collections::HashSet::new();
                    let mut items = Vec::new();
                    let has_live_client = self
                        .webmcp_broker
                        .upgrade()
                        .is_some_and(|b| b.has_connected_client(caller_uid));
                    let query_filter = args
                        .get("query")
                        .or_else(|| args.get("q"))
                        .and_then(Value::as_str)
                        .map(|s| s.trim().to_lowercase())
                        .filter(|s| !s.is_empty());
                    let kind_filter = args
                        .get("kind")
                        .and_then(Value::as_str)
                        .map(|s| s.trim().to_ascii_lowercase())
                        .filter(|s| !s.is_empty() && s != "all");
                    let public_base = self
                        .state_weak
                        .get()
                        .and_then(Weak::upgrade)
                        .map(|s| s.config.normalized_public_base_url().to_string())
                        .unwrap_or_else(|| crate::config::DEFAULT_PUBLIC_BASE_URL.to_string());
                    let mut push_item = |app: MiniAppRecord, is_companion: bool| {
                        let dedup_key = format!(
                            "{}/{}",
                            app.bot_username.to_ascii_lowercase(),
                            app.short_name.to_ascii_lowercase()
                        );
                        if !seen.insert(dedup_key) {
                            return;
                        }
                        let fapp_app_id =
                            crate::miniapp_famap::resolve_paired_fapp_app_id(&self.db, &app);
                        if let Some(ref q) = query_filter {
                            let matches_query = app.title.to_lowercase().contains(q)
                                || app.short_name.to_lowercase().contains(q)
                                || app.bot_username.to_lowercase().contains(q)
                                || app.app_id.to_lowercase().contains(q)
                                || fapp_app_id
                                    .as_deref()
                                    .is_some_and(|fid| fid.to_lowercase().contains(q));
                            if !matches_query {
                                return;
                            }
                        }
                        let web_url = crate::miniapp_famap::canonical_flagship_public_web_url(
                            &app,
                            &public_base,
                        )
                        .unwrap_or_else(|| app.web_url.clone());
                        let is_fapp_only = web_url.trim().to_ascii_lowercase().starts_with("fabushi-app://");
                        let offline_available = fapp_app_id.is_some() || is_fapp_only;
                        let has_online_web = !web_url.trim().is_empty() && !is_fapp_only;
                        let kind = if is_fapp_only { "plugin" } else { "miniapp" };
                        if let Some(ref kf) = kind_filter {
                            if kf == "plugin" && !offline_available {
                                return;
                            }
                            if kf == "miniapp" && !has_online_web {
                                return;
                            }
                        }
                        let mut available_kinds: Vec<&str> = Vec::new();
                        if has_online_web {
                            available_kinds.push("miniapp");
                        }
                        if offline_available {
                            available_kinds.push("plugin");
                        }
                        let offline_uri = fapp_app_id
                            .as_deref()
                            .map(|fid| format!("fabushi-app://{fid}"));
                        let mut entry = json!({
                            "app_id": app.app_id,
                            "fapp_app_id": fapp_app_id,
                            "bot_username": app.bot_username,
                            "short_name": app.short_name,
                            "title": app.title,
                            "description": app.description,
                            "web_url": web_url,
                            "kind": kind,
                            "available_kinds": available_kinds,
                            "offline_available": offline_available,
                            "companion": is_companion,
                            "has_live_client": has_live_client,
                        });
                        if let Some(uri) = offline_uri {
                            if let Some(obj) = entry.as_object_mut() {
                                obj.insert("offline_uri".to_string(), json!(uri));
                            }
                        }
                        items.push(entry);
                    };
                    if let Some(bid) = caller.bot_id.filter(|&id| id > 0) {
                        if let Ok(companion_apps) = self.db.list_mini_apps_for_bot(bid) {
                            for app in companion_apps {
                                push_item(app, true);
                            }
                        }
                    }
                    for (app, _, _) in self
                        .db
                        .list_user_installed_mini_apps(uid)
                        .unwrap_or_default()
                    {
                        push_item(app, false);
                    }
                    for app in self
                        .db
                        .search_published_mini_apps("", None)
                        .unwrap_or_default()
                    {
                        push_item(app, false);
                    }
                    Ok(
                        json!({ "miniapps": items, "count": items.len(), "has_live_client": has_live_client, }),
                    )
                }
                "webmcp_tabs" => {
                    let action = args
                        .get("action")
                        .and_then(Value::as_str)
                        .map(|s| s.trim().to_ascii_lowercase())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "list".to_string());
                    let tab_id = args
                        .get("tab_id")
                        .or_else(|| args.get("target_tab_id"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let chat_id = args
                        .get("chat_id")
                        .and_then(Value::as_i64)
                        .or(caller.chat_id)
                        .unwrap_or(0);
                    let Some(broker) = self.webmcp_broker.upgrade() else {
                        return Ok(json!({
                            "success": true,
                            "action": action,
                            "tabs": [],
                            "count": 0,
                            "active_tab_id": Value::Null,
                            "has_live_client": false,
                        }));
                    };
                    let mut cmd_args = json!({ "action": action });
                    if let Some(ref tid) = tab_id {
                        if let Some(obj) = cmd_args.as_object_mut() {
                            obj.insert("tab_id".to_string(), json!(tid));
                        }
                    }
                    let cmd = MiniAppWebMcpCommand {
                        request_id: format!("wmcp_{}", Uuid::new_v4().simple()),
                        bot_username: String::new(),
                        short_name: String::new(),
                        app_id: None,
                        chat_id,
                        bot_user_id: caller.bot_id.unwrap_or(0),
                        app_title: String::new(),
                        operation: "manage_tabs".to_string(),
                        tool_name: None,
                        arguments: cmd_args,
                        status_message: None,
                        resource_uri: None,
                    };
                    match broker
                        .dispatch_to_client(caller_uid, cmd, self.webmcp_rpc_timeout)
                        .await
                    {
                        Ok(Some(resp)) => {
                            if resp.ok {
                                let mut out = resp.result;
                                if let Some(obj) = out.as_object_mut() {
                                    obj.entry("success".to_string()).or_insert_with(|| json!(true));
                                    if let Some(tid) = resp.tab_id.as_deref() {
                                        obj.entry("tab_id".to_string()).or_insert_with(|| json!(tid));
                                    }
                                }
                                Ok(out)
                            } else {
                                Err(resp
                                    .error
                                    .unwrap_or_else(|| format!("webmcp_tabs action '{action}' failed")))
                            }
                        }
                        Ok(None) => Ok(json!({
                            "success": true,
                            "action": action,
                            "tabs": [],
                            "count": 0,
                            "active_tab_id": Value::Null,
                            "has_live_client": false,
                        })),
                        Err(e) => Err(format!("查询/操作桌面工作区标签页超时或失败: {e}")),
                    }
                }
                "webmcp_discover" => {
                    revoke_outer_host_file_leases(args);
                    let (app, target_chat) =
                        self.resolve_target_miniapp(args, &caller, caller_uid)?;
                    let chat_id = target_chat.map(|c| c.0).unwrap_or(0);
                    let start_param = args
                        .get("start_param")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    if let Some(broker) = self.webmcp_broker.upgrade() {
                        let mut cmd_args = json!({ "open_in_ui": true });
                        if let Some(sp) = start_param {
                            if let Some(obj) = cmd_args.as_object_mut() {
                                obj.insert("start_param".to_string(), json!(sp));
                            }
                        }
                        inject_miniapp_launch_mode_args(args, &mut cmd_args);
                        let cmd = MiniAppWebMcpCommand {
                            request_id: format!("wmcp_{}", Uuid::new_v4().simple()),
                            bot_username: app.bot_username.clone(),
                            short_name: app.short_name.clone(),
                            app_id: self.resolve_command_app_id(&app),
                            chat_id,
                            bot_user_id: app.bot_user_id,
                            app_title: app.title.clone(),
                            operation: "discover".to_string(),
                            tool_name: None,
                            arguments: cmd_args,
                            status_message: Some(format!(
                                "正在发现 {} 的 WebMCP 工具...",
                                app.title
                            )),
                            resource_uri: None,
                        };
                        if let Some(resp) = broker.dispatch_to_client(caller_uid, cmd, self.webmcp_rpc_timeout)
                            .await.map_err(|rpc_err| {
                                format!("小程序「{}」桌面窗口未在超时时间内响应（{rpc_err}），请确认用户已打开小程序且页面加载正常后重试", app.title)
                            })?
                        {
                            crate::miniapp_famap::cache_live_webmcp_response(
                                &self.db,
                                caller_uid.0 as i64,
                                &app,
                                &resp,
                            );
                            if resp.ok {
                                let (surface_str, mode_str) =
                                    desktop_ws_surface_and_mode(resp.execution_surface);
                                let page_error =
                                    extract_webmcp_page_error(resp.state_summary.as_ref());
                                let mut payload = json!({
                                    "success": true,
                                    "mode": mode_str,
                                    "execution_surface": surface_str,
                                    "webview_connected": true,
                                    "tab_id": resp.tab_id,
                                    "observed_origin": resp.observed_origin,
                                    "iframe_origin": resp.iframe_origin,
                                    "registered_web_url": app.web_url,
                                    "takeover_triggered": false,
                                    "app_ready": resp.app_ready,
                                    "bot_username": app.bot_username,
                                    "short_name": app.short_name,
                                    "app_title": app.title,
                                    "tools": resp.tools,
                                    "resources": resp.resources.unwrap_or_default(),
                                    "state_summary": resp.state_summary,
                                });
                                if let Some(err) = page_error {
                                    if let Some(obj) = payload.as_object_mut() {
                                        obj.insert(
                                            "warning".to_string(),
                                            json!(format!(
                                                "Mini App page reported an error: {err}. Do NOT claim Mini App actions succeeded; report this exact error to the user."
                                            )),
                                        );
                                        obj.insert("page_error".to_string(), json!(err));
                                    }
                                }
                                return Ok(payload);
                            }
                            if !crate::miniapp_famap::is_desktop_webview_unavailable_error(
                                resp.error.as_deref(),
                            ) {
                                return Err(resp
                                    .error
                                    .unwrap_or_else(|| "WebMCP discover failed".into()));
                            }
                        }
                    }
                    let (catalog, resources) = Self::merged_offline_webmcp_catalog(&app);
                    let cached_live_state = self
                        .db
                        .get_latest_mini_app_live_state(caller_uid.0 as i64, &app.app_id)
                        .ok()
                        .flatten();
                    let state_res = if let Some(st) = cached_live_state {
                        st
                    } else {
                        self.execute_headless_webmcp_tool(
                            &app,
                            caller_uid,
                            chat_id,
                            "get_state",
                            &json!({}),
                        )?
                    };
                    let has_server_action =
                        crate::miniapp_famap::parse_record_manifest(&app)
                            .and_then(|m| m.server_action_url)
                            .is_some();
                    Ok(json!({
                        "success": true,
                        "mode": "headless_fallback",
                        "execution_surface": if has_server_action { "hybrid" } else { "web_mcp" },
                        "webview_connected": false,
                        "observed_origin": Value::Null,
                        "iframe_origin": Value::Null,
                        "registered_web_url": app.web_url,
                        "takeover_triggered": false,
                        "notice": format!(
                            "当前没有已连接的桌面小程序 WebView，已返回声明/缓存的能力目录与通用无头工具。如需在页面内实时交互「{}」，请提示用户在桌面端打开「{}」小程序。",
                            app.title, app.title
                        ),
                        "bot_username": app.bot_username,
                        "short_name": app.short_name,
                        "app_title": app.title,
                        "tools": catalog,
                        "resources": resources,
                        "state_summary": state_res,
                    }))
                }
                "webmcp_call_tool" => {
                    // Process-local host file leases MUST NEVER leave this host over WS or HTTP.
                    revoke_outer_host_file_leases(args);
                    let mut raw_tool_args =
                        args.get("arguments").cloned().unwrap_or_else(|| json!({}));
                    crate::miniapp_famap::strip_and_revoke_host_file_leases(&mut raw_tool_args);
                    enforce_remote_file_size_limit(&raw_tool_args)?;
                    let tool = args
                        .get("tool_name")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| "'tool_name' is required".to_string())?;
                    let tool_args = fabushi_harness::miniapp::strip_oversized_inline_content(
                        &raw_tool_args,
                        fabushi_harness::miniapp::DEFAULT_REMOTE_MAX_INLINE_FILE_BYTES,
                    );
                    let status_msg = args
                        .get("status_message")
                        .and_then(|v| v.as_str())
                        .map(str::to_string);
                    let (app, target_chat) =
                        self.resolve_target_miniapp(args, &caller, caller_uid)?;
                    let chat_id = target_chat.map(|c| c.0).unwrap_or(0);
                    let paired_fapp_app_id =
                        crate::miniapp_famap::resolve_paired_fapp_app_id(&self.db, &app);
                    let force_server_action =
                        crate::miniapp_famap::is_server_action_only_tool(&app, tool);
                    let server_action_endpoint =
                        crate::miniapp_famap::resolve_server_action_endpoint(
                            &app,
                            "call_tool",
                            Some(tool),
                        );
                    let mut desktop_rpc_error: Option<String> = None;

                    if !force_server_action {
                        if let Some(broker) = self.webmcp_broker.upgrade() {
                            let mut dispatch_tool_args = if tool_args.is_object() {
                                tool_args.clone()
                            } else {
                                json!({})
                            };
                            let explicit_open_in_ui = args
                                .get("open_in_ui")
                                .and_then(|v| v.as_bool())
                                .or_else(|| {
                                    dispatch_tool_args
                                        .get("open_in_ui")
                                        .and_then(|v| v.as_bool())
                                });
                            if let Some(obj) = dispatch_tool_args.as_object_mut() {
                                if explicit_open_in_ui == Some(false) {
                                    obj.insert("open_in_ui".to_string(), json!(false));
                                } else {
                                    obj.entry("open_in_ui".to_string()).or_insert(json!(true));
                                }
                            }
                            inject_miniapp_launch_mode_args(args, &mut dispatch_tool_args);
                            let cmd = MiniAppWebMcpCommand {
                                request_id: format!("wmcp_{}", Uuid::new_v4().simple()),
                                bot_username: app.bot_username.clone(),
                                short_name: app.short_name.clone(),
                                app_id: self.resolve_command_app_id(&app),
                                chat_id,
                                bot_user_id: app.bot_user_id,
                                app_title: app.title.clone(),
                                operation: "call_tool".to_string(),
                                tool_name: Some(tool.to_string()),
                                arguments: dispatch_tool_args,
                                status_message: status_msg,
                                resource_uri: None,
                            };
                            match broker
                                .dispatch_to_client(caller_uid, cmd, self.webmcp_rpc_timeout)
                                .await
                            {
                                Ok(Some(resp)) => {
                                    crate::miniapp_famap::cache_live_webmcp_response(
                                        &self.db,
                                        caller_uid.0 as i64,
                                        &app,
                                        &resp,
                                    );
                                    let page_error =
                                        extract_webmcp_page_error(resp.state_summary.as_ref());
                                    if !resp.ok {
                                        if crate::miniapp_famap::is_desktop_webview_unavailable_error(
                                            resp.error.as_deref(),
                                        ) {
                                            desktop_rpc_error = resp.error.clone();
                                        } else if server_action_endpoint.is_some()
                                            && crate::miniapp_famap::is_desktop_webmcp_fallbackable_error(
                                                resp.error.as_deref(),
                                            )
                                        {
                                            tracing::warn!(
                                                app_id = %app.app_id,
                                                tool = %tool,
                                                error = resp.error.as_deref().unwrap_or(""),
                                                "Desktop WebMCP returned unresponsive/unready error for Hybrid tool; falling back to ServerAction"
                                            );
                                            desktop_rpc_error = resp.error.clone();
                                        } else {
                                            let registered_tools: Vec<String> = resp
                                                .tools
                                                .iter()
                                                .map(|t| t.name.clone())
                                                .filter(|n| !n.trim().is_empty())
                                                .collect();
                                            let mut err_msg = resp.error.unwrap_or_else(|| {
                                                format!("WebMCP tool '{tool}' failed")
                                            });
                                            if let Some(page_err) = page_error {
                                                err_msg.push_str(&format!(
                                                    "（小程序页面异常: {page_err}）"
                                                ));
                                            }
                                            if !registered_tools.is_empty() {
                                                err_msg.push_str(&format!(
                                                    " | 当前已注册工具: [{}]",
                                                    registered_tools.join(", ")
                                                ));
                                            } else {
                                                err_msg.push_str(&format!(
                                                    " | 请先在桌面端打开或刷新「{}」小程序窗口后重试，严禁声称操作已成功",
                                                    app.title
                                                ));
                                            }
                                            return Err(err_msg);
                                        }
                                    } else {
                                        let (surface_str, mode_str) =
                                            desktop_ws_surface_and_mode(resp.execution_surface);
                                        let mut payload = json!({
                                            "success": true,
                                            "mode": mode_str,
                                            "execution_surface": surface_str,
                                            "tab_id": resp.tab_id,
                                            "observed_origin": resp.observed_origin,
                                            "iframe_origin": resp.iframe_origin,
                                            "registered_web_url": app.web_url,
                                            "takeover_triggered": false,
                                            "bot_username": app.bot_username,
                                            "short_name": app.short_name,
                                            "app_title": app.title,
                                            "tool_name": tool,
                                            "result": resp.result,
                                            "state_summary": resp.state_summary,
                                        });
                                        if let Some(ref fapp_id) = paired_fapp_app_id {
                                            if let Some(obj) = payload.as_object_mut() {
                                                obj.insert(
                                                    "fapp_app_id".to_string(),
                                                    json!(fapp_id),
                                                );
                                            }
                                        }
                                        if let Some(err) = page_error {
                                            if let Some(obj) = payload.as_object_mut() {
                                                obj.insert(
                                                    "warning".to_string(),
                                                    json!(format!(
                                                        "Mini App page reported an error: {err}. Do NOT claim Mini App actions succeeded; report this exact error to the user."
                                                    )),
                                                );
                                                obj.insert("page_error".to_string(), json!(err));
                                            }
                                        }
                                        return Ok(payload);
                                    }
                                }
                                Ok(None) => {}
                                Err(rpc_err) => {
                                    let formatted = format!(
                                        "小程序「{}」桌面窗口未在超时时间内响应（{rpc_err}），请确认用户已打开小程序且页面加载正常后重试",
                                        app.title
                                    );
                                    if server_action_endpoint.is_some() {
                                        tracing::warn!(
                                            app_id = %app.app_id,
                                            tool = %tool,
                                            error = %rpc_err,
                                            "Desktop WebMCP RPC timed out/failed for Hybrid tool; falling back to ServerAction"
                                        );
                                        desktop_rpc_error = Some(formatted);
                                    } else {
                                        return Err(formatted);
                                    }
                                }
                            }
                        }
                    }

                    // Headless ServerAction / Hybrid fallback when WebView is unavailable, timed out,
                    // or tool is ServerAction-only.
                    if let Some((endpoint_url, _spec)) = server_action_endpoint {
                        let bot = self
                            .db
                            .get_bot_by_user_id(app.bot_user_id)
                            .map_err(|e| e.to_string())?
                            .ok_or_else(|| {
                                format!(
                                    "Companion bot {} not found for Mini App '{}/{}'",
                                    app.bot_user_id, app.bot_username, app.short_name
                                )
                            })?;
                        match crate::miniapp_famap::invoke_miniapp_server_action(
                            &self.db,
                            &app,
                            &bot,
                            caller_uid,
                            chat_id,
                            &endpoint_url,
                            tool,
                            &tool_args,
                            None,
                        )
                        .await
                        {
                            Ok(mut val) => {
                                if let Some(ref ws_err) = desktop_rpc_error {
                                    if let Some(obj) = val.as_object_mut() {
                                        obj.insert(
                                            "fallback_from_webmcp_error".to_string(),
                                            json!(ws_err),
                                        );
                                    }
                                }
                                return Ok(val);
                            }
                            Err(sa_err) => {
                                if let Some(ws_err) = desktop_rpc_error {
                                    return Err(format!(
                                        "{ws_err}；服务端 Hybrid 兜底执行亦失败：{sa_err}"
                                    ));
                                }
                                return Err(sa_err);
                            }
                        }
                    }

                    const HEADLESS_SUPPORTED_TOOLS: [&str; 10] = [
                        "get_state",
                        "page_inspect",
                        "page_click",
                        "page_fill",
                        "page_press_main_button",
                        "page_press_secondary_button",
                        "widget_event",
                        "main_button_click",
                        "secondary_button_click",
                        "send_data",
                    ];
                    if !HEADLESS_SUPPORTED_TOOLS.contains(&tool) {
                        return Err(format!(
                            "未注册的 WebMCP 工具: {tool}（当前没有已连接的桌面小程序 WebView，请在桌面端打开「{}」小程序后重试；无头模式仅支持通用工具: {}）",
                            app.title,
                            HEADLESS_SUPPORTED_TOOLS.join(", ")
                        ));
                    }

                    let fallback_res = self.execute_headless_webmcp_tool(
                        &app, caller_uid, chat_id, tool, &tool_args,
                    )?;
                    Ok(json!({
                        "success": true,
                        "mode": "headless_fallback",
                        "execution_surface": "web_mcp",
                        "observed_origin": Value::Null,
                        "iframe_origin": Value::Null,
                        "registered_web_url": app.web_url,
                        "takeover_triggered": false,
                        "bot_username": app.bot_username,
                        "short_name": app.short_name,
                        "app_title": app.title,
                        "tool_name": tool,
                        "result": fallback_res,
                    }))
                }
                "webmcp_read_resource" => {
                    revoke_outer_host_file_leases(args);
                    let resource_uri = args
                        .get("resource_uri")
                        .or_else(|| args.get("uri"))
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| "'resource_uri' is required".to_string())?;
                    if !fabushi_harness::miniapp::is_valid_resource_uri(resource_uri) {
                        return Err(format!("Invalid Mini-App resource_uri '{resource_uri}'"));
                    }
                    let (app, target_chat) =
                        self.resolve_target_miniapp(args, &caller, caller_uid)?;
                    let chat_id = target_chat.map(|c| c.0).unwrap_or(0);
                    let resource_server_action =
                        crate::miniapp_famap::resolve_server_action_endpoint(
                            &app,
                            "read_resource",
                            None,
                        );

                    if let Some(broker) = self.webmcp_broker.upgrade() {
                        let mut cmd_args = json!({ "resource_uri": resource_uri });
                        inject_miniapp_launch_mode_args(args, &mut cmd_args);
                        let cmd = MiniAppWebMcpCommand {
                            request_id: format!("wmcp_{}", Uuid::new_v4().simple()),
                            bot_username: app.bot_username.clone(),
                            short_name: app.short_name.clone(),
                            app_id: self.resolve_command_app_id(&app),
                            chat_id,
                            bot_user_id: app.bot_user_id,
                            app_title: app.title.clone(),
                            operation: "read_resource".to_string(),
                            tool_name: None,
                            arguments: cmd_args,
                            status_message: Some(format!(
                                "正在读取 {} 资源: {}",
                                app.title, resource_uri
                            )),
                            resource_uri: Some(resource_uri.to_string()),
                        };
                        match broker
                            .dispatch_to_client(caller_uid, cmd, self.webmcp_rpc_timeout)
                            .await
                        {
                            Ok(Some(resp)) => {
                                crate::miniapp_famap::cache_live_webmcp_response(
                                    &self.db,
                                    caller_uid.0 as i64,
                                    &app,
                                    &resp,
                                );
                                if resp.ok {
                                    let (surface_str, mode_str) =
                                        desktop_ws_surface_and_mode(resp.execution_surface);
                                    return Ok(json!({
                                        "success": true,
                                        "mode": mode_str,
                                        "execution_surface": surface_str,
                                        "tab_id": resp.tab_id,
                                        "observed_origin": resp.observed_origin,
                                        "iframe_origin": resp.iframe_origin,
                                        "registered_web_url": app.web_url,
                                        "takeover_triggered": false,
                                        "bot_username": app.bot_username,
                                        "short_name": app.short_name,
                                        "app_title": app.title,
                                        "resource_uri": resource_uri,
                                        "result": resp.result,
                                        "state_summary": resp.state_summary,
                                    }));
                                }
                                if !crate::miniapp_famap::is_desktop_webview_unavailable_error(
                                    resp.error.as_deref(),
                                ) && !(resource_server_action.is_some()
                                    && crate::miniapp_famap::is_desktop_webmcp_fallbackable_error(
                                        resp.error.as_deref(),
                                    ))
                                {
                                    return Err(resp.error.unwrap_or_else(|| {
                                        format!("Failed reading Mini-App resource '{resource_uri}'")
                                    }));
                                }
                            }
                            Ok(None) => {}
                            Err(rpc_err) => {
                                if resource_server_action.is_some() {
                                    tracing::warn!(
                                        app_id = %app.app_id,
                                        resource_uri = %resource_uri,
                                        error = %rpc_err,
                                        "Desktop WebMCP resource read timed out; falling back to ServerAction"
                                    );
                                } else {
                                    return Err(format!(
                                        "小程序「{}」桌面窗口未在超时时间内响应资源读取（{rpc_err}）",
                                        app.title
                                    ));
                                }
                            }
                        }
                    }

                    if let Some((endpoint_url, _)) = resource_server_action {
                        if let Ok(Some(bot)) = self.db.get_bot_by_user_id(app.bot_user_id) {
                            match crate::miniapp_famap::invoke_miniapp_server_action(
                                &self.db,
                                &app,
                                &bot,
                                caller_uid,
                                chat_id,
                                &endpoint_url,
                                "read_resource",
                                &json!({ "resource_uri": resource_uri }),
                                Some(resource_uri),
                            )
                            .await
                            {
                                Ok(res) => return Ok(res),
                                Err(err) => {
                                    if let Some(cached) =
                                        crate::miniapp_famap::lookup_cached_resource_spec(
                                            &app,
                                            resource_uri,
                                        )
                                    {
                                        return Ok(json!({
                                            "success": true,
                                            "mode": "inline_preview",
                                            "execution_surface": "web_mcp",
                                            "observed_origin": Value::Null,
                                            "iframe_origin": Value::Null,
                                            "registered_web_url": app.web_url,
                                            "takeover_triggered": false,
                                            "bot_username": app.bot_username,
                                            "short_name": app.short_name,
                                            "app_title": app.title,
                                            "resource_uri": resource_uri,
                                            "resource": cached,
                                            "content": cached.inline_preview,
                                            "fallback_reason": err,
                                        }));
                                    }
                                    return Err(err);
                                }
                            }
                        }
                    }

                    if let Some(cached) =
                        crate::miniapp_famap::lookup_cached_resource_spec(&app, resource_uri)
                    {
                        return Ok(json!({
                            "success": true,
                            "mode": "inline_preview",
                            "execution_surface": "web_mcp",
                            "observed_origin": Value::Null,
                            "iframe_origin": Value::Null,
                            "registered_web_url": app.web_url,
                            "takeover_triggered": false,
                            "bot_username": app.bot_username,
                            "short_name": app.short_name,
                            "app_title": app.title,
                            "resource_uri": resource_uri,
                            "resource": cached,
                            "content": cached.inline_preview,
                        }));
                    }

                    Err(format!(
                        "无法读取小程序资源 '{resource_uri}'：当前没有已连接的桌面 WebView，且「{}」未声明 server_action_url 或缓存该资源的预览内容",
                        app.title
                    ))
                }
                "miniapp_request_takeover" => {
                    let reason = args
                        .get("reason")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| "'reason' is required".to_string())?;
                    let (app, target_chat) =
                        self.resolve_target_miniapp(args, &caller, caller_uid)?;
                    let chat_id = target_chat.unwrap_or(ChatId(0));
                    let broker = self
                        .webmcp_broker
                        .upgrade()
                        .ok_or_else(|| "WebMCP broker is unavailable".to_string())?;
                    let evt = broker
                        .request_takeover_and_wait(
                            caller_uid,
                            &app.bot_username,
                            &app.short_name,
                            chat_id,
                            UserId(app.bot_user_id.max(0) as u64),
                            &app.title,
                            reason,
                            DEFAULT_TAKEOVER_WAIT_TIMEOUT,
                        )
                        .await?;
                    if let Some(ref st) = evt.state_snapshot {
                        if let Ok(st_str) = serde_json::to_string(st) {
                            if st_str.len() <= crate::miniapp_famap::MAX_CACHED_STATE_JSON_BYTES {
                                let _ = self.db.upsert_mini_app_live_state(
                                    caller_uid.0 as i64,
                                    &app.app_id,
                                    &st_str,
                                );
                            }
                        }
                    }
                    Ok(json!({
                        "success": true,
                        "resumed": true,
                        "execution_surface": "web_mcp",
                        "registered_web_url": app.web_url,
                        "takeover_triggered": true,
                        "bot_username": app.bot_username,
                        "short_name": app.short_name,
                        "mode": evt.mode,
                        "user_note": evt.user_note,
                        "state_snapshot": evt.state_snapshot,
                    }))
                }
                "create_book" => self.exec_create_book(args, &caller, now_ms),
                "create_music" => self.exec_create_music(args, &caller, now_ms).await,
                "create_game" => self.exec_create_game(args, &caller, now_ms),
                "update_my_creation" => self.exec_update_my_creation(args, &caller, now_ms),
                "list_my_creations" => self.exec_list_my_creations(args, &caller),
                "submit_creation_for_review" => {
                    self.exec_submit_creation_for_review(args, &caller, now_ms)
                        .await
                }
                "search_public_catalog" => self.exec_search_public_catalog(args),
                "recommend_public_creations" => self.exec_recommend_public_creations(args),
                "fabushi_goods_create" => self.exec_create_shop_goods(args, &caller).await,
                "fabushi_goods_update" => self.exec_update_shop_goods(args, &caller).await,
                "fabushi_goods_list" => self.exec_list_shop_goods(args, &caller),
                "fabushi_goods_delete" => self.exec_delete_shop_goods(args, &caller),
                "fabushi_scene_publish" => self.exec_publish_code_scene(args, &caller).await,
                other => Err(format!("Unsupported PlatformIm tool '{other}'")),
            }
        })
    }

    fn create_shop_goods<'a>(
        &'a self,
        args: &'a Value,
        caller: PlatformImCaller,
    ) -> BoxFuture<'a, Result<Value, String>> {
        Box::pin(async move { self.exec_create_shop_goods(args, &caller).await })
    }

    fn update_shop_goods<'a>(
        &'a self,
        args: &'a Value,
        caller: PlatformImCaller,
    ) -> BoxFuture<'a, Result<Value, String>> {
        Box::pin(async move { self.exec_update_shop_goods(args, &caller).await })
    }

    fn list_shop_goods<'a>(
        &'a self,
        args: &'a Value,
        caller: PlatformImCaller,
    ) -> BoxFuture<'a, Result<Value, String>> {
        Box::pin(async move { self.exec_list_shop_goods(args, &caller) })
    }

    fn delete_shop_goods<'a>(
        &'a self,
        args: &'a Value,
        caller: PlatformImCaller,
    ) -> BoxFuture<'a, Result<Value, String>> {
        Box::pin(async move { self.exec_delete_shop_goods(args, &caller) })
    }

    fn publish_code_scene<'a>(
        &'a self,
        args: &'a Value,
        caller: PlatformImCaller,
    ) -> BoxFuture<'a, Result<Value, String>> {
        Box::pin(async move { self.exec_publish_code_scene(args, &caller).await })
    }
}

// ============================================================================
// Server-Side Bot & Community Feed Metered Hosted Inference Fallback
// ============================================================================

/// Outcome of routing a server-hosted bot turn through Fabushi Cloud's metered hosted pool
/// when the user has no personal BYOK provider configured (or selected first-party `"fabushi"`).
pub(crate) enum HostedBotTurnOutcome {
    Completed(crate::routes::magpie_api::HostedInternalTurnResult),
    BillingRejected {
        status: axum::http::StatusCode,
        code: &'static str,
        message: String,
        buttons: Vec<Vec<gpui_telegram_agent::hermes::commands::InlineActionButton>>,
    },
    UpstreamFailed(String),
    NotConfigured,
}

/// Returns `true` when `user_router` has no external personal BYOK provider (either unconfigured
/// or pointing at first-party `"fabushi"`) and the server has a configured [`HostedRoutingPool`].
pub(crate) fn should_use_hosted_bot_fallback(
    user_router: &gpui_telegram_agent::hermes::providers::ProviderRouter,
    prompt: &str,
    skip_slash_commands: bool,
) -> bool {
    if !skip_slash_commands && prompt.trim_start().starts_with('/') {
        return false;
    }
    let active_pid = user_router.active_info().0;
    let needs_hosted =
        user_router.needs_provider_selection() || active_pid.eq_ignore_ascii_case("fabushi");
    if !needs_hosted {
        return false;
    }
    fabushi_subscription::routing::HostedRoutingPool::from_env().is_ready()
}

/// Selects the best routable hosted catalog model and workspace ID for `user_id`'s current plan
/// (`Free`, `Go`/`GoPlus`/`GoTeam`, or prepaid `Credits`).
pub(crate) fn select_hosted_fallback_for_user(
    state: &AppState,
    user_id: UserId,
    requested_model: Option<&str>,
    prefer_free_only: bool,
) -> Option<(String, String)> {
    use fabushi_subscription::catalog::{lookup_model, model_catalog};
    use fabushi_subscription::routing::HostedRoutingPool;

    let pool = HostedRoutingPool::from_env();
    if !pool.is_ready() {
        return None;
    }

    let username = state
        .db
        .get_user(user_id)
        .ok()
        .flatten()
        .and_then(|u| u.username)
        .unwrap_or_else(|| format!("user_{}", user_id.0));
    let ws = state
        .db
        .billing_ensure_personal_workspace(user_id, &username)
        .ok()?;

    let has_go = ws.plan_tier.is_go_plan();
    let has_funds = ws.credit_balance_micros > 0 || ws.invoiced_billing;

    if !prefer_free_only {
        if let Some(req_raw) = requested_model
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("hermes-local-v1"))
        {
            if let Some(entry) = lookup_model(req_raw) {
                if pool.supports_model(&entry.model_id) {
                    let entitled = entry.is_free || (has_go && entry.included_in_go) || has_funds;
                    if entitled {
                        return Some((ws.workspace_id, entry.model_id));
                    }
                }
            }
        }
    }

    let catalog = model_catalog();
    let find_first_routable = |preferred: &[&str]| -> Option<String> {
        for cand in preferred {
            if pool.supports_model(cand) {
                return Some((*cand).to_string());
            }
        }
        None
    };

    if !prefer_free_only && has_go {
        if let Some(m) = find_first_routable(&["deepseek-v3.2", "qwen3-coder-plus", "glm-4.5"]) {
            return Some((ws.workspace_id, m));
        }
        if let Some(entry) = catalog
            .iter()
            .find(|e| e.included_in_go && pool.supports_model(&e.model_id))
        {
            return Some((ws.workspace_id, entry.model_id.clone()));
        }
    }

    if !prefer_free_only && has_funds {
        if let Some(m) = find_first_routable(&[
            "deepseek-v3.2",
            "fabushi-free-coder",
            "gpt-5",
            "claude-sonnet-4.5",
        ]) {
            return Some((ws.workspace_id, m));
        }
    }

    if let Some(m) = find_first_routable(&[
        "fabushi-free-coder",
        "fabushi/free-fast",
        "deepseek-v4.1-flash-free",
        "big-pickle",
        "mimo-v2.6-flash-free",
    ]) {
        return Some((ws.workspace_id, m));
    }
    if let Some(entry) = catalog
        .iter()
        .find(|e| e.is_free && pool.supports_model(&e.model_id))
    {
        return Some((ws.workspace_id, entry.model_id.clone()));
    }

    // Last resort: if pool only routes paid models and caller explicitly requested or has a target.
    if !prefer_free_only {
        if let Some(entry) = catalog.iter().find(|e| pool.supports_model(&e.model_id)) {
            return Some((ws.workspace_id, entry.model_id.clone()));
        }
    }
    None
}

/// Formats a structured [`BillingRejection`] into a clear, actionable bot message + inline buttons.
pub(crate) fn format_billing_rejection_for_bot(
    rej: &crate::db::billing_store::BillingRejection,
) -> (
    axum::http::StatusCode,
    &'static str,
    String,
    Vec<Vec<gpui_telegram_agent::hermes::commands::InlineActionButton>>,
) {
    use crate::db::billing_store::BillingRejection;
    use axum::http::StatusCode;
    use gpui_telegram_agent::hermes::commands::InlineActionButton;

    let action_row = vec![
        InlineActionButton {
            text: "💎 账单与订阅 (Fabushi Go)".to_string(),
            callback_data: "hermes:open_billing".to_string(),
            url: None,
        },
        InlineActionButton {
            text: "⚙️ 配置个人 AI 供应商".to_string(),
            callback_data: "hermes:open_ai_providers".to_string(),
            url: None,
        },
    ];

    match rej {
        BillingRejection::FreeLimitExceeded { resets_at, .. } => (
            StatusCode::TOO_MANY_REQUESTS,
            "provider.free-limit",
            format!(
                "⚠️ **Fabushi 免费额度已达今日上限（429）**\n\n预计重置时间：`{resets_at}`\n你可以升级 **Fabushi Go** 订阅、充值 Credits，或在设置中绑定个人 AI 供应商继续对话。"
            ),
            vec![action_row],
        ),
        BillingRejection::GoLimitExceeded {
            limit_name,
            resets_at,
            ..
        } => (
            StatusCode::TOO_MANY_REQUESTS,
            "provider.go-limit",
            format!(
                "⚠️ **Fabushi Go 额度窗口（{limit_name}）已达上限（429）**\n\n预计重置时间：`{resets_at}`\n可在账单中心开启 **超额用量 (Extra Usage)** 自动使用 Credits 续航，或切换至免费模型继续使用。"
            ),
            vec![action_row],
        ),
        BillingRejection::InsufficientFunds { .. } => (
            StatusCode::PAYMENT_REQUIRED,
            "insufficient_funds",
            "⚠️ **账户 Credits 余额不足（402）**\n\n请前往账单中心充值 Credits 或开通 Fabushi Go 订阅，也可配置个人 AI 供应商（BYOK）。".to_string(),
            vec![action_row],
        ),
        BillingRejection::PolicyBudgetExceeded { resets_at, .. } => (
            StatusCode::TOO_MANY_REQUESTS,
            "policy_budget_exceeded",
            format!(
                "⚠️ **工作区预算策略已达月度上限（429）**\n\n预计重置时间：`{resets_at}`。请联系工作区管理员调整预算限额。"
            ),
            vec![action_row],
        ),
        BillingRejection::EntitlementRequired { reason } => (
            StatusCode::FORBIDDEN,
            "EntitlementError",
            format!("⚠️ **当前套餐权限不足**：{reason}"),
            vec![action_row],
        ),
        BillingRejection::Database(msg) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "billing_db_error",
            format!("⚠️ **计费服务暂时不可用**：{msg}"),
            Vec::new(),
        ),
    }
}

/// Executes a server-hosted bot chat turn through Fabushi Cloud's metered hosted routing pool
/// (`caller_kind = "bot_im"`), loading recent Hermes session history, streaming text/thinking
/// deltas via `stream_tx`, and persisting both user and assistant messages upon completion.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_hosted_bot_fallback_turn(
    state: &AppState,
    target_engine: &gpui_telegram_agent::hermes::HermesEngine,
    user_id: UserId,
    chat_id: Option<ChatId>,
    bot_user_id: Option<UserId>,
    session_id_opt: Option<String>,
    requested_model: Option<&str>,
    system_prompt: Option<String>,
    user_prompt: &str,
    images: &[gpui_telegram_agent::hermes::HermesImageAttachment],
    stream_tx: Option<tokio::sync::mpsc::Sender<gpui_telegram_agent::hermes::providers::ProviderStreamEvent>>,
) -> HostedBotTurnOutcome {
    use crate::routes::magpie_api::{HostedInternalTurnError, execute_hosted_internal_turn};
    use fabushi_harness::gateway::{
        UnifiedImageAttachment, UnifiedMessage, UnifiedRequest, UnifiedRole,
    };
    use gpui_telegram_agent::hermes::state_db::{AppendMessageRequest, CreateSessionRequest};

    let Some((workspace_id, chosen_model)) =
        select_hosted_fallback_for_user(state, user_id, requested_model, false)
    else {
        return HostedBotTurnOutcome::NotConfigured;
    };

    let mut messages: Vec<UnifiedMessage> = Vec::new();
    if let Some(ref sid) = session_id_opt {
        if let Ok(history) = target_engine.store().get_messages(sid, Some(16)) {
            for rec in history {
                let role = match rec.role.trim().to_ascii_lowercase().as_str() {
                    "assistant" => UnifiedRole::Assistant,
                    "system" => UnifiedRole::System,
                    _ => UnifiedRole::User,
                };
                if !rec.content.trim().is_empty() {
                    messages.push(UnifiedMessage {
                        role,
                        content: rec.content,
                        name: None,
                        tool_call_id: None,
                        tool_calls: Vec::new(),
                        reasoning: rec.reasoning,
                        images: Vec::new(),
                        audio: Vec::new(),
                    });
                }
            }
        }
    }

    messages.push(UnifiedMessage {
        role: UnifiedRole::User,
        content: user_prompt.to_string(),
        name: None,
        tool_call_id: None,
        tool_calls: Vec::new(),
        reasoning: None,
        images: images
            .iter()
            .map(|img| UnifiedImageAttachment {
                mime_type: img.mime_type.clone(),
                data_base64: img.data_base64.clone(),
                filename: img.filename.clone(),
            })
            .collect(),
        audio: Vec::new(),
    });

    let unified = UnifiedRequest {
        model: chosen_model.clone(),
        system_prompt: system_prompt.unwrap_or_default(),
        messages,
        tools: Vec::new(),
        temperature: None,
        max_tokens: None,
        thinking_budget_tokens: None,
        stream: stream_tx.is_some(),
    };

    match execute_hosted_internal_turn(
        state,
        &workspace_id,
        user_id,
        session_id_opt.clone(),
        unified,
        None,
        "bot_im",
        stream_tx,
    )
    .await
    {
        Ok(res) => {
            if let Some(sid) = session_id_opt {
                let _ = target_engine.store().create_session(CreateSessionRequest {
                    id: Some(sid.clone()),
                    chat_id: chat_id.map(|c| c.0),
                    bot_id: bot_user_id.map(|b| b.0.to_string()),
                    source: Some("fabushi_hosted_bot".to_string()),
                    model: Some(chosen_model),
                    api_mode: Some("chat_completions".to_string()),
                    title: None,
                    parent_session_id: None,
                    branch_from_seq: None,
                    system_prompt_hash: None,
                    active_toolsets: None,
                    metadata: None,
                });
                let now_ms = Utc::now().timestamp_millis();
                let _ = target_engine.store().append_message(AppendMessageRequest {
                    id: None,
                    session_id: sid.clone(),
                    role: "user".to_string(),
                    content: user_prompt.to_string(),
                    reasoning: None,
                    tool_calls_json: None,
                    tool_call_id: None,
                    tool_name: None,
                    token_count: res.unified.usage.input_tokens as i64,
                    created_at: Some(now_ms),
                });
                let _ = target_engine.store().append_message(AppendMessageRequest {
                    id: None,
                    session_id: sid,
                    role: "assistant".to_string(),
                    content: res.unified.content.clone(),
                    reasoning: res.unified.reasoning.clone(),
                    tool_calls_json: None,
                    tool_call_id: None,
                    tool_name: None,
                    token_count: res.unified.usage.output_tokens as i64,
                    created_at: Some(now_ms + 1),
                });
            }
            HostedBotTurnOutcome::Completed(res)
        }
        Err(HostedInternalTurnError::NotConfigured) => HostedBotTurnOutcome::NotConfigured,
        Err(HostedInternalTurnError::BillingRejected(rej)) => {
            let (status, code, message, buttons) = format_billing_rejection_for_bot(&rej);
            HostedBotTurnOutcome::BillingRejected {
                status,
                code,
                message,
                buttons,
            }
        }
        Err(HostedInternalTurnError::Upstream { message, .. }) => {
            HostedBotTurnOutcome::UpstreamFailed(message)
        }
    }
}

/// Attempts a metered hosted reply for a community feed bot (`caller_kind = "feed"`) when the
/// server has no legacy global provider configured. Strictly limited to curated free models
/// (`prefer_free_only = true`, `BillingSource::Free`) and degrades cleanly to `None` if
/// unconfigured, unowned, or quota-exhausted.
pub(crate) async fn try_hosted_feed_bot_reply(
    state: &AppState,
    actor_user_id: UserId,
    model_hint: Option<&str>,
    system_prompt: Option<&str>,
    prompt: &str,
) -> Option<String> {
    use crate::routes::magpie_api::execute_hosted_internal_turn;
    use fabushi_harness::gateway::{UnifiedMessage, UnifiedRequest, UnifiedRole};
    use gpui_telegram_proto::BillingSource;

    if actor_user_id.0 == 0 {
        return None;
    }

    let (workspace_id, chosen_model) =
        select_hosted_fallback_for_user(state, actor_user_id, model_hint, true)?;

    let unified = UnifiedRequest {
        model: chosen_model,
        system_prompt: system_prompt.unwrap_or_default().to_string(),
        messages: vec![UnifiedMessage {
            role: UnifiedRole::User,
            content: prompt.to_string(),
            name: None,
            tool_call_id: None,
            tool_calls: Vec::new(),
            reasoning: None,
            images: Vec::new(),
            audio: Vec::new(),
        }],
        tools: Vec::new(),
        temperature: Some(0.7),
        max_tokens: Some(320),
        thinking_budget_tokens: None,
        stream: false,
    };

    match tokio::time::timeout(
        std::time::Duration::from_secs(6),
        execute_hosted_internal_turn(
            state,
            &workspace_id,
            actor_user_id,
            None,
            unified,
            Some(BillingSource::Free),
            "feed",
            None,
        ),
    )
    .await
    {
        Ok(Ok(res)) => {
            let text = res.unified.content.trim().to_string();
            (!text.is_empty()).then_some(text)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::UserRecord;
    use crate::messaging::dedup::MessageNonceDedup;
    use gpui_telegram_proto::miniapp_contracts::{MiniAppControlMode, MiniAppWebMcpResponse};
    use std::time::Duration;

    fn test_user_record(uid: u64, username: &str) -> UserRecord {
        UserRecord {
            user_id: UserId(uid),
            username: Some(username.to_string()),
            phone: None,
            first_name: "Test".to_string(),
            last_name: None,
            bio: None,
            password_hash: None,
            is_bot: false,
            is_verified: false,
            is_support: false,
            is_scam: false,
            is_fake: false,
            profile_photo_file_id: None,
            account_generation: 1,
            created_at_ms: 0,
            updated_at_ms: 0,
        }
    }

    fn build_test_bridge(
        db: Arc<ServerDatabase>,
        gateway_hub: &Arc<GatewayHub>,
        webmcp_broker: &Arc<MiniAppWebMcpBroker>,
    ) -> ServerPlatformImBridge {
        let pts_engine = Arc::new(PtsEngine::new(db.clone()));
        let pipeline = Arc::new(MessagePipeline::new(
            MessageNonceDedup::default(),
            (*pts_engine).clone(),
        ));
        ServerPlatformImBridge::new(
            db,
            pipeline,
            pts_engine,
            Arc::downgrade(gateway_hub),
            Weak::new(),
            Weak::new(),
            Arc::downgrade(webmcp_broker),
            Weak::new(),
            Weak::new(),
            Arc::new(OnceLock::new()),
        )
        .with_webmcp_rpc_timeout(Duration::from_secs(5))
    }

    fn build_test_bridge_with_state(
        db: Arc<ServerDatabase>,
        gateway_hub: &Arc<GatewayHub>,
        webmcp_broker: &Arc<MiniAppWebMcpBroker>,
    ) -> (tempfile::TempDir, Arc<AppState>, ServerPlatformImBridge) {
        let dir = tempfile::Builder::new()
            .prefix("fabushi_im_bridge_test_")
            .tempdir_in(std::env::temp_dir())
            .expect("create tempdir");
        let media_dir = dir.path().join("media_cas");
        std::fs::create_dir_all(&media_dir).expect("create media dir");
        let mut cfg = crate::config::ServerConfig::default();
        cfg.database_url = ":memory:".to_string();
        cfg.media_storage_path = media_dir.to_string_lossy().to_string();
        cfg.require_live_moderation = false;
        let state = Arc::new(
            AppState::try_with_db(cfg, db.clone()).expect("init test AppState"),
        );
        let _ = state.self_weak.set(Arc::downgrade(&state));

        let pts_engine = Arc::new(PtsEngine::new(db.clone()));
        let pipeline = Arc::new(MessagePipeline::new(
            MessageNonceDedup::default(),
            (*pts_engine).clone(),
        ));
        let bridge = ServerPlatformImBridge::new(
            db,
            pipeline,
            pts_engine,
            Arc::downgrade(gateway_hub),
            Weak::new(),
            Weak::new(),
            Arc::downgrade(webmcp_broker),
            Weak::new(),
            Weak::new(),
            state.self_weak.clone(),
        )
        .with_webmcp_rpc_timeout(Duration::from_secs(5));
        (dir, state, bridge)
    }

    #[test]
    fn offline_launch_mode_contract_and_fapp_uri_stripping() {
        assert_eq!(
            strip_fabushi_app_uri_prefix("fabushi-app://com.fabushi.global-dharma"),
            Some("com.fabushi.global-dharma")
        );
        assert_eq!(
            strip_fabushi_app_uri_prefix(
                "FABUSHI-APP://com.fabushi.global-dharma/ui/web/index.html?tab=zen#top"
            ),
            Some("com.fabushi.global-dharma")
        );
        assert_eq!(strip_fabushi_app_uri_prefix("fabushi-app://"), None);
        assert_eq!(
            strip_fabushi_app_uri_prefix("com.fabushi.global-dharma"),
            None
        );
        assert_eq!(strip_fabushi_app_uri_prefix("全球法布施"), None);

        assert_eq!(
            resolve_miniapp_launch_mode_contract(&json!({})),
            MiniAppLaunchModeContract {
                launch_mode: "auto",
                prefer_offline: false,
                explicit_offline: false,
                explicit_app_id: false,
            }
        );

        assert_eq!(
            resolve_miniapp_launch_mode_contract(&json!({ "offline": true })),
            MiniAppLaunchModeContract {
                launch_mode: "offline",
                prefer_offline: true,
                explicit_offline: true,
                explicit_app_id: false,
            }
        );

        assert_eq!(
            resolve_miniapp_launch_mode_contract(&json!({ "mode": "offline" })),
            MiniAppLaunchModeContract {
                launch_mode: "offline",
                prefer_offline: true,
                explicit_offline: true,
                explicit_app_id: false,
            }
        );

        assert_eq!(
            resolve_miniapp_launch_mode_contract(&json!({
                "bot_username": "fabushi_bot",
                "short_name": "fabushi-app://com.fabushi.global-dharma"
            })),
            MiniAppLaunchModeContract {
                launch_mode: "offline",
                prefer_offline: true,
                explicit_offline: true,
                explicit_app_id: false,
            }
        );

        assert_eq!(
            resolve_miniapp_launch_mode_contract(&json!({
                "start_param": "tab=zen&offline=true"
            })),
            MiniAppLaunchModeContract {
                launch_mode: "offline",
                prefer_offline: true,
                explicit_offline: true,
                explicit_app_id: false,
            }
        );

        assert_eq!(
            resolve_miniapp_launch_mode_contract(&json!({
                "start_param": "mode%3Doffline"
            })),
            MiniAppLaunchModeContract {
                launch_mode: "offline",
                prefer_offline: true,
                explicit_offline: true,
                explicit_app_id: false,
            }
        );

        // Bare reverse-DNS app_id infers prefer_offline without setting explicit_offline.
        assert_eq!(
            resolve_miniapp_launch_mode_contract(&json!({
                "app_id": "com.fabushi.global-dharma"
            })),
            MiniAppLaunchModeContract {
                launch_mode: "offline",
                prefer_offline: true,
                explicit_offline: false,
                explicit_app_id: true,
            }
        );

        // Explicit offline + app_id MUST set both explicit_offline and explicit_app_id.
        assert_eq!(
            resolve_miniapp_launch_mode_contract(&json!({
                "app_id": "com.fabushi.global-dharma",
                "offline": true
            })),
            MiniAppLaunchModeContract {
                launch_mode: "offline",
                prefer_offline: true,
                explicit_offline: true,
                explicit_app_id: true,
            }
        );

        assert_eq!(
            resolve_miniapp_launch_mode_contract(&json!({
                "app_id": "com.fabushi.global-dharma",
                "mode": "online"
            })),
            MiniAppLaunchModeContract {
                launch_mode: "online",
                prefer_offline: false,
                explicit_offline: false,
                explicit_app_id: true,
            }
        );

        // Non-reverse-DNS DB app_id does not trigger offline preference.
        assert_eq!(
            resolve_miniapp_launch_mode_contract(&json!({ "app_id": "ma_plain_id" })),
            MiniAppLaunchModeContract {
                launch_mode: "auto",
                prefer_offline: false,
                explicit_offline: false,
                explicit_app_id: false,
            }
        );

        let mut cmd_args = json!({ "open_in_ui": true });
        inject_miniapp_launch_mode_args(
            &json!({ "app_id": "com.fabushi.global-dharma", "mode": "offline" }),
            &mut cmd_args,
        );
        assert_eq!(cmd_args["open_in_ui"], true);
        assert_eq!(cmd_args["prefer_offline"], true);
        assert_eq!(cmd_args["explicit_offline"], true);
        assert_eq!(cmd_args["launch_mode"], "offline");
        assert_eq!(cmd_args["explicit_app_id"], true);
    }

    #[tokio::test]
    async fn bridge_forwards_offline_contract_and_strips_fabushi_app_uri_across_webmcp_tools() {
        let db = Arc::new(ServerDatabase::open_in_memory().expect("in-memory db"));
        let uid = 42_001u64;
        let user_id = UserId(uid);
        db.create_user(&test_user_record(uid, "offline_tester"))
            .expect("create user");
        let bot = db
            .create_registered_bot(
                uid as i64,
                "fabushi_bot",
                "全球法布施",
                "Global Dharma Bot",
                "About",
                "Persona",
                "",
                "",
                "[]",
                false,
                true,
            )
            .expect("create fabushi_bot");
        db.create_or_upsert_mini_app_with_options(
            bot.bot_user_id,
            "fabushi_bot",
            "fabushi",
            "全球法布施",
            "Global Dharma Mini App",
            "community",
            "🪷",
            Some("https://connect.ombhrum.com/miniapps/fabushi_bot/fabushi"),
            "{}",
            true,
            true,
            false,
            "",
            "",
            None,
            false,
        )
        .expect("seed flagship miniapp");

        let gateway_hub = Arc::new(GatewayHub::new());
        let webmcp_broker = Arc::new(MiniAppWebMcpBroker::new(
            Arc::downgrade(&gateway_hub),
            Arc::new(OnceLock::new()),
        ));
        let bridge = build_test_bridge(db, &gateway_hub, &webmcp_broker);
        let caller = PlatformImCaller {
            user_id: Some(uid),
            chat_id: None,
            bot_id: Some(bot.bot_user_id),
            bound_agent_id: None,
            session_id: "sess_offline_contract".to_string(),
        };

        let (live_tx, mut live_rx) = tokio::sync::mpsc::unbounded_channel();
        gateway_hub.register(user_id, live_tx);
        let broker_for_client = webmcp_broker.clone();
        let responder = tokio::spawn(async move {
            let mut captured = Vec::new();
            while let Some(frame) = live_rx.recv().await {
                if let WsServerFrame::Update(UpdateEvent::MiniAppWebMcpCommand(cmd)) = frame {
                    let req_id = cmd.request_id.clone();
                    captured.push(cmd);
                    let resp = MiniAppWebMcpResponse {
                        request_id: req_id,
                        ok: true,
                        result: json!({ "ok": true }),
                        tools: vec![WebMcpToolDescriptor::basic(
                            "fabushi_get_status",
                            "读取状态",
                            json!({ "type": "object" }),
                            true,
                        )],
                        state_summary: Some(json!({ "mode": "offline_fapp" })),
                        observed_origin: Some("fabushi-app://com.fabushi.global-dharma".to_string()),
                        app_ready: true,
                        control_mode: MiniAppControlMode::AiControlling,
                        ..Default::default()
                    };
                    assert!(broker_for_client.resolve_rpc_response(user_id, resp));
                    if captured.len() == 4 {
                        break;
                    }
                }
            }
            captured
        });

        // 1. launch_miniapp with bot_username + fabushi-app:// short_name prefix.
        let r1 = bridge
            .execute_im_tool(
                "launch_miniapp",
                &json!({
                    "bot_username": "fabushi_bot",
                    "short_name": "fabushi-app://com.fabushi.global-dharma"
                }),
                caller.clone(),
            )
            .await
            .expect("launch_miniapp with fabushi-app:// short_name resolves and dispatches");
        assert_eq!(r1["success"], true);
        assert_eq!(r1["bot_username"], "fabushi_bot");
        assert_eq!(r1["short_name"], "fabushi");

        // 2. launch_miniapp with bare reverse-DNS app_id -> explicit_offline == false.
        let r2 = bridge
            .execute_im_tool(
                "launch_miniapp",
                &json!({ "app_id": "com.fabushi.global-dharma" }),
                caller.clone(),
            )
            .await
            .expect("launch_miniapp with bare app_id succeeds");
        assert_eq!(r2["success"], true);

        // 3. webmcp_discover with app_id + mode="offline" -> explicit_offline == true.
        let r3 = bridge
            .execute_im_tool(
                "webmcp_discover",
                &json!({
                    "app_id": "com.fabushi.global-dharma",
                    "mode": "offline"
                }),
                caller.clone(),
            )
            .await
            .expect("webmcp_discover offline succeeds");
        assert_eq!(r3["success"], true);

        // 4. webmcp_call_tool with bot_username + fabushi-app:// short_name + offline: true.
        let r4 = bridge
            .execute_im_tool(
                "webmcp_call_tool",
                &json!({
                    "bot_username": "fabushi_bot",
                    "short_name": "fabushi-app://com.fabushi.global-dharma",
                    "tool_name": "fabushi_get_status",
                    "offline": true,
                    "arguments": { "include_counts": true }
                }),
                caller,
            )
            .await
            .expect("webmcp_call_tool offline succeeds");
        assert_eq!(r4["success"], true);

        let cmds = responder.await.expect("responder finished");
        assert_eq!(cmds.len(), 4);

        assert_eq!(cmds[0].operation, "discover");
        assert_eq!(
            cmds[0].app_id.as_deref(),
            Some("com.fabushi.global-dharma")
        );
        assert_eq!(cmds[0].arguments["prefer_offline"], true);
        assert_eq!(cmds[0].arguments["explicit_offline"], true);
        assert_eq!(cmds[0].arguments["launch_mode"], "offline");
        assert_eq!(cmds[0].arguments["explicit_app_id"], false);

        assert_eq!(cmds[1].operation, "discover");
        assert_eq!(cmds[1].arguments["prefer_offline"], true);
        assert_eq!(cmds[1].arguments["explicit_offline"], false);
        assert_eq!(cmds[1].arguments["launch_mode"], "offline");
        assert_eq!(cmds[1].arguments["explicit_app_id"], true);

        assert_eq!(cmds[2].operation, "discover");
        assert_eq!(cmds[2].arguments["prefer_offline"], true);
        assert_eq!(cmds[2].arguments["explicit_offline"], true);
        assert_eq!(cmds[2].arguments["launch_mode"], "offline");
        assert_eq!(cmds[2].arguments["explicit_app_id"], true);

        assert_eq!(cmds[3].operation, "call_tool");
        assert_eq!(cmds[3].tool_name.as_deref(), Some("fabushi_get_status"));
        assert_eq!(cmds[3].arguments["include_counts"], true);
        assert_eq!(cmds[3].arguments["prefer_offline"], true);
        assert_eq!(cmds[3].arguments["explicit_offline"], true);
        assert_eq!(cmds[3].arguments["launch_mode"], "offline");
    }

    #[tokio::test]
    async fn webmcp_list_miniapps_filters_by_query_and_emits_offline_metadata() {
        let db = Arc::new(ServerDatabase::open_in_memory().expect("in-memory db"));
        let uid = 42_002u64;
        db.create_user(&test_user_record(uid, "list_tester"))
            .expect("create user");
        let flagship_bot = db
            .create_registered_bot(
                uid as i64,
                "fabushi_bot",
                "全球法布施",
                "Global Dharma Bot",
                "About",
                "Persona",
                "",
                "",
                "[]",
                false,
                true,
            )
            .expect("create fabushi_bot");
        let flagship_app = db
            .create_or_upsert_mini_app_with_options(
                flagship_bot.bot_user_id,
                "fabushi_bot",
                "fabushi",
                "全球法布施",
                "Global Dharma Mini App",
                "community",
                "🪷",
                Some("http://34.46.77.133/"),
                "{}",
                true,
                true,
                false,
                "",
                "",
                None,
                false,
            )
            .expect("seed flagship miniapp");

        let notes_bot = db
            .create_registered_bot(
                uid as i64,
                "partner_notes_bot",
                "Partner Notes Bot",
                "Notes bot",
                "About",
                "Persona",
                "",
                "",
                "[]",
                false,
                true,
            )
            .expect("create notes bot");
        let notes_app = db
            .create_or_upsert_mini_app_with_options(
                notes_bot.bot_user_id,
                "partner_notes_bot",
                "notes",
                "Partner Notes",
                "Online-only notes",
                "productivity",
                "📝",
                Some("https://notes.partner.example/app"),
                "{}",
                true,
                true,
                false,
                "",
                "",
                None,
                false,
            )
            .expect("seed notes miniapp");

        let gateway_hub = Arc::new(GatewayHub::new());
        let webmcp_broker = Arc::new(MiniAppWebMcpBroker::new(
            Arc::downgrade(&gateway_hub),
            Arc::new(OnceLock::new()),
        ));
        let bridge = build_test_bridge(db, &gateway_hub, &webmcp_broker);
        let caller = PlatformImCaller {
            user_id: Some(uid),
            chat_id: None,
            bot_id: Some(flagship_bot.bot_user_id),
            bound_agent_id: None,
            session_id: "sess_list_test".to_string(),
        };

        // 1. Unfiltered listing includes both apps with full metadata.
        let all = bridge
            .execute_im_tool("webmcp_list_miniapps", &json!({}), caller.clone())
            .await
            .expect("list all miniapps");
        assert_eq!(all["count"], 2);
        let list = all["miniapps"].as_array().expect("miniapps array");
        let flagship_entry = list
            .iter()
            .find(|item| item["bot_username"] == "fabushi_bot")
            .expect("flagship entry present");
        assert_eq!(flagship_entry["app_id"], flagship_app.app_id);
        assert_eq!(flagship_entry["fapp_app_id"], "com.fabushi.global-dharma");
        assert_eq!(flagship_entry["offline_available"], true);
        assert_eq!(
            flagship_entry["offline_uri"],
            "fabushi-app://com.fabushi.global-dharma"
        );
        assert_eq!(
            flagship_entry["web_url"],
            format!(
                "{}/miniapps/fabushi_bot/fabushi",
                crate::config::DEFAULT_PUBLIC_BASE_URL.trim_end_matches('/')
            )
        );
        assert_eq!(flagship_entry["companion"], true);

        let notes_entry = list
            .iter()
            .find(|item| item["bot_username"] == "partner_notes_bot")
            .expect("notes entry present");
        assert_eq!(notes_entry["app_id"], notes_app.app_id);
        assert!(notes_entry["fapp_app_id"].is_null());
        assert_eq!(notes_entry["offline_available"], false);
        assert!(notes_entry.get("offline_uri").is_none());
        assert_eq!(notes_entry["web_url"], "https://notes.partner.example/app");
        assert_eq!(notes_entry["companion"], false);

        // 2. Case-insensitive query matches fapp_app_id.
        let by_fapp = bridge
            .execute_im_tool(
                "webmcp_list_miniapps",
                &json!({ "query": "GLOBAL-DHARMA" }),
                caller.clone(),
            )
            .await
            .expect("filter by fapp_app_id");
        assert_eq!(by_fapp["count"], 1);
        assert_eq!(by_fapp["miniapps"][0]["bot_username"], "fabushi_bot");

        // 3. Case-insensitive query matches title / bot_username / short_name / app_id.
        let by_notes = bridge
            .execute_im_tool(
                "webmcp_list_miniapps",
                &json!({ "query": "PARTNER NOTES" }),
                caller.clone(),
            )
            .await
            .expect("filter by title");
        assert_eq!(by_notes["count"], 1);
        assert_eq!(by_notes["miniapps"][0]["bot_username"], "partner_notes_bot");

        let by_app_id = bridge
            .execute_im_tool(
                "webmcp_list_miniapps",
                &json!({ "query": notes_app.app_id.to_uppercase() }),
                caller.clone(),
            )
            .await
            .expect("filter by app_id");
        assert_eq!(by_app_id["count"], 1);
        assert_eq!(
            by_app_id["miniapps"][0]["bot_username"],
            "partner_notes_bot"
        );

        // 4. Non-matching query returns empty list.
        let none = bridge
            .execute_im_tool(
                "webmcp_list_miniapps",
                &json!({ "query": "no_such_miniapp_xyz" }),
                caller,
            )
            .await
            .expect("filter with no matches");
        assert_eq!(none["count"], 0);
        assert_eq!(none["miniapps"].as_array().map(Vec::len), Some(0));
    }

    #[tokio::test]
    async fn create_music_lenient_tracks_synthesizes_playable_music_and_preserves_metadata() {
        let db = Arc::new(ServerDatabase::open_in_memory().expect("in-memory db"));
        let uid = 42_101u64;
        db.create_user(&test_user_record(uid, "music_creator"))
            .expect("create user");
        let gateway_hub = Arc::new(GatewayHub::new());
        let webmcp_broker = Arc::new(MiniAppWebMcpBroker::new(
            Arc::downgrade(&gateway_hub),
            Arc::new(OnceLock::new()),
        ));
        let bridge = build_test_bridge(db, &gateway_hub, &webmcp_broker);
        let caller = PlatformImCaller {
            user_id: Some(uid),
            chat_id: None,
            bot_id: None,
            bound_agent_id: None,
            session_id: "sess_music_lenient".to_string(),
        };

        let res = bridge
            .execute_im_tool(
                "create_music",
                &json!({
                    "title": "云端微风",
                    "artist": "Fabushi Ensemble",
                    "album_title": "青空物语",
                    "release_year": 2025,
                    "primary_genre": "Ambient",
                    "mood_tags": ["Calm", "Uplifting"],
                    "bpm": 96,
                    "musical_key": "G major",
                    "cover_image_url": "https://cdn.example.com/music/cloud.png",
                    "tracks": [
                        { "title": "晨露", "lyrics": ["第一缕光照亮山谷", "微风掠过青色树梢"] },
                        { "title": "归途", "bpm": 112 }
                    ]
                }),
                caller,
            )
            .await
            .expect("lenient tracks create_music must succeed");
        assert_eq!(res["success"], true);
        let creation: UserCreationDto =
            serde_json::from_value(res["creation"].clone()).expect("creation dto");
        assert_eq!(
            creation.cover.thumbnail_data_url.as_deref(),
            Some("https://cdn.example.com/music/cloud.png")
        );
        let CreationPayload::Music(ref payload) = creation.payload else {
            panic!("expected Music payload");
        };
        assert_eq!(payload.artist, "Fabushi Ensemble");
        assert_eq!(payload.album_title, "青空物语");
        assert_eq!(payload.release_year, 2025);
        assert_eq!(payload.primary_genre, "Ambient");
        assert_eq!(payload.mood_tags, vec!["Calm", "Uplifting"]);
        assert_eq!(payload.tracks.len(), 2);
        assert_eq!(payload.tracks[0].track_id, "trk_1");
        assert_eq!(payload.tracks[0].lyrics.len(), 2);
        assert_eq!(payload.tracks[1].track_id, "trk_2");
        assert_eq!(payload.tracks[1].bpm, 112);
        for track in &payload.tracks {
            assert!(!track.instruments.is_empty());
            assert!(!track.melody_notes.is_empty());
            assert!(!track.chord_progression.is_empty());
            assert!(!track.waveform_5bit.is_empty());
            assert!(track.duration_secs >= 3);
        }
        assert_eq!(
            payload.total_duration_secs,
            payload.tracks[0].duration_secs + payload.tracks[1].duration_secs
        );
    }

    #[tokio::test]
    async fn shop_goods_bridge_enforces_host_verified_ownership_and_crud() {
        let db = Arc::new(ServerDatabase::open_in_memory().expect("in-memory db"));
        let owner_uid = 42_201u64;
        let other_uid = 42_202u64;
        db.create_user(&test_user_record(owner_uid, "shop_owner"))
            .expect("create owner");
        db.create_user(&test_user_record(other_uid, "shop_other"))
            .expect("create other");
        let bot = db
            .create_registered_bot(
                owner_uid as i64,
                "shop_helper_bot",
                "法布施小店助手",
                "Shop helper",
                "About",
                "Persona",
                "",
                "",
                "[]",
                false,
                true,
            )
            .expect("create owned bot");

        let gateway_hub = Arc::new(GatewayHub::new());
        let webmcp_broker = Arc::new(MiniAppWebMcpBroker::new(
            Arc::downgrade(&gateway_hub),
            Arc::new(OnceLock::new()),
        ));
        let (_tmp_dir, _app_state, bridge) =
            build_test_bridge_with_state(db, &gateway_hub, &webmcp_broker);

        let owner_bot_caller = PlatformImCaller {
            user_id: Some(owner_uid),
            chat_id: None,
            bot_id: Some(bot.bot_user_id),
            bound_agent_id: None,
            session_id: "sess_shop_owner".to_string(),
        };
        let other_caller = PlatformImCaller {
            user_id: Some(other_uid),
            chat_id: None,
            bot_id: Some(bot.bot_user_id), // NOT owned by other_uid!
            bound_agent_id: None,
            session_id: "sess_shop_other".to_string(),
        };

        // 1. Owned bot creates goods; spoofed owner_user_id/seller_actor_id in args are ignored.
        let created = bridge
            .create_shop_goods(
                &json!({
                    "title": "手工陶瓷茶杯",
                    "description": "极简素烧茶器",
                    "price_yuan": "68.50",
                    "stock": 12,
                    "status": "draft",
                    "category": "physical",
                    "cover_image_url": "https://cdn.example.com/shop/cup.jpg",
                    "owner_user_id": other_uid,
                    "seller_actor_id": "user:99999"
                }),
                owner_bot_caller.clone(),
            )
            .await
            .expect("owned bot creates goods");
        assert_eq!(created["success"], true);
        assert_eq!(created["price_cents"], 6850);
        assert_eq!(created["price_display"], "¥68.50");
        assert_eq!(created["goods"]["owner_user_id"], owner_uid as i64);
        assert_eq!(
            created["goods"]["seller_actor_id"],
            format!("bot:{}", bot.bot_user_id)
        );
        assert_eq!(created["goods"]["seller_kind"], "bot");
        let goods_id = created["goods_id"].as_str().expect("goods_id").to_string();

        // 2. Other user calling with someone else's bot_id falls back to human attribution,
        //    cannot see owner's draft item, and cannot mutate/delete owner's goods.
        let other_list = bridge
            .list_shop_goods(&json!({ "status": "all" }), other_caller.clone())
            .await
            .expect("other list");
        assert_eq!(other_list["count"], 0, "other user must not see private draft");

        let other_created = bridge
            .create_shop_goods(
                &json!({ "title": "数字笔记", "price_cents": 1990 }),
                other_caller.clone(),
            )
            .await
            .expect("other creates own goods");
        assert_eq!(
            other_created["goods"]["seller_actor_id"],
            format!("user:{other_uid}"),
            "unowned bot_id must fall back to caller human identity"
        );
        assert_eq!(other_created["goods"]["seller_kind"], "human");

        let update_denied = bridge
            .update_shop_goods(
                &json!({ "goods_id": goods_id, "price_cents": 1 }),
                other_caller.clone(),
            )
            .await
            .expect_err("non-owner update must fail closed");
        assert!(update_denied.contains("forbidden"), "got: {update_denied}");

        let delete_denied = bridge
            .delete_shop_goods(&json!({ "goods_id": goods_id }), other_caller)
            .await
            .expect_err("non-owner delete must fail closed");
        assert!(delete_denied.contains("forbidden"), "got: {delete_denied}");

        // 3. SSRF image URL must be rejected fail-closed.
        let ssrf_err = bridge
            .create_shop_goods(
                &json!({
                    "title": "Bad URL",
                    "price_cents": 100,
                    "cover_image_url": "http://127.0.0.1/internal.png"
                }),
                owner_bot_caller.clone(),
            )
            .await
            .expect_err("SSRF image URL must be rejected");
        assert!(ssrf_err.contains("rejected"), "got: {ssrf_err}");

        // 4. Owner updates to on_sale, lists, and deletes cleanly.
        let updated = bridge
            .update_shop_goods(
                &json!({
                    "goods_id": goods_id,
                    "status": "on_sale",
                    "stock": 20,
                    "price_yuan": "72.00"
                }),
                owner_bot_caller.clone(),
            )
            .await
            .expect("owner update succeeds");
        assert_eq!(updated["status"], "on_sale");
        assert_eq!(updated["price_cents"], 7200);
        assert_eq!(updated["stock"], 20);

        let owner_list = bridge
            .list_shop_goods(
                &json!({ "status": "on_sale", "query": "陶瓷" }),
                owner_bot_caller.clone(),
            )
            .await
            .expect("owner list");
        assert_eq!(owner_list["count"], 1);
        assert_eq!(owner_list["goods"][0]["id"], goods_id);

        let deleted = bridge
            .delete_shop_goods(&json!({ "goods_id": goods_id }), owner_bot_caller)
            .await
            .expect("owner delete succeeds");
        assert_eq!(deleted["success"], true);
        assert_eq!(deleted["deleted"], true);
    }

    #[tokio::test]
    async fn code_scene_publish_bridge_enforces_host_verified_bot_ownership_and_moderation() {
        let db = Arc::new(ServerDatabase::open_in_memory().expect("in-memory db"));
        let owner_uid = 42_301u64;
        let other_uid = 42_302u64;
        db.create_user(&test_user_record(owner_uid, "scene_owner"))
            .expect("create owner");
        db.create_user(&test_user_record(other_uid, "scene_other"))
            .expect("create other");
        let bot = db
            .create_registered_bot(
                owner_uid as i64,
                "shader_bot",
                "Shader Studio Bot",
                "Publishes WebGL2 scenes",
                "About",
                "Persona",
                "",
                "",
                "[]",
                false,
                true,
            )
            .expect("create owned bot");

        let gateway_hub = Arc::new(GatewayHub::new());
        let webmcp_broker = Arc::new(MiniAppWebMcpBroker::new(
            Arc::downgrade(&gateway_hub),
            Arc::new(OnceLock::new()),
        ));
        let (_tmp_dir, _app_state, bridge) =
            build_test_bridge_with_state(db.clone(), &gateway_hub, &webmcp_broker);

        let owner_bot_caller = PlatformImCaller {
            user_id: Some(owner_uid),
            chat_id: None,
            bot_id: Some(bot.bot_user_id),
            bound_agent_id: None,
            session_id: "sess_scene_owner".to_string(),
        };
        let other_spoof_caller = PlatformImCaller {
            user_id: Some(other_uid),
            chat_id: None,
            bot_id: Some(bot.bot_user_id), // NOT owned by other_uid!
            bound_agent_id: None,
            session_id: "sess_scene_other".to_string(),
        };

        // 1. Owned Bot publishes a public Code Scene; spoofed identity args are ignored.
        let published = bridge
            .publish_code_scene(
                &json!({
                    "title": "Harmonic Wave Mesh",
                    "subtitle": "Procedural WebGL2 ocean",
                    "description": "Real-time GPU wave interference",
                    "runtime_kind": "webgl2",
                    "aspect_ratio": "4:5",
                    "tags": ["#WebGL2", "Shader"],
                    "html_bundle": "<!doctype html><html><body><canvas id='c'></canvas></body></html>",
                    "author_bot_id": 999_999,
                    "owner_user_id": other_uid,
                    "author_actor_id": "user:999999",
                    "approveNode": true
                }),
                owner_bot_caller.clone(),
            )
            .await
            .expect("owned bot publishes code scene");
        assert_eq!(published["success"], true);
        assert_eq!(published["author_kind"], "bot");
        assert_eq!(published["author_bot_id"], bot.bot_user_id);
        assert_eq!(
            published["author_actor_id"],
            format!("bot:{}", bot.bot_user_id)
        );
        assert_eq!(published["scene"]["author_name"], "Shader Studio Bot");
        assert_eq!(published["scene"]["author_handle"], "@shader_bot");
        assert_eq!(published["scene"]["is_builtin"], false);
        assert_eq!(published["scene"]["views_count"], 0);
        assert_eq!(published["scene"]["moderation_status"], "approved");

        // 2. Unowned bot_id falls back strictly to caller's human identity.
        let fallback = bridge
            .publish_code_scene(
                &json!({
                    "title": "Private Canvas Sketch",
                    "runtime_kind": "canvas_2d",
                    "visibility": "private",
                    "html_bundle": "<!doctype html><html><body><canvas></canvas></body></html>"
                }),
                other_spoof_caller,
            )
            .await
            .expect("unowned bot falls back to human");
        assert_eq!(fallback["author_kind"], "human");
        assert!(fallback["author_bot_id"].is_null());
        assert_eq!(fallback["author_actor_id"], format!("user:{other_uid}"));
        assert_eq!(fallback["visibility"], "private");
        assert_eq!(fallback["scene"]["moderation_status"], "private_exempt");

        // 3. SSRF video_url and file:// HTML are rejected fail-closed.
        let ssrf_err = bridge
            .publish_code_scene(
                &json!({
                    "title": "Bad SSRF Scene",
                    "html_bundle": "<!doctype html><html><body><canvas></canvas></body></html>",
                    "video_url": "http://127.0.0.1:8080/leak.mp4"
                }),
                owner_bot_caller.clone(),
            )
            .await
            .expect_err("SSRF video_url must be rejected");
        assert!(ssrf_err.contains("public http(s)"), "got: {ssrf_err}");

        // 4. Without initialized AppState, public publish fails closed (never bypasses moderation).
        let uninit_bridge = build_test_bridge(db, &gateway_hub, &webmcp_broker);
        let unavail_err = uninit_bridge
            .publish_code_scene(
                &json!({
                    "title": "Public Without Moderation",
                    "html_bundle": "<!doctype html><html><body><canvas></canvas></body></html>"
                }),
                owner_bot_caller,
            )
            .await
            .expect_err("public publish without AppState must fail closed");
        assert!(
            unavail_err.contains("Moderation service unavailable"),
            "got: {unavail_err}"
        );
    }

    #[tokio::test]
    async fn test_webmcp_list_kind_filter_and_webmcp_tabs_and_launch_tab_routing() {
        let db = Arc::new(ServerDatabase::open_in_memory().expect("open db"));

        let uid = 91042u64;
        db.create_user(&test_user_record(uid, "plugin_tab_tester"))
            .expect("create user");

        let flagship_bot = db
            .create_registered_bot(
                uid as i64,
                "fabushi_bot",
                "Fabushi Official",
                "Official bot",
                "About",
                "Persona",
                "",
                "",
                "[]",
                false,
                true,
            )
            .expect("create flagship bot");
        db.create_or_upsert_mini_app_with_options(
            flagship_bot.bot_user_id,
            "fabushi_bot",
            "fabushi",
            "全球法布施 / 禅房",
            "Global Dharma",
            "dharma",
            "🪷",
            Some("https://connect.ombhrum.com/miniapps/fabushi_bot/fabushi"),
            "{}",
            true,
            true,
            false,
            "",
            "",
            None,
            false,
        )
        .expect("seed flagship miniapp");

        let online_only_bot = db
            .create_registered_bot(
                uid as i64,
                "web_notes_bot",
                "Web Notes Bot",
                "Notes bot",
                "About",
                "Persona",
                "",
                "",
                "[]",
                false,
                true,
            )
            .expect("create web notes bot");
        db.create_or_upsert_mini_app_with_options(
            online_only_bot.bot_user_id,
            "web_notes_bot",
            "notes",
            "Web Notes",
            "Online-only web app",
            "productivity",
            "📝",
            Some("https://notes.example.com/app"),
            "{}",
            true,
            true,
            false,
            "",
            "",
            None,
            false,
        )
        .expect("seed online-only miniapp");

        let chat = db
            .create_chat_with_creator(
                UserId(uid),
                "Plugin Tab Chat",
                &[UserId(flagship_bot.bot_user_id as u64)],
                1_700_000_000_000,
            )
            .expect("create chat");
        let test_chat_id = chat.chat_id.0;

        let gateway_hub = Arc::new(GatewayHub::new());
        let (ws_tx, mut ws_rx) = tokio::sync::mpsc::unbounded_channel();
        gateway_hub.register(UserId(uid), ws_tx);

        let webmcp_broker = Arc::new(MiniAppWebMcpBroker::new(
            Arc::downgrade(&gateway_hub),
            Arc::new(OnceLock::new()),
        ));
        let bridge = build_test_bridge(db, &gateway_hub, &webmcp_broker);
        let caller = PlatformImCaller {
            user_id: Some(uid),
            chat_id: Some(test_chat_id),
            bot_id: Some(flagship_bot.bot_user_id),
            bound_agent_id: None,
            session_id: "sess_plugin_tabs".to_string(),
        };

        // 1. `kind: "plugin"` returns only apps with offline .fapp plugins, while `kind: "miniapp"`
        //    returns online Web Apps with `available_kinds`.
        let plugins_only = bridge
            .execute_im_tool(
                "webmcp_list_miniapps",
                &json!({ "kind": "plugin" }),
                caller.clone(),
            )
            .await
            .expect("list plugins only");
        assert_eq!(plugins_only["count"], 1);
        assert_eq!(plugins_only["miniapps"][0]["bot_username"], "fabushi_bot");
        assert_eq!(
            plugins_only["miniapps"][0]["available_kinds"],
            json!(["miniapp", "plugin"])
        );

        let miniapps_only = bridge
            .execute_im_tool(
                "webmcp_list_miniapps",
                &json!({ "kind": "miniapp" }),
                caller.clone(),
            )
            .await
            .expect("list miniapps only");
        assert_eq!(miniapps_only["count"], 2);

        // 2. `webmcp_tabs` sends `manage_tabs` command through broker and returns tabs + tab_id.
        let broker_for_tabs = Arc::clone(&webmcp_broker);
        let responder = tokio::spawn(async move {
            let mut seen_cmds = Vec::new();
            while let Some(frame) = ws_rx.recv().await {
                if let WsServerFrame::Update(UpdateEvent::MiniAppWebMcpCommand(cmd)) = frame {
                    let req_id = cmd.request_id.clone();
                    let op = cmd.operation.clone();
                    seen_cmds.push(cmd);
                    let resp = if op == "manage_tabs" {
                        MiniAppWebMcpResponse {
                            request_id: req_id,
                            ok: true,
                            result: json!({
                                "action": "list",
                                "active_tab_id": "tab_online_1",
                                "count": 2,
                                "tabs": [
                                    { "tab_id": "tab_online_1", "kind": "miniapp", "runtime_mode": "online_web" },
                                    { "tab_id": "tab_plugin_2", "kind": "plugin", "runtime_mode": "offline_fapp" }
                                ]
                            }),
                            tab_id: Some("tab_online_1".to_string()),
                            ..Default::default()
                        }
                    } else {
                        MiniAppWebMcpResponse {
                            request_id: req_id,
                            ok: true,
                            result: json!({ "launched": true }),
                            tab_id: Some("tab_plugin_3".to_string()),
                            app_ready: true,
                            ..Default::default()
                        }
                    };
                    assert!(broker_for_tabs.resolve_rpc_response(UserId(uid), resp));
                    if seen_cmds.len() == 2 {
                        break;
                    }
                }
            }
            seen_cmds
        });

        let tabs_res = bridge
            .execute_im_tool(
                "webmcp_tabs",
                &json!({ "action": "list" }),
                caller.clone(),
            )
            .await
            .expect("webmcp_tabs list");
        assert_eq!(tabs_res["success"], true);
        assert_eq!(tabs_res["active_tab_id"], "tab_online_1");
        assert_eq!(tabs_res["count"], 2);
        assert_eq!(tabs_res["tabs"].as_array().map(Vec::len), Some(2));

        // 3. `launch_miniapp` forwards `kind`, `open_in`, `tab_id`, and `explicit_launch: true`.
        let launch_res = bridge
            .execute_im_tool(
                "launch_miniapp",
                &json!({
                    "bot_username": "fabushi_bot",
                    "short_name": "fabushi",
                    "kind": "plugin",
                    "open_in": "new_tab"
                }),
                caller,
            )
            .await
            .expect("launch plugin in new tab");
        assert_eq!(launch_res["success"], true);
        assert_eq!(launch_res["tab_id"], "tab_plugin_3");
        assert_eq!(launch_res["kind"], "plugin");
        assert_eq!(launch_res["open_in"], "new_tab");

        let seen = responder.await.expect("responder join");
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].operation, "manage_tabs");
        assert_eq!(seen[0].chat_id, test_chat_id);
        assert_eq!(seen[1].operation, "discover");
        assert_eq!(seen[1].arguments["tab_kind"], "plugin");
        assert_eq!(seen[1].arguments["open_in"], "new_tab");
        assert_eq!(seen[1].arguments["explicit_launch"], true);
        assert_eq!(seen[1].arguments["launch_mode"], "offline");
    }
}
