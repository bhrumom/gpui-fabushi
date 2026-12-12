use crate::cache::LocalStore;
use crate::client_dispatch::{ClientDomainEvent, apply_ws_frame};
use crate::community_runtime::{CommunityClientFacade, LocalCommunityRuntime};
use crate::config::ClientConfig;
use crate::e2ee::{E2eeManager, E2eeStore};
use crate::media_transfer::{ChunkedTransferManager, FileTransferStore};
use crate::net::{
    AppStoreCatalogResponse, ApproveDeviceSyncRequest, ArchiveLocalBotReplyRequest,
    ArchiveLocalBotReplyResponse, AssistStartRequest, AssistStartResponse, AuthResponse,
    BotComputerProfileDto, BotInlineQueryResponse, CatalogQueryResponse, CatalogRecommendResponse,
    CatalogSortMode, ClientProxyConfig, ComputerListResponse, ComputerNodeDto, ConnectionStatus,
    CreateCreationRequest, CreateCreationReviewRequest, CreationAuditListResponse, CreationKind,
    CreationListResponse, CreationReviewEntryDto, CreationReviewStatus, CreationReviewsResponse,
    CreationSyncResponse, CreationVisibility, DeviceSyncActionResponse, DeviceSyncRequestBody,
    DeviceSyncRequestResponse, DeviceSyncStatusResponse, GameLeaderboardEntryDto,
    GameLeaderboardResponse, HermesApprovalDecisionRequest, HermesApprovalDto,
    HermesCallInviteRequest, HermesCallInviteResponse, HermesClient, HermesCommandDescriptor,
    HermesCommandRequest, HermesCommandResponse, HermesCreateKanbanBoardRequest,
    HermesCreateKanbanCardRequest, HermesCronJobDto, HermesHeartbeatConfigDto, HermesHonchoRequest,
    HermesHonchoStateDto, HermesKanbanBoardDto, HermesKanbanCardDto, HermesMemoryMutationRequest,
    HermesMemoryStateDto, HermesMoveKanbanCardRequest, HermesProviderConfigDto, HermesRichChatDto,
    HermesRichMessageDto, HermesRollbackRequest, HermesRollbackResponse, HermesSaveCronRequest,
    HermesSaveProviderRequest, HermesSaveSkillRequest, HermesSessionBranchRequest,
    HermesSessionDetailDto, HermesSessionDto, HermesSessionExportResponse,
    HermesSessionSearchRequest, HermesSkillDto, HermesSoulDto, HermesStatusDto,
    HermesTalkTurnRequest, HermesTalkTurnResponse, HermesTerminalProcessDto, HermesToolsetDto,
    HermesTurnRequest, HermesTurnResponse, HermesUpdateToolsetsRequest, HermesUsageSummaryDto,
    HttpClient, HttpClientError, MagpieDeleteProviderResponse, MagpieGroupsRequest,
    MagpieGroupsResponse, MagpieImportRequest, MagpieImportResponse, MagpieMaskingConfigDto,
    MagpieMaskingPreviewRequest, MagpieMaskingPreviewResponse, MagpieMaskingUpdateResponse,
    MagpieProbeRequest, MagpieProbeResponse, MagpieRefreshProviderRequest,
    MagpieRefreshProviderResponse, MagpieSaveProviderRequest, MagpieSaveProviderResponse,
    MagpieStateDto, MagpieSubscriptionsScanResponse, McpOAuthGrantsResponse,
    OpenAiChatCompletionsRequest, PendingComputerCommandDto, PendingDeviceSyncListResponse,
    PublicCatalogItemDto, RegisterLocalComputerRequest, RemoteAssistConfigDto,
    RemoteComputerCommandRequest, RemoteComputerCommandResult, RemoteComputerOp,
    RemoteSessionsResponse, ReviewDecisionRequest, SubmitGameScoreRequest, SubmitReviewRequest,
    SubmitReviewResponse, TailnetEngine, TailnetIdentity, TailnetNetMap, TailnetNodeStatus,
    UpdateBotComputerRequest, UpdateComputerPolicyRequest, UpdateCreationRequest,
    UpsertCloudComputerRequest, UpsertCreationStateRequest, UpsertUserVaultItemRequest,
    UpsertUserVaultItemResponse, UserCreationDto, UserCreationStateDto, UserCreationStatesResponse,
    UserVaultEnvelopeResponse, UserVaultKeyEnvelopeDto, UserVaultSyncPullResponse, WsChannel,
    WsTransport,
};
use crate::net::api_computers::RemoteWebRtcSignalRequest;
use crate::net::tailnet::PeerTransportTelemetry;
use crate::outbox::{
    NetworkState, NetworkStatusListener, OutboxStore, OutboxWorker, TokenProvider,
};
use crate::sync::ClientSyncCoordinator;
use gpui_telegram_core::error::Result;
use gpui_telegram_core::types::{ChatId, MessageId, UserId};
use gpui_telegram_proto::message::{MessageContent, MessageItem};
use gpui_telegram_proto::remote_control_contracts::{
    RemoteAssistRespondRequest, RemoteAuditListResponse, RemoteSessionTelemetryDto,
};
use gpui_telegram_proto::ws::{WsClientFrame, WsServerFrame};
use parking_lot::{Mutex, RwLock};
use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::runtime::Runtime;

/// Installs the process-level `rustls` `ring` `CryptoProvider` once if none is installed yet.
///
/// Workspace dependencies compile `rustls 0.23` with both `ring` and `aws-lc-rs` enabled, which
/// causes `rustls::ClientConfig::builder()` (e.g. inside `tokio-tungstenite` for `wss://`) to
/// panic (and abort in release builds) unless a default provider has been explicitly installed.
pub fn ensure_rustls_crypto_provider() {
    static INIT_RUSTLS: std::sync::Once = std::sync::Once::new();
    INIT_RUSTLS.call_once(|| {
        if rustls::crypto::CryptoProvider::get_default().is_none() {
            let _ = rustls::crypto::ring::default_provider().install_default();
        }
    });
}

fn shared_client_runtime() -> Arc<Runtime> {
    static CLIENT_RT: OnceLock<Arc<Runtime>> = OnceLock::new();
    CLIENT_RT
        .get_or_init(|| {
            Arc::new(
                tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(4)
                    .thread_name("gpui-tokio-client")
                    .enable_all()
                    .build()
                    .expect("Failed to initialize shared client Tokio runtime"),
            )
        })
        .clone()
}

pub struct TelegramClient {
    pub config: ClientConfig,
    pub local_store: LocalStore,
    pub sync_coordinator: ClientSyncCoordinator,
    pub http_client: HttpClient,
    pub hermes: HermesClient,
    pub ws_channel: WsChannel,
    pub ws_transport: WsTransport,
    pub tailnet: Arc<TailnetEngine>,
    pub outbox: Arc<OutboxWorker>,
    pub network_listener: Arc<NetworkStatusListener>,
    pub chunked_transfers: Arc<ChunkedTransferManager>,
    pub e2ee: Arc<E2eeManager>,
    community: CommunityClientFacade,
    runtime: Arc<Runtime>,
    auth_session: Arc<RwLock<Option<AuthResponse>>>,
    auth_token: Arc<RwLock<Option<String>>>,
    pending_events: Arc<Mutex<Vec<ClientDomainEvent>>>,
    gap_chats: Arc<Mutex<HashSet<ChatId>>>,
    next_nonce: Arc<AtomicU64>,
    next_client_msg_offset: Arc<AtomicU32>,
    ws_listener_attached: Arc<AtomicBool>,
    session_epoch: Arc<AtomicU64>,
}

impl TelegramClient {
    pub fn new(config: ClientConfig) -> Self {
        Self::try_with_store(config, LocalStore::new())
            .expect("Failed to initialize in-memory TelegramClient")
    }

    pub fn open_with_dir(config: ClientConfig, cache_dir: impl AsRef<Path>) -> Result<Self> {
        let store = LocalStore::open_with_dir(cache_dir)?;
        Self::try_with_store(config, store)
    }

    fn try_with_store(config: ClientConfig, local_store: LocalStore) -> Result<Self> {
        ensure_rustls_crypto_provider();
        let runtime = shared_client_runtime();

        let tailnet_identity = if let Some(dir) = local_store.cache_dir() {
            TailnetIdentity::load_or_create(&dir)
        } else if std::env::var_os("GPUI_TELEGRAM_CONFIG_DIR")
            .and_then(|v| (!v.to_string_lossy().trim().is_empty()).then_some(v))
            .is_some()
        {
            TailnetIdentity::load_or_create(&ClientConfig::get_app_dir())
        } else {
            TailnetIdentity::ephemeral()
        };

        let handle = runtime.handle().clone();
        let http_client = HttpClient::new_with_proxy(
            config.server_url.clone(),
            Duration::from_secs(config.http_timeout_secs),
            Some(handle.clone()),
            config.proxy.clone(),
        );
        let initial_device_id = tailnet_identity.device_id.clone();
        http_client.set_device_id(initial_device_id.clone());
        let tailnet = TailnetEngine::new(tailnet_identity);
        let hermes = HermesClient::new(http_client.clone());
        let ws_channel = WsChannel::new();
        let ws_transport = WsTransport::new_with_runtime(
            config.server_url.clone(),
            ws_channel.clone(),
            Some(handle),
        )
        .with_proxy(config.proxy.clone())
        .with_device_id(Some(initial_device_id));

        let auth_session: Arc<RwLock<Option<AuthResponse>>> = Arc::new(RwLock::new(None));
        let auth_token: Arc<RwLock<Option<String>>> = Arc::new(RwLock::new(None));
        let token_provider: TokenProvider = {
            let tok = Arc::clone(&auth_token);
            let sess = Arc::clone(&auth_session);
            Arc::new(move || {
                tok.read()
                    .clone()
                    .or_else(|| sess.read().as_ref().map(|s| s.token.clone()))
            })
        };
        let device_id_provider = {
            let hc = http_client.clone();
            Arc::new(move || hc.device_id())
        };
        let user_id_provider = {
            let sess = Arc::clone(&auth_session);
            Arc::new(move || sess.read().as_ref().map(|s| s.user_id))
        };

        let sync_coordinator = ClientSyncCoordinator::new();
        let network_listener = NetworkStatusListener::new(NetworkState::Online);
        let session_epoch = Arc::new(AtomicU64::new(0));

        let sqlite_opt = local_store.sqlite_cache();
        let outbox_store = match sqlite_opt.clone() {
            Some(db) => OutboxStore::from_cache(db),
            None => OutboxStore::in_memory().expect("Failed to open in-memory outbox store"),
        };
        let outbox = OutboxWorker::new_with_session_epoch(
            outbox_store,
            Arc::clone(&network_listener),
            http_client.clone(),
            Arc::clone(&token_provider),
            local_store.clone(),
            sync_coordinator.clone(),
            Arc::clone(&session_epoch),
        );

        let transfer_store = match sqlite_opt.clone() {
            Some(db) => FileTransferStore::from_cache(db),
            None => {
                FileTransferStore::in_memory().expect("Failed to open in-memory transfer store")
            }
        };
        let chunked_transfers = ChunkedTransferManager::new_with_session_epoch(
            transfer_store,
            http_client.clone(),
            Arc::clone(&token_provider),
            Arc::clone(&session_epoch),
        );

        let e2ee_store = match sqlite_opt {
            Some(db) => E2eeStore::from_cache(db),
            None => E2eeStore::in_memory(),
        };
        let e2ee = E2eeManager::new_with_session_epoch(
            e2ee_store,
            http_client.clone(),
            token_provider,
            device_id_provider,
            user_id_provider,
            Arc::clone(&session_epoch),
        );

        {
            let outbox_ref = Arc::clone(&outbox);
            let transfers_ref = Arc::clone(&chunked_transfers);
            let e2ee_ref = Arc::clone(&e2ee);
            let sync_ref = sync_coordinator.clone();
            local_store.register_clear_hook(Arc::new(move || {
                outbox_ref.clear_session_state();
                transfers_ref.clear_session_state();
                e2ee_ref.store().clear();
                sync_ref.clear();
            }));
        }

        let local_community = match local_store.cache_dir() {
            Some(dir) => LocalCommunityRuntime::open_in_dir(&dir)?,
            None => LocalCommunityRuntime::open_in_memory()?,
        };
        let community = CommunityClientFacade::new(
            http_client.clone(),
            runtime.handle().clone(),
            Arc::clone(&auth_token),
            Arc::clone(&auth_session),
            Arc::clone(&session_epoch),
            Arc::new(local_community),
        );

        let now_ms = chrono::Utc::now().timestamp_millis().max(1) as u64;
        const LOCAL_CARD_ID_BASE: u64 = 0x7FFF_0000_0000_0000;
        let persisted_max = local_store
            .max_outbox_nonce()
            .max(local_store.max_side_chat_message_id_below(LOCAL_CARD_ID_BASE))
            .max(local_store.max_pending_bot_archive_nonce());
        let safe_max = (i64::MAX as u64).saturating_sub(1_000_000);
        let seed_nonce = now_ms
            .min(safe_max)
            .max(persisted_max.saturating_add(1))
            .min(i64::MAX as u64);

        Ok(Self {
            config,
            local_store,
            sync_coordinator,
            http_client,
            hermes,
            ws_channel,
            ws_transport,
            tailnet,
            outbox,
            network_listener,
            chunked_transfers,
            e2ee,
            community,
            runtime,
            auth_session,
            auth_token,
            pending_events: Arc::new(Mutex::new(Vec::new())),
            gap_chats: Arc::new(Mutex::new(HashSet::new())),
            next_nonce: Arc::new(AtomicU64::new(seed_nonce)),
            next_client_msg_offset: Arc::new(AtomicU32::new(1)),
            ws_listener_attached: Arc::new(AtomicBool::new(false)),
            session_epoch,
        })
    }

    pub fn new_with_url(server_url: String) -> Self {
        let config = ClientConfig {
            server_url,
            ..Default::default()
        };
        Self::new(config)
    }

    pub fn runtime(&self) -> &Arc<Runtime> {
        &self.runtime
    }

    pub fn outbox_worker(&self) -> &Arc<OutboxWorker> {
        &self.outbox
    }

    pub fn e2ee_manager(&self) -> &Arc<E2eeManager> {
        &self.e2ee
    }

    pub fn apply_proxy(
        &self,
        proxy: Option<ClientProxyConfig>,
    ) -> std::result::Result<(), HttpClientError> {
        self.http_client.set_proxy(proxy.clone())?;
        self.ws_transport.set_proxy(proxy);
        Ok(())
    }

    pub fn device_id(&self) -> String {
        self.http_client.device_id()
    }

    pub fn set_device_id(&self, id: impl Into<String>) {
        let trimmed = id.into().trim().to_string();
        if !trimmed.is_empty() {
            self.http_client.set_device_id(&trimmed);
            self.ws_transport.set_device_id(Some(trimmed.clone()));
            self.tailnet.set_device_id_override(Some(trimmed));
        }
    }

    pub fn bind_persistent_identity_dir(&self, dir: impl AsRef<Path>) {
        let prev_device_id = self.device_id();
        let was_running = self.tailnet.is_running();
        let id = TailnetIdentity::load_or_create(dir.as_ref());
        let next_device_id = id.device_id.clone();
        self.http_client.set_device_id(next_device_id.clone());
        self.ws_transport.set_device_id(Some(next_device_id.clone()));
        self.tailnet.bind_identity(id);
        if was_running && prev_device_id != next_device_id {
            self.tailnet.stop();
            self.start_tailnet_mesh();
        }
    }

    pub fn start_tailnet_mesh(&self) {
        let Some((expected_epoch, token, user_id)) = self.snapshot_pinned_tailnet_session() else {
            return;
        };
        self.tailnet.start_if(
            self.config.server_url.clone(),
            token.clone(),
            user_id,
            self.http_client.clone(),
            self.runtime.handle().clone(),
            || self.ensure_pinned_session(expected_epoch, &token).is_ok(),
        );
    }

    pub fn stop_tailnet_mesh(&self) {
        self.tailnet.stop();
    }

    pub fn tailnet_status(&self) -> TailnetNodeStatus {
        self.tailnet.status()
    }

    pub fn tailnet_peer_telemetry(&self, node_id: &str) -> Option<PeerTransportTelemetry> {
        self.tailnet.peer_transport_telemetry(node_id)
    }

    pub fn set_tailnet_stun_servers(&self, servers: Vec<String>) {
        self.tailnet.set_stun_servers(servers);
    }

    pub fn tailnet_pending_approvals(&self) -> Vec<PendingComputerCommandDto> {
        self.tailnet.pending_approvals()
    }

    pub fn decide_tailnet_approval_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        command_id: &str,
        approved: bool,
    ) -> Option<std::result::Result<(), String>> {
        if let Err(e) = self.ensure_pinned_session(expected_epoch, token) {
            return Some(Err(e.to_string()));
        }
        self.tailnet.decide_approval(command_id, approved)
    }

    fn block_on_http<F, T>(&self, fut: F) -> Result<T>
    where
        F: std::future::Future<Output = std::result::Result<T, HttpClientError>> + Send,
        T: Send,
    {
        let res = if tokio::runtime::Handle::try_current().is_ok() {
            let runtime = Arc::clone(&self.runtime);
            std::thread::scope(|scope| scope.spawn(move || runtime.block_on(fut)).join()).map_err(
                |_| {
                    gpui_telegram_core::error::TelegramError::Internal(
                        "Client runtime scope thread panicked".to_string(),
                    )
                },
            )?
        } else {
            self.runtime.block_on(fut)
        };
        res.map_err(Into::into)
    }

    pub fn status(&self) -> ConnectionStatus {
        self.ws_transport.status()
    }

    pub fn is_connected(&self) -> bool {
        self.ws_transport.is_connected()
    }

    pub fn session_epoch(&self) -> u64 {
        self.session_epoch.load(Ordering::SeqCst)
    }

    pub fn bump_session_epoch(&self) -> u64 {
        self.session_epoch.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn is_same_session_epoch(&self, expected_epoch: u64) -> bool {
        self.session_epoch.load(Ordering::SeqCst) == expected_epoch
    }

    pub fn snapshot_pinned_session(&self) -> std::result::Result<(u64, String), HttpClientError> {
        let tok = self.auth_token.read();
        let sess = self.auth_session.read();
        let epoch = self.session_epoch.load(Ordering::SeqCst);
        let token = tok
            .clone()
            .or_else(|| sess.as_ref().map(|s| s.token.clone()))
            .filter(|t| !t.trim().is_empty())
            .ok_or_else(|| HttpClientError::Unauthorized("No active session token".to_string()))?;
        Ok((epoch, token))
    }

    fn snapshot_pinned_tailnet_session(&self) -> Option<(u64, String, Option<u64>)> {
        let tok = self.auth_token.read();
        let sess = self.auth_session.read();
        let epoch = self.session_epoch.load(Ordering::SeqCst);
        let token = tok
            .clone()
            .or_else(|| sess.as_ref().map(|s| s.token.clone()))
            .filter(|t| !t.trim().is_empty())?;
        let user_id = sess.as_ref().map(|s| s.user_id);
        Some((epoch, token, user_id))
    }

    pub fn ensure_pinned_session(
        &self,
        expected_epoch: u64,
        expected_token: &str,
    ) -> std::result::Result<(), HttpClientError> {
        if expected_token.trim().is_empty() {
            return Err(HttpClientError::Unauthorized(
                "Session changed before pinned request".to_string(),
            ));
        }
        let tok = self.auth_token.read();
        let sess = self.auth_session.read();
        if self.session_epoch.load(Ordering::SeqCst) != expected_epoch {
            return Err(HttpClientError::Unauthorized(
                "Session changed before pinned request".to_string(),
            ));
        }
        let cur = tok
            .as_deref()
            .or_else(|| sess.as_ref().map(|s| s.token.as_str()));
        if cur.is_some_and(|t| !t.trim().is_empty() && t != expected_token) {
            return Err(HttpClientError::Unauthorized(
                "Session token changed before pinned request".to_string(),
            ));
        }
        Ok(())
    }

    pub fn set_auth_session(&self, session: AuthResponse) {
        let (prev_user_id, prev_token) = {
            let tok_guard = self.auth_token.read();
            let sess_guard = self.auth_session.read();
            let uid = sess_guard.as_ref().map(|s| s.user_id);
            let tok = tok_guard
                .clone()
                .or_else(|| sess_guard.as_ref().map(|s| s.token.clone()));
            (uid, tok)
        };
        let is_user_switch =
            prev_user_id.is_some_and(|prev| prev != session.user_id && session.user_id > 0);
        let changed = prev_user_id != Some(session.user_id)
            || prev_token.as_deref() != Some(session.token.as_str());
        if is_user_switch {
            self.clear_session();
        } else if changed {
            self.bump_session_epoch();
        }
        self.local_store
            .bind_account_scope(&self.config.server_url, session.user_id);
        self.community.bind_account_scope(
            session.user_id,
            &session.username,
            session.first_name.as_deref(),
        );
        {
            let mut tok_guard = self.auth_token.write();
            let mut sess_guard = self.auth_session.write();
            let cur_uid = sess_guard.as_ref().map(|s| s.user_id);
            let cur_tok = tok_guard
                .as_deref()
                .or_else(|| sess_guard.as_ref().map(|s| s.token.as_str()));
            if !is_user_switch
                && !changed
                && (cur_uid != Some(session.user_id) || cur_tok != Some(session.token.as_str()))
            {
                self.bump_session_epoch();
            }
            *tok_guard = Some(session.token.clone());
            *sess_guard = Some(session.clone());
            self.ws_transport.set_token(Some(session.token));
        }
        self.outbox.start(self.runtime.handle());
    }

    pub fn update_auth_profile(
        &self,
        expected_user_id: u64,
        username: String,
        first_name: Option<String>,
        created_at: Option<String>,
        expires_at: Option<String>,
    ) {
        let mut sess_guard = self.auth_session.write();
        if let Some(ref mut sess) = *sess_guard {
            if sess.user_id == expected_user_id {
                if !username.trim().is_empty() {
                    sess.username = username;
                }
                if first_name.is_some() {
                    sess.first_name = first_name;
                }
                if created_at.is_some() {
                    sess.created_at = created_at;
                }
                if expires_at.is_some() {
                    sess.expires_at = expires_at;
                }
            }
        }
    }

    pub fn set_token(&self, token: Option<String>) {
        let mut tok_guard = self.auth_token.write();
        let sess_guard = self.auth_session.read();
        let prev = tok_guard
            .as_deref()
            .or_else(|| sess_guard.as_ref().map(|s| s.token.as_str()));
        if prev != token.as_deref() {
            self.bump_session_epoch();
        }
        *tok_guard = token;
        let effective_token = tok_guard
            .clone()
            .or_else(|| sess_guard.as_ref().map(|s| s.token.clone()));
        self.ws_transport.set_token(effective_token);
    }

    pub fn token(&self) -> Option<String> {
        self.auth_token
            .read()
            .clone()
            .or_else(|| self.auth_session.read().as_ref().map(|s| s.token.clone()))
    }

    pub fn current_auth_session(&self) -> Option<AuthResponse> {
        self.auth_session.read().clone()
    }

    pub fn current_user_id(&self) -> Option<u64> {
        self.auth_session.read().as_ref().map(|s| s.user_id)
    }

    pub fn clear_session(&self) {
        {
            let mut tok_guard = self.auth_token.write();
            let mut sess_guard = self.auth_session.write();
            self.bump_session_epoch();
            *tok_guard = None;
            *sess_guard = None;
            self.ws_transport.set_token(None);
        }
        self.outbox.clear_session_state();
        self.chunked_transfers.clear_session_state();
        self.community.clear_session_state();
        self.e2ee.store().clear();
        self.sync_coordinator.clear();
        self.pending_events.lock().clear();
        self.gap_chats.lock().clear();
        self.ws_channel.reset();
        self.ws_transport.stop();
        self.stop_tailnet_mesh();
    }

    pub(crate) fn require_token(&self) -> std::result::Result<String, HttpClientError> {
        self.token()
            .filter(|t| !t.trim().is_empty())
            .ok_or_else(|| HttpClientError::Unauthorized("No active session token".to_string()))
    }

    pub fn connect_ws(&self) {
        if !self.ws_listener_attached.swap(true, Ordering::SeqCst) {
            self.network_listener
                .attach_ws_status(self.ws_transport.subscribe_status(), self.runtime.handle());
        }
        self.outbox.start(self.runtime.handle());
        self.ws_transport.start();
    }

    pub fn disconnect_ws(&self) {
        self.ws_transport.stop();
    }

    pub fn send_ws_frame(&self, frame: WsClientFrame) -> bool {
        self.ws_channel.send(frame)
    }

    pub fn next_client_nonce(&self) -> u64 {
        self.next_nonce.fetch_add(1, Ordering::Relaxed)
    }

    pub(crate) fn next_provisional_msg_id(&self) -> MessageId {
        let offset = self.next_client_msg_offset.fetch_add(1, Ordering::Relaxed);
        gpui_telegram_core::types::MsgId::generate_client(offset)
    }

    pub fn get_messages(&self, chat_id: ChatId) -> Result<Vec<MessageItem>> {
        self.local_store.get_messages(chat_id)
    }

    fn handle_e2ee_side_effects(&self, events: &[ClientDomainEvent]) {
        for ev in events {
            if let ClientDomainEvent::NewMessage(msg) = ev {
                if let MessageContent::Encrypted(ref env) = msg.content {
                    if matches!(
                        env.kind,
                        gpui_telegram_proto::e2ee::EncryptedPayloadKind::SenderKeyDistribution { .. }
                    ) {
                        let _ = self.e2ee.decrypt_envelope(env);
                    }
                }
            }
        }
    }

    pub fn process_ws_frame(&self, frame: WsServerFrame) -> Vec<ClientDomainEvent> {
        let mut events = Vec::new();
        let viewer = self.current_user_id().map(UserId);
        let gaps = apply_ws_frame(
            &self.local_store,
            &self.sync_coordinator,
            viewer,
            frame,
            &mut events,
        );
        self.handle_e2ee_side_effects(&events);
        if !gaps.is_empty() {
            self.gap_chats.lock().extend(gaps);
        }
        if !events.is_empty() {
            self.pending_events.lock().extend(events.iter().cloned());
        }
        events
    }

    pub fn poll_events(&self) -> Vec<ClientDomainEvent> {
        let viewer = self.current_user_id().map(UserId);
        while let Some(frame) = self.ws_channel.try_recv() {
            let mut batch = Vec::new();
            let gaps = apply_ws_frame(
                &self.local_store,
                &self.sync_coordinator,
                viewer,
                frame,
                &mut batch,
            );
            self.handle_e2ee_side_effects(&batch);
            if !gaps.is_empty() {
                self.gap_chats.lock().extend(gaps);
            }
            if !batch.is_empty() {
                self.pending_events.lock().extend(batch);
            }
        }
        std::mem::take(&mut *self.pending_events.lock())
    }

    pub fn hermes(&self) -> &HermesClient {
        &self.hermes
    }

    pub fn community(&self) -> &CommunityClientFacade {
        &self.community
    }

    pub fn hermes_status(
        &self,
    ) -> impl std::future::Future<Output = std::result::Result<HermesStatusDto, HttpClientError>>
    + Send
    + '_ {
        self.hermes_status_for_bot(None)
    }

    pub fn hermes_status_for_bot(
        &self,
        bot_id: Option<u64>,
    ) -> impl std::future::Future<Output = std::result::Result<HermesStatusDto, HttpClientError>>
    + Send
    + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.hermes.status_for_bot(&token, bot_id).await
        }
    }

    pub fn hermes_kanban_boards(
        &self,
    ) -> impl std::future::Future<
        Output = std::result::Result<Vec<HermesKanbanBoardDto>, HttpClientError>,
    > + Send
    + '_ {
        self.hermes_kanban_boards_for_bot(None)
    }

    pub fn hermes_kanban_boards_for_bot(
        &self,
        bot_id: Option<u64>,
    ) -> impl std::future::Future<
        Output = std::result::Result<Vec<HermesKanbanBoardDto>, HttpClientError>,
    > + Send
    + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.hermes.kanban_boards_for_bot(&token, bot_id).await
        }
    }

    pub fn hermes_talk_turn<'a>(
        &'a self,
        req: &'a HermesTalkTurnRequest,
    ) -> impl std::future::Future<
        Output = std::result::Result<HermesTalkTurnResponse, HttpClientError>,
    > + Send
    + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.hermes_talk_turn_with_token(&token, expected_epoch, req)
                .await
        }
    }

    pub async fn hermes_talk_turn_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        req: &HermesTalkTurnRequest,
    ) -> std::result::Result<HermesTalkTurnResponse, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.hermes.talk_turn(token, req).await
    }

    pub fn hermes_call_invite<'a>(
        &'a self,
        req: &'a HermesCallInviteRequest,
    ) -> impl std::future::Future<
        Output = std::result::Result<HermesCallInviteResponse, HttpClientError>,
    > + Send
    + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.hermes_call_invite_with_token(&token, expected_epoch, req)
                .await
        }
    }

    pub async fn hermes_call_invite_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        req: &HermesCallInviteRequest,
    ) -> std::result::Result<HermesCallInviteResponse, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.hermes.call_invite(token, req).await
    }

    pub async fn hermes_messages_history_rich_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        chat_id: i64,
        limit: Option<usize>,
    ) -> std::result::Result<Vec<HermesRichMessageDto>, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.hermes
            .messages_history_rich(token, chat_id, limit)
            .await
    }

    pub async fn hermes_magpie_state_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
    ) -> std::result::Result<MagpieStateDto, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.hermes.magpie_state(token).await
    }

    pub async fn hermes_magpie_save_provider_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        req: &MagpieSaveProviderRequest,
    ) -> std::result::Result<MagpieSaveProviderResponse, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.hermes.magpie_save_provider(token, req).await
    }

    pub async fn hermes_magpie_delete_provider_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        provider_id: &str,
    ) -> std::result::Result<MagpieDeleteProviderResponse, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.hermes.magpie_delete_provider(token, provider_id).await
    }

    pub async fn hermes_magpie_probe_provider_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        provider_id: &str,
        req: Option<&MagpieProbeRequest>,
    ) -> std::result::Result<MagpieProbeResponse, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.hermes
            .magpie_probe_provider(token, provider_id, req)
            .await
    }

    pub async fn hermes_magpie_refresh_provider_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        provider_id: &str,
        req: Option<&MagpieRefreshProviderRequest>,
    ) -> std::result::Result<MagpieRefreshProviderResponse, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.hermes
            .magpie_refresh_provider(token, provider_id, req)
            .await
    }

    pub async fn hermes_magpie_scan_subscriptions_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
    ) -> std::result::Result<MagpieSubscriptionsScanResponse, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.hermes.magpie_scan_subscriptions(token).await
    }

    pub async fn hermes_magpie_upsert_group_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        req: &MagpieGroupsRequest,
    ) -> std::result::Result<MagpieGroupsResponse, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.hermes.magpie_upsert_group(token, req).await
    }

    pub async fn hermes_magpie_delete_group_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        group_id: &str,
    ) -> std::result::Result<MagpieGroupsResponse, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.hermes.magpie_delete_group(token, group_id).await
    }

    pub async fn fabushi_feed_generate_with_active_token(
        &self,
        req: &gpui_telegram_proto::fabushi_harness_contracts::FabushiFeedGenerateRequest,
    ) -> std::result::Result<
        gpui_telegram_proto::fabushi_harness_contracts::FabushiFeedGenerateResponse,
        HttpClientError,
    > {
        let token = self.token().ok_or_else(|| {
            HttpClientError::Unauthorized("Not signed in to Fabushi server".to_string())
        })?;
        self.hermes.fabushi_feed_generate(&token, req).await
    }

    pub async fn fabushi_feed_update_brief_with_active_token(
        &self,
        req: &gpui_telegram_proto::fabushi_harness_contracts::FabushiFeedUpdateBriefRequest,
    ) -> std::result::Result<
        gpui_telegram_proto::fabushi_harness_contracts::FabushiFeedUpdateBriefResponse,
        HttpClientError,
    > {
        let token = self.token().ok_or_else(|| {
            HttpClientError::Unauthorized("Not signed in to Fabushi server".to_string())
        })?;
        self.hermes.fabushi_feed_update_brief(&token, req).await
    }

    pub async fn fabushi_feed_toggle_bookmark_with_active_token(
        &self,
        post_id: &str,
    ) -> std::result::Result<
        gpui_telegram_proto::fabushi_harness_contracts::FabushiFeedPostDto,
        HttpClientError,
    > {
        let token = self.token().ok_or_else(|| {
            HttpClientError::Unauthorized("Not signed in to Fabushi server".to_string())
        })?;
        self.hermes
            .fabushi_feed_toggle_bookmark(&token, post_id)
            .await
    }

    pub async fn fabushi_feed_toggle_repost_with_active_token(
        &self,
        post_id: &str,
    ) -> std::result::Result<
        gpui_telegram_proto::fabushi_harness_contracts::FabushiFeedPostDto,
        HttpClientError,
    > {
        let token = self.token().ok_or_else(|| {
            HttpClientError::Unauthorized("Not signed in to Fabushi server".to_string())
        })?;
        self.hermes
            .fabushi_feed_toggle_repost(&token, post_id)
            .await
    }

    pub async fn fabushi_feed_dismiss_with_active_token(
        &self,
        post_id: &str,
    ) -> std::result::Result<
        gpui_telegram_proto::fabushi_harness_contracts::FabushiFeedPostDto,
        HttpClientError,
    > {
        let token = self.token().ok_or_else(|| {
            HttpClientError::Unauthorized("Not signed in to Fabushi server".to_string())
        })?;
        self.hermes.fabushi_feed_dismiss(&token, post_id).await
    }

    pub async fn fabushi_feed_dismiss(
        &self,
        post_id: &str,
    ) -> std::result::Result<
        gpui_telegram_proto::fabushi_harness_contracts::FabushiFeedPostDto,
        HttpClientError,
    > {
        self.fabushi_feed_dismiss_with_active_token(post_id).await
    }

    pub fn moments(&self) -> crate::net::MomentsClient {
        crate::net::MomentsClient::new(self.http_client.clone())
    }

    pub async fn fabushi_moments_list_with_active_token(
        &self,
        author_id: Option<&str>,
        limit: Option<usize>,
    ) -> std::result::Result<
        gpui_telegram_proto::fabushi_moments_contracts::FabushiMomentsListResponse,
        String,
    > {
        let token = self
            .token()
            .ok_or_else(|| "Not signed in to Fabushi server".to_string())?;
        self.moments()
            .list_moments(&token, author_id, None, limit)
            .await
            .map_err(|e| e.to_string())
    }

    pub async fn fabushi_moments_publish_with_active_token(
        &self,
        req: &gpui_telegram_proto::fabushi_moments_contracts::FabushiMomentPublishRequest,
    ) -> std::result::Result<
        gpui_telegram_proto::fabushi_moments_contracts::FabushiMomentPublishResponse,
        String,
    > {
        self.fabushi_moments_publish_with_id_with_active_token(None, req)
            .await
    }

    pub async fn fabushi_moments_publish_with_id_with_active_token(
        &self,
        moment_id: Option<&str>,
        req: &gpui_telegram_proto::fabushi_moments_contracts::FabushiMomentPublishRequest,
    ) -> std::result::Result<
        gpui_telegram_proto::fabushi_moments_contracts::FabushiMomentPublishResponse,
        String,
    > {
        let token = self
            .token()
            .ok_or_else(|| "Not signed in to Fabushi server".to_string())?;
        self.moments()
            .publish_moment_with_id(&token, moment_id, req)
            .await
            .map_err(|e| e.to_string())
    }

    pub async fn fabushi_moments_delete_with_active_token(
        &self,
        post_id: &str,
    ) -> std::result::Result<
        gpui_telegram_proto::fabushi_moments_contracts::FabushiMomentDeleteResponse,
        String,
    > {
        let token = self
            .token()
            .ok_or_else(|| "Not signed in to Fabushi server".to_string())?;
        self.moments()
            .delete_moment(&token, post_id)
            .await
            .map_err(|e| e.to_string())
    }

    pub async fn fabushi_moments_toggle_like_with_active_token(
        &self,
        post_id: &str,
        req: &gpui_telegram_proto::fabushi_moments_contracts::FabushiMomentToggleLikeRequest,
    ) -> std::result::Result<
        gpui_telegram_proto::fabushi_moments_contracts::FabushiMomentToggleLikeResponse,
        String,
    > {
        let token = self
            .token()
            .ok_or_else(|| "Not signed in to Fabushi server".to_string())?;
        self.moments()
            .toggle_like(&token, post_id, req)
            .await
            .map_err(|e| e.to_string())
    }

    pub async fn fabushi_moments_add_comment_with_active_token(
        &self,
        post_id: &str,
        req: &gpui_telegram_proto::fabushi_moments_contracts::FabushiMomentAddCommentRequest,
    ) -> std::result::Result<
        gpui_telegram_proto::fabushi_moments_contracts::FabushiMomentAddCommentResponse,
        String,
    > {
        let token = self
            .token()
            .ok_or_else(|| "Not signed in to Fabushi server".to_string())?;
        self.moments()
            .add_comment(&token, post_id, req)
            .await
            .map_err(|e| e.to_string())
    }

    pub async fn fabushi_moments_delete_comment_with_active_token(
        &self,
        post_id: &str,
        comment_id: &str,
    ) -> std::result::Result<
        gpui_telegram_proto::fabushi_moments_contracts::FabushiMomentDeleteResponse,
        String,
    > {
        let token = self
            .token()
            .ok_or_else(|| "Not signed in to Fabushi server".to_string())?;
        self.moments()
            .delete_comment(&token, post_id, comment_id)
            .await
            .map_err(|e| e.to_string())
    }

    pub async fn fabushi_moments_get_profile_with_active_token(
        &self,
        actor_id: Option<&str>,
    ) -> std::result::Result<
        gpui_telegram_proto::fabushi_moments_contracts::FabushiMomentProfileResponse,
        String,
    > {
        let token = self
            .token()
            .ok_or_else(|| "Not signed in to Fabushi server".to_string())?;
        self.moments()
            .get_profile(&token, actor_id)
            .await
            .map_err(|e| e.to_string())
    }

    pub async fn fabushi_moments_update_profile_with_active_token(
        &self,
        req: &gpui_telegram_proto::fabushi_moments_contracts::FabushiMomentProfileUpdateRequest,
    ) -> std::result::Result<
        gpui_telegram_proto::fabushi_moments_contracts::FabushiMomentProfileResponse,
        String,
    > {
        let token = self
            .token()
            .ok_or_else(|| "Not signed in to Fabushi server".to_string())?;
        self.moments()
            .update_profile(&token, req)
            .await
            .map_err(|e| e.to_string())
    }

    pub async fn fabushi_moments_list_ranked_with_active_token(
        &self,
        author_id: Option<&str>,
        limit: Option<usize>,
        mode: Option<gpui_telegram_proto::fabushi_moments_contracts::FabushiMomentRankModeDto>,
    ) -> std::result::Result<
        gpui_telegram_proto::fabushi_moments_contracts::FabushiMomentsListResponse,
        String,
    > {
        let token = self
            .token()
            .ok_or_else(|| "Not signed in to Fabushi server".to_string())?;
        self.moments()
            .list_moments_ranked(&token, author_id, None, limit, mode)
            .await
            .map_err(|e| e.to_string())
    }

    pub async fn fabushi_moments_submit_feedback_with_active_token(
        &self,
        post_id: &str,
        req: &gpui_telegram_proto::fabushi_moments_contracts::FabushiMomentFeedbackRequest,
    ) -> std::result::Result<
        gpui_telegram_proto::fabushi_moments_contracts::FabushiMomentFeedbackResponse,
        String,
    > {
        let token = self
            .token()
            .ok_or_else(|| "Not signed in to Fabushi server".to_string())?;
        self.moments()
            .submit_moment_feedback(&token, post_id, req)
            .await
            .map_err(|e| e.to_string())
    }

    pub async fn fabushi_moments_get_recommendation_profile_with_active_token(
        &self,
    ) -> std::result::Result<
        gpui_telegram_proto::fabushi_moments_contracts::FabushiMomentProfileSummaryDto,
        String,
    > {
        let token = self
            .token()
            .ok_or_else(|| "Not signed in to Fabushi server".to_string())?;
        self.moments()
            .get_moment_recommendation_profile(&token)
            .await
            .map_err(|e| e.to_string())
    }

    pub fn scenes(&self) -> crate::net::ScenesClient {
        crate::net::ScenesClient::new(self.http_client.clone())
    }

    pub fn shop(&self) -> crate::net::ShopClient {
        crate::net::ShopClient::new(self.http_client.clone())
    }

    pub async fn fabushi_shop_list_goods_with_active_token(
        &self,
        query: &gpui_telegram_proto::fabushi_shop_contracts::ShopGoodsListQuery,
    ) -> std::result::Result<
        gpui_telegram_proto::fabushi_shop_contracts::ShopGoodsListResponse,
        String,
    > {
        let token = self
            .token()
            .filter(|t| !t.trim().is_empty())
            .ok_or_else(|| "Not signed in to Fabushi server".to_string())?;
        self.shop()
            .list_goods(&token, query)
            .await
            .map_err(|e| e.to_string())
    }

    pub async fn fabushi_shop_get_goods_with_active_token(
        &self,
        goods_id: &str,
    ) -> std::result::Result<
        gpui_telegram_proto::fabushi_shop_contracts::ShopGoodsMutationResponse,
        String,
    > {
        let token = self
            .token()
            .filter(|t| !t.trim().is_empty())
            .ok_or_else(|| "Not signed in to Fabushi server".to_string())?;
        self.shop()
            .get_goods(&token, goods_id)
            .await
            .map_err(|e| e.to_string())
    }

    pub async fn fabushi_shop_create_goods_with_active_token(
        &self,
        req: &gpui_telegram_proto::fabushi_shop_contracts::CreateShopGoodsRequest,
    ) -> std::result::Result<
        gpui_telegram_proto::fabushi_shop_contracts::ShopGoodsMutationResponse,
        String,
    > {
        let token = self
            .token()
            .filter(|t| !t.trim().is_empty())
            .ok_or_else(|| "Not signed in to Fabushi server".to_string())?;
        self.shop()
            .create_goods(&token, req)
            .await
            .map_err(|e| e.to_string())
    }

    pub async fn fabushi_shop_update_goods_with_active_token(
        &self,
        goods_id: &str,
        req: &gpui_telegram_proto::fabushi_shop_contracts::UpdateShopGoodsRequest,
    ) -> std::result::Result<
        gpui_telegram_proto::fabushi_shop_contracts::ShopGoodsMutationResponse,
        String,
    > {
        let token = self
            .token()
            .filter(|t| !t.trim().is_empty())
            .ok_or_else(|| "Not signed in to Fabushi server".to_string())?;
        self.shop()
            .update_goods(&token, goods_id, req)
            .await
            .map_err(|e| e.to_string())
    }

    pub async fn fabushi_shop_delete_goods_with_active_token(
        &self,
        goods_id: &str,
    ) -> std::result::Result<
        gpui_telegram_proto::fabushi_shop_contracts::DeleteShopGoodsResponse,
        String,
    > {
        let token = self
            .token()
            .filter(|t| !t.trim().is_empty())
            .ok_or_else(|| "Not signed in to Fabushi server".to_string())?;
        self.shop()
            .delete_goods(&token, goods_id)
            .await
            .map_err(|e| e.to_string())
    }

    pub async fn hermes_magpie_update_masking_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        cfg: &MagpieMaskingConfigDto,
    ) -> std::result::Result<MagpieMaskingUpdateResponse, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.hermes.magpie_update_masking(token, cfg).await
    }

    pub async fn hermes_magpie_preview_masking_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        req: &MagpieMaskingPreviewRequest,
    ) -> std::result::Result<MagpieMaskingPreviewResponse, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.hermes.magpie_preview_masking(token, req).await
    }

    pub async fn hermes_magpie_import_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        req: &MagpieImportRequest,
    ) -> std::result::Result<MagpieImportResponse, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.hermes.magpie_import(token, req).await
    }

    pub fn list_computers(&self) -> Result<ComputerListResponse> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(async move { http.list_computers(&token).await })
    }

    pub fn list_computers_async(
        &self,
    ) -> impl std::future::Future<Output = Result<ComputerListResponse>> + Send + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.list_computers_with_token(&token, expected_epoch).await
        }
    }

    pub fn register_local_computer(
        &self,
        req: &RegisterLocalComputerRequest,
    ) -> Result<ComputerNodeDto> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(async move { http.register_local_computer(&token, req).await })
    }

    pub fn register_current_host_computer(&self) -> Result<ComputerNodeDto> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(async move { http.register_current_host_computer(&token).await })
    }

    pub fn poll_local_computer_commands(&self) -> Result<Vec<PendingComputerCommandDto>> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(async move { http.poll_local_computer_commands(&token).await })
    }

    pub fn process_ready_local_computer_commands(&self) -> Result<Vec<PendingComputerCommandDto>> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(async move { http.process_ready_local_computer_commands(&token).await })
    }

    pub fn approve_computer_command(
        &self,
        command_id: &str,
        approved: bool,
    ) -> Result<PendingComputerCommandDto> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(async move {
            http.approve_computer_command(&token, command_id, approved)
                .await
        })
    }

    pub async fn approve_computer_command_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        command_id: &str,
        approved: bool,
    ) -> Result<PendingComputerCommandDto> {
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self
            .http_client
            .approve_computer_command(token, command_id, approved)
            .await?)
    }

    pub fn complete_computer_command(
        &self,
        command_id: &str,
        result: &RemoteComputerCommandResult,
    ) -> Result<()> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(async move {
            http.complete_computer_command(&token, command_id, result)
                .await
        })
    }

    pub fn upsert_cloud_computer(
        &self,
        req: &UpsertCloudComputerRequest,
    ) -> Result<ComputerNodeDto> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(async move { http.upsert_cloud_computer(&token, req).await })
    }

    pub async fn upsert_cloud_computer_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        req: &UpsertCloudComputerRequest,
    ) -> Result<ComputerNodeDto> {
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self.http_client.upsert_cloud_computer(token, req).await?)
    }

    pub fn upsert_cloud_computer_async<'a>(
        &'a self,
        req: &'a UpsertCloudComputerRequest,
    ) -> impl std::future::Future<Output = Result<ComputerNodeDto>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.upsert_cloud_computer_with_token(&token, expected_epoch, req)
                .await
        }
    }

    pub fn update_computer_policy(
        &self,
        node_id: &str,
        req: &UpdateComputerPolicyRequest,
    ) -> Result<ComputerNodeDto> {
        let (start_epoch, token) = self.snapshot_pinned_session()?;
        let http = self.http_client.clone();
        let updated =
            self.block_on_http(
                async move { http.update_computer_policy(&token, node_id, req).await },
            )?;
        if self.is_same_session_epoch(start_epoch) {
            self.tailnet.sync_node_policy_from_dto(&updated);
        }
        Ok(updated)
    }

    pub async fn update_computer_policy_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        node_id: &str,
        req: &UpdateComputerPolicyRequest,
    ) -> Result<ComputerNodeDto> {
        self.ensure_pinned_session(expected_epoch, token)?;
        let updated = self
            .http_client
            .update_computer_policy(token, node_id, req)
            .await?;
        if self.ensure_pinned_session(expected_epoch, token).is_ok() {
            self.tailnet.sync_node_policy_from_dto(&updated);
        }
        Ok(updated)
    }

    pub async fn register_current_host_computer_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
    ) -> Result<ComputerNodeDto> {
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self
            .http_client
            .register_current_host_computer(token)
            .await?)
    }

    pub async fn process_ready_local_computer_commands_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
    ) -> Result<Vec<PendingComputerCommandDto>> {
        self.ensure_pinned_session(expected_epoch, token)?;
        let pending = self.http_client.poll_local_computer_commands(token).await?;
        self.ensure_pinned_session(expected_epoch, token)?;
        let mut waiting = Vec::new();
        for cmd in pending {
            if cmd.requires_user_approval && !cmd.approved {
                waiting.push(cmd);
                continue;
            }
            self.ensure_pinned_session(expected_epoch, token)?;
            let Some(exec_res) =
                crate::net::api_computers::execute_approved_local_computer_command_once(&cmd).await
            else {
                continue;
            };
            self.ensure_pinned_session(expected_epoch, token)?;
            self.http_client
                .complete_computer_command(token, &cmd.command_id, &exec_res)
                .await?;
        }
        Ok(waiting)
    }

    pub async fn execute_remote_computer_op_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        req: &RemoteComputerCommandRequest,
    ) -> Result<RemoteComputerCommandResult> {
        self.ensure_pinned_session(expected_epoch, token)?;
        if let Some(res) = self.tailnet.execute_peer_op(req).await {
            self.ensure_pinned_session(expected_epoch, token)?;
            return Ok(res);
        }
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self
            .http_client
            .execute_remote_computer_op(token, req)
            .await?)
    }

    pub async fn list_computers_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
    ) -> Result<ComputerListResponse> {
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self.http_client.list_computers(token).await?)
    }

    pub fn delete_computer(&self, node_id: &str) -> Result<()> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(async move { http.delete_computer(&token, node_id).await })
    }

    pub async fn delete_computer_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        node_id: &str,
    ) -> Result<()> {
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self.http_client.delete_computer(token, node_id).await?)
    }

    pub fn delete_computer_async<'a>(
        &'a self,
        node_id: &'a str,
    ) -> impl std::future::Future<Output = Result<()>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.delete_computer_with_token(&token, expected_epoch, node_id)
                .await
        }
    }

    pub fn test_computer_connection(&self, node_id: &str) -> Result<RemoteComputerCommandResult> {
        let (expected_epoch, token) = self.snapshot_pinned_session()?;
        let token_for_check = token.clone();
        let tailnet = Arc::clone(&self.tailnet);
        let http = self.http_client.clone();
        let p2p_req = RemoteComputerCommandRequest {
            node_id: node_id.to_string(),
            caller_device_id: Some(self.device_id()),
            caller_bot_id: None,
            caller_label: format!("Device {}", self.device_id()),
            operation: RemoteComputerOp::TestConnection,
        };
        let node_owned = node_id.to_string();
        let res = self.block_on_http(async move {
            if let Some(p2p_res) = tailnet.execute_peer_op(&p2p_req).await {
                return Ok(p2p_res);
            }
            http.test_computer_connection(&token, &node_owned).await
        })?;
        self.ensure_pinned_session(expected_epoch, &token_for_check)?;
        Ok(res)
    }

    pub async fn test_computer_connection_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        node_id: &str,
    ) -> Result<RemoteComputerCommandResult> {
        self.ensure_pinned_session(expected_epoch, token)?;
        let p2p_req = RemoteComputerCommandRequest {
            node_id: node_id.to_string(),
            caller_device_id: Some(self.device_id()),
            caller_bot_id: None,
            caller_label: format!("Device {}", self.device_id()),
            operation: RemoteComputerOp::TestConnection,
        };
        if let Some(res) = self.tailnet.execute_peer_op(&p2p_req).await {
            self.ensure_pinned_session(expected_epoch, token)?;
            return Ok(res);
        }
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self
            .http_client
            .test_computer_connection(token, node_id)
            .await?)
    }

    pub fn test_computer_connection_async<'a>(
        &'a self,
        node_id: &'a str,
    ) -> impl std::future::Future<Output = Result<RemoteComputerCommandResult>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.test_computer_connection_with_token(&token, expected_epoch, node_id)
                .await
        }
    }

    /// Executes a remote computer operation synchronously, preferring Tailnet P2P / DERP
    /// before falling back to HTTP `/api/v1/computers/exec` (unified with async path).
    pub fn execute_remote_computer_op(
        &self,
        req: &RemoteComputerCommandRequest,
    ) -> Result<RemoteComputerCommandResult> {
        let (expected_epoch, token) = self.snapshot_pinned_session()?;
        let token_for_check = token.clone();
        let tailnet = Arc::clone(&self.tailnet);
        let http = self.http_client.clone();
        let req_owned = req.clone();
        let res = self.block_on_http(async move {
            if let Some(p2p_res) = tailnet.execute_peer_op(&req_owned).await {
                return Ok(p2p_res);
            }
            http.execute_remote_computer_op(&token, &req_owned).await
        })?;
        self.ensure_pinned_session(expected_epoch, &token_for_check)?;
        Ok(res)
    }

    /// Executes a remote computer operation using a Remote Assist `temp_relay_token` (`fbrelay_*`)
    /// or explicit Bearer token without requiring an account session epoch match.
    pub async fn execute_remote_computer_op_with_assist_token(
        &self,
        assist_relay_token: &str,
        req: &RemoteComputerCommandRequest,
    ) -> Result<RemoteComputerCommandResult> {
        if let Some(res) = self.tailnet.execute_peer_op(req).await {
            return Ok(res);
        }
        Ok(self
            .http_client
            .execute_remote_computer_op(assist_relay_token, req)
            .await?)
    }

    pub fn get_bot_computer_profile(&self, bot_id: u64) -> Result<BotComputerProfileDto> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(async move { http.get_bot_computer_profile(&token, bot_id).await })
    }

    pub async fn get_bot_computer_profile_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        bot_id: u64,
    ) -> Result<BotComputerProfileDto> {
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self
            .http_client
            .get_bot_computer_profile(token, bot_id)
            .await?)
    }

    pub fn update_bot_computer_profile(
        &self,
        bot_id: u64,
        req: &UpdateBotComputerRequest,
    ) -> Result<BotComputerProfileDto> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(
            async move { http.update_bot_computer_profile(&token, bot_id, req).await },
        )
    }

    pub async fn update_bot_computer_profile_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        bot_id: u64,
        req: &UpdateBotComputerRequest,
    ) -> Result<BotComputerProfileDto> {
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self
            .http_client
            .update_bot_computer_profile(token, bot_id, req)
            .await?)
    }

    pub fn get_remote_assist_info(&self) -> Result<RemoteAssistConfigDto> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(async move { http.get_remote_assist_info(&token).await })
    }

    pub async fn get_remote_assist_info_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
    ) -> Result<RemoteAssistConfigDto> {
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self.http_client.get_remote_assist_info(token).await?)
    }

    pub fn get_remote_assist_info_async(
        &self,
    ) -> impl std::future::Future<Output = Result<RemoteAssistConfigDto>> + Send + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.get_remote_assist_info_with_token(&token, expected_epoch)
                .await
        }
    }

    pub fn reset_remote_assist_code(&self) -> Result<RemoteAssistConfigDto> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(async move { http.reset_remote_assist_code(&token).await })
    }

    pub async fn reset_remote_assist_code_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
    ) -> Result<RemoteAssistConfigDto> {
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self.http_client.reset_remote_assist_code(token).await?)
    }

    pub fn reset_remote_assist_code_async(
        &self,
    ) -> impl std::future::Future<Output = Result<RemoteAssistConfigDto>> + Send + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.reset_remote_assist_code_with_token(&token, expected_epoch)
                .await
        }
    }

    pub fn set_remote_assist_code(&self, code: &str) -> Result<RemoteAssistConfigDto> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(async move { http.set_remote_assist_code(&token, code).await })
    }

    pub async fn set_remote_assist_code_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        code: &str,
    ) -> Result<RemoteAssistConfigDto> {
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self.http_client.set_remote_assist_code(token, code).await?)
    }

    pub fn set_remote_assist_code_async<'a>(
        &'a self,
        code: &'a str,
    ) -> impl std::future::Future<Output = Result<RemoteAssistConfigDto>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.set_remote_assist_code_with_token(&token, expected_epoch, code)
                .await
        }
    }

    pub fn set_remote_assist_allow(&self, allow_assist: bool) -> Result<RemoteAssistConfigDto> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(async move { http.set_remote_assist_allow(&token, allow_assist).await })
    }

    pub async fn set_remote_assist_allow_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        allow_assist: bool,
    ) -> Result<RemoteAssistConfigDto> {
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self
            .http_client
            .set_remote_assist_allow(token, allow_assist)
            .await?)
    }

    pub fn set_remote_assist_allow_async(
        &self,
        allow_assist: bool,
    ) -> impl std::future::Future<Output = Result<RemoteAssistConfigDto>> + Send + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.set_remote_assist_allow_with_token(&token, expected_epoch, allow_assist)
                .await
        }
    }

    pub fn start_remote_assist(&self, req: &AssistStartRequest) -> Result<AssistStartResponse> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(async move { http.start_remote_assist(&token, req).await })
    }

    pub async fn start_remote_assist_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        req: &AssistStartRequest,
    ) -> Result<AssistStartResponse> {
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self.http_client.start_remote_assist(token, req).await?)
    }

    pub fn start_remote_assist_async<'a>(
        &'a self,
        req: &'a AssistStartRequest,
    ) -> impl std::future::Future<Output = Result<AssistStartResponse>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.start_remote_assist_with_token(&token, expected_epoch, req)
                .await
        }
    }

    pub fn list_remote_sessions(&self) -> Result<RemoteSessionsResponse> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(async move { http.list_remote_sessions(&token).await })
    }

    pub async fn list_remote_sessions_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
    ) -> Result<RemoteSessionsResponse> {
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self.http_client.list_remote_sessions(token).await?)
    }

    pub fn list_remote_sessions_async(
        &self,
    ) -> impl std::future::Future<Output = Result<RemoteSessionsResponse>> + Send + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.list_remote_sessions_with_token(&token, expected_epoch)
                .await
        }
    }

    pub fn disconnect_remote_session(&self, session_id: &str) -> Result<()> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(async move { http.disconnect_remote_session(&token, session_id).await })
    }

    pub async fn disconnect_remote_session_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        session_id: &str,
    ) -> Result<()> {
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self
            .http_client
            .disconnect_remote_session(token, session_id)
            .await?)
    }

    pub fn disconnect_remote_session_async<'a>(
        &'a self,
        session_id: &'a str,
    ) -> impl std::future::Future<Output = Result<()>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.disconnect_remote_session_with_token(&token, expected_epoch, session_id)
                .await
        }
    }

    pub fn disconnect_all_remote_sessions(&self) -> Result<serde_json::Value> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(async move { http.disconnect_all_remote_sessions(&token).await })
    }

    pub async fn disconnect_all_remote_sessions_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
    ) -> Result<serde_json::Value> {
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self
            .http_client
            .disconnect_all_remote_sessions(token)
            .await?)
    }

    pub fn disconnect_all_remote_sessions_async(
        &self,
    ) -> impl std::future::Future<Output = Result<serde_json::Value>> + Send + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.disconnect_all_remote_sessions_with_token(&token, expected_epoch)
                .await
        }
    }

    pub fn notify_device_offline(&self, node_id: &str) -> Result<()> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(async move { http.notify_device_offline(&token, node_id).await })
    }

    pub async fn notify_device_offline_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        node_id: &str,
    ) -> Result<()> {
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self.http_client.notify_device_offline(token, node_id).await?)
    }

    pub fn notify_device_offline_async<'a>(
        &'a self,
        node_id: &'a str,
    ) -> impl std::future::Future<Output = Result<()>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.notify_device_offline_with_token(&token, expected_epoch, node_id)
                .await
        }
    }

    pub fn respond_remote_assist(
        &self,
        session_id: &str,
        req: &RemoteAssistRespondRequest,
    ) -> Result<serde_json::Value> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(async move { http.respond_remote_assist(&token, session_id, req).await })
    }

    pub async fn respond_remote_assist_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        session_id: &str,
        req: &RemoteAssistRespondRequest,
    ) -> Result<serde_json::Value> {
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self
            .http_client
            .respond_remote_assist(token, session_id, req)
            .await?)
    }

    pub fn respond_remote_assist_async<'a>(
        &'a self,
        session_id: &'a str,
        req: &'a RemoteAssistRespondRequest,
    ) -> impl std::future::Future<Output = Result<serde_json::Value>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.respond_remote_assist_with_token(&token, expected_epoch, session_id, req)
                .await
        }
    }

    pub fn report_remote_session_telemetry(
        &self,
        session_id: &str,
        telemetry: &RemoteSessionTelemetryDto,
    ) -> Result<()> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(async move {
            http.report_remote_session_telemetry(&token, session_id, telemetry)
                .await
        })
    }

    pub async fn report_remote_session_telemetry_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        session_id: &str,
        telemetry: &RemoteSessionTelemetryDto,
    ) -> Result<()> {
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self
            .http_client
            .report_remote_session_telemetry(token, session_id, telemetry)
            .await?)
    }

    pub fn report_remote_session_telemetry_async<'a>(
        &'a self,
        session_id: &'a str,
        telemetry: &'a RemoteSessionTelemetryDto,
    ) -> impl std::future::Future<Output = Result<()>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.report_remote_session_telemetry_with_token(
                &token,
                expected_epoch,
                session_id,
                telemetry,
            )
            .await
        }
    }

    pub fn send_remote_webrtc_signal(
        &self,
        req: &RemoteWebRtcSignalRequest,
    ) -> Result<serde_json::Value> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(async move { http.send_remote_webrtc_signal(&token, req).await })
    }

    pub async fn send_remote_webrtc_signal_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        req: &RemoteWebRtcSignalRequest,
    ) -> Result<serde_json::Value> {
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self
            .http_client
            .send_remote_webrtc_signal(token, req)
            .await?)
    }

    /// Sends a WebRTC signaling frame using an explicit Bearer or Assist `fbrelay_*` token.
    pub async fn send_remote_webrtc_signal_with_bearer_token(
        &self,
        bearer_or_relay_token: &str,
        req: &RemoteWebRtcSignalRequest,
    ) -> Result<serde_json::Value> {
        Ok(self
            .http_client
            .send_remote_webrtc_signal(bearer_or_relay_token, req)
            .await?)
    }

    pub fn send_remote_webrtc_signal_async<'a>(
        &'a self,
        req: &'a RemoteWebRtcSignalRequest,
    ) -> impl std::future::Future<Output = Result<serde_json::Value>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.send_remote_webrtc_signal_with_token(&token, expected_epoch, req)
                .await
        }
    }

    pub fn get_webrtc_ice_servers(&self) -> Result<serde_json::Value> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(async move { http.get_webrtc_ice_servers(&token).await })
    }

    pub async fn get_webrtc_ice_servers_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
    ) -> Result<serde_json::Value> {
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self.http_client.get_webrtc_ice_servers(token).await?)
    }

    pub async fn get_webrtc_ice_servers_with_bearer_token(
        &self,
        bearer_or_relay_token: &str,
    ) -> Result<serde_json::Value> {
        Ok(self
            .http_client
            .get_webrtc_ice_servers(bearer_or_relay_token)
            .await?)
    }

    pub fn get_webrtc_ice_servers_async(
        &self,
    ) -> impl std::future::Future<Output = Result<serde_json::Value>> + Send + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.get_webrtc_ice_servers_with_token(&token, expected_epoch)
                .await
        }
    }

    pub fn list_remote_audit(&self, limit: Option<usize>) -> Result<RemoteAuditListResponse> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(async move { http.list_remote_audit(&token, limit).await })
    }

    pub async fn list_remote_audit_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        limit: Option<usize>,
    ) -> Result<RemoteAuditListResponse> {
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self.http_client.list_remote_audit(token, limit).await?)
    }

    pub fn list_remote_audit_async(
        &self,
        limit: Option<usize>,
    ) -> impl std::future::Future<Output = Result<RemoteAuditListResponse>> + Send + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.list_remote_audit_with_token(&token, expected_epoch, limit)
                .await
        }
    }

    pub fn fetch_device_thumbnail(&self, node_id: &str) -> Result<Option<String>> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(async move { http.fetch_device_thumbnail(&token, node_id).await })
    }

    pub async fn fetch_device_thumbnail_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        node_id: &str,
    ) -> Result<Option<String>> {
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self.http_client.fetch_device_thumbnail(token, node_id).await?)
    }

    pub fn fetch_device_thumbnail_async<'a>(
        &'a self,
        node_id: &'a str,
    ) -> impl std::future::Future<Output = Result<Option<String>>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.fetch_device_thumbnail_with_token(&token, expected_epoch, node_id)
                .await
        }
    }

    pub fn list_mcp_grants(&self) -> Result<McpOAuthGrantsResponse> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(async move { http.list_mcp_grants(&token).await })
    }

    pub async fn list_mcp_grants_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
    ) -> Result<McpOAuthGrantsResponse> {
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self.http_client.list_mcp_grants(token).await?)
    }

    pub fn list_mcp_grants_async(
        &self,
    ) -> impl std::future::Future<Output = Result<McpOAuthGrantsResponse>> + Send + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.list_mcp_grants_with_token(&token, expected_epoch)
                .await
        }
    }

    pub fn revoke_mcp_grant(&self, family_id: &str) -> Result<()> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(async move { http.revoke_mcp_grant(&token, family_id).await })
    }

    pub async fn revoke_mcp_grant_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        family_id: &str,
    ) -> Result<()> {
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self.http_client.revoke_mcp_grant(token, family_id).await?)
    }

    pub fn revoke_mcp_grant_async<'a>(
        &'a self,
        family_id: &'a str,
    ) -> impl std::future::Future<Output = Result<()>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.revoke_mcp_grant_with_token(&token, expected_epoch, family_id)
                .await
        }
    }

    pub fn get_user_vault_envelope(
        &self,
    ) -> impl std::future::Future<
        Output = std::result::Result<UserVaultEnvelopeResponse, HttpClientError>,
    > + Send
    + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.get_user_vault_envelope_with_token(&token, expected_epoch)
                .await
        }
    }

    pub async fn get_user_vault_envelope_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
    ) -> std::result::Result<UserVaultEnvelopeResponse, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client.get_user_vault_envelope(token).await
    }

    pub fn get_user_vault_account_wrap_key(
        &self,
    ) -> impl std::future::Future<
        Output = std::result::Result<
            gpui_telegram_proto::user_vault::AccountWrapKeyResponse,
            HttpClientError,
        >,
    > + Send
    + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.get_user_vault_account_wrap_key_with_token(&token, expected_epoch)
                .await
        }
    }

    pub async fn get_user_vault_account_wrap_key_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
    ) -> std::result::Result<
        gpui_telegram_proto::user_vault::AccountWrapKeyResponse,
        HttpClientError,
    > {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client
            .get_user_vault_account_wrap_key(token)
            .await
    }

    pub fn put_user_vault_envelope<'a>(
        &'a self,
        envelope: &'a UserVaultKeyEnvelopeDto,
    ) -> impl std::future::Future<
        Output = std::result::Result<UserVaultEnvelopeResponse, HttpClientError>,
    > + Send
    + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.put_user_vault_envelope_with_token(&token, expected_epoch, envelope)
                .await
        }
    }

    pub async fn put_user_vault_envelope_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        envelope: &UserVaultKeyEnvelopeDto,
    ) -> std::result::Result<UserVaultEnvelopeResponse, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client
            .put_user_vault_envelope(token, envelope)
            .await
    }

    pub fn pull_user_vault_items<'a>(
        &'a self,
        since_revision: Option<i64>,
        category: Option<&'a str>,
    ) -> impl std::future::Future<
        Output = std::result::Result<UserVaultSyncPullResponse, HttpClientError>,
    > + Send
    + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.pull_user_vault_items_with_token(&token, expected_epoch, since_revision, category)
                .await
        }
    }

    pub async fn pull_user_vault_items_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        since_revision: Option<i64>,
        category: Option<&str>,
    ) -> std::result::Result<UserVaultSyncPullResponse, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client
            .pull_user_vault_items(token, since_revision, category)
            .await
    }

    pub fn put_user_vault_item<'a>(
        &'a self,
        category: &'a str,
        item_key: &'a str,
        req: &'a UpsertUserVaultItemRequest,
    ) -> impl std::future::Future<
        Output = std::result::Result<UpsertUserVaultItemResponse, HttpClientError>,
    > + Send
    + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.put_user_vault_item_with_token(&token, expected_epoch, category, item_key, req)
                .await
        }
    }

    pub async fn put_user_vault_item_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        category: &str,
        item_key: &str,
        req: &UpsertUserVaultItemRequest,
    ) -> std::result::Result<UpsertUserVaultItemResponse, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client
            .put_user_vault_item(token, category, item_key, req)
            .await
    }

    pub fn delete_user_vault_item<'a>(
        &'a self,
        category: &'a str,
        item_key: &'a str,
        expected_revision: Option<i64>,
    ) -> impl std::future::Future<
        Output = std::result::Result<UpsertUserVaultItemResponse, HttpClientError>,
    > + Send
    + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.delete_user_vault_item_with_token(
                &token,
                expected_epoch,
                category,
                item_key,
                expected_revision,
            )
            .await
        }
    }

    pub async fn delete_user_vault_item_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        category: &str,
        item_key: &str,
        expected_revision: Option<i64>,
    ) -> std::result::Result<UpsertUserVaultItemResponse, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client
            .delete_user_vault_item(token, category, item_key, expected_revision)
            .await
    }

    pub fn archive_local_bot_reply<'a>(
        &'a self,
        chat_id: i64,
        req: &'a ArchiveLocalBotReplyRequest,
    ) -> impl std::future::Future<
        Output = std::result::Result<ArchiveLocalBotReplyResponse, HttpClientError>,
    > + Send
    + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.archive_local_bot_reply_with_token(&token, expected_epoch, chat_id, req)
                .await
        }
    }

    pub async fn archive_local_bot_reply_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        chat_id: i64,
        req: &ArchiveLocalBotReplyRequest,
    ) -> std::result::Result<ArchiveLocalBotReplyResponse, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client
            .archive_local_bot_reply(token, chat_id, req)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn archive_local_bot_reply_with_options(
        &self,
        token: &str,
        expected_epoch: u64,
        chat_id: i64,
        bot_user_id: i64,
        text: impl Into<String>,
        reply_to_msg_id: Option<i64>,
        topic_id: Option<i64>,
        silent: bool,
        generative_card: Option<serde_json::Value>,
    ) -> std::result::Result<ArchiveLocalBotReplyResponse, HttpClientError> {
        let req = ArchiveLocalBotReplyRequest {
            bot_user_id,
            text: text.into(),
            reply_to_msg_id,
            client_nonce: Some(self.next_client_nonce()),
            topic_id,
            silent,
            generative_card,
        };
        self.archive_local_bot_reply_with_token(token, expected_epoch, chat_id, &req)
            .await
    }

    pub fn device_sync_request<'a>(
        &'a self,
        req: &'a DeviceSyncRequestBody,
    ) -> impl std::future::Future<
        Output = std::result::Result<DeviceSyncRequestResponse, HttpClientError>,
    > + Send
    + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.device_sync_request_with_token(&token, expected_epoch, req)
                .await
        }
    }

    pub async fn device_sync_request_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        req: &DeviceSyncRequestBody,
    ) -> std::result::Result<DeviceSyncRequestResponse, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client.device_sync_request(token, req).await
    }

    pub fn device_sync_pending(
        &self,
    ) -> impl std::future::Future<
        Output = std::result::Result<PendingDeviceSyncListResponse, HttpClientError>,
    > + Send
    + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.device_sync_pending_with_token(&token, expected_epoch)
                .await
        }
    }

    pub async fn device_sync_pending_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
    ) -> std::result::Result<PendingDeviceSyncListResponse, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client.device_sync_pending(token).await
    }

    pub fn device_sync_approve<'a>(
        &'a self,
        request_id: &'a str,
        req: &'a ApproveDeviceSyncRequest,
    ) -> impl std::future::Future<
        Output = std::result::Result<DeviceSyncActionResponse, HttpClientError>,
    > + Send
    + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.device_sync_approve_with_token(&token, expected_epoch, request_id, req)
                .await
        }
    }

    pub async fn device_sync_approve_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        request_id: &str,
        req: &ApproveDeviceSyncRequest,
    ) -> std::result::Result<DeviceSyncActionResponse, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client
            .device_sync_approve(token, request_id, req)
            .await
    }

    pub fn device_sync_deny<'a>(
        &'a self,
        request_id: &'a str,
    ) -> impl std::future::Future<
        Output = std::result::Result<DeviceSyncActionResponse, HttpClientError>,
    > + Send
    + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.device_sync_deny_with_token(&token, expected_epoch, request_id)
                .await
        }
    }

    pub async fn device_sync_deny_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        request_id: &str,
    ) -> std::result::Result<DeviceSyncActionResponse, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client.device_sync_deny(token, request_id).await
    }

    pub fn device_sync_status<'a>(
        &'a self,
        request_id: &'a str,
    ) -> impl std::future::Future<
        Output = std::result::Result<DeviceSyncStatusResponse, HttpClientError>,
    > + Send
    + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.device_sync_status_with_token(&token, expected_epoch, request_id)
                .await
        }
    }

    pub async fn device_sync_status_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        request_id: &str,
    ) -> std::result::Result<DeviceSyncStatusResponse, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client.device_sync_status(token, request_id).await
    }
}

impl TelegramClient {
    fn is_owned_by_current_user(&self, owner_user_id: i64) -> bool {
        self.current_user_id()
            .map_or(false, |uid| uid as i64 == owner_user_id)
    }

    fn is_not_foreign_creation(&self, owner_user_id: i64) -> bool {
        self.current_user_id()
            .map_or(true, |uid| uid as i64 == owner_user_id)
    }

    fn evict_non_public_catalog_items(&self, items: &[UserCreationDto]) {
        for item in items {
            if item.deleted_at_ms.is_some()
                || !item.has_live_published_version
                || item.visibility != CreationVisibility::Public
            {
                self.local_store
                    .remove_public_catalog_item(&item.creation_id);
            }
        }
    }

    pub async fn create_creation(
        &self,
        req: &CreateCreationRequest,
    ) -> std::result::Result<UserCreationDto, HttpClientError> {
        let token = self.require_token()?;
        let created = self.http_client.create_creation(&token, req).await?;
        if self.is_not_foreign_creation(created.owner_user_id) {
            self.local_store.upsert_user_creations(&[created.clone()]);
        }
        Ok(created)
    }

    pub async fn list_my_creations(
        &self,
        kind: Option<CreationKind>,
        status: Option<CreationReviewStatus>,
        q: Option<&str>,
    ) -> std::result::Result<CreationListResponse, HttpClientError> {
        let token = self.require_token()?;
        let resp = self
            .http_client
            .list_my_creations(&token, kind, status, q)
            .await?;
        let own_items: Vec<UserCreationDto> = resp
            .items
            .iter()
            .filter(|item| self.is_not_foreign_creation(item.owner_user_id))
            .cloned()
            .collect();
        if !own_items.is_empty() {
            self.local_store.upsert_user_creations(&own_items);
        }
        Ok(resp)
    }

    pub async fn sync_creations(
        &self,
        since_revision: Option<i64>,
    ) -> std::result::Result<CreationSyncResponse, HttpClientError> {
        let token = self.require_token()?;
        let resp = self
            .http_client
            .sync_creations(&token, since_revision)
            .await?;
        let own_items: Vec<UserCreationDto> = resp
            .items
            .iter()
            .filter(|item| self.is_not_foreign_creation(item.owner_user_id))
            .cloned()
            .collect();
        self.local_store
            .apply_creations_sync_delta(resp.latest_revision, &own_items);
        self.evict_non_public_catalog_items(&resp.items);
        Ok(resp)
    }

    pub async fn get_creation(
        &self,
        creation_id: &str,
    ) -> std::result::Result<UserCreationDto, HttpClientError> {
        let token = self.require_token()?;
        let item = self.http_client.get_creation(&token, creation_id).await?;
        if self.is_owned_by_current_user(item.owner_user_id) {
            self.local_store.upsert_user_creations(&[item.clone()]);
        }
        Ok(item)
    }

    pub async fn update_creation(
        &self,
        creation_id: &str,
        req: &UpdateCreationRequest,
    ) -> std::result::Result<UserCreationDto, HttpClientError> {
        let token = self.require_token()?;
        let updated = self
            .http_client
            .update_creation(&token, creation_id, req)
            .await?;
        if self.is_not_foreign_creation(updated.owner_user_id) {
            self.local_store.upsert_user_creations(&[updated.clone()]);
        }
        Ok(updated)
    }

    pub async fn delete_creation(
        &self,
        creation_id: &str,
    ) -> std::result::Result<UserCreationDto, HttpClientError> {
        let token = self.require_token()?;
        let deleted = self
            .http_client
            .delete_creation(&token, creation_id)
            .await?;
        if self.is_not_foreign_creation(deleted.owner_user_id) {
            self.local_store.upsert_user_creations(&[deleted.clone()]);
        }
        self.local_store
            .remove_public_catalog_item(&deleted.creation_id);
        Ok(deleted)
    }

    pub async fn submit_creation_for_review(
        &self,
        creation_id: &str,
        req: Option<&SubmitReviewRequest>,
    ) -> std::result::Result<SubmitReviewResponse, HttpClientError> {
        let token = self.require_token()?;
        let resp = self
            .http_client
            .submit_creation_for_review(&token, creation_id, req)
            .await?;
        if self.is_not_foreign_creation(resp.creation.owner_user_id) {
            self.local_store
                .upsert_user_creations(&[resp.creation.clone()]);
        }
        Ok(resp)
    }

    pub async fn withdraw_creation_review(
        &self,
        creation_id: &str,
    ) -> std::result::Result<UserCreationDto, HttpClientError> {
        let token = self.require_token()?;
        let updated = self
            .http_client
            .withdraw_creation_review(&token, creation_id)
            .await?;
        if self.is_not_foreign_creation(updated.owner_user_id) {
            self.local_store.upsert_user_creations(&[updated.clone()]);
        }
        Ok(updated)
    }

    pub async fn unpublish_creation(
        &self,
        creation_id: &str,
    ) -> std::result::Result<UserCreationDto, HttpClientError> {
        let token = self.require_token()?;
        let updated = self
            .http_client
            .unpublish_creation(&token, creation_id)
            .await?;
        if self.is_owned_by_current_user(updated.owner_user_id) {
            self.local_store.upsert_user_creations(&[updated.clone()]);
        }
        self.local_store
            .remove_public_catalog_item(&updated.creation_id);
        Ok(updated)
    }

    pub async fn get_creation_audit(
        &self,
        creation_id: &str,
    ) -> std::result::Result<CreationAuditListResponse, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .get_creation_audit(&token, creation_id)
            .await
    }

    pub async fn list_review_queue(
        &self,
        status: Option<CreationReviewStatus>,
        kind: Option<CreationKind>,
    ) -> std::result::Result<CreationListResponse, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .list_review_queue(&token, status, kind)
            .await
    }

    pub async fn submit_review_decision(
        &self,
        creation_id: &str,
        req: &ReviewDecisionRequest,
    ) -> std::result::Result<UserCreationDto, HttpClientError> {
        let token = self.require_token()?;
        let decided = self
            .http_client
            .submit_review_decision(&token, creation_id, req)
            .await?;
        if self.is_owned_by_current_user(decided.owner_user_id) {
            self.local_store.upsert_user_creations(&[decided.clone()]);
        }
        if decided.deleted_at_ms.is_some()
            || !decided.has_live_published_version
            || decided.visibility != CreationVisibility::Public
        {
            self.local_store
                .remove_public_catalog_item(&decided.creation_id);
        }
        Ok(decided)
    }

    pub async fn search_public_catalog(
        &self,
        kind: Option<CreationKind>,
        q: Option<&str>,
        genre: Option<&str>,
        sort: Option<CatalogSortMode>,
        limit: Option<usize>,
        offset: Option<usize>,
    ) -> std::result::Result<CatalogQueryResponse, HttpClientError> {
        let token = self.require_token()?;
        let resp = self
            .http_client
            .search_public_catalog(&token, kind, q, genre, sort, limit, offset)
            .await?;
        if !resp.items.is_empty() {
            self.local_store.upsert_public_catalog_items(&resp.items);
        }
        Ok(resp)
    }

    pub async fn list_catalog_books(
        &self,
        q: Option<&str>,
        genre: Option<&str>,
        sort: Option<CatalogSortMode>,
        limit: Option<usize>,
        offset: Option<usize>,
    ) -> std::result::Result<CatalogQueryResponse, HttpClientError> {
        let token = self.require_token()?;
        let resp = self
            .http_client
            .list_catalog_books(&token, q, genre, sort, limit, offset)
            .await?;
        if !resp.items.is_empty() {
            self.local_store.upsert_public_catalog_items(&resp.items);
        }
        Ok(resp)
    }

    pub async fn list_catalog_music(
        &self,
        q: Option<&str>,
        genre: Option<&str>,
        sort: Option<CatalogSortMode>,
        limit: Option<usize>,
        offset: Option<usize>,
    ) -> std::result::Result<CatalogQueryResponse, HttpClientError> {
        let token = self.require_token()?;
        let resp = self
            .http_client
            .list_catalog_music(&token, q, genre, sort, limit, offset)
            .await?;
        if !resp.items.is_empty() {
            self.local_store.upsert_public_catalog_items(&resp.items);
        }
        Ok(resp)
    }

    pub async fn list_catalog_games(
        &self,
        q: Option<&str>,
        genre: Option<&str>,
        sort: Option<CatalogSortMode>,
        limit: Option<usize>,
        offset: Option<usize>,
    ) -> std::result::Result<CatalogQueryResponse, HttpClientError> {
        let token = self.require_token()?;
        let resp = self
            .http_client
            .list_catalog_games(&token, q, genre, sort, limit, offset)
            .await?;
        if !resp.items.is_empty() {
            self.local_store.upsert_public_catalog_items(&resp.items);
        }
        Ok(resp)
    }

    pub async fn list_catalog_appstore(
        &self,
        q: Option<&str>,
        genre: Option<&str>,
        sort: Option<CatalogSortMode>,
        limit: Option<usize>,
        offset: Option<usize>,
    ) -> std::result::Result<AppStoreCatalogResponse, HttpClientError> {
        let token = self.require_token()?;
        let resp = self
            .http_client
            .list_catalog_appstore(&token, q, genre, sort, limit, offset)
            .await?;
        let mut combined =
            Vec::with_capacity(resp.featured.len() + resp.apps.len() + resp.cross_vertical.len());
        combined.extend(resp.featured.iter().cloned());
        combined.extend(resp.apps.iter().cloned());
        combined.extend(resp.cross_vertical.iter().cloned());
        if !combined.is_empty() {
            self.local_store.upsert_public_catalog_items(&combined);
        }
        Ok(resp)
    }

    pub async fn recommend_public_catalog(
        &self,
        q: Option<&str>,
        kind: Option<CreationKind>,
        genre: Option<&str>,
        limit: Option<usize>,
    ) -> std::result::Result<CatalogRecommendResponse, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .recommend_public_catalog(&token, q, kind, genre, limit)
            .await
    }

    pub async fn upsert_creation_state(
        &self,
        creation_id: &str,
        req: &UpsertCreationStateRequest,
    ) -> std::result::Result<UserCreationStateDto, HttpClientError> {
        let token = self.require_token()?;
        let saved = self
            .http_client
            .upsert_creation_state(&token, creation_id, req)
            .await?;
        self.local_store.upsert_user_creation_state(saved.clone());
        Ok(saved)
    }

    pub async fn list_my_creation_states(
        &self,
        kind: Option<CreationKind>,
    ) -> std::result::Result<UserCreationStatesResponse, HttpClientError> {
        let token = self.require_token()?;
        let resp = self
            .http_client
            .list_my_creation_states(&token, kind)
            .await?;
        if !resp.items.is_empty() {
            self.local_store.upsert_user_creation_states(&resp.items);
        }
        Ok(resp)
    }

    pub async fn submit_creation_review(
        &self,
        creation_id: &str,
        req: &CreateCreationReviewRequest,
    ) -> std::result::Result<CreationReviewEntryDto, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .submit_creation_review(&token, creation_id, req)
            .await
    }

    pub async fn list_creation_reviews(
        &self,
        creation_id: &str,
        limit: Option<usize>,
        offset: Option<usize>,
    ) -> std::result::Result<CreationReviewsResponse, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .list_creation_reviews(&token, creation_id, limit, offset)
            .await
    }

    pub async fn submit_game_score(
        &self,
        creation_id: &str,
        req: &SubmitGameScoreRequest,
    ) -> std::result::Result<GameLeaderboardEntryDto, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .submit_game_score(&token, creation_id, req)
            .await
    }

    pub async fn get_game_leaderboard(
        &self,
        creation_id: &str,
        limit: Option<usize>,
    ) -> std::result::Result<GameLeaderboardResponse, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .get_game_leaderboard(&token, creation_id, limit)
            .await
    }

    pub async fn query_bot_inline(
        &self,
        bot_username: &str,
        query: &str,
        kind: Option<CreationKind>,
        limit: Option<usize>,
    ) -> std::result::Result<BotInlineQueryResponse, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .query_bot_inline(&token, bot_username, query, kind, limit)
            .await
    }

    pub fn load_cached_my_creations(
        &self,
        kind: Option<CreationKind>,
        status: Option<CreationReviewStatus>,
    ) -> Vec<UserCreationDto> {
        self.local_store.load_user_creations(kind, status)
    }

    pub async fn sync_my_creations_with_cache(
        &self,
    ) -> std::result::Result<Vec<UserCreationDto>, HttpClientError> {
        let token = self.require_token()?;
        let since = self.local_store.creations_last_revision().max(0);
        match self.http_client.sync_creations(&token, Some(since)).await {
            Ok(delta) => {
                let own_items: Vec<UserCreationDto> = delta
                    .items
                    .iter()
                    .filter(|item| self.is_not_foreign_creation(item.owner_user_id))
                    .cloned()
                    .collect();
                self.local_store
                    .apply_creations_sync_delta(delta.latest_revision, &own_items);
                self.evict_non_public_catalog_items(&delta.items);
                Ok(self.local_store.load_user_creations(None, None))
            }
            Err(HttpClientError::Network(_)) | Err(HttpClientError::Proxy(_)) => {
                Ok(self.local_store.load_user_creations(None, None))
            }
            Err(other) => Err(other),
        }
    }

    pub fn load_cached_my_creation_states(&self) -> Vec<UserCreationStateDto> {
        self.local_store.load_user_creation_states()
    }

    pub async fn sync_my_creation_states_with_cache(
        &self,
        kind: Option<CreationKind>,
    ) -> std::result::Result<Vec<UserCreationStateDto>, HttpClientError> {
        let token = self.require_token()?;
        match self.http_client.list_my_creation_states(&token, kind).await {
            Ok(resp) => {
                if !resp.items.is_empty() {
                    self.local_store.upsert_user_creation_states(&resp.items);
                }
                Ok(resp.items)
            }
            Err(HttpClientError::Network(_)) | Err(HttpClientError::Proxy(_)) => {
                let mut cached = self.local_store.load_user_creation_states();
                if let Some(k) = kind {
                    cached.retain(|s| s.kind == k);
                }
                Ok(cached)
            }
            Err(other) => Err(other),
        }
    }

    pub fn load_cached_public_catalog(
        &self,
        kind: Option<CreationKind>,
    ) -> Vec<PublicCatalogItemDto> {
        self.local_store.load_public_catalog_items(kind)
    }

    pub async fn sync_public_catalog_with_cache(
        &self,
        kind: Option<CreationKind>,
        q: Option<&str>,
        genre: Option<&str>,
        sort: Option<CatalogSortMode>,
        limit: Option<usize>,
        offset: Option<usize>,
    ) -> std::result::Result<Vec<PublicCatalogItemDto>, HttpClientError> {
        let token = self.require_token()?;
        match self
            .http_client
            .search_public_catalog(&token, kind, q, genre, sort, limit, offset)
            .await
        {
            Ok(resp) => {
                if !resp.items.is_empty() {
                    self.local_store.upsert_public_catalog_items(&resp.items);
                }
                Ok(resp.items)
            }
            Err(HttpClientError::Network(_)) | Err(HttpClientError::Proxy(_)) => {
                let mut cached = self.local_store.load_public_catalog_items(kind);
                if let Some(q_norm) = q
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_lowercase)
                {
                    cached.retain(|item| {
                        item.title.to_lowercase().contains(&q_norm)
                            || item.subtitle.to_lowercase().contains(&q_norm)
                            || item.summary.to_lowercase().contains(&q_norm)
                            || item.author_display_name.to_lowercase().contains(&q_norm)
                            || item
                                .genres
                                .iter()
                                .any(|g| g.to_lowercase().contains(&q_norm))
                            || item.tags.iter().any(|t| t.to_lowercase().contains(&q_norm))
                    });
                }
                if let Some(g_norm) = genre
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_lowercase)
                {
                    cached.retain(|item| {
                        item.genres
                            .iter()
                            .any(|g| g.trim().to_lowercase() == g_norm)
                    });
                }
                if let Some(mode) = sort {
                    match mode {
                        CatalogSortMode::Featured => {
                            cached.sort_by(|a, b| {
                                a.featured_rank
                                    .unwrap_or(u32::MAX)
                                    .cmp(&b.featured_rank.unwrap_or(u32::MAX))
                                    .then_with(|| b.published_at_ms.cmp(&a.published_at_ms))
                                    .then_with(|| a.creation_id.cmp(&b.creation_id))
                            });
                        }
                        CatalogSortMode::Popular => {
                            cached.sort_by(|a, b| {
                                b.engagement_count
                                    .cmp(&a.engagement_count)
                                    .then_with(|| {
                                        b.save_or_install_count.cmp(&a.save_or_install_count)
                                    })
                                    .then_with(|| b.published_at_ms.cmp(&a.published_at_ms))
                                    .then_with(|| a.creation_id.cmp(&b.creation_id))
                            });
                        }
                        CatalogSortMode::TopRated => {
                            cached.sort_by(|a, b| {
                                b.rating_avg
                                    .total_cmp(&a.rating_avg)
                                    .then_with(|| b.rating_count.cmp(&a.rating_count))
                                    .then_with(|| b.published_at_ms.cmp(&a.published_at_ms))
                                    .then_with(|| a.creation_id.cmp(&b.creation_id))
                            });
                        }
                        CatalogSortMode::Newest => {
                            cached.sort_by(|a, b| {
                                b.published_at_ms
                                    .cmp(&a.published_at_ms)
                                    .then_with(|| b.updated_at_ms.cmp(&a.updated_at_ms))
                                    .then_with(|| a.creation_id.cmp(&b.creation_id))
                            });
                        }
                    }
                }
                let start = offset.unwrap_or(0);
                let sliced: Vec<PublicCatalogItemDto> = if let Some(lim) = limit {
                    cached.into_iter().skip(start).take(lim).collect()
                } else {
                    cached.into_iter().skip(start).collect()
                };
                Ok(sliced)
            }
            Err(other) => Err(other),
        }
    }

    /// Fetches cloud repository metadata for `app_id` via `GET /api/v1/fabushi/apps/{app_id}/repo`.
    pub async fn get_fapp_repo(
        &self,
        app_id: &str,
    ) -> Result<gpui_telegram_proto::miniapp_repo_contracts::MiniAppRepoInfoDto> {
        let tok = self.token();
        Ok(self.http_client.get_fapp_repo(tok.as_deref(), app_id).await?)
    }

    /// Lists cloud repository revisions via `GET /api/v1/fabushi/apps/{app_id}/repo/revisions`.
    pub async fn list_fapp_repo_revisions(
        &self,
        app_id: &str,
    ) -> Result<gpui_telegram_proto::miniapp_repo_contracts::MiniAppRevisionsResponse> {
        let tok = self.token();
        Ok(self
            .http_client
            .list_fapp_repo_revisions(tok.as_deref(), app_id)
            .await?)
    }

    /// Fetches cloud repository file tree and contents via `GET /api/v1/fabushi/apps/{app_id}/repo/tree`.
    pub async fn get_fapp_repo_tree(
        &self,
        app_id: &str,
        rev_id: Option<&str>,
    ) -> Result<gpui_telegram_proto::miniapp_repo_contracts::MiniAppTreeResponse> {
        let tok = self.token();
        Ok(self
            .http_client
            .get_fapp_repo_tree(tok.as_deref(), app_id, rev_id)
            .await?)
    }

    /// Computes cloud repository diff between revisions via `GET /api/v1/fabushi/apps/{app_id}/repo/diff`.
    pub async fn get_fapp_repo_diff(
        &self,
        app_id: &str,
        from_rev_id: Option<&str>,
        to_rev_id: Option<&str>,
    ) -> Result<gpui_telegram_proto::miniapp_repo_contracts::MiniAppDiffResponse> {
        let tok = self.token();
        Ok(self
            .http_client
            .get_fapp_repo_diff(tok.as_deref(), app_id, from_rev_id, to_rev_id)
            .await?)
    }

    /// Commits file upserts/deletes via `POST /api/v1/fabushi/apps/{app_id}/repo/commits`.
    pub async fn commit_fapp_repo(
        &self,
        app_id: &str,
        req: &gpui_telegram_proto::miniapp_repo_contracts::MiniAppCommitRequest,
    ) -> Result<gpui_telegram_proto::miniapp_repo_contracts::MiniAppCommitResponse> {
        let token = self.require_token()?;
        Ok(self
            .http_client
            .commit_fapp_repo(&token, app_id, req)
            .await?)
    }

    /// Non-destructively reverts a cloud repository via `POST /api/v1/fabushi/apps/{app_id}/repo/revert`.
    pub async fn revert_fapp_repo(
        &self,
        app_id: &str,
        req: &gpui_telegram_proto::miniapp_repo_contracts::MiniAppRevertRequest,
    ) -> Result<gpui_telegram_proto::miniapp_repo_contracts::MiniAppCommitResponse> {
        let token = self.require_token()?;
        Ok(self
            .http_client
            .revert_fapp_repo(&token, app_id, req)
            .await?)
    }

    /// Bumps SemVer version & release notes via `POST /api/v1/fabushi/apps/{app_id}/repo/bump-version`.
    pub async fn bump_fapp_repo_version(
        &self,
        app_id: &str,
        req: &gpui_telegram_proto::miniapp_repo_contracts::MiniAppBumpVersionRequest,
    ) -> Result<gpui_telegram_proto::miniapp_repo_contracts::MiniAppBumpVersionResponse> {
        let token = self.require_token()?;
        Ok(self
            .http_client
            .bump_fapp_repo_version(&token, app_id, req)
            .await?)
    }

    /// Runs server-side Stage-1 preflight & upgrade diff via `POST /api/v1/fabushi/apps/{app_id}/repo/preflight`.
    pub async fn preflight_fapp_repo(
        &self,
        app_id: &str,
        rev_id: Option<&str>,
    ) -> Result<gpui_telegram_proto::miniapp_repo_contracts::MiniAppRepoPreflightResponse> {
        let token = self.require_token()?;
        Ok(self
            .http_client
            .preflight_fapp_repo(&token, app_id, rev_id)
            .await?)
    }

    /// Downloads an on-the-fly `localDev` `.fapp` preview archive via
    /// `GET /api/v1/fabushi/apps/{app_id}/repo/preview.fapp`.
    pub async fn download_fapp_repo_preview(
        &self,
        app_id: &str,
        rev_id: Option<&str>,
    ) -> Result<Vec<u8>> {
        let token = self.require_token()?;
        Ok(self
            .http_client
            .download_fapp_repo_preview(&token, app_id, rev_id)
            .await?)
    }

    /// Updates `stable` or `beta` channel pointer (or performs instant rollback) via
    /// `PUT /api/v1/fabushi/apps/{app_id}/channels`.
    pub async fn update_fapp_channel(
        &self,
        app_id: &str,
        req: &gpui_telegram_proto::miniapp_repo_contracts::MiniAppChannelUpdateRequest,
    ) -> Result<gpui_telegram_proto::miniapp_repo_contracts::MiniAppChannelUpdateResponse> {
        let token = self.require_token()?;
        Ok(self
            .http_client
            .update_fapp_channel(&token, app_id, req)
            .await?)
    }

    /// Links GitHub repository URL and/or `allowRemix` setting via
    /// `PUT /api/v1/fabushi/apps/{app_id}/repo/github`.
    pub async fn update_fapp_github_settings(
        &self,
        app_id: &str,
        req: &gpui_telegram_proto::miniapp_repo_contracts::MiniAppGitHubLinkRequest,
    ) -> Result<gpui_telegram_proto::miniapp_repo_contracts::MiniAppRepoInfoDto> {
        let token = self.require_token()?;
        Ok(self
            .http_client
            .update_fapp_github_settings(&token, app_id, req)
            .await?)
    }

    /// Forks/remixes a store MiniApp via `POST /api/v1/fabushi/apps/{app_id}/fork`.
    pub async fn fork_fapp_app(
        &self,
        app_id: &str,
        req: &gpui_telegram_proto::miniapp_repo_contracts::MiniAppForkRequest,
    ) -> Result<gpui_telegram_proto::miniapp_repo_contracts::MiniAppForkResponse> {
        let token = self.require_token()?;
        Ok(self.http_client.fork_fapp_app(&token, app_id, req).await?)
    }

    /// Client-side E2EE backups a developer Ed25519 signing key record into `UserVault`
    /// (`developer_keys/fabushi_miniapp_ed25519_v1`).
    pub async fn backup_developer_signing_key_to_vault(
        &self,
        user_id: u64,
        vault_root_key: &[u8; 32],
        payload: &gpui_telegram_proto::miniapp_repo_contracts::DeveloperKeyVaultPayloadDto,
    ) -> Result<UpsertUserVaultItemResponse> {
        let token = self.require_token()?;
        Ok(self
            .http_client
            .backup_developer_signing_key_to_vault(&token, user_id, vault_root_key, payload)
            .await?)
    }

    /// Pulls and E2EE-decrypts the developer Ed25519 signing key record from `UserVault`
    /// (`developer_keys/fabushi_miniapp_ed25519_v1`).
    pub async fn restore_developer_signing_key_from_vault(
        &self,
        user_id: u64,
        vault_root_key: &[u8; 32],
    ) -> Result<Option<gpui_telegram_proto::miniapp_repo_contracts::DeveloperKeyVaultPayloadDto>>
    {
        let token = self.require_token()?;
        Ok(self
            .http_client
            .restore_developer_signing_key_from_vault(&token, user_id, vault_root_key)
            .await?)
    }
}
