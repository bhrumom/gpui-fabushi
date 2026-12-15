use crate::auth::session_manager::{AuthError, SessionManager};
use crate::config::ServerConfig;
use crate::ws::GatewayHub;
use crate::ws::gateway_hub::handle_ws_socket_with_session_and_device_weak;
use axum::{
    Json, Router,
    body::Bytes,
    extract::{FromRequestParts, Path, Query, State, WebSocketUpgrade},
    http::{HeaderMap, StatusCode, header, request::Parts},
    response::{IntoResponse, Response},
    routing::{delete, get, patch, post, put},
};
use chrono::Utc;
use gpui_telegram_core::auth::SessionToken;
use gpui_telegram_core::types::{ChatId, MsgId, PeerId, TopicId, UserId};
use gpui_telegram_proto::message::{MessageContent, MessageItem};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Arc;
use tower_http::compression::CompressionLayer;
use tower_http::cors::CorsLayer;
use tower_http::trace::TraceLayer;
use uuid::Uuid;

struct AppShutdownGuard {
    gateway_hub: std::sync::Weak<GatewayHub>,
    bot_event_hub: std::sync::Weak<crate::ws::bot_event_hub::BotEventHub>,
    workflow_service: std::sync::Weak<fabushi_harness::FabushiWorkflowService>,
    feed_service: std::sync::Weak<fabushi_harness::feed::FabushiFeedService>,
    atproto_relay: atproto_relay::RelayService,
}

impl Drop for AppShutdownGuard {
    fn drop(&mut self) {
        if let Some(hub) = self.gateway_hub.upgrade() {
            hub.shutdown();
        }
        if let Some(bot_hub) = self.bot_event_hub.upgrade() {
            bot_hub.shutdown_all();
        }
        if let Some(feed) = self.feed_service.upgrade() {
            feed.clear_driver();
        }
        if let Some(wf) = self.workflow_service.upgrade() {
            if let Ok(rt) = tokio::runtime::Handle::try_current() {
                rt.spawn(async move {
                    wf.shutdown().await;
                });
            }
        }
        self.atproto_relay.shutdown();
    }
}

/// Bounded in-memory idempotency cache mapping `(creator_user_id, client_nonce)` -> `ChatId`
/// so retried `POST /api/v1/chats/create` calls return the already-created room instead of
/// spawning duplicate groups.
#[derive(Debug)]
pub struct ChatCreateIdempotencyCache {
    entries: HashMap<(UserId, String), ChatId>,
    order: std::collections::VecDeque<(UserId, String)>,
    max_entries: usize,
}

impl Default for ChatCreateIdempotencyCache {
    fn default() -> Self {
        Self::new(4096)
    }
}

impl ChatCreateIdempotencyCache {
    pub fn new(max_entries: usize) -> Self {
        Self {
            entries: HashMap::new(),
            order: std::collections::VecDeque::new(),
            max_entries: max_entries.max(16),
        }
    }

    pub fn get(&self, creator_id: UserId, nonce: &str) -> Option<ChatId> {
        self.entries.get(&(creator_id, nonce.to_string())).copied()
    }

    pub fn insert(&mut self, creator_id: UserId, nonce: String, chat_id: ChatId) {
        let key = (creator_id, nonce);
        if self.entries.insert(key.clone(), chat_id).is_none() {
            self.order.push_back(key);
            while self.order.len() > self.max_entries {
                if let Some(evicted) = self.order.pop_front() {
                    self.entries.remove(&evicted);
                }
            }
        }
    }

    pub fn remove(&mut self, creator_id: UserId, nonce: &str) -> Option<ChatId> {
        self.entries.remove(&(creator_id, nonce.to_string()))
    }
}

/// Per-chat multi-agent coordination state (Floor Control, 5-hop Loop Budget, Shared Workspace,
/// and recency tracking for Grok Bot two-stage `shouldReply` group gating).
#[derive(Debug, Default)]
pub struct GroupMultiAgentRoom {
    pub floor: gpui_telegram_agent::FloorControlQueue,
    pub loop_budget: gpui_telegram_agent::LoopBudget,
    pub workspace: gpui_telegram_agent::SharedGroupWorkspace,
    pub recent_speaker_bot_user_id: Option<UserId>,
    pub last_reply_by_bot_ms: HashMap<UserId, i64>,
}

impl GroupMultiAgentRoom {
    pub fn new(chat_id: ChatId) -> Self {
        Self {
            floor: gpui_telegram_agent::FloorControlQueue::new(120_000),
            loop_budget: gpui_telegram_agent::LoopBudget::new(
                gpui_telegram_agent::DEFAULT_MAX_LOOP_HOPS,
            ),
            workspace: gpui_telegram_agent::SharedGroupWorkspace::new(chat_id.0),
            recent_speaker_bot_user_id: None,
            last_reply_by_bot_ms: HashMap::new(),
        }
    }

    pub fn record_bot_reply(&mut self, bot_user_id: UserId, now_ms: i64) {
        self.recent_speaker_bot_user_id = Some(bot_user_id);
        self.last_reply_by_bot_ms.insert(bot_user_id, now_ms);
    }

    pub fn seconds_since_last_reply(&self, bot_user_id: UserId, now_ms: i64) -> Option<u64> {
        self.last_reply_by_bot_ms
            .get(&bot_user_id)
            .map(|ts| now_ms.saturating_sub(*ts).max(0) as u64 / 1000)
    }
}

/// Server-side `GroupWorkspaceBridge` binding every bot's `HermesEngine` (`group_workspace_*` tools)
/// to the canonical room `SharedGroupWorkspace` inside `AppState.multi_agent_groups` and broadcasting
/// `UpdateEvent::AgentWorkspaceUpdated` via PTS on every successful write.
pub struct ServerGroupWorkspaceBridge {
    multi_agent_groups: Arc<RwLock<HashMap<ChatId, GroupMultiAgentRoom>>>,
    pts_engine: Arc<crate::sync::pts_engine::PtsEngine>,
    gateway_hub: std::sync::Weak<GatewayHub>,
}

impl ServerGroupWorkspaceBridge {
    pub fn new(
        multi_agent_groups: Arc<RwLock<HashMap<ChatId, GroupMultiAgentRoom>>>,
        pts_engine: Arc<crate::sync::pts_engine::PtsEngine>,
        gateway_hub: std::sync::Weak<GatewayHub>,
    ) -> Self {
        Self {
            multi_agent_groups,
            pts_engine,
            gateway_hub,
        }
    }
}

#[async_trait::async_trait]
impl gpui_telegram_agent::GroupWorkspaceBridge for ServerGroupWorkspaceBridge {
    async fn list_keys(
        &self,
        chat_id: i64,
    ) -> Result<Vec<gpui_telegram_agent::SharedWorkspaceEntry>, String> {
        let groups = self.multi_agent_groups.read();
        Ok(groups
            .get(&ChatId(chat_id))
            .map(|r| r.workspace.list_entries())
            .unwrap_or_default())
    }

    async fn read_key(
        &self,
        chat_id: i64,
        key: &str,
    ) -> Result<Option<gpui_telegram_agent::SharedWorkspaceEntry>, String> {
        let key_trimmed = key.trim();
        if key_trimmed.is_empty() {
            return Err("Workspace key cannot be empty".into());
        }
        let groups = self.multi_agent_groups.read();
        Ok(groups
            .get(&ChatId(chat_id))
            .and_then(|r| r.workspace.get(key_trimmed).cloned()))
    }

    async fn write_key(
        &self,
        chat_id: i64,
        key: &str,
        value: Value,
        updated_by: &str,
        expected_revision: Option<u64>,
    ) -> Result<(u64, gpui_telegram_agent::SharedWorkspaceEntry), String> {
        let key_trimmed = key.trim();
        if key_trimmed.is_empty() {
            return Err("Workspace key cannot be empty".into());
        }
        let (revision, entry) = {
            let mut groups = self.multi_agent_groups.write();
            let room = groups
                .entry(ChatId(chat_id))
                .or_insert_with(|| GroupMultiAgentRoom::new(ChatId(chat_id)));
            let rev = match expected_revision {
                Some(expected) => room.workspace.set_with_expected_revision(
                    expected,
                    key_trimmed,
                    value,
                    updated_by,
                )?,
                None => room.workspace.set(key_trimmed, value, updated_by),
            };
            let entry =
                room.workspace.get(key_trimmed).cloned().ok_or_else(|| {
                    "Workspace write succeeded but entry lookup failed".to_string()
                })?;
            (rev, entry)
        };

        if let Ok((_, pts_update)) = self.pts_engine.advance_pts(
            ChatId(chat_id),
            0,
            gpui_telegram_proto::sync::UpdateEvent::AgentWorkspaceUpdated {
                chat_id: ChatId(chat_id),
                revision,
                key: entry.key.clone(),
                value: entry.value.clone(),
                updated_by: entry.updated_by.clone(),
            },
        ) {
            if let Some(hub) = self.gateway_hub.upgrade() {
                hub.broadcast_to_chat_and_members(
                    ChatId(chat_id),
                    None,
                    gpui_telegram_proto::ws::WsServerFrame::PtsPush(pts_update),
                );
            }
        }

        Ok((revision, entry))
    }
}

/// Atomic server observability counters exported via `GET /metrics`.
#[derive(Debug, Default)]
pub struct ServerMetrics {
    pub http_requests_total: std::sync::atomic::AtomicU64,
    pub rate_limited_total: std::sync::atomic::AtomicU64,
}

/// Global application state shared across HTTP and WebSocket handlers
#[derive(Clone)]
pub struct AppState {
    _shutdown_guard: Arc<AppShutdownGuard>,
    pub config: ServerConfig,
    pub metrics: Arc<ServerMetrics>,
    pub rate_limiter: Arc<crate::security::rate_limit::IpRateLimiter>,
    pub started_at: std::time::Instant,
    pub db: Arc<crate::db::ServerDatabase>,
    pub cas: Arc<crate::media::cas_store::CasStore>,
    pub pts_engine: Arc<crate::sync::pts_engine::PtsEngine>,
    pub message_pipeline: Arc<crate::messaging::pipeline::MessagePipeline>,
    pub session_manager: Arc<SessionManager>,
    pub gateway_hub: Arc<GatewayHub>,
    pub bot_event_hub: Arc<crate::ws::bot_event_hub::BotEventHub>,
    pub search_indexer: Arc<crate::search::tantivy_indexer::TantivyIndexer>,
    pub hybrid_memory: Arc<crate::search::hybrid_memory::HybridMemoryEngine>,
    pub signaling_hub: Arc<crate::webrtc::signaling_hub::SignalingHub>,
    pub group_calls: Arc<RwLock<HashMap<ChatId, crate::routes::im_parity::GroupCallRoomState>>>,
    pub pairing_requests: Arc<RwLock<HashMap<String, (UserId, i64)>>>,
    pub passkey_challenges: Arc<RwLock<HashMap<String, i64>>>,
    pub alipay_upstream_attempts: Arc<RwLock<HashMap<String, String>>>,
    pub mcp_registry: Arc<std::sync::RwLock<gpui_telegram_agent::McpRegistry>>,
    pub permission_dock: Arc<gpui_telegram_agent::ToolPermissionDock>,
    pub computer_lease_brokers:
        Arc<RwLock<HashMap<(UserId, String), gpui_telegram_agent::ComputerLeaseBroker>>>,
    pub talk_coordinator: Arc<RwLock<gpui_telegram_agent::TalkCoordinator>>,
    pub talk_sessions: Arc<RwLock<HashMap<String, gpui_telegram_agent::TalkCoordinator>>>,
    pub user_active_talk_sessions: Arc<RwLock<HashMap<UserId, String>>>,
    pub fabushi_bots: Arc<gpui_telegram_agent::fabushi_bot::FabushiBotHost>,
    pub harness: Arc<crate::harness_service::FabushiHarnessService>,
    pub user_hermes_cores:
        Arc<RwLock<HashMap<u64, Arc<gpui_telegram_agent::hermes::HermesEngine>>>>,
    pub webmcp_broker: Arc<crate::miniapp_webmcp::MiniAppWebMcpBroker>,
    pub coding_agent_broker: Arc<crate::coding_agent_broker::CodingAgentBroker>,
    pub self_weak: Arc<std::sync::OnceLock<std::sync::Weak<AppState>>>,
    pub computers: Arc<crate::routes::computers::ComputerControlService>,
    pub tailnet: Arc<crate::routes::tailnet::TailnetCoordService>,
    pub task_registry:
        Arc<tokio::sync::RwLock<HashMap<String, gpui_telegram_agent::tasks::TaskFsm>>>,
    pub approval_gates:
        Arc<tokio::sync::RwLock<HashMap<String, gpui_telegram_agent::tasks::ApprovalGate>>>,
    pub action_registry: Arc<gpui_telegram_core::action_bus::ActionRegistry>,
    pub event_bus: Arc<dyn crate::bus::CrossNodeEventBus>,
    pub push_hub: Arc<crate::push::PushGatewayHub>,
    pub session_store: Arc<crate::auth::session_store::PersistentSessionStore>,
    pub action_approval_secret: [u8; 32],
    pub kdf_fake_salt_secret: [u8; 32],
    pub miniapp_identity_secret: [u8; 32],
    pub multi_agent_groups: Arc<RwLock<HashMap<ChatId, GroupMultiAgentRoom>>>,
    pub chat_create_nonces: Arc<RwLock<ChatCreateIdempotencyCache>>,
    pub chat_create_nonce_gate: Arc<parking_lot::Mutex<()>>,
    pub agent_capability_key: Arc<ed25519_dalek::SigningKey>,
    pub update_relay: Arc<crate::routes::updates::UpdateRelayState>,
    pub mcp_oauth_state: Arc<crate::routes::mcp_oauth::McpOAuthRuntimeState>,
    pub remote_sessions: Arc<crate::routes::remote_assist::RemoteSessionRegistry>,
    pub mcp_sessions: Arc<crate::routes::official_mcp::McpSessionRegistry>,
    pub community_search_indexer: Arc<gpui_telegram_community::CommunitySearchIndexer>,
    pub community_bot_guard: Arc<gpui_telegram_community::BotLoopGuard>,
    pub community_ticker_started: Arc<std::sync::atomic::AtomicBool>,
    harness_workspace_root: std::path::PathBuf,
    pub marketplace_oauth_broker: Arc<crate::routes::marketplace::MarketplaceOAuthBroker>,
    pub atproto: Arc<crate::atproto_bridge::AtprotoStack>,
    pub billing_actor_signer: Arc<fabushi_subscription::actor_jwt::ActorJwtSigner>,
    pub hosted_upstream_health: Arc<fabushi_subscription::routing::UpstreamHealthTracker>,
    pub billing_sweeper_started: Arc<std::sync::atomic::AtomicBool>,
    pub oauth_attempts: Arc<fabushi_harness::gateway::OAuthAttemptManager>,
    pub wellknown_registry: Arc<fabushi_harness::gateway::WellKnownRegistry>,
    pub integrations_runtime: Arc<crate::routes::integrations_api::IntegrationsRuntime>,
    pub opencode_runtime: Arc<crate::routes::hermes_opencode::OpenCodeHttpRuntime>,
    pub extension_hub: Arc<bot_browser::ExtensionHub>,
    pub extension_sign_in_limiter: Arc<crate::routes::extension_sign_in::ExtensionSignInLimiter>,
    pub fabushi_miniapp_storage: Arc<fabushi_miniapp::storage::MiniAppStorage>,
    pub market_worlds_dir: Option<std::path::PathBuf>,
}

/// Resolves the directory containing compiled `.fworld` v2 bundles and `manifest.json`.
///
/// Precedence:
/// 1. `FABUSHI_MARKET_WORLDS_DIR` env var (always honored when set, including in-memory test mode)
/// 2. `/opt/fabushi/market_worlds` (Cloud VM deployment path)
/// 3. `./assets/market_worlds` (workspace / source checkout)
/// 4. `<exe_dir>/market_worlds` and `<exe_dir>/assets/market_worlds`
pub fn resolve_market_worlds_dir(in_memory: bool) -> Option<std::path::PathBuf> {
    if let Ok(raw) = std::env::var("FABUSHI_MARKET_WORLDS_DIR") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let p = std::path::PathBuf::from(trimmed);
            if p.is_dir() {
                return Some(p);
            }
        }
    }
    if in_memory {
        return None;
    }
    let mut candidates = vec![
        std::path::PathBuf::from("/opt/fabushi/market_worlds"),
        std::path::PathBuf::from("assets/market_worlds"),
    ];
    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            candidates.push(exe_dir.join("market_worlds"));
            candidates.push(exe_dir.join("assets").join("market_worlds"));
        }
    }
    candidates.into_iter().find(|p| p.is_dir())
}

impl Default for AppState {
    fn default() -> Self {
        Self::new(ServerConfig::default())
    }
}

impl AppState {
    pub fn new(config: ServerConfig) -> Self {
        let db = Arc::new(Self::open_database(&config));
        Self::with_db(config, db)
    }

    pub fn try_new(config: ServerConfig) -> Result<Self, String> {
        let db = if config.is_in_memory() {
            crate::db::ServerDatabase::open_in_memory().map_err(|e| e.to_string())?
        } else {
            let path = config.resolve_db_path();
            if path.trim().is_empty() {
                return Err(
                    "Empty SQLite database path is not permitted in file-backed mode".into(),
                );
            }
            crate::db::ServerDatabase::open(&path)
                .map_err(|e| format!("Failed to open SQLite database at '{}': {}", path, e))?
        };
        Self::try_with_db(config, Arc::new(db))
    }

    pub fn fabushi_core(&self) -> Arc<gpui_telegram_agent::hermes::HermesEngine> {
        self.fabushi_bots.core_engine()
    }

    /// Canonical fallible accessor returning a strictly account-isolated Fabushi agent core
    /// for `user_id`, returning HTTP 503 on initialization failure instead of panicking.
    pub fn try_harness_agent_for_user(
        &self,
        user_id: UserId,
    ) -> Result<Arc<gpui_telegram_agent::hermes::HermesEngine>, Response> {
        let engine = self.harness.try_agent_for_user(
            user_id,
            &self.config.default_agent_model,
            self.computers.clone(),
            self.db.clone(),
            Arc::clone(&self.permission_dock),
            Arc::clone(&self.mcp_registry),
        )?;
        engine.share_user_providers_from(&self.fabushi_core());
        crate::routes::hermes::ensure_cloud_miniapp_studio_bridge_if_absent(self, &engine, user_id);
        Ok(engine)
    }

    /// Canonical accessor returning a strictly account-isolated Fabushi workspace context
    /// keyed by `user_id`, propagating HTTP 500 on initialization error.
    pub fn try_harness_workspace_for_user(
        &self,
        user_id: UserId,
    ) -> Result<Arc<crate::harness_service::FabushiUserWorkspace>, Response> {
        self.harness.try_workspace_for_user(
            user_id,
            self.config.normalized_public_base_url(),
            Some(&self.harness_workspace_root),
        )
    }

    pub fn register_harness_webhook_owner(&self, hook_id: impl Into<String>, user_id: UserId) {
        self.harness.register_webhook_owner(hook_id, user_id);
    }

    pub fn resolve_harness_workspace_for_webhook(
        &self,
        hook_id: &str,
        opt_user_id: Option<UserId>,
    ) -> Option<Arc<crate::harness_service::FabushiUserWorkspace>> {
        self.harness.resolve_workspace_for_webhook(
            hook_id,
            opt_user_id,
            self.config.normalized_public_base_url(),
            Some(&self.harness_workspace_root),
        )
    }

    pub fn acp_runner(&self) -> Arc<gpui_telegram_agent::acp::AcpRunner> {
        self.fabushi_bots.acp_runner()
    }

    pub fn with_db(config: ServerConfig, db: Arc<crate::db::ServerDatabase>) -> Self {
        Self::try_with_db(config, db).expect("Failed to initialize AppState")
    }

    pub fn try_with_db(
        mut config: ServerConfig,
        db: Arc<crate::db::ServerDatabase>,
    ) -> Result<Self, String> {
        db.billing_ensure_schema_extensions()
            .map_err(|e| format!("Failed ensuring billing v2.14.0 schema extensions: {e}"))?;
        if std::env::var("GPUI_OFFLINE_TEST").as_deref() == Ok("1") {
            config.allow_deterministic_bot_fallback = true;
        }
        let session_manager = Arc::new(SessionManager::new());
        let gateway_hub = Arc::new(GatewayHub::new());

        // Monotonically align human user_id with SQLite database (keep bots >= 500_000 separate)
        if let Ok(max_id) = db.get_max_human_user_id() {
            session_manager.set_next_user_id(std::cmp::max(100_001, max_id + 1));
        }

        // Wire disconnection signal from session manager to gateway hub (weak ref to avoid Arc cycles)
        let hub_weak = Arc::downgrade(&gateway_hub);
        session_manager.set_disconnect_notifier(Arc::new(move |user_id| {
            if let Some(hub) = hub_weak.upgrade() {
                hub.disconnect_user(user_id);
            }
        }));

        // Evict in-memory session cache when cluster-wide SessionRevoked arrives (weak ref to avoid Arc cycles)
        let sm_revoke = Arc::downgrade(&session_manager);
        gateway_hub.set_session_revoked_handler(Arc::new(move |_user_id, session_id| {
            if let Some(sm) = sm_revoke.upgrade() {
                sm.revoke_session(session_id);
            }
        }));

        let computer_key_dir = {
            let p = std::path::PathBuf::from(config.media_storage_path.trim());
            (!p.as_os_str().is_empty()).then_some(p)
        };
        let computers = Arc::new(
            crate::routes::computers::ComputerControlService::new_with_data_dir(
                db.clone(),
                computer_key_dir.as_deref(),
            )
            .map_err(|e| e.to_string())?,
        );
        computers.set_ssrf_allow_private_nets(config.ssrf_allow_private_nets);
        let tailnet = Arc::new(crate::routes::tailnet::TailnetCoordService::new(db.clone()));
        computers.set_tailnet_service(tailnet.clone());
        computers.set_gateway_hub(Arc::clone(&gateway_hub));

        let fabushi_bots = if config.is_in_memory() {
            Arc::new(
                gpui_telegram_agent::fabushi_bot::FabushiBotHost::new_unified_ephemeral(
                    &config.default_agent_model,
                )
                .expect("Failed to initialize ephemeral unified FabushiBotHost"),
            )
        } else {
            let db_path = std::path::PathBuf::from(config.resolve_db_path());
            let parent = db_path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| std::path::Path::new("."));
            let agents_dir = parent.join("fabushi_agents");
            let legacy_hermes_dir = parent.join("hermes");
            let core_workspace = agents_dir
                .join(gpui_telegram_agent::fabushi_bot::OFFICIAL_DEFAULT_AGENT_ID)
                .join("workspace");
            let core_cfg = gpui_telegram_agent::hermes::HermesEngineConfig {
                workspace_root: core_workspace,
                data_dir: None,
                default_model: config.default_agent_model.clone(),
                ..Default::default()
            };
            let host = gpui_telegram_agent::fabushi_bot::FabushiBotHost::new_unified(
                agents_dir,
                core_cfg,
                Some(&legacy_hermes_dir),
            )
            .unwrap_or_else(|err| {
                tracing::warn!("Falling back to ephemeral FabushiBotHost: {}", err);
                gpui_telegram_agent::fabushi_bot::FabushiBotHost::new_unified_ephemeral(
                    &config.default_agent_model,
                )
                .expect("Failed to initialize ephemeral unified FabushiBotHost")
            });
            Arc::new(host)
        };
        fabushi_bots.set_computer_provider(computers.clone());
        let self_weak: Arc<std::sync::OnceLock<std::sync::Weak<AppState>>> =
            Arc::new(std::sync::OnceLock::new());

        let provider_snap = fabushi_bots.core_engine().providers().snapshot();
        let active_api_mode = provider_snap
            .providers
            .get(&provider_snap.active_provider_id)
            .map(|p| p.api_mode.as_str())
            .unwrap_or("local_hermes");
        tracing::info!(
            active_provider = %provider_snap.active_provider_id,
            default_model = %provider_snap.active_model,
            api_mode = %active_api_mode,
            allow_local_fallback = provider_snap.allow_local_fallback,
            configured_providers = provider_snap.providers.len(),
            "Fabushi Agent provider router initialized"
        );

        let mut hydrated_tasks = HashMap::new();
        if let Ok(rows) = db.load_acp_tasks() {
            for (task_id, val) in rows {
                if let Ok(task) = serde_json::from_value::<gpui_telegram_agent::tasks::TaskFsm>(val)
                {
                    hydrated_tasks.insert(task_id, task);
                }
            }
        }
        let mut hydrated_gates = HashMap::new();
        if let Ok(rows) = db.load_approval_gates() {
            for (gate_id, val) in rows {
                if let Ok(gate) =
                    serde_json::from_value::<gpui_telegram_agent::tasks::ApprovalGate>(val)
                {
                    hydrated_gates.insert(gate_id, gate);
                }
            }
        }
        let task_registry = Arc::new(tokio::sync::RwLock::new(hydrated_tasks));
        let approval_gates = Arc::new(tokio::sync::RwLock::new(hydrated_gates));

        let mut hydrated_mcp = gpui_telegram_agent::McpRegistry::new();
        if let Ok(rows) = db.load_mcp_servers() {
            for (_sid, _name, _ep, _st, tools_val) in rows {
                if let Ok(defs) =
                    serde_json::from_value::<Vec<gpui_telegram_agent::McpToolDefinition>>(tools_val)
                {
                    for def in defs {
                        hydrated_mcp.register(def);
                    }
                }
            }
        }

        let cas = if config.is_in_memory() && config.media_storage_path == "data/media" {
            Arc::new(
                crate::media::cas_store::CasStore::temp("inmem")
                    .expect("Failed to initialize isolated temporary CAS directory"),
            )
        } else {
            Arc::new(crate::media::cas_store::CasStore::new(
                &config.media_storage_path,
            ))
        };

        let search_indexer = if config.is_in_memory() {
            Arc::new(
                crate::search::tantivy_indexer::TantivyIndexer::in_ram()
                    .expect("Failed to initialize in-memory Tantivy index"),
            )
        } else {
            let idx_path =
                std::path::PathBuf::from(config.resolve_db_path()).with_extension("tantivy");
            Arc::new(
                crate::search::tantivy_indexer::TantivyIndexer::open_or_create(&idx_path)
                    .unwrap_or_else(|e| {
                        panic!(
                            "Failed to open Tantivy search index at '{}': {}",
                            idx_path.display(),
                            e
                        )
                    }),
            )
        };
        if search_indexer.doc_count() == 0 {
            if let Ok(recent) = db.list_recent_messages_for_search(2000) {
                if !recent.is_empty() {
                    let docs: Vec<crate::search::schema::SearchDocument> = recent
                        .into_iter()
                        .map(|(mid, cid, sid, date_ms, text, media_type)| {
                            crate::search::schema::SearchDocument::new(
                                mid.to_string(),
                                cid.to_string(),
                                sid.to_string(),
                                date_ms,
                                text,
                                media_type,
                            )
                        })
                        .collect();
                    if let Ok(handle) = tokio::runtime::Handle::try_current() {
                        let indexer_weak = Arc::downgrade(&search_indexer);
                        handle.spawn(async move {
                            for doc in docs {
                                let Some(idx) = indexer_weak.upgrade() else {
                                    return;
                                };
                                if idx.index_message(doc).await.is_err() {
                                    return;
                                }
                            }
                            if let Some(idx) = indexer_weak.upgrade() {
                                let _ = idx.commit().await;
                            }
                        });
                    } else {
                        for doc in docs {
                            let _ = search_indexer.index_message_sync(doc);
                        }
                        search_indexer.commit_nonblocking();
                    }
                }
            }
        }
        let _ = db.purge_legacy_builtin_sticker_gif_catalog();
        let _ = db.seed_botfather_and_flagship_apps();
        let miniapp_identity_secret = init_miniapp_identity_secret(&db)?;
        if let Err(err) = db.seed_flagship_fapp_if_absent() {
            tracing::warn!("seed_flagship_fapp_if_absent failed: {}", err);
        }
        if let Some(market_dir) =
            crate::db::fapp_store::resolve_market_plugins_dir(config.is_in_memory())
        {
            match db.seed_market_plugins_dir_if_absent(&market_dir) {
                Ok(report) => {
                    tracing::info!(
                        dir = %report.dir,
                        scanned = report.scanned,
                        inserted = report.inserted,
                        updated = report.updated,
                        skipped = report.skipped,
                        failed = report.failed.len(),
                        "Seeded Fabushi Plugin Market .fapp packages into SQLite"
                    );
                    if !report.failed.is_empty() {
                        tracing::warn!(
                            dir = %report.dir,
                            failures = ?report.failed,
                            "Some market plugin packages failed seeding verification"
                        );
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        dir = %market_dir.display(),
                        error = %err,
                        "seed_market_plugins_dir_if_absent failed"
                    );
                }
            }
        }
        if let Err(err) =
            db.seed_flagship_official_merchant_and_credentials(&miniapp_identity_secret)
        {
            tracing::warn!(
                "seed_flagship_official_merchant_and_credentials failed: {}",
                err
            );
        }
        let fabushi_miniapp_storage = Arc::new(
            crate::routes::fabushi_miniapp_mount::open_fabushi_miniapp_storage(&config)?,
        );
        match db.publish_openbot_marketplace_catalog() {
            Ok((apps, agents, skills)) => {
                tracing::info!(
                    apps,
                    agents,
                    skills,
                    "Published authentic Fabushi Marketplace catalog into SQLite"
                );
            }
            Err(err) => {
                tracing::warn!("publish_openbot_marketplace_catalog failed: {}", err);
            }
        }
        let _ = ensure_default_ai_bot(&db);
        let _ = ensure_creator_studio_bot(&db);
        let _ = ensure_moderation_reviewer_bot(&db);

        // Idempotently purge any legacy starter fake/seed Community rows while preserving all real user data
        let purged_community_seed_rows = match db
            .pool()
            .with_transaction(gpui_telegram_community::store::ops::purge_starter_seed_data_tx)
        {
            Ok(count) => count,
            Err(err) => {
                tracing::warn!("Community purge_starter_seed_data_tx failed: {}", err);
                0
            }
        };

        // Dedicated Tantivy BM25 Community search index (`<db_path>.community.idx` on disk; in_ram otherwise)
        let community_search_indexer = if config.is_in_memory() || db.pool().path().is_none() {
            Arc::new(
                gpui_telegram_community::CommunitySearchIndexer::in_ram()
                    .expect("Failed to initialize in-RAM CommunitySearchIndexer"),
            )
        } else {
            let mut idx_os = std::path::PathBuf::from(config.resolve_db_path()).into_os_string();
            idx_os.push(".community.idx");
            let idx_path = std::path::PathBuf::from(idx_os);
            Arc::new(
                gpui_telegram_community::CommunitySearchIndexer::open_or_create(&idx_path)
                    .unwrap_or_else(|e| {
                        panic!(
                            "Failed to open CommunitySearchIndexer at '{}': {}",
                            idx_path.display(),
                            e
                        )
                    }),
            )
        };
        if purged_community_seed_rows > 0 && community_search_indexer.doc_count() > 0 {
            for idx in 1..=30 {
                let _ = community_search_indexer.delete_post(&format!("seed_post_{idx:02}"));
            }
            let _ = community_search_indexer.commit();
        }
        if community_search_indexer.doc_count() == 0 {
            let posts_res = db.pool().with_reader(|conn| {
                let mut stmt = conn
                    .prepare(
                        "SELECT post_id FROM community_posts
                         WHERE status = 'published' AND is_removed = 0
                         ORDER BY created_at_ms DESC LIMIT 5000",
                    )
                    .map_err(|e| {
                        gpui_telegram_core::error::TelegramError::Database(e.to_string())
                    })?;
                let ids: Vec<String> = stmt
                    .query_map([], |r| r.get::<_, String>(0))
                    .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))?
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .map_err(|e| {
                        gpui_telegram_core::error::TelegramError::Database(e.to_string())
                    })?;
                let mut posts = Vec::with_capacity(ids.len());
                for pid in ids {
                    if let Some(p) =
                        gpui_telegram_community::store::ops::get_post_conn(conn, &pid, None)?
                    {
                        posts.push(p);
                    }
                }
                Ok(posts)
            });
            if let Ok(posts) = posts_res {
                if !posts.is_empty() {
                    for p in &posts {
                        let _ = community_search_indexer.index_post(p);
                    }
                    let _ = community_search_indexer.commit();
                }
            }
        }
        let community_bot_guard = Arc::new(gpui_telegram_community::BotLoopGuard::default());
        let community_ticker_started = Arc::new(std::sync::atomic::AtomicBool::new(false));

        let signaling_hub = Arc::new(crate::webrtc::signaling_hub::SignalingHub::new());
        let pts_engine = Arc::new(crate::sync::pts_engine::PtsEngine::new(db.clone()));
        let dedup = crate::messaging::dedup::MessageNonceDedup::default();
        let message_pipeline = Arc::new(crate::messaging::pipeline::MessagePipeline::new(
            dedup,
            (*pts_engine).clone(),
        ));
        let hybrid_memory = Arc::new(
            crate::search::hybrid_memory::HybridMemoryEngine::with_db_and_tantivy(
                db.clone(),
                Arc::downgrade(&search_indexer),
            ),
        );
        let webmcp_broker = Arc::new(crate::miniapp_webmcp::MiniAppWebMcpBroker::new(
            Arc::downgrade(&gateway_hub),
            self_weak.clone(),
        ));
        let coding_agent_broker = Arc::new(crate::coding_agent_broker::CodingAgentBroker::new(
            Arc::downgrade(&gateway_hub),
            self_weak.clone(),
        ));
        let im_bridge = Arc::new(
            crate::hermes_im_bridge::ServerPlatformImBridge::new(
                db.clone(),
                message_pipeline.clone(),
                pts_engine.clone(),
                Arc::downgrade(&gateway_hub),
                Arc::downgrade(&search_indexer),
                Arc::downgrade(&hybrid_memory),
                Arc::downgrade(&webmcp_broker),
                Arc::downgrade(&community_search_indexer),
                Arc::downgrade(&community_bot_guard),
                self_weak.clone(),
            )
            .with_cas(Arc::downgrade(&cas)),
        );
        fabushi_bots.set_platform_im_bridge(im_bridge);
        fabushi_bots.set_agentic_backend(db.clone());
        gateway_hub.set_pipeline(message_pipeline.clone(), db.clone());
        gateway_hub.set_search_indexer(search_indexer.clone());
        gateway_hub.set_signaling_hub(signaling_hub.clone());
        gateway_hub.set_webmcp_broker(webmcp_broker.clone());
        gateway_hub.set_coding_agent_broker(coding_agent_broker.clone());
        {
            let db_w = Arc::downgrade(&db);
            let pipe_w = Arc::downgrade(&message_pipeline);
            let hub_w = Arc::downgrade(&gateway_hub);
            let idx_w = Arc::downgrade(&search_indexer);
            gateway_hub.set_on_user_online_handler(Arc::new(move |online_uid| {
                if let Ok(rt) = tokio::runtime::Handle::try_current() {
                    let (db_w, pipe_w, hub_w, idx_w) =
                        (db_w.clone(), pipe_w.clone(), hub_w.clone(), idx_w.clone());
                    rt.spawn(async move {
                        if let (Some(db), Some(pipe), Some(hub)) =
                            (db_w.upgrade(), pipe_w.upgrade(), hub_w.upgrade())
                        {
                            let idx = idx_w.upgrade();
                            let _ = crate::messaging::workers::dispatch_send_when_online_for_user(
                                &db,
                                &pipe,
                                &hub,
                                idx.as_deref(),
                                online_uid,
                            )
                            .await;
                        }
                    });
                }
            }));
        }
        {
            let state_weak_ws = self_weak.clone();
            gateway_hub.set_message_sent_handler(Arc::new(
                move |chat_id,
                      sender_id,
                      msg_id,
                      text_preview,
                      reply_to,
                      topic_id,
                      date_ms,
                      skip_server_bot_reply| {
                    let Some(state_bg) = state_weak_ws.get().and_then(|w| w.upgrade()) else {
                        return;
                    };
                    crate::routes::telegram_bot_api::record_incoming_user_message_for_bot(
                        &state_bg,
                        chat_id,
                        sender_id,
                        msg_id,
                        &text_preview,
                        reply_to,
                        topic_id,
                        date_ms,
                        false,
                    );
                    if !skip_server_bot_reply {
                        let targets = detect_target_bots_in_chat(
                            &state_bg,
                            chat_id,
                            sender_id,
                            &text_preview,
                            reply_to,
                        );
                        let has_ai_target = targets.iter().any(|buid| {
                            !state_bg
                                .db
                                .get_bot_by_user_id(buid.0 as i64)
                                .ok()
                                .flatten()
                                .is_some_and(|b| b.is_standard_bot)
                        });
                        if has_ai_target {
                            tokio::spawn(async move {
                                maybe_trigger_bot_reply_with_media(
                                    &state_bg,
                                    chat_id,
                                    sender_id,
                                    &text_preview,
                                    reply_to,
                                    topic_id,
                                    None,
                                    Some(msg_id),
                                    None,
                                )
                                .await;
                            });
                        }
                    }
                },
            ));
        }

        let multi_agent_groups: Arc<RwLock<HashMap<ChatId, GroupMultiAgentRoom>>> =
            Arc::new(RwLock::new(HashMap::new()));
        let permission_dock = Arc::new(gpui_telegram_agent::ToolPermissionDock::new());
        let group_workspace_bridge = Arc::new(ServerGroupWorkspaceBridge::new(
            Arc::clone(&multi_agent_groups),
            Arc::clone(&pts_engine),
            Arc::downgrade(&gateway_hub),
        ));
        let mcp_registry = Arc::new(std::sync::RwLock::new(hydrated_mcp));
        let hydrated_live_conns =
            crate::routes::marketplace::hydrate_marketplace_connections_into_mcp_registry_with_ssrf(
                &db,
                &mcp_registry,
                config.ssrf_allow_private_nets,
            );
        if hydrated_live_conns > 0 {
            tracing::info!(
                connections = hydrated_live_conns,
                "Hydrated live Marketplace connector & MCP handlers into shared McpRegistry"
            );
        }
        fabushi_bots.set_group_workspace_bridge(group_workspace_bridge);
        fabushi_bots.set_permission_dock(Arc::clone(&permission_dock));
        fabushi_bots.set_mcp_registry(Arc::clone(&mcp_registry));
        fabushi_bots
            .core_engine()
            .providers()
            .set_multi_tenant_server_mode(true);

        let teammate_bridge = Arc::new(ServerFabushiTeammateBridge {
            db: db.clone(),
            fabushi_bots: Arc::downgrade(&fabushi_bots),
            state_weak: self_weak.clone(),
        });
        fabushi_bots.set_teammate_handler(teammate_bridge);
        hydrate_all_fabushi_bots(&db, &fabushi_bots);

        if let Ok(rt_handle) = tokio::runtime::Handle::try_current() {
            let fabushi_weak = Arc::downgrade(&fabushi_bots);
            let db_weak = Arc::downgrade(&db);
            let pipeline_weak = Arc::downgrade(&message_pipeline);
            let hub_weak = Arc::downgrade(&gateway_hub);
            let search_weak = Arc::downgrade(&search_indexer);
            rt_handle.spawn(async move {
                let mut ticker = tokio::time::interval(std::time::Duration::from_secs(5));
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                ticker.tick().await;
                loop {
                    ticker.tick().await;
                    let Some(fabushi_bots) = fabushi_weak.upgrade() else {
                        return;
                    };
                    let Some(db) = db_weak.upgrade() else {
                        return;
                    };
                    let Some(pipeline) = pipeline_weak.upgrade() else {
                        return;
                    };
                    let Some(hub) = hub_weak.upgrade() else {
                        return;
                    };
                    if let Ok(purged) =
                        db.purge_expired_ttl_messages(chrono::Utc::now().timestamp_millis())
                    {
                        if !purged.is_empty() {
                            if let Some(idx) = search_weak.upgrade() {
                                for (cid, mids) in &purged {
                                    for mid in mids {
                                        idx.delete_chat_message_nonblocking(
                                            cid.0.to_string(),
                                            mid.0.to_string(),
                                        );
                                    }
                                }
                                let _ = idx.commit().await;
                            }
                            for (cid, mids) in purged {
                                let tombstone = gpui_telegram_proto::message::DeleteTombstone::new(
                                    gpui_telegram_core::types::PeerId::Chat(cid),
                                    mids,
                                    true,
                                );
                                hub.broadcast_to_chat_and_members(
                                    cid,
                                    None,
                                    gpui_telegram_proto::ws::WsServerFrame::Update(
                                        gpui_telegram_proto::sync::UpdateEvent::DeleteMessages(
                                            tombstone,
                                        ),
                                    ),
                                );
                            }
                        }
                    }

                    let idx_opt = search_weak.upgrade();
                    let _ = crate::messaging::workers::dispatch_due_scheduled_messages(
                        &db,
                        &pipeline,
                        &hub,
                        idx_opt.as_deref(),
                    )
                    .await;
                    let _ = crate::messaging::workers::auto_close_due_polls(&db, &hub).await;
                    let _ = crate::messaging::workers::cleanup_expired_stories(&db).await;

                    for (bot_uid, engine, out) in fabushi_bots.run_all_due_cron_jobs().await {
                        if out.status == "completed" {
                            if let Some(cid) = out.target_chat_id {
                                let bot_hint = engine
                                    .store()
                                    .get_cron_job(&out.job_id)
                                    .ok()
                                    .flatten()
                                    .and_then(|j| j.deliver_to)
                                    .or_else(|| bot_uid.map(|u| u.to_string()));
                                deliver_proactive_message_raw(
                                    &db,
                                    &pipeline,
                                    &hub,
                                    ChatId(cid),
                                    bot_hint.as_deref(),
                                    &out.response_text,
                                );
                            }
                        }
                    }

                    for (bot_uid, engine, hb) in fabushi_bots.tick_all_due_heartbeats().await {
                        if !hb.suppressed {
                            if let Some(cid) = hb.target_chat_id {
                                let bot_hint = engine
                                    .store()
                                    .kv_get("heartbeat", "bot_id")
                                    .ok()
                                    .flatten()
                                    .or_else(|| bot_uid.map(|u| u.to_string()));
                                deliver_proactive_message_raw(
                                    &db,
                                    &pipeline,
                                    &hub,
                                    ChatId(cid),
                                    bot_hint.as_deref(),
                                    &hb.response_text,
                                );
                            }
                        }
                    }
                }
            });
        }

        let action_registry = Arc::new(gpui_telegram_core::action_bus::ActionRegistry::new());
        let _ = action_registry.register_typed(crate::actions::ServerSendMessageAction::new(
            db.clone(),
            message_pipeline.clone(),
            gateway_hub.clone(),
            search_indexer.clone(),
        ));
        let _ = action_registry
            .register_typed(crate::actions::ServerGetChatHistoryAction::new(db.clone()));
        let _ = action_registry
            .register_typed(crate::actions::ServerListDialogsAction::new(db.clone()));
        let _ = action_registry.register_typed(crate::actions::ServerDeleteMessageAction::new(
            db.clone(),
            message_pipeline.clone(),
            gateway_hub.clone(),
            search_indexer.clone(),
        ));

        let node_id = format!("node_{}", uuid::Uuid::new_v4().simple());
        let event_bus: Arc<dyn crate::bus::CrossNodeEventBus> =
            Arc::new(crate::bus::InProcessEventBus::new(node_id));
        gateway_hub.set_event_bus(event_bus.clone());

        let push_hub = Arc::new(crate::push::PushGatewayHub::new(db.clone()));
        if config.is_in_memory() {
            push_hub
                .register_dispatcher(Arc::new(crate::push::dispatchers::MockPushDispatcher::new()));
        }
        let apns_bundle_id = std::env::var("APNS_BUNDLE_ID")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "com.ombhrum.fabushi".to_string());
        push_hub.register_dispatcher(Arc::new(crate::push::dispatchers::ApnsDispatcher::new(
            apns_bundle_id,
        )));
        push_hub.register_dispatcher(Arc::new(crate::push::dispatchers::WebPushDispatcher::new()));
        push_hub.register_dispatcher(Arc::new(crate::push::dispatchers::FcmDispatcher::new(
            "gpui-telegram",
        )));

        let session_store = Arc::new(crate::auth::session_store::PersistentSessionStore::new(
            db.pool().clone(),
        ));
        session_store.set_event_bus(event_bus.clone());

        let mut action_approval_secret = [0u8; 32];
        let u1 = Uuid::new_v4();
        let u2 = Uuid::new_v4();
        action_approval_secret[..16].copy_from_slice(u1.as_bytes());
        action_approval_secret[16..].copy_from_slice(u2.as_bytes());

        let kdf_fake_salt_secret = init_kdf_fake_salt_secret(&db);

        let agent_capability_key = Arc::new(ed25519_dalek::SigningKey::from_bytes(
            &action_approval_secret,
        ));

        let harness = Arc::new(crate::harness_service::FabushiHarnessService::initialize(
            &config,
            &db,
            Arc::clone(&fabushi_bots),
        )?);
        harness.set_workflow_event_sink(Arc::new(ServerWorkflowEventSink {
            db: Arc::downgrade(&db),
            pipeline: Arc::downgrade(&message_pipeline),
            gateway_hub: Arc::downgrade(&gateway_hub),
            fabushi_bots: Arc::downgrade(&fabushi_bots),
            harness: Arc::downgrade(&harness),
        }));
        if tokio::runtime::Handle::try_current().is_ok() {
            if let Err(err) = harness.start_workflow_scheduler() {
                tracing::warn!(
                    phase = "workflow_scheduler_startup",
                    error = %err,
                    "Failed to start FabushiWorkflowService background scheduler during AppState init"
                );
            }
        }
        let user_hermes_cores = Arc::clone(harness.user_agents());
        let harness_workspace_root = harness.workspace_root().to_path_buf();

        let bot_event_hub = Arc::new(crate::ws::bot_event_hub::BotEventHub::new());
        let atproto = Arc::new(crate::atproto_bridge::AtprotoStack::try_new(
            &config,
            db.clone(),
            session_store.clone(),
            session_manager.clone(),
        )?);

        let _shutdown_guard = Arc::new(AppShutdownGuard {
            gateway_hub: Arc::downgrade(&gateway_hub),
            bot_event_hub: Arc::downgrade(&bot_event_hub),
            workflow_service: Arc::downgrade(harness.workflow_service()),
            feed_service: Arc::downgrade(harness.feed_service()),
            atproto_relay: atproto.relay.clone(),
        });
        let metrics = Arc::new(ServerMetrics::default());
        let rate_limiter = Arc::new(crate::security::rate_limit::IpRateLimiter::new(
            config.rate_limit_rps,
            config.rate_limit_burst,
        ));
        let billing_actor_key_env = std::env::var("BILLING_ACTOR_JWT_PRIVATE_KEY").ok();
        let billing_actor_signer = Arc::new(
            fabushi_subscription::actor_jwt::ActorJwtSigner::from_pkcs8_or_generate(
                billing_actor_key_env.as_deref(),
            )
            .map_err(|e| format!("invalid BILLING_ACTOR_JWT_PRIVATE_KEY: {e}"))?,
        );
        let oauth_attempts = Arc::new(fabushi_harness::gateway::OAuthAttemptManager::new());
        let integrations_runtime =
            Arc::new(crate::routes::integrations_api::IntegrationsRuntime::new());
        if let Ok(rt_handle) = tokio::runtime::Handle::try_current() {
            let attempts_for_scrub = Arc::clone(&oauth_attempts);
            let runtime_for_scrub = Arc::clone(&integrations_runtime);
            let mut shutdown_rx = gateway_hub.subscribe_shutdown();
            rt_handle.spawn(async move {
                let mut interval = tokio::time::interval(std::time::Duration::from_millis(
                    fabushi_harness::gateway::SCRUB_INTERVAL_MS,
                ));
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                interval.tick().await;
                loop {
                    tokio::select! {
                        res = shutdown_rx.changed() => {
                            if res.is_err() || *shutdown_rx.borrow() {
                                break;
                            }
                        }
                        _ = interval.tick() => {
                            attempts_for_scrub.scrub_at(chrono::Utc::now().timestamp_millis());
                            runtime_for_scrub.prune_evicted(&attempts_for_scrub);
                        }
                    }
                }
            });
        }
        let wellknown_cache_dir = if config.is_in_memory() {
            None
        } else {
            Some(std::path::PathBuf::from(&config.media_storage_path).join("wellknown_cache"))
        };
        let wellknown_registry = Arc::new(fabushi_harness::gateway::WellKnownRegistry::new(
            wellknown_cache_dir,
        ));
        let opencode_data_root = if config.is_in_memory() {
            harness_workspace_root.join("opencode")
        } else {
            std::path::PathBuf::from(&config.media_storage_path).join("opencode")
        };
        let opencode_runtime = Arc::new(crate::routes::hermes_opencode::OpenCodeHttpRuntime::new(
            opencode_data_root,
        ));
        let remote_sessions = Arc::new(crate::routes::remote_assist::RemoteSessionRegistry::new());
        let mcp_sessions = Arc::new(crate::routes::official_mcp::McpSessionRegistry::new());
        if tokio::runtime::Handle::try_current().is_ok() {
            let weak_holder = Arc::clone(&self_weak);
            let mut reaper_shutdown = gateway_hub.subscribe_shutdown();
            tokio::spawn(async move {
                let mut interval = tokio::time::interval(std::time::Duration::from_secs(60));
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                interval.tick().await;
                loop {
                    tokio::select! {
                        _ = reaper_shutdown.changed() => {
                            if *reaper_shutdown.borrow() {
                                break;
                            }
                        }
                        _ = interval.tick() => {
                            let Some(weak_state) = weak_holder.get() else {
                                continue;
                            };
                            let Some(app_state) = weak_state.upgrade() else {
                                break;
                            };
                            let now_ms = chrono::Utc::now().timestamp_millis();
                            let _ = app_state.remote_sessions.reap_idle_sessions(
                                &app_state,
                                crate::db::remote_assist_store::REMOTE_SESSION_IDLE_TTL_MS,
                                now_ms,
                            );
                            app_state.mcp_sessions.evict_expired(now_ms);
                            app_state.signaling_hub.prune_expired_calls();
                        }
                    }
                }
            });

            // Background OAuth keep-alive worker: proactively rotates expiring 8-hour GitHub App
            // `ghu_*` tokens (~60m before expiry) and rolls forward their 6-month `ghr_*` refresh
            // tokens so connected accounts remain authorized continuously without manual re-auth.
            let gh_weak_holder = Arc::clone(&self_weak);
            let mut gh_shutdown = gateway_hub.subscribe_shutdown();
            tokio::spawn(async move {
                tokio::select! {
                    _ = gh_shutdown.changed() => {
                        if *gh_shutdown.borrow() {
                            return;
                        }
                    }
                    _ = tokio::time::sleep(std::time::Duration::from_secs(20)) => {}
                }
                let mut interval = tokio::time::interval(std::time::Duration::from_secs(600));
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                loop {
                    tokio::select! {
                        _ = gh_shutdown.changed() => {
                            if *gh_shutdown.borrow() {
                                break;
                            }
                        }
                        _ = interval.tick() => {
                            let Some(weak_state) = gh_weak_holder.get() else {
                                continue;
                            };
                            let Some(app_state) = weak_state.upgrade() else {
                                break;
                            };
                            let rotated = crate::routes::marketplace::refresh_expiring_github_connections_sweep(
                                &app_state.db,
                                &app_state.mcp_registry,
                                &app_state.mcp_sessions,
                                app_state.config.ssrf_allow_private_nets,
                                crate::routes::marketplace::GITHUB_KEEPALIVE_REFRESH_LEAD_MS,
                            )
                            .await;
                            if rotated > 0 {
                                tracing::info!(
                                    rotated_connections = rotated,
                                    "Background GitHub OAuth keep-alive rotated expiring user tokens"
                                );
                            }
                        }
                    }
                }
            });
        }

        let started_at = std::time::Instant::now();
        let market_worlds_dir = resolve_market_worlds_dir(config.is_in_memory());
        Ok(Self {
            _shutdown_guard,
            config,
            metrics,
            rate_limiter,
            started_at,
            db,
            cas,
            pts_engine,
            message_pipeline,
            session_manager,
            gateway_hub,
            bot_event_hub,
            search_indexer,
            hybrid_memory,
            signaling_hub,
            group_calls: Arc::new(RwLock::new(HashMap::new())),
            pairing_requests: Arc::new(RwLock::new(HashMap::new())),
            passkey_challenges: Arc::new(RwLock::new(HashMap::new())),
            alipay_upstream_attempts: Arc::new(RwLock::new(HashMap::new())),
            mcp_registry,
            permission_dock,
            computer_lease_brokers: Arc::new(RwLock::new(HashMap::new())),
            talk_coordinator: Arc::new(RwLock::new(gpui_telegram_agent::TalkCoordinator::new())),
            talk_sessions: Arc::new(RwLock::new(HashMap::new())),
            user_active_talk_sessions: Arc::new(RwLock::new(HashMap::new())),
            fabushi_bots,
            harness,
            user_hermes_cores,
            webmcp_broker,
            coding_agent_broker,
            self_weak,
            computers,
            tailnet,
            task_registry,
            approval_gates,
            action_registry,
            event_bus,
            push_hub,
            session_store,
            action_approval_secret,
            kdf_fake_salt_secret,
            miniapp_identity_secret,
            multi_agent_groups,
            chat_create_nonces: Arc::new(RwLock::new(ChatCreateIdempotencyCache::default())),
            chat_create_nonce_gate: Arc::new(parking_lot::Mutex::new(())),
            agent_capability_key,
            update_relay: Arc::new(crate::routes::updates::UpdateRelayState::new()),
            mcp_oauth_state: Arc::new(crate::routes::mcp_oauth::McpOAuthRuntimeState::new()),
            remote_sessions,
            mcp_sessions,
            community_search_indexer,
            community_bot_guard,
            community_ticker_started,
            harness_workspace_root,
            marketplace_oauth_broker: Arc::new(
                crate::routes::marketplace::MarketplaceOAuthBroker::new(),
            ),
            atproto,
            billing_actor_signer,
            hosted_upstream_health: Arc::new(
                fabushi_subscription::routing::UpstreamHealthTracker::new(),
            ),
            billing_sweeper_started: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            oauth_attempts,
            wellknown_registry,
            integrations_runtime,
            opencode_runtime,
            extension_hub: Arc::new(bot_browser::ExtensionHub::new()),
            extension_sign_in_limiter: Arc::new(
                crate::routes::extension_sign_in::ExtensionSignInLimiter::new(),
            ),
            fabushi_miniapp_storage,
            market_worlds_dir,
        })
    }

    pub fn set_event_bus(&mut self, bus: Arc<dyn crate::bus::CrossNodeEventBus>) {
        self.event_bus = bus.clone();
        self.gateway_hub.set_event_bus(bus.clone());
        self.session_store.set_event_bus(bus);
    }

    pub fn shutdown(&self) {
        self.gateway_hub.shutdown();
        self.bot_event_hub.shutdown_all();
        self.atproto.relay.shutdown();
    }

    fn open_database(config: &ServerConfig) -> crate::db::ServerDatabase {
        if config.is_in_memory() {
            crate::db::ServerDatabase::open_in_memory()
                .expect("Failed to initialize in-memory SQLite")
        } else {
            let path = config.resolve_db_path();
            assert!(
                !path.trim().is_empty(),
                "SQLite database path cannot be empty in file-backed mode"
            );
            crate::db::ServerDatabase::open(&path).unwrap_or_else(|e| {
                panic!("Failed to open SQLite database at '{}': {}", path, e);
            })
        }
    }
}

fn init_kdf_fake_salt_secret(db: &crate::db::ServerDatabase) -> [u8; 32] {
    if let Ok(env_val) = std::env::var("GPUI_KDF_FAKE_SALT_SECRET") {
        let trimmed = env_val.trim();
        if !trimmed.is_empty() {
            let digest = Sha256::digest(trimmed.as_bytes());
            let mut out = [0u8; 32];
            out.copy_from_slice(&digest);
            return out;
        }
    }
    let mut candidate = [0u8; 32];
    let u1 = Uuid::new_v4();
    let u2 = Uuid::new_v4();
    candidate[..16].copy_from_slice(u1.as_bytes());
    candidate[16..].copy_from_slice(u2.as_bytes());
    let candidate_hex: String = candidate.iter().map(|b| format!("{b:02x}")).collect();
    let now_secs = Utc::now().timestamp();
    if let Ok(stored_hex) = db.get_or_init_server_kv(
        "server_auth",
        "kdf_fake_salt_secret",
        &candidate_hex,
        now_secs,
    ) {
        if stored_hex.len() == 64 {
            let mut parsed = [0u8; 32];
            let mut ok = true;
            for (i, chunk) in stored_hex.as_bytes().chunks_exact(2).enumerate() {
                if let Ok(s) = std::str::from_utf8(chunk) {
                    if let Ok(byte) = u8::from_str_radix(s, 16) {
                        parsed[i] = byte;
                        continue;
                    }
                }
                ok = false;
                break;
            }
            if ok {
                return parsed;
            }
        }
    }
    candidate
}

fn init_miniapp_identity_secret(db: &crate::db::ServerDatabase) -> Result<[u8; 32], String> {
    if let Ok(env_val) = std::env::var("FABUSHI_MINIAPP_IDENTITY_SECRET") {
        let trimmed = env_val.trim();
        if !trimmed.is_empty() {
            let digest = Sha256::digest(trimmed.as_bytes());
            let mut out = [0u8; 32];
            out.copy_from_slice(&digest);
            return Ok(out);
        }
    }
    let mut candidate = [0u8; 32];
    getrandom::getrandom(&mut candidate)
        .map_err(|e| format!("CSPRNG failure initializing miniapp_identity_secret: {e}"))?;
    let candidate_hex: String = candidate.iter().map(|b| format!("{b:02x}")).collect();
    let now_secs = Utc::now().timestamp();
    let stored_hex = db
        .get_or_init_server_kv(
            "server_auth",
            "miniapp_identity_secret",
            &candidate_hex,
            now_secs,
        )
        .map_err(|e| format!("Failed persisting miniapp_identity_secret in SQLite: {e}"))?;
    if stored_hex.len() != 64 {
        return Err("Corrupted miniapp_identity_secret in SQLite server_kv".to_string());
    }
    let mut parsed = [0u8; 32];
    for (i, chunk) in stored_hex.as_bytes().chunks_exact(2).enumerate() {
        let s = std::str::from_utf8(chunk)
            .map_err(|_| "Corrupted UTF-8 in miniapp_identity_secret".to_string())?;
        parsed[i] = u8::from_str_radix(s, 16)
            .map_err(|_| "Corrupted hex in miniapp_identity_secret".to_string())?;
    }
    Ok(parsed)
}

/// Per-request correlation identifier (`x-request-id`) injected by the HTTP middleware.
#[derive(Debug, Clone)]
pub struct RequestId(pub String);

/// Resolved client IP injected by the HTTP middleware according to trusted proxy rules.
#[derive(Debug, Clone)]
pub struct ClientIp(pub String);

/// Zero-cost AuthBearer extractor for authenticated routes
#[derive(Debug, Clone)]
pub struct AuthBearer {
    pub session: SessionToken,
    pub user_id: UserId,
    /// Verified `device_id` bound to the persistent `SessionRecord` when authenticated via
    /// `PersistentSessionStore` (`None` for legacy in-memory `SessionManager` sessions).
    pub device_id: Option<String>,
}

impl AuthBearer {
    /// Returns the trimmed verified session-bound `device_id`, if present.
    pub fn verified_device_id(&self) -> Option<&str> {
        self.device_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }
}

impl FromRequestParts<Arc<AppState>> for AuthBearer {
    type Rejection = (StatusCode, Json<Value>);

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        let token = extract_token(parts).ok_or_else(|| {
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({
                    "error": "missing_token",
                    "message": "Authorization Bearer token or ?token= query parameter is required",
                    "hint": "Pass `Authorization: Bearer <token>` (obtain a token via POST /api/v1/auth/login)."
                })),
            )
        })?;

        let (session, device_id) = match state.session_store.verify_token_with_status(&token) {
            Ok(crate::auth::session_store::TokenVerifyOutcome::Valid(rec)) => {
                let created_at = chrono::DateTime::from_timestamp_millis(rec.created_at_ms)
                    .unwrap_or_else(chrono::Utc::now);
                let expires_at = chrono::DateTime::from_timestamp_millis(rec.expires_at_ms)
                    .unwrap_or_else(chrono::Utc::now);
                let secret = token.split_once('.').map(|(_, s)| s).unwrap_or("");
                let bound_device_id = (!rec.device_id.trim().is_empty())
                    .then(|| rec.device_id.trim().to_string());
                let tok = SessionToken::new_with_hash(
                    rec.session_id,
                    UserId(rec.user_id),
                    created_at,
                    expires_at,
                    &rec.device_id,
                    SessionToken::hash_token(secret),
                );
                (tok, bound_device_id)
            }
            Ok(crate::auth::session_store::TokenVerifyOutcome::Rejected) => {
                return Err((
                    StatusCode::UNAUTHORIZED,
                    Json(json!({
                        "error": "invalid_token",
                        "message": "Session token is invalid, expired, or revoked",
                        "hint": "Re-authenticate via POST /api/v1/auth/login to obtain a fresh Bearer token."
                    })),
                ));
            }
            Ok(crate::auth::session_store::TokenVerifyOutcome::NotFound) => {
                let tok = state.session_manager.verify_token(&token).ok_or_else(|| {
                    (
                        StatusCode::UNAUTHORIZED,
                        Json(json!({
                            "error": "invalid_token",
                            "message": "Session token is invalid, expired, or revoked",
                            "hint": "Re-authenticate via POST /api/v1/auth/login to obtain a fresh Bearer token."
                        })),
                    )
                })?;
                (tok, None)
            }
            Err(db_err) => {
                let req_id = parts
                    .extensions
                    .get::<RequestId>()
                    .map(|r| r.0.as_str())
                    .unwrap_or("none");
                tracing::error!(
                    request_id = %req_id,
                    path = %parts.uri.path(),
                    phase = "auth_verify_session",
                    error_code = "auth_store_unavailable",
                    error = %db_err,
                    "Session store failed while verifying bearer token"
                );
                return Err((
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({
                        "error": "auth_store_unavailable",
                        "message": "Authentication store temporarily unavailable",
                        "hint": "Retry shortly; if persistent, inspect server storage logs correlated by `x-request-id`."
                    })),
                ));
            }
        };

        let user_id = session.user_id;
        if let Ok(None) = state.db.get_user(user_id) {
            if sync_mem_user_to_db(state, user_id).is_none() {
                tracing::debug!(
                    user_id = user_id.0,
                    phase = "auth_sync_mem_user",
                    "No in-memory user record found to sync into SQLite during auth"
                );
            }
        }
        Ok(AuthBearer {
            session,
            user_id,
            device_id,
        })
    }
}

#[derive(Debug, Clone)]
pub struct OptionalAuthBearer(pub Option<AuthBearer>);

impl FromRequestParts<Arc<AppState>> for OptionalAuthBearer {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        Ok(Self(
            AuthBearer::from_request_parts(parts, state).await.ok(),
        ))
    }
}

pub(crate) fn sync_mem_user_to_db(
    state: &AppState,
    user_id: UserId,
) -> Option<crate::db::schema::UserRecord> {
    let mem_u = state.session_manager.get_user(user_id)?;
    let ts_ms = mem_u.created_at.timestamp_millis();
    let rec = crate::db::schema::UserRecord {
        user_id,
        username: Some(mem_u.username),
        phone: None,
        first_name: mem_u.first_name,
        last_name: mem_u.last_name,
        bio: None,
        password_hash: Some(mem_u.password_hash),
        is_bot: false,
        is_verified: false,
        is_support: false,
        is_scam: false,
        is_fake: false,
        profile_photo_file_id: None,
        account_generation: 1,
        created_at_ms: ts_ms,
        updated_at_ms: ts_ms,
    };
    let _ = state.db.create_user(&rec);
    state.db.get_user(user_id).ok().flatten().or(Some(rec))
}

/// Extract token from Authorization header or ?token= query parameter
fn extract_token(parts: &Parts) -> Option<String> {
    // 1. Try Authorization: Bearer <token>
    if let Some(auth_val) = parts.headers.get(header::AUTHORIZATION) {
        if let Ok(auth_str) = auth_val.to_str() {
            if let Some(token) = auth_str.strip_prefix("Bearer ") {
                let trimmed = token.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
    }

    // 2. Try query parameter ?token=<token>
    if let Some(query) = parts.uri.query() {
        for param in query.split('&') {
            if let Some(token) = param.strip_prefix("token=") {
                let trimmed = token.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
    }

    None
}

/// Build the production Axum router with default in-memory state
pub fn build_router() -> Router {
    let state = Arc::new(AppState::default());
    build_router_with_state(state)
}

/// Build the production Axum router mounting all public, protected, and WebSocket routes
#[cfg(test)]
fn alipay_test_only_router() -> Router<Arc<AppState>> {
    Router::new().route(
        "/api/v1/auth/alipay/simulate-scan",
        post(auth_alipay_simulate_scan),
    )
}

#[cfg(not(test))]
fn alipay_test_only_router() -> Router<Arc<AppState>> {
    Router::new()
}

pub fn build_router_with_state(state: Arc<AppState>) -> Router {
    use crate::routes;

    let _ = state.self_weak.set(Arc::downgrade(&state));

    // Spawn 5s Community background scheduler ONCE per AppState, holding ONLY Weak<AppState>
    if !state
        .community_ticker_started
        .swap(true, std::sync::atomic::Ordering::AcqRel)
    {
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            let weak_state = Arc::downgrade(&state);
            let mut shutdown_rx = state.gateway_hub.subscribe_shutdown();
            rt.spawn(async move {
                let mut ticker = tokio::time::interval(std::time::Duration::from_secs(5));
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                ticker.tick().await;
                loop {
                    tokio::select! {
                        res = shutdown_rx.changed() => {
                            if res.is_err() || *shutdown_rx.borrow() {
                                break;
                            }
                        }
                        _ = ticker.tick() => {}
                    }
                    let Some(st) = weak_state.upgrade() else {
                        break;
                    };
                    if st.gateway_hub.is_shutdown() {
                        break;
                    }
                    crate::routes::community::run_community_background_tick(&st).await;
                    drop(st);
                }
            });
        }
    }

    // Register ATProto -> Legacy Community projector and spawn Jetstream AI Bot runner ONCE
    crate::atproto_bridge::projector::register_legacy_jetstream_projector(&state);
    crate::atproto_bridge::bot_runner::spawn_jetstream_bot_runner(&state);
    // Spawn lightweight BillingSweeper daemon ONCE per AppState (60s reservation expiry, 15m renewal sweep)
    crate::billing_sweeper::spawn_billing_sweeper(&state);

    let max_upload = state.config.max_upload_bytes.max(1024 * 1024);

    let main_router: Router = Router::new()
        .merge(routes::community::router())
        .merge(routes::fabushi_harness_router())
        .merge(routes::fabushi_moments::router())
        .merge(routes::fabushi_proactive::router())
        .merge(routes::fabushi_scenes::router())
        .merge(routes::fabushi_scenes::worlds_router())
        .merge(routes::fabushi_shop::router())
        .merge(routes::moderation::router())
        .merge(routes::fapp_apps::router())
        .merge(routes::fapp_moderation::router())
        .merge(routes::fapp_repo::router())
        .merge(routes::miniapp_auth::router())
        .merge(routes::miniapp_payments::router())
        .merge(routes::extension_sign_in::router())
        .merge(routes::extension_bridge::router())
        .merge(routes::im_parity::router())
        .merge(routes::link_preview::router())
        .merge(routes::billing::router())
        .merge(routes::billing_pages::router())
        .merge(routes::billing_admin::router())
        .merge(routes::integrations_api::router())
        .merge(routes::hermes_opencode::router())
        .merge(routes::magpie_api::inference_router())
        // --- Public Routes ---
        .route("/health", get(health_check))
        .route("/ready", get(readiness_check))
        .route("/metrics", get(prometheus_metrics))
        .route("/api/v1/status", get(server_status))
        .route(
            "/api/v1/updates/latest-mac.json",
            get(routes::updates::updates_latest_manifest),
        )
        .route(
            "/api/v1/updates/assets/{tag}/{filename}",
            get(routes::updates::updates_download_asset),
        )
        .route(
            "/api/v1/auth/kdf-params",
            get(routes::user_vault::auth_kdf_params),
        )
        .route("/api/v1/auth/register", post(auth_register))
        .route("/api/v1/auth/login", post(auth_login))
        .route(
            "/api/v1/auth/upgrade-split-key",
            post(routes::user_vault::auth_upgrade_split_key),
        )
        .route(
            "/api/v1/auth/change-password",
            post(routes::user_vault::auth_change_password),
        )
        .route(
            "/api/v1/auth/phone/send-code",
            post(routes::auth_factors::phone_send_code),
        )
        .route(
            "/api/v1/auth/phone/verify",
            post(routes::auth_factors::phone_verify),
        )
        .route(
            "/api/v1/auth/2fa",
            get(routes::auth_factors::two_factor_status)
                .post(routes::auth_factors::two_factor_set)
                .delete(routes::auth_factors::two_factor_disable),
        )
        .route(
            "/api/v1/auth/2fa/status",
            get(routes::auth_factors::two_factor_status),
        )
        .route(
            "/api/v1/auth/2fa/set",
            post(routes::auth_factors::two_factor_set),
        )
        .route(
            "/api/v1/auth/2fa/disable",
            post(routes::auth_factors::two_factor_disable)
                .delete(routes::auth_factors::two_factor_disable),
        )
        .route(
            "/api/v1/auth/2fa/verify",
            post(routes::auth_factors::two_factor_verify),
        )
        // --- Auth Extension Routes (Email & Alipay) ---
        .route("/api/v1/auth/email/send-code", post(auth_email_send_code))
        .route("/api/v1/auth/email/register", post(auth_email_register))
        .route("/api/v1/auth/alipay/start", post(auth_alipay_start))
        .route(
            "/api/v1/auth/alipay/poll/{attempt_id}",
            get(auth_alipay_poll),
        )
        .route(
            "/api/v1/auth/alipay/callback",
            post(auth_alipay_callback).get(auth_alipay_callback),
        )
        .merge(alipay_test_only_router())
        .route("/api/v1/auth/alipay/portal", get(auth_alipay_portal))
        .route("/api/v1/auth/alipay/login", post(auth_alipay_direct_login))
        .route(
            "/api/v1/auth/alipay/sdk-login",
            post(auth_alipay_direct_login),
        )
        .route("/api/v1/auth/alipay/register", post(auth_alipay_register))
        .route(
            "/api/v1/auth/alipay/auth-string",
            get(auth_alipay_auth_string),
        )
        // --- Migrated Legacy & CLI Alipay Auth Routes ---
        .route("/api/auth/alipay/login-url", get(auth_alipay_login_url))
        .route("/api/auth/alipay/cli-session", get(auth_alipay_cli_session))
        .route(
            "/api/auth/alipay/callback",
            post(auth_alipay_callback).get(auth_alipay_callback),
        )
        .route(
            "/api/auth/alipay/macos-callback",
            post(auth_alipay_callback).get(auth_alipay_callback),
        )
        .route(
            "/api/auth/alipay/mobile-callback",
            post(auth_alipay_callback).get(auth_alipay_callback),
        )
        .route("/api/auth/alipay/login", post(auth_alipay_direct_login))
        .route("/api/auth/alipay/sdk-login", post(auth_alipay_direct_login))
        .route("/api/auth/alipay/register", post(auth_alipay_register))
        .route("/api/auth/alipay/auth-string", get(auth_alipay_auth_string))
        // --- Passkey & QR Pair Routes ---
        .route(
            "/api/v1/auth/passkey/challenge",
            post(routes::auth_advanced::passkey_challenge),
        )
        .route(
            "/api/v1/auth/passkey/register",
            post(routes::auth_advanced::passkey_register),
        )
        .route(
            "/api/v1/auth/passkey/verify",
            post(routes::auth_advanced::passkey_verify),
        )
        .route(
            "/api/v1/auth/passkey/list",
            get(routes::auth_advanced::passkey_list),
        )
        .route(
            "/api/v1/auth/passkey/{credential_id}",
            delete(routes::auth_advanced::passkey_delete)
                .patch(routes::auth_advanced::passkey_rename),
        )
        .route(
            "/api/v1/auth/passkeys",
            get(routes::auth_advanced::passkey_list).post(routes::auth_advanced::passkey_register),
        )
        .route(
            "/api/v1/auth/passkeys/{credential_id}",
            delete(routes::auth_advanced::passkey_delete)
                .patch(routes::auth_advanced::passkey_rename),
        )
        .route(
            "/api/v1/auth/pair/init",
            post(routes::auth_advanced::pair_init),
        )
        .route(
            "/api/v1/auth/pair/accept",
            post(routes::auth_advanced::pair_accept),
        )
        .route(
            "/api/v1/auth/pair/poll/{token}",
            get(routes::auth_advanced::pair_poll),
        )
        .route(
            "/api/v1/auth/pair/verify",
            post(routes::auth_advanced::pair_verify),
        )
        // --- Protected Profile, Peer Resolve & Sessions ---
        .route("/api/v1/auth/me", get(routes::users::get_me_profile))
        .route(
            "/api/v1/auth/profile",
            put(routes::users::update_me_profile),
        )
        .route(
            "/api/v1/users/me",
            get(routes::users::get_me_profile)
                .put(routes::users::update_me_profile)
                .patch(routes::users::update_me_profile),
        )
        .route(
            "/api/v1/users/me/settings",
            get(routes::users::get_my_settings)
                .put(routes::users::put_my_settings)
                .patch(routes::users::put_my_settings),
        )
        .route(
            "/api/v1/users/blocked",
            get(routes::users::blocked_users_list),
        )
        .route(
            "/api/v1/users/{user_id}/block",
            post(routes::users::block_user_handler).delete(routes::users::unblock_user_handler),
        )
        .route(
            "/api/v1/users/{user_id}/unblock",
            post(routes::users::unblock_user_handler),
        )
        .route(
            "/api/v1/users/{user_id}",
            get(routes::users::get_user_by_id),
        )
        .route("/api/v1/peers/resolve", get(routes::users::resolve_peer))
        .route(
            "/api/v1/auth/sessions",
            get(routes::auth_advanced::auth_sessions_list),
        )
        .route(
            "/api/v1/auth/sessions/others",
            delete(routes::auth_advanced::auth_revoke_other_sessions),
        )
        .route(
            "/api/v1/auth/sessions/{session_id}",
            delete(routes::auth_advanced::auth_delete_session),
        )
        // --- Protected Messaging, Reactions, Polls & Read Cursors ---
        .route(
            "/api/v1/messages/history",
            get(routes::messages::messages_history_clean),
        )
        .route(
            "/api/v1/messages/send",
            post(routes::messages::messages_send_clean),
        )
        .route(
            "/api/v1/messages/edit",
            post(routes::sync_polls::messages_edit_legacy),
        )
        .route(
            "/api/v1/messages/delete",
            post(routes::sync_polls::messages_delete_legacy),
        )
        .route(
            "/api/v1/messages/reaction",
            post(routes::sync_polls::messages_reaction_legacy),
        )
        .route(
            "/api/v1/messages/read",
            post(routes::sync_polls::messages_read_legacy),
        )
        .route(
            "/api/v1/chats/{chat_id}/messages",
            get(routes::messages::chats_messages_history)
                .post(routes::messages::chats_messages_send)
                .delete(routes::chat_extras::chat_clear_history),
        )
        .route(
            "/api/v1/chats/{chat_id}/messages/archive-local-bot-reply",
            post(routes::messages::archive_local_bot_reply),
        )
        .route(
            "/api/v1/chats/{chat_id}/clear",
            post(routes::chat_extras::chat_clear_history),
        )
        .route(
            "/api/v1/chats/{chat_id}/leave",
            post(routes::chat_extras::chat_leave_or_delete),
        )
        .route(
            "/api/v1/chats/{chat_id}/ttl",
            post(routes::chat_extras::chat_set_ttl),
        )
        .route(
            "/api/v1/chats/{chat_id}/messages/{msg_id}",
            put(routes::sync_polls::messages_edit_path)
                .delete(routes::sync_polls::messages_delete_path),
        )
        .route(
            "/api/v1/chats/{chat_id}/messages/{msg_id}/reactions",
            post(routes::sync_polls::messages_reaction_path),
        )
        .route(
            "/api/v1/chats/{chat_id}/read",
            post(routes::sync_polls::chats_read_path),
        )
        .route(
            "/api/v1/chats/{chat_id}/polls",
            post(routes::sync_polls::polls_create),
        )
        .route(
            "/api/v1/polls/{poll_id}",
            get(routes::sync_polls::polls_get),
        )
        .route(
            "/api/v1/polls/{poll_id}/vote",
            post(routes::sync_polls::polls_vote),
        )
        .route(
            "/api/v1/polls/{poll_id}/close",
            post(routes::sync_polls::polls_close),
        )
        // --- Protected Contacts, Chats, Topics, Folders, Pins, Drafts ---
        .route(
            "/api/v1/contacts",
            get(routes::users::contacts_list_all).post(routes::users::contacts_add_or_upsert),
        )
        .route(
            "/api/v1/contacts/add",
            post(routes::users::contacts_add_or_upsert),
        )
        .route(
            "/api/v1/contacts/{user_id}",
            delete(routes::users::contacts_delete_user),
        )
        .route(
            "/api/v1/chats",
            get(routes::chat_lifecycle::chats_list_clean)
                .post(routes::chat_lifecycle::chats_create_strict),
        )
        .route(
            "/api/v1/chats/create",
            post(routes::chat_lifecycle::chats_create_strict),
        )
        .route(
            "/api/v1/chats/welcome",
            post(routes::chat_extras::chats_welcome),
        )
        .route(
            "/api/v1/chats/join",
            post(routes::chat_extras::invites_join),
        )
        .route(
            "/api/v1/invites/join",
            post(routes::chat_extras::invites_join),
        )
        .route(
            "/api/v1/chats/{chat_id}",
            get(routes::chat_lifecycle::chats_get_scoped)
                .put(chats_update)
                .delete(routes::chat_lifecycle::chats_delete_chat),
        )
        .route(
            "/api/v1/chats/{chat_id}/members",
            get(chats_members_list).post(chats_members_add),
        )
        .route(
            "/api/v1/chats/{chat_id}/members/{user_id}",
            put(chats_members_update).delete(chats_members_delete),
        )
        .route(
            "/api/v1/chats/{chat_id}/topics",
            get(chats_topics).post(chats_topics_create),
        )
        .route(
            "/api/v1/chats/{chat_id}/topics/{topic_id}",
            put(chats_topics_update).delete(chats_topics_delete),
        )
        .route(
            "/api/v1/chats/{chat_id}/invites",
            get(routes::chat_extras::invites_list).post(routes::chat_extras::invites_create),
        )
        .route(
            "/api/v1/chats/{chat_id}/invites/{invite_id}",
            delete(routes::chat_extras::invites_revoke),
        )
        .route(
            "/api/v1/chats/{chat_id}/archive",
            post(routes::chat_extras::chat_archive),
        )
        .route(
            "/api/v1/chats/{chat_id}/pin",
            post(routes::chat_extras::chat_pin_dialog),
        )
        .route(
            "/api/v1/chats/{chat_id}/mute",
            post(routes::chat_extras::chat_mute),
        )
        .route(
            "/api/v1/chats/{chat_id}/pins",
            get(routes::chat_extras::pins_list)
                .post(routes::chat_extras::pins_pin)
                .delete(routes::chat_extras::pins_unpin),
        )
        .route(
            "/api/v1/chats/{chat_id}/pins/{message_id}",
            delete(routes::chat_extras::pins_unpin_path),
        )
        .route(
            "/api/v1/chats/{chat_id}/draft",
            get(routes::chat_extras::draft_get)
                .put(routes::chat_extras::draft_put)
                .delete(routes::chat_extras::draft_delete),
        )
        .route(
            "/api/v1/chats/{chat_id}/statistics",
            get(routes::analytics_wallet::chat_statistics),
        )
        .route(
            "/api/v1/chats/{chat_id}/export",
            get(routes::analytics_wallet::chat_export),
        )
        .route(
            "/api/v1/folders",
            get(routes::chat_extras::folders_list).post(routes::chat_extras::folders_create),
        )
        .route(
            "/api/v1/folders/links/{slug}",
            get(routes::chat_extras::folder_link_preview),
        )
        .route(
            "/api/v1/folders/links/{slug}/join",
            post(routes::chat_extras::folder_link_join),
        )
        .route(
            "/api/v1/folders/{folder_id}",
            put(routes::chat_extras::folders_update).delete(routes::chat_extras::folders_delete),
        )
        .route(
            "/api/v1/folders/{folder_id}/links",
            get(routes::chat_extras::folder_links_list)
                .post(routes::chat_extras::folder_links_create),
        )
        .route(
            "/api/v1/folders/{folder_id}/links/{slug}",
            delete(routes::chat_extras::folder_links_delete),
        )
        // --- Monetization & Membership Routes ---
        .route("/api/alipay/create-order", post(alipay_create_order))
        .route("/api/alipay/query-order", get(alipay_query_order))
        .route("/api/alipay/notify", post(alipay_notify))
        .route("/api/alipay/check-membership", get(alipay_check_membership))
        .route("/api/admin/use-redeem-code", post(admin_use_redeem_code))
        .route(
            "/api/admin/create-redeem-code",
            post(admin_create_redeem_code),
        )
        // --- Protected Sync Routes ---
        .route(
            "/api/v1/sync/difference",
            get(sync_difference).post(routes::sync_polls::sync_get_difference_clean),
        )
        .route(
            "/api/v1/sync/get_difference",
            post(routes::sync_polls::sync_get_difference_clean),
        )
        // --- Protected Media CAS & Streaming Routes ---
        .route(
            "/api/v1/media/upload",
            post(routes::media::media_upload_direct)
                .layer(axum::extract::DefaultBodyLimit::max(max_upload)),
        )
        .route(
            "/api/v1/media/upload/init",
            post(routes::media::media_upload_init_clean),
        )
        .route(
            "/api/v1/media/upload/{upload_id}/part/{part_index}",
            put(routes::media::media_upload_part_clean)
                .post(routes::media::media_upload_part_clean)
                .layer(axum::extract::DefaultBodyLimit::max(max_upload)),
        )
        .route(
            "/api/v1/media/upload/{upload_id}/status",
            get(routes::media::media_upload_status),
        )
        .route(
            "/api/v1/media/upload/{upload_id}/complete",
            post(routes::media::media_upload_complete_clean),
        )
        .route(
            "/api/v1/media/stream/{file_id}",
            get(routes::media::media_stream_clean),
        )
        .route(
            "/api/v1/media/{file_id}",
            get(routes::media::media_stream_clean),
        )
        .route(
            "/api/v1/media/{file_id}/meta",
            get(routes::media::media_metadata_get),
        )
        // --- Schema-First Platform Action Bus Routes ---
        .route("/api/v1/actions", get(routes::actions::handle_actions_list))
        .route(
            "/api/v1/actions/approvals/{gate_id}/approve",
            post(routes::actions::handle_action_gate_approve),
        )
        .route(
            "/api/v1/actions/{action_name}",
            post(routes::actions::handle_action_post),
        )
        .route(
            "/api/v1/actions/{action_name}/schema",
            get(routes::actions::handle_action_schema),
        )
        // --- Push Device Registration Routes ---
        .route(
            "/api/v1/devices/register_push",
            post(routes::devices::handle_register_push),
        )
        .route(
            "/api/v1/devices/push",
            delete(routes::devices::handle_unregister_push),
        )
        // --- E2EE Prekey & Multi-Device Routes ---
        .route("/api/v1/e2ee/prekeys", post(routes::e2ee::publish_prekeys))
        .route(
            "/api/v1/e2ee/prekeys/count",
            get(routes::e2ee::prekey_count),
        )
        .route(
            "/api/v1/e2ee/devices/{user_id}/prekeys",
            get(routes::e2ee::fetch_user_prekey_bundles),
        )
        .route(
            "/api/v1/e2ee/prekeys/{user_id}",
            get(routes::e2ee::fetch_user_prekey_bundles),
        )
        .route(
            "/api/v1/e2ee/devices/{device_id}",
            delete(routes::e2ee::revoke_device),
        )
        // --- Zero-Knowledge User Vault E2EE Sync Routes ---
        .route(
            "/api/v1/user-vault/envelope",
            get(routes::user_vault::get_user_vault_envelope)
                .put(routes::user_vault::put_user_vault_envelope),
        )
        .route(
            "/api/v1/user-vault/account-wrap-key",
            get(routes::user_vault::get_user_vault_account_wrap_key),
        )
        .route(
            "/api/v1/fabushi/user-vault/account-wrap-key",
            get(routes::user_vault::get_user_vault_account_wrap_key),
        )
        .route(
            "/api/v1/user-vault/items",
            get(routes::user_vault::pull_user_vault_items),
        )
        .route(
            "/api/v1/user-vault/items/{category}/{item_key}",
            put(routes::user_vault::put_user_vault_item)
                .delete(routes::user_vault::delete_user_vault_item)
                .layer(axum::extract::DefaultBodyLimit::max(36 * 1024 * 1024)),
        )
        .route(
            "/api/v1/user-vault/device-sync/request",
            post(routes::user_vault::device_sync_request),
        )
        .route(
            "/api/v1/user-vault/device-sync/pending",
            get(routes::user_vault::device_sync_pending),
        )
        .route(
            "/api/v1/user-vault/device-sync/{request_id}/approve",
            post(routes::user_vault::device_sync_approve),
        )
        .route(
            "/api/v1/user-vault/device-sync/{request_id}/deny",
            post(routes::user_vault::device_sync_deny),
        )
        .route(
            "/api/v1/user-vault/device-sync/{request_id}/status",
            get(routes::user_vault::device_sync_status),
        )
        // --- Send-As Peers Route ---
        .route(
            "/api/v1/chats/{chat_id}/send_as",
            get(routes::chat_extras::chat_send_as_list),
        )
        // --- Stickers, GIFs, Stories, Calls, Search & Wallet ---
        .route(
            "/api/v1/stickers/sets",
            get(routes::social::stickers_sets).post(routes::social::stickers_create_set),
        )
        .route(
            "/api/v1/stickers/sets/{set_id}/install",
            post(routes::social::stickers_install),
        )
        .route("/api/v1/gifs", post(routes::social::gifs_create))
        .route("/api/v1/gifs/search", get(routes::social::gifs_search))
        .route(
            "/api/v1/stories",
            get(routes::social::stories_list).post(routes::social::stories_create),
        )
        .route(
            "/api/v1/stories/{story_id}/view",
            post(routes::social::stories_view),
        )
        .route(
            "/api/v1/stories/{story_id}",
            delete(routes::social::stories_delete),
        )
        .route("/api/v1/calls", get(routes::social::calls_list))
        .route("/api/v1/calls/invite", post(routes::social::calls_invite))
        .route("/api/v1/calls/signal", post(routes::social::calls_signal))
        .route("/api/v1/calls/accept", post(routes::social::calls_accept))
        .route("/api/v1/calls/decline", post(routes::social::calls_decline))
        .route("/api/v1/calls/hangup", post(routes::social::calls_hangup))
        .route(
            "/api/v1/calls/{call_id}/rate",
            post(routes::social::calls_rate),
        )
        .route(
            "/api/v1/search",
            get(routes::analytics_wallet::search_unified),
        )
        .route(
            "/api/v1/search/messages",
            get(routes::analytics_wallet::search_unified),
        )
        .route(
            "/api/v1/wallet/balance",
            get(routes::analytics_wallet::wallet_balance),
        )
        .route(
            "/api/v1/wallet/transactions",
            get(routes::analytics_wallet::wallet_transactions),
        )
        .route(
            "/api/v1/wallet/topup",
            post(routes::analytics_wallet::wallet_topup),
        )
        .route(
            "/api/v1/wallet/send_stars",
            post(routes::analytics_wallet::wallet_send_stars),
        )
        .route(
            "/api/v1/wallet/gift",
            post(routes::analytics_wallet::wallet_send_stars),
        )
        .route(
            "/api/v1/wallet/withdraw",
            post(routes::analytics_wallet::wallet_withdraw),
        )
        // --- Protected WebRTC Legacy Aliases ---
        .route(
            "/api/v1/webrtc/call/invite",
            post(routes::social::calls_invite),
        )
        .route(
            "/api/v1/webrtc/call/signal",
            post(routes::social::calls_signal),
        )
        .route(
            "/api/v1/webrtc/turn_credentials",
            get(routes::social::webrtc_turn_credentials_clean),
        )
        // --- Agent & Capability Routes ---
        .route("/api/v1/agent/runs", post(agent_runs))
        .route("/api/v1/agent/turn", post(agent_turn))
        .route("/api/v1/chats/{chat_id}/agent-runs", post(chats_agent_runs))
        // --- Unified Fabushi Agent Routes (canonical `/api/v1/fabushi/*` + `/api/v1/hermes/*` aliases) ---
        .route("/api/v1/fabushi/status", get(routes::hermes::hermes_status))
        .route(
            "/api/v1/fabushi/turns",
            post(routes::hermes::hermes_turns_create),
        )
        .route(
            "/api/v1/fabushi/turns/{id}/events",
            get(routes::hermes::hermes_turn_events),
        )
        .route(
            "/api/v1/fabushi/command",
            post(routes::hermes::hermes_command_run),
        )
        .route(
            "/api/v1/fabushi/commands",
            get(routes::hermes::hermes_commands_list),
        )
        .route(
            "/api/v1/fabushi/sessions",
            get(routes::hermes::hermes_sessions_list),
        )
        .route(
            "/api/v1/fabushi/sessions/search",
            post(routes::hermes::hermes_sessions_search),
        )
        .route(
            "/api/v1/fabushi/sessions/{id}",
            get(routes::hermes::hermes_session_get),
        )
        .route(
            "/api/v1/fabushi/sessions/{id}/branch",
            post(routes::hermes::hermes_session_branch),
        )
        .route(
            "/api/v1/fabushi/sessions/{id}/compress",
            post(routes::hermes::hermes_session_compress),
        )
        .route(
            "/api/v1/fabushi/sessions/{id}/undo",
            post(routes::hermes::hermes_session_undo),
        )
        .route(
            "/api/v1/fabushi/sessions/{id}/export",
            get(routes::hermes_opencode::session_export_get)
                .post(routes::hermes::hermes_session_export),
        )
        .route(
            "/api/v1/fabushi/memory",
            get(routes::hermes::hermes_memory_get).put(routes::hermes::hermes_memory_put),
        )
        .route(
            "/api/v1/fabushi/memory/action",
            post(routes::hermes::hermes_memory_action),
        )
        .route(
            "/api/v1/fabushi/soul",
            get(routes::hermes::hermes_soul_get).put(routes::hermes::hermes_soul_put),
        )
        .route(
            "/api/v1/fabushi/honcho",
            get(routes::hermes::hermes_honcho_get).post(routes::hermes::hermes_honcho_post),
        )
        .route(
            "/api/v1/fabushi/skills",
            get(routes::hermes::hermes_skills_list).post(routes::hermes::hermes_skills_create),
        )
        .route(
            "/api/v1/fabushi/skills/{name}",
            get(routes::hermes::hermes_skill_get)
                .patch(routes::hermes::hermes_skill_patch)
                .delete(routes::hermes::hermes_skill_delete),
        )
        .route(
            "/api/v1/fabushi/skills/{name}/approve",
            post(routes::hermes::hermes_skill_approve),
        )
        .route(
            "/api/v1/fabushi/toolsets",
            get(routes::hermes::hermes_toolsets_get).put(routes::hermes::hermes_toolsets_put),
        )
        .route(
            "/api/v1/fabushi/approvals",
            get(routes::hermes::hermes_approvals_list),
        )
        .route(
            "/api/v1/fabushi/approvals/{id}/decide",
            post(routes::hermes::hermes_approval_decide),
        )
        .route(
            "/api/v1/fabushi/cron",
            get(routes::hermes::hermes_cron_list).post(routes::hermes::hermes_cron_create),
        )
        .route(
            "/api/v1/fabushi/cron/{id}",
            patch(routes::hermes::hermes_cron_patch).delete(routes::hermes::hermes_cron_delete),
        )
        .route(
            "/api/v1/fabushi/cron/{id}/run",
            post(routes::hermes::hermes_cron_run),
        )
        .route(
            "/api/v1/fabushi/cron/{id}/history",
            get(routes::hermes::hermes_cron_history),
        )
        .route(
            "/api/v1/fabushi/heartbeat",
            get(routes::hermes::hermes_heartbeat_get).post(routes::hermes::hermes_heartbeat_post),
        )
        .route(
            "/api/v1/fabushi/kanban/boards",
            get(routes::hermes::hermes_kanban_boards_list)
                .post(routes::hermes::hermes_kanban_boards_create),
        )
        .route(
            "/api/v1/fabushi/kanban/boards/{id}",
            get(routes::hermes::hermes_kanban_board_get),
        )
        .route(
            "/api/v1/fabushi/kanban/cards",
            post(routes::hermes::hermes_kanban_cards_create),
        )
        .route(
            "/api/v1/fabushi/kanban/cards/{id}",
            patch(routes::hermes::hermes_kanban_cards_patch)
                .delete(routes::hermes::hermes_kanban_cards_delete),
        )
        .route(
            "/api/v1/fabushi/providers",
            get(routes::hermes::hermes_providers_get).put(routes::hermes::hermes_providers_put),
        )
        .route(
            "/api/v1/fabushi/magpie/state",
            get(routes::magpie_api::magpie_state_get),
        )
        .route(
            "/api/v1/fabushi/magpie/providers",
            get(routes::magpie_api::magpie_providers_list)
                .post(routes::magpie_api::magpie_providers_upsert)
                .put(routes::magpie_api::magpie_providers_upsert),
        )
        .route(
            "/api/v1/fabushi/magpie/providers/{id}",
            get(routes::magpie_api::magpie_provider_get)
                .put(routes::magpie_api::magpie_provider_update)
                .patch(routes::magpie_api::magpie_provider_update)
                .delete(routes::magpie_api::magpie_provider_delete),
        )
        .route(
            "/api/v1/fabushi/magpie/providers/{id}/probe",
            post(routes::magpie_api::magpie_provider_probe),
        )
        .route(
            "/api/v1/fabushi/magpie/providers/{id}/refresh",
            post(routes::magpie_api::magpie_provider_refresh),
        )
        .route(
            "/api/v1/fabushi/magpie/subscriptions",
            get(routes::magpie_api::magpie_subscriptions_get),
        )
        .route(
            "/api/v1/fabushi/magpie/subscriptions/{id}/activate",
            post(routes::magpie_api::magpie_subscription_activate),
        )
        .route(
            "/api/v1/fabushi/magpie/subscriptions/scan",
            post(routes::magpie_api::magpie_subscriptions_scan),
        )
        .route(
            "/api/v1/fabushi/magpie/subscriptions/sync",
            post(routes::magpie_api::magpie_subscriptions_sync),
        )
        .route(
            "/api/v1/fabushi/magpie/models/catalog",
            get(routes::magpie_api::magpie_models_catalog_get),
        )
        .route(
            "/api/v1/fabushi/magpie/groups",
            get(routes::magpie_api::magpie_groups_get)
                .post(routes::magpie_api::magpie_groups_upsert)
                .put(routes::magpie_api::magpie_groups_upsert)
                .delete(routes::magpie_api::magpie_groups_delete_query),
        )
        .route(
            "/api/v1/fabushi/magpie/groups/{id}",
            delete(routes::magpie_api::magpie_group_delete_path),
        )
        .route(
            "/api/v1/fabushi/magpie/masking",
            get(routes::magpie_api::magpie_masking_get)
                .put(routes::magpie_api::magpie_masking_put)
                .post(routes::magpie_api::magpie_masking_put),
        )
        .route(
            "/api/v1/fabushi/magpie/masking/preview",
            post(routes::magpie_api::magpie_masking_preview),
        )
        .route(
            "/api/v1/fabushi/magpie/import",
            post(routes::magpie_api::magpie_import),
        )
        .route(
            "/api/v1/fabushi/usage",
            get(routes::hermes::hermes_usage_get),
        )
        .route(
            "/api/v1/fabushi/rollback",
            post(routes::hermes::hermes_rollback_post),
        )
        .route(
            "/api/v1/fabushi/terminal/processes",
            get(routes::hermes::hermes_terminal_processes_get),
        )
        .route(
            "/api/v1/fabushi/talk/turn",
            post(routes::hermes::hermes_talk_turn),
        )
        .route("/api/v1/fabushi/acp", post(routes::hermes::hermes_acp_rpc))
        // Legacy `/api/v1/{hermes,orca,magpie,openbot}/*` prefixes rewrite automatically onto
        // canonical `/api/v1/fabushi/*` via `attach_legacy_prefix_rewrite_fallback`.
        .route(
            "/v1/chat/completions",
            post(routes::hermes::openai_chat_completions),
        )
        .route("/v1/models", get(routes::hermes::openai_models_list))
        .route(
            "/api/v1/tasks",
            get(routes::acp::tasks_list).post(routes::acp::tasks_create),
        )
        .route(
            "/api/v1/tasks/{task_id}/approve",
            post(routes::acp::tasks_approve),
        )
        .route(
            "/api/v1/mcp/servers",
            get(routes::acp::mcp_servers_list).post(routes::acp::mcp_servers_register),
        )
        .route(
            "/api/v1/mcp/servers/{server_id}",
            delete(routes::acp::mcp_servers_delete),
        )
        .route("/api/v1/mcp/tools", get(mcp_tools_list))
        .route("/api/v1/mcp/call", post(mcp_tool_call))
        .route(
            "/api/v1/mcp/permission/approve",
            post(mcp_permission_approve),
        )
        .route(
            "/api/v1/computer/lease",
            post(routes::acp::computer_lease_acquire),
        )
        .route(
            "/api/v1/computer/lease/acquire",
            post(routes::acp::computer_lease_acquire),
        )
        .route(
            "/api/v1/computer/lease/emergency_takeover",
            post(routes::acp::computer_lease_emergency_takeover),
        )
        .route("/api/v1/computer/action", post(computer_action_execute))
        .route(
            "/api/v1/talk/session",
            post(routes::acp::talk_session_create),
        )
        .route("/api/v1/talk/barge_in", post(talk_barge_in))
        .route("/api/v1/talk/audio", post(talk_audio_enqueue))
        // --- Remote Computers, Cloud Servers & Cloud Sandbox Control Plane ---
        .route("/api/v1/computers", get(routes::computers::computers_list))
        .route(
            "/api/v1/computers/local/register",
            post(routes::computers::computers_local_register),
        )
        .route(
            "/api/v1/computers/local/poll",
            get(routes::computers::computers_local_poll),
        )
        .route(
            "/api/v1/computers/commands/{command_id}/approve",
            post(routes::computers::computers_command_approve),
        )
        .route(
            "/api/v1/computers/commands/{command_id}/complete",
            post(routes::computers::computers_command_complete)
                .layer(axum::extract::DefaultBodyLimit::max(32 * 1024 * 1024)),
        )
        .route(
            "/api/v1/computers/cloud",
            post(routes::computers::computers_cloud_upsert),
        )
        .route(
            "/api/v1/computers/{node_id}/policy",
            patch(routes::computers::computers_policy_patch),
        )
        .route(
            "/api/v1/computers/{node_id}",
            delete(routes::computers::computers_delete),
        )
        .route(
            "/api/v1/computers/{node_id}/test",
            post(routes::computers::computers_test),
        )
        .route(
            "/api/v1/computers/exec",
            post(routes::computers::computers_exec)
                .layer(axum::extract::DefaultBodyLimit::max(32 * 1024 * 1024)),
        )
        .route(
            "/api/v1/bots/{bot_id}/computer",
            get(routes::computers::bot_computer_get).put(routes::computers::bot_computer_put),
        )
        .route(
            "/api/v1/computer-agent/exec",
            post(routes::computers::computer_agent_exec)
                .layer(axum::extract::DefaultBodyLimit::max(32 * 1024 * 1024)),
        )
        // --- Fabushi Computer-Use 3.0 Fusion Session Controls ---
        .route(
            "/api/v1/fabushi/computers/fusion/state",
            get(routes::computers::computers_fusion_state),
        )
        .route(
            "/api/v1/fabushi/computers/fusion/mode",
            post(routes::computers::computers_fusion_mode),
        )
        .route(
            "/api/v1/fabushi/computers/fusion/draw",
            post(routes::computers::computers_fusion_draw),
        )
        .route(
            "/api/v1/fabushi/computers/fusion/instant",
            post(routes::computers::computers_fusion_instant),
        )
        .route(
            "/api/v1/computers/fusion/state",
            get(routes::computers::computers_fusion_state),
        )
        .route(
            "/api/v1/computers/fusion/mode",
            post(routes::computers::computers_fusion_mode),
        )
        .route(
            "/api/v1/computers/fusion/draw",
            post(routes::computers::computers_fusion_draw),
        )
        .route(
            "/api/v1/computers/fusion/instant",
            post(routes::computers::computers_fusion_instant),
        )
        // --- Tailscale-style Mesh Coordination, STUN & Built-in DERP WebSocket ---
        .route(
            "/api/v1/tailnet/register",
            post(routes::tailnet::tailnet_register),
        )
        .route(
            "/api/v1/tailnet/netmap",
            get(routes::tailnet::tailnet_netmap),
        )
        .route("/api/v1/tailnet/stun", get(routes::tailnet::tailnet_stun))
        .route(
            "/api/v1/tailnet/derp",
            get(routes::tailnet::tailnet_derp_ws),
        )
        .merge(routes::remote_api::fabushi_remote_router())
        // --- BotFather, Companion AI Bots & Telegram Mini Apps (1:1 + Beyond) ---
        .route(
            "/api/v1/miniapps",
            get(routes::bots_miniapps::miniapps_list).post(routes::bots_miniapps::miniapps_create),
        )
        .route(
            "/api/v1/miniapps/installed",
            get(routes::bots_miniapps::miniapps_installed),
        )
        .route(
            "/api/v1/miniapps/recent",
            get(routes::bots_miniapps::miniapps_recent),
        )
        .route(
            "/api/v1/miniapps/{bot_username}/{short_name}/install",
            post(routes::bots_miniapps::miniapps_install)
                .delete(routes::bots_miniapps::miniapps_uninstall),
        )
        .route(
            "/api/v1/miniapps/{bot_username}/{short_name}/launch",
            post(routes::bots_miniapps::miniapps_launch),
        )
        .route(
            "/api/v1/miniapps/{bot_username}/{short_name}/validate-init-data",
            post(routes::bots_miniapps::miniapps_validate_init_data),
        )
        .route(
            "/api/v1/miniapps/{bot_username}/{short_name}/action",
            post(routes::bots_miniapps::miniapps_action),
        )
        .route(
            "/api/v1/miniapps/{bot_username}/{short_name}/storage",
            get(routes::bots_miniapps::miniapps_storage_get)
                .put(routes::bots_miniapps::miniapps_storage_put)
                .delete(routes::bots_miniapps::miniapps_storage_delete),
        )
        // --- Automation Script App Store Routes ---
        .route(
            "/api/v1/automation-apps",
            get(routes::automation_apps::automation_apps_list)
                .post(routes::automation_apps::automation_apps_publish),
        )
        .route(
            "/api/v1/automation-apps/installed",
            get(routes::automation_apps::automation_apps_installed),
        )
        .route(
            "/api/v1/automation-apps/{app_id}",
            get(routes::automation_apps::automation_app_get),
        )
        .route(
            "/api/v1/automation-apps/{app_id}/install",
            post(routes::automation_apps::automation_app_install)
                .delete(routes::automation_apps::automation_app_uninstall),
        )
        .route(
            "/api/v1/automation-apps/{app_id}/runs",
            post(routes::automation_apps::automation_app_record_run),
        )
        .route(
            "/api/v1/bots",
            get(routes::bots_miniapps::bots_list).post(routes::bots_miniapps::bots_create),
        )
        .route("/api/v1/bots/my", get(routes::bots_miniapps::bots_my))
        .route(
            "/api/v1/bots/attach-menu",
            get(routes::bots_miniapps::bots_attach_menu),
        )
        .route("/api/v1/bots/ws", get(routes::bot_ws::bot_ws_upgrade))
        .route(
            "/api/v1/bots/inline-query",
            get(routes::creator_bot::bots_inline_query),
        )
        .route(
            "/api/v1/bots/inline-query/chosen",
            post(routes::creator_bot::bots_inline_query_chosen),
        )
        .route(
            "/api/v1/bots/profile/{target}",
            get(routes::bots_miniapps::bots_public_profile),
        )
        .route(
            "/api/v1/bots/{bot_id}/rotate-token",
            post(routes::bots_miniapps::bots_rotate_token),
        )
        .route(
            "/api/v1/bots/{bot_id}/privacy",
            put(routes::bots_miniapps::bots_set_privacy),
        )
        .route(
            "/api/v1/bots/{bot_id}/privacy-mode",
            put(routes::bots_miniapps::bots_set_privacy),
        )
        .route(
            "/api/v1/bots/{bot_id}/localized-info",
            get(routes::bots_miniapps::bots_localized_info_get)
                .put(routes::bots_miniapps::bots_localized_info_put),
        )
        .route(
            "/api/v1/bots/{bot_id}/media-previews",
            get(routes::bots_miniapps::bots_media_previews_list)
                .post(routes::bots_miniapps::bots_media_previews_create)
                .delete(routes::bots_miniapps::bots_media_previews_delete_query),
        )
        .route(
            "/api/v1/bots/{bot_id}/media-previews/{preview_id}",
            delete(routes::bots_miniapps::bots_media_previews_delete),
        )
        .route(
            "/api/v1/bots/{bot_id}/transfer-ownership",
            post(routes::bots_miniapps::bots_transfer_ownership),
        )
        .route(
            "/api/v1/bots/{bot_id}/can-send-message",
            get(routes::bots_miniapps::bots_can_send_message),
        )
        .route(
            "/api/v1/bots/{bot_id}/allow-send-message",
            post(routes::bots_miniapps::bots_allow_send_message),
        )
        .route(
            "/api/v1/bots/{bot_id}/accept-app-tos",
            post(routes::bots_miniapps::bots_accept_app_tos),
        )
        .route(
            "/api/v1/bots/{bot_id}/block",
            post(routes::bots_miniapps::bots_block),
        )
        .route(
            "/api/v1/fabushi-bots",
            get(routes::bots_miniapps::fabushi_bots_list)
                .post(routes::bots_miniapps::fabushi_bots_create),
        )
        .route(
            "/api/v1/fabushi-bots/{bot_id}",
            get(routes::bots_miniapps::fabushi_bot_get)
                .patch(routes::bots_miniapps::fabushi_bot_patch),
        )
        .route(
            "/api/v1/fabushi-bots/{bot_id}/public-runtime-bundle",
            get(routes::bots_miniapps::get_fabushi_bot_public_runtime_bundle),
        )
        .route(
            "/api/v1/coding-agents/probe",
            post(routes::bots_miniapps::coding_agents_probe),
        )
        .route(
            "/api/v1/botfather/nl-create",
            post(routes::bots_miniapps::botfather_nl_create),
        )
        .route(
            "/api/v1/chats/{chat_id}/callback",
            post(routes::bots_miniapps::chat_callback),
        )
        .route(
            "/miniapps/{bot_username}/{short_name}",
            get(routes::bots_miniapps::serve_miniapp_html),
        )
        .route(
            "/.well-known/fabushi-miniapp.json",
            get(routes::fabushi_miniapp_proxy::proxy_well_known_manifest),
        )
        // `/api/v1/fabushi-miniapp/*` is served authoritatively in-process via
        // `routes::fabushi_miniapp_mount::build_fabushi_miniapp_router` merged below.
        .route(
            "/js/telegram-web-app.js",
            get(routes::telegram_bot_api::serve_telegram_web_app_js),
        )
        .route(
            "/file/bot/{token}/{*file_path}",
            get(routes::telegram_bot_api_media::bot_file_download_split),
        )
        .route(
            "/file/{bot_token_seg}/{*file_path}",
            get(routes::telegram_bot_api_media::bot_file_download_compact),
        )
        .route(
            "/bot/{method}",
            get(routes::telegram_bot_api::telegram_bot_api_dispatch_header)
                .post(routes::telegram_bot_api::telegram_bot_api_dispatch_header)
                .layer(axum::extract::DefaultBodyLimit::max(max_upload)),
        )
        .route(
            "/bot/{token}/{method}",
            get(routes::telegram_bot_api::telegram_bot_api_dispatch_split)
                .post(routes::telegram_bot_api::telegram_bot_api_dispatch_split)
                .layer(axum::extract::DefaultBodyLimit::max(max_upload)),
        )
        .route(
            "/{bot_token_seg}/{method}",
            get(routes::telegram_bot_api::telegram_bot_api_dispatch)
                .post(routes::telegram_bot_api::telegram_bot_api_dispatch)
                .layer(axum::extract::DefaultBodyLimit::max(max_upload)),
        )
        // --- Official MCP OAuth 2.1 Discovery, Endpoint & Remote Assist ---
        .route(
            "/.well-known/oauth-protected-resource",
            get(routes::mcp_oauth::oauth_protected_resource_metadata),
        )
        .route(
            "/.well-known/oauth-protected-resource/mcp",
            get(routes::mcp_oauth::oauth_protected_resource_metadata),
        )
        .route(
            "/.well-known/oauth-authorization-server",
            get(routes::mcp_oauth::oauth_authorization_server_metadata),
        )
        .route(
            "/.well-known/oauth-authorization-server/mcp",
            get(routes::mcp_oauth::oauth_authorization_server_metadata),
        )
        .route(
            "/.well-known/openid-configuration",
            get(routes::mcp_oauth::oauth_authorization_server_metadata),
        )
        .route(
            "/.well-known/openid-configuration/mcp",
            get(routes::mcp_oauth::oauth_authorization_server_metadata),
        )
        .route("/oauth/register", post(routes::mcp_oauth::oauth_register))
        .route(
            "/oauth/assets/oauth-ui.js",
            get(routes::mcp_oauth::oauth_ui_js_asset),
        )
        .route(
            "/oauth/authorize",
            get(routes::mcp_oauth::oauth_authorize_get),
        )
        .route(
            "/oauth/authorize/login",
            post(routes::mcp_oauth::oauth_authorize_login),
        )
        .route(
            "/oauth/authorize/qr-poll",
            get(routes::mcp_oauth::oauth_authorize_qr_poll),
        )
        .route(
            "/oauth/authorize/approve",
            post(routes::mcp_oauth::oauth_authorize_approve),
        )
        .route("/oauth/token", post(routes::mcp_oauth::oauth_token))
        .route("/oauth/revoke", post(routes::mcp_oauth::oauth_revoke))
        .route(
            "/api/v1/mcp/grants",
            get(routes::mcp_oauth::mcp_grants_list),
        )
        .route(
            "/api/v1/mcp/grants/{family_id}",
            axum::routing::delete(routes::mcp_oauth::mcp_grant_revoke),
        )
        .route("/api/v1/mcp/audit", get(routes::mcp_oauth::mcp_audit_list))
        .route(
            "/mcp",
            post(routes::official_mcp::mcp_post)
                .get(routes::official_mcp::mcp_get_sse)
                .delete(routes::official_mcp::mcp_delete),
        )
        .route(
            "/api/v1/remote/assist/info",
            get(routes::remote_assist::assist_info),
        )
        .route(
            "/api/v1/remote/assist/reset-code",
            post(routes::remote_assist::assist_reset_code),
        )
        .route(
            "/api/v1/remote/assist/set-code",
            post(routes::remote_assist::assist_set_code),
        )
        .route(
            "/api/v1/remote/assist/allow",
            post(routes::remote_assist::assist_allow),
        )
        .route(
            "/api/v1/remote/assist/start",
            post(routes::remote_assist::assist_start),
        )
        .route(
            "/api/v1/remote/sessions",
            get(routes::remote_assist::remote_sessions_list),
        )
        .route(
            "/api/v1/remote/sessions/disconnect",
            post(routes::remote_assist::remote_sessions_disconnect),
        )
        .route(
            "/api/v1/remote/sessions/disconnect-all",
            post(routes::remote_assist::remote_sessions_disconnect_all),
        )
        .route(
            "/api/v1/remote/webrtc/signal",
            post(routes::remote_assist::remote_webrtc_signal),
        )
        // --- Cloud Creations & Moderation Review Workflow ---
        .route(
            "/api/v1/creations",
            post(routes::creations::creations_create)
                .layer(axum::extract::DefaultBodyLimit::max(16 * 1024 * 1024)),
        )
        .route(
            "/api/v1/creations/my",
            get(routes::creations::creations_list_my),
        )
        .route(
            "/api/v1/creations/sync",
            get(routes::creations::creations_sync),
        )
        .route(
            "/api/v1/creations/review-queue",
            get(routes::creations::creations_review_queue),
        )
        .route(
            "/api/v1/creations/{id}",
            get(routes::creations::creations_get)
                .put(routes::creations::creations_update)
                .delete(routes::creations::creations_delete)
                .layer(axum::extract::DefaultBodyLimit::max(16 * 1024 * 1024)),
        )
        .route(
            "/api/v1/creations/{id}/submit-review",
            post(routes::creations::creations_submit_review),
        )
        .route(
            "/api/v1/creations/{id}/withdraw-review",
            post(routes::creations::creations_withdraw_review),
        )
        .route(
            "/api/v1/creations/{id}/unpublish",
            post(routes::creations::creations_unpublish),
        )
        .route(
            "/api/v1/creations/{id}/audit",
            get(routes::creations::creations_audit_list),
        )
        .route(
            "/api/v1/creations/{id}/review",
            post(routes::creations::creations_review_decide),
        )
        // --- Public Catalog, Verticals, Recommendations, User States, Reviews & Leaderboards ---
        .route("/api/v1/catalog", get(routes::creations::catalog_search))
        .route(
            "/api/v1/catalog/books",
            get(routes::creations::catalog_books),
        )
        .route(
            "/api/v1/catalog/music",
            get(routes::creations::catalog_music),
        )
        .route(
            "/api/v1/catalog/games",
            get(routes::creations::catalog_games),
        )
        .route(
            "/api/v1/catalog/appstore",
            get(routes::creations::catalog_appstore),
        )
        .route(
            "/api/v1/catalog/recommend",
            get(routes::creations::catalog_recommend),
        )
        .route(
            "/api/v1/catalog/my-states",
            get(routes::creations::catalog_my_states),
        )
        .route(
            "/api/v1/catalog/{id}/state",
            put(routes::creations::catalog_upsert_state),
        )
        .route(
            "/api/v1/catalog/{id}/reviews",
            get(routes::creations::catalog_list_reviews)
                .post(routes::creations::catalog_upsert_review),
        )
        .route(
            "/api/v1/catalog/{id}/scores",
            post(routes::creations::catalog_submit_score),
        )
        .route(
            "/api/v1/catalog/{id}/leaderboard",
            get(routes::creations::catalog_leaderboard),
        )
        // --- Live Server-Published OpenBot Marketplace (266+ Connectors/Plugins, Agents, Skills) ---
        .route(
            "/api/v1/marketplace/catalog",
            get(routes::marketplace::marketplace_catalog_get),
        )
        .route(
            "/api/v1/marketplace/apps",
            get(routes::marketplace::marketplace_apps_list)
                .post(routes::marketplace::marketplace_apps_publish),
        )
        .route(
            "/api/v1/marketplace/connections",
            get(routes::marketplace::marketplace_connections_list),
        )
        .route(
            "/api/v1/marketplace/connections/connect",
            post(routes::marketplace::marketplace_connections_connect),
        )
        .route(
            "/api/v1/marketplace/connections/{app_id}/probe",
            post(routes::marketplace::marketplace_connection_probe),
        )
        .route(
            "/api/v1/marketplace/connections/{app_id}/call",
            post(routes::marketplace::marketplace_connection_call),
        )
        .route(
            "/api/v1/marketplace/connections/{app_id}",
            delete(routes::marketplace::marketplace_connection_disconnect),
        )
        .route(
            "/api/v1/marketplace/agents/{slug}/install",
            post(routes::marketplace::marketplace_agent_install),
        )
        .route(
            "/api/v1/marketplace/skills/{slug}/install",
            post(routes::marketplace::marketplace_skill_install),
        )
        .route(
            "/oauth/mcp-client.json",
            get(routes::marketplace::marketplace_mcp_client_metadata),
        )
        .route(
            "/oauth/mcp-callback",
            get(routes::marketplace::marketplace_mcp_oauth_callback_relay),
        )
        .route(
            "/api/v1/marketplace/oauth/config",
            get(routes::marketplace::marketplace_oauth_config_get),
        )
        .route(
            "/api/v1/marketplace/oauth/{connector}/start",
            post(routes::marketplace::marketplace_connector_oauth_start),
        )
        .route(
            "/api/v1/marketplace/oauth/github/callback",
            get(routes::marketplace::marketplace_github_oauth_callback),
        )
        .route(
            "/api/v1/marketplace/oauth/slack/callback",
            get(routes::marketplace::marketplace_slack_oauth_callback),
        )
        .route(
            "/api/v1/marketplace/oauth/discord/callback",
            get(routes::marketplace::marketplace_discord_oauth_callback),
        )
        .route(
            "/api/v1/marketplace/oauth/attempts/{attempt_id}",
            get(routes::marketplace::marketplace_oauth_attempt_status),
        )
        // --- WebSocket Upgrade Route ---
        .route("/api/v1/ws", get(ws_upgrade_handler))
        .with_state(state.clone());

    let atproto_router = crate::atproto_bridge::router::build_atproto_router(state.clone());
    let fabushi_miniapp_router =
        routes::fabushi_miniapp_mount::build_fabushi_miniapp_router(state.clone());

    routes::fabushi_harness::attach_legacy_prefix_rewrite_fallback(
        atproto_router
            .merge(fabushi_miniapp_router)
            .merge(main_router),
    )
    // --- Tower Middleware Stack ---
    .layer(CompressionLayer::new().gzip(true).compress_when(
        tower_http::compression::predicate::Predicate::and(
            tower_http::compression::DefaultPredicate::new(),
            tower_http::compression::predicate::Predicate::and(
                tower_http::compression::predicate::NotForContentType::new("text/event-stream"),
                tower_http::compression::predicate::Predicate::and(
                    tower_http::compression::predicate::NotForContentType::new(
                        "application/octet-stream",
                    ),
                    tower_http::compression::predicate::Predicate::and(
                        tower_http::compression::predicate::NotForContentType::new(
                            "application/vnd.ipld.car",
                        ),
                        tower_http::compression::predicate::Predicate::and(
                            tower_http::compression::predicate::NotForContentType::new(
                                gpui_telegram_proto::miniapp_package_contracts::FABUSHI_FAPP_MIME_TYPE,
                            ),
                            tower_http::compression::predicate::NotForContentType::new(
                                gpui_telegram_proto::miniapp_package_contracts::FABUSHI_LEGACY_FAPP_MIME_TYPE,
                            ),
                        ),
                    ),
                ),
            ),
        ),
    ))
    .layer(
        CorsLayer::permissive()
            .allow_origin(tower_http::cors::AllowOrigin::mirror_request())
            .allow_methods(tower_http::cors::AllowMethods::mirror_request())
            .allow_headers(tower_http::cors::AllowHeaders::mirror_request())
            .expose_headers([
                axum::http::HeaderName::from_static("mcp-protocol-version"),
                axum::http::HeaderName::from_static("mcp-session-id"),
                axum::http::header::WWW_AUTHENTICATE,
                axum::http::HeaderName::from_static("atproto-repo-rev"),
                axum::http::HeaderName::from_static("atproto-content-labelers"),
                axum::http::HeaderName::from_static("dpop-nonce"),
                axum::http::HeaderName::from_static("ratelimit-limit"),
                axum::http::HeaderName::from_static("ratelimit-remaining"),
                axum::http::HeaderName::from_static("ratelimit-reset"),
                axum::http::HeaderName::from_static("deprecation"),
                axum::http::HeaderName::from_static("x-fabushi-canonical-prefix"),
                axum::http::HeaderName::from_static("x-fabushi-package-sha256"),
                axum::http::HeaderName::from_static("x-request-id"),
                axum::http::header::ETAG,
                axum::http::header::RETRY_AFTER,
                axum::http::header::CONTENT_DISPOSITION,
            ]),
    )
    .layer(axum::middleware::from_fn(
        routes::legacy_prefix_deprecation_middleware,
    ))
    .layer(
        TraceLayer::new_for_http().make_span_with(|req: &axum::http::Request<axum::body::Body>| {
            let req_id = req
                .extensions()
                .get::<RequestId>()
                .map(|r| r.0.as_str())
                .unwrap_or("unassigned");
            // Strictly log `uri().path()` ONLY — never raw query strings that may contain `?token=` or `?code=`.
            tracing::info_span!(
                "http_request",
                request_id = %req_id,
                method = %req.method(),
                path = %req.uri().path(),
            )
        }),
    )
    .layer(axum::middleware::from_fn_with_state(
        state,
        http_metrics_and_rate_limit_middleware,
    ))
}

// ============================================================================
// Public Route Handlers & Production Observability Middleware
// ============================================================================

fn is_trusted_proxy_peer(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => v4.is_loopback() || v4.is_private(),
        std::net::IpAddr::V6(v6) => v6.is_loopback() || ((v6.segments()[0] & 0xfe00) == 0xfc00),
    }
}

fn extract_client_ip(req: &axum::http::Request<axum::body::Body>) -> String {
    let peer_ip = req
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|ci| ci.0.ip());
    let trust_proxy_env = std::env::var("FABUSHI_TRUST_PROXY_HEADERS")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));
    let trust_forwarded = match peer_ip {
        Some(ip) => trust_proxy_env || is_trusted_proxy_peer(ip),
        // In unit/integration oneshot routers without ConnectInfo, honor headers only if configured or fallback to "local".
        None => trust_proxy_env,
    };

    if trust_forwarded {
        let headers = req.headers();
        if let Some(ip) = headers
            .get("cf-connecting-ip")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return ip.to_string();
        }
        if let Some(xff) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
            // Take the right-most untrusted client hop when behind a single trusted reverse proxy,
            // falling back to the left-most entry when all hops are internal.
            if let Some(hop) = xff
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .rev()
                .find(|s| {
                    s.parse::<std::net::IpAddr>()
                        .map(|ip| !is_trusted_proxy_peer(ip))
                        .unwrap_or(true)
                })
                .or_else(|| xff.split(',').map(str::trim).find(|s| !s.is_empty()))
            {
                return hop.to_string();
            }
        }
        if let Some(ip) = headers
            .get("x-real-ip")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return ip.to_string();
        }
    }
    if let Some(ip) = peer_ip {
        return ip.to_string();
    }
    "local".to_string()
}

fn resolve_or_generate_request_id(headers: &axum::http::HeaderMap) -> String {
    if let Some(raw) = headers.get("x-request-id").and_then(|v| v.to_str().ok()) {
        let trimmed = raw.trim();
        if !trimmed.is_empty()
            && trimmed.len() <= 128
            && trimmed
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
        {
            return trimmed.to_string();
        }
    }
    format!("req_{}", Uuid::new_v4().simple())
}

async fn http_metrics_and_rate_limit_middleware(
    State(state): State<Arc<AppState>>,
    mut req: axum::http::Request<axum::body::Body>,
    next: axum::middleware::Next,
) -> Response {
    let started = std::time::Instant::now();
    state
        .metrics
        .http_requests_total
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);

    let req_id = resolve_or_generate_request_id(req.headers());
    req.extensions_mut().insert(RequestId(req_id.clone()));
    let client_ip = extract_client_ip(&req);
    req.extensions_mut().insert(ClientIp(client_ip.clone()));

    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let rate_limit_exempt = matches!(
        path.as_str(),
        "/health" | "/ready" | "/xrpc/_health" | "/_health" | "/tls-check"
    );
    if !rate_limit_exempt && state.rate_limiter.is_enabled() {
        let decision = state.rate_limiter.check(&client_ip);
        if !decision.allowed {
            state
                .metrics
                .rate_limited_total
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let retry_after_secs = decision.retry_after_secs.max(1);
            let retry_after = retry_after_secs.to_string();
            tracing::warn!(
                request_id = %req_id,
                method = %method,
                path = %path,
                status = 429u16,
                retry_after_secs,
                phase = "rate_limit",
                elapsed_ms = started.elapsed().as_millis() as u64,
                error_code = "rate_limited",
                "Rejected HTTP request due to per-client rate limit"
            );
            let mut resp = (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({
                    "error": "rate_limited",
                    "message": "Too many requests; please retry shortly",
                    "retry_after_seconds": retry_after_secs,
                    "request_id": req_id,
                })),
            )
                .into_response();
            if let Ok(hv) = axum::http::HeaderValue::from_str(&retry_after) {
                resp.headers_mut()
                    .insert(axum::http::header::RETRY_AFTER, hv);
            }
            if let Ok(hv) = axum::http::HeaderValue::from_str(&req_id) {
                resp.headers_mut()
                    .insert(axum::http::HeaderName::from_static("x-request-id"), hv);
            }
            return resp;
        }
    }

    let mut resp = next.run(req).await;
    if let Ok(hv) = axum::http::HeaderValue::from_str(&req_id) {
        resp.headers_mut()
            .insert(axum::http::HeaderName::from_static("x-request-id"), hv);
    }

    let status = resp.status();
    let elapsed_ms = started.elapsed().as_millis() as u64;
    if status.is_server_error() {
        tracing::error!(
            request_id = %req_id,
            method = %method,
            path = %path,
            status = status.as_u16(),
            phase = "http_response",
            elapsed_ms,
            error_code = "http_5xx",
            "HTTP request completed with server error"
        );
    } else if elapsed_ms >= 1_000 {
        tracing::warn!(
            request_id = %req_id,
            method = %method,
            path = %path,
            status = status.as_u16(),
            phase = "http_response",
            elapsed_ms,
            slow = true,
            "Slow HTTP request completed"
        );
    } else if status.is_client_error() {
        tracing::debug!(
            request_id = %req_id,
            method = %method,
            path = %path,
            status = status.as_u16(),
            phase = "http_response",
            elapsed_ms,
            "HTTP request completed with client error"
        );
    }

    resp
}

async fn health_check() -> &'static str {
    "OK"
}

async fn readiness_check(State(state): State<Arc<AppState>>) -> Response {
    let sqlite_ok = state.db.check_read_write_health().is_ok();
    let tantivy_ok = state.search_indexer.is_healthy();
    let ready = sqlite_ok && tantivy_ok;
    let status = if ready {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (
        status,
        Json(json!({
            "status": if ready { "ready" } else { "not_ready" },
            "checks": {
                "sqlite_rw": if sqlite_ok { "ok" } else { "error" },
                "tantivy": if tantivy_ok { "ok" } else { "error" },
            }
        })),
    )
        .into_response()
}

async fn prometheus_metrics(State(state): State<Arc<AppState>>) -> Response {
    let http_requests = state
        .metrics
        .http_requests_total
        .load(std::sync::atomic::Ordering::Relaxed);
    let rate_limited = state
        .metrics
        .rate_limited_total
        .load(std::sync::atomic::Ordering::Relaxed);
    let ws_active = state.gateway_hub.total_connections();
    let uptime_secs = state.started_at.elapsed().as_secs();
    let db_healthy = if state.db.check_read_write_health().is_ok() {
        1
    } else {
        0
    };

    let relay_hosts = state.atproto.relay.store().count_hosts().unwrap_or(0);
    let relay_repos = state.atproto.relay.store().count_repos().unwrap_or(0);
    let relay_prom = state
        .atproto
        .relay
        .metrics()
        .render_prometheus(relay_hosts, relay_repos);

    let body = format!(
        "# HELP gpui_telegram_http_requests_total Total HTTP requests handled by the server\n\
         # TYPE gpui_telegram_http_requests_total counter\n\
         gpui_telegram_http_requests_total {http_requests}\n\
         # HELP gpui_telegram_ws_active_connections Active WebSocket client connections\n\
         # TYPE gpui_telegram_ws_active_connections gauge\n\
         gpui_telegram_ws_active_connections {ws_active}\n\
         # HELP gpui_telegram_uptime_seconds Server process uptime in seconds\n\
         # TYPE gpui_telegram_uptime_seconds gauge\n\
         gpui_telegram_uptime_seconds {uptime_secs}\n\
         # HELP gpui_telegram_db_healthy SQLite database read/write health (1=healthy, 0=unhealthy)\n\
         # TYPE gpui_telegram_db_healthy gauge\n\
         gpui_telegram_db_healthy {db_healthy}\n\
         # HELP gpui_telegram_rate_limited_total Total HTTP requests rejected with 429 Too Many Requests\n\
         # TYPE gpui_telegram_rate_limited_total counter\n\
         gpui_telegram_rate_limited_total {rate_limited}\n\
         {relay_prom}"
    );

    Response::builder()
        .status(StatusCode::OK)
        .header(
            axum::http::header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )
        .body(axum::body::Body::from(body))
        .unwrap_or_default()
}

async fn server_status(State(state): State<Arc<AppState>>) -> Json<Value> {
    let base = state.config.normalized_public_base_url();
    Json(json!({
        "server": "gpui_telegram_server",
        "status": "healthy",
        "version": env!("CARGO_PKG_VERSION"),
        "public_base_url": base,
        "bot_api_base": format!("{base}/bot"),
        "turn_enabled": state.config.turn_enabled(),
        "auth_methods": [
            "password", "split_key_v2", "phone_otp", "email_otp",
            "2fa", "qr_pair", "passkey", "alipay"
        ],
        "max_upload_bytes": state.config.max_upload_bytes,
        "capabilities": [
            "auth", "phone_otp", "email_otp", "2fa", "qr_pair", "passkey",
            "chats", "topics", "folders", "drafts", "invites", "pins",
            "messaging_pts", "reactions", "polls", "media_cas_206",
            "stickers", "gifs", "stories", "calls_webrtc", "tantivy_search",
            "statistics", "export", "wallet_stars", "acp_durable",
            "hermes_agent", "hermes_gateway", "openai_compat", "acp_json_rpc",
            "auto_update_relay", "official_mcp_oauth21", "remote_control",
            "remote_assist", "community", "fabushi_harness", "orca",
            "atproto", "bluesky", "atproto_pds", "atproto_relay",
            "bsky_appview", "bsky_feedgen", "bsky_ozone", "jetstream"
        ]
    }))
}

#[derive(Debug, Deserialize)]
pub struct RegisterRequest {
    pub username: String,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default = "default_first_name")]
    pub first_name: String,
    pub last_name: Option<String>,
    #[serde(default = "default_device_name")]
    pub device_name: String,
    #[serde(default)]
    pub auto_welcome: bool,
    #[serde(default)]
    pub auth_version: Option<i32>,
    #[serde(default)]
    pub auth_salt_b64: Option<String>,
    #[serde(default)]
    pub auth_verifier_b64: Option<String>,
    #[serde(default)]
    pub kdf_params: Option<gpui_telegram_proto::user_vault::Argon2KdfParamsDto>,
}

fn default_first_name() -> String {
    "User".into()
}

fn default_device_name() -> String {
    "GPUI Desktop".into()
}

struct ResolvedRegisterAuth {
    secret_to_hash: String,
    auth_version: i32,
    auth_salt_b64: Option<String>,
    kdf_params: Option<gpui_telegram_proto::user_vault::Argon2KdfParamsDto>,
}

fn resolve_register_auth(
    auth_version: Option<i32>,
    password: Option<&str>,
    min_v1_password_chars: usize,
    auth_salt_b64: Option<&str>,
    auth_verifier_b64: Option<&str>,
    kdf_params: Option<gpui_telegram_proto::user_vault::Argon2KdfParamsDto>,
) -> Result<ResolvedRegisterAuth, Response> {
    match auth_version {
        None | Some(1) => {
            let pw = password.unwrap_or("");
            if pw.trim().is_empty() {
                return Err((
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "invalid_credentials", "message": "Password cannot be empty" })),
                )
                    .into_response());
            }
            if pw.len() < min_v1_password_chars {
                return Err((
                    StatusCode::BAD_REQUEST,
                    Json(
                        json!({ "error": "invalid_password", "message": "密码至少需要 8 位字符" }),
                    ),
                )
                    .into_response());
            }
            if pw.as_bytes().len() > crate::auth::MAX_PASSWORD_BYTES {
                return Err((
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "invalid_credentials", "message": "password must not exceed 1024 bytes" })),
                )
                    .into_response());
            }
            Ok(ResolvedRegisterAuth {
                secret_to_hash: pw.to_string(),
                auth_version: 1,
                auth_salt_b64: None,
                kdf_params: None,
            })
        }
        Some(2) => {
            let salt = auth_salt_b64
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    crate::routes::err_resp(
                        StatusCode::BAD_REQUEST,
                        "missing_auth_salt",
                        "auth_salt_b64 is required when auth_version == 2",
                    )
                })?;
            crate::routes::user_vault::validate_split_key_salt_b64(salt)?;
            let verifier = auth_verifier_b64
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    crate::routes::err_resp(
                        StatusCode::BAD_REQUEST,
                        "missing_auth_verifier",
                        "auth_verifier_b64 is required when auth_version == 2",
                    )
                })?;
            crate::routes::user_vault::validate_split_key_verifier_b64(verifier)?;
            let params = kdf_params.unwrap_or_default();
            crate::routes::user_vault::validate_kdf_params(params)?;
            Ok(ResolvedRegisterAuth {
                secret_to_hash: verifier.to_string(),
                auth_version: 2,
                auth_salt_b64: Some(salt.to_string()),
                kdf_params: Some(params),
            })
        }
        Some(_) => Err(crate::routes::err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_auth_version",
            "auth_version must be 1 or 2",
        )),
    }
}

async fn auth_register(
    State(state): State<Arc<AppState>>,
    Json(req): Json<RegisterRequest>,
) -> Response {
    let username_clean = req.username.trim();
    if username_clean.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid_credentials", "message": "Username cannot be empty" })),
        )
            .into_response();
    }
    if username_clean.chars().count() > crate::auth::MAX_USERNAME_CHARS {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid_credentials", "message": "username must be 1..=128 characters" })),
        )
            .into_response();
    }
    let resolved_auth = match resolve_register_auth(
        req.auth_version,
        req.password.as_deref(),
        1,
        req.auth_salt_b64.as_deref(),
        req.auth_verifier_b64.as_deref(),
        req.kdf_params,
    ) {
        Ok(r) => r,
        Err(resp) => return resp,
    };

    // Check if user already exists in SQLite
    match state.db.get_user_by_username(username_clean) {
        Ok(Some(_)) => {
            return (
                StatusCode::CONFLICT,
                Json(json!({
                    "error": "user_already_exists",
                    "message": format!("Username already registered: {}", username_clean)
                })),
            )
                .into_response();
        }
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "database_error", "message": e.to_string() })),
            )
                .into_response();
        }
        Ok(None) => {}
    }

    // Register user in memory (for v2, hashes `auth_verifier_b64`, never raw password)
    let sm = Arc::clone(&state.session_manager);
    let username_bg = username_clean.to_string();
    let secret_bg = resolved_auth.secret_to_hash.clone();
    let first_bg = req.first_name.clone();
    let last_bg = req.last_name.clone();
    let dev_bg = req.device_name.clone();
    let reg_result = match tokio::task::spawn_blocking(move || {
        sm.register(&username_bg, &secret_bg, &first_bg, last_bg, &dev_bg)
    })
    .await
    {
        Ok(res) => res,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "internal_error", "message": e.to_string() })),
            )
                .into_response();
        }
    };
    match reg_result {
        Ok((user, session, token)) => {
            // Persist user record to SQLite database
            let now_ms = user.created_at.timestamp_millis();
            let db_user = crate::db::schema::UserRecord {
                user_id: user.user_id,
                username: Some(user.username.clone()),
                phone: None,
                first_name: user.first_name.clone(),
                last_name: user.last_name.clone(),
                bio: None,
                password_hash: Some(user.password_hash.clone()),
                is_bot: false,
                is_verified: false,
                is_support: false,
                is_scam: false,
                is_fake: false,
                profile_photo_file_id: None,
                account_generation: 1,
                created_at_ms: now_ms,
                updated_at_ms: now_ms,
            };

            if let Err(e) = state.db.create_user(&db_user) {
                tracing::error!("Failed to persist user to SQLite: {}", e);
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "error": "database_error", "message": e.to_string() })),
                )
                    .into_response();
            }
            if resolved_auth.auth_version == 2 {
                if let Err(e) = state.db.set_user_split_key_params(
                    user.user_id,
                    2,
                    resolved_auth.auth_salt_b64.as_deref(),
                    resolved_auth.kdf_params,
                ) {
                    tracing::error!("Failed to persist split-key metadata: {}", e);
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({ "error": "database_error", "message": e.to_string() })),
                    )
                        .into_response();
                }
            }

            // Issue session via PersistentSessionStore (not cached in SessionManager)
            state.session_manager.revoke_session(&session.session_id);
            let (sess_rec, persistent_token) = match state.session_store.issue_session(
                user.user_id.raw(),
                &req.device_name,
                "gpui_desktop",
                "0.1.0",
                1,
                30 * 24 * 3600,
            ) {
                Ok(pair) => pair,
                Err(_) => (
                    crate::auth::session_store::SessionRecord {
                        session_id: session.session_id,
                        user_id: user.user_id.raw(),
                        device_id: req.device_name.clone(),
                        client_type: "gpui_desktop".into(),
                        app_version: "0.1.0".into(),
                        ip_address: None,
                        location_desc: None,
                        account_generation: 1,
                        created_at_ms: session.created_at.timestamp_millis(),
                        last_active_ms: session.created_at.timestamp_millis(),
                        expires_at_ms: session.expires_at.timestamp_millis(),
                        revoked_at_ms: None,
                    },
                    token,
                ),
            };
            if req.auto_welcome {
                let _ = ensure_user_welcome_bot(&state, user.user_id, Some(&user.first_name));
            }
            let atp_link = crate::atproto_bridge::identity::ensure_human_atproto_identity(
                &state,
                user.user_id.raw() as i64,
            )
            .await
            .ok();

            let mut resp_json = json!({
                "user_id": user.user_id.raw(),
                "username": user.username,
                "first_name": user.first_name,
                "session_id": sess_rec.session_id,
                "token": persistent_token,
                "created_at": user.created_at,
                "auth_version": resolved_auth.auth_version,
            });
            if let Some(link) = atp_link
                && let Some(obj) = resp_json.as_object_mut()
            {
                obj.insert("did".to_owned(), json!(link.did));
                obj.insert("handle".to_owned(), json!(link.atproto_handle));
            }

            (StatusCode::CREATED, Json(resp_json)).into_response()
        }
        Err(AuthError::UserAlreadyExists(msg)) => (
            StatusCode::CONFLICT,
            Json(json!({ "error": "user_already_exists", "message": msg })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "registration_failed", "message": e.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
pub struct LoginRequest {
    pub username: String,
    #[serde(default)]
    pub password: String,
    #[serde(default = "default_device_name")]
    pub device_name: String,
    #[serde(default)]
    pub auth_verifier_b64: Option<String>,
}

async fn auth_login(State(state): State<Arc<AppState>>, Json(req): Json<LoginRequest>) -> Response {
    if req.username.trim().chars().count() > crate::auth::MAX_USERNAME_CHARS
        || req.password.as_bytes().len() > crate::auth::MAX_PASSWORD_BYTES
    {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "invalid_credentials", "message": "Invalid username or password" })),
        )
            .into_response();
    }
    if let Some(ref verifier) = req.auth_verifier_b64 {
        if verifier.trim().as_bytes().len() > crate::auth::MAX_PASSWORD_BYTES {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "error": "invalid_credentials", "message": "Invalid username or password" })),
            )
                .into_response();
        }
    }

    // 1. Check authoritative SQLite user store first (supports username or email & multi-node login)
    match state
        .db
        .get_user_split_key_auth_by_identifier(&req.username)
    {
        Ok(Some(db_user)) => {
            let verify_pair: Option<(String, String)> = if db_user.auth_version == 2 {
                req.auth_verifier_b64
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .and_then(|v| {
                        db_user
                            .password_hash
                            .as_deref()
                            .map(|h| (v.to_string(), h.to_string()))
                    })
            } else if !req.password.is_empty() {
                db_user
                    .password_hash
                    .as_deref()
                    .map(|h| (req.password.clone(), h.to_string()))
            } else {
                None
            };
            let verified = match verify_pair {
                Some((secret, hash)) => tokio::task::spawn_blocking(move || {
                    crate::auth::verify_password(&secret, &hash)
                })
                .await
                .unwrap_or(false),
                None => false,
            };

            if verified {
                if let Ok(tfa) = state.db.get_two_factor_status(db_user.user_id) {
                    if tfa.has_password {
                        let challenge_token = format!("tfa_{}", Uuid::new_v4().simple());
                        let exp = Utc::now().timestamp_millis() + 600_000;
                        let _ = state.db.create_two_factor_challenge(
                            &challenge_token,
                            db_user.user_id,
                            exp,
                        );
                        return (
                            StatusCode::OK,
                            Json(json!({
                                "requires_2fa": true,
                                "challenge_token": challenge_token,
                                "hint": tfa.hint,
                                "user_id": db_user.user_id.raw(),
                            })),
                        )
                            .into_response();
                    }
                }
                let username = db_user
                    .username
                    .clone()
                    .unwrap_or_else(|| req.username.clone());
                match state.session_store.issue_session(
                    db_user.user_id.raw(),
                    &req.device_name,
                    "gpui_desktop",
                    env!("CARGO_PKG_VERSION"),
                    db_user.account_generation.max(1),
                    30 * 24 * 3600,
                ) {
                    Ok((sess_rec, raw_token)) => {
                        let expires_at =
                            chrono::DateTime::from_timestamp_millis(sess_rec.expires_at_ms)
                                .unwrap_or_else(Utc::now);
                        let atp_link =
                            crate::atproto_bridge::identity::ensure_human_atproto_identity(
                                &state,
                                db_user.user_id.raw() as i64,
                            )
                            .await
                            .ok();
                        let mut resp_json = json!({
                            "user_id": db_user.user_id.raw(),
                            "username": username,
                            "first_name": db_user.first_name,
                            "session_id": sess_rec.session_id,
                            "token": raw_token,
                            "expires_at": expires_at,
                            "auth_version": db_user.auth_version,
                        });
                        if let Some(link) = atp_link
                            && let Some(obj) = resp_json.as_object_mut()
                        {
                            obj.insert("did".to_owned(), json!(link.did));
                            obj.insert("handle".to_owned(), json!(link.atproto_handle));
                        }
                        return (StatusCode::OK, Json(resp_json)).into_response();
                    }
                    Err(e) => {
                        return (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(json!({ "error": "database_error", "message": e.to_string() })),
                        )
                            .into_response();
                    }
                }
            } else {
                return (
                    StatusCode::UNAUTHORIZED,
                    Json(json!({
                        "error": "invalid_credentials",
                        "message": "Invalid username or password"
                    })),
                )
                    .into_response();
            }
        }
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "database_error", "message": e.to_string() })),
            )
                .into_response();
        }
        Ok(None) => {}
    }

    if req.auth_verifier_b64.is_some() {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "error": "invalid_credentials",
                "message": "Invalid username or password"
            })),
        )
            .into_response();
    }

    // 2. Fallback to in-memory session manager (legacy in-memory-only unit test users)
    let sm = Arc::clone(&state.session_manager);
    let u_bg = req.username.clone();
    let p_bg = req.password.clone();
    let d_bg = req.device_name.clone();
    let login_res = match tokio::task::spawn_blocking(move || sm.login(&u_bg, &p_bg, &d_bg)).await {
        Ok(res) => res,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "internal_error", "message": e.to_string() })),
            )
                .into_response();
        }
    };
    match login_res {
        Ok((user, session, token)) => {
            if let Ok(tfa) = state.db.get_two_factor_status(user.user_id) {
                if tfa.has_password {
                    state.session_manager.revoke_session(&session.session_id);
                    let challenge_token = format!("tfa_{}", Uuid::new_v4().simple());
                    let exp = Utc::now().timestamp_millis() + 600_000;
                    let _ =
                        state
                            .db
                            .create_two_factor_challenge(&challenge_token, user.user_id, exp);
                    return (
                        StatusCode::OK,
                        Json(json!({
                            "requires_2fa": true,
                            "challenge_token": challenge_token,
                            "hint": tfa.hint,
                            "user_id": user.user_id.raw(),
                        })),
                    )
                        .into_response();
                }
            }
            let atp_link = crate::atproto_bridge::identity::ensure_human_atproto_identity(
                &state,
                user.user_id.raw() as i64,
            )
            .await
            .ok();
            let mut resp_json = json!({
                "user_id": user.user_id.raw(),
                "username": user.username,
                "first_name": user.first_name,
                "session_id": session.session_id,
                "token": token,
                "expires_at": session.expires_at,
                "auth_version": 1,
            });
            if let Some(link) = atp_link
                && let Some(obj) = resp_json.as_object_mut()
            {
                obj.insert("did".to_owned(), json!(link.did));
                obj.insert("handle".to_owned(), json!(link.atproto_handle));
            }
            (StatusCode::OK, Json(resp_json)).into_response()
        }
        Err(_) => (
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "error": "invalid_credentials",
                "message": "Invalid username or password"
            })),
        )
            .into_response(),
    }
}

// ============================================================================
// Milestone 2 Auth Extension Models & Handlers (Email & Alipay)
// ============================================================================

#[derive(Debug, Deserialize)]
pub struct SendEmailCodeRequest {
    pub email: String,
}

#[derive(Debug, Serialize)]
pub struct SendEmailCodeResponse {
    pub ok: bool,
    pub cooldown_seconds: u32,
    pub expires_in_seconds: u32,
    pub expires_at_ms: i64,
    pub resend_after_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub debug_code: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct EmailRegisterRequest {
    pub email: String,
    pub code: String,
    pub username: String,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default = "default_first_name")]
    pub first_name: String,
    pub last_name: Option<String>,
    #[serde(default = "default_device_name")]
    pub device_name: String,
    #[serde(default)]
    pub auth_version: Option<i32>,
    #[serde(default)]
    pub auth_salt_b64: Option<String>,
    #[serde(default)]
    pub auth_verifier_b64: Option<String>,
    #[serde(default)]
    pub kdf_params: Option<gpui_telegram_proto::user_vault::Argon2KdfParamsDto>,
}

#[derive(Debug, Deserialize, Default)]
pub struct AlipayStartRequest {
    #[serde(default = "default_device_name")]
    pub device_name: String,
}

#[derive(Debug, Serialize)]
pub struct AlipayStartResponse {
    pub attempt_id: String,
    pub auth_url: String,
    pub qr_payload: String,
    pub expires_at_ms: i64,
    pub poll_after_ms: u64,
}

#[derive(Debug, Deserialize, Default)]
pub struct AlipayCallbackRequest {
    pub auth_code: Option<String>,
    pub code: Option<String>,
    pub state: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct AlipaySimulateScanRequest {
    pub attempt_id: String,
    pub mock_alipay_user_id: Option<String>,
    pub mock_nickname: Option<String>,
}

fn is_cloud_bridge_enabled(state: &AppState) -> bool {
    if std::env::var("GPUI_OFFLINE_TEST").is_ok() {
        return false;
    }
    if std::env::var("GPUI_ENABLE_CLOUD_BRIDGE").is_ok() {
        return true;
    }
    let db_path = state.config.resolve_db_path();
    !db_path.is_empty() && db_path != ":memory:"
}

fn is_synthetic_test_email(email: &str) -> bool {
    email.ends_with("@example.com")
        || email.ends_with(".invalid")
        || email.ends_with(".test")
        || email.ends_with("@localhost")
}

fn bridge_http_client() -> &'static reqwest::Client {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(5))
            .pool_idle_timeout(std::time::Duration::from_secs(60))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    })
}

async fn curl_http_request(
    method: &str,
    url: &str,
    body: Option<&Value>,
    timeout_secs: u64,
) -> Option<(u16, String)> {
    let parsed_method = reqwest::Method::from_bytes(method.as_bytes()).ok()?;
    let mut req = bridge_http_client()
        .request(parsed_method, url)
        .timeout(std::time::Duration::from_secs(timeout_secs))
        .header(reqwest::header::ACCEPT, "application/json");
    if let Some(json_body) = body {
        req = req.json(json_body);
    }
    let resp = req.send().await.ok()?;
    let status = resp.status().as_u16();
    let body_str = resp.text().await.unwrap_or_default();
    Some((status, body_str))
}

async fn auth_email_send_code(
    State(state): State<Arc<AppState>>,
    Json(req): Json<SendEmailCodeRequest>,
) -> Response {
    let email_clean = req.email.trim().to_lowercase();
    if email_clean.len() < 3
        || email_clean.len() > 254
        || !email_clean.contains('@')
        || !email_clean.contains('.')
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid_email", "message": "请输入有效邮箱地址" })),
        )
            .into_response();
    }

    if state
        .session_manager
        .get_user_by_email(&email_clean)
        .is_some()
        || state
            .db
            .get_user_by_email(&email_clean)
            .map(|u| u.is_some())
            .unwrap_or(false)
    {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "error": "email_already_registered", "message": "该邮箱已注册，请直接登录" })),
        )
            .into_response();
    }

    let now_ms = Utc::now().timestamp_millis();

    if let Ok(Some(existing)) = state.db.get_latest_email_challenge(&email_clean) {
        if now_ms < existing.cooldown_until_ms {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({
                    "error": "rate_limited",
                    "message": "验证码发送过于频繁，请稍后再试",
                    "resend_after_ms": existing.cooldown_until_ms
                })),
            )
                .into_response();
        }
    }

    let code = crate::auth::session_manager::generate_verification_code();
    let code_hash = crate::auth::session_manager::hash_verification_code(&code);
    let challenge_id = Uuid::new_v4().to_string();
    let cooldown_until_ms = now_ms + 60_000;
    let expires_at_ms = now_ms + 600_000;

    let challenge = crate::db::schema::EmailChallengeRecord {
        challenge_id,
        email: email_clean.clone(),
        code_hash,
        attempts_left: 5,
        cooldown_until_ms,
        expires_at_ms,
        created_at_ms: now_ms,
    };

    if let Err(e) = state.db.save_email_challenge(&challenge) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "database_error", "message": e.to_string() })),
        )
            .into_response();
    }

    if is_cloud_bridge_enabled(&state) && !is_synthetic_test_email(&email_clean) {
        let gateway_base = std::env::var("FABUSHI_CLOUD_GATEWAY_URL")
            .unwrap_or_else(|_| "https://api.ombhrum.com".to_string());
        let send_url = format!(
            "{}/api/auth/send-verification-code",
            gateway_base.trim_end_matches('/')
        );
        let payload = json!({ "email": email_clean, "type": "register" });
        if let Some((status, body_text)) =
            curl_http_request("POST", &send_url, Some(&payload), 6).await
        {
            if status == 400 && body_text.contains("已被注册") {
                let reset_payload = json!({ "email": email_clean, "type": "reset" });
                let _ = curl_http_request("POST", &send_url, Some(&reset_payload), 6).await;
            }
        }
    }

    let expose_debug_otp = state.config.should_expose_debug_otp();
    let masked_email = fabushi_harness::engine::p0::mask_email_for_log(&email_clean);
    tracing::info!(
        email = %masked_email,
        debug_otp_enabled = expose_debug_otp,
        phase = "auth_email_code_sent",
        "Sent email registration code"
    );

    let debug_code = if expose_debug_otp { Some(code) } else { None };

    (
        StatusCode::OK,
        Json(SendEmailCodeResponse {
            ok: true,
            cooldown_seconds: 60,
            expires_in_seconds: 600,
            expires_at_ms,
            resend_after_ms: cooldown_until_ms,
            debug_code,
        }),
    )
        .into_response()
}

async fn auth_email_register(
    State(state): State<Arc<AppState>>,
    Json(req): Json<EmailRegisterRequest>,
) -> Response {
    let email_clean = req.email.trim().to_lowercase();
    let username_clean = req.username.trim();

    if email_clean.is_empty() || !email_clean.contains('@') {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid_email", "message": "请输入有效邮箱地址" })),
        )
            .into_response();
    }
    if username_clean.len() < 3 || username_clean.len() > 32 {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid_username", "message": "用户名长度需为 3–32 位字符" })),
        )
            .into_response();
    }
    let resolved_auth = match resolve_register_auth(
        req.auth_version,
        req.password.as_deref(),
        8,
        req.auth_salt_b64.as_deref(),
        req.auth_verifier_b64.as_deref(),
        req.kdf_params,
    ) {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    let code_clean = req.code.trim();
    if code_clean.len() != 6 || !code_clean.chars().all(|c| c.is_ascii_digit()) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid_code", "message": "验证码格式无效" })),
        )
            .into_response();
    }

    let challenge = match state.db.get_latest_email_challenge(&email_clean) {
        Ok(Some(c)) => c,
        Ok(None) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "challenge_not_found", "message": "请先获取验证码" })),
            )
                .into_response();
        }
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "database_error", "message": e.to_string() })),
            )
                .into_response();
        }
    };

    let now_ms = Utc::now().timestamp_millis();
    if now_ms > challenge.expires_at_ms {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "code_expired", "message": "验证码已失效，请重新获取" })),
        )
            .into_response();
    }
    if challenge.attempts_left <= 0 {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "code_expired", "message": "验证码尝试次数过多，请重新获取" })),
        )
            .into_response();
    }

    let mut code_valid =
        crate::auth::session_manager::verify_verification_code(code_clean, &challenge.code_hash);
    if !code_valid && is_cloud_bridge_enabled(&state) && !is_synthetic_test_email(&email_clean) {
        let gateway_base = std::env::var("FABUSHI_CLOUD_GATEWAY_URL")
            .unwrap_or_else(|_| "https://api.ombhrum.com".to_string());
        let reg_url = format!("{}/api/auth/register", gateway_base.trim_end_matches('/'));
        let probe_user = format!("gpui_{}", &Uuid::new_v4().simple().to_string()[..10]);
        let payload = json!({
            "username": probe_user,
            "email": email_clean,
            "password": req.password.as_deref().unwrap_or("split_key_v2_probe"),
            "verificationCode": code_clean
        });
        if let Some((status, body_text)) =
            curl_http_request("POST", &reg_url, Some(&payload), 6).await
        {
            if (200..300).contains(&status)
                || (status == 400 && body_text.contains("该邮箱已被注册"))
            {
                code_valid = true;
            }
        }
    }

    if !code_valid {
        let _ = state
            .db
            .decrement_email_challenge_attempts(&challenge.challenge_id);
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid_code", "message": "验证码不正确" })),
        )
            .into_response();
    }

    if let Ok(Some(_)) = state.db.get_user_by_email(&email_clean) {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "error": "email_already_registered", "message": "该邮箱已注册，请直接登录" })),
        )
            .into_response();
    }
    if let Ok(Some(_)) = state.db.get_user_by_username(username_clean) {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "error": "user_already_exists", "message": format!("Username already registered: {}", username_clean) })),
        )
            .into_response();
    }

    let _ = state.db.delete_email_challenge(&challenge.challenge_id);

    let sm = Arc::clone(&state.session_manager);
    let email_bg = email_clean.clone();
    let username_bg = username_clean.to_string();
    let secret_bg = resolved_auth.secret_to_hash.clone();
    let first_bg = req.first_name.clone();
    let last_bg = req.last_name.clone();
    let dev_bg = req.device_name.clone();
    let reg_result = match tokio::task::spawn_blocking(move || {
        sm.register_with_email(
            &email_bg,
            &username_bg,
            &secret_bg,
            &first_bg,
            last_bg,
            &dev_bg,
        )
    })
    .await
    {
        Ok(res) => res,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "internal_error", "message": e.to_string() })),
            )
                .into_response();
        }
    };

    match reg_result {
        Ok((user, session, token)) => {
            let now_ms = user.created_at.timestamp_millis();
            let db_user = crate::db::schema::UserRecord {
                user_id: user.user_id,
                username: Some(user.username.clone()),
                phone: None,
                first_name: user.first_name.clone(),
                last_name: user.last_name.clone(),
                bio: None,
                password_hash: Some(user.password_hash.clone()),
                is_bot: false,
                is_verified: false,
                is_support: false,
                is_scam: false,
                is_fake: false,
                profile_photo_file_id: None,
                account_generation: 1,
                created_at_ms: now_ms,
                updated_at_ms: now_ms,
            };

            if let Err(e) = state.db.create_user(&db_user) {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "error": "database_error", "message": e.to_string() })),
                )
                    .into_response();
            }
            let _ = state.db.set_user_email_verified(user.user_id, &email_clean);
            if resolved_auth.auth_version == 2 {
                if let Err(e) = state.db.set_user_split_key_params(
                    user.user_id,
                    2,
                    resolved_auth.auth_salt_b64.as_deref(),
                    resolved_auth.kdf_params,
                ) {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({ "error": "database_error", "message": e.to_string() })),
                    )
                        .into_response();
                }
            }

            state.session_manager.revoke_session(&session.session_id);
            let (sess_id, persistent_token, expires_at) = match state.session_store.issue_session(
                user.user_id.raw(),
                &req.device_name,
                "gpui_desktop",
                "0.1.0",
                1,
                30 * 24 * 3600,
            ) {
                Ok((rec, tok)) => (
                    rec.session_id,
                    tok,
                    chrono::DateTime::from_timestamp_millis(rec.expires_at_ms)
                        .unwrap_or(session.expires_at),
                ),
                Err(_) => (session.session_id, token, session.expires_at),
            };

            (
                StatusCode::CREATED,
                Json(json!({
                    "user_id": user.user_id.raw(),
                    "username": user.username,
                    "first_name": user.first_name,
                    "session_id": sess_id,
                    "token": persistent_token,
                    "expires_at": expires_at,
                    "auth_version": resolved_auth.auth_version,
                })),
            )
                .into_response()
        }
        Err(AuthError::UserAlreadyExists(msg)) => (
            StatusCode::CONFLICT,
            Json(json!({ "error": "user_already_exists", "message": msg })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "registration_failed", "message": e.to_string() })),
        )
            .into_response(),
    }
}

fn persist_alipay_user_and_session(
    state: &AppState,
    alipay_user_id: &str,
    nickname: &str,
    device_name: &str,
) -> (
    crate::auth::session_manager::UserRecord,
    SessionToken,
    String,
) {
    if let Ok(Some(existing_db_user)) = state.db.get_user_by_alipay_id(alipay_user_id) {
        let created_at = chrono::DateTime::from_timestamp_millis(existing_db_user.created_at_ms)
            .unwrap_or_else(Utc::now);
        let restored = crate::auth::session_manager::UserRecord {
            user_id: existing_db_user.user_id,
            username: existing_db_user
                .username
                .unwrap_or_else(|| format!("alipay_user_{}", existing_db_user.user_id.raw())),
            first_name: existing_db_user.first_name,
            last_name: existing_db_user.last_name,
            password_hash: existing_db_user.password_hash.unwrap_or_default(),
            created_at,
        };
        state
            .session_manager
            .restore_alipay_user(alipay_user_id, restored);
    }

    let (user, session, token) =
        state
            .session_manager
            .login_or_register_alipay(alipay_user_id, nickname, None, device_name);

    let now_ms = Utc::now().timestamp_millis();
    let db_user = crate::db::schema::UserRecord {
        user_id: user.user_id,
        username: Some(user.username.clone()),
        phone: None,
        first_name: user.first_name.clone(),
        last_name: user.last_name.clone(),
        bio: None,
        password_hash: None,
        is_bot: false,
        is_verified: false,
        is_support: false,
        is_scam: false,
        is_fake: false,
        profile_photo_file_id: None,
        account_generation: 1,
        created_at_ms: now_ms,
        updated_at_ms: now_ms,
    };
    let _ = state.db.create_user(&db_user);
    let _ = state
        .db
        .set_user_alipay_identity(user.user_id, alipay_user_id, nickname);

    state.session_manager.revoke_session(&session.session_id);
    if let Ok((rec, persistent_token)) = state.session_store.issue_session(
        user.user_id.raw(),
        device_name,
        "gpui_desktop",
        "0.1.0",
        1,
        30 * 24 * 3600,
    ) {
        let created_at =
            chrono::DateTime::from_timestamp_millis(rec.created_at_ms).unwrap_or_else(Utc::now);
        let expires_at =
            chrono::DateTime::from_timestamp_millis(rec.expires_at_ms).unwrap_or_else(Utc::now);
        let secret = persistent_token
            .split_once('.')
            .map(|(_, s)| s)
            .unwrap_or("");
        let tok = SessionToken::new_with_hash(
            rec.session_id,
            user.user_id,
            created_at,
            expires_at,
            device_name,
            SessionToken::hash_token(secret),
        );
        return (user, tok, persistent_token);
    }

    (user, session, token)
}

const DEFAULT_ALIPAY_APP_ID: &str = "2021005193647715";
const DEFAULT_ALIPAY_CLOUD_GATEWAY: &str = "https://api.ombhrum.com";

fn resolve_alipay_app_id() -> String {
    alipay_env_non_empty("ALIPAY_APP_ID").unwrap_or_else(|| DEFAULT_ALIPAY_APP_ID.to_string())
}

fn resolve_alipay_cloud_gateway_base() -> String {
    alipay_env_non_empty("FABUSHI_CLOUD_GATEWAY_URL")
        .map(|s| s.trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_ALIPAY_CLOUD_GATEWAY.to_string())
}

/// Resolves the Alipay OAuth `redirect_uri` for QR authorization.
///
/// Defaults to `{gateway}/api/auth/oauth/callback` on the custom domain (`api.ombhrum.com`)
/// rather than `/api/auth/alipay/callback`, because `/api/auth/alipay/callback` responds with a
/// 302 redirect to `*.workers.dev` (unreachable on mainland China mobile networks without VPN),
/// whereas `/api/auth/oauth/callback` is served directly on `api.ombhrum.com` via Cloudflare
/// internal Service Binding with zero `workers.dev` hop.
pub(crate) fn resolve_alipay_oauth_redirect_uri(gateway_base: &str) -> String {
    if let Some(explicit) = alipay_env_non_empty("FABUSHI_ALIPAY_OAUTH_REDIRECT_URI") {
        return explicit;
    }
    format!(
        "{}/api/auth/oauth/callback",
        gateway_base.trim_end_matches('/')
    )
}

/// Constructs an Alipay `publicAppAuthorize.htm` URL with `state` placed before `redirect_uri`
/// as recommended by Alipay Open Platform documentation (`https://opendocs.alipay.com/support/01rg6o`).
pub(crate) fn build_alipay_openauth_url(
    app_id: &str,
    state_token: &str,
    redirect_uri: &str,
) -> String {
    let mut url =
        url::Url::parse("https://openauth.alipay.com/oauth2/publicAppAuthorize.htm")
            .expect("static Alipay openauth URL must be valid");
    url.query_pairs_mut()
        .append_pair("app_id", app_id)
        .append_pair("scope", "auth_user")
        .append_pair("state", state_token)
        .append_pair("redirect_uri", redirect_uri);
    url.into()
}

/// Builds the canonical RSA2 signing string for Alipay OpenAPI gateway requests
/// (`alipay.system.oauth.token`, `alipay.user.info.share`, etc.).
///
/// Unlike async notification verification (which excludes `sign_type`), OpenAPI gateway requests
/// MUST include `sign_type` and exclude only `sign` and empty values.
pub(crate) fn alipay_openapi_request_sign_content(
    params: &std::collections::BTreeMap<String, String>,
) -> String {
    params
        .iter()
        .filter(|(k, v)| k.as_str() != "sign" && !v.is_empty())
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&")
}

fn extract_state_from_authorization_url(authorization_url: &str) -> Option<String> {
    if let Ok(parsed) = url::Url::parse(authorization_url) {
        if let Some((_, value)) = parsed.query_pairs().find(|(k, _)| k == "state") {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    authorization_url
        .split("state=")
        .nth(1)
        .and_then(|s| s.split('&').next())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn extract_upstream_alipay_identity(
    val: &Value,
    upstream_attempt_id: &str,
) -> (String, String) {
    let session_obj = val.get("session");
    let user_obj = session_obj
        .and_then(|s| s.get("user"))
        .or_else(|| val.get("user"));
    let read_id_value = |v: &Value| -> Option<String> {
        v.as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| v.as_u64().map(|n| n.to_string()))
            .or_else(|| v.as_i64().map(|n| n.to_string()))
    };
    let alipay_uid = user_obj
        .and_then(|u| {
            u.get("alipayProviderSubject")
                .or_else(|| u.get("alipayUserId"))
                .or_else(|| u.get("id"))
                .or_else(|| u.get("userId"))
                .and_then(read_id_value)
        })
        .or_else(|| {
            session_obj
                .and_then(|s| s.get("userId"))
                .and_then(read_id_value)
        })
        .unwrap_or_else(|| {
            format!(
                "alipay_{}",
                &upstream_attempt_id[..upstream_attempt_id.len().min(12)]
            )
        });
    let nickname = user_obj
        .and_then(|u| {
            u.get("alipayNickname")
                .or_else(|| u.get("nickname"))
                .or_else(|| u.get("username"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            session_obj
                .and_then(|s| s.get("username"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or("支付宝用户")
        .to_string();
    (alipay_uid, nickname)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum UpstreamAlipayPollOutcome {
    Pending,
    Completed { alipay_uid: String, nickname: String },
    Failed(String),
    Cancelled,
    Expired,
    AlreadyDelivered,
}

fn alipay_attempt_poll_lock(attempt_id: &str) -> Arc<tokio::sync::Mutex<()>> {
    static LOCKS: std::sync::OnceLock<
        parking_lot::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    > = std::sync::OnceLock::new();
    let registry = LOCKS.get_or_init(|| parking_lot::Mutex::new(HashMap::new()));
    let mut map = registry.lock();
    if map.len() >= 4_096 {
        map.retain(|_, lock| Arc::strong_count(lock) > 1);
    }
    map.entry(attempt_id.to_string())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

fn store_alipay_upstream_link(
    state: &AppState,
    attempt_id: &str,
    state_token: &str,
    upstream_id: &str,
    now_ms: i64,
) {
    if let Err(err) = state
        .db
        .save_oauth_upstream_link(attempt_id, state_token, upstream_id, now_ms)
    {
        tracing::warn!(
            attempt_id = %attempt_id,
            error = %err,
            "Failed to persist Alipay upstream link to SQLite"
        );
    }
    let mut map = state.alipay_upstream_attempts.write();
    if map.len() >= 4_096 {
        map.clear();
    }
    map.insert(attempt_id.to_string(), upstream_id.to_string());
    map.insert(state_token.to_string(), upstream_id.to_string());
}

fn lookup_alipay_upstream_id(
    state: &AppState,
    attempt_id: &str,
    state_token: &str,
) -> Option<String> {
    {
        let map = state.alipay_upstream_attempts.read();
        if let Some(found) = map.get(attempt_id).or_else(|| map.get(state_token)) {
            return Some(found.clone());
        }
    }
    if let Ok(Some(upstream_id)) = state
        .db
        .get_oauth_upstream_attempt_id(attempt_id, state_token)
    {
        let mut map = state.alipay_upstream_attempts.write();
        if map.len() < 4_096 {
            map.insert(attempt_id.to_string(), upstream_id.clone());
            map.insert(state_token.to_string(), upstream_id.clone());
        }
        return Some(upstream_id);
    }
    None
}

async fn start_upstream_canonical_alipay_oauth(
    state: &AppState,
) -> Result<Option<(String, String, String)>, String> {
    if !is_cloud_bridge_enabled(state) {
        return Ok(None);
    }
    let gateway_base = resolve_alipay_cloud_gateway_base();
    let app_id = resolve_alipay_app_id();
    let redirect_uri = resolve_alipay_oauth_redirect_uri(&gateway_base);
    let start_url = format!("{}/api/auth/oauth/start", gateway_base);
    let payload = json!({
        "provider": "alipay",
        "platform": "macos",
        "deviceId": "gpui-telegram-google-cloud"
    });

    let mut last_err = String::from("upstream Alipay OAuth start failed");
    for attempt_no in 0..2 {
        match curl_http_request("POST", &start_url, Some(&payload), 10).await {
            Some((status, body_str)) if (200..300).contains(&status) => {
                let val: Value = serde_json::from_str(&body_str)
                    .map_err(|e| format!("invalid upstream OAuth start JSON: {e}"))?;
                let upstream_attempt_id = val
                    .get("attemptId")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| "upstream OAuth start response missing attemptId".to_string())?
                    .to_string();
                let authorization_url = val
                    .get("authorizationUrl")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| {
                        "upstream OAuth start response missing authorizationUrl".to_string()
                    })?;
                let state_param = extract_state_from_authorization_url(authorization_url)
                    .filter(|s| s.starts_with("fbs_"))
                    .ok_or_else(|| {
                        "upstream OAuth start response missing canonical fbs_ state".to_string()
                    })?;
                let direct_openauth_url =
                    build_alipay_openauth_url(&app_id, &state_param, &redirect_uri);
                return Ok(Some((
                    upstream_attempt_id,
                    direct_openauth_url,
                    state_param,
                )));
            }
            Some((status, body_str)) => {
                last_err = format!("upstream OAuth start returned HTTP {status}: {body_str}");
                if status < 500 && status != 429 {
                    break;
                }
            }
            None => {
                last_err = "upstream OAuth start transport timeout or connection error".to_string();
            }
        }
        if attempt_no == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
    }

    tracing::warn!(error = %last_err, "Failed to start upstream Alipay OAuth attempt");
    Err(last_err)
}

async fn poll_upstream_canonical_alipay_oauth(
    state: &AppState,
    upstream_attempt_id: &str,
) -> UpstreamAlipayPollOutcome {
    if !is_cloud_bridge_enabled(state) {
        return UpstreamAlipayPollOutcome::Pending;
    }
    let gateway_base = resolve_alipay_cloud_gateway_base();
    let poll_url = format!("{}/api/auth/oauth/attempts/{}", gateway_base, upstream_attempt_id);
    let Some((status_code, body_str)) = curl_http_request("GET", &poll_url, None, 8).await else {
        return UpstreamAlipayPollOutcome::Pending;
    };
    if status_code == 404 {
        return UpstreamAlipayPollOutcome::Expired;
    }
    if status_code == 410 {
        return UpstreamAlipayPollOutcome::AlreadyDelivered;
    }
    if !(200..300).contains(&status_code) {
        return UpstreamAlipayPollOutcome::Pending;
    }
    let Ok(val) = serde_json::from_str::<Value>(&body_str) else {
        return UpstreamAlipayPollOutcome::Pending;
    };
    let status = val
        .get("status")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    match status {
        "completed" | "complete" => {
            let (alipay_uid, nickname) = extract_upstream_alipay_identity(&val, upstream_attempt_id);
            UpstreamAlipayPollOutcome::Completed {
                alipay_uid,
                nickname,
            }
        }
        "failed" => {
            let msg = val
                .get("message")
                .or_else(|| val.get("error"))
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("支付宝身份验证未完成，请刷新二维码重试")
                .to_string();
            UpstreamAlipayPollOutcome::Failed(msg)
        }
        "cancelled" | "canceled" => UpstreamAlipayPollOutcome::Cancelled,
        "expired" => UpstreamAlipayPollOutcome::Expired,
        _ => UpstreamAlipayPollOutcome::Pending,
    }
}

async fn sync_upstream_alipay_attempt_if_pending(
    state: &AppState,
    attempt: &mut crate::db::schema::OAuthAttemptRecord,
    device_name: &str,
) -> Option<String> {
    if attempt.status != "pending" {
        return None;
    }
    let upstream_id = lookup_alipay_upstream_id(state, &attempt.attempt_id, &attempt.state)?;
    let poll_lock = alipay_attempt_poll_lock(&attempt.attempt_id);
    let _guard = poll_lock.lock().await;

    // Re-read attempt after acquiring per-attempt lock so concurrent polls cannot double-consume
    // the upstream one-time session delivery (which returns HTTP 410 on the second read).
    if let Ok(Some(fresh)) = state.db.get_oauth_attempt(&attempt.attempt_id) {
        *attempt = fresh;
        if attempt.status != "pending" {
            return None;
        }
    }

    match poll_upstream_canonical_alipay_oauth(state, &upstream_id).await {
        UpstreamAlipayPollOutcome::Completed {
            alipay_uid,
            nickname,
        } => {
            let (user, session, token) =
                persist_alipay_user_and_session(state, &alipay_uid, &nickname, device_name);
            let session_json = json!({
                "user_id": user.user_id.raw(),
                "username": user.username,
                "first_name": user.first_name,
                "session_id": session.session_id,
                "token": token,
                "expires_at": session.expires_at,
                "alipay_user_id": alipay_uid
            });
            let _ = state
                .db
                .complete_oauth_attempt(&attempt.attempt_id, &session_json.to_string());
            attempt.status = "completed".into();
            attempt.session_json = Some(session_json.to_string());
            None
        }
        UpstreamAlipayPollOutcome::Failed(msg) => {
            let _ = state
                .db
                .update_oauth_attempt_status_if_pending(&attempt.attempt_id, "failed");
            attempt.status = "failed".into();
            Some(msg)
        }
        UpstreamAlipayPollOutcome::Cancelled => {
            let _ = state
                .db
                .update_oauth_attempt_status_if_pending(&attempt.attempt_id, "cancelled");
            attempt.status = "cancelled".into();
            Some("已取消支付宝授权，请重新扫码".to_string())
        }
        UpstreamAlipayPollOutcome::Expired => {
            let _ = state
                .db
                .update_oauth_attempt_status_if_pending(&attempt.attempt_id, "expired");
            attempt.status = "expired".into();
            Some("二维码已过期，请刷新重试".to_string())
        }
        UpstreamAlipayPollOutcome::AlreadyDelivered => {
            if let Ok(Some(fresh)) = state.db.get_oauth_attempt(&attempt.attempt_id) {
                *attempt = fresh;
                if attempt.status == "completed" {
                    return None;
                }
            }
            let _ = state
                .db
                .update_oauth_attempt_status_if_pending(&attempt.attempt_id, "expired");
            attempt.status = "expired".into();
            Some("登录会话已领取或已失效，请刷新二维码重试".to_string())
        }
        UpstreamAlipayPollOutcome::Pending => None,
    }
}

async fn auth_alipay_start(
    State(state): State<Arc<AppState>>,
    body: Option<Json<AlipayStartRequest>>,
) -> Response {
    let _req = body.map(|b| b.0).unwrap_or_default();
    let attempt_id = Uuid::new_v4().to_string();
    let mut state_token = format!("fbs_{}", Uuid::new_v4().simple());
    let now_ms = Utc::now().timestamp_millis();
    let expires_at_ms = now_ms + 600_000;

    let app_id = resolve_alipay_app_id();
    let gateway_base = resolve_alipay_cloud_gateway_base();
    let redirect_uri = resolve_alipay_oauth_redirect_uri(&gateway_base);
    let mut auth_url = build_alipay_openauth_url(&app_id, &state_token, &redirect_uri);

    match start_upstream_canonical_alipay_oauth(&state).await {
        Ok(Some((upstream_id, upstream_url, upstream_state))) => {
            auth_url = upstream_url;
            state_token = upstream_state;
            store_alipay_upstream_link(&state, &attempt_id, &state_token, &upstream_id, now_ms);
        }
        Ok(None) => {}
        Err(reason) => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({
                    "error": "alipay_upstream_unavailable",
                    "message": "支付宝登录服务暂时不可用，请点击刷新重试",
                    "detail": reason
                })),
            )
                .into_response();
        }
    }

    let attempt = crate::db::schema::OAuthAttemptRecord {
        attempt_id: attempt_id.clone(),
        provider: "alipay".into(),
        state: state_token,
        status: "pending".into(),
        session_json: None,
        delivered_at_ms: None,
        expires_at_ms,
        created_at_ms: now_ms,
    };

    if let Err(e) = state.db.create_oauth_attempt(&attempt) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "database_error", "message": e.to_string() })),
        )
            .into_response();
    }

    (
        StatusCode::OK,
        Json(AlipayStartResponse {
            attempt_id,
            auth_url: auth_url.clone(),
            qr_payload: auth_url,
            expires_at_ms,
            poll_after_ms: 1000,
        }),
    )
        .into_response()
}

async fn auth_alipay_poll(
    State(state): State<Arc<AppState>>,
    Path(attempt_id): Path<String>,
) -> Response {
    let mut attempt = match state.db.get_oauth_attempt(&attempt_id) {
        Ok(Some(a)) => a,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": "oauth_attempt_not_found", "message": "登录会话不存在或已失效" })),
            )
                .into_response();
        }
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "database_error", "message": e.to_string() })),
            )
                .into_response();
        }
    };

    let now_ms = Utc::now().timestamp_millis();
    if attempt.expires_at_ms <= now_ms && attempt.status == "pending" {
        let _ = state
            .db
            .update_oauth_attempt_status_if_pending(&attempt_id, "expired");
        return (
            StatusCode::OK,
            Json(json!({ "status": "expired", "message": "二维码已过期，请刷新重试" })),
        )
            .into_response();
    }

    let status_message =
        sync_upstream_alipay_attempt_if_pending(&state, &mut attempt, "GPUI Desktop Client").await;

    if attempt.status != "completed" {
        let mut resp = json!({ "status": attempt.status });
        if let Some(msg) = status_message {
            resp["message"] = Value::String(msg);
        } else if attempt.status == "failed" {
            resp["error"] = Value::String("alipay_auth_failed".into());
            resp["message"] = Value::String("支付宝身份验证未完成，请刷新二维码重试".into());
        } else if attempt.status == "cancelled" {
            resp["message"] = Value::String("已取消支付宝授权，请重新扫码".into());
        } else if attempt.status == "expired" {
            resp["message"] = Value::String("二维码已过期，请刷新重试".into());
        }
        return (StatusCode::OK, Json(resp)).into_response();
    }

    match state.db.claim_oauth_attempt_session(&attempt_id, now_ms) {
        Ok(Some(session_json_str)) => {
            let session_val: Value = serde_json::from_str(&session_json_str).unwrap_or(Value::Null);
            let token_str = session_val
                .get("token")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let user_id_num = session_val.get("user_id").and_then(|v| v.as_u64());
            let username_str = session_val
                .get("username")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let first_name_str = session_val
                .get("first_name")
                .and_then(|v| v.as_str())
                .unwrap_or("支付宝用户")
                .to_string();
            let user_dto = user_id_num.map(|uid| {
                json!({
                    "user_id": uid,
                    "username": username_str,
                    "first_name": first_name_str
                })
            });
            (
                StatusCode::OK,
                Json(json!({
                    "status": "completed",
                    "token": token_str,
                    "user_id": user_id_num,
                    "username": username_str,
                    "user": user_dto,
                    "session": session_val
                })),
            )
                .into_response()
        }
        Ok(None) => (
            StatusCode::GONE,
            Json(json!({
                "error": "session_already_delivered",
                "message": "登录凭证已领取或已失效"
            })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "database_error", "message": e.to_string() })),
        )
            .into_response(),
    }
}

async fn exchange_alipay_auth_code_direct(auth_code: &str) -> Option<(String, String)> {
    let private_key = alipay_env_non_empty("ALIPAY_PRIVATE_KEY")?;
    let app_id = resolve_alipay_app_id();
    let gateway_url = if alipay_env_non_empty("ALIPAY_USE_SANDBOX").as_deref() == Some("true") {
        "https://openapi-sandbox.dl.alipaydev.com/gateway.do"
    } else {
        "https://openapi.alipay.com/gateway.do"
    };

    let shanghai_now = Utc::now() + chrono::Duration::hours(8);
    let timestamp = shanghai_now.format("%Y-%m-%d %H:%M:%S").to_string();

    let mut token_params = std::collections::BTreeMap::new();
    token_params.insert("app_id".to_string(), app_id.clone());
    token_params.insert("method".to_string(), "alipay.system.oauth.token".to_string());
    token_params.insert("format".to_string(), "JSON".to_string());
    token_params.insert("charset".to_string(), "utf-8".to_string());
    token_params.insert("sign_type".to_string(), "RSA2".to_string());
    token_params.insert("timestamp".to_string(), timestamp.clone());
    token_params.insert("version".to_string(), "1.0".to_string());
    token_params.insert("grant_type".to_string(), "authorization_code".to_string());
    token_params.insert("code".to_string(), auth_code.to_string());

    let canonical = alipay_openapi_request_sign_content(&token_params);
    let sign = alipay_sign_rsa2(&canonical, &private_key).ok()?;
    token_params.insert("sign".to_string(), sign);

    let resp = bridge_http_client()
        .post(gateway_url)
        .timeout(std::time::Duration::from_secs(8))
        .form(&token_params)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let val: Value = resp.json().await.ok()?;
    let token_resp = val.get("alipay_system_oauth_token_response")?;
    let access_token = token_resp
        .get("access_token")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let uid = token_resp
        .get("open_id")
        .or_else(|| token_resp.get("user_id"))
        .or_else(|| token_resp.get("alipay_user_id"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();

    // Best-effort profile lookup: if `alipay.user.info.share` returns a permission/partial error,
    // gracefully retain the verified `uid` and default nickname rather than failing the login.
    let mut nickname = "支付宝用户".to_string();
    let mut info_params = std::collections::BTreeMap::new();
    info_params.insert("app_id".to_string(), app_id);
    info_params.insert("method".to_string(), "alipay.user.info.share".to_string());
    info_params.insert("format".to_string(), "JSON".to_string());
    info_params.insert("charset".to_string(), "utf-8".to_string());
    info_params.insert("sign_type".to_string(), "RSA2".to_string());
    info_params.insert("timestamp".to_string(), timestamp);
    info_params.insert("version".to_string(), "1.0".to_string());
    info_params.insert("auth_token".to_string(), access_token.to_string());
    if let Ok(info_sign) =
        alipay_sign_rsa2(&alipay_openapi_request_sign_content(&info_params), &private_key)
    {
        info_params.insert("sign".to_string(), info_sign);
        if let Ok(info_resp) = bridge_http_client()
            .post(gateway_url)
            .timeout(std::time::Duration::from_secs(6))
            .form(&info_params)
            .send()
            .await
        {
            if let Ok(info_val) = info_resp.json::<Value>().await {
                if let Some(share) = info_val.get("alipay_user_info_share_response") {
                    if share.get("code").and_then(|v| v.as_str()) == Some("10000") {
                        if let Some(nick) = share
                            .get("nick_name")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            nickname = nick.to_string();
                        }
                    }
                }
            }
        }
    }

    Some((uid, nickname))
}

async fn resolve_alipay_identity_from_auth_code(
    state: &AppState,
    auth_code: &str,
) -> (String, String) {
    let default_uid = format!(
        "alipay_{}",
        if auth_code.is_empty() {
            "default"
        } else {
            auth_code
        }
    );
    let default_nick = "支付宝用户".to_string();

    if !is_cloud_bridge_enabled(state)
        || auth_code.is_empty()
        || auth_code.starts_with("mock_")
        || auth_code.starts_with("test_")
    {
        return (default_uid, default_nick);
    }

    if let Some(direct_identity) = exchange_alipay_auth_code_direct(auth_code).await {
        return direct_identity;
    }

    let gateway_base = resolve_alipay_cloud_gateway_base();
    let sdk_url = format!("{}/api/auth/alipay/sdk-login", gateway_base);
    // Upstream `/api/auth/alipay/sdk-login` requires `auth_code` (snake_case); send both keys
    // for backwards/forwards compatibility across bridge deployments.
    let payload = json!({ "auth_code": auth_code, "authCode": auth_code });
    if let Some((_status, body_str)) = curl_http_request("POST", &sdk_url, Some(&payload), 8).await
    {
        if let Ok(val) = serde_json::from_str::<Value>(&body_str) {
            let uid = val
                .get("user")
                .and_then(|u| {
                    u.get("alipayProviderSubject")
                        .or_else(|| u.get("alipayUserId"))
                        .and_then(|v| v.as_str())
                })
                .or_else(|| {
                    val.get("alipayUser").and_then(|u| {
                        u.get("providerSubject")
                            .or_else(|| u.get("userId"))
                            .and_then(|v| v.as_str())
                    })
                })
                .or_else(|| val.get("alipayUserId").and_then(|v| v.as_str()))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let nick = val
                .get("user")
                .and_then(|u| {
                    u.get("alipayNickname")
                        .or_else(|| u.get("nickname"))
                        .and_then(|v| v.as_str())
                })
                .or_else(|| {
                    val.get("alipayUser")
                        .and_then(|u| u.get("nickname").and_then(|v| v.as_str()))
                })
                .or_else(|| {
                    val.get("alipayInfo")
                        .and_then(|i| i.get("nickname"))
                        .and_then(|v| v.as_str())
                })
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            if let Some(real_uid) = uid {
                return (real_uid, nick.unwrap_or(default_nick));
            }
        }
    }

    (default_uid, default_nick)
}

async fn auth_alipay_callback(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query_params): Query<HashMap<String, String>>,
    body_payload: Option<Json<AlipayCallbackRequest>>,
) -> Response {
    let auth_code = body_payload
        .as_ref()
        .and_then(|p| p.auth_code.clone().or_else(|| p.code.clone()))
        .or_else(|| query_params.get("auth_code").cloned())
        .or_else(|| query_params.get("code").cloned())
        .unwrap_or_default();

    let state_token = body_payload
        .as_ref()
        .and_then(|p| p.state.clone())
        .or_else(|| query_params.get("state").cloned())
        .unwrap_or_default();

    if state_token.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "missing_state", "message": "OAuth state parameter missing" })),
        )
            .into_response();
    }

    let attempt = match state.db.get_oauth_attempt_by_state(&state_token) {
        Ok(Some(a)) => a,
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "invalid_state", "message": "无效或过期的 OAuth state" })),
            )
                .into_response();
        }
    };

    if attempt.status != "pending" || attempt.expires_at_ms <= Utc::now().timestamp_millis() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "attempt_expired", "message": "登录链接已失效，请重新扫码" })),
        )
            .into_response();
    }

    let wants_html = body_payload.is_none()
        && (query_params.get("format").map(|s| s.as_str()) == Some("html")
            || headers
                .get(header::ACCEPT)
                .and_then(|v| v.to_str().ok())
                .map(|s| s.contains("text/html"))
                .unwrap_or(false));

    if query_params.contains_key("error") {
        let _ = state
            .db
            .update_oauth_attempt_status_if_pending(&attempt.attempt_id, "cancelled");
        if wants_html {
            let html = r#"<!doctype html><html lang="zh-CN"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>已取消支付宝授权 — Fabushi 发布士</title><style>body{margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;background:#0f172a;color:#f8fafc;font-family:-apple-system,BlinkMacSystemFont,"Segoe UI",sans-serif}.card{background:#1e293b;border:1px solid #334155;border-radius:16px;padding:32px;max-width:420px;text-align:center;box-shadow:0 20px 40px rgba(0,0,0,.4)}h1{margin:0 0 12px;font-size:22px;color:#f59e0b}p{margin:0;color:#94a3b8;line-height:1.6}</style></head><body><div class="card"><h1>已取消支付宝授权</h1><p>您已取消本次支付宝登录，请返回 Fabushi 发布士 客户端重新扫码。</p></div></body></html>"#;
            return (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                html,
            )
                .into_response();
        }
        return (
            StatusCode::OK,
            Json(json!({ "ok": false, "status": "cancelled", "message": "已取消支付宝授权" })),
        )
            .into_response();
    }

    let (alipay_user_id, nickname) =
        resolve_alipay_identity_from_auth_code(&state, &auth_code).await;

    let (user, session, token) =
        persist_alipay_user_and_session(&state, &alipay_user_id, &nickname, "Alipay OAuth");

    let session_json = json!({
        "user_id": user.user_id.raw(),
        "username": user.username,
        "first_name": user.first_name,
        "session_id": session.session_id,
        "token": token,
        "expires_at": session.expires_at
    });

    let _ = state
        .db
        .complete_oauth_attempt(&attempt.attempt_id, &session_json.to_string());

    if wants_html {
        let html = r#"<!doctype html><html lang="zh-CN"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>支付宝登录成功 — Fabushi 发布士</title><style>body{margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;background:#0f172a;color:#f8fafc;font-family:-apple-system,BlinkMacSystemFont,"Segoe UI", sans-serif}.card{background:#1e293b;border:1px solid #334155;border-radius:16px;padding:32px;max-width:420px;text-align:center;box-shadow:0 20px 40px rgba(0,0,0,.4)}h1{margin:0 0 12px;font-size:22px;color:#38bdf8}p{margin:0;color:#94a3b8;line-height:1.6}</style></head><body><div class="card"><h1>支付宝登录成功</h1><p>凭证已同步至 Google Cloud 服务器，正在返回 Fabushi 发布士 客户端，您可以直接关闭此网页。</p></div><script>setTimeout(()=>{try{window.close()}catch(_){}},1200);</script></body></html>"#;
        return (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
            html,
        )
            .into_response();
    }

    (
        StatusCode::OK,
        Json(json!({ "ok": true, "status": "completed" })),
    )
        .into_response()
}

#[cfg(test)]
async fn auth_alipay_simulate_scan(
    State(state): State<Arc<AppState>>,
    Json(req): Json<AlipaySimulateScanRequest>,
) -> Response {
    if !state.config.is_in_memory() {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "mock_disabled", "message": "Simulated Alipay OAuth is disabled in production" })),
        )
            .into_response();
    }
    let attempt = match state.db.get_oauth_attempt(&req.attempt_id) {
        Ok(Some(a)) => a,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": "attempt_not_found", "message": "Attempt does not exist" })),
            )
                .into_response();
        }
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "database_error", "message": e.to_string() })),
            )
                .into_response();
        }
    };

    if attempt.status != "pending" || attempt.expires_at_ms <= Utc::now().timestamp_millis() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "attempt_not_pending", "message": "Attempt is expired or not pending" })),
        )
            .into_response();
    }

    let alipay_user_id = req
        .mock_alipay_user_id
        .unwrap_or_else(|| "mock_alipay_user_1001".into());
    let nickname = req.mock_nickname.unwrap_or_else(|| "支付宝测试用户".into());

    let (user, session, token) =
        persist_alipay_user_and_session(&state, &alipay_user_id, &nickname, "GPUI Desktop Client");

    let session_json = json!({
        "user_id": user.user_id.raw(),
        "username": user.username,
        "first_name": user.first_name,
        "session_id": session.session_id,
        "token": token,
        "expires_at": session.expires_at
    });

    let _ = state
        .db
        .complete_oauth_attempt(&req.attempt_id, &session_json.to_string());

    (
        StatusCode::OK,
        Json(json!({ "ok": true, "status": "completed" })),
    )
        .into_response()
}

async fn auth_alipay_login_url(
    State(state): State<Arc<AppState>>,
    Query(query_params): Query<HashMap<String, String>>,
) -> Response {
    let platform = query_params
        .get("platform")
        .cloned()
        .unwrap_or_else(|| "cli".to_string());
    let attempt_id = Uuid::new_v4().to_string();
    let mut state_token = format!("fbs_{}", Uuid::new_v4().simple());
    let now_ms = Utc::now().timestamp_millis();
    let expires_at_ms = now_ms + 600_000;

    let app_id = resolve_alipay_app_id();
    let gateway_base = resolve_alipay_cloud_gateway_base();
    let redirect_uri = resolve_alipay_oauth_redirect_uri(&gateway_base);
    let mut auth_url = build_alipay_openauth_url(&app_id, &state_token, &redirect_uri);

    match start_upstream_canonical_alipay_oauth(&state).await {
        Ok(Some((upstream_id, upstream_url, upstream_state))) => {
            auth_url = upstream_url;
            state_token = upstream_state;
            store_alipay_upstream_link(&state, &attempt_id, &state_token, &upstream_id, now_ms);
        }
        Ok(None) => {}
        Err(reason) => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({
                    "success": false,
                    "error": "alipay_upstream_unavailable",
                    "message": "支付宝登录服务暂时不可用，请点击刷新重试",
                    "detail": reason
                })),
            )
                .into_response();
        }
    }

    let attempt = crate::db::schema::OAuthAttemptRecord {
        attempt_id: attempt_id.clone(),
        provider: "alipay".into(),
        state: state_token.clone(),
        status: "pending".into(),
        session_json: None,
        delivered_at_ms: None,
        expires_at_ms,
        created_at_ms: now_ms,
    };
    let _ = state.db.create_oauth_attempt(&attempt);

    (
        StatusCode::OK,
        Json(json!({
            "success": true,
            "attemptId": attempt_id,
            "authUrl": auth_url,
            "state": state_token,
            "appId": app_id,
            "platform": platform
        })),
    )
        .into_response()
}

async fn auth_alipay_cli_session(
    State(state): State<Arc<AppState>>,
    Query(query_params): Query<HashMap<String, String>>,
) -> Response {
    let state_token = query_params.get("state").cloned().unwrap_or_default();
    if state_token.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "缺少state参数" })),
        )
            .into_response();
    }

    let mut attempt = match state.db.get_oauth_attempt_by_state(&state_token) {
        Ok(Some(a)) => a,
        _ => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": "登录状态不存在或已过期" })),
            )
                .into_response();
        }
    };

    let now_ms = Utc::now().timestamp_millis();
    if attempt.expires_at_ms <= now_ms && attempt.status == "pending" {
        let _ = state
            .db
            .update_oauth_attempt_status_if_pending(&attempt.attempt_id, "expired");
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "登录状态已过期，请重新发起登录" })),
        )
            .into_response();
    }

    let status_message =
        sync_upstream_alipay_attempt_if_pending(&state, &mut attempt, "GPUI Desktop CLI").await;

    if attempt.status != "completed" {
        let message = status_message.unwrap_or_else(|| match attempt.status.as_str() {
            "failed" => "支付宝身份验证未完成，请重新扫码".to_string(),
            "cancelled" => "已取消支付宝授权，请重新扫码".to_string(),
            "expired" => "登录状态已过期，请重新发起登录".to_string(),
            _ => "等待用户在浏览器中完成支付宝授权...".to_string(),
        });
        return (
            StatusCode::OK,
            Json(json!({
                "success": false,
                "status": attempt.status,
                "message": message
            })),
        )
            .into_response();
    }

    let session_str = match state
        .db
        .claim_oauth_attempt_session(&attempt.attempt_id, now_ms)
    {
        Ok(Some(s)) => s,
        _ => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": "登录状态不存在或已过期" })),
            )
                .into_response();
        }
    };

    let sess: Value = serde_json::from_str(&session_str).unwrap_or_default();
    let uid = sess.get("user_id").and_then(|v| v.as_u64()).unwrap_or(0);
    let username = sess
        .get("username")
        .and_then(|v| v.as_str())
        .unwrap_or("alipay_user");
    let first_name = sess
        .get("first_name")
        .and_then(|v| v.as_str())
        .unwrap_or("支付宝用户");
    let token = sess.get("token").and_then(|v| v.as_str()).unwrap_or("");
    let alipay_uid = sess
        .get("alipay_user_id")
        .and_then(|v| v.as_str())
        .unwrap_or(username);

    (
        StatusCode::OK,
        Json(json!({
            "success": true,
            "status": "complete",
            "accessToken": token,
            "token": token,
            "username": username,
            "user": {
                "id": uid,
                "user_id": uid,
                "username": username,
                "first_name": first_name,
                "alipayUserId": alipay_uid,
                "alipayNickname": first_name
            }
        })),
    )
        .into_response()
}

#[derive(Debug, Deserialize, Default)]
pub struct AlipayDirectLoginRequest {
    #[serde(alias = "authCode")]
    pub auth_code: Option<String>,
    pub code: Option<String>,
    #[serde(alias = "alipayUserId")]
    pub alipay_user_id: Option<String>,
    pub nickname: Option<String>,
    #[serde(default = "default_device_name")]
    pub device_name: String,
}

async fn auth_alipay_direct_login(
    State(state): State<Arc<AppState>>,
    Json(req): Json<AlipayDirectLoginRequest>,
) -> Response {
    let auth_code = req.auth_code.or(req.code).unwrap_or_default();
    let (resolved_uid, resolved_nick) = if let Some(explicit_uid) = req.alipay_user_id {
        (
            explicit_uid,
            req.nickname.unwrap_or_else(|| "支付宝用户".to_string()),
        )
    } else if !auth_code.is_empty() {
        resolve_alipay_identity_from_auth_code(&state, &auth_code).await
    } else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "missing_auth_code", "message": "缺少授权码" })),
        )
            .into_response();
    };

    let (user, session, token) =
        persist_alipay_user_and_session(&state, &resolved_uid, &resolved_nick, &req.device_name);

    (
        StatusCode::OK,
        Json(json!({
            "success": true,
            "message": "登录成功",
            "token": token,
            "accessToken": token,
            "session_id": session.session_id,
            "user_id": user.user_id.raw(),
            "username": user.username,
            "first_name": user.first_name,
            "user": {
                "id": user.user_id.raw(),
                "user_id": user.user_id.raw(),
                "username": user.username,
                "first_name": user.first_name,
                "alipayUserId": resolved_uid,
                "alipayNickname": user.first_name
            }
        })),
    )
        .into_response()
}

#[derive(Debug, Deserialize, Default)]
pub struct AlipayRegisterRequest {
    #[serde(alias = "alipayUserId")]
    pub alipay_user_id: Option<String>,
    #[serde(alias = "authCode")]
    pub auth_code: Option<String>,
    pub username: Option<String>,
    pub nickname: Option<String>,
    #[serde(default = "default_device_name")]
    pub device_name: String,
}

async fn auth_alipay_register(
    State(state): State<Arc<AppState>>,
    Json(req): Json<AlipayRegisterRequest>,
) -> Response {
    let (alipay_uid, default_nick) = if let Some(uid) = req.alipay_user_id {
        (uid, "支付宝用户".to_string())
    } else if let Some(code) = req.auth_code {
        resolve_alipay_identity_from_auth_code(&state, &code).await
    } else {
        return (
            StatusCode::BAD_REQUEST,
            Json(
                json!({ "error": "missing_alipay_user_id", "message": "缺少支付宝用户ID或授权码" }),
            ),
        )
            .into_response();
    };
    let nick = req.nickname.or(req.username).unwrap_or(default_nick);

    let (user, session, token) =
        persist_alipay_user_and_session(&state, &alipay_uid, &nick, &req.device_name);

    (
        StatusCode::CREATED,
        Json(json!({
            "success": true,
            "message": "注册成功",
            "token": token,
            "accessToken": token,
            "session_id": session.session_id,
            "user_id": user.user_id.raw(),
            "username": user.username,
            "first_name": user.first_name,
            "user": {
                "id": user.user_id.raw(),
                "user_id": user.user_id.raw(),
                "username": user.username,
                "first_name": user.first_name,
                "alipayUserId": alipay_uid,
                "alipayNickname": user.first_name
            }
        })),
    )
        .into_response()
}

async fn auth_alipay_auth_string(State(state): State<Arc<AppState>>) -> Response {
    if is_cloud_bridge_enabled(&state) {
        let gateway_base = std::env::var("FABUSHI_CLOUD_GATEWAY_URL")
            .unwrap_or_else(|_| "https://api.ombhrum.com".to_string());
        let url = format!(
            "{}/api/auth/alipay/auth-string",
            gateway_base.trim_end_matches('/')
        );
        if let Some((status, body_str)) = curl_http_request("GET", &url, None, 5).await {
            if (200..300).contains(&status) {
                if let Ok(val) = serde_json::from_str::<Value>(&body_str) {
                    return (StatusCode::OK, Json(val)).into_response();
                }
            }
        }
    }

    let target_id = format!("fbs_sdk_{}", Uuid::new_v4().simple());
    let auth_str = format!(
        "apiname=com.alipay.account.auth&app_id=2021005193647715&app_name=mc&auth_type=AUTHACCOUNT&biz_type=openservice&method=alipay.open.auth.sdk.code.get&pid=2088102199998888&product_id=APP_FAST_LOGIN&scope=kuaijie&sign_type=RSA2&target_id={}",
        target_id
    );
    (
        StatusCode::OK,
        Json(json!({
            "success": true,
            "authStr": auth_str,
            "targetId": target_id
        })),
    )
        .into_response()
}

async fn auth_alipay_portal() -> Response {
    let html = r#"<!doctype html><html lang="zh-CN"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>支付宝安全登录 — Fabushi 发布士</title><style>body{margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;background:#0f172a;color:#f8fafc;font-family:-apple-system,BlinkMacSystemFont,"Segoe UI",sans-serif}.card{background:#1e293b;border:1px solid #334155;border-radius:16px;padding:32px;max-width:440px;width:90%;text-align:center;box-shadow:0 20px 40px rgba(0,0,0,.4)}h1{margin:0 0 12px;font-size:22px;color:#38bdf8}p{margin:0 0 20px;color:#94a3b8;line-height:1.6}.btn{display:inline-block;background:#0284c7;color:#fff;text-decoration:none;padding:12px 24px;border-radius:10px;font-weight:600;border:none;cursor:pointer}</style></head><body><div class="card"><h1>Fabushi 发布士 支付宝登录</h1><p>已迁移至 Google Cloud 认证网关，不再跳转旧版网页。</p><button class="btn" onclick="startLogin()">立即拉起支付宝授权</button></div><script>async function startLogin(){const r=await fetch('/api/v1/auth/alipay/start',{method:'POST',headers:{'Content-Type':'application/json'},body:'{}'});const d=await r.json();if(d.auth_url){window.location.href=d.auth_url;}}</script></body></html>"#;
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        html,
    )
        .into_response()
}

/// Ensures a well-known AI Bot user exists in SQLite to satisfy foreign key constraints
pub(crate) fn ensure_default_ai_bot(db: &crate::db::ServerDatabase) -> UserId {
    let bot_id = UserId(777_000);
    if let Ok(None) = db.get_user(bot_id) {
        let now_ms = Utc::now().timestamp_millis();
        let bot_user = crate::db::schema::UserRecord {
            user_id: bot_id,
            username: Some("fabushi_ai_bot".into()),
            phone: None,
            first_name: "Fabushi AI".into(),
            last_name: None,
            bio: Some("Official Fabushi AI Agent".into()),
            password_hash: None,
            is_bot: true,
            is_verified: true,
            is_support: false,
            is_scam: false,
            is_fake: false,
            profile_photo_file_id: None,
            account_generation: 1,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        };
        let _ = db.create_user(&bot_user);
    }
    bot_id
}

/// Ensures the official `@CreatorStudioBot` (UID `777_020`) exists in `users` and `bots_registry`
/// with `is_official = 1`, `is_inline = 1`, `is_standard_bot = 0`, `owner_user_id = 0`, and all 9
/// creator/recommendation commands BEFORE `hydrate_all_fabushi_bots` runs.
pub(crate) fn ensure_creator_studio_bot(db: &crate::db::ServerDatabase) -> UserId {
    let bot_uid_i64 = gpui_telegram_proto::CREATOR_STUDIO_BOT_USER_ID;
    let bot_id = UserId(bot_uid_i64 as u64);
    let now_ms = Utc::now().timestamp_millis();
    let username = gpui_telegram_proto::CREATOR_STUDIO_BOT_USERNAME;
    let display_name = "Creator Studio";
    let bio = "Official Creator Studio Bot — create & publish cloud Books, Music, Games & Apps directly in chat.";
    let description = "在消息聊天中创作图书、音乐、游戏与应用并保存到云端，支持提交审核上架、撤回、下架与公开作品推荐。";
    let about = "Official Creative Hub & Public Recommendation Bot (@CreatorStudioBot).";
    let persona = "You are Creator Studio, an official assistant helping users author and publish cloud Books, Music, Games, and Apps directly via chat.";
    let commands_json =
        serde_json::to_string(&crate::routes::creator_bot::creator_studio_commands())
            .unwrap_or_else(|_| "[]".to_string());
    let bot_token = crate::routes::creator_bot::CREATOR_STUDIO_BOT_TOKEN;

    let _ = db.pool().with_transaction(|tx| {
        tx.execute(
            r#"INSERT INTO users
               (user_id, username, phone, first_name, last_name, bio, password_hash,
                is_bot, is_verified, is_support, is_scam, is_fake,
                profile_photo_file_id, account_generation, created_at_ms, updated_at_ms)
               VALUES (?1, ?2, NULL, ?3, NULL, ?4, NULL, 1, 1, 0, 0, 0, NULL, 1, ?5, ?5)
               ON CONFLICT(user_id) DO UPDATE SET
                 username = excluded.username,
                 first_name = excluded.first_name,
                 bio = excluded.bio,
                 is_bot = 1,
                 is_verified = 1,
                 updated_at_ms = excluded.updated_at_ms"#,
            rusqlite::params![bot_uid_i64, username, display_name, bio, now_ms],
        )
        .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))?;

        tx.execute(
            r#"INSERT INTO bots_registry
               (bot_user_id, owner_user_id, username, display_name, bot_token,
                description, about, ai_persona, menu_button_text, menu_button_url,
                is_official, is_inline, allow_attach_menu, attach_peer_types_json,
                commands_json, created_at, updated_at,
                agent_id, avatar_shape, avatar_color, preferred_model, thinking_level,
                approval_mode, toolset_preset, menu_button_type, is_standard_bot)
               VALUES (?1, 0, ?2, ?3, ?4,
                       ?5, ?6, ?7, '', '',
                       1, 1, 0, '["users","bots","groups","channels"]',
                       ?8, ?9, ?9,
                       'creator_studio_bot', 'orb', 'violet', '', 'medium',
                       'prompt', 'full', 'default', 0)
               ON CONFLICT(bot_user_id) DO UPDATE SET
                 username = excluded.username,
                 display_name = excluded.display_name,
                 description = excluded.description,
                 about = excluded.about,
                 is_official = 1,
                 is_inline = 1,
                 is_standard_bot = 0,
                 commands_json = excluded.commands_json,
                 updated_at = excluded.updated_at"#,
            rusqlite::params![
                bot_uid_i64,
                username,
                display_name,
                bot_token,
                description,
                about,
                persona,
                commands_json,
                now_ms,
            ],
        )
        .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))?;
        Ok(())
    });

    bot_id
}

/// Ensures the official `@FabushiReviewBot` (UID `777_030`) exists in `users` and `bots_registry`
/// with `is_official = 1`, `is_verified = 1`, `is_standard_bot = 1`, `owner_user_id = 0` so all
/// AI moderation rejection notices, community report outcomes, and automatic takedown alerts are
/// delivered as real authenticated system-bot DMs.
pub(crate) fn ensure_moderation_reviewer_bot(db: &crate::db::ServerDatabase) -> UserId {
    let bot_uid_i64 = gpui_telegram_proto::FABUSHI_MODERATION_BOT_USER_ID;
    let bot_id = UserId(bot_uid_i64 as u64);
    let now_ms = Utc::now().timestamp_millis();
    let username = gpui_telegram_proto::FABUSHI_MODERATION_BOT_USERNAME;
    let display_name = gpui_telegram_proto::FABUSHI_MODERATION_BOT_DISPLAY_NAME;
    let bio = "Official Fabushi AI Content Reviewer — automated domain-specialized moderation verdicts and community report notifications.";
    let description = "Fabushi 官方全品类 AI 审核员：基于官方订阅模型执行公开内容自动审核上架与社区举报独立复核，并实时推送审核与下架结果通知。";
    let about = "Official Fabushi AI Moderation & Reporting Bot (@FabushiReviewBot).";
    let persona = "You are Fabushi AI Reviewer (@FabushiReviewBot), delivering official automated moderation verdicts and community report results.";
    let bot_token = "777030:AAOfficialFabushiReviewBotV1";

    let _ = db.pool().with_transaction(|tx| {
        tx.execute(
            r#"INSERT INTO users
               (user_id, username, phone, first_name, last_name, bio, password_hash,
                is_bot, is_verified, is_support, is_scam, is_fake,
                profile_photo_file_id, account_generation, created_at_ms, updated_at_ms)
               VALUES (?1, ?2, NULL, ?3, NULL, ?4, NULL, 1, 1, 1, 0, 0, NULL, 1, ?5, ?5)
               ON CONFLICT(user_id) DO UPDATE SET
                 username = excluded.username,
                 first_name = excluded.first_name,
                 bio = excluded.bio,
                 is_bot = 1,
                 is_verified = 1,
                 is_support = 1,
                 updated_at_ms = excluded.updated_at_ms"#,
            rusqlite::params![bot_uid_i64, username, display_name, bio, now_ms],
        )
        .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))?;

        tx.execute(
            r#"INSERT INTO bots_registry
               (bot_user_id, owner_user_id, username, display_name, bot_token,
                description, about, ai_persona, menu_button_text, menu_button_url,
                is_official, is_inline, allow_attach_menu, attach_peer_types_json,
                commands_json, created_at, updated_at,
                agent_id, avatar_shape, avatar_color, preferred_model, thinking_level,
                approval_mode, toolset_preset, menu_button_type, is_standard_bot)
               VALUES (?1, 0, ?2, ?3, ?4,
                       ?5, ?6, ?7, '', '',
                       1, 0, 0, '["users"]',
                       '[]', ?8, ?8,
                       'fabushi_review_bot', 'shield', 'indigo', '', 'medium',
                       'prompt', 'minimal', 'default', 1)
               ON CONFLICT(bot_user_id) DO UPDATE SET
                 username = excluded.username,
                 display_name = excluded.display_name,
                 description = excluded.description,
                 about = excluded.about,
                 is_official = 1,
                 is_standard_bot = 1,
                 updated_at = excluded.updated_at"#,
            rusqlite::params![
                bot_uid_i64,
                username,
                display_name,
                bot_token,
                description,
                about,
                persona,
                now_ms,
            ],
        )
        .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))?;
        Ok(())
    });

    bot_id
}

pub(crate) fn hydrate_all_fabushi_bots(
    db: &crate::db::ServerDatabase,
    host: &gpui_telegram_agent::fabushi_bot::FabushiBotHost,
) {
    if let Ok(bot_uids) = db.list_all_bot_user_ids_from_users() {
        for uid in bot_uids {
            if uid != crate::db::miniapp_store::BOTFATHER_USER_ID as i64 {
                let _ = db.ensure_bot_registry_for_existing_bot_user(uid, 0, "");
            }
        }
    }
    if let Ok(records) = db.list_all_bots() {
        for rec in &records {
            if rec.bot_user_id != crate::db::miniapp_store::BOTFATHER_USER_ID as i64
                && !rec.is_standard_bot
            {
                let _ =
                    crate::routes::bots_miniapps::provision_fabushi_bot_with_host(db, host, rec);
            }
        }
    }
}

struct ServerFabushiTeammateBridge {
    db: Arc<crate::db::ServerDatabase>,
    fabushi_bots: std::sync::Weak<gpui_telegram_agent::fabushi_bot::FabushiBotHost>,
    state_weak: Arc<std::sync::OnceLock<std::sync::Weak<AppState>>>,
}

impl gpui_telegram_agent::hermes::toolsets::FabushiTeammateHandler for ServerFabushiTeammateBridge {
    fn send_to_agent(
        &self,
        from_agent_id: &str,
        active_chat_id: Option<i64>,
        target_id: &str,
        message: &str,
        priority: bool,
        caller_depth: usize,
    ) -> Result<Value, String> {
        if caller_depth >= gpui_telegram_agent::DEFAULT_MAX_LOOP_HOPS as usize {
            return Err(format!(
                "Loop budget exceeded: reached {caller_depth} hops (max {})",
                gpui_telegram_agent::DEFAULT_MAX_LOOP_HOPS
            ));
        }
        let fabushi_bots = self
            .fabushi_bots
            .upgrade()
            .ok_or_else(|| "FabushiBotHost is shut down".to_string())?;
        let target = fabushi_bots
            .get_by_agent_id_or_username(target_id)
            .ok_or_else(|| format!("Fabushi teammate '{}' not found", target_id))?;
        let caller = fabushi_bots.get_by_agent_id_or_username(from_agent_id);
        let caller_name = caller
            .as_ref()
            .map(|c| c.profile().name)
            .unwrap_or_else(|| from_agent_id.to_string());
        let caller_bot_uid = caller
            .as_ref()
            .map(|c| c.bot_user_id as u64)
            .unwrap_or_else(|| target.settings().owner_user_id.max(0) as u64);

        let target_cid = active_chat_id.filter(|cid| *cid > 0).or_else(|| {
            let owner_uid = target.settings().owner_user_id;
            if owner_uid > 0 {
                self.db
                    .find_companion_chat_id_for_user(target.bot_user_id, owner_uid)
                    .ok()
                    .flatten()
                    .map(|c| c.0)
            } else {
                None
            }
        });

        let handoff_prompt =
            format!("[Teammate Handshake from @{from_agent_id} ({caller_name})]\n{message}");
        if let Some(cid) = target_cid {
            if let Ok(Some(chat)) = self.db.get_chat(ChatId(cid)) {
                if chat.chat_type != 0 && chat.chat_type != 4 {
                    let now_ms = Utc::now().timestamp_millis();
                    let _ = self.db.add_chat_member(&crate::db::ChatMemberRecord {
                        chat_id: ChatId(cid),
                        user_id: UserId(target.bot_user_id as u64),
                        role: "member".to_string(),
                        permissions_bitmask: 0,
                        admin_title: None,
                        admin_rights: 0,
                        banned_rights: 0,
                        until_date_ms: None,
                        joined_at_ms: now_ms,
                        invited_by: Some(UserId(caller_bot_uid)),
                        updated_at_ms: now_ms,
                    });
                }
            }
            if let (Some(app_state), Ok(handle)) = (
                self.state_weak.get().and_then(|w| w.upgrade()),
                tokio::runtime::Handle::try_current(),
            ) {
                let target_uid = UserId(target.bot_user_id as u64);
                let sender_uid = UserId(if caller_bot_uid > 0 {
                    caller_bot_uid
                } else {
                    target.settings().owner_user_id.max(1) as u64
                });
                let now_ts = chrono::Utc::now().timestamp();
                let cap_tok = gpui_telegram_agent::ScopedCapabilityToken::issue(
                    &app_state.agent_capability_key,
                    &target.agent_id,
                    cid,
                    vec!["chat:write".into(), "agent:handoff".into()],
                    300,
                );
                let vk = app_state.agent_capability_key.verifying_key();
                if !cap_tok.verify_for_scope(&vk, now_ts, &target.agent_id, cid, "agent:handoff") {
                    return Err("ScopedCapabilityToken verification failed for handoff".into());
                }
                let prio = if priority {
                    gpui_telegram_agent::FloorPriority::DirectMention
                } else {
                    gpui_telegram_agent::FloorPriority::TaskAssignee
                };
                let (hop_num, remaining_hops, floor_queue) = {
                    let mut groups = app_state.multi_agent_groups.write();
                    let room = groups
                        .entry(ChatId(cid))
                        .or_insert_with(|| GroupMultiAgentRoom::new(ChatId(cid)));
                    let hop = room
                        .loop_budget
                        .record_hop(&target.agent_id)
                        .map_err(|e| e.to_string())?;
                    let remaining = room.loop_budget.max_hops().saturating_sub(hop);
                    (hop, remaining, room.floor.clone())
                };
                if let Ok((_, pts_update)) = app_state.pts_engine.advance_pts(
                    ChatId(cid),
                    0,
                    gpui_telegram_proto::sync::UpdateEvent::AgentHandoffEvent {
                        chat_id: ChatId(cid),
                        from_agent: from_agent_id.to_string(),
                        to_agent: target.agent_id.clone(),
                        hop: hop_num,
                        max_hops: gpui_telegram_agent::DEFAULT_MAX_LOOP_HOPS,
                    },
                ) {
                    app_state.gateway_hub.broadcast_to_chat_and_members(
                        ChatId(cid),
                        None,
                        gpui_telegram_proto::ws::WsServerFrame::PtsPush(pts_update),
                    );
                }
                let target_agent_id = target.agent_id.clone();
                handle.spawn(async move {
                    let is_winding_down = remaining_hops <= 1;
                    let timeout = std::time::Duration::from_millis(
                        floor_queue.lease_duration_ms().max(5_000),
                    );
                    let Some(grant) = floor_queue
                        .acquire_floor_wait_with_options(
                            &target_agent_id,
                            prio,
                            timeout,
                            is_winding_down,
                        )
                        .await
                    else {
                        return;
                    };
                    broadcast_agent_floor_changed(
                        &app_state,
                        ChatId(cid),
                        Some(target_agent_id.clone()),
                        floor_queue.queued_count(),
                        hop_num,
                    );
                    let mut floor_guard = FencedFloorReleaseGuard {
                        state: Arc::clone(&app_state),
                        chat_id: ChatId(cid),
                        floor: floor_queue.clone(),
                        agent_id: target_agent_id.clone(),
                        nonce: grant.nonce.clone(),
                        released: false,
                    };
                    let floor_fence = crate::routes::hermes::BotTurnFloorFence {
                        floor: floor_queue,
                        agent_id: target_agent_id,
                        nonce: grant.nonce,
                        is_winding_down: grant.is_winding_down,
                        remaining_hops,
                    };
                    crate::routes::bots_miniapps::handle_ai_bot_reply_with_floor_fence(
                        &app_state,
                        ChatId(cid),
                        sender_uid,
                        target_uid,
                        &handoff_prompt,
                        None,
                        Some(floor_fence),
                    )
                    .await;
                    floor_guard.release_now();
                });
            }
        } else if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let target_clone = Arc::clone(&target);
            let state_opt = self.state_weak.get().and_then(|w| w.upgrade());
            handle.spawn(async move {
                let started = std::time::Instant::now();
                let mut req = gpui_telegram_agent::hermes::HermesTurnRequest::new(&handoff_prompt);
                req.source = "teammate_handoff".to_string();
                if let Some(app_state) = state_opt {
                    let handoff_provs = target_clone
                        .hermes()
                        .resolve_providers(req.user_id.as_deref());
                    if crate::routes::magpie_api::validate_router_providers_for_execution(
                        &app_state,
                        &handoff_provs,
                        None,
                        req.model.as_deref(),
                    )
                    .await
                    .is_err()
                    {
                        tracing::warn!(
                            target_agent_id = %target_clone.agent_id,
                            phase = "teammate_handoff_turn",
                            error_code = "ssrf_blocked",
                            "Blocked background teammate handoff turn due to unsafe provider base_url"
                        );
                        return;
                    }
                }
                if let Err(err) = target_clone.hermes().run_turn(req).await {
                    tracing::error!(
                        target_agent_id = %target_clone.agent_id,
                        phase = "teammate_handoff_turn",
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        error_code = "teammate_handoff_turn_failed",
                        error = %fabushi_harness::engine::p0::bounded_diag_snippet(&err.to_string(), 300),
                        "Background teammate handoff turn failed"
                    );
                }
            });
        }

        Ok(json!({
            "ok": true,
            "delivered": true,
            "from": from_agent_id,
            "target_agent_id": target.agent_id,
            "target_bot_id": target.bot_user_id,
            "chat_id": target_cid,
            "priority": priority,
            "status": "dispatched"
        }))
    }

    fn create_agent(
        &self,
        creator_agent_id: &str,
        active_chat_id: Option<i64>,
        name: &str,
        description: &str,
        avatar_shape: Option<&str>,
        avatar_color: Option<&str>,
    ) -> Result<Value, String> {
        let clean_name = name.trim();
        if clean_name.is_empty() {
            return Err("Teammate name cannot be empty".to_string());
        }
        let fabushi_bots = self
            .fabushi_bots
            .upgrade()
            .ok_or_else(|| "FabushiBotHost is shut down".to_string())?;
        let creator = fabushi_bots.get_by_agent_id_or_username(creator_agent_id);
        let owner_user_id = creator
            .as_ref()
            .map(|c| c.settings().owner_user_id)
            .unwrap_or(0);
        let username = self
            .db
            .generate_unique_bot_username(clean_name)
            .map_err(|e| e.to_string())?;
        let cmds_json = serde_json::to_string(&[
            gpui_telegram_proto::miniapp_contracts::BotCommandSpec {
                command: "start".into(),
                description: "开始对话".into(),
            },
            gpui_telegram_proto::miniapp_contracts::BotCommandSpec {
                command: "help".into(),
                description: "查看帮助".into(),
            },
        ])
        .unwrap_or_else(|_| "[]".into());
        let mut bot = self
            .db
            .create_registered_bot(
                owner_user_id,
                &username,
                clean_name,
                description,
                "Fabushi Teammate Bot",
                description,
                "",
                "",
                &cmds_json,
                false,
                false,
            )
            .map_err(|e| e.to_string())?;
        if avatar_shape.is_some() || avatar_color.is_some() {
            if let Ok(updated) = self.db.update_bot_fabushi_fields(
                bot.bot_user_id,
                None,
                None,
                None,
                None,
                None,
                avatar_shape,
                avatar_color,
                None,
                None,
                None,
                None,
            ) {
                bot = updated;
            }
        }
        let inst = crate::routes::bots_miniapps::provision_fabushi_bot_with_host(
            &self.db,
            &fabushi_bots,
            &bot,
        );
        if let Some(cid) = active_chat_id.filter(|cid| *cid > 0) {
            if let Ok(Some(chat)) = self.db.get_chat(ChatId(cid)) {
                if chat.chat_type != 0 && chat.chat_type != 4 {
                    let now_ms = Utc::now().timestamp_millis();
                    let _ = self.db.add_chat_member(&crate::db::ChatMemberRecord {
                        chat_id: ChatId(cid),
                        user_id: UserId(bot.bot_user_id as u64),
                        role: "member".to_string(),
                        permissions_bitmask: 0,
                        admin_title: None,
                        admin_rights: 0,
                        banned_rights: 0,
                        until_date_ms: None,
                        joined_at_ms: now_ms,
                        invited_by: creator.as_ref().map(|c| UserId(c.bot_user_id as u64)),
                        updated_at_ms: now_ms,
                    });
                }
            }
        }
        let prof = inst.as_ref().map(|i| i.profile());
        Ok(json!({
            "ok": true,
            "created": true,
            "bot_user_id": bot.bot_user_id,
            "agent_id": inst.as_ref().map(|i| i.agent_id.clone()).unwrap_or(bot.agent_id),
            "username": bot.username,
            "display_name": bot.display_name,
            "avatar_shape": prof.as_ref().map(|p| p.avatar_shape.clone()).unwrap_or(bot.avatar_shape),
            "avatar_color": prof.as_ref().map(|p| p.avatar_color.clone()).unwrap_or(bot.avatar_color),
        }))
    }

    fn update_agent(
        &self,
        _caller_agent_id: &str,
        target_agent_id: &str,
        name: Option<&str>,
        description: Option<&str>,
        avatar_shape: Option<&str>,
        avatar_color: Option<&str>,
    ) -> Result<Value, String> {
        let fabushi_bots = self
            .fabushi_bots
            .upgrade()
            .ok_or_else(|| "FabushiBotHost is shut down".to_string())?;
        let target = fabushi_bots
            .get_by_agent_id_or_username(target_agent_id)
            .ok_or_else(|| format!("Fabushi teammate '{}' not found", target_agent_id))?;
        let _ = self
            .db
            .update_bot_fabushi_fields(
                target.bot_user_id,
                name,
                description,
                None,
                description,
                None,
                avatar_shape,
                avatar_color,
                None,
                None,
                None,
                None,
            )
            .map_err(|e| e.to_string())?;
        let updated = fabushi_bots
            .update_bot(
                target.bot_user_id,
                gpui_telegram_agent::fabushi_bot::FabushiBotPatch {
                    display_name: name.map(ToString::to_string),
                    description: description.map(ToString::to_string),
                    title: None,
                    avatar_shape: avatar_shape.map(ToString::to_string),
                    avatar_color: avatar_color.map(ToString::to_string),
                    preferred_model: None,
                    thinking_level: None,
                    approval_mode: None,
                    toolset_preset: None,
                    notify_on_agent_updates: None,
                    hidden_from_sidebar: None,
                },
            )
            .map_err(|e| e.to_string())?;
        let prof = updated.profile();
        Ok(json!({
            "ok": true,
            "updated": true,
            "bot_user_id": updated.bot_user_id,
            "agent_id": updated.agent_id,
            "name": prof.name,
            "description": prof.description,
            "avatar_shape": prof.avatar_shape,
            "avatar_color": prof.avatar_color,
        }))
    }
}

pub(crate) fn extract_at_mentions(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].1 == '@' {
            let prev_is_slash_cmd = i > 0 && {
                let mut k = i;
                while k > 0 && (chars[k - 1].1.is_ascii_alphanumeric() || chars[k - 1].1 == '_') {
                    k -= 1;
                }
                k < i
                    && k > 0
                    && chars[k - 1].1 == '/'
                    && (k == 1 || chars[k - 2].1.is_whitespace())
            };
            let prev_is_ident = i > 0
                && !prev_is_slash_cmd
                && (chars[i - 1].1.is_ascii_alphanumeric() || chars[i - 1].1 == '_');
            if !prev_is_ident {
                let start = i + 1;
                if start < chars.len() {
                    let rest = &text[chars[start].0..];
                    if rest.starts_with("所有人") {
                        out.push("所有人".to_string());
                    }
                    let first_is_ascii_ident = chars[start].1.is_ascii_alphanumeric()
                        || chars[start].1 == '_'
                        || chars[start].1 == '-';
                    let mut end = start;
                    if first_is_ascii_ident {
                        while end < chars.len()
                            && (chars[end].1.is_ascii_alphanumeric()
                                || chars[end].1 == '_'
                                || chars[end].1 == '-')
                        {
                            end += 1;
                        }
                    } else {
                        while end < chars.len()
                            && (chars[end].1.is_alphanumeric()
                                || chars[end].1 == '_'
                                || chars[end].1 == '-')
                        {
                            end += 1;
                        }
                    }
                    if end > start {
                        let byte_start = chars[start].0;
                        let byte_end = if end < chars.len() {
                            chars[end].0
                        } else {
                            text.len()
                        };
                        let tok = text[byte_start..byte_end].to_string();
                        if !out.iter().any(|existing| existing == &tok) {
                            out.push(tok);
                        }
                    }
                    i = end;
                    continue;
                }
            }
        }
        i += 1;
    }
    out
}

pub(crate) fn text_has_at_mention_label(text: &str, label: &str) -> bool {
    let label_lower = label.trim().trim_start_matches('@').to_lowercase();
    if label_lower.is_empty() || !text.contains('@') {
        return false;
    }
    let text_lower = text.to_lowercase();
    let bytes = text_lower.as_bytes();
    let label_ends_ascii = label_lower
        .chars()
        .last()
        .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
    let mut search_from = 0usize;
    while let Some(rel) = text_lower[search_from..].find('@') {
        let at_idx = search_from + rel;
        let prev_is_slash_cmd = at_idx > 0 && {
            let mut k = at_idx;
            while k > 0 && (bytes[k - 1].is_ascii_alphanumeric() || bytes[k - 1] == b'_') {
                k -= 1;
            }
            k < at_idx
                && k > 0
                && bytes[k - 1] == b'/'
                && (k == 1
                    || text_lower[..k - 1]
                        .chars()
                        .last()
                        .is_some_and(char::is_whitespace))
        };
        let prev_ident = at_idx > 0
            && !prev_is_slash_cmd
            && (bytes[at_idx - 1].is_ascii_alphanumeric() || bytes[at_idx - 1] == b'_');
        if !prev_ident {
            let after = &text_lower[at_idx + 1..];
            if let Some(rem) = after.strip_prefix(&label_lower) {
                if !label_ends_ascii
                    || rem
                        .chars()
                        .next()
                        .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_')
                {
                    return true;
                }
            }
        }
        search_from = at_idx + 1;
    }
    false
}

fn is_member_bot_account(state: &AppState, uid: UserId) -> bool {
    state
        .db
        .get_user(uid)
        .ok()
        .flatten()
        .is_some_and(|u| u.is_bot)
        || state
            .db
            .get_bot_by_user_id(uid.0 as i64)
            .ok()
            .flatten()
            .is_some()
        || state.fabushi_bots.get_by_user_id(uid.0 as i64).is_some()
}

/// Identifies ALL target AI Bots that should reply in `chat_id` (supporting Multi-Bot Shared Rooms
/// via `@username` / `@agent_id` / `@display_name` mentions, `/cmd@bot`, reply-to-bot targeting,
/// `@all`/`@所有人`, Stage 1 Grok Bot `shouldReply` relevance gating with primary fallback for
/// multi-bot rooms, and 1:1 fallbacks).
pub(crate) fn detect_target_bots_in_chat(
    state: &AppState,
    chat_id: ChatId,
    sender_id: UserId,
    text: &str,
    reply_to_msg_id: Option<MsgId>,
) -> Vec<UserId> {
    detect_target_bots_with_addressing(state, chat_id, sender_id, text, reply_to_msg_id)
        .into_iter()
        .map(|(uid, _)| uid)
        .collect()
}

pub(crate) fn detect_target_bots_with_addressing(
    state: &AppState,
    chat_id: ChatId,
    sender_id: UserId,
    text: &str,
    reply_to_msg_id: Option<MsgId>,
) -> Vec<(UserId, bool)> {
    let sender_is_bot = state
        .db
        .get_user(sender_id)
        .ok()
        .flatten()
        .is_some_and(|u| u.is_bot);
    if sender_is_bot {
        let exhausted = state
            .multi_agent_groups
            .read()
            .get(&chat_id)
            .is_some_and(|r| r.loop_budget.is_exhausted());
        if exhausted {
            return Vec::new();
        }
    }

    let is_group_or_channel = state
        .db
        .get_chat(chat_id)
        .ok()
        .flatten()
        .is_some_and(|c| c.chat_type != 0 && c.chat_type != 4);

    let mut bot_members: Vec<UserId> = Vec::new();
    if let Ok(members) = state.db.get_chat_members(chat_id) {
        for member_id in members {
            if member_id != sender_id && is_member_bot_account(state, member_id) {
                bot_members.push(member_id);
            }
        }
    }

    let mut explicit_targets: Vec<UserId> = Vec::new();
    fn push_unique(targets: &mut Vec<UserId>, uid: UserId) {
        if !targets.contains(&uid) {
            targets.push(uid);
        }
    }

    if let Some(rid) = reply_to_msg_id {
        if let Ok(Some(orig)) = state.db.get_message(chat_id, rid) {
            if orig.sender_id != sender_id && is_member_bot_account(state, orig.sender_id) {
                push_unique(&mut explicit_targets, orig.sender_id);
            }
        }
    }

    let handoff_idx = text.to_ascii_lowercase().find("/handoff");
    let mentions = extract_at_mentions(text);
    for token in &mentions {
        if let Some(h_idx) = handoff_idx {
            // Do not prematurely invoke `/handoff @target` before the source bot executes `/handoff`.
            if !explicit_targets.is_empty() {
                if let Some(tok_pos) = text.find(&format!("@{token}")) {
                    if tok_pos > h_idx {
                        continue;
                    }
                }
            }
        }
        let lower = token.to_lowercase();
        if matches!(lower.as_str(), "all" | "everyone" | "here" | "所有人")
            && !bot_members.is_empty()
        {
            for &buid in &bot_members {
                let is_standard = state
                    .db
                    .get_bot_by_user_id(buid.0 as i64)
                    .ok()
                    .flatten()
                    .is_some_and(|b| b.is_standard_bot);
                if is_standard {
                    continue;
                }
                if is_group_or_channel && buid.0 == crate::db::miniapp_store::BOTFATHER_USER_ID {
                    continue;
                }
                push_unique(&mut explicit_targets, buid);
            }
            continue;
        }
        if let Some(inst) = state.fabushi_bots.get_by_agent_id_or_username(token) {
            let buid = UserId(inst.bot_user_id as u64);
            if bot_members.is_empty() || bot_members.contains(&buid) {
                push_unique(&mut explicit_targets, buid);
                continue;
            }
        }
        for &buid in &bot_members {
            let user_opt = state.db.get_user(buid).ok().flatten();
            let reg_opt = state.db.get_bot_by_user_id(buid.0 as i64).ok().flatten();
            let inst_opt = state.fabushi_bots.get_by_user_id(buid.0 as i64);
            let matches_user = user_opt.as_ref().is_some_and(|u| {
                u.username
                    .as_deref()
                    .is_some_and(|un| un.eq_ignore_ascii_case(token))
                    || (!u.first_name.trim().is_empty()
                        && u.first_name.trim().eq_ignore_ascii_case(token))
            });
            let matches_reg = reg_opt.as_ref().is_some_and(|b| {
                b.username.eq_ignore_ascii_case(token)
                    || b.agent_id.eq_ignore_ascii_case(token)
                    || (!b.display_name.trim().is_empty()
                        && b.display_name.trim().eq_ignore_ascii_case(token))
            });
            let matches_inst = inst_opt.as_ref().is_some_and(|i| {
                let prof = i.profile();
                let settings = i.settings();
                i.agent_id.eq_ignore_ascii_case(token)
                    || (!settings.username.trim().is_empty()
                        && settings.username.trim().eq_ignore_ascii_case(token))
                    || (!prof.name.trim().is_empty()
                        && prof.name.trim().eq_ignore_ascii_case(token))
            });
            if matches_user || matches_reg || matches_inst {
                push_unique(&mut explicit_targets, buid);
            }
        }
    }

    if text.contains('@') && !bot_members.is_empty() {
        let scan_text = match handoff_idx {
            Some(h_idx) if !explicit_targets.is_empty() => &text[..h_idx],
            _ => text,
        };
        for &buid in &bot_members {
            if explicit_targets.contains(&buid) {
                continue;
            }
            let user_opt = state.db.get_user(buid).ok().flatten();
            let reg_opt = state.db.get_bot_by_user_id(buid.0 as i64).ok().flatten();
            let inst_opt = state.fabushi_bots.get_by_user_id(buid.0 as i64);
            let mut labels: Vec<String> = Vec::new();
            if let Some(ref u) = user_opt {
                if let Some(ref un) = u.username {
                    labels.push(un.clone());
                }
                if !u.first_name.trim().is_empty() {
                    labels.push(u.first_name.clone());
                }
            }
            if let Some(ref b) = reg_opt {
                labels.push(b.username.clone());
                labels.push(b.agent_id.clone());
                labels.push(b.display_name.clone());
            }
            if let Some(ref i) = inst_opt {
                labels.push(i.agent_id.clone());
                labels.push(i.settings().username);
                labels.push(i.profile().name);
            }
            if labels
                .iter()
                .any(|lbl| text_has_at_mention_label(scan_text, lbl))
            {
                push_unique(&mut explicit_targets, buid);
            }
        }
    }

    if !explicit_targets.is_empty() {
        return explicit_targets
            .into_iter()
            .map(|uid| (uid, true))
            .collect();
    }

    if sender_is_bot {
        return Vec::new();
    }

    if !bot_members.is_empty() {
        let mut ai_bot_members: Vec<UserId> = bot_members
            .iter()
            .copied()
            .filter(|&buid| {
                let is_standard = state
                    .db
                    .get_bot_by_user_id(buid.0 as i64)
                    .ok()
                    .flatten()
                    .is_some_and(|b| b.is_standard_bot);
                if is_standard {
                    return false;
                }
                if is_group_or_channel && buid.0 == crate::db::miniapp_store::BOTFATHER_USER_ID {
                    return false;
                }
                true
            })
            .collect();
        if ai_bot_members.is_empty() && !is_group_or_channel {
            ai_bot_members = bot_members
                .iter()
                .copied()
                .filter(|&buid| {
                    !state
                        .db
                        .get_bot_by_user_id(buid.0 as i64)
                        .ok()
                        .flatten()
                        .is_some_and(|b| b.is_standard_bot)
                })
                .collect();
        }
        if ai_bot_members.is_empty() {
            return Vec::new();
        }
        if ai_bot_members.len() == 1 {
            return vec![(ai_bot_members[0], false)];
        }
        if text.trim().starts_with('/') {
            return vec![(ai_bot_members[0], true)];
        }

        // Multi-bot group without explicit `@mention` / `@all` / reply: invoke Stage 1
        // Grok Bot `shouldReply` group wake gate so relevant specialists engage naturally
        // and general human messages deterministically wake a primary responder.
        let now_ms = Utc::now().timestamp_millis();
        let (recent_speaker_bot_user_id, remaining_loop_budget, bot_recency): (
            Option<i64>,
            u32,
            HashMap<UserId, u64>,
        ) = {
            let groups = state.multi_agent_groups.read();
            if let Some(room) = groups.get(&chat_id) {
                let mut recency = HashMap::new();
                for &buid in &ai_bot_members {
                    if let Some(secs) = room.seconds_since_last_reply(buid, now_ms) {
                        recency.insert(buid, secs);
                    }
                }
                let rem = if !sender_is_bot {
                    gpui_telegram_agent::DEFAULT_MAX_LOOP_HOPS
                } else {
                    room.loop_budget
                        .max_hops()
                        .saturating_sub(room.loop_budget.current_hop())
                };
                (
                    room.recent_speaker_bot_user_id.map(|u| u.0 as i64),
                    rem,
                    recency,
                )
            } else {
                (
                    None,
                    gpui_telegram_agent::DEFAULT_MAX_LOOP_HOPS,
                    HashMap::new(),
                )
            }
        };

        // Align server-side multi-bot ordering with OpenBot Lead Agent: if one of the
        // group's AI bots has `admin_title == "Lead"`, place it first so general greetings
        // and primary fallback routing deterministically select the group's Lead bot.
        let persisted_lead_bot: Option<UserId> = ai_bot_members.iter().copied().find(|&buid| {
            state
                .db
                .get_chat_member(chat_id, buid)
                .ok()
                .flatten()
                .and_then(|m| m.admin_title)
                .is_some_and(|t| t.trim().eq_ignore_ascii_case("lead"))
        });
        if let Some(lead_uid) = persisted_lead_bot {
            if let Some(pos) = ai_bot_members.iter().position(|&id| id == lead_uid) {
                if pos > 0 {
                    ai_bot_members.remove(pos);
                    ai_bot_members.insert(0, lead_uid);
                }
            }
        }

        let candidates: Vec<gpui_telegram_agent::GroupWakeBotCandidate> = ai_bot_members
            .iter()
            .map(|&buid| {
                let reg = state.db.get_bot_by_user_id(buid.0 as i64).ok().flatten();
                let inst = state.fabushi_bots.get_by_user_id(buid.0 as i64);
                let user = state.db.get_user(buid).ok().flatten();
                let profile = inst.as_ref().map(|i| i.profile());
                let settings = inst.as_ref().map(|i| i.settings());

                let agent_id = inst
                    .as_ref()
                    .map(|i| i.agent_id.clone())
                    .or_else(|| {
                        reg.as_ref()
                            .map(|b| b.agent_id.clone())
                            .filter(|s| !s.trim().is_empty())
                    })
                    .unwrap_or_else(|| format!("bot_{}", buid.0));
                let name = profile
                    .as_ref()
                    .map(|p| p.name.clone())
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| {
                        reg.as_ref()
                            .map(|b| b.display_name.clone())
                            .filter(|s| !s.trim().is_empty())
                    })
                    .or_else(|| {
                        user.as_ref()
                            .map(|u| u.first_name.clone())
                            .filter(|s| !s.trim().is_empty())
                    })
                    .unwrap_or_else(|| agent_id.clone());
                let username = settings
                    .as_ref()
                    .map(|s| s.username.clone())
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| {
                        reg.as_ref()
                            .map(|b| b.username.clone())
                            .filter(|s| !s.trim().is_empty())
                    })
                    .or_else(|| user.as_ref().and_then(|u| u.username.clone()))
                    .unwrap_or_default();
                let role = profile
                    .as_ref()
                    .map(|p| p.title.clone())
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| {
                        reg.as_ref()
                            .map(|b| b.about.clone())
                            .filter(|s| !s.trim().is_empty())
                    })
                    .unwrap_or_default();
                let description = profile
                    .as_ref()
                    .map(|p| p.description.clone())
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| {
                        reg.as_ref()
                            .map(|b| b.description.clone())
                            .filter(|s| !s.trim().is_empty())
                    })
                    .or_else(|| {
                        reg.as_ref()
                            .map(|b| b.ai_persona.clone())
                            .filter(|s| !s.trim().is_empty())
                    })
                    .or_else(|| user.as_ref().and_then(|u| u.bio.clone()))
                    .unwrap_or_default();

                let mut skills = Vec::new();
                if let Some(ref inst) = inst {
                    for entry in inst.hermes().skills().skills_list_index() {
                        if !entry.name.trim().is_empty() && !skills.contains(&entry.name) {
                            skills.push(entry.name);
                        }
                        for tag in entry.tags {
                            let clean = tag.trim().to_string();
                            if !clean.is_empty() && !skills.contains(&clean) {
                                skills.push(clean);
                            }
                        }
                    }
                }

                gpui_telegram_agent::GroupWakeBotCandidate {
                    bot_user_id: buid.0 as i64,
                    agent_id,
                    name,
                    username,
                    role,
                    description,
                    skills,
                    seconds_since_last_reply: bot_recency.get(&buid).copied(),
                }
            })
            .collect();

        if !candidates.is_empty() {
            let decision = gpui_telegram_agent::evaluate_group_wake_gate(
                &gpui_telegram_agent::GroupWakeGateInput {
                    candidates,
                    message_text: text.to_string(),
                    explicit_mentions: mentions,
                    reply_to_bot_user_id: None,
                    recent_speaker_bot_user_id,
                    sender_is_human: !sender_is_bot,
                    remaining_loop_budget,
                    ..Default::default()
                },
            );
            if decision.should_wake && !decision.wake_bot_user_ids.is_empty() {
                if decision.reason == gpui_telegram_agent::GroupWakeReason::PrimaryFallback {
                    let top_had_signal = decision.scores.first().is_some_and(|s| s.score > 0.0);
                    if !top_had_signal {
                        if let Some(lead_uid) = persisted_lead_bot {
                            return vec![(lead_uid, false)];
                        }
                    }
                }
                let is_explicit = matches!(
                    decision.reason,
                    gpui_telegram_agent::GroupWakeReason::MentionAll
                        | gpui_telegram_agent::GroupWakeReason::ExplicitMention
                        | gpui_telegram_agent::GroupWakeReason::ReplyToBot
                );
                return decision
                    .wake_bot_user_ids
                    .into_iter()
                    .filter(|id| *id > 0)
                    .map(|id| (UserId(id as u64), is_explicit))
                    .collect();
            }
        }
        return Vec::new();
    }

    detect_bot_in_chat(&state.db, chat_id, sender_id, text)
        .into_iter()
        .map(|uid| (uid, false))
        .collect()
}

/// Identifies if a message sent to `chat_id` should trigger an AI Bot response.
/// Checks:
/// 1. Chat members for any member marked with `is_bot == true` (excluding sender).
/// 2. 1:1 chat where `chat_id` represents a Bot user.
/// 3. Chat title/username contains "bot" or "ai".
/// 4. Message text starts with slash command (`/`) or mentions `@bot`.
pub(crate) fn detect_bot_in_chat(
    db: &crate::db::ServerDatabase,
    chat_id: ChatId,
    sender_id: UserId,
    text: &str,
) -> Option<UserId> {
    if db
        .get_user(sender_id)
        .ok()
        .flatten()
        .is_some_and(|u| u.is_bot)
    {
        return None;
    }

    // 1. Check chat members for an explicit bot user
    if let Ok(members) = db.get_chat_members(chat_id) {
        for member_id in members {
            if member_id != sender_id {
                if let Ok(Some(user)) = db.get_user(member_id) {
                    if user.is_bot {
                        return Some(member_id);
                    }
                }
            }
        }
    }

    // 2. Check if 1:1 peer is a bot
    if chat_id.0 > 0 {
        if let Ok(Some(user)) = db.get_user(UserId(chat_id.0 as u64)) {
            if user.is_bot && user.user_id != sender_id {
                return Some(user.user_id);
            }
        }
    }

    // 3. Check chat_type == 4 (Bot DM), welcome bot chat, or chat title / username
    if is_welcome_bot_chat(chat_id) {
        return Some(ensure_default_ai_bot(db));
    }
    if let Ok(Some(chat)) = db.get_chat(chat_id) {
        if chat.chat_type == 4 {
            return Some(ensure_default_ai_bot(db));
        }
        let title_lower = chat.title.to_lowercase();
        let is_bot_chat = title_lower.contains("bot")
            || title_lower.contains("ai assistant")
            || title_lower.contains("hermes")
            || chat
                .username
                .as_ref()
                .map(|u| u.to_lowercase().ends_with("bot"))
                .unwrap_or(false);
        if is_bot_chat {
            return Some(ensure_default_ai_bot(db));
        }
    }

    // 4. Check slash command or explicit bot tag
    let trimmed = text.trim();
    if trimmed.starts_with('/') || trimmed.contains("@bot") {
        return Some(ensure_default_ai_bot(db));
    }

    None
}

fn deliver_proactive_message_raw(
    db: &crate::db::ServerDatabase,
    pipeline: &crate::messaging::pipeline::MessagePipeline,
    gateway_hub: &GatewayHub,
    chat_id: ChatId,
    bot_id_hint: Option<&str>,
    text: &str,
) {
    let trimmed = text.trim();
    if trimmed.is_empty() || db.get_chat(chat_id).ok().flatten().is_none() {
        return;
    }
    let bot_user_id = bot_id_hint
        .and_then(crate::routes::hermes::parse_bot_id_str_u64)
        .map(UserId)
        .filter(|uid| db.get_user(*uid).ok().flatten().is_some_and(|u| u.is_bot))
        .or_else(|| {
            db.get_chat_members(chat_id).ok().and_then(|members| {
                members
                    .into_iter()
                    .find(|uid| db.get_user(*uid).ok().flatten().is_some_and(|u| u.is_bot))
            })
        })
        .unwrap_or_else(|| ensure_default_ai_bot(db));

    let mut bot_msg = MessageItem::new(
        MsgId(0),
        chat_id,
        bot_user_id,
        PeerId::Chat(chat_id),
        MessageContent::plain_text(trimmed),
    );
    bot_msg.flags.is_out = false;
    if let Ok(pts_update) = pipeline.process_incoming_message(bot_msg) {
        gateway_hub.broadcast_to_chat_and_members(
            chat_id,
            None,
            gpui_telegram_proto::ws::WsServerFrame::PtsPush(pts_update),
        );
    }
}

/// Server-side [`fabushi_harness::WorkflowEventSink`] delivering completed, failed, or
/// human-checkpoint workflow notifications proactively into authorized target chats.
struct ServerWorkflowEventSink {
    db: std::sync::Weak<crate::db::ServerDatabase>,
    pipeline: std::sync::Weak<crate::messaging::pipeline::MessagePipeline>,
    gateway_hub: std::sync::Weak<GatewayHub>,
    fabushi_bots: std::sync::Weak<gpui_telegram_agent::fabushi_bot::FabushiBotHost>,
    harness: std::sync::Weak<crate::harness_service::FabushiHarnessService>,
}

fn parse_strict_owner_user_id(raw: &str) -> Option<UserId> {
    let trimmed = raw.trim();
    let digits = trimmed.strip_prefix("user_").unwrap_or(trimmed);
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u64>().ok().filter(|id| *id > 0).map(UserId)
}

fn parse_user_core_scope_owner(raw: &str) -> Option<UserId> {
    let trimmed = raw.trim();
    let rest = trimmed.strip_prefix("user_")?;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    let after = &rest[digits.len()..];
    if after.is_empty() || after.starts_with('_') || after.starts_with(':') {
        digits.parse::<u64>().ok().filter(|id| *id > 0).map(UserId)
    } else {
        None
    }
}

/// Fail-closed multi-tenant authorization check before proactive workflow delivery into `chat_id`.
///
/// Guarantees that:
/// - Unowned workflows NEVER deliver messages into any chat.
/// - Owner users must still be active chat members (or server admins) at delivery time.
/// - Bound private bots must be owned by the workflow owner, official, or active chat members.
fn authorize_workflow_chat_delivery(
    db: &crate::db::ServerDatabase,
    fabushi_bots: &gpui_telegram_agent::fabushi_bot::FabushiBotHost,
    owner_user_id: Option<&str>,
    owner_bot_id: Option<&str>,
    chat_id: ChatId,
) -> Result<Option<String>, &'static str> {
    let chat = db
        .get_chat(chat_id)
        .ok()
        .flatten()
        .ok_or("target_chat_not_found")?;

    let mut resolved_owner_user = match owner_user_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => Some(parse_strict_owner_user_id(raw).ok_or("invalid_owner_user_id")?),
        None => None,
    };

    let resolved_owner_bot: Option<u64> =
        match owner_bot_id.map(str::trim).filter(|s| !s.is_empty()) {
            None => None,
            Some(raw) => {
                if let Some(scope_uid) = parse_user_core_scope_owner(raw) {
                    if let Some(existing_uid) = resolved_owner_user {
                        if existing_uid != scope_uid {
                            return Err("owner_user_scope_mismatch");
                        }
                    } else {
                        resolved_owner_user = Some(scope_uid);
                    }
                    None
                } else if let Some(bid) = crate::routes::hermes::parse_bot_id_str_u64(raw) {
                    Some(bid)
                } else {
                    let base = raw.split(':').next().unwrap_or(raw);
                    if let Some(pos) = raw.find(":user_") {
                        let scope_uid = parse_user_core_scope_owner(&raw[pos + 1..])
                            .ok_or("invalid_owner_scope")?;
                        if let Some(existing_uid) = resolved_owner_user {
                            if existing_uid != scope_uid {
                                return Err("owner_user_scope_mismatch");
                            }
                        } else {
                            resolved_owner_user = Some(scope_uid);
                        }
                    }
                    if let Some(bid) = crate::routes::hermes::parse_bot_id_str_u64(base) {
                        Some(bid)
                    } else if let Some(inst) = fabushi_bots.get_by_agent_id_or_username(base) {
                        let bid = u64::try_from(inst.bot_user_id)
                            .ok()
                            .filter(|id| *id > 0)
                            .ok_or("invalid_owner_bot_id")?;
                        Some(bid)
                    } else {
                        return Err("unrecognized_owner_bot_id");
                    }
                }
            }
        };

    let is_active_member = |uid: UserId| -> bool {
        chat.creator_id == uid
            || db
                .get_chat_member(chat_id, uid)
                .ok()
                .flatten()
                .is_some_and(|m| !crate::db::ServerDatabase::is_inactive_member_role(&m.role))
    };

    match (resolved_owner_user, resolved_owner_bot) {
        (None, None) => Err("missing_workflow_owner"),
        (Some(uid), bot_opt) => {
            let is_admin = db
                .get_user(uid)
                .ok()
                .flatten()
                .is_some_and(|u| u.is_support);
            if !is_admin && !is_active_member(uid) {
                return Err("owner_user_not_active_chat_member");
            }
            if let Some(bid) = bot_opt {
                let owns_bot = fabushi_bots
                    .get_by_user_id(bid as i64)
                    .is_some_and(|i| i.settings().owner_user_id == uid.0 as i64)
                    || db
                        .get_bot_by_user_id(bid as i64)
                        .ok()
                        .flatten()
                        .is_some_and(|b| b.owner_user_id == uid.0 as i64);
                let official = bid == 777_000
                    || bid == crate::db::miniapp_store::BOTFATHER_USER_ID
                    || db
                        .get_bot_by_user_id(bid as i64)
                        .ok()
                        .flatten()
                        .is_some_and(|b| b.is_official);
                let bot_in_chat = is_active_member(UserId(bid));
                if !is_admin && !owns_bot && !official && !bot_in_chat {
                    return Err("owner_bot_unauthorized_for_chat");
                }
                return Ok(Some(bid.to_string()));
            }
            Ok(None)
        }
        (None, Some(bid)) => {
            if !is_active_member(UserId(bid)) {
                return Err("owner_bot_not_active_chat_member");
            }
            Ok(Some(bid.to_string()))
        }
    }
}

impl fabushi_harness::WorkflowEventSink for ServerWorkflowEventSink {
    fn on_event(&self, event: fabushi_harness::WorkflowRuntimeEvent) {
        if let Some(harness) = self.harness.upgrade() {
            harness.ingest_workflow_event(&event);
        }
        let (workflow_id, owner_user_id, owner_bot_id, target_chat_id, deliver_to_chat, text) =
            match event {
                fabushi_harness::WorkflowRuntimeEvent::RunCompleted {
                    workflow_id,
                    workflow_name,
                    owner_bot_id,
                    owner_user_id,
                    target_chat_id,
                    deliver_to_chat,
                    trigger_source,
                    output_summary,
                    report,
                } => {
                    if report.dry_run || !deliver_to_chat {
                        return;
                    }
                    let summary = if !output_summary.trim().is_empty() {
                        output_summary.trim().to_string()
                    } else {
                        fabushi_harness::summarize_workflow_report(&report)
                    };
                    let token_label = if report.llm_tokens_used == 0 {
                        "0 Token".to_string()
                    } else {
                        format!("{} tokens", report.llm_tokens_used)
                    };
                    let msg = format!(
                        "【Fabushi 工作流已完成】{workflow_name}\n{summary}\n（触发：{trigger_source} · {token_label} · {}ms）",
                        report.duration_ms
                    );
                    (
                        workflow_id,
                        owner_user_id,
                        owner_bot_id,
                        target_chat_id,
                        deliver_to_chat,
                        msg,
                    )
                }
                fabushi_harness::WorkflowRuntimeEvent::RunFailed {
                    workflow_id,
                    workflow_name,
                    owner_bot_id,
                    owner_user_id,
                    target_chat_id,
                    deliver_to_chat,
                    trigger_source,
                    output_summary,
                    report,
                } => {
                    if report.dry_run || !deliver_to_chat {
                        return;
                    }
                    let err_detail = report
                        .error
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .or_else(|| {
                            let s = output_summary.trim();
                            (!s.is_empty()).then_some(s)
                        })
                        .unwrap_or("Workflow execution failed");
                    let msg = format!(
                        "【Fabushi 工作流执行失败】{workflow_name}\n错误：{err_detail}\n（触发：{trigger_source} · run_id={}）",
                        report.run_id
                    );
                    (
                        workflow_id,
                        owner_user_id,
                        owner_bot_id,
                        target_chat_id,
                        deliver_to_chat,
                        msg,
                    )
                }
                fabushi_harness::WorkflowRuntimeEvent::CheckpointRequired {
                    workflow_id,
                    workflow_name,
                    owner_bot_id,
                    owner_user_id,
                    target_chat_id,
                    deliver_to_chat,
                    trigger_source,
                    output_summary: _,
                    run_id,
                    status,
                    reason,
                    page_url,
                    screenshot_path: _,
                } => {
                    if !deliver_to_chat {
                        return;
                    }
                    let mut msg = format!(
                        "【Fabushi 工作流等待人工介入】{workflow_name}\n状态：{}\n原因：{reason}\n触发：{trigger_source} · run_id={run_id}",
                        status.as_str()
                    );
                    if let Some(url) = page_url.as_deref().map(str::trim).filter(|s| !s.is_empty())
                    {
                        msg.push_str(&format!("\n页面：{url}"));
                    }
                    (
                        workflow_id,
                        owner_user_id,
                        owner_bot_id,
                        target_chat_id,
                        deliver_to_chat,
                        msg,
                    )
                }
            };

        if !deliver_to_chat {
            return;
        }
        let Some(cid) = target_chat_id else {
            return;
        };
        let (Some(db), Some(pipeline), Some(gateway_hub), Some(fabushi_bots)) = (
            self.db.upgrade(),
            self.pipeline.upgrade(),
            self.gateway_hub.upgrade(),
            self.fabushi_bots.upgrade(),
        ) else {
            return;
        };

        match authorize_workflow_chat_delivery(
            &db,
            &fabushi_bots,
            owner_user_id.as_deref(),
            owner_bot_id.as_deref(),
            ChatId(cid),
        ) {
            Ok(bot_hint) => {
                deliver_proactive_message_raw(
                    &db,
                    &pipeline,
                    &gateway_hub,
                    ChatId(cid),
                    bot_hint.as_deref(),
                    &text,
                );
            }
            Err(denial_reason) => {
                tracing::warn!(
                    workflow_id = %workflow_id,
                    target_chat_id = cid,
                    owner_user_id = ?owner_user_id,
                    owner_bot_id = ?owner_bot_id,
                    reason = denial_reason,
                    "Blocked proactive workflow chat delivery (fail-closed multi-tenant check)"
                );
            }
        }
    }
}

pub(crate) fn resolve_floor_speaker_display_name(state: &AppState, raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Some(id_str) = trimmed.strip_prefix("bot_") {
        if let Ok(bid) = id_str.parse::<i64>() {
            if let Ok(Some(rec)) = state.db.get_bot_by_user_id(bid) {
                let dn = rec.display_name.trim();
                if !dn.is_empty() {
                    return dn.to_string();
                }
            }
            if let Ok(Some(u)) = state.db.get_user(UserId(bid as u64)) {
                let fn_trim = u.first_name.trim();
                if !fn_trim.is_empty() {
                    return fn_trim.to_string();
                }
                if let Some(un) = u
                    .username
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    return un.to_string();
                }
            }
            if let Some(inst) = state.fabushi_bots.get_by_user_id(bid) {
                let name = inst.profile().name;
                if !name.trim().is_empty() {
                    return name.trim().to_string();
                }
            }
        }
    }
    if let Some(inst) = state.fabushi_bots.get_by_agent_id_or_username(trimmed) {
        if let Ok(Some(rec)) = state.db.get_bot_by_user_id(inst.bot_user_id) {
            let dn = rec.display_name.trim();
            if !dn.is_empty() {
                return dn.to_string();
            }
        }
        let name = inst.profile().name;
        if !name.trim().is_empty() {
            return name.trim().to_string();
        }
    }
    trimmed.to_string()
}

pub(crate) fn broadcast_agent_floor_changed(
    state: &AppState,
    chat_id: ChatId,
    current_speaker: Option<String>,
    queued_count: usize,
    loop_hops: u32,
) {
    let resolved_speaker = current_speaker
        .map(|s| resolve_floor_speaker_display_name(state, &s))
        .filter(|s| !s.trim().is_empty());
    if let Ok((_, pts_update)) = state.pts_engine.advance_pts(
        chat_id,
        0,
        gpui_telegram_proto::sync::UpdateEvent::AgentFloorChanged {
            chat_id,
            current_speaker: resolved_speaker,
            queued_count,
            loop_hops,
        },
    ) {
        state.gateway_hub.broadcast_to_chat_and_members(
            chat_id,
            None,
            gpui_telegram_proto::ws::WsServerFrame::PtsPush(pts_update),
        );
    }
}

pub(crate) fn record_group_bot_reply(state: &AppState, chat_id: ChatId, bot_user_id: UserId) {
    let now_ms = Utc::now().timestamp_millis();
    let mut groups = state.multi_agent_groups.write();
    let room = groups
        .entry(chat_id)
        .or_insert_with(|| GroupMultiAgentRoom::new(chat_id));
    room.record_bot_reply(bot_user_id, now_ms);
}

struct FencedFloorReleaseGuard {
    state: Arc<AppState>,
    chat_id: ChatId,
    floor: gpui_telegram_agent::FloorControlQueue,
    agent_id: String,
    nonce: String,
    released: bool,
}

impl FencedFloorReleaseGuard {
    fn release_now(&mut self) {
        if self.released {
            return;
        }
        self.released = true;
        if self.floor.release_turn(&self.agent_id, &self.nonce) {
            let next_speaker = self.floor.current_speaker_id();
            let queued_cnt = self.floor.queued_count();
            let hops = self
                .state
                .multi_agent_groups
                .read()
                .get(&self.chat_id)
                .map(|r| r.loop_budget.current_hop())
                .unwrap_or(0);
            broadcast_agent_floor_changed(
                &self.state,
                self.chat_id,
                next_speaker,
                queued_cnt,
                hops,
            );
        }
    }
}

impl Drop for FencedFloorReleaseGuard {
    fn drop(&mut self) {
        self.release_now();
    }
}

#[allow(dead_code)]
pub(crate) async fn maybe_trigger_bot_reply(
    state: &Arc<AppState>,
    chat_id: ChatId,
    sender_id: UserId,
    text: &str,
) {
    maybe_trigger_bot_reply_with_reply_to(state, chat_id, sender_id, text, None).await;
}

pub(crate) async fn maybe_trigger_bot_reply_with_reply_to(
    state: &Arc<AppState>,
    chat_id: ChatId,
    sender_id: UserId,
    text: &str,
    reply_to_msg_id: Option<MsgId>,
) {
    let resolved_topic = reply_to_msg_id.and_then(|rid| {
        state
            .db
            .get_message(chat_id, rid)
            .ok()
            .flatten()
            .and_then(|m| m.topic_id)
    });
    maybe_trigger_bot_reply_with_context(
        state,
        chat_id,
        sender_id,
        text,
        reply_to_msg_id,
        resolved_topic,
    )
    .await;
}

pub(crate) async fn maybe_trigger_bot_reply_with_context(
    state: &Arc<AppState>,
    chat_id: ChatId,
    sender_id: UserId,
    text: &str,
    reply_to_msg_id: Option<MsgId>,
    topic_id: Option<TopicId>,
) {
    maybe_trigger_bot_reply_with_floating_context(
        state,
        chat_id,
        sender_id,
        text,
        reply_to_msg_id,
        topic_id,
        None,
    )
    .await;
}

pub(crate) async fn maybe_trigger_bot_reply_with_floating_context(
    state: &Arc<AppState>,
    chat_id: ChatId,
    sender_id: UserId,
    text: &str,
    reply_to_msg_id: Option<MsgId>,
    topic_id: Option<TopicId>,
    floating_tabs_context: Option<&str>,
) {
    maybe_trigger_bot_reply_with_media(
        state,
        chat_id,
        sender_id,
        text,
        reply_to_msg_id,
        topic_id,
        floating_tabs_context,
        None,
        None,
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn maybe_trigger_bot_reply_with_media(
    state: &Arc<AppState>,
    chat_id: ChatId,
    sender_id: UserId,
    text: &str,
    reply_to_msg_id: Option<MsgId>,
    topic_id: Option<TopicId>,
    floating_tabs_context: Option<&str>,
    inbound_msg_id: Option<MsgId>,
    inbound_content: Option<MessageContent>,
) {
    let sender_is_bot = state
        .db
        .get_user(sender_id)
        .ok()
        .flatten()
        .is_some_and(|u| u.is_bot);
    if !sender_is_bot {
        let is_group_room = state
            .db
            .get_chat(chat_id)
            .ok()
            .flatten()
            .is_some_and(|c| c.chat_type != 0 && c.chat_type != 4);
        let (preempted_nonce, floor_snapshot) = {
            let mut groups = state.multi_agent_groups.write();
            let room = groups
                .entry(chat_id)
                .or_insert_with(|| GroupMultiAgentRoom::new(chat_id));
            room.loop_budget.reset();
            let preempted = if is_group_room {
                room.floor.preempt_for_user_interruption()
            } else {
                None
            };
            (preempted, room.floor.clone())
        };
        if preempted_nonce.is_some() {
            broadcast_agent_floor_changed(
                state,
                chat_id,
                floor_snapshot.current_speaker_id(),
                floor_snapshot.queued_count(),
                0,
            );
        }
    }

    let targets =
        detect_target_bots_with_addressing(state, chat_id, sender_id, text, reply_to_msg_id);
    for (bot_user_id, is_explicitly_addressed) in targets {
        let prio = if sender_is_bot {
            gpui_telegram_agent::FloorPriority::TaskAssignee
        } else {
            gpui_telegram_agent::FloorPriority::DirectMention
        };
        dispatch_bot_turn_with_floor_and_budget(
            state,
            chat_id,
            sender_id,
            bot_user_id,
            text,
            topic_id,
            prio,
            is_explicitly_addressed,
            floating_tabs_context,
            inbound_msg_id,
            inbound_content.clone(),
        )
        .await;
    }
}

pub(crate) async fn dispatch_bot_handoff_to_target(
    state: &Arc<AppState>,
    chat_id: ChatId,
    human_initiator: UserId,
    from_agent_label: &str,
    target_bot_id: UserId,
    target_agent_label: &str,
    handoff_text: &str,
    topic_id: Option<TopicId>,
) {
    let hop_info = {
        let mut groups = state.multi_agent_groups.write();
        let room = groups
            .entry(chat_id)
            .or_insert_with(|| GroupMultiAgentRoom::new(chat_id));
        room.loop_budget.current_hop()
    };
    if hop_info >= gpui_telegram_agent::DEFAULT_MAX_LOOP_HOPS {
        return;
    }
    if let Ok((_, pts_update)) = state.pts_engine.advance_pts(
        chat_id,
        0,
        gpui_telegram_proto::sync::UpdateEvent::AgentHandoffEvent {
            chat_id,
            from_agent: from_agent_label.to_string(),
            to_agent: target_agent_label.to_string(),
            hop: hop_info + 1,
            max_hops: gpui_telegram_agent::DEFAULT_MAX_LOOP_HOPS,
        },
    ) {
        state.gateway_hub.broadcast_to_chat_and_members(
            chat_id,
            None,
            gpui_telegram_proto::ws::WsServerFrame::PtsPush(pts_update),
        );
    }
    dispatch_bot_turn_with_floor_and_budget(
        state,
        chat_id,
        human_initiator,
        target_bot_id,
        handoff_text,
        topic_id,
        gpui_telegram_agent::FloorPriority::TaskAssignee,
        true,
        None,
        None,
        None,
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
async fn dispatch_bot_turn_with_floor_and_budget(
    state: &Arc<AppState>,
    chat_id: ChatId,
    sender_id: UserId,
    bot_user_id: UserId,
    text: &str,
    topic_id: Option<TopicId>,
    prio: gpui_telegram_agent::FloorPriority,
    is_explicitly_addressed: bool,
    floating_tabs_context: Option<&str>,
    inbound_msg_id: Option<MsgId>,
    inbound_content: Option<MessageContent>,
) {
    if state
        .db
        .get_bot_by_user_id(bot_user_id.0 as i64)
        .ok()
        .flatten()
        .is_some_and(|b| b.is_standard_bot)
    {
        return;
    }
    let vk = state.agent_capability_key.verifying_key();
    let now_ts = Utc::now().timestamp();
    let agent_key = state
        .fabushi_bots
        .get_by_user_id(bot_user_id.0 as i64)
        .map(|i| i.agent_id.clone())
        .unwrap_or_else(|| format!("bot_{}", bot_user_id.0));
    let tok = gpui_telegram_agent::ScopedCapabilityToken::issue(
        &state.agent_capability_key,
        &agent_key,
        chat_id.0,
        vec!["chat:write".into()],
        120,
    );
    if !tok.verify_for_scope(&vk, now_ts, &agent_key, chat_id.0, "chat:write") {
        return;
    }
    let is_group_room = state
        .db
        .get_chat(chat_id)
        .ok()
        .flatten()
        .is_some_and(|c| c.chat_type != 0 && c.chat_type != 4);
    if !is_group_room {
        Box::pin(
            crate::routes::bots_miniapps::handle_ai_bot_reply_with_media(
                state,
                chat_id,
                sender_id,
                bot_user_id,
                text,
                topic_id,
                None,
                is_explicitly_addressed,
                floating_tabs_context,
                inbound_msg_id,
                inbound_content,
            ),
        )
        .await;
        return;
    }
    let (hops, remaining_hops, floor_queue) = {
        let mut groups = state.multi_agent_groups.write();
        let room = groups
            .entry(chat_id)
            .or_insert_with(|| GroupMultiAgentRoom::new(chat_id));
        let Ok(hop) = room.loop_budget.record_hop(&agent_key) else {
            return;
        };
        let remaining = room.loop_budget.max_hops().saturating_sub(hop);
        (hop, remaining, room.floor.clone())
    };
    let is_winding_down = remaining_hops <= 1;
    let timeout = std::time::Duration::from_millis(floor_queue.lease_duration_ms().max(5_000));
    let Some(grant) = floor_queue
        .acquire_floor_wait_with_options(&agent_key, prio, timeout, is_winding_down)
        .await
    else {
        return;
    };
    broadcast_agent_floor_changed(
        state,
        chat_id,
        Some(agent_key.clone()),
        floor_queue.queued_count(),
        hops,
    );
    let mut floor_guard = FencedFloorReleaseGuard {
        state: Arc::clone(state),
        chat_id,
        floor: floor_queue.clone(),
        agent_id: agent_key.clone(),
        nonce: grant.nonce.clone(),
        released: false,
    };
    let floor_fence = crate::routes::hermes::BotTurnFloorFence {
        floor: floor_queue,
        agent_id: agent_key,
        nonce: grant.nonce,
        is_winding_down: grant.is_winding_down,
        remaining_hops,
    };
    Box::pin(
        crate::routes::bots_miniapps::handle_ai_bot_reply_with_media(
            state,
            chat_id,
            sender_id,
            bot_user_id,
            text,
            topic_id,
            Some(floor_fence),
            is_explicitly_addressed,
            floating_tabs_context,
            inbound_msg_id,
            inbound_content,
        ),
    )
    .await;
    floor_guard.release_now();
}

/// Returns true if `chat_id` is in the reserved `700_000_000..750_000_000` range for per-user
/// `Telegram Official Bot` welcome chats (keeping `750_000_000+` human contact direct chats separate).
pub(crate) fn is_welcome_bot_chat(chat_id: ChatId) -> bool {
    (700_000_000..750_000_000).contains(&chat_id.0)
}

/// Provisions the Official Telegram Welcome Bot (`Telegram Official Bot`, `user_id: 777000`,
/// `chat_id: 700_000_000 + user_id`) and seeds welcome messages if not yet present.
pub(crate) fn ensure_user_welcome_bot(
    state: &AppState,
    user_id: UserId,
    first_name_hint: Option<&str>,
) -> ChatId {
    let bot_id = ensure_default_ai_bot(&state.db);
    let now_ms = Utc::now().timestamp_millis();

    let mut display_name = first_name_hint
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    if let Ok(existing_user) = state.db.get_user(user_id) {
        if let Some(u) = existing_user {
            if display_name.is_none() && !u.first_name.trim().is_empty() {
                display_name = Some(u.first_name);
            }
        } else {
            let mem_user = state.session_manager.get_user(user_id);
            let first_name = display_name
                .clone()
                .or_else(|| mem_user.as_ref().map(|m| m.first_name.clone()))
                .unwrap_or_else(|| format!("User {}", user_id.0));
            display_name = Some(first_name.clone());
            let db_user = crate::db::schema::UserRecord {
                user_id,
                username: mem_user
                    .as_ref()
                    .map(|m| m.username.clone())
                    .or_else(|| Some(format!("user_{}", user_id.0))),
                phone: None,
                first_name,
                last_name: mem_user.as_ref().and_then(|m| m.last_name.clone()),
                bio: None,
                password_hash: mem_user.as_ref().map(|m| m.password_hash.clone()),
                is_bot: false,
                is_verified: false,
                is_support: false,
                is_scam: false,
                is_fake: false,
                profile_photo_file_id: None,
                account_generation: 1,
                created_at_ms: now_ms,
                updated_at_ms: now_ms,
            };
            let _ = state.db.create_user(&db_user);
        }
    }

    let welcome_chat_id = ChatId(700_000_000 + user_id.0 as i64);
    if let Ok(None) = state.db.get_chat(welcome_chat_id) {
        let chat = crate::db::schema::ChatRecord {
            chat_id: welcome_chat_id,
            chat_type: 0,
            peer_type: 1,
            title: "Telegram Official Bot".to_string(),
            username: None,
            about: Some("Official Fabushi Welcome & AI Assistant Bot".to_string()),
            creator_id: bot_id,
            is_forum: false,
            flags: 0,
            photo_file_id: None,
            slowmode_seconds: 0,
            linked_chat_id: None,
            pinned_message_id: None,
            pts: 0,
            last_message_id: MsgId(0),
            last_message_date_ms: now_ms,
            unread_count: 1,
            account_generation: 1,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        };
        if let Err(e) = state.db.create_chat(&chat) {
            tracing::warn!("Failed to create welcome chat {}: {}", welcome_chat_id.0, e);
        }
        let _ = state
            .db
            .add_chat_member(&crate::db::schema::ChatMemberRecord {
                chat_id: welcome_chat_id,
                user_id: bot_id,
                role: "creator".into(),
                permissions_bitmask: 0xFFFF,
                admin_title: Some("Official Bot".into()),
                admin_rights: 0xFFFFFFFF,
                banned_rights: 0,
                until_date_ms: None,
                joined_at_ms: now_ms,
                invited_by: None,
                updated_at_ms: now_ms,
            });
        let _ = state
            .db
            .add_chat_member(&crate::db::schema::ChatMemberRecord {
                chat_id: welcome_chat_id,
                user_id,
                role: "member".into(),
                permissions_bitmask: 0xFFFF,
                admin_title: None,
                admin_rights: 0,
                banned_rights: 0,
                until_date_ms: None,
                joined_at_ms: now_ms,
                invited_by: Some(bot_id),
                updated_at_ms: now_ms,
            });
    } else {
        let _ = state
            .db
            .add_chat_member(&crate::db::schema::ChatMemberRecord {
                chat_id: welcome_chat_id,
                user_id,
                role: "member".into(),
                permissions_bitmask: 0xFFFF,
                admin_title: None,
                admin_rights: 0,
                banned_rights: 0,
                until_date_ms: None,
                joined_at_ms: now_ms,
                invited_by: Some(bot_id),
                updated_at_ms: now_ms,
            });
    }

    state.gateway_hub.subscribe_chat(welcome_chat_id.0, user_id);
    state.gateway_hub.subscribe_chat(welcome_chat_id.0, bot_id);

    let has_messages = state
        .db
        .list_messages_with_topic(welcome_chat_id, None, None, 1)
        .map(|msgs| !msgs.is_empty())
        .unwrap_or(false);

    if !has_messages {
        let greet_name = display_name.unwrap_or_else(|| "新朋友".to_string());
        let welcome_text_1 = format!(
            "👋 欢迎来到 Fabushi Desktop (GPUI Edition)，{}！\n\n我是 Fabushi 官方 AI 机器人 (@fabushi_ai_bot)。您的账号已成功连接至云端，所有消息、联系人、群组与 AI Bot 均已启用实时同步。",
            greet_name
        );
        let welcome_text_2 = "✨ 快速上手指南：\n• 点击左上角搜索框右侧的「＋」按钮，可随时【添加联系人】（支持创建专属 AI Bot 或添加好友）或【创建群组】。\n• 点击顶部搜索框即可进入 Telegram 分类搜索视图（聊天 / 频道 / 应用 / 贴文 / 图片 / 视频 / 链接 / 文件 / 音乐 / 语音）。\n• 您也可以直接向我发送任何问题，我将作为您的官方 AI 助手为您解答！";

        for text in [welcome_text_1.as_str(), welcome_text_2] {
            let mut msg_item = MessageItem::new(
                MsgId(0),
                welcome_chat_id,
                bot_id,
                PeerId::Chat(welcome_chat_id),
                MessageContent::plain_text(text),
            );
            msg_item.flags.is_out = false;
            let _ = state.message_pipeline.process_incoming_message(msg_item);
        }
    }

    welcome_chat_id
}

pub(crate) fn extract_message_content_text(content: &MessageContent) -> String {
    match content {
        MessageContent::Text { text, .. } => text.clone(),
        MessageContent::Photo { caption, .. } => {
            caption.clone().unwrap_or_else(|| "[Photo]".to_string())
        }
        MessageContent::Video { caption, .. } => {
            caption.clone().unwrap_or_else(|| "[Video]".to_string())
        }
        MessageContent::Audio { title, caption, .. } => {
            let label = title.clone().unwrap_or_else(|| "[Audio]".to_string());
            match caption.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(cap) => format!("[Audio: {label}]\n{cap}"),
                None => label,
            }
        }
        MessageContent::Document {
            file_name, caption, ..
        } => match caption.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(cap) => format!("[File: {file_name}]\n{cap}"),
            None => format!("[File: {file_name}]"),
        },
        MessageContent::Voice(v) => match v
            .transcript
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(t) => format!("[Voice message ({}s)]\n{t}", v.duration_seconds.max(1)),
            None => "[Voice message]".to_string(),
        },
        MessageContent::VideoNote(_) => "[Video message]".to_string(),
        MessageContent::Media(m) => m.caption.clone().unwrap_or_else(|| "[Media]".to_string()),
        MessageContent::Poll(p) => format!("[Poll: {}]", p.question),
        MessageContent::Todo(t) => format!("[Todo: {}]", t.title),
        MessageContent::Invoice(i) => format!("[Invoice: {}]", i.title),
        MessageContent::GenerativeCard(g) => {
            let mut parts: Vec<String> = Vec::new();
            let title_t = g.title.trim();
            if !title_t.is_empty() {
                parts.push(title_t.to_string());
            }
            if let Some(sub) = g
                .subtitle
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                parts.push(sub.to_string());
            }
            for comp in &g.components {
                if let gpui_telegram_proto::cards::GenerativeComponent::Text { text, .. } = comp {
                    let t = text.trim();
                    if !t.is_empty() {
                        parts.push(t.to_string());
                    }
                }
            }
            if parts.len() <= 1 {
                format!("[Card: {}]", g.title)
            } else {
                parts.join("\n")
            }
        }
        MessageContent::Encrypted(_) => "[Encrypted message]".to_string(),
        MessageContent::Sticker(s) => match s.emoji.as_deref() {
            Some(e) if !e.is_empty() => format!("[Sticker {}]", e),
            _ => "[Sticker]".to_string(),
        },
        MessageContent::Animation(a) => a
            .caption
            .clone()
            .filter(|c| !c.trim().is_empty())
            .unwrap_or_else(|| "[GIF]".to_string()),
        MessageContent::Contact(c) => match c.last_name.as_deref() {
            Some(last) if !last.trim().is_empty() => {
                format!("[Contact: {} {}]", c.first_name, last)
            }
            _ => format!("[Contact: {}]", c.first_name),
        },
        MessageContent::Location(l) => format!("[Location: {:.5}, {:.5}]", l.latitude, l.longitude),
        MessageContent::LiveLocation(l) => {
            format!("[Live Location: {:.5}, {:.5}]", l.latitude, l.longitude)
        }
        MessageContent::Venue(v) => format!("[Venue: {}]", v.title),
        MessageContent::WebPage(w) => w
            .title
            .clone()
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| w.url.clone()),
        MessageContent::Dice(d) => format!("{} ({})", d.emoji, d.value),
        MessageContent::Call(c) => {
            if c.is_video {
                "[Video call]".to_string()
            } else {
                "[Voice call]".to_string()
            }
        }
        MessageContent::ServiceAction(s) => {
            if !s.text.trim().is_empty() {
                s.text.clone()
            } else {
                format!("[Action: {}]", s.action)
            }
        }
        MessageContent::HtmlWidget(w) => w
            .fallback_text
            .clone()
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| format!("[Widget: {}]", w.title)),
    }
}

// --- Chat Administrative Role & Permission Constants & Helpers (20 Upstream Telegram Flags) ---
pub use crate::messaging::permissions::{
    ADMIN_RIGHTS_ADD_ADMINS, ADMIN_RIGHTS_ALL_20, ADMIN_RIGHTS_ANONYMOUS, ADMIN_RIGHTS_BAN_USERS,
    ADMIN_RIGHTS_CHANGE_INFO, ADMIN_RIGHTS_DELETE_MESSAGES, ADMIN_RIGHTS_DELETE_STORIES,
    ADMIN_RIGHTS_EDIT_MESSAGES, ADMIN_RIGHTS_EDIT_STORIES, ADMIN_RIGHTS_INVITE_USERS,
    ADMIN_RIGHTS_MANAGE_CALL, ADMIN_RIGHTS_MANAGE_DIRECT, ADMIN_RIGHTS_MANAGE_LINKED_PEERS,
    ADMIN_RIGHTS_MANAGE_RANKS, ADMIN_RIGHTS_MANAGE_TOPICS, ADMIN_RIGHTS_MANAGE_WELCOME_MESSAGES,
    ADMIN_RIGHTS_OTHER, ADMIN_RIGHTS_PIN_MESSAGES, ADMIN_RIGHTS_POST_MESSAGES,
    ADMIN_RIGHTS_POST_STORIES, ADMIN_RIGHTS_PROCESS_JOIN_REQUESTS,
};

fn check_chat_membership(
    db: &crate::db::ServerDatabase,
    chat_id: ChatId,
    caller_id: UserId,
) -> Result<
    (
        crate::db::schema::ChatRecord,
        crate::db::schema::ChatMemberRecord,
        bool,
        bool,
    ),
    (StatusCode, Json<Value>),
> {
    let chat = match db.get_chat(chat_id) {
        Ok(Some(c)) => c,
        Ok(None) => {
            return Err((
                StatusCode::NOT_FOUND,
                Json(json!({ "error": "not_found", "message": "Chat not found" })),
            ));
        }
        Err(e) => {
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "database_error", "message": e.to_string() })),
            ));
        }
    };

    let caller_member = match db.get_chat_member(chat_id, caller_id) {
        Ok(Some(m)) => m,
        Ok(None) => {
            return Err((
                StatusCode::FORBIDDEN,
                Json(
                    json!({ "error": "forbidden", "message": "Caller is not a member of this chat" }),
                ),
            ));
        }
        Err(e) => {
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "database_error", "message": e.to_string() })),
            ));
        }
    };

    if chat.creator_id != caller_id
        && crate::db::ServerDatabase::is_inactive_member_role(&caller_member.role)
    {
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "forbidden", "message": "Caller membership is not active" })),
        ));
    }

    let is_creator = chat.creator_id == caller_id
        || caller_member.role.trim().eq_ignore_ascii_case("creator")
        || caller_member.role.trim().eq_ignore_ascii_case("owner");

    let is_admin =
        is_creator || crate::db::ServerDatabase::is_admin_member_role(&caller_member.role);

    Ok((chat, caller_member, is_creator, is_admin))
}

async fn chats_update(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(chat_id): Path<i64>,
    Json(payload): Json<Value>,
) -> Response {
    let (prev_chat, caller_member, is_creator, is_admin) =
        match check_chat_membership(&state.db, ChatId(chat_id), auth.user_id) {
            Ok(ctx) => ctx,
            Err(resp) => return resp.into_response(),
        };

    if !is_admin {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "forbidden", "message": "Only administrators can modify group information" })),
        ).into_response();
    }

    if !is_creator && (caller_member.admin_rights & ADMIN_RIGHTS_CHANGE_INFO) == 0 {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "forbidden", "message": "Admin lacks change_info permission" })),
        )
            .into_response();
    }

    let title = payload.get("title").and_then(|v| v.as_str());
    let about = payload.get("about").and_then(|v| v.as_str());
    let photo_file_id = payload.get("photo_file_id").and_then(|v| v.as_str());
    let is_forum = payload.get("is_forum").and_then(|v| v.as_bool());
    let slowmode_seconds = payload
        .get("slowmode_seconds")
        .or_else(|| payload.get("slow_mode_seconds"))
        .and_then(|v| v.as_u64())
        .map(|s| s.min(3600) as u32);
    let no_forwards = payload
        .get("no_forwards")
        .or_else(|| payload.get("has_protected_content"))
        .and_then(|v| v.as_bool());
    let default_banned_rights = payload
        .get("default_banned_rights")
        .and_then(crate::messaging::permissions::parse_banned_rights);
    let linked_chat_id: Option<Option<ChatId>> = if let Some(lc_val) = payload.get("linked_chat_id")
    {
        if lc_val.is_null() || lc_val.as_i64() == Some(0) {
            Some(None)
        } else if let Some(target_cid) = lc_val.as_i64().filter(|&id| id > 0) {
            let Ok(Some(target_chat)) = state.db.get_chat(ChatId(target_cid)) else {
                return (
                    StatusCode::NOT_FOUND,
                    Json(json!({ "error": "not_found", "message": "Linked discussion chat not found" })),
                ).into_response();
            };
            if !matches!(target_chat.chat_type, 1 | 2) {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "invalid_linked_chat", "message": "Linked discussion chat must be a group or supergroup" })),
                ).into_response();
            }
            let target_is_admin = target_chat.creator_id == auth.user_id
                || state
                    .db
                    .get_chat_member(ChatId(target_cid), auth.user_id)
                    .ok()
                    .flatten()
                    .is_some_and(|m| crate::db::ServerDatabase::is_admin_member_role(&m.role));
            if !target_is_admin {
                return (
                    StatusCode::FORBIDDEN,
                    Json(json!({ "error": "forbidden", "message": "Caller must be admin in the linked discussion group" })),
                ).into_response();
            }
            Some(Some(ChatId(target_cid)))
        } else {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "invalid_linked_chat", "message": "linked_chat_id must be positive or null" })),
            ).into_response();
        }
    } else {
        None
    };

    match state.db.update_chat_extended_info(
        ChatId(chat_id),
        title,
        about,
        photo_file_id,
        is_forum,
        slowmode_seconds,
        linked_chat_id,
        no_forwards,
        default_banned_rights,
    ) {
        Ok(chat) => {
            if chat.is_forum {
                let has_general = state
                    .db
                    .list_forum_topics(ChatId(chat_id))
                    .unwrap_or_default()
                    .iter()
                    .any(|t| t.topic_id.0 == 1);
                if !has_general {
                    let general_topic = crate::db::schema::ForumTopicRecord {
                        chat_id: ChatId(chat_id),
                        topic_id: TopicId(1),
                        title: "General".to_string(),
                        icon_color: 0x6FB9F0,
                        icon_emoji_id: None,
                        creator_id: chat.creator_id,
                        is_pinned: true,
                        is_closed: false,
                        is_hidden: false,
                        last_message_id: None,
                        unread_count: 0,
                        created_at_ms: chrono::Utc::now().timestamp_millis(),
                    };
                    let _ = state.db.create_forum_topic(&general_topic);
                }
            }
            if let Some(sm) = slowmode_seconds {
                crate::messaging::permissions::record_admin_log_event(
                    &state.db,
                    &state.gateway_hub,
                    ChatId(chat_id),
                    auth.user_id,
                    "slowmode_changed",
                    None,
                    None,
                    Some(&json!({ "slowmode_seconds": prev_chat.slowmode_seconds })),
                    Some(&json!({ "slowmode_seconds": sm })),
                );
            }
            if let Some(lc) = linked_chat_id {
                crate::messaging::permissions::record_admin_log_event(
                    &state.db,
                    &state.gateway_hub,
                    ChatId(chat_id),
                    auth.user_id,
                    "linked_chat_changed",
                    None,
                    None,
                    Some(&json!({ "linked_chat_id": prev_chat.linked_chat_id.map(|c| c.0) })),
                    Some(&json!({ "linked_chat_id": lc.map(|c| c.0) })),
                );
            }
            if let Some(nf) = no_forwards {
                let prev_nf =
                    (prev_chat.flags & gpui_telegram_core::types::ChatFlags::BIT_NO_FORWARDS) != 0;
                crate::messaging::permissions::record_admin_log_event(
                    &state.db,
                    &state.gateway_hub,
                    ChatId(chat_id),
                    auth.user_id,
                    "no_forwards_changed",
                    None,
                    None,
                    Some(&json!({ "no_forwards": prev_nf })),
                    Some(&json!({ "no_forwards": nf })),
                );
            }
            if title.is_some() || about.is_some() || photo_file_id.is_some() || is_forum.is_some() {
                crate::messaging::permissions::record_admin_log_event(
                    &state.db,
                    &state.gateway_hub,
                    ChatId(chat_id),
                    auth.user_id,
                    "chat_info_changed",
                    None,
                    None,
                    Some(
                        &json!({ "title": prev_chat.title, "about": prev_chat.about, "is_forum": prev_chat.is_forum }),
                    ),
                    Some(
                        &json!({ "title": chat.title, "about": chat.about, "is_forum": chat.is_forum }),
                    ),
                );
            }
            let member_count = state
                .db
                .get_chat_members(ChatId(chat_id))
                .map(|m| m.len())
                .unwrap_or(1);
            let effective_no_forwards =
                (chat.flags & gpui_telegram_core::types::ChatFlags::BIT_NO_FORWARDS) != 0;
            let eff_dbr = state
                .db
                .get_chat_default_banned_rights(ChatId(chat_id))
                .unwrap_or(0);
            (
                StatusCode::OK,
                Json(json!({
                    "chat_id": chat.chat_id.0,
                    "title": chat.title,
                    "about": chat.about,
                    "chat_type": chat.chat_type,
                    "creator_id": chat.creator_id.0,
                    "is_forum": chat.is_forum,
                    "photo_file_id": chat.photo_file_id,
                    "slowmode_seconds": chat.slowmode_seconds,
                    "linked_chat_id": chat.linked_chat_id.map(|c| c.0),
                    "no_forwards": effective_no_forwards,
                    "has_protected_content": effective_no_forwards,
                    "default_banned_rights": eff_dbr,
                    "members_count": member_count,
                    "is_group": chat.chat_type != 0,
                })),
            )
                .into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "database_error", "message": e.to_string() })),
        )
            .into_response(),
    }
}

async fn chats_members_list(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(chat_id): Path<i64>,
) -> Response {
    if let Err(resp) = crate::routes::check_active_membership(&state, ChatId(chat_id), auth.user_id)
    {
        return resp;
    }
    match state.db.get_chat_member_details(ChatId(chat_id)) {
        Ok(members) => (
            StatusCode::OK,
            Json(json!({
                "chat_id": chat_id,
                "members": members,
            })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "database_error", "message": e.to_string() })),
        )
            .into_response(),
    }
}

async fn chats_members_add(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(chat_id): Path<i64>,
    Json(payload): Json<Value>,
) -> Response {
    let (chat, caller_member, is_creator, is_admin) =
        match check_chat_membership(&state.db, ChatId(chat_id), auth.user_id) {
            Ok(ctx) => ctx,
            Err(resp) => return resp.into_response(),
        };

    if matches!(chat.chat_type, 0 | 4 | 5) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "forbidden", "message": "Cannot add members to direct, bot, or saved chats" })),
        ).into_response();
    }

    let now_ms = chrono::Utc::now().timestamp_millis();

    if chat.chat_type == 3 {
        let can_invite_channel = is_creator
            || (is_admin && (caller_member.admin_rights & ADMIN_RIGHTS_INVITE_USERS) != 0);
        if !can_invite_channel {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "error": "forbidden", "message": "Admin invite_users permission required to add channel subscribers" })),
            ).into_response();
        }
    } else if !is_creator {
        if is_admin {
            if (caller_member.admin_rights & ADMIN_RIGHTS_INVITE_USERS) == 0 {
                return (
                    StatusCode::FORBIDDEN,
                    Json(
                        json!({ "error": "forbidden", "message": "Admin lacks invite permission" }),
                    ),
                )
                    .into_response();
            }
        } else {
            let restrictions = crate::messaging::permissions::effective_member_restrictions(
                &state.db,
                &chat,
                Some(&caller_member),
                false,
                now_ms,
            );
            if (restrictions
                & (crate::messaging::permissions::RESTRICT_ADD_PARTICIPANTS
                    | crate::messaging::permissions::RESTRICT_VIEW_MESSAGES))
                != 0
            {
                return (
                    StatusCode::FORBIDDEN,
                    Json(json!({ "error": "forbidden", "message": "Member is restricted from adding participants" })),
                ).into_response();
            }
        }
    }
    let mut user_ids: Vec<u64> = Vec::new();
    let mut push_uid = |uid: u64| {
        if uid > 0 && !user_ids.contains(&uid) {
            user_ids.push(uid);
        }
    };
    if let Some(arr) = payload.get("user_ids").and_then(|v| v.as_array()) {
        for v in arr {
            if let Some(uid) = v
                .as_u64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
            {
                push_uid(uid);
            }
        }
    } else if let Some(uid) = payload.get("user_id").and_then(|v| {
        v.as_u64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
    }) {
        push_uid(uid);
    }
    for key in ["usernames", "member_usernames"] {
        if let Some(arr) = payload.get(key).and_then(|v| v.as_array()) {
            for v in arr {
                if let Some(un) = v
                    .as_str()
                    .map(|s| s.trim().trim_start_matches('@'))
                    .filter(|s| !s.is_empty())
                {
                    if let Ok(Some(u)) = state.db.get_user_by_username(un) {
                        push_uid(u.user_id.0);
                    } else if let Some(inst) = state.fabushi_bots.get_by_agent_id_or_username(un) {
                        if inst.bot_user_id > 0 {
                            push_uid(inst.bot_user_id as u64);
                        }
                    } else if let Ok(Some(bot)) = state.db.get_bot_by_username(un) {
                        if bot.bot_user_id > 0 {
                            push_uid(bot.bot_user_id as u64);
                        }
                    }
                }
            }
        }
    }

    if user_ids.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid_request", "message": "user_id or user_ids required" })),
        )
            .into_response();
    }

    for &uid in &user_ids {
        if uid == gpui_telegram_agent::fabushi_bot::OFFICIAL_DEFAULT_BOT_USER_ID as u64 {
            let _ = ensure_default_ai_bot(&state.db);
        }
        let target_is_bot = state
            .db
            .get_user(UserId(uid))
            .ok()
            .flatten()
            .is_some_and(|u| u.is_bot);
        if !target_is_bot
            && uid != auth.user_id.0
            && !crate::routes::privacy::evaluate_privacy_rule(
                &state.db,
                UserId(uid),
                auth.user_id,
                crate::routes::privacy::PrivacyCategory::Groups,
            )
        {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({
                    "error": "privacy_restricted",
                    "message": "Target user's privacy settings forbid adding them to groups or channels"
                })),
            ).into_response();
        }
    }

    let can_unban =
        is_creator || (is_admin && (caller_member.admin_rights & ADMIN_RIGHTS_BAN_USERS) != 0);
    let mut users_to_add: Vec<u64> = Vec::with_capacity(user_ids.len());
    for &uid in &user_ids {
        if let Ok(Some(existing)) = state.db.get_chat_member(ChatId(chat_id), UserId(uid)) {
            let role = existing.role.trim().to_ascii_lowercase();
            if matches!(role.as_str(), "banned" | "kicked") {
                if !can_unban {
                    return (
                        StatusCode::FORBIDDEN,
                        Json(json!({
                            "error": "forbidden",
                            "message": "Cannot re-add a banned or kicked user without ban_users permission"
                        })),
                    ).into_response();
                }
                users_to_add.push(uid);
            } else if role == "left" {
                users_to_add.push(uid);
            } else {
                // Never overwrite an existing active owner/creator/admin/member/restricted row!
                continue;
            }
        } else {
            users_to_add.push(uid);
        }
    }

    let mut actually_added: Vec<u64> = Vec::with_capacity(users_to_add.len());
    for &uid in &users_to_add {
        let member = crate::db::schema::ChatMemberRecord {
            chat_id: ChatId(chat_id),
            user_id: UserId(uid),
            role: "member".into(),
            permissions_bitmask: 0xFFFF,
            admin_title: None,
            admin_rights: 0,
            banned_rights: 0,
            until_date_ms: None,
            joined_at_ms: now_ms,
            invited_by: Some(auth.user_id),
            updated_at_ms: now_ms,
        };
        if state.db.add_chat_member(&member).is_ok() {
            actually_added.push(uid);
            state.gateway_hub.subscribe_chat(chat_id, UserId(uid));
            crate::messaging::permissions::record_admin_log_event(
                &state.db,
                &state.gateway_hub,
                ChatId(chat_id),
                auth.user_id,
                "member_joined",
                Some(UserId(uid)),
                None,
                None,
                Some(&json!({ "invited_by": auth.user_id.0 })),
            );
            crate::routes::telegram_bot_api::record_chat_member_change_for_bots(
                &state,
                ChatId(chat_id),
                auth.user_id,
                UserId(uid),
                "left",
                "member",
            );
            if let Ok(pts_update) = state.pts_engine.append_update(
                ChatId(chat_id),
                gpui_telegram_proto::sync::UpdateEvent::ChatAction(
                    gpui_telegram_proto::sync::ChatActionEvent::UserJoined {
                        user_id: UserId(uid),
                    },
                ),
            ) {
                state.gateway_hub.broadcast_to_chat_and_members(
                    ChatId(chat_id),
                    Some(UserId(uid)),
                    gpui_telegram_proto::ws::WsServerFrame::PtsPush(pts_update),
                );
            }
        }
    }

    (
        StatusCode::OK,
        Json(json!({ "success": true, "added": actually_added })),
    )
        .into_response()
}

async fn chats_members_update(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path((chat_id, user_id)): Path<(i64, u64)>,
    Json(payload): Json<Value>,
) -> Response {
    let (chat, caller_member, is_creator, is_admin) =
        match check_chat_membership(&state.db, ChatId(chat_id), auth.user_id) {
            Ok(ctx) => ctx,
            Err(resp) => return resp.into_response(),
        };

    if !is_admin {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "forbidden", "message": "Only administrators can modify member roles" })),
        ).into_response();
    }

    let target_member = match state.db.get_chat_member(ChatId(chat_id), UserId(user_id)) {
        Ok(Some(m)) => m,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": "not_found", "message": "Target user is not a member of this chat" })),
            ).into_response();
        }
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "database_error", "message": e.to_string() })),
            )
                .into_response();
        }
    };

    let target_is_creator = chat.creator_id == UserId(user_id)
        || target_member.role.eq_ignore_ascii_case("creator")
        || target_member.role.eq_ignore_ascii_case("owner");

    if target_is_creator && !is_creator {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "forbidden", "message": "Cannot modify creator role or permissions" })),
        ).into_response();
    }

    let target_is_admin = target_member.role.eq_ignore_ascii_case("admin")
        || target_member.role.eq_ignore_ascii_case("administrator");

    if target_is_admin && !is_creator && auth.user_id.0 != user_id {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "forbidden", "message": "Only creator can modify administrator privileges" })),
        ).into_response();
    }

    let now_ms = chrono::Utc::now().timestamp_millis();
    let parsed_banned_opt = payload
        .get("banned_rights")
        .or_else(|| payload.get("permissions"))
        .and_then(crate::messaging::permissions::parse_banned_rights);
    let role: &'static str = match payload.get("role") {
        None | Some(Value::Null) => {
            if let Some(mask) = parsed_banned_opt {
                if (mask & crate::messaging::permissions::RESTRICT_VIEW_MESSAGES) != 0 {
                    "banned"
                } else if mask != 0 {
                    "restricted"
                } else if target_member.role.eq_ignore_ascii_case("restricted")
                    || target_member.role.eq_ignore_ascii_case("banned")
                {
                    "member"
                } else {
                    crate::db::ServerDatabase::normalize_member_role(&target_member.role)
                        .unwrap_or("member")
                }
            } else {
                crate::db::ServerDatabase::normalize_member_role(&target_member.role)
                    .unwrap_or("member")
            }
        }
        Some(v) => {
            let Some(raw) = v.as_str() else {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "invalid_role", "message": "role must be a valid member role string" })),
                ).into_response();
            };
            let Some(norm) = crate::db::ServerDatabase::normalize_member_role(raw) else {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "invalid_role", "message": format!("Unsupported member role '{raw}'") })),
                ).into_response();
            };
            norm
        }
    };
    let is_promoting_to_creator = matches!(role, "creator" | "owner");
    let is_promoting_to_admin = matches!(role, "admin" | "administrator");

    if !is_creator
        && (matches!(role, "kicked" | "banned" | "restricted") || parsed_banned_opt.is_some())
        && (caller_member.admin_rights & ADMIN_RIGHTS_BAN_USERS) == 0
    {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "forbidden", "message": "Admin lacks ban_users permission" })),
        )
            .into_response();
    }

    if is_promoting_to_creator && !is_creator {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "forbidden", "message": "Only creator can transfer ownership or promote to creator" })),
        ).into_response();
    }

    if is_promoting_to_admin && !is_creator {
        if (caller_member.admin_rights & ADMIN_RIGHTS_ADD_ADMINS) == 0 {
            return (
                StatusCode::FORBIDDEN,
                Json(
                    json!({ "error": "forbidden", "message": "Admin lacks add_admins permission" }),
                ),
            )
                .into_response();
        }
    }

    let admin_rights = if !is_promoting_to_creator && !is_promoting_to_admin {
        0
    } else {
        payload
            .get("admin_rights")
            .and_then(crate::messaging::permissions::parse_admin_rights)
            .unwrap_or(if is_promoting_to_admin {
                if target_member.admin_rights != 0 {
                    target_member.admin_rights
                } else {
                    0x1F
                }
            } else {
                ADMIN_RIGHTS_ALL_20
            })
    };

    if !is_creator && (admin_rights & !caller_member.admin_rights) != 0 {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "forbidden", "message": "Cannot grant administrative rights you do not possess" })),
        ).into_response();
    }

    let raw_custom_title = payload
        .get("custom_title")
        .or_else(|| payload.get("admin_title"))
        .and_then(|v| v.as_str());
    if let Some(ct) = raw_custom_title {
        if ct.trim().chars().count() > 16 {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "invalid_custom_title", "message": "Admin custom_title must be <= 16 characters" })),
            ).into_response();
        }
    }
    let admin_title = raw_custom_title
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| target_member.admin_title.clone());

    let banned_rights = parsed_banned_opt.unwrap_or(
        if matches!(
            role,
            "member" | "admin" | "administrator" | "owner" | "creator"
        ) {
            0
        } else {
            target_member.banned_rights
        },
    );
    let until_date_ms =
        if payload.get("until_date_ms").is_some() || payload.get("until_date").is_some() {
            payload
                .get("until_date_ms")
                .and_then(|v| v.as_i64())
                .or_else(|| {
                    payload
                        .get("until_date")
                        .and_then(|v| v.as_i64())
                        .map(|s| if s > 10_000_000_000 { s } else { s * 1000 })
                })
                .filter(|&u| u > 0)
        } else if banned_rights == 0 {
            None
        } else {
            target_member.until_date_ms
        };

    let permissions_bitmask = payload
        .get("permissions_bitmask")
        .and_then(|v| v.as_u64())
        .map(|v| v as u32)
        .unwrap_or(target_member.permissions_bitmask);

    let before_snap = json!({
        "role": target_member.role,
        "admin_rights": target_member.admin_rights,
        "banned_rights": target_member.banned_rights,
        "admin_title": target_member.admin_title,
        "until_date_ms": target_member.until_date_ms,
    });

    let member = crate::db::schema::ChatMemberRecord {
        chat_id: ChatId(chat_id),
        user_id: UserId(user_id),
        role: role.to_string(),
        permissions_bitmask,
        admin_title: admin_title.clone(),
        admin_rights,
        banned_rights,
        until_date_ms,
        joined_at_ms: target_member.joined_at_ms,
        invited_by: target_member.invited_by,
        updated_at_ms: now_ms,
    };

    let promoting_lead = member
        .admin_title
        .as_deref()
        .is_some_and(|t| t.trim().eq_ignore_ascii_case("lead"));
    if is_creator && promoting_lead {
        if let Ok(existing_members) = state.db.get_chat_members(ChatId(chat_id)) {
            for other_uid in existing_members {
                if other_uid == UserId(user_id) {
                    continue;
                }
                if let Ok(Some(mut other)) = state.db.get_chat_member(ChatId(chat_id), other_uid) {
                    if other
                        .admin_title
                        .as_deref()
                        .is_some_and(|t| t.trim().eq_ignore_ascii_case("lead"))
                    {
                        other.admin_title = None;
                        if other.role.eq_ignore_ascii_case("admin") {
                            other.role = "member".to_string();
                            other.admin_rights = 0;
                        }
                        other.updated_at_ms = now_ms;
                        let _ = state.db.add_chat_member(&other);
                    }
                }
            }
        }
    }

    match state.db.add_chat_member(&member) {
        Ok(_) => {
            if crate::db::ServerDatabase::is_inactive_member_role(role) {
                state.gateway_hub.unsubscribe_chat(chat_id, UserId(user_id));
            }
            let log_action = if is_promoting_to_admin || is_promoting_to_creator {
                "member_promoted"
            } else if matches!(role, "kicked" | "banned") {
                "member_banned"
            } else if role == "restricted" {
                "member_restricted"
            } else {
                "member_updated"
            };
            crate::messaging::permissions::record_admin_log_event(
                &state.db,
                &state.gateway_hub,
                ChatId(chat_id),
                auth.user_id,
                log_action,
                Some(UserId(user_id)),
                None,
                Some(&before_snap),
                Some(&json!({
                    "role": role,
                    "admin_rights": admin_rights,
                    "banned_rights": banned_rights,
                    "admin_title": admin_title,
                    "until_date_ms": until_date_ms,
                })),
            );
            crate::routes::telegram_bot_api::record_chat_member_change_for_bots(
                &state,
                ChatId(chat_id),
                auth.user_id,
                UserId(user_id),
                &target_member.role,
                role,
            );
            (
                StatusCode::OK,
                Json(json!({
                    "success": true,
                    "role": role,
                    "admin_rights": admin_rights,
                    "admin_rights_detail": crate::messaging::permissions::admin_rights_to_json(admin_rights),
                    "banned_rights": banned_rights,
                    "custom_title": admin_title,
                    "admin_title": admin_title,
                    "until_date_ms": until_date_ms,
                })),
            ).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "database_error", "message": e.to_string() })),
        )
            .into_response(),
    }
}

async fn chats_members_delete(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path((chat_id, user_id)): Path<(i64, u64)>,
) -> Response {
    let (chat, caller_member, is_creator, is_admin) =
        match check_chat_membership(&state.db, ChatId(chat_id), auth.user_id) {
            Ok(ctx) => ctx,
            Err(resp) => return resp.into_response(),
        };

    let target_member = match state.db.get_chat_member(ChatId(chat_id), UserId(user_id)) {
        Ok(Some(m)) => m,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": "not_found", "message": "Target user is not a member of this chat" })),
            ).into_response();
        }
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "database_error", "message": e.to_string() })),
            )
                .into_response();
        }
    };

    let is_self = auth.user_id.0 == user_id;
    let target_is_creator = chat.creator_id == UserId(user_id)
        || target_member.role.eq_ignore_ascii_case("creator")
        || target_member.role.eq_ignore_ascii_case("owner");

    if !is_self {
        if target_is_creator {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "error": "forbidden", "message": "Cannot kick the chat creator" })),
            )
                .into_response();
        }

        if !is_admin {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "error": "forbidden", "message": "Only administrators can remove members" })),
            ).into_response();
        }

        if !is_creator {
            if (caller_member.admin_rights & ADMIN_RIGHTS_BAN_USERS) == 0 {
                return (
                    StatusCode::FORBIDDEN,
                    Json(json!({ "error": "forbidden", "message": "Admin lacks ban_users permission" })),
                ).into_response();
            }

            let target_is_admin = target_member.role.eq_ignore_ascii_case("admin")
                || target_member.role.eq_ignore_ascii_case("administrator");
            if target_is_admin {
                return (
                    StatusCode::FORBIDDEN,
                    Json(json!({ "error": "forbidden", "message": "Only creator can remove an administrator" })),
                ).into_response();
            }
        }
    }

    match state
        .db
        .remove_chat_member(ChatId(chat_id), UserId(user_id))
    {
        Ok(_) => {
            state.gateway_hub.unsubscribe_chat(chat_id, UserId(user_id));
            crate::messaging::permissions::record_admin_log_event(
                &state.db,
                &state.gateway_hub,
                ChatId(chat_id),
                auth.user_id,
                if is_self {
                    "member_left"
                } else {
                    "member_kicked"
                },
                Some(UserId(user_id)),
                None,
                None,
                None,
            );
            crate::routes::telegram_bot_api::record_chat_member_change_for_bots(
                &state,
                ChatId(chat_id),
                auth.user_id,
                UserId(user_id),
                &target_member.role,
                if is_self { "left" } else { "kicked" },
            );
            (StatusCode::OK, Json(json!({ "success": true }))).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "database_error", "message": e.to_string() })),
        )
            .into_response(),
    }
}

async fn chats_topics(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(chat_id): Path<i64>,
) -> Response {
    let (chat, _, _) =
        match crate::routes::check_active_membership(&state, ChatId(chat_id), auth.user_id) {
            Ok(c) => c,
            Err(resp) => return resp,
        };
    if chat.is_forum {
        let existing = state
            .db
            .list_forum_topics(ChatId(chat_id))
            .unwrap_or_default();
        if !existing.iter().any(|t| t.topic_id.0 == 1) {
            let general_topic = crate::db::schema::ForumTopicRecord {
                chat_id: ChatId(chat_id),
                topic_id: TopicId(1),
                title: "General".to_string(),
                icon_color: 0x6FB9F0,
                icon_emoji_id: None,
                creator_id: chat.creator_id,
                is_pinned: true,
                is_closed: false,
                is_hidden: false,
                last_message_id: None,
                unread_count: 0,
                created_at_ms: chat.created_at_ms,
            };
            let _ = state.db.create_forum_topic(&general_topic);
        }
    }
    match state.db.list_forum_topics(ChatId(chat_id)) {
        Ok(topics) => {
            let topic_items: Vec<Value> = topics
                .into_iter()
                .map(|t| {
                    json!({
                        "topic_id": t.topic_id.0,
                        "title": t.title,
                        "icon_color": t.icon_color,
                        "icon_emoji_id": t.icon_emoji_id,
                        "creator_id": t.creator_id.0,
                        "is_pinned": t.is_pinned,
                        "is_closed": t.is_closed,
                        "is_hidden": t.is_hidden,
                        "unread_count": t.unread_count,
                    })
                })
                .collect();
            (
                StatusCode::OK,
                Json(json!({
                    "chat_id": chat_id,
                    "topics": topic_items,
                })),
            )
                .into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "database_error", "message": e.to_string() })),
        )
            .into_response(),
    }
}

async fn chats_topics_create(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(chat_id): Path<i64>,
    Json(payload): Json<Value>,
) -> Response {
    let (chat, caller_member, is_creator, is_admin) =
        match check_chat_membership(&state.db, ChatId(chat_id), auth.user_id) {
            Ok(ctx) => ctx,
            Err(resp) => return resp.into_response(),
        };

    if !is_creator
        && (!is_admin
            || (caller_member.admin_rights
                & crate::messaging::permissions::ADMIN_RIGHTS_MANAGE_TOPICS)
                == 0)
    {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "forbidden", "message": "Admin manage_topics permission required to create forum topics" })),
        ).into_response();
    }

    let title = match payload.get("title").and_then(|v| v.as_str()) {
        Some(t) if !t.trim().is_empty() => t.trim(),
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "invalid_title", "message": "title required" })),
            )
                .into_response();
        }
    };
    let icon_color = payload
        .get("icon_color")
        .and_then(|v| v.as_u64())
        .unwrap_or(0) as u32;
    let icon_emoji_id = payload.get("icon_emoji_id").and_then(|v| v.as_u64());

    let existing = state
        .db
        .list_forum_topics(ChatId(chat_id))
        .unwrap_or_default();
    if chat.is_forum && !existing.iter().any(|t| t.topic_id.0 == 1) {
        let general_topic = crate::db::schema::ForumTopicRecord {
            chat_id: ChatId(chat_id),
            topic_id: TopicId(1),
            title: "General".to_string(),
            icon_color: 0x6FB9F0,
            icon_emoji_id: None,
            creator_id: chat.creator_id,
            is_pinned: true,
            is_closed: false,
            is_hidden: false,
            last_message_id: None,
            unread_count: 0,
            created_at_ms: chat.created_at_ms,
        };
        let _ = state.db.create_forum_topic(&general_topic);
    }
    let max_id = existing
        .iter()
        .map(|t| t.topic_id.0)
        .max()
        .unwrap_or(1)
        .max(1);
    let topic_id = TopicId(max_id + 1);

    let topic = crate::db::schema::ForumTopicRecord {
        chat_id: ChatId(chat_id),
        topic_id,
        title: title.to_string(),
        icon_color,
        icon_emoji_id,
        creator_id: auth.user_id,
        is_pinned: false,
        is_closed: false,
        is_hidden: false,
        last_message_id: None,
        unread_count: 0,
        created_at_ms: chrono::Utc::now().timestamp_millis(),
    };

    match state.db.create_forum_topic(&topic) {
        Ok(_) => {
            let dto = gpui_telegram_proto::contracts::ForumTopicDto {
                chat_id,
                topic_id: topic_id.0,
                title: topic.title.clone(),
                icon_color: topic.icon_color,
                icon_emoji_id: topic.icon_emoji_id.map(|v| v as i64),
                creator_id: topic.creator_id.0,
                is_pinned: topic.is_pinned,
                is_closed: topic.is_closed,
                is_hidden: topic.is_hidden,
                last_message_id: None,
                unread_count: 0,
                created_at_ms: topic.created_at_ms,
            };
            crate::routes::broadcast_chat_event(
                &state,
                ChatId(chat_id),
                gpui_telegram_proto::sync::UpdateEvent::ForumTopicChanged {
                    chat_id: ChatId(chat_id),
                    topic: dto,
                },
            );
            (
                StatusCode::CREATED,
                Json(json!({
                    "chat_id": chat_id,
                    "topic_id": topic_id.0,
                    "title": topic.title,
                    "icon_color": topic.icon_color,
                    "icon_emoji_id": topic.icon_emoji_id,
                    "creator_id": topic.creator_id.0,
                    "is_pinned": topic.is_pinned,
                    "is_closed": topic.is_closed,
                })),
            )
                .into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "database_error", "message": e.to_string() })),
        )
            .into_response(),
    }
}

async fn chats_topics_update(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path((chat_id, topic_id)): Path<(i64, i64)>,
    Json(payload): Json<Value>,
) -> Response {
    let (_chat, caller_member, is_creator, is_admin) =
        match check_chat_membership(&state.db, ChatId(chat_id), auth.user_id) {
            Ok(ctx) => ctx,
            Err(resp) => return resp.into_response(),
        };

    if !is_creator
        && (!is_admin
            || (caller_member.admin_rights
                & crate::messaging::permissions::ADMIN_RIGHTS_MANAGE_TOPICS)
                == 0)
    {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "forbidden", "message": "Admin manage_topics permission required to update forum topics" })),
        ).into_response();
    }

    let title = payload.get("title").and_then(|v| v.as_str());
    let icon_color = payload
        .get("icon_color")
        .and_then(|v| v.as_u64())
        .map(|v| v as u32);
    let icon_emoji_id = payload.get("icon_emoji_id").and_then(|v| v.as_u64());
    let is_pinned = payload.get("is_pinned").and_then(|v| v.as_bool());
    let is_closed = payload.get("is_closed").and_then(|v| v.as_bool());
    let is_hidden = payload.get("is_hidden").and_then(|v| v.as_bool());

    match state.db.update_forum_topic(
        ChatId(chat_id),
        TopicId(topic_id),
        title,
        icon_color,
        icon_emoji_id,
        is_pinned,
        is_closed,
        is_hidden,
    ) {
        Ok(t) => {
            let dto = gpui_telegram_proto::contracts::ForumTopicDto {
                chat_id,
                topic_id: t.topic_id.0,
                title: t.title.clone(),
                icon_color: t.icon_color,
                icon_emoji_id: t.icon_emoji_id.map(|v| v as i64),
                creator_id: t.creator_id.0,
                is_pinned: t.is_pinned,
                is_closed: t.is_closed,
                is_hidden: t.is_hidden,
                last_message_id: t.last_message_id.map(|m| m.0),
                unread_count: t.unread_count,
                created_at_ms: t.created_at_ms,
            };
            crate::routes::broadcast_chat_event(
                &state,
                ChatId(chat_id),
                gpui_telegram_proto::sync::UpdateEvent::ForumTopicChanged {
                    chat_id: ChatId(chat_id),
                    topic: dto,
                },
            );
            (
                StatusCode::OK,
                Json(json!({
                    "chat_id": chat_id,
                    "topic_id": topic_id,
                    "title": t.title,
                    "is_pinned": t.is_pinned,
                    "is_closed": t.is_closed,
                    "is_hidden": t.is_hidden,
                })),
            )
                .into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "database_error", "message": e.to_string() })),
        )
            .into_response(),
    }
}

async fn chats_topics_delete(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path((chat_id, topic_id)): Path<(i64, i64)>,
) -> Response {
    let (_chat, caller_member, is_creator, is_admin) =
        match check_chat_membership(&state.db, ChatId(chat_id), auth.user_id) {
            Ok(ctx) => ctx,
            Err(resp) => return resp.into_response(),
        };

    if !is_creator
        && (!is_admin
            || (caller_member.admin_rights
                & crate::messaging::permissions::ADMIN_RIGHTS_MANAGE_TOPICS)
                == 0)
    {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "forbidden", "message": "Admin manage_topics permission required to delete forum topics" })),
        ).into_response();
    }

    if topic_id == 1 {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "cannot_delete_general_topic", "message": "General forum topic (topic_id=1) cannot be deleted" })),
        ).into_response();
    }

    match state
        .db
        .delete_forum_topic(ChatId(chat_id), TopicId(topic_id))
    {
        Ok(_) => (StatusCode::OK, Json(json!({ "success": true }))).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "database_error", "message": e.to_string() })),
        )
            .into_response(),
    }
}

fn alipay_env_non_empty(var: &str) -> Option<String> {
    std::env::var(var)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

pub(crate) use fabushi_subscription::payments::alipay::{
    alipay_canonical_sign_content, alipay_sign_rsa2, alipay_verify_rsa2, parse_alipay_amount_cents,
    parse_alipay_public_key_pkcs1,
};

async fn alipay_create_order(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<Value>,
) -> Response {
    let private_key = match alipay_env_non_empty("ALIPAY_PRIVATE_KEY") {
        Some(k) => k,
        None => {
            return crate::routes::err_resp(
                StatusCode::SERVICE_UNAVAILABLE,
                "alipay_not_configured",
                "Alipay payment signing key (ALIPAY_PRIVATE_KEY) is not configured",
            );
        }
    };

    let user_id = auth.user_id;
    let username = state
        .db
        .get_user(user_id)
        .ok()
        .flatten()
        .and_then(|u| u.username)
        .unwrap_or_else(|| format!("user_{}", user_id.raw()));

    let plan = payload
        .get("plan")
        .and_then(|v| v.as_str())
        .unwrap_or("monthly");
    let platform = payload
        .get("platform")
        .and_then(|v| v.as_str())
        .unwrap_or("app");

    let amount = match plan {
        "yearly" => "252.00",
        "quarterly" => "63.00",
        _ => "21.00",
    };

    let now_ms = chrono::Utc::now().timestamp_millis();
    let prefix = if platform == "web" { "WEB" } else { "MEMBER" };
    let uuid_frag = &Uuid::new_v4().simple().to_string()[..8];
    let order_id = format!("{}_{}_{}_{}", prefix, user_id.raw(), now_ms, uuid_frag);

    let app_id =
        alipay_env_non_empty("ALIPAY_APP_ID").unwrap_or_else(|| "fabushi_membership".to_string());
    let method = if platform == "web" {
        "alipay.trade.page.pay"
    } else {
        "alipay.trade.app.pay"
    };
    let product_code = if platform == "web" {
        "FAST_INSTANT_TRADE_PAY"
    } else {
        "QUICK_MSECURITY_PAY"
    };
    let biz_content = json!({
        "out_trade_no": order_id,
        "total_amount": amount,
        "subject": format!("Membership ({plan})"),
        "product_code": product_code,
    })
    .to_string();
    let notify_url = format!(
        "{}/api/alipay/notify",
        state.config.normalized_public_base_url()
    );
    let timestamp = chrono::Utc::now().format("%Y-%m-%d %H:%M:%S").to_string();

    let mut sign_params = std::collections::BTreeMap::new();
    sign_params.insert("app_id".to_string(), app_id);
    sign_params.insert("biz_content".to_string(), biz_content);
    sign_params.insert("charset".to_string(), "utf-8".to_string());
    sign_params.insert("format".to_string(), "JSON".to_string());
    sign_params.insert("method".to_string(), method.to_string());
    sign_params.insert("notify_url".to_string(), notify_url);
    sign_params.insert("out_trade_no".to_string(), order_id.clone());
    sign_params.insert("plan".to_string(), plan.to_string());
    sign_params.insert("timestamp".to_string(), timestamp);
    sign_params.insert("total_amount".to_string(), amount.to_string());
    sign_params.insert("version".to_string(), "1.0".to_string());

    let canonical = alipay_canonical_sign_content(&sign_params);
    let signature = match alipay_sign_rsa2(&canonical, &private_key) {
        Ok(sig) => sig,
        Err(err) => {
            tracing::error!(error = %err, "Failed to sign Alipay order with ALIPAY_PRIVATE_KEY");
            return crate::routes::err_resp(
                StatusCode::SERVICE_UNAVAILABLE,
                "alipay_not_configured",
                "Alipay payment signing key (ALIPAY_PRIVATE_KEY) is malformed",
            );
        }
    };

    let order = crate::db::schema::OrderRecord {
        order_id: order_id.clone(),
        user_id,
        username,
        plan: plan.to_string(),
        amount: amount.to_string(),
        original_amount: Some(amount.to_string()),
        is_admin_order: false,
        status: "PENDING".to_string(),
        platform: platform.to_string(),
        created_at_ms: now_ms,
        updated_at_ms: now_ms,
    };

    if let Err(e) = state.db.create_order(&order) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "database_error", "message": e.to_string() })),
        )
            .into_response();
    }

    let mut encoded = url::form_urlencoded::Serializer::new(String::new());
    for (k, v) in &sign_params {
        encoded.append_pair(k, v);
    }
    encoded.append_pair("sign_type", "RSA2");
    encoded.append_pair("sign", &signature);
    let order_string = encoded.finish();

    if platform == "web" {
        let payment_url = format!("https://openapi.alipay.com/gateway.do?{order_string}");
        (
            StatusCode::OK,
            Json(json!({
                "success": true,
                "orderId": order_id,
                "order_id": order_id,
                "amount": amount,
                "plan": plan,
                "productType": "membership",
                "paymentUrl": payment_url,
                "payment_url": payment_url,
                "sign": signature,
            })),
        )
            .into_response()
    } else {
        (
            StatusCode::OK,
            Json(json!({
                "success": true,
                "orderId": order_id,
                "order_id": order_id,
                "amount": amount,
                "plan": plan,
                "productType": "membership",
                "orderString": order_string,
                "order_string": order_string,
                "sign": signature,
            })),
        )
            .into_response()
    }
}

async fn alipay_query_order(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let order_id = match params.get("orderId").or_else(|| params.get("order_id")) {
        Some(id) if !id.is_empty() => id,
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "invalid_request", "message": "orderId required" })),
            )
                .into_response();
        }
    };

    match state.db.get_order(order_id) {
        Ok(Some(order)) => {
            if order.user_id != auth.user_id
                && !crate::routes::hermes::caller_is_admin(&state, auth.user_id)
            {
                return crate::routes::err_resp(
                    StatusCode::FORBIDDEN,
                    "forbidden",
                    "Cannot query another user's order",
                );
            }
            (
                StatusCode::OK,
                Json(json!({
                    "success": true,
                    "orderId": order.order_id,
                    "order_id": order.order_id,
                    "plan": order.plan,
                    "amount": order.amount,
                    "status": order.status,
                    "createdAt": order.created_at_ms.to_string(),
                    "created_at": order.created_at_ms.to_string(),
                })),
            )
                .into_response()
        }
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "not_found", "message": "Order not found" })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "database_error", "message": e.to_string() })),
        )
            .into_response(),
    }
}

async fn alipay_notify(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let public_key = match alipay_env_non_empty("ALIPAY_PUBLIC_KEY") {
        Some(k) => k,
        None => {
            return crate::routes::err_resp(
                StatusCode::SERVICE_UNAVAILABLE,
                "alipay_not_configured",
                "Alipay verification key (ALIPAY_PUBLIC_KEY) is not configured",
            );
        }
    };
    if let Err(err) = parse_alipay_public_key_pkcs1(&public_key) {
        tracing::error!(error = %err, "ALIPAY_PUBLIC_KEY is malformed");
        return crate::routes::err_resp(
            StatusCode::SERVICE_UNAVAILABLE,
            "alipay_not_configured",
            "Alipay verification key (ALIPAY_PUBLIC_KEY) is malformed",
        );
    }

    let mut params: std::collections::BTreeMap<String, String> = std::collections::BTreeMap::new();
    let body_str = String::from_utf8_lossy(&body);
    let is_json = headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_ascii_lowercase().contains("json"))
        .unwrap_or(false)
        || body_str.trim_start().starts_with('{');

    if is_json {
        let map = match serde_json::from_slice::<std::collections::BTreeMap<String, Value>>(&body) {
            Ok(m) => m,
            Err(_) => {
                return crate::routes::err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_payload",
                    "Invalid JSON notification payload",
                );
            }
        };
        for (k, v) in map {
            if v.is_null() {
                continue;
            }
            let s = v
                .as_str()
                .map(|s| s.to_string())
                .unwrap_or_else(|| v.to_string());
            params.insert(k, s);
        }
    } else {
        for (k, v) in url::form_urlencoded::parse(&body) {
            params.insert(k.into_owned(), v.into_owned());
        }
    }

    if let Some(sign_type) = params
        .get("sign_type")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        if !sign_type.eq_ignore_ascii_case("RSA2") {
            return crate::routes::err_resp(
                StatusCode::BAD_REQUEST,
                "unsupported_sign_type",
                "Only RSA2 sign_type is supported",
            );
        }
    }

    let sign = match params
        .get("sign")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        Some(s) => s.to_string(),
        None => {
            return crate::routes::err_resp(
                StatusCode::UNAUTHORIZED,
                "missing_signature",
                "Missing Alipay RSA2 signature",
            );
        }
    };

    let canonical = alipay_canonical_sign_content(&params);
    if canonical.is_empty() || alipay_verify_rsa2(&canonical, &sign, &public_key).is_err() {
        return crate::routes::err_resp(
            StatusCode::UNAUTHORIZED,
            "invalid_signature",
            "invalid signature",
        );
    }

    let order_id = match params
        .get("out_trade_no")
        .or_else(|| params.get("orderId"))
        .or_else(|| params.get("order_id"))
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        Some(id) => id,
        None => {
            return crate::routes::err_resp(
                StatusCode::BAD_REQUEST,
                "missing_out_trade_no",
                "missing out_trade_no",
            );
        }
    };

    let order = match state.db.get_order(order_id) {
        Ok(Some(o)) => o,
        Ok(None) => {
            return crate::routes::err_resp(
                StatusCode::NOT_FOUND,
                "order_not_found",
                "order not found",
            );
        }
        Err(e) => {
            return crate::routes::err_resp(
                StatusCode::INTERNAL_SERVER_ERROR,
                "database_error",
                &e.to_string(),
            );
        }
    };

    let total_amount = match params
        .get("total_amount")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        Some(a) => a,
        None => {
            return crate::routes::err_resp(
                StatusCode::BAD_REQUEST,
                "missing_amount",
                "total_amount required",
            );
        }
    };
    let expected_cents = parse_alipay_amount_cents(&order.amount);
    let actual_cents = parse_alipay_amount_cents(total_amount);
    if expected_cents.is_none() || actual_cents != expected_cents {
        return crate::routes::err_resp(
            StatusCode::BAD_REQUEST,
            "amount_mismatch",
            "amount mismatch",
        );
    }

    let trade_status = match params
        .get("trade_status")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        Some(ts) => ts,
        None => {
            return crate::routes::err_resp(
                StatusCode::BAD_REQUEST,
                "missing_trade_status",
                "Missing required trade_status",
            );
        }
    };
    match trade_status {
        "TRADE_SUCCESS" | "TRADE_FINISHED" => {}
        "WAIT_BUYER_PAY" | "TRADE_CLOSED" => {
            return (StatusCode::OK, "success").into_response();
        }
        _ => {
            return crate::routes::err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_trade_status",
                "Unsupported trade_status",
            );
        }
    }

    let trade_no = params.get("trade_no").map(|s| s.as_str());
    match state.db.fulfill_order_membership(order_id, trade_no) {
        Ok(_) => (StatusCode::OK, "success").into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn admin_use_redeem_code(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<Value>,
) -> Response {
    let code = match payload.get("code").and_then(|v| v.as_str()) {
        Some(c) if !c.trim().is_empty() => c.trim(),
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "success": false, "error": "兑换码无效", "message": "兑换码无效" })),
            )
                .into_response();
        }
    };

    let username = state
        .db
        .get_user(auth.user_id)
        .ok()
        .flatten()
        .and_then(|u| u.username)
        .unwrap_or_else(|| format!("user_{}", auth.user_id.raw()));

    match state
        .db
        .billing_redeem_code_atomic(auth.user_id, &username, code)
    {
        Ok(result) => {
            let expires_at_ms = result.expires_at_ms.unwrap_or(0);
            let expires_at_iso = result
                .expires_at_ms
                .and_then(chrono::DateTime::from_timestamp_millis)
                .map(|dt| dt.to_rfc3339())
                .unwrap_or_default();
            let plan_str = result
                .granted_plan
                .map(|p| p.as_str().to_string())
                .unwrap_or_else(|| {
                    if result.granted_credit_micros > 0 {
                        "credits".to_string()
                    } else {
                        "go".to_string()
                    }
                });
            let message = if result.granted_credit_micros > 0 {
                format!(
                    "兑换成功！获得 ${:.2} 额度",
                    result.granted_credit_micros as f64 / 1_000_000.0
                )
            } else {
                format!("兑换成功！获得{}天会员", result.granted_days)
            };
            let is_active = result.granted_plan.is_some();
            (
                StatusCode::OK,
                Json(json!({
                    "ok": result.ok,
                    "success": true,
                    "code": result.code,
                    "message": message,
                    "plan": plan_str,
                    "granted_plan": result.granted_plan,
                    "duration_days": result.granted_days,
                    "granted_days": result.granted_days,
                    "granted_credit_micros": result.granted_credit_micros,
                    "new_credit_balance_micros": result.new_credit_balance_micros,
                    "expires_at": expires_at_ms,
                    "expires_at_ms": expires_at_ms,
                    "expiresAt": expires_at_iso,
                    "daysAdded": result.granted_days,
                    "days_added": result.granted_days,
                    "membership": {
                        "isActive": is_active,
                        "is_active": is_active,
                        "type": plan_str,
                        "expiresAt": expires_at_iso,
                        "expires_at": expires_at_iso,
                    }
                })),
            )
                .into_response()
        }
        Err(e) => {
            let err_msg = e.to_string();
            let is_not_found_or_used =
                matches!(e, gpui_telegram_core::error::TelegramError::NotFound(_))
                    || err_msg.contains("兑换码不存在或已使用")
                    || err_msg.contains("does not exist")
                    || err_msg.contains("already been claimed")
                    || err_msg.contains("already been used");
            if is_not_found_or_used {
                (
                    StatusCode::CONFLICT,
                    Json(json!({ "success": false, "error": "兑换码不存在或已使用", "message": "兑换码不存在或已使用" })),
                )
                    .into_response()
            } else if err_msg.contains("Invalid redeem code format")
                || err_msg.contains("兑换码格式无效")
                || err_msg.contains("兑换码无效")
            {
                (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "success": false, "error": "兑换码格式无效", "message": "兑换码格式无效" })),
                )
                    .into_response()
            } else {
                (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "success": false, "error": err_msg, "message": err_msg })),
                )
                    .into_response()
            }
        }
    }
}

async fn admin_create_redeem_code(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<Value>,
) -> Response {
    if !crate::routes::hermes::caller_is_admin(&state, auth.user_id) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "success": false,
                "error": "forbidden",
                "message": "Server administrator privileges required to create redeem codes"
            })),
        )
            .into_response();
    }
    let code_type = payload
        .get("plan")
        .or_else(|| payload.get("type"))
        .and_then(|v| v.as_str())
        .unwrap_or("monthly");
    let days: u32 = payload
        .get("duration_days")
        .or_else(|| payload.get("days"))
        .and_then(|v| v.as_u64())
        .map(|d| d as u32)
        .unwrap_or_else(|| match code_type {
            "trial_7" | "7d" => 7,
            "quarterly" | "90d" => 90,
            "yearly" | "365d" => 365,
            _ => 30,
        });

    if let Some(c) = payload.get("code").and_then(|v| v.as_str()) {
        let code = c.trim().to_uppercase();
        match state.db.create_redeem_code(&code, days, code_type) {
            Ok(_) => {
                return (
                    StatusCode::OK,
                    Json(json!({
                        "success": true,
                        "code": code,
                        "codes": [code],
                        "days": days,
                        "duration_days": days,
                        "type": code_type,
                    })),
                )
                    .into_response();
            }
            Err(e) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "success": false, "error": e.to_string() })),
                )
                    .into_response();
            }
        }
    }

    let quantity = payload
        .get("quantity")
        .and_then(|v| v.as_u64())
        .unwrap_or(1)
        .clamp(1, 100);
    let mut generated_codes = Vec::new();

    for _ in 0..quantity {
        let code = format!(
            "RED_{}{}",
            &Uuid::new_v4().simple().to_string()[..8].to_uppercase(),
            &Uuid::new_v4().simple().to_string()[..8].to_uppercase()
        );
        if state.db.create_redeem_code(&code, days, code_type).is_ok() {
            generated_codes.push(code);
        }
    }

    (
        StatusCode::OK,
        Json(json!({
            "success": true,
            "codes": generated_codes,
            "code": generated_codes.first().cloned(),
            "days": days,
            "duration_days": days,
            "type": code_type,
        })),
    )
        .into_response()
}

async fn alipay_check_membership(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    let username = state
        .db
        .get_user(auth.user_id)
        .ok()
        .flatten()
        .and_then(|u| u.username)
        .unwrap_or_else(|| format!("user_{}", auth.user_id.raw()));

    let membership = state
        .db
        .get_user_membership(auth.user_id)
        .unwrap_or_else(|_| crate::db::schema::UserMembershipRecord {
            user_id: auth.user_id,
            is_active: false,
            membership_type: "free".into(),
            expires_at_ms: None,
            updated_at_ms: chrono::Utc::now().timestamp_millis(),
        });

    let now_ms = chrono::Utc::now().timestamp_millis();
    let days_left = if membership.is_active {
        membership
            .expires_at_ms
            .map(|exp| ((exp - now_ms) / 86_400_000).max(0) as u32)
            .unwrap_or(0)
    } else {
        0
    };

    let expires_at_iso = membership
        .expires_at_ms
        .and_then(|exp| chrono::DateTime::from_timestamp_millis(exp).map(|dt| dt.to_rfc3339()));

    (
        StatusCode::OK,
        Json(json!({
            "success": true,
            "username": username,
            "userId": auth.user_id.raw(),
            "user_id": auth.user_id.raw(),
            "userNo": auth.user_id.raw(),
            "is_premium": membership.is_active,
            "isPremium": membership.is_active,
            "plan": membership.membership_type,
            "days_left": days_left,
            "daysLeft": days_left,
            "expires_at_ms": membership.expires_at_ms,
            "isActive": membership.is_active,
            "is_active": membership.is_active,
            "membership": {
                "isActive": membership.is_active,
                "is_active": membership.is_active,
                "type": membership.membership_type,
                "expiresAt": expires_at_iso,
                "expires_at": expires_at_iso,
                "daysLeft": days_left,
                "days_left": days_left,
            },
            "unlimited_usage": false,
            "hasStripeCustomer": false,
        })),
    )
        .into_response()
}

async fn sync_difference(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let chat_id = if let Some(raw) = params.get("chat_id") {
        let Ok(id) = raw.trim().parse::<i64>() else {
            return crate::routes::err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_chat_id",
                "chat_id must be a positive integer",
            );
        };
        if id <= 0 {
            return crate::routes::err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_chat_id",
                "chat_id must be a positive integer",
            );
        }
        if let Err(resp) = crate::routes::check_active_membership(&state, ChatId(id), auth.user_id)
        {
            return resp;
        }
        ChatId(id)
    } else {
        let fallback_cid = ChatId(auth.user_id.0 as i64);
        if state.db.get_chat(fallback_cid).ok().flatten().is_some()
            && crate::routes::check_active_membership(&state, fallback_cid, auth.user_id).is_err()
        {
            return (
                StatusCode::OK,
                Json(json!({
                    "chat_id": fallback_cid.0,
                    "new_pts": 0,
                    "pts": 0,
                    "current_pts": 0,
                    "has_more": false,
                    "messages": [],
                    "other_updates": [],
                    "updates": [],
                    "snapshot_required": false,
                })),
            )
                .into_response();
        }
        fallback_cid
    };

    let pts = params
        .get("pts")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);

    let limit = params
        .get("limit")
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(100)
        .clamp(1, 100);

    let req = gpui_telegram_proto::sync::SyncGetDifferenceRequest::new(chat_id, pts, limit);
    match state.pts_engine.get_difference(&req) {
        Ok(resp) => (
            StatusCode::OK,
            Json(json!({
                "chat_id": resp.chat_id.0,
                "new_pts": resp.pts,
                "pts": resp.pts,
                "current_pts": resp.current_pts,
                "has_more": resp.has_more,
                "messages": resp.new_messages,
                "other_updates": resp.other_updates,
                "updates": resp.updates,
                "snapshot_required": resp.snapshot_required,
            })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "sync_error", "message": e.to_string() })),
        )
            .into_response(),
    }
}

// ============================================================================
// WebSocket Upgrade Handler
// ============================================================================

#[derive(Debug, Default, Deserialize)]
struct WsUpgradeQuery {
    device_id: Option<String>,
}

async fn ws_upgrade_handler(
    auth: AuthBearer,
    headers: HeaderMap,
    Query(query): Query<WsUpgradeQuery>,
    State(state): State<Arc<AppState>>,
    ws: WebSocketUpgrade,
) -> Response {
    let hub_weak = Arc::downgrade(&state.gateway_hub);
    let heartbeat = state.config.ws_heartbeat_interval_secs;
    let timeout = state.config.ws_inactivity_timeout_secs;
    let user_id = auth.user_id;
    let session_device_id = auth.verified_device_id().map(ToString::to_string);
    let session_id = Some(auth.session.session_id);
    let device_id = headers
        .get("x-device-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| {
            query
                .device_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
        })
        .or(session_device_id);

    ws.on_upgrade(move |socket| {
        handle_ws_socket_with_session_and_device_weak(
            socket, user_id, session_id, device_id, hub_weak, heartbeat, timeout,
        )
    })
}

// ============================================================================
// Agent & Capability Route Handlers
// ============================================================================

fn summarize_agent_outputs(
    outputs: &[gpui_telegram_agent::AgentTurnOutput],
) -> (String, Option<String>) {
    let final_response = outputs
        .iter()
        .find_map(|o| match o {
            gpui_telegram_agent::AgentTurnOutput::FinalResponse { text } => Some(text.clone()),
            _ => None,
        })
        .unwrap_or_default();
    let err_msg = if final_response.trim().is_empty() {
        outputs.iter().find_map(|o| match o {
            gpui_telegram_agent::AgentTurnOutput::Error { code, message } => {
                Some(format!("{}: {}", code, message))
            }
            _ => None,
        })
    } else {
        None
    };
    (final_response, err_msg)
}

async fn agent_runs(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<Value>,
) -> Response {
    let run_id = format!("run_{}", Uuid::new_v4().simple());
    let prompt = payload
        .get("prompt")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let session_id = payload
        .get("session_id")
        .and_then(|v| v.as_str())
        .map(String::from)
        .unwrap_or_else(|| format!("session_{}", auth.user_id.raw()));
    let model_id = payload
        .get("model_id")
        .and_then(|v| v.as_str())
        .map(String::from);
    let parent_turn_id = payload
        .get("parent_turn_id")
        .and_then(|v| v.as_str())
        .map(String::from);
    let thinking_budget_tokens = payload
        .get("thinking_budget_tokens")
        .and_then(|v| v.as_u64())
        .map(|n| n as usize);

    let input = gpui_telegram_agent::AgentTurnInput {
        session_id: session_id.clone(),
        prompt: prompt.clone(),
        parent_turn_id,
        model_id,
        thinking_budget_tokens,
    };

    let mut rx = match state.acp_runner().execute_turn_stream(input).await {
        Ok(rx) => rx,
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({
                    "error": "turn_dispatch_error",
                    "message": err.to_string()
                })),
            )
                .into_response();
        }
    };

    let mut outputs = Vec::new();
    while let Some(out) = rx.recv().await {
        outputs.push(out);
    }

    let (final_response, error_msg) = summarize_agent_outputs(&outputs);
    let status = if error_msg.is_some() {
        "error"
    } else {
        "completed"
    };

    (
        StatusCode::OK,
        Json(json!({
            "run_id": run_id,
            "session_id": session_id,
            "user_id": auth.user_id.raw(),
            "status": status,
            "prompt": prompt,
            "response": final_response,
            "error": error_msg,
            "outputs": outputs
        })),
    )
        .into_response()
}

async fn chats_agent_runs(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(chat_id_raw): Path<i64>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Response {
    let chat_id = ChatId(chat_id_raw);
    if let Err(resp) = crate::routes::check_active_membership(&state, chat_id, auth.user_id) {
        return resp;
    }

    let idempotency_key = headers
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| {
            payload
                .get("idempotency_key")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
        });
    let scoped_idem_key = idempotency_key
        .as_ref()
        .map(|k| format!("{}:{}:{}", auth.user_id.0, chat_id.0, k));
    if let Some(ref key) = scoped_idem_key {
        if let Ok(Some(cached)) = state
            .fabushi_core()
            .store()
            .kv_get("chat_agent_run_idem", key)
        {
            if let Ok(val) = serde_json::from_str::<Value>(&cached) {
                return (StatusCode::OK, Json(val)).into_response();
            }
        }
    }

    let prompt = payload
        .get("prompt")
        .or_else(|| payload.get("text"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if prompt.is_empty() {
        return crate::routes::err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_prompt",
            "prompt is required",
        );
    }

    let explicit_bot_id = payload.get("bot_id").and_then(|v| {
        v.as_u64()
            .or_else(|| v.as_i64().filter(|n| *n > 0).map(|n| n as u64))
            .or_else(|| {
                v.as_str()
                    .and_then(|s| s.trim().trim_start_matches("bot_").parse::<u64>().ok())
            })
    });
    let bot_user_id = explicit_bot_id
        .map(UserId)
        .filter(|uid| {
            state
                .db
                .get_user(*uid)
                .ok()
                .flatten()
                .is_some_and(|u| u.is_bot)
        })
        .or_else(|| {
            detect_target_bots_in_chat(&state, chat_id, auth.user_id, &prompt, None)
                .into_iter()
                .next()
        })
        .unwrap_or_else(|| ensure_default_ai_bot(&state.db));

    let owns_bot =
        crate::routes::hermes::caller_owns_bot_or_admin(&state, auth.user_id, bot_user_id.0)
            .is_ok();
    let skip_slash_commands = payload
        .get("skip_slash_commands")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if !owns_bot {
        if explicit_bot_id.is_some()
            && !crate::routes::hermes::is_bot_member_of_chat(&state, bot_user_id.0, chat_id)
            && !crate::routes::hermes::is_official_bot(&state, bot_user_id.0)
        {
            return crate::routes::err_resp(
                StatusCode::FORBIDDEN,
                "forbidden",
                "Target bot is not a member of this chat",
            );
        }
        if !skip_slash_commands
            && gpui_telegram_agent::hermes::commands::is_bot_config_command(&prompt)
        {
            return crate::routes::err_resp(
                StatusCode::FORBIDDEN,
                "forbidden",
                "Only bot owner or server admin can run bot config/memory/soul/skill commands",
            );
        }
    }

    if let Some((coding_bot, cfg)) = state
        .db
        .get_bot_by_user_id(bot_user_id.0 as i64)
        .ok()
        .flatten()
        .and_then(|b| b.coding_agent_config().map(|c| (b, c)))
    {
        if auth.user_id.0 as i64 != coding_bot.owner_user_id && !cfg.allow_group_members {
            return crate::routes::err_resp(
                StatusCode::FORBIDDEN,
                "forbidden",
                "🔒 该编程智能体仅限所有者操作（可在 Bot 设置中开启群成员权限）。",
            );
        }
        return crate::routes::err_resp(
            StatusCode::BAD_REQUEST,
            "coding_agent_local_only",
            "Coding Agent Bots execute on the bound local desktop host via chat messages",
        );
    }

    let typing_guard =
        crate::routes::hermes::BotTypingGuard::start(Arc::clone(&state), chat_id, bot_user_id);

    let bot_instance =
        crate::routes::bots_miniapps::ensure_fabushi_bot_hydrated(&state, bot_user_id.0 as i64);
    let _exec_guard = state.fabushi_bots.begin_bot_execution(
        bot_user_id.0 as i64,
        chat_id.0,
        auth.user_id.0 as i64,
        &prompt,
        None,
    );

    let (bot_sp, bot_model, _) =
        crate::routes::hermes::load_bot_persona_config(&state, bot_user_id);
    let explicit_model = crate::routes::hermes::sanitize_model_override_for_user(
        &state,
        Some(auth.user_id.0),
        payload
            .get("model")
            .or_else(|| payload.get("model_id"))
            .and_then(|v| v.as_str())
            .map(ToString::to_string),
    );
    let fallback_instance_model = bot_model.or_else(|| {
        bot_instance
            .as_ref()
            .map(|i| i.settings().preferred_model)
            .filter(|m| !m.trim().is_empty())
    });
    let sanitized_bot_model = crate::routes::hermes::sanitize_model_override_for_user(
        &state,
        Some(auth.user_id.0),
        fallback_instance_model,
    );
    let explicit_sp = payload
        .get("system_prompt")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or(bot_sp);
    let bot_display_name = crate::routes::hermes::resolve_bot_display_name(&state, bot_user_id);
    let (enriched_sp, effective_model) = crate::routes::hermes::build_enriched_bot_turn_context(
        &state,
        auth.user_id.0,
        Some(bot_user_id.0),
        bot_display_name.as_deref(),
        explicit_sp,
        explicit_model,
        sanitized_bot_model,
        &[],
        false,
    );
    let target_hermes = crate::routes::hermes::resolve_hermes_for_user_and_bot(
        &state,
        auth.user_id,
        Some(bot_user_id.0 as i64),
    )
    .await;
    let (final_sp, profile_delta_prefix) = state
        .fabushi_bots
        .build_turn_system_prompt_with_user_workspace_context(
            bot_user_id.0 as i64,
            chat_id.0,
            enriched_sp.as_deref().unwrap_or(""),
            &[],
            &[],
            None,
            Some(&target_hermes.config().workspace_root),
        );
    let effective_prompt = match profile_delta_prefix {
        Some(ref prefix) => format!("{prefix}\n\n{prompt}"),
        None => prompt.clone(),
    };
    let explicit_sid = payload
        .get("session_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let explicit_yolo = payload
        .get("yolo_mode")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if let Some(ref sid) = explicit_sid {
        if let Ok(Some(existing)) = target_hermes.store().get_session(sid) {
            if existing.chat_id != Some(chat_id.0) {
                return crate::routes::err_resp(
                    StatusCode::FORBIDDEN,
                    "forbidden",
                    "Target Hermes session does not belong to this chat",
                );
            }
        }
    }
    let resolved_sid = crate::routes::hermes::resolve_and_apply_bot_session_policy_on_engine(
        &state,
        &target_hermes,
        auth.user_id.0,
        bot_user_id,
        Some(chat_id),
        explicit_sid.as_deref(),
        "chat_agent_run",
        effective_model.as_deref(),
        explicit_yolo,
    )
    .ok()
    .map(|(sid, _)| sid)
    .or(explicit_sid);

    let caller_scope = crate::routes::hermes::build_caller_scope(&state, auth.user_id);
    let mut req = gpui_telegram_agent::hermes::HermesTurnRequest::new(&effective_prompt)
        .with_chat_bot(chat_id.0, bot_user_id.0.to_string());
    req.bot_name = bot_display_name;
    if let Some(sid) = resolved_sid {
        req.session_id = Some(sid);
    }
    req.user_id = Some(auth.user_id.0.to_string());
    req.source = "chat_agent_run".to_string();
    req.preset = Some(
        bot_instance
            .as_ref()
            .map(|i| {
                gpui_telegram_agent::fabushi_bot::FabushiBotHost::toolset_preset_for_name(
                    &i.settings().toolset_preset,
                )
            })
            .unwrap_or(gpui_telegram_agent::hermes::toolsets::ToolsetPreset::HermesTelegram),
    );
    req.thinking_budget_tokens = bot_instance.as_ref().and_then(|i| {
        gpui_telegram_agent::fabushi_bot::FabushiBotHost::thinking_budget_for_level(
            &i.settings().thinking_level,
        )
    });
    req.model = effective_model;
    req.system_prompt = Some(final_sp);
    req.skip_slash_commands = skip_slash_commands;
    req.caller_allowed_chat_ids = Some(caller_scope.allowed_chat_ids);
    req.caller_is_admin = caller_scope.is_admin;
    req.caller_owns_bot = Some(owns_bot);

    let run_provs = target_hermes.resolve_providers(req.user_id.as_deref());
    if let Err(resp) = crate::routes::magpie_api::validate_router_providers_for_execution(
        &state,
        &run_provs,
        None,
        req.model.as_deref(),
    )
    .await
    {
        typing_guard.finish();
        return resp;
    }

    target_hermes.set_moment_published_callback(Some(
        crate::harness_service::build_server_moment_published_callback(
            (*state.db).clone(),
            Some(auth.user_id.0 as i64),
        ),
    ));

    let turn_res = target_hermes.run_turn(req).await;
    typing_guard.finish();

    let res = match turn_res {
        Ok(r) => r,
        Err(e) => return crate::routes::map_telegram_err(e),
    };

    let deliver = payload
        .get("deliver_to_chat")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let kb_rows = crate::routes::hermes::build_default_bot_quick_actions(&res, &prompt);
    let mut committed_message_id: Option<i64> = None;
    if deliver && !res.response_text.trim().is_empty() {
        let kb_opt = if kb_rows.is_empty() {
            None
        } else {
            Some(kb_rows.clone())
        };
        if let Some(saved) = crate::routes::hermes::deliver_hermes_proactive_message(
            &state,
            chat_id,
            Some(&bot_user_id.0.to_string()),
            &res.response_text,
            kb_opt,
        )
        .await
        {
            committed_message_id = Some(saved.id.0);
        }
    }

    let resp_json = json!({
        "run_id": format!("run_{}", Uuid::new_v4().simple()),
        "turn_id": res.turn_id,
        "chat_id": chat_id.0,
        "session_id": res.session_id,
        "bot_id": bot_user_id.0,
        "message_id": committed_message_id,
        "status": "completed",
        "prompt": prompt,
        "response": res.response_text,
        "model": res.model,
        "provider": res.provider,
        "inline_keyboard": kb_rows,
        "tool_calls_count": res.tool_calls.len(),
        "usage": res.usage,
    });

    if let Some(ref key) = scoped_idem_key {
        if let Ok(raw) = serde_json::to_string(&resp_json) {
            let _ = state
                .fabushi_core()
                .store()
                .kv_set("chat_agent_run_idem", key, &raw);
        }
    }

    (StatusCode::OK, Json(resp_json)).into_response()
}

async fn agent_turn(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<Value>,
) -> Response {
    let turn_id = format!("turn_{}", Uuid::new_v4().simple());
    let prompt = payload
        .get("prompt")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let session_id = payload
        .get("session_id")
        .and_then(|v| v.as_str())
        .map(String::from)
        .unwrap_or_else(|| format!("turn_session_{}", auth.user_id.raw()));
    let model_id = payload
        .get("model_id")
        .and_then(|v| v.as_str())
        .map(String::from);
    let parent_turn_id = payload
        .get("parent_turn_id")
        .and_then(|v| v.as_str())
        .map(String::from);
    let thinking_budget_tokens = payload
        .get("thinking_budget_tokens")
        .and_then(|v| v.as_u64())
        .map(|n| n as usize);

    let input = gpui_telegram_agent::AgentTurnInput {
        session_id: session_id.clone(),
        prompt: prompt.clone(),
        parent_turn_id,
        model_id,
        thinking_budget_tokens,
    };

    let mut rx = match state.acp_runner().execute_turn_stream(input).await {
        Ok(rx) => rx,
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({
                    "error": "turn_dispatch_error",
                    "message": err.to_string()
                })),
            )
                .into_response();
        }
    };

    let mut outputs = Vec::new();
    while let Some(out) = rx.recv().await {
        outputs.push(out);
    }

    let (final_response, error_msg) = summarize_agent_outputs(&outputs);
    let status = if error_msg.is_some() {
        "error"
    } else {
        "executed"
    };

    (
        StatusCode::OK,
        Json(json!({
            "turn_id": turn_id,
            "session_id": session_id,
            "caller_id": auth.user_id.raw(),
            "status": status,
            "prompt": prompt,
            "response": final_response,
            "error": error_msg,
            "outputs": outputs
        })),
    )
        .into_response()
}

async fn mcp_tools_list(_auth: AuthBearer, State(state): State<Arc<AppState>>) -> Json<Value> {
    let tools = state
        .mcp_registry
        .read()
        .map(|r| r.list_tools())
        .unwrap_or_default();
    Json(json!({
        "tools": tools,
        "count": tools.len()
    }))
}

async fn mcp_tool_call(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<Value>,
) -> Response {
    let tool_name = match payload.get("tool_name").and_then(|v| v.as_str()) {
        Some(name) => name,
        None => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "error": "missing_tool_name",
                    "message": "tool_name is required"
                })),
            )
                .into_response();
        }
    };

    let args = payload.get("arguments").cloned().unwrap_or(Value::Null);

    let tool_def = {
        state
            .mcp_registry
            .read()
            .ok()
            .and_then(|registry| registry.get(tool_name).cloned())
            .unwrap_or_else(|| {
                gpui_telegram_agent::McpToolDefinition::new(
                    tool_name,
                    "",
                    "{}",
                    gpui_telegram_agent::ToolRiskLevel::Low,
                )
            })
    };

    let (assessed_risk, auto_verdict) =
        state.permission_dock.evaluate_auto_review(&tool_def, &args);
    match auto_verdict {
        gpui_telegram_agent::AutoReviewVerdict::Block { reason } => {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({
                    "status": "blocked",
                    "tool_name": tool_name,
                    "risk_level": assessed_risk,
                    "reason": reason
                })),
            )
                .into_response();
        }
        gpui_telegram_agent::AutoReviewVerdict::Ask {
            proposed_allow_rule,
        } => {
            let req_id = format!("req_{}", Uuid::new_v4().simple());
            let perm_req = gpui_telegram_agent::ToolPermissionRequest::new(
                req_id.clone(),
                tool_name,
                args.clone(),
                assessed_risk,
                auth.user_id.raw().to_string(),
            );
            state.permission_dock.submit_shared_request(perm_req);
            return (
                StatusCode::ACCEPTED,
                Json(json!({
                    "status": "pending_approval",
                    "request_id": req_id,
                    "tool_name": tool_name,
                    "risk_level": assessed_risk,
                    "proposed_allow_rule": proposed_allow_rule
                })),
            )
                .into_response();
        }
        gpui_telegram_agent::AutoReviewVerdict::Allow => {}
    }

    let exec_res = match state.mcp_registry.read() {
        Ok(reg) => reg.execute_tool(tool_name, args),
        Err(_) => Err("McpRegistry lock poisoned".to_string()),
    };

    match exec_res {
        Ok(result) => (
            StatusCode::OK,
            Json(json!({
                "status": "executed",
                "tool_name": tool_name,
                "result": result
            })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({
                "status": "error",
                "tool_name": tool_name,
                "error": err
            })),
        )
            .into_response(),
    }
}

async fn mcp_permission_approve(
    _auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<Value>,
) -> Response {
    let req_id = match payload.get("request_id").and_then(|v| v.as_str()) {
        Some(id) => id,
        None => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "error": "missing_request_id",
                    "message": "request_id is required"
                })),
            )
                .into_response();
        }
    };

    let allow = payload
        .get("allow")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let resolved = state.permission_dock.resolve_shared(req_id, allow);

    match resolved {
        Some(req) => {
            let approval_token_id = if allow {
                let now_ms = Utc::now().timestamp_millis();
                let args_bytes = serde_json::to_vec(&req.arguments).unwrap_or_default();
                let content_sha = gpui_telegram_agent::compute_content_sha256(&args_bytes);
                let tok = state.permission_dock.issue_value_bound_approval(
                    "mcp_call",
                    req.tool_name.clone(),
                    None,
                    Some(content_sha),
                    now_ms,
                    gpui_telegram_agent::DEFAULT_VALUE_BOUND_APPROVAL_TTL_MS,
                );
                Some(tok.approval_id)
            } else {
                None
            };
            (
                StatusCode::OK,
                Json(json!({
                    "status": if allow { "approved" } else { "rejected" },
                    "request": req,
                    "approval_token_id": approval_token_id
                })),
            )
                .into_response()
        }
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({
                "error": "not_found",
                "message": "Permission request not found or already resolved"
            })),
        )
            .into_response(),
    }
}

async fn computer_action_execute(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<Value>,
) -> Response {
    let device_id = payload
        .get("device_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("desktop_local");
    let (current_gen, active_lease) = {
        let brokers = state.computer_lease_brokers.read();
        match brokers.get(&(auth.user_id, device_id.to_string())) {
            Some(broker) => (broker.current_generation(), broker.active_lease().cloned()),
            None => (0u64, None),
        }
    };

    let req_gen = payload
        .get("generation")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    if req_gen != current_gen {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "error": "stale_generation",
                "message": format!(
                    "Fencing check failed: action generation {} does not match broker generation {}",
                    req_gen, current_gen
                )
            })),
        )
            .into_response();
    }

    match active_lease {
        Some(lease)
            if lease.is_valid()
                && lease.target_device_id == device_id
                && lease.generation == current_gen => (
            StatusCode::OK,
            Json(json!({
                "status": "action_executed",
                "generation": current_gen,
                "lease_id": lease.lease_id
            })),
        )
            .into_response(),
        _ => (
            StatusCode::FORBIDDEN,
            Json(json!({
                "error": "preempted_or_invalid_lease",
                "message": "No active valid control lease holding device"
            })),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize, Default)]
struct OptionalTalkSessionQuery {
    session_id: Option<String>,
}

fn resolve_authorized_talk_session_id(
    state: &AppState,
    user_id: UserId,
    requested_sid: Option<&str>,
) -> std::result::Result<String, Response> {
    let is_admin = crate::routes::hermes::caller_is_admin(state, user_id);
    if let Some(sid) = requested_sid.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(reserved_uid) = crate::routes::hermes::extract_reserved_talk_session_owner(sid)
        {
            if reserved_uid != user_id.0 && !is_admin {
                return Err(crate::routes::err_resp(
                    StatusCode::FORBIDDEN,
                    "forbidden",
                    "Caller is not authorized to access this talk session",
                ));
            }
        }
        match state.db.get_talk_session_owner(sid) {
            Ok(Some(owner_uid)) => {
                if owner_uid != user_id.0 && !is_admin {
                    return Err(crate::routes::err_resp(
                        StatusCode::FORBIDDEN,
                        "forbidden",
                        "Caller is not authorized to access this talk session",
                    ));
                }
                return Ok(sid.to_string());
            }
            Ok(None) => {
                let (owned_in_memory, held_by_other) = {
                    let active = state.user_active_talk_sessions.read();
                    let owned = active.get(&user_id).is_some_and(|s| s == sid);
                    let other = !owned && active.values().any(|s| s == sid);
                    (owned, other)
                };
                let exists_in_sessions = state.talk_sessions.read().contains_key(sid);
                if (held_by_other || (exists_in_sessions && !owned_in_memory)) && !is_admin {
                    return Err(crate::routes::err_resp(
                        StatusCode::FORBIDDEN,
                        "forbidden",
                        "Caller is not authorized to access this talk session",
                    ));
                }
                if !exists_in_sessions
                    && !held_by_other
                    && crate::routes::hermes::extract_reserved_talk_session_owner(sid)
                        .is_some_and(|uid| uid != user_id.0)
                {
                    return Err(crate::routes::err_resp(
                        StatusCode::FORBIDDEN,
                        "forbidden",
                        "Caller is not authorized to pre-create another user's reserved talk session",
                    ));
                }
                if !owned_in_memory && !is_admin {
                    return Err(crate::routes::err_resp(
                        StatusCode::NOT_FOUND,
                        "talk_session_not_found",
                        "Talk session not found",
                    ));
                }
                return Ok(sid.to_string());
            }
            Err(e) => return Err(crate::routes::map_telegram_err(e)),
        }
    }
    if let Some(active_sid) = state
        .user_active_talk_sessions
        .read()
        .get(&user_id)
        .cloned()
    {
        match state.db.get_talk_session_owner(&active_sid) {
            Ok(Some(owner_uid)) if owner_uid != user_id.0 && !is_admin => {}
            Ok(_) => return Ok(active_sid),
            Err(e) => return Err(crate::routes::map_telegram_err(e)),
        }
    }
    let candidate_sid = format!("talk_user_{}", user_id.0);
    let candidate_db_owner = match state.db.get_talk_session_owner(&candidate_sid) {
        Ok(owner) => owner,
        Err(e) => return Err(crate::routes::map_telegram_err(e)),
    };
    let candidate_held_by_other_db = candidate_db_owner.is_some_and(|owner| owner != user_id.0);
    let candidate_held_by_other_mem = {
        let active = state.user_active_talk_sessions.read();
        let owned = active.get(&user_id).is_some_and(|s| s == &candidate_sid);
        let active_other = active
            .iter()
            .any(|(uid, s)| *uid != user_id && s == &candidate_sid);
        drop(active);
        active_other
            || (candidate_db_owner.is_none()
                && !owned
                && state.talk_sessions.read().contains_key(&candidate_sid))
    };
    let fallback_sid = if candidate_held_by_other_db || candidate_held_by_other_mem {
        format!("talk_{}_{}", user_id.0, Uuid::new_v4().simple())
    } else {
        candidate_sid.clone()
    };
    let needs_persist = if fallback_sid == candidate_sid {
        candidate_db_owner.is_none()
    } else {
        true
    };
    if needs_persist {
        let now_ms = Utc::now().timestamp_millis();
        if let Err(e) =
            state
                .db
                .upsert_talk_session(&fallback_sid, user_id.0, "listening", &json!([]), now_ms)
        {
            return Err(crate::routes::map_telegram_err(e));
        }
    }
    state
        .user_active_talk_sessions
        .write()
        .insert(user_id, fallback_sid.clone());
    Ok(fallback_sid)
}

async fn talk_barge_in(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Query(q): Query<OptionalTalkSessionQuery>,
    body: Bytes,
) -> Response {
    let body_sid = if !body.is_empty() {
        serde_json::from_slice::<Value>(&body).ok().and_then(|v| {
            v.get("session_id")
                .and_then(|s| s.as_str())
                .map(str::to_string)
        })
    } else {
        None
    };
    let req_sid = q.session_id.as_deref().or(body_sid.as_deref());
    let sid = match resolve_authorized_talk_session_id(&state, auth.user_id, req_sid) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    const MAX_TALK_SESSIONS: usize = 1_024;
    let mut sessions = state.talk_sessions.write();
    if sessions.len() >= MAX_TALK_SESSIONS && !sessions.contains_key(&sid) {
        if let Some(evict) = sessions.keys().next().cloned() {
            sessions.remove(&evict);
        }
    }
    let coord = sessions.entry(sid.clone()).or_insert_with(|| {
        let mut c = gpui_telegram_agent::TalkCoordinator::new();
        c.session_id = sid.clone();
        c
    });
    let flushed_count = coord.handle_barge_in();
    (
        StatusCode::OK,
        Json(json!({
            "session_id": sid,
            "status": "barge_in_handled",
            "new_state": coord.state,
            "flushed_audio_chunks": flushed_count,
            "buffer_remaining": coord.buffered_chunks_count()
        })),
    )
        .into_response()
}

async fn talk_audio_enqueue(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Query(q): Query<OptionalTalkSessionQuery>,
    body: Bytes,
) -> Response {
    let body_sid = if q.session_id.is_none() && body.starts_with(b"{") {
        serde_json::from_slice::<Value>(&body).ok().and_then(|v| {
            v.get("session_id")
                .and_then(|s| s.as_str())
                .map(str::to_string)
        })
    } else {
        None
    };
    let req_sid = q.session_id.as_deref().or(body_sid.as_deref());
    let sid = match resolve_authorized_talk_session_id(&state, auth.user_id, req_sid) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    const MAX_TALK_SESSIONS: usize = 1_024;
    let mut sessions = state.talk_sessions.write();
    if sessions.len() >= MAX_TALK_SESSIONS && !sessions.contains_key(&sid) {
        if let Some(evict) = sessions.keys().next().cloned() {
            sessions.remove(&evict);
        }
    }
    let coord = sessions.entry(sid.clone()).or_insert_with(|| {
        let mut c = gpui_telegram_agent::TalkCoordinator::new();
        c.session_id = sid.clone();
        c
    });
    match coord.enqueue_audio(body.to_vec()) {
        Ok(()) => (
            StatusCode::OK,
            Json(json!({
                "session_id": sid,
                "status": "queued",
                "buffered_chunks": coord.buffered_chunks_count()
            })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(json!({
                "error": "buffer_overflow",
                "message": err
            })),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod ws_shutdown_tests {
    use super::*;
    use futures::{SinkExt, StreamExt};
    use gpui_telegram_proto::ws::{WsClientFrame, WsServerFrame};
    use tokio_tungstenite::tungstenite::Message as WsMessage;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_ws_shutdown_while_client_connected_releases_tantivy_lock_and_allows_immediate_reboot()
     {
        let dir = tempfile::Builder::new()
            .prefix("gpui_ws_shutdown_")
            .tempdir()
            .expect("create tempdir");
        let db_path = dir.path().join("ws_shutdown_test.db");
        let media_dir = dir.path().join("media_cas");
        std::fs::create_dir_all(&media_dir).unwrap();
        let tantivy_dir = dir.path().join("ws_shutdown_test.tantivy");

        let mut cfg = ServerConfig::default();
        cfg.database_url = format!("sqlite://{}", db_path.display());
        cfg.media_storage_path = media_dir.to_string_lossy().into_owned();
        cfg.host = "127.0.0.1".to_string();
        cfg.port = 0;

        let state = Arc::new(AppState::try_new(cfg.clone()).expect("initial AppState::try_new"));
        let (_user, _session, token) = state
            .session_manager
            .register("ws_reboot_user", "StrongPass#2026", "WS", None, "test-dev")
            .expect("register session");

        let w_app = Arc::downgrade(&state);
        let w_hub = Arc::downgrade(&state.gateway_hub);
        let w_search = Arc::downgrade(&state.search_indexer);

        let app = build_router_with_state(state.clone());
        drop(state);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();

        let srv_task = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = shutdown_rx.await;
                })
                .await
                .unwrap();
        });

        let ws_url = format!("ws://{addr}/api/v1/ws?token={token}");
        let (mut ws_stream, _) = tokio_tungstenite::connect_async(&ws_url)
            .await
            .expect("connect ws");

        let ping = serde_json::to_string(&WsClientFrame::Ping { nonce: 42 }).unwrap();
        ws_stream.send(WsMessage::Text(ping.into())).await.unwrap();
        let pong_msg = tokio::time::timeout(std::time::Duration::from_secs(2), ws_stream.next())
            .await
            .expect("pong timeout")
            .expect("pong stream item")
            .expect("pong ws ok");
        match pong_msg {
            WsMessage::Text(txt) => {
                let frame: WsServerFrame = serde_json::from_str(&txt).unwrap();
                assert!(matches!(frame, WsServerFrame::Pong { nonce: 42 }));
            }
            other => panic!("unexpected ws message: {other:?}"),
        }

        // Shutdown server WHILE ws_stream is still open and held by client
        let _ = shutdown_tx.send(());
        tokio::time::timeout(std::time::Duration::from_secs(2), srv_task)
            .await
            .expect("srv_task shutdown timeout")
            .expect("srv_task join");

        assert_eq!(
            w_app.strong_count(),
            0,
            "AppState leaked across WS shutdown"
        );
        assert_eq!(
            w_hub.strong_count(),
            0,
            "GatewayHub leaked across WS shutdown"
        );
        assert_eq!(
            w_search.strong_count(),
            0,
            "TantivyIndexer leaked across WS shutdown"
        );

        // Zero-retry single-shot Tantivy writer lock acquisition must succeed immediately
        let idx = tantivy::Index::open_in_dir(&tantivy_dir).expect("open tantivy dir");
        let writer = idx
            .writer::<tantivy::TantivyDocument>(15_000_000)
            .expect("single-shot Tantivy writer lock must be free immediately after WS shutdown");
        drop(writer);

        // Immediate AppState reboot on same DB + Tantivy dir must succeed without LockBusy
        let rebooted = Arc::new(AppState::try_new(cfg).expect("reboot AppState::try_new"));
        drop(rebooted);

        // Open client socket should observe server-side close/EOF promptly
        let closed =
            tokio::time::timeout(std::time::Duration::from_millis(500), ws_stream.next()).await;
        match closed {
            Ok(None) | Ok(Some(Ok(WsMessage::Close(_)))) | Ok(Some(Err(_))) => {}
            other => panic!("expected WS client to observe server close/EOF, got {other:?}"),
        }
    }
}

#[cfg(test)]
mod alipay_rsa2_tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use std::collections::BTreeMap;
    use std::io::Write;
    use std::process::{Command, Stdio};
    use std::sync::{Mutex, MutexGuard};
    use tower::ServiceExt;

    static ALIPAY_ENV_MUTEX: Mutex<()> = Mutex::new(());

    struct AlipayEnvGuard {
        _lock: MutexGuard<'static, ()>,
        saved: Vec<(&'static str, Option<String>)>,
    }

    impl AlipayEnvGuard {
        fn new(vars: &[(&'static str, Option<&str>)]) -> Self {
            let lock = ALIPAY_ENV_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
            let mut saved = Vec::with_capacity(vars.len());
            for &(k, v) in vars {
                saved.push((k, std::env::var(k).ok()));
                // SAFETY: guarded by `ALIPAY_ENV_MUTEX` within test-only scope.
                unsafe {
                    match v {
                        Some(val) => std::env::set_var(k, val),
                        None => std::env::remove_var(k),
                    }
                }
            }
            Self { _lock: lock, saved }
        }
    }

    impl Drop for AlipayEnvGuard {
        fn drop(&mut self) {
            for (k, prev) in &self.saved {
                // SAFETY: guarded by `ALIPAY_ENV_MUTEX` held until guard drop completes.
                unsafe {
                    match prev {
                        Some(val) => std::env::set_var(k, val),
                        None => std::env::remove_var(k),
                    }
                }
            }
        }
    }

    /// Generates an ephemeral 2048-bit RSA keypair (PKCS#8 PEM private, SPKI PEM public, PKCS#1 PEM public)
    /// at test runtime so zero key material is ever committed to source control.
    fn generate_ephemeral_rsa2048_keypair() -> (String, String, String) {
        let priv_out = Command::new("openssl")
            .args([
                "genpkey",
                "-algorithm",
                "RSA",
                "-pkeyopt",
                "rsa_keygen_bits:2048",
            ])
            .output()
            .expect("openssl genpkey must succeed");
        assert!(priv_out.status.success(), "openssl genpkey failed");
        let priv_pem = String::from_utf8(priv_out.stdout).expect("utf8 private pem");

        let mut pub_child = Command::new("openssl")
            .args(["pkey", "-pubout"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn openssl pkey -pubout");
        pub_child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(priv_pem.as_bytes())
            .unwrap();
        let pub_out = pub_child.wait_with_output().expect("openssl pkey -pubout");
        assert!(pub_out.status.success(), "openssl pkey -pubout failed");
        let spki_pem = String::from_utf8(pub_out.stdout).expect("utf8 spki pem");

        let mut pkcs1_child = Command::new("openssl")
            .args(["rsa", "-pubin", "-RSAPublicKey_out"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn openssl rsa -RSAPublicKey_out");
        pkcs1_child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(spki_pem.as_bytes())
            .unwrap();
        let pkcs1_out = pkcs1_child
            .wait_with_output()
            .expect("openssl rsa -RSAPublicKey_out");
        assert!(
            pkcs1_out.status.success(),
            "openssl RSAPublicKey_out failed"
        );
        let pkcs1_pem = String::from_utf8(pkcs1_out.stdout).expect("utf8 pkcs1 pem");

        (priv_pem, spki_pem, pkcs1_pem)
    }

    fn strip_pem_armor(pem: &str) -> String {
        pem.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with("-----"))
            .collect::<Vec<_>>()
            .join("")
    }

    #[test]
    fn test_alipay_canonical_excludes_sign_sign_type_and_empty_and_sorts_ascii() {
        let mut params = BTreeMap::new();
        params.insert("total_amount".into(), "21.00".into());
        params.insert("out_trade_no".into(), "ORDER_1".into());
        params.insert("sign".into(), "SHOULD_EXCLUDE".into());
        params.insert("sign_type".into(), "RSA2".into());
        params.insert("empty_field".into(), "".into());
        params.insert("app_id".into(), "app_999".into());

        let canonical = alipay_canonical_sign_content(&params);
        assert_eq!(
            canonical,
            "app_id=app_999&out_trade_no=ORDER_1&total_amount=21.00"
        );
    }

    #[test]
    fn test_alipay_rsa2_sign_verify_roundtrip_tamper_and_fail_closed() {
        let (priv_pem, spki_pem, pkcs1_pem) = generate_ephemeral_rsa2048_keypair();
        let priv_b64 = strip_pem_armor(&priv_pem);
        let spki_b64 = strip_pem_armor(&spki_pem);

        let mut params = BTreeMap::new();
        params.insert(
            "out_trade_no".into(),
            "MEMBER_42_1700000000_abcd1234".into(),
        );
        params.insert("total_amount".into(), "21.00".into());
        params.insert("trade_status".into(), "TRADE_SUCCESS".into());
        let canonical = alipay_canonical_sign_content(&params);

        // PEM sign + SPKI PEM verify
        let sig_pem = alipay_sign_rsa2(&canonical, &priv_pem).expect("sign with PEM");
        alipay_verify_rsa2(&canonical, &sig_pem, &spki_pem).expect("verify with SPKI PEM");

        // Raw base64 DER (Alipay native console format) sign + verify
        let sig_b64 = alipay_sign_rsa2(&canonical, &priv_b64).expect("sign with raw b64");
        alipay_verify_rsa2(&canonical, &sig_b64, &spki_b64).expect("verify with raw SPKI b64");

        // PKCS#1 public key fallback verify
        alipay_verify_rsa2(&canonical, &sig_pem, &pkcs1_pem).expect("verify with PKCS#1 PEM");

        // Tampered payload MUST fail
        let tampered = canonical.replace("21.00", "0.01");
        assert!(alipay_verify_rsa2(&tampered, &sig_pem, &spki_pem).is_err());

        // Missing / empty / garbage signature MUST fail
        assert!(alipay_verify_rsa2(&canonical, "", &spki_pem).is_err());
        assert!(alipay_verify_rsa2(&canonical, "   ", &spki_pem).is_err());
        assert!(alipay_verify_rsa2(&canonical, "not-valid-base64!!!", &spki_pem).is_err());
        assert!(alipay_verify_rsa2(&canonical, "AAAA", &spki_pem).is_err());

        // Missing / malformed public key MUST fail closed
        assert!(alipay_verify_rsa2(&canonical, &sig_pem, "").is_err());
        assert!(alipay_verify_rsa2(&canonical, &sig_pem, "garbage-key").is_err());
    }

    #[tokio::test]
    async fn test_alipay_routes_auth_ownership_fail_closed_and_rsa2_notify() {
        let (priv_pem, spki_pem, _) = generate_ephemeral_rsa2048_keypair();
        let dir = tempfile::Builder::new()
            .prefix("gpui_alipay_sec_")
            .tempdir()
            .expect("tempdir");
        let mut cfg = ServerConfig::default();
        cfg.database_url = format!("sqlite://{}", dir.path().join("alipay.db").display());
        cfg.media_storage_path = dir.path().join("media").to_string_lossy().into_owned();
        cfg.public_base_url = "https://billing.example.com".to_string();
        std::fs::create_dir_all(&cfg.media_storage_path).unwrap();

        let state = Arc::new(AppState::try_new(cfg).expect("AppState::try_new"));
        let (user_a, _sess_a, tok_a) = state
            .session_manager
            .register("alipay_alice", "StrongPass#2026", "Alice", None, "dev-a")
            .expect("register alice");
        let (_user_b, _sess_b, tok_b) = state
            .session_manager
            .register("alipay_bob", "StrongPass#2026", "Bob", None, "dev-b")
            .expect("register bob");
        let app = build_router_with_state(state.clone());

        // 1. Unauthenticated create-order MUST return 401 (no UserId(10001) fallback)
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/alipay/create-order")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"plan":"monthly","user_id":10001}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        // 2. Missing ALIPAY_PRIVATE_KEY MUST fail closed with 503
        {
            let _guard =
                AlipayEnvGuard::new(&[("ALIPAY_PRIVATE_KEY", None), ("ALIPAY_PUBLIC_KEY", None)]);
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/api/alipay/create-order")
                        .header("authorization", format!("Bearer {tok_a}"))
                        .header("content-type", "application/json")
                        .body(Body::from(r#"{"plan":"monthly"}"#))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);

            // Missing ALIPAY_PUBLIC_KEY on notify MUST also fail closed with 503
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/api/alipay/notify")
                        .header("content-type", "application/x-www-form-urlencoded")
                        .body(Body::from("out_trade_no=X&total_amount=21.00&sign=abc"))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        }

        // 3. Configured keys: create order binds strictly to auth.user_id & produces verifiable RSA2 orderString
        let _guard = AlipayEnvGuard::new(&[
            ("ALIPAY_PRIVATE_KEY", Some(&priv_pem)),
            ("ALIPAY_PUBLIC_KEY", Some(&spki_pem)),
            ("ALIPAY_APP_ID", Some("test_app_2026")),
        ]);
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/alipay/create-order")
                    .header("authorization", format!("Bearer {tok_a}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"plan":"monthly","platform":"app","user_id":999999}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body_bytes = axum::body::to_bytes(resp.into_body(), 1024 * 64)
            .await
            .unwrap();
        let created: Value = serde_json::from_slice(&body_bytes).unwrap();
        let order_id = created["orderId"].as_str().unwrap().to_string();
        let order_string = created["orderString"].as_str().unwrap();

        let stored = state.db.get_order(&order_id).unwrap().unwrap();
        assert_eq!(
            stored.user_id, user_a.user_id,
            "order must bind to auth.user_id"
        );

        let parsed_order_params: BTreeMap<String, String> =
            url::form_urlencoded::parse(order_string.as_bytes())
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect();
        assert_eq!(
            parsed_order_params.get("sign_type").map(String::as_str),
            Some("RSA2")
        );
        let order_sig = parsed_order_params.get("sign").unwrap();
        let order_canonical = alipay_canonical_sign_content(&parsed_order_params);
        alipay_verify_rsa2(&order_canonical, order_sig, &spki_pem)
            .expect("orderString RSA2 signature must verify");

        // 4. query-order requires AuthBearer and enforces owner check
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!("/api/alipay/query-order?orderId={order_id}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!("/api/alipay/query-order?orderId={order_id}"))
                    .header("authorization", format!("Bearer {tok_b}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!("/api/alipay/query-order?orderId={order_id}"))
                    .header("authorization", format!("Bearer {tok_a}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // 5. notify rejects missing sign, garbage sign, non-RSA2 sign_type, and tampered payload
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/alipay/notify")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(format!(
                        "out_trade_no={order_id}&total_amount=21.00"
                    )))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/alipay/notify")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(format!(
                        "out_trade_no={order_id}&total_amount=21.00&sign_type=MD5&sign=abc"
                    )))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/alipay/notify")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(format!(
                        "out_trade_no={order_id}&total_amount=21.00&sign_type=RSA2&sign=forged_sig"
                    )))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        assert!(
            !state
                .db
                .get_user_membership(user_a.user_id)
                .unwrap()
                .is_active
        );

        // 6. Valid RSA2 WAIT_BUYER_PAY returns 200 "success" WITHOUT fulfilling membership
        let mut wait_params = BTreeMap::new();
        wait_params.insert("out_trade_no".into(), order_id.clone());
        wait_params.insert("total_amount".into(), "21.00".into());
        wait_params.insert("trade_no".into(), "20261204000001".into());
        wait_params.insert("trade_status".into(), "WAIT_BUYER_PAY".into());
        let wait_sig = alipay_sign_rsa2(&alipay_canonical_sign_content(&wait_params), &priv_pem)
            .expect("sign wait_buyer_pay");
        let mut form = url::form_urlencoded::Serializer::new(String::new());
        for (k, v) in &wait_params {
            form.append_pair(k, v);
        }
        form.append_pair("sign_type", "RSA2");
        form.append_pair("sign", &wait_sig);
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/alipay/notify")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(form.finish()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(
            !state
                .db
                .get_user_membership(user_a.user_id)
                .unwrap()
                .is_active,
            "WAIT_BUYER_PAY must not fulfill membership"
        );

        // 7. Valid RSA2 TRADE_SUCCESS URL-encoded form fulfills membership
        let mut paid_params = BTreeMap::new();
        paid_params.insert("out_trade_no".into(), order_id.clone());
        paid_params.insert("total_amount".into(), "21.00".into());
        paid_params.insert("trade_no".into(), "20261204000002".into());
        paid_params.insert("trade_status".into(), "TRADE_SUCCESS".into());
        let paid_sig = alipay_sign_rsa2(&alipay_canonical_sign_content(&paid_params), &priv_pem)
            .expect("sign trade_success");
        let mut form = url::form_urlencoded::Serializer::new(String::new());
        for (k, v) in &paid_params {
            form.append_pair(k, v);
        }
        form.append_pair("sign_type", "RSA2");
        form.append_pair("sign", &paid_sig);
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/alipay/notify")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(form.finish()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(
            state
                .db
                .get_user_membership(user_a.user_id)
                .unwrap()
                .is_active,
            "Verified RSA2 TRADE_SUCCESS must fulfill membership"
        );
    }

    #[test]
    fn test_try_harness_workspace_for_user_returns_http_500_without_panicking_on_init_error() {
        let dir = tempfile::Builder::new()
            .prefix("gpui_harness_err_")
            .tempdir()
            .expect("tempdir");
        let mut cfg = ServerConfig::default();
        cfg.database_url = format!("sqlite://{}", dir.path().join("harness.db").display());
        cfg.media_storage_path = dir.path().join("media").to_string_lossy().into_owned();
        cfg.host = "0.0.0.0".to_string();
        cfg.port = 8080;
        cfg.public_base_url = "https://connect.example.com///".to_string();
        std::fs::create_dir_all(&cfg.media_storage_path).unwrap();

        let mut state = AppState::try_new(cfg).expect("AppState::try_new");
        let ok_ws = state
            .try_harness_workspace_for_user(UserId(5001))
            .expect("valid user harness workspace");
        assert_eq!(ok_ws.webhook_base_url, "https://connect.example.com");

        // Point harness_workspace_root at a regular file so initialization fails cleanly
        let blocking_file = dir.path().join("not_a_dir");
        std::fs::write(&blocking_file, b"blocker").unwrap();
        state.harness_workspace_root = blocking_file;

        let err_resp = state
            .try_harness_workspace_for_user(UserId(5002))
            .err()
            .expect("must return Err(Response) instead of panicking");
        assert_eq!(err_resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[test]
    fn test_alipay_openauth_url_uses_direct_oauth_callback_and_state_before_redirect_uri() {
        let _guard = AlipayEnvGuard::new(&[("FABUSHI_ALIPAY_OAUTH_REDIRECT_URI", None)]);
        let redirect = resolve_alipay_oauth_redirect_uri("https://api.ombhrum.com/");
        assert_eq!(redirect, "https://api.ombhrum.com/api/auth/oauth/callback");
        assert!(!redirect.contains("/api/auth/alipay/callback"));
        assert!(!redirect.contains("workers.dev"));

        let url = build_alipay_openauth_url(
            "2021005193647715",
            "fbs_0123456789abcdef0123456789abcdef",
            &redirect,
        );
        assert!(url.starts_with("https://openauth.alipay.com/oauth2/publicAppAuthorize.htm?"));
        assert!(url.contains("app_id=2021005193647715"));
        assert!(url.contains("scope=auth_user"));
        assert!(url.contains("redirect_uri=https%3A%2F%2Fapi.ombhrum.com%2Fapi%2Fauth%2Foauth%2Fcallback"));
        let state_pos = url.find("state=fbs_0123456789abcdef0123456789abcdef").unwrap();
        let redirect_pos = url.find("redirect_uri=").unwrap();
        assert!(
            state_pos < redirect_pos,
            "state must precede redirect_uri per Alipay docs: {url}"
        );
    }

    #[test]
    fn test_alipay_openapi_request_sign_content_includes_sign_type_and_skips_sign_and_empty() {
        let mut params = BTreeMap::new();
        params.insert("method".into(), "alipay.system.oauth.token".into());
        params.insert("app_id".into(), "2021005193647715".into());
        params.insert("sign_type".into(), "RSA2".into());
        params.insert("sign".into(), "MUST_BE_EXCLUDED".into());
        params.insert("empty_field".into(), "".into());
        params.insert("charset".into(), "utf-8".into());
        params.insert("version".into(), "1.0".into());

        let sign_content = alipay_openapi_request_sign_content(&params);
        assert_eq!(
            sign_content,
            "app_id=2021005193647715&charset=utf-8&method=alipay.system.oauth.token&sign_type=RSA2&version=1.0"
        );
    }

    #[tokio::test]
    async fn test_alipay_upstream_bridge_sqlite_persistence_fail_closed_and_terminal_statuses() {
        use axum::body::to_bytes;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let start_seq = Arc::new(AtomicUsize::new(0));
        let ok_poll_hits = Arc::new(AtomicUsize::new(0));
        let start_seq_srv = start_seq.clone();
        let ok_poll_hits_srv = ok_poll_hits.clone();

        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let start_seq_srv = start_seq_srv.clone();
                let ok_poll_hits_srv = ok_poll_hits_srv.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");

                    let (status_line, body) = if first_line.starts_with("POST /api/auth/oauth/start") {
                        match start_seq_srv.fetch_add(1, Ordering::SeqCst) {
                            0 => (
                                "HTTP/1.1 200 OK",
                                r#"{"attemptId":"up_ok_1","authorizationUrl":"https://api.ombhrum.com/api/internal/auth-provider/alipay/authorize?state=fbs_0123456789abcdef0123456789abcdef"}"#,
                            ),
                            1 => (
                                "HTTP/1.1 200 OK",
                                r#"{"attemptId":"up_fail_2","authorizationUrl":"https://api.ombhrum.com/api/internal/auth-provider/alipay/authorize?state=fbs_11111111111111111111111111111111"}"#,
                            ),
                            2 => (
                                "HTTP/1.1 200 OK",
                                r#"{"attemptId":"up_cancel_3","authorizationUrl":"https://api.ombhrum.com/api/internal/auth-provider/alipay/authorize?state=fbs_22222222222222222222222222222222"}"#,
                            ),
                            _ => (
                                "HTTP/1.1 502 Bad Gateway",
                                r#"{"error":"upstream_down"}"#,
                            ),
                        }
                    } else if first_line.starts_with("GET /api/auth/oauth/attempts/up_ok_1") {
                        let hit = ok_poll_hits_srv.fetch_add(1, Ordering::SeqCst);
                        // Add a tiny delay on the first poll to exercise concurrent poll serialization
                        tokio::time::sleep(std::time::Duration::from_millis(40)).await;
                        if hit == 0 {
                            (
                                "HTTP/1.1 200 OK",
                                r#"{"status":"completed","session":{"user":{"alipayProviderSubject":"2088102199990001","alipayNickname":"测试行者"}}}"#,
                            )
                        } else {
                            (
                                "HTTP/1.1 410 Gone",
                                r#"{"error":"oauth_session_already_delivered"}"#,
                            )
                        }
                    } else if first_line.starts_with("GET /api/auth/oauth/attempts/up_fail_2") {
                        (
                            "HTTP/1.1 200 OK",
                            r#"{"status":"failed","message":"身份验证失败，请返回 Fabushi 重试"}"#,
                        )
                    } else if first_line.starts_with("GET /api/auth/oauth/attempts/up_cancel_3") {
                        (
                            "HTTP/1.1 200 OK",
                            r#"{"status":"cancelled"}"#,
                        )
                    } else {
                        ("HTTP/1.1 404 Not Found", r#"{"error":"not_found"}"#)
                    };

                    let resp = format!(
                        "{status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                    let _ = stream.flush().await;
                });
            }
        });

        let gateway_base = format!("http://{}", addr);
        let _guard = AlipayEnvGuard::new(&[
            ("GPUI_ENABLE_CLOUD_BRIDGE", Some("1")),
            ("FABUSHI_CLOUD_GATEWAY_URL", Some(&gateway_base)),
            ("FABUSHI_ALIPAY_OAUTH_REDIRECT_URI", None),
        ]);

        let dir = tempfile::Builder::new()
            .prefix("gpui_alipay_bridge_")
            .tempdir()
            .expect("tempdir");
        let mut cfg = ServerConfig::default();
        cfg.database_url = format!("sqlite://{}", dir.path().join("alipay.db").display());
        cfg.media_storage_path = dir.path().join("media").to_string_lossy().into_owned();
        std::fs::create_dir_all(&cfg.media_storage_path).unwrap();

        let state = Arc::new(AppState::new(cfg));
        let app = build_router_with_state(state.clone());

        // Case A: Start -> evict RAM map -> concurrent polls recover link from SQLite and hit upstream once
        let start_ok = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/auth/alipay/start")
                    .header("content-type", "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(start_ok.status(), StatusCode::OK);
        let start_ok_json: Value = serde_json::from_slice(
            &to_bytes(start_ok.into_body(), usize::MAX).await.unwrap(),
        )
        .unwrap();
        let attempt_ok = start_ok_json["attempt_id"].as_str().unwrap().to_string();
        let auth_url_ok = start_ok_json["auth_url"].as_str().unwrap();
        assert!(auth_url_ok.contains("state=fbs_0123456789abcdef0123456789abcdef"));
        assert!(auth_url_ok.contains("api%2Fauth%2Foauth%2Fcallback"));
        assert!(!auth_url_ok.contains("api%2Fauth%2Falipay%2Fcallback"));
        assert!(
            auth_url_ok.find("state=").unwrap() < auth_url_ok.find("redirect_uri=").unwrap()
        );

        // Simulate server restart / RAM map eviction — SQLite table must still resolve upstream link.
        state.alipay_upstream_attempts.write().clear();

        let poll_uri = format!("/api/v1/auth/alipay/poll/{}", attempt_ok);
        let (p1, p2) = tokio::join!(
            app.clone().oneshot(
                Request::builder()
                    .method("GET")
                    .uri(&poll_uri)
                    .body(Body::empty())
                    .unwrap(),
            ),
            app.clone().oneshot(
                Request::builder()
                    .method("GET")
                    .uri(&poll_uri)
                    .body(Body::empty())
                    .unwrap(),
            ),
        );
        let r1 = p1.unwrap();
        let r2 = p2.unwrap();
        assert_eq!(
            ok_poll_hits.load(Ordering::SeqCst),
            1,
            "per-attempt lock must prevent concurrent polls from hitting upstream twice"
        );
        let statuses = [r1.status(), r2.status()];
        assert!(
            statuses.contains(&StatusCode::OK) && statuses.contains(&StatusCode::GONE),
            "expected one 200 OK delivery and one 410 GONE already-delivered, got: {:?}",
            statuses
        );
        let winner_body = if r1.status() == StatusCode::OK {
            to_bytes(r1.into_body(), usize::MAX).await.unwrap()
        } else {
            to_bytes(r2.into_body(), usize::MAX).await.unwrap()
        };
        let winner_json: Value = serde_json::from_slice(&winner_body).unwrap();
        assert_eq!(winner_json["status"], "completed");
        assert!(winner_json["token"].as_str().unwrap().len() > 10);

        // Case B: Upstream returns failed -> local poll surfaces failed + message immediately
        let start_fail = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/auth/alipay/start")
                    .header("content-type", "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(start_fail.status(), StatusCode::OK);
        let attempt_fail = serde_json::from_slice::<Value>(
            &to_bytes(start_fail.into_body(), usize::MAX).await.unwrap(),
        )
        .unwrap()["attempt_id"]
            .as_str()
            .unwrap()
            .to_string();

        let poll_fail = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!("/api/v1/auth/alipay/poll/{}", attempt_fail))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(poll_fail.status(), StatusCode::OK);
        let poll_fail_json: Value = serde_json::from_slice(
            &to_bytes(poll_fail.into_body(), usize::MAX).await.unwrap(),
        )
        .unwrap();
        assert_eq!(poll_fail_json["status"], "failed");
        assert_eq!(
            poll_fail_json["message"],
            "身份验证失败，请返回 Fabushi 重试"
        );

        // Case C: Upstream returns cancelled -> local poll surfaces cancelled immediately
        let start_cancel = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/auth/alipay/start")
                    .header("content-type", "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(start_cancel.status(), StatusCode::OK);
        let attempt_cancel = serde_json::from_slice::<Value>(
            &to_bytes(start_cancel.into_body(), usize::MAX).await.unwrap(),
        )
        .unwrap()["attempt_id"]
            .as_str()
            .unwrap()
            .to_string();

        let poll_cancel = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!("/api/v1/auth/alipay/poll/{}", attempt_cancel))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(poll_cancel.status(), StatusCode::OK);
        let poll_cancel_json: Value = serde_json::from_slice(
            &to_bytes(poll_cancel.into_body(), usize::MAX).await.unwrap(),
        )
        .unwrap();
        assert_eq!(poll_cancel_json["status"], "cancelled");

        // Case D: Upstream start returns 502 -> fail closed with 503 instead of unregistered local fbs_ state
        let start_err = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/auth/alipay/start")
                    .header("content-type", "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(start_err.status(), StatusCode::SERVICE_UNAVAILABLE);
        let start_err_json: Value = serde_json::from_slice(
            &to_bytes(start_err.into_body(), usize::MAX).await.unwrap(),
        )
        .unwrap();
        assert_eq!(start_err_json["error"], "alipay_upstream_unavailable");

        let login_url_err = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/auth/alipay/login-url?platform=cli")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(login_url_err.status(), StatusCode::SERVICE_UNAVAILABLE);
    }
}
