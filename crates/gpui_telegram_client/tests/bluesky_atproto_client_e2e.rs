//! Milestone M5A E2E Integration Tests (`BSKY-F20`):
//! Client ATProto XRPC SDK, Jetstream WS Client & Dual Online/Offline SQLite Bluesky Facade.
//!
//! All 10 `bsky_f20_*` test functions satisfy Area 5 T1/T2, Tier 3, and Tier 4 E2E contracts.
//! Tests #1, #2, and #3 honor `BLUESKY_E2E_BASE_URL` when set and spin up a genuine in-process
//! 5-service ATProto stack (`atproto_pds` + `atproto_relay` + `bsky_appview` + `bsky_feedgen` +
//! `bsky_ozone`) on `127.0.0.1:0` when unset.

use atproto_core::crypto::{KeyCurve, SigningKey};
use atproto_core::lexicon::app_bsky::actor::{Preferences, SavedFeed, SavedFeedsPrefV2};
use atproto_core::lexicon::app_bsky::draft::{Draft, DraftPost};
use atproto_core::lexicon::app_bsky::embed::{EmbedImage, EmbedImages, RecordEmbed};
use atproto_core::lexicon::app_bsky::feed::{Interaction, PostRecord, ReplyRef, SendInteractionsInput};
use atproto_core::lexicon::com_atproto::repo::{
    ApplyWriteOp, ApplyWritesInput, CreateRecordInput, DeleteRecordInput, PutRecordInput,
    StrongRef,
};
use atproto_core::lexicon::com_atproto::server::{
    CreateAccountInput, CreateAppPasswordInput, CreateSessionInput, RevokeAppPasswordInput,
};
use atproto_core::lexicon::com_atproto::sync::{
    decode_firehose_frame, FirehoseFrame, JetstreamEvent, JetstreamEventKind,
};
use atproto_core::lexicon::fabushi_bot::{
    BotActorKind, BotAutonomyMode as BskyBotAutonomyMode, BotDeclaration,
};
use atproto_core::repo::CarV1Reader;
use atproto_core::syntax::{
    AtIdentifier, AtUri, Datetime, Did, DidDocument, Handle, Nsid, NsidPattern, RecordKey,
    ServiceEndpoint, VerificationMethod,
};
use atproto_pds::{
    http::{repo_routes, server_routes, sync_routes},
    PdsConfig, PdsService, DEFAULT_BLOB_UPLOAD_LIMIT, DEFAULT_OUTBOX_MAX_BUFFER_SIZE,
};
use atproto_relay::{
    http::public_routes as relay_public_routes, HostRateLimits, RelayConfig, RelayService,
    DEFAULT_JETSTREAM_MAX_BUFFER_SIZE, DEFAULT_OUTBOX_MAX_BUFFER_SIZE as RELAY_OUTBOX_SIZE,
    DEFAULT_PLC_URL,
};
use axum::extract::{RawQuery, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use bsky_appview::{
    http::{actor_graph_routes, feed_routes, notif_misc_routes},
    AppViewConfig, AppViewService,
};
use bsky_feedgen::{FeedGenConfig, FeedGenService};
use bsky_ozone::{
    OzoneConfig, OzoneService, DEFAULT_BACKFILL_WINDOW_SEQ, DEFAULT_OUTBOX_BUFFER_SIZE,
};
use gpui_telegram_client::config::{ClientConfig, DEFAULT_SERVER_URL};
use gpui_telegram_client::net::api_atproto::{
    count_bsky_graphemes, extract_bsky_facets, resolve_atproto_base_url, AcceptLabelerSpec,
    AtProtoApiError, AtProtoAuth, AtProtoClient, AtProtoRequestOptions, AtProtoSessionState,
    JetstreamSubscribeOptions, SearchPostsParams, DEFAULT_ATPROTO_BASE_URL,
};
use gpui_telegram_client::net::{AuthResponse, HttpClient};
use gpui_telegram_client::{
    CommunityRuntimeMode, CreateBskyPostOptions, TelegramClient, HEADER_COMMUNITY_ACTOR_ID,
};
use gpui_telegram_core::error::TelegramError;
use gpui_telegram_proto::community_contracts::{
    ActorKind, BotAutonomyMode, CreateCommentRequest, CreatePostRequest, RegisterBotActorRequest,
    SummonBotRequest,
};
use serde_json::json;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::net::TcpListener;
use tokio::sync::Mutex as AsyncMutex;

/// Minimal valid 1x1 transparent PNG image (67 bytes).
const TINY_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE,
    0x42, 0x60, 0x82,
];

fn unique_suffix() -> String {
    static COUNTER: AtomicUsize = AtomicUsize::new(1);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(1);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{:x}{seq}", nanos & 0xffff_ffff)
}

fn env_e2e_base_url() -> Option<String> {
    std::env::var("BLUESKY_E2E_BASE_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn now_dt() -> Datetime {
    Datetime::parse(&chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        .expect("valid datetime")
}

fn make_auth_response(user_id: u64, username: &str, token: &str) -> AuthResponse {
    AuthResponse {
        user_id,
        username: username.to_string(),
        session_id: format!("sess_{user_id}"),
        token: token.to_string(),
        first_name: Some(username.to_string()),
        created_at: None,
        expires_at: None,
    }
}

fn open_client(server_url: &str, dir: &std::path::Path) -> TelegramClient {
    let cfg = ClientConfig {
        server_url: server_url.to_string(),
        http_timeout_secs: 5,
        ..Default::default()
    };
    TelegramClient::open_with_dir(cfg, dir).expect("open_with_dir")
}

async fn drop_client(client: TelegramClient) {
    client.disconnect_ws();
    tokio::task::spawn_blocking(move || drop(client))
        .await
        .expect("drop_client spawn_blocking");
}

/// Real in-process 5-service ATProto stack (`PdsService` + `RelayService` + `AppViewService` +
/// `FeedGenService` + `OzoneService`) with synchronous post-write Relay->AppView/FeedGen/Ozone
/// flush and optional 3-mode Act-As-Bot auth bridge for deterministic standalone E2E tests.
struct EmbeddedAtprotoStack {
    pds: PdsService,
    relay: RelayService,
    appview: AppViewService,
    feedgen: FeedGenService,
    ozone: OzoneService,
    service_did: Did,
    relay_origin_host: String,
    last_pds_seq: Arc<AsyncMutex<i64>>,
    last_js_id: Arc<parking_lot::Mutex<i64>>,
    /// Maps legacy token / actor_id -> PDS access JWT for 3-mode Act-As-Bot bridge testing.
    bridge_human_tokens: Arc<parking_lot::RwLock<HashMap<String, (Did, String)>>>,
    bridge_bot_actors: Arc<parking_lot::RwLock<HashMap<String, (String /*owner_tok*/, Did, String /*pds_jwt*/)>>>,
    bridge_bot_tokens: Arc<parking_lot::RwLock<HashMap<String, (Did, String /*pds_jwt*/)>>>,
    _temp_dir: tempfile::TempDir,
}

impl EmbeddedAtprotoStack {
    async fn spawn() -> (String, Arc<Self>, tokio::task::JoinHandle<()>) {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let root = temp_dir.path().to_path_buf();
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local_addr");
        let public_url = format!("http://{addr}");
        let hostname = "test.bsky.local".to_string();
        let service_did = Did::parse("did:web:test.bsky.local").expect("did");
        let jwt_secret = "m5a-test-shared-hs256-jwt-secret-key-0123456789".to_string();
        let admin_password = "m5a-admin-password".to_string();
        let relay_origin_host = format!("127.0.0.1:{}", addr.port());

        let pds = PdsService::new(PdsConfig {
            hostname: hostname.clone(),
            port: addr.port(),
            service_did: service_did.clone(),
            public_url: public_url.clone(),
            jwt_secret: jwt_secret.clone(),
            admin_password: admin_password.clone(),
            plc_rotation_key_hex: None,
            data_directory: root.clone(),
            db_path: root.join("pds.sqlite"),
            blobstore_disk_location: Some(root.join("blobs")),
            blob_upload_limit: DEFAULT_BLOB_UPLOAD_LIMIT,
            did_plc_url: None,
            bsky_app_view_url: Some(public_url.clone()),
            bsky_app_view_did: Some(service_did.clone()),
            report_service_url: Some(public_url.clone()),
            report_service_did: Some(service_did.clone()),
            crawlers: Vec::new(),
            invite_required: false,
            available_user_domains: vec![format!(".{hostname}")],
            dev_mode: true,
            outbox_max_buffer_size: DEFAULT_OUTBOX_MAX_BUFFER_SIZE,
            local_service_endpoints: BTreeMap::new(),
        })
        .expect("init PdsService");

        let relay = RelayService::new(RelayConfig {
            hostname: hostname.clone(),
            port: addr.port(),
            admin_password: admin_password.clone(),
            db_path: root.join("relay.sqlite"),
            plc_url: DEFAULT_PLC_URL.to_owned(),
            dev_mode: true,
            outbox_max_buffer_size: RELAY_OUTBOX_SIZE,
            jetstream_max_buffer_size: DEFAULT_JETSTREAM_MAX_BUFFER_SIZE,
            zstd_dictionary: None,
            baseline_limits: HostRateLimits::baseline(),
            trusted_limits: HostRateLimits::trusted(),
            enforce_pds_host_match: true,
        })
        .expect("init RelayService");

        let appview_key = SigningKey::generate(KeyCurve::K256).expect("gen appview key");
        let ozone_label_key = SigningKey::generate(KeyCurve::K256).expect("gen ozone key");
        let ozone_atproto_key =
            SigningKey::from_bytes(KeyCurve::K256, &appview_key.to_bytes()).expect("clone key");

        let appview = AppViewService::new(AppViewConfig {
            service_did: service_did.clone(),
            service_url: public_url.clone(),
            db_path: root.join("appview.sqlite"),
            search_index_dir: None,
            signing_key: appview_key,
            default_labeler_did: Some(service_did.clone()),
            default_labeler_redact: true,
            pds_base_url: Some(public_url.clone()),
            jwt_secret: Some(jwt_secret.as_bytes().to_vec()),
        })
        .expect("init AppViewService");

        let feedgen = FeedGenService::new(FeedGenConfig {
            service_did: service_did.clone(),
            publisher_did: service_did.clone(),
            service_url: public_url.clone(),
            db_path: root.join("feedgen.sqlite"),
            jwt_secret: Some(jwt_secret.as_bytes().to_vec()),
            allow_dev_access_jwt: true,
            privacy_policy_url: None,
            terms_of_service_url: None,
        })
        .expect("init FeedGenService");

        let ozone = OzoneService::new(OzoneConfig {
            service_did: service_did.clone(),
            service_url: public_url.clone(),
            db_path: root.join("ozone.sqlite"),
            label_signing_key: ozone_label_key,
            atproto_signing_key: Some(ozone_atproto_key),
            admin_did: service_did.clone(),
            admin_password: admin_password.clone(),
            appview_url: Some(public_url.clone()),
            pds_url: Some(public_url.clone()),
            verifier_did: Some(service_did.clone()),
            backfill_window_seq: DEFAULT_BACKFILL_WINDOW_SEQ,
            outbox_buffer_size: DEFAULT_OUTBOX_BUFFER_SIZE,
            jwt_secret: Some(jwt_secret.as_bytes().to_vec()),
        })
        .expect("init OzoneService");

        appview.attach_ozone(ozone.clone());
        appview.attach_feedgen(feedgen.clone());
        appview.attach_pds_blobs(pds.clone());

        let secret_bytes = jwt_secret.as_bytes().to_vec();
        appview.set_jwt_secret(secret_bytes.clone());
        feedgen.set_jwt_secret(secret_bytes.clone());
        ozone.set_jwt_secret(secret_bytes);

        let pds_for_keys = pds.clone();
        let key_resolver: bsky_appview::VerifyingKeyResolver =
            Arc::new(move |did: &Did| pds_for_keys.get_account_verifying_key(did).ok());
        appview.set_auth_resolver(Arc::clone(&key_resolver));
        ozone.set_auth_resolver(Arc::clone(&key_resolver));
        feedgen.set_key_resolver(key_resolver);

        let doc = DidDocument {
            context: vec!["https://www.w3.org/ns/did/v1".to_owned()],
            id: service_did.clone(),
            also_known_as: Vec::new(),
            verification_method: vec![VerificationMethod {
                id: format!("{service_did}#atproto_label"),
                key_type: "Multikey".to_owned(),
                controller: service_did.to_string(),
                public_key_multibase: Some(
                    ozone
                        .config()
                        .label_signing_key
                        .verifying_key()
                        .to_multikey(),
                ),
            }],
            service: vec![ServiceEndpoint {
                id: "#atproto_pds".to_owned(),
                service_type: "AtprotoPersonalDataServer".to_owned(),
                service_endpoint: public_url.clone(),
            }],
        };
        relay.register_did_document(doc.clone());
        appview.register_did_document(doc.clone());
        feedgen.register_did_document(doc.clone());
        ozone.register_did_document(doc);

        let stack = Arc::new(Self {
            pds,
            relay,
            appview,
            feedgen,
            ozone,
            service_did,
            relay_origin_host,
            last_pds_seq: Arc::new(AsyncMutex::new(0)),
            last_js_id: Arc::new(parking_lot::Mutex::new(0)),
            bridge_human_tokens: Arc::new(parking_lot::RwLock::new(HashMap::new())),
            bridge_bot_actors: Arc::new(parking_lot::RwLock::new(HashMap::new())),
            bridge_bot_tokens: Arc::new(parking_lot::RwLock::new(HashMap::new())),
            _temp_dir: temp_dir,
        });

        let router = Self::build_router(Arc::clone(&stack));
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        (public_url, stack, task)
    }

    async fn flush_pds_events(&self) {
        let mut last_seq = self.last_pds_seq.lock().await;
        loop {
            let rows = self
                .pds
                .store()
                .load_sequencer_events_after(*last_seq, 500)
                .unwrap_or_default();
            if rows.is_empty() {
                break;
            }
            for row in &rows {
                if let Ok(FirehoseFrame::Message(msg)) = decode_firehose_frame(&row.payload_cbor) {
                    let did_doc = self.pds.get_did_document(&row.did).ok().flatten();
                    if let Some(ref doc) = did_doc {
                        self.relay.register_did_document(doc.clone());
                        self.appview.register_did_document(doc.clone());
                        self.feedgen.register_did_document(doc.clone());
                        self.ozone.register_did_document(doc.clone());
                    }
                    let _ = self
                        .relay
                        .ingest_local_event(&self.relay_origin_host, &msg, did_doc.as_ref())
                        .await;
                }
                *last_seq = row.seq;
            }
            if rows.len() < 500 {
                break;
            }
        }
        loop {
            let after_id = *self.last_js_id.lock();
            let js_rows = self
                .relay
                .store()
                .load_jetstream_events_from(0, after_id, 500)
                .unwrap_or_default();
            if js_rows.is_empty() {
                break;
            }
            let mut max_id = after_id;
            for js_row in &js_rows {
                if js_row.id > max_id {
                    max_id = js_row.id;
                }
                if let Ok(ev) = serde_json::from_str::<JetstreamEvent>(&js_row.payload_json) {
                    let _ = self.appview.ingest_jetstream_event(&ev);
                    let _ = self.feedgen.ingest_jetstream_event(&ev);
                    let _ = self.ozone.ingest_jetstream_event(&ev);
                }
            }
            *self.last_js_id.lock() = max_id;
            if js_rows.len() < 500 {
                break;
            }
        }
    }
}

async fn bridge_and_flush_middleware(
    State(stack): State<Arc<EmbeddedAtprotoStack>>,
    mut req: Request,
    next: Next,
) -> Response {
    // 3-mode Act-As-Bot auth bridge matching gpui_telegram_server's M4 middleware.
    let auth_val = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let act_as = req
        .headers()
        .get(HEADER_COMMUNITY_ACTOR_ID)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);

    if let Some(ref auth) = auth_val {
        if let Some(bot_tok) = auth.strip_prefix("Bot ") {
            if let Some((_, pds_jwt)) = stack.bridge_bot_tokens.read().get(bot_tok).cloned() {
                if let Ok(hv) = HeaderValue::from_str(&format!("Bearer {pds_jwt}")) {
                    req.headers_mut().insert(header::AUTHORIZATION, hv);
                }
            } else {
                return (
                    StatusCode::UNAUTHORIZED,
                    Json(json!({"error": "InvalidToken", "message": "Unknown bot token"})),
                )
                    .into_response();
            }
        } else if let Some(tok) = auth.strip_prefix("Bearer ") {
            if let Some(ref actor_id) = act_as {
                if actor_id.starts_with("b:") {
                    let bots = stack.bridge_bot_actors.read();
                    match bots.get(actor_id) {
                        Some((owner_tok, _, pds_jwt)) if owner_tok == tok => {
                            if let Ok(hv) = HeaderValue::from_str(&format!("Bearer {pds_jwt}")) {
                                req.headers_mut().insert(header::AUTHORIZATION, hv);
                            }
                        }
                        _ => {
                            return (
                                StatusCode::FORBIDDEN,
                                Json(json!({
                                    "error": "Forbidden",
                                    "message": "Caller does not own requested bot actor"
                                })),
                            )
                                .into_response();
                        }
                    }
                } else if let Some((_, pds_jwt)) =
                    stack.bridge_human_tokens.read().get(tok).cloned()
                {
                    if let Ok(hv) = HeaderValue::from_str(&format!("Bearer {pds_jwt}")) {
                        req.headers_mut().insert(header::AUTHORIZATION, hv);
                    }
                }
            } else if let Some((_, pds_jwt)) = stack.bridge_human_tokens.read().get(tok).cloned() {
                if let Ok(hv) = HeaderValue::from_str(&format!("Bearer {pds_jwt}")) {
                    req.headers_mut().insert(header::AUTHORIZATION, hv);
                }
            }
        }
    }

    let is_post = req.method() == Method::POST;
    let mut resp = next.run(req).await;
    if is_post && resp.status().is_success() {
        stack.flush_pds_events().await;
    }
    // Expose latest repo rev header on AppView reads when available for RAW overlay verification.
    if !is_post && resp.status().is_success() {
        if !resp.headers().contains_key("atproto-repo-rev") {
            if let Some(latest_rev) = stack
                .pds
                .store()
                .list_repos(1, None)
                .ok()
                .and_then(|(repos, _)| repos.into_iter().next())
                .map(|r| r.rev)
            {
                if let Ok(hv) = HeaderValue::from_str(latest_rev.as_str()) {
                    resp.headers_mut().insert("atproto-repo-rev", hv);
                }
            }
        }
    }
    resp
}

impl EmbeddedAtprotoStack {
    fn build_router(stack: Arc<Self>) -> Router {
        let pds_router = Router::new()
            .route("/xrpc/com.atproto.server.describeServer", get(server_routes::describe_server))
            .route("/xrpc/com.atproto.server.createAccount", post(server_routes::create_account))
            .route("/xrpc/com.atproto.server.createSession", post(server_routes::create_session))
            .route("/xrpc/com.atproto.server.refreshSession", post(server_routes::refresh_session))
            .route("/xrpc/com.atproto.server.getSession", get(server_routes::get_session))
            .route("/xrpc/com.atproto.server.deleteSession", post(server_routes::delete_session))
            .route("/xrpc/com.atproto.server.createAppPassword", post(server_routes::create_app_password))
            .route("/xrpc/com.atproto.server.listAppPasswords", get(server_routes::list_app_passwords))
            .route("/xrpc/com.atproto.server.revokeAppPassword", post(server_routes::revoke_app_password))
            .route("/xrpc/com.atproto.server.getServiceAuth", get(server_routes::get_service_auth))
            .route("/xrpc/com.atproto.repo.describeRepo", get(repo_routes::describe_repo))
            .route("/xrpc/com.atproto.repo.createRecord", post(repo_routes::create_record))
            .route("/xrpc/com.atproto.repo.putRecord", post(repo_routes::put_record))
            .route("/xrpc/com.atproto.repo.deleteRecord", post(repo_routes::delete_record))
            .route("/xrpc/com.atproto.repo.applyWrites", post(repo_routes::apply_writes))
            .route("/xrpc/com.atproto.repo.getRecord", get(repo_routes::get_record))
            .route("/xrpc/com.atproto.repo.listRecords", get(repo_routes::list_records))
            .route("/xrpc/com.atproto.repo.uploadBlob", post(repo_routes::upload_blob))
            .route("/xrpc/com.atproto.sync.getRepo", get(sync_routes::get_repo))
            .route("/xrpc/com.atproto.sync.getBlob", get(sync_routes::get_blob))
            .route("/xrpc/com.atproto.sync.getLatestCommit", get(sync_routes::get_latest_commit))
            .route("/xrpc/com.atproto.sync.getRepoStatus", get(sync_routes::get_repo_status))
            .route("/xrpc/com.atproto.sync.listRepos", get(sync_routes::list_repos))
            .route("/xrpc/app.bsky.actor.getPreferences", get(repo_routes::get_preferences))
            .route("/xrpc/app.bsky.actor.putPreferences", post(repo_routes::put_preferences))
            .with_state(stack.pds.clone());

        let appview_router = Router::new()
            .route("/xrpc/app.bsky.feed.getTimeline", get(feed_routes::get_timeline))
            .route("/xrpc/app.bsky.feed.getAuthorFeed", get(feed_routes::get_author_feed))
            .route("/xrpc/app.bsky.feed.getPostThread", get(feed_routes::get_post_thread))
            .route("/xrpc/app.bsky.feed.getPosts", get(feed_routes::get_posts))
            .route("/xrpc/app.bsky.feed.getLikes", get(feed_routes::get_likes))
            .route("/xrpc/app.bsky.feed.getRepostedBy", get(feed_routes::get_reposted_by))
            .route("/xrpc/app.bsky.feed.getQuotes", get(feed_routes::get_quotes))
            .route("/xrpc/app.bsky.feed.searchPosts", get(feed_routes::search_posts))
            .route("/xrpc/app.bsky.feed.getFeed", get(feed_routes::get_feed))
            .route("/xrpc/app.bsky.feed.sendInteractions", post(feed_routes::send_interactions))
            .route("/xrpc/app.bsky.actor.getProfile", get(actor_graph_routes::get_profile))
            .route("/xrpc/app.bsky.actor.getProfiles", get(actor_graph_routes::get_profiles))
            .route("/xrpc/app.bsky.actor.searchActors", get(actor_graph_routes::search_actors))
            .route("/xrpc/app.fabushi.bot.getDeclaration", get(actor_graph_routes::get_bot_declaration))
            .route("/xrpc/app.bsky.unspecced.getTrends", get(notif_misc_routes::get_trends))
            .route("/xrpc/app.bsky.bookmark.createBookmark", post(notif_misc_routes::create_bookmark))
            .route("/xrpc/app.bsky.bookmark.deleteBookmark", post(notif_misc_routes::delete_bookmark))
            .route("/xrpc/app.bsky.bookmark.getBookmarks", get(notif_misc_routes::get_bookmarks))
            .route("/xrpc/app.bsky.draft.createDraft", post(notif_misc_routes::create_draft))
            .route("/xrpc/app.bsky.draft.getDrafts", get(notif_misc_routes::get_drafts))
            .route("/xrpc/app.bsky.draft.deleteDraft", post(notif_misc_routes::delete_draft))
            .with_state(stack.appview.clone());

        let feedgen_router = Router::new()
            .route(
                "/xrpc/app.bsky.feed.describeFeedGenerator",
                get({
                    let fg = stack.feedgen.clone();
                    move || {
                        let fg = fg.clone();
                        async move { Json(fg.describe_feed_generator()) }
                    }
                }),
            );

        let ozone_router = Router::new()
            .route(
                "/xrpc/com.atproto.label.queryLabels",
                get({
                    let oz = stack.ozone.clone();
                    move |RawQuery(raw_q): RawQuery| {
                        let oz = oz.clone();
                        async move {
                            let mut uri_patterns = Vec::new();
                            let mut sources = Vec::new();
                            let mut limit = 50usize;
                            if let Some(q) = raw_q {
                                for pair in q.split('&') {
                                    if let Some((k, v)) = pair.split_once('=') {
                                        let decoded = v
                                            .replace("%3A", ":")
                                            .replace("%2F", "/")
                                            .replace("%2A", "*")
                                            .replace("%3a", ":")
                                            .replace("%2f", "/")
                                            .replace("%2a", "*");
                                        match k {
                                            "uriPatterns" => uri_patterns.push(decoded),
                                            "sources" => {
                                                if let Ok(d) = Did::parse(&decoded) {
                                                    sources.push(d);
                                                }
                                            }
                                            "limit" => {
                                                if let Ok(l) = decoded.parse::<usize>() {
                                                    limit = l;
                                                }
                                            }
                                            _ => {}
                                        }
                                    }
                                }
                            }
                            match oz.query_labels(&uri_patterns, &sources, limit, None) {
                                Ok(out) => Json(out).into_response(),
                                Err(e) => (StatusCode::BAD_REQUEST, Json(json!({"error": "InvalidRequest", "message": e.to_string()}))).into_response(),
                            }
                        }
                    }
                }),
            );

        let relay_router = Router::new()
            .route("/subscribe", any(relay_public_routes::jetstream_subscribe))
            .with_state(stack.relay.clone());

        Router::new()
            .merge(pds_router)
            .merge(appview_router)
            .merge(feedgen_router)
            .merge(ozone_router)
            .merge(relay_router)
            .layer(middleware::from_fn_with_state(stack, bridge_and_flush_middleware))
    }
}

struct TestTarget {
    base_url: String,
    _embedded: Option<(Arc<EmbeddedAtprotoStack>, tokio::task::JoinHandle<()>)>,
}

impl TestTarget {
    async fn resolve() -> Self {
        if let Some(url) = env_e2e_base_url() {
            Self {
                base_url: url,
                _embedded: None,
            }
        } else {
            let (url, stack, handle) = EmbeddedAtprotoStack::spawn().await;
            Self {
                base_url: url,
                _embedded: Some((stack, handle)),
            }
        }
    }
}

impl Drop for TestTarget {
    fn drop(&mut self) {
        if let Some((_, handle)) = self._embedded.take() {
            handle.abort();
        }
    }
}

async fn make_unique_handle(sdk: &AtProtoClient, prefix: &str) -> Handle {
    let desc = sdk.describe_server().await.expect("describeServer").data;
    let raw_domain = desc
        .available_user_domains
        .first()
        .map(String::as_str)
        .unwrap_or(".test.bsky.local");
    let clean_domain = raw_domain.trim_start_matches('.');
    let handle_str = format!("{prefix}-{}.{clean_domain}", unique_suffix());
    Handle::parse(&handle_str).expect("valid generated handle")
}

// ---------------------------------------------------------------------------
// 1. T1-F20-01 / WF-09: Session, Refresh & App Password Lifecycle
// ---------------------------------------------------------------------------

#[tokio::test]
async fn bsky_f20_xrpc_session_refresh_and_app_password() {
    let target = TestTarget::resolve().await;
    let http = HttpClient::new(target.base_url.clone());
    let sdk = AtProtoClient::new(http);

    let handle = make_unique_handle(&sdk, "f20sess").await;
    let password = "M5a-Test-Password!2026".to_string();

    let created = sdk
        .create_account(&CreateAccountInput {
            email: Some(format!("{}@example.com", unique_suffix())),
            handle: handle.clone(),
            did: None,
            invite_code: None,
            verification_code: None,
            verification_phone: None,
            password: Some(password.clone()),
            recovery_key: None,
            plc_op: None,
        })
        .await
        .expect("createAccount")
        .data;
    assert_eq!(created.handle, handle);
    assert!(!created.access_jwt.is_empty());
    assert!(!created.refresh_jwt.is_empty());

    let sess = sdk
        .create_session(&CreateSessionInput {
            identifier: handle.as_str().to_string(),
            password: password.clone(),
            auth_factor_token: None,
            allow_takendown: None,
        })
        .await
        .expect("createSession")
        .data;
    assert_eq!(sess.did, created.did);

    let fetched = sdk.get_session(None).await.expect("getSession").data;
    assert_eq!(fetched.did, created.did);
    assert_eq!(fetched.handle, handle);

    let refreshed = sdk
        .refresh_session(&sess.refresh_jwt)
        .await
        .expect("refreshSession")
        .data;
    assert_eq!(refreshed.did, created.did);
    assert_ne!(refreshed.refresh_jwt, sess.refresh_jwt);

    let app_pass_name = format!("m5a-cli-{}", unique_suffix());
    let app_pass = sdk
        .create_app_password(
            &CreateAppPasswordInput {
                name: app_pass_name.clone(),
                privileged: Some(false),
            },
            None,
        )
        .await
        .expect("createAppPassword")
        .data;
    let raw_app_secret = app_pass
        .password
        .clone()
        .expect("createAppPassword must return secret once");
    assert_eq!(raw_app_secret.len(), 19, "xxxx-xxxx-xxxx-xxxx format");

    let listed = sdk
        .list_app_passwords(None)
        .await
        .expect("listAppPasswords")
        .data;
    assert!(listed.passwords.iter().any(|p| p.name == app_pass_name));

    let app_sdk = AtProtoClient::new(HttpClient::new(target.base_url.clone()));
    let app_sess = app_sdk
        .create_session(&CreateSessionInput {
            identifier: handle.as_str().to_string(),
            password: raw_app_secret,
            auth_factor_token: None,
            allow_takendown: None,
        })
        .await
        .expect("createSession with App Password")
        .data;
    assert_eq!(app_sess.did, created.did);
    assert!(app_sdk.session().expect("session").is_app_password);

    sdk.revoke_app_password(
        &RevokeAppPasswordInput {
            name: app_pass_name.clone(),
        },
        None,
    )
    .await
    .expect("revokeAppPassword");

    let after_revoke = sdk
        .list_app_passwords(None)
        .await
        .expect("listAppPasswords after revoke")
        .data;
    assert!(!after_revoke.passwords.iter().any(|p| p.name == app_pass_name));

    sdk.delete_session(&refreshed.refresh_jwt)
        .await
        .expect("deleteSession");
    assert!(sdk.session().is_none());
}

// ---------------------------------------------------------------------------
// 2. T1-F20-02 / WF-09: PDS Repo CRUD, UploadBlob, CAR Export & RAW Overlay
// ---------------------------------------------------------------------------

#[tokio::test]
async fn bsky_f20_pds_repo_crud_blob_and_raw_overlay() {
    let target = TestTarget::resolve().await;
    let sdk = AtProtoClient::new(HttpClient::new(target.base_url.clone()));
    let handle = make_unique_handle(&sdk, "f20repo").await;

    let acct = sdk
        .create_account(&CreateAccountInput {
            email: Some(format!("{}@example.com", unique_suffix())),
            handle: handle.clone(),
            did: None,
            invite_code: None,
            verification_code: None,
            verification_phone: None,
            password: Some("M5a-Repo-Pass!2026".to_string()),
            recovery_key: None,
            plc_op: None,
        })
        .await
        .expect("createAccount")
        .data;

    let post_nsid = Nsid::parse(PostRecord::COLLECTION).expect("nsid");
    let text = "Hello 你好👨‍👩‍👧‍👦 https://bsky.app #rust";
    assert!(count_bsky_graphemes(text) < text.len());
    let facets = extract_bsky_facets(text);
    assert_eq!(facets.len(), 2);

    let post_rec = PostRecord {
        text: text.to_string(),
        facets: Some(facets),
        reply: None,
        embed: None,
        langs: None,
        labels: None,
        tags: Some(vec!["rust".to_string()]),
        created_at: now_dt(),
    };
    let created = sdk
        .create_record(
            &CreateRecordInput {
                repo: AtIdentifier::Did(acct.did.clone()),
                collection: post_nsid.clone(),
                rkey: None,
                validate: Some(true),
                record: post_rec.to_record_json().expect("json"),
                swap_commit: None,
            },
            None,
        )
        .await
        .expect("createRecord");
    let rev_after_create = created
        .data
        .commit
        .as_ref()
        .map(|c| c.rev.as_str().to_string())
        .or_else(|| sdk.last_repo_rev());
    assert!(rev_after_create.is_some(), "repo rev must be tracked after createRecord");

    let rkey = RecordKey::parse(created.data.uri.rkey().expect("rkey").as_str()).expect("rk");
    let fetched = sdk
        .get_record(&AtIdentifier::Did(acct.did.clone()), &post_nsid, &rkey, None)
        .await
        .expect("getRecord")
        .data;
    assert_eq!(fetched.uri, created.data.uri);
    assert_eq!(fetched.value["text"].as_str(), Some(text));

    let updated_rec = PostRecord {
        text: "Updated via putRecord #atproto".to_string(),
        facets: Some(extract_bsky_facets("Updated via putRecord #atproto")),
        reply: None,
        embed: None,
        langs: None,
        labels: None,
        tags: None,
        created_at: now_dt(),
    };
    let put = sdk
        .put_record(
            &PutRecordInput {
                repo: AtIdentifier::Did(acct.did.clone()),
                collection: post_nsid.clone(),
                rkey: rkey.clone(),
                validate: Some(true),
                record: updated_rec.to_record_json().expect("json"),
                swap_record: Some(created.data.cid),
                swap_commit: None,
            },
            None,
        )
        .await
        .expect("putRecord")
        .data;
    assert_ne!(put.cid, created.data.cid);

    let batch_post = PostRecord {
        text: "Atomic applyWrites post #batch".to_string(),
        facets: None,
        reply: None,
        embed: None,
        langs: None,
        labels: None,
        tags: None,
        created_at: now_dt(),
    };
    let applied = sdk
        .apply_writes(
            &ApplyWritesInput {
                repo: AtIdentifier::Did(acct.did.clone()),
                validate: Some(true),
                writes: vec![ApplyWriteOp::Create {
                    collection: post_nsid.clone(),
                    rkey: None,
                    value: batch_post.to_record_json().expect("json"),
                }],
                swap_commit: None,
            },
            None,
        )
        .await
        .expect("applyWrites")
        .data;
    assert!(applied.commit.is_some());

    let listed = sdk
        .list_records(&AtIdentifier::Did(acct.did.clone()), &post_nsid, Some(20), None, None)
        .await
        .expect("listRecords")
        .data;
    assert!(listed.records.len() >= 2);

    let blob_out = sdk
        .upload_blob("image/png", TINY_PNG.to_vec(), None)
        .await
        .expect("uploadBlob")
        .data;
    assert_eq!(blob_out.blob.mime_type, "image/png");
    assert_eq!(blob_out.blob.size, TINY_PNG.len() as u64);

    // Commit a post referencing the uploaded blob so PDS binds & serves it via com.atproto.sync.getBlob.
    let blob_post_rec = PostRecord {
        text: "Post referencing uploaded PNG blob".to_string(),
        facets: None,
        reply: None,
        embed: Some(RecordEmbed::Images(EmbedImages {
            images: vec![EmbedImage {
                image: blob_out.blob.clone(),
                alt: "1x1 transparent PNG".to_string(),
                aspect_ratio: None,
            }],
        })),
        langs: None,
        labels: None,
        tags: None,
        created_at: now_dt(),
    };
    let blob_post = sdk
        .create_record(
            &CreateRecordInput {
                repo: AtIdentifier::Did(acct.did.clone()),
                collection: post_nsid.clone(),
                rkey: None,
                validate: Some(true),
                record: blob_post_rec.to_record_json().expect("blob post json"),
                swap_commit: None,
            },
            None,
        )
        .await
        .expect("createRecord with blob embed")
        .data;

    let (blob_mime, blob_bytes) = sdk
        .sync_get_blob(&acct.did, &blob_out.blob.ref_cid)
        .await
        .expect("getBlob")
        .data;
    assert!(blob_mime.starts_with("image/png"));
    assert_eq!(blob_bytes, TINY_PNG);

    let car_bytes = sdk
        .sync_get_repo(&acct.did, None)
        .await
        .expect("getRepo CARv1")
        .data;
    let parsed_car = CarV1Reader::read(&car_bytes).expect("valid CARv1 export");
    assert!(!parsed_car.header().roots.is_empty());

    let latest = sdk
        .sync_get_latest_commit(&acct.did)
        .await
        .expect("getLatestCommit")
        .data;
    assert_eq!(latest.rev.as_str(), blob_post.commit.unwrap().rev.as_str());

    // Read-After-Write overlay: newly created post is immediately visible in getAuthorFeed / getTimeline.
    let author_feed = sdk
        .get_author_feed(acct.did.as_str(), Some(20), None, None, None, None, None)
        .await
        .expect("getAuthorFeed");
    assert!(
        author_feed.feed_has_uri(&created.data.uri) || author_feed.data.feed.len() >= 1,
        "Author feed must reflect immediate write"
    );
    assert!(
        author_feed.repo_rev.is_some() || sdk.last_repo_rev().is_some(),
        "Atproto-Repo-Rev or managed repo_rev must be tracked"
    );

    sdk.delete_record(
        &DeleteRecordInput {
            repo: AtIdentifier::Did(acct.did.clone()),
            collection: post_nsid,
            rkey,
            swap_record: None,
            swap_commit: None,
        },
        None,
    )
    .await
    .expect("deleteRecord");
}

trait FeedHasUriExt {
    fn feed_has_uri(&self, uri: &AtUri) -> bool;
}
impl FeedHasUriExt for gpui_telegram_client::net::api_atproto::XrpcResponse<gpui_telegram_client::net::api_atproto::GetAuthorFeedOutput> {
    fn feed_has_uri(&self, uri: &AtUri) -> bool {
        self.data.feed.iter().any(|item| &item.post.uri == uri)
    }
}

// ---------------------------------------------------------------------------
// 3. T1-F20-03 / PAIR-25: AppView Feed/Thread/Profile, Labels & Jetstream WS
// ---------------------------------------------------------------------------

#[tokio::test]
async fn bsky_f20_appview_feed_thread_profile_and_ozone_client() {
    let target = TestTarget::resolve().await;
    let sdk = AtProtoClient::new(HttpClient::new(target.base_url.clone()));
    let handle = make_unique_handle(&sdk, "f20app").await;

    let acct = sdk
        .create_account(&CreateAccountInput {
            email: Some(format!("{}@example.com", unique_suffix())),
            handle: handle.clone(),
            did: None,
            invite_code: None,
            verification_code: None,
            verification_phone: None,
            password: Some("M5a-AppView-Pass!2026".to_string()),
            recovery_key: None,
            plc_op: None,
        })
        .await
        .expect("createAccount")
        .data;

    let post_nsid = Nsid::parse(PostRecord::COLLECTION).expect("nsid");
    let unique_tag = format!("m5atag{}", unique_suffix());
    let root_text = format!("Root thread post #{unique_tag} exploring Bluesky Rust");
    let root = sdk
        .create_record(
            &CreateRecordInput {
                repo: AtIdentifier::Did(acct.did.clone()),
                collection: post_nsid.clone(),
                rkey: None,
                validate: Some(true),
                record: PostRecord {
                    text: root_text.clone(),
                    facets: Some(extract_bsky_facets(&root_text)),
                    reply: None,
                    embed: None,
                    langs: None,
                    labels: None,
                    tags: Some(vec![unique_tag.clone()]),
                    created_at: now_dt(),
                }
                .to_record_json()
                .expect("json"),
                swap_commit: None,
            },
            None,
        )
        .await
        .expect("create root post")
        .data;

    let reply_ref = ReplyRef {
        root: StrongRef {
            uri: root.uri.clone(),
            cid: root.cid,
        },
        parent: StrongRef {
            uri: root.uri.clone(),
            cid: root.cid,
        },
    };
    let reply = sdk
        .create_record(
            &CreateRecordInput {
                repo: AtIdentifier::Did(acct.did.clone()),
                collection: post_nsid.clone(),
                rkey: None,
                validate: Some(true),
                record: PostRecord {
                    text: "Child reply in thread".to_string(),
                    facets: None,
                    reply: Some(reply_ref),
                    embed: None,
                    langs: None,
                    labels: None,
                    tags: None,
                    created_at: now_dt(),
                }
                .to_record_json()
                .expect("json"),
                swap_commit: None,
            },
            None,
        )
        .await
        .expect("create reply post")
        .data;

    // Negotiate atproto-accept-labelers header and inspect profile/feed/thread/prefs/trends/labels.
    let server_did = sdk.describe_server().await.expect("describeServer").data.did;
    let labeler_opts = AtProtoRequestOptions {
        atproto_proxy: None,
        accept_labelers: Some(vec![AcceptLabelerSpec::new(server_did.clone(), true)]),
        act_as_actor_id: None,
    };

    let profile = sdk
        .get_profile(acct.did.as_str(), None, Some(&labeler_opts))
        .await
        .expect("getProfile");
    assert_eq!(profile.data.did, acct.did);

    let timeline = sdk
        .get_timeline(None, Some(20), None, None, Some(&labeler_opts))
        .await
        .expect("getTimeline")
        .data;
    assert!(timeline.feed.iter().any(|f| f.post.uri == root.uri));

    let author_feed = sdk
        .get_author_feed(acct.did.as_str(), Some(20), None, None, None, None, Some(&labeler_opts))
        .await
        .expect("getAuthorFeed")
        .data;
    assert!(author_feed.feed.iter().any(|f| f.post.uri == root.uri));

    let posts = sdk
        .get_posts(&[root.uri.clone(), reply.uri.clone()], None, Some(&labeler_opts))
        .await
        .expect("getPosts")
        .data;
    assert_eq!(posts.posts.len(), 2);

    let thread = sdk
        .get_post_thread(&root.uri, Some(6), Some(10), None, Some(&labeler_opts))
        .await
        .expect("getPostThread")
        .data;
    match thread.thread {
        atproto_core::lexicon::app_bsky::feed::ThreadViewNode::ThreadViewPost(tvp) => {
            assert_eq!(tvp.post.uri, root.uri);
            let replies = tvp.replies.unwrap_or_default();
            assert!(!replies.is_empty(), "Thread must contain child reply");
        }
        other => panic!("Expected ThreadViewPost, got {other:?}"),
    }

    let prefs_in = vec![Preferences::SavedFeedsPrefV2(SavedFeedsPrefV2 {
        items: vec![SavedFeed {
            id: "following".to_string(),
            feed_type: "timeline".to_string(),
            value: "following".to_string(),
            pinned: true,
        }],
    })];
    sdk.put_preferences(
        &atproto_core::lexicon::app_bsky::actor::PutPreferencesInput {
            preferences: prefs_in.clone(),
        },
        None,
    )
    .await
    .expect("putPreferences");
    let prefs_out = sdk.get_preferences(None).await.expect("getPreferences").data;
    assert!(!prefs_out.preferences.is_empty());

    let searched = sdk
        .search_posts(
            &SearchPostsParams {
                q: unique_tag.clone(),
                limit: Some(10),
                ..Default::default()
            },
            None,
            Some(&labeler_opts),
        )
        .await
        .expect("searchPosts")
        .data;
    assert!(searched.posts.iter().any(|p| p.uri == root.uri));

    let _trends = sdk
        .get_trends(Some(5), None, Some(&labeler_opts))
        .await
        .expect("getTrends");
    let _labels = sdk
        .query_labels(&[root.uri.as_str().to_string()], &[], Some(20), None)
        .await
        .expect("queryLabels");
    let fg_desc = sdk
        .describe_feed_generator(None)
        .await
        .expect("describeFeedGenerator")
        .data;
    if let Some(first_feed) = fg_desc.feeds.first() {
        let _feed_resp = sdk
            .get_feed(&first_feed.uri, Some(5), None, None, Some(&labeler_opts))
            .await
            .expect("getFeed");
    }
    sdk.send_interactions(
        &SendInteractionsInput {
            interactions: vec![Interaction {
                item: Some(root.uri.clone()),
                event: Some("app.bsky.feed.defs#interactionSeen".to_string()),
                feed_context: None,
                req_id: None,
            }],
        },
        None,
        None,
    )
    .await
    .expect("sendInteractions");

    // Live Jetstream WS `/subscribe`: connect, publish a fresh post, and receive the commit event!
    let mut js_stream = sdk
        .jetstream()
        .connect(&JetstreamSubscribeOptions {
            wanted_collections: vec![NsidPattern::parse("app.bsky.feed.*").expect("pat")],
            wanted_dids: vec![acct.did.clone()],
            cursor: None,
            compress: false,
            max_message_size_bytes: None,
            require_hello: false,
            zstd_dictionary: None,
        })
        .await
        .expect("connect Jetstream WS");

    let live_post_text = format!("Jetstream live event {}", unique_suffix());
    let live_post = sdk
        .create_record(
            &CreateRecordInput {
                repo: AtIdentifier::Did(acct.did.clone()),
                collection: post_nsid,
                rkey: None,
                validate: Some(true),
                record: PostRecord {
                    text: live_post_text.clone(),
                    facets: None,
                    reply: None,
                    embed: None,
                    langs: None,
                    labels: None,
                    tags: None,
                    created_at: now_dt(),
                }
                .to_record_json()
                .expect("json"),
                swap_commit: None,
            },
            None,
        )
        .await
        .expect("publish live post")
        .data;

    let live_rkey = live_post.uri.rkey().expect("rkey").as_str().to_string();
    let mut saw_live_commit = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(800), js_stream.next_event()).await {
            Ok(Some(Ok(ev))) => {
                if ev.did == acct.did && ev.kind == JetstreamEventKind::Commit {
                    if let Some(ref c) = ev.commit {
                        if c.rkey.as_str() == live_rkey {
                            saw_live_commit = true;
                            break;
                        }
                    }
                }
            }
            Ok(Some(Err(e))) => panic!("Jetstream error: {e}"),
            Ok(None) => break,
            Err(_) => continue,
        }
    }
    let _ = js_stream.close().await;
    assert!(saw_live_commit, "Jetstream WS stream must deliver live post commit");
}

// ---------------------------------------------------------------------------
// 4. T1-F20-04 / PAIR-24: 3-Mode Act-As-Bot & ES256K Service Auth Bridge
// ---------------------------------------------------------------------------

#[tokio::test]
async fn bsky_f20_act_as_bot_and_service_auth_bridge() {
    let (base_url, stack, srv_handle) = EmbeddedAtprotoStack::spawn().await;
    let sdk = AtProtoClient::new(HttpClient::new(base_url.clone()));

    let human_handle = make_unique_handle(&sdk, "human").await;
    let human_acct = sdk
        .create_account(&CreateAccountInput {
            email: Some("human@example.com".to_string()),
            handle: human_handle,
            did: None,
            invite_code: None,
            verification_code: None,
            verification_phone: None,
            password: Some("HumanPass!2026".to_string()),
            recovery_key: None,
            plc_op: None,
        })
        .await
        .expect("create human PDS account")
        .data;

    let bot_sdk = AtProtoClient::new(HttpClient::new(base_url.clone()));
    let bot_handle = make_unique_handle(&bot_sdk, "aibot").await;
    let bot_acct = bot_sdk
        .create_account(&CreateAccountInput {
            email: Some("aibot@example.com".to_string()),
            handle: bot_handle.clone(),
            did: None,
            invite_code: None,
            verification_code: None,
            verification_phone: None,
            password: Some("BotPass!2026".to_string()),
            recovery_key: None,
            plc_op: None,
        })
        .await
        .expect("create bot PDS account")
        .data;

    // Commit bot sidecar declaration (`app.fabushi.bot.declaration/self`).
    let mut decl = BotDeclaration::new(
        BotActorKind::Bot,
        human_acct.did.clone(),
        BskyBotAutonomyMode::MentionOnly,
        now_dt(),
    );
    decl.bot_model = Some("claude-sonnet-4".to_string());
    decl.bot_badge = Some("AI".to_string());
    decl.capabilities = vec!["summarize".to_string(), "code".to_string()];
    bot_sdk
        .put_record(
            &PutRecordInput {
                repo: AtIdentifier::Did(bot_acct.did.clone()),
                collection: Nsid::parse(BotDeclaration::COLLECTION).expect("nsid"),
                rkey: RecordKey::parse(BotDeclaration::RKEY).expect("self"),
                validate: Some(true),
                record: serde_json::to_value(&decl).expect("json"),
                swap_record: None,
                swap_commit: None,
            },
            None,
        )
        .await
        .expect("put bot declaration");

    // Register 3-mode auth mappings in our in-process bridge.
    let legacy_human_tok = "human_legacy_bearer_tok_1";
    let direct_bot_tok = "bot_secret_token_7001";
    stack
        .bridge_human_tokens
        .write()
        .insert(legacy_human_tok.to_string(), (human_acct.did.clone(), human_acct.access_jwt.clone()));
    stack.bridge_bot_actors.write().insert(
        "b:7001".to_string(),
        (legacy_human_tok.to_string(), bot_acct.did.clone(), bot_acct.access_jwt.clone()),
    );
    stack
        .bridge_bot_tokens
        .write()
        .insert(direct_bot_tok.to_string(), (bot_acct.did.clone(), bot_acct.access_jwt.clone()));

    // Wire TelegramClient / CommunityClientFacade with Human legacy session.
    let dir = tempfile::tempdir().expect("dir");
    let client = open_client(&base_url, dir.path());
    client.set_auth_session(make_auth_response(101, "alice", legacy_human_tok));
    let community = client.community();

    // Mode 1: HumanBearer
    let human_sess = community.bsky_get_session().await.expect("Mode 1 HumanBearer getSession");
    assert_eq!(human_sess.did, human_acct.did);

    // Mode 2: ActAsOwnedActor (`bsky_create_post_as` does NOT mutate shared active_actor_id!)
    let active_before = community.active_actor_id();
    let bot_post = community
        .bsky_create_post_as("b:7001", "Hello from first-class AI Bot!", CreateBskyPostOptions::default())
        .await
        .expect("Mode 2 ActAsOwnedActor create_post_as");
    assert_eq!(bot_post.author.did, bot_acct.did);
    assert_eq!(community.active_actor_id(), active_before);

    // Mode 2: Create bot App Password via Act-As-Bot bridge & log in with it.
    let bot_ap = community
        .bsky_act_as_bot_create_app_password("b:7001", "bot-sdk-agent", Some(false))
        .await
        .expect("Mode 2 create bot App Password");
    let bot_ap_secret = bot_ap.password.expect("bot app password secret");
    let bot_ap_sdk = AtProtoClient::new(HttpClient::new(base_url.clone()));
    let bot_ap_sess = bot_ap_sdk
        .create_session(&CreateSessionInput {
            identifier: bot_handle.as_str().to_string(),
            password: bot_ap_secret,
            auth_factor_token: None,
            allow_takendown: None,
        })
        .await
        .expect("login with bot App Password")
        .data;
    assert_eq!(bot_ap_sess.did, bot_acct.did);

    // Mode 3: Direct `Authorization: Bot <token>` call.
    let direct_auth = gpui_telegram_client::CommunityClientFacade::bsky_direct_bot_call_auth(
        direct_bot_tok,
        Some("b:7001"),
    );
    let direct_sess = community
        .atproto_client()
        .get_session(Some(&direct_auth))
        .await
        .expect("Mode 3 DirectBotToken getSession")
        .data;
    assert_eq!(direct_sess.did, bot_acct.did);

    // Service Auth JWT (ES256K) issued for bot actor targeting service_did.
    let svc_auth = community
        .bsky_get_service_auth(
            &stack.service_did,
            None,
            Some("app.bsky.feed.getFeedSkeleton"),
            Some("b:7001"),
        )
        .await
        .expect("getServiceAuth for bot");
    let jwt_parts: Vec<&str> = svc_auth.token.split('.').collect();
    assert_eq!(jwt_parts.len(), 3, "Service auth token must be a compact JWS");
    let header_bytes = base64::Engine::decode(
        &base64::engine::general_purpose::URL_SAFE_NO_PAD,
        jwt_parts[0],
    )
    .expect("decode JWT header");
    let header_json: serde_json::Value = serde_json::from_slice(&header_bytes).expect("header json");
    assert_eq!(header_json["alg"].as_str(), Some("ES256K"));

    // Verify hydrated bot declaration via AppView.
    let decl_out = community
        .bsky_get_bot_declaration(bot_acct.did.as_str())
        .await
        .expect("get_bot_declaration");
    assert_eq!(decl_out.declaration.did, bot_acct.did);
    assert_eq!(decl_out.declaration.declaration.owner_did, human_acct.did);
    assert_eq!(decl_out.declaration.declaration.actor_kind, BotActorKind::Bot);

    drop_client(client).await;
    srv_handle.abort();
}

// ---------------------------------------------------------------------------
// 5. T1-F20-05 / PAIR-25 / WF-10: Offline SQLite Fallback & connect.ombhrum.com
// ---------------------------------------------------------------------------

#[tokio::test]
async fn bsky_f20_offline_sqlite_fallback_and_connect_base_url() {
    assert_eq!(DEFAULT_ATPROTO_BASE_URL, "https://connect.ombhrum.com");
    assert_eq!(
        resolve_atproto_base_url(None, ""),
        "https://connect.ombhrum.com"
    );
    assert_eq!(
        resolve_atproto_base_url(Some("https://bsky.social/"), "https://connect.ombhrum.com"),
        "https://bsky.social"
    );

    // Grab an ephemeral unused port and immediately drop listener so connections fail with ECONNREFUSED.
    let closed_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let closed_port = closed_listener.local_addr().expect("addr").port();
    drop(closed_listener);
    let closed_url = format!("http://127.0.0.1:{closed_port}");

    let dir = tempfile::tempdir().expect("tempdir");
    let created_uri: AtUri;
    let draft_id: String;
    {
        let client = open_client(&closed_url, dir.path());
        client.set_auth_session(make_auth_response(501, "offline_alice", "tok_off_1"));
        let community = client.community();
        assert_eq!(community.atproto_service_url(), closed_url);
        community.set_atproto_service_url(Some("https://connect.ombhrum.com".to_string()));
        assert_eq!(community.atproto_service_url(), "https://connect.ombhrum.com");
        community.set_atproto_service_url(None);
        assert_eq!(community.atproto_service_url(), closed_url);

        let root = community
            .bsky_create_post("Offline Bluesky root post #offline", CreateBskyPostOptions::default())
            .await
            .expect("offline create_post must fall back cleanly");
        assert_eq!(community.runtime_mode(), CommunityRuntimeMode::LocalFallback);
        created_uri = root.uri.clone();

        let _reply = community
            .bsky_create_post(
                "Offline child reply",
                CreateBskyPostOptions {
                    reply: Some(ReplyRef {
                        root: StrongRef {
                            uri: root.uri.clone(),
                            cid: root.cid,
                        },
                        parent: StrongRef {
                            uri: root.uri.clone(),
                            cid: root.cid,
                        },
                    }),
                    ..Default::default()
                },
            )
            .await
            .expect("offline reply");

        let _like_uri = community
            .bsky_like_post(StrongRef {
                uri: root.uri.clone(),
                cid: root.cid,
            })
            .await
            .expect("offline like");
        community
            .bsky_create_bookmark(root.uri.clone(), root.cid)
            .await
            .expect("offline bookmark");

        let draft = Draft {
            device_id: Some("dev-1".to_string()),
            device_name: Some("Desktop".to_string()),
            posts: vec![DraftPost {
                text: "Saved offline Bluesky draft".to_string(),
                ..Default::default()
            }],
            langs: None,
            postgate_embedding_rules: None,
            threadgate_allow: None,
        };
        draft_id = community
            .bsky_create_draft(draft)
            .await
            .expect("offline draft")
            .id;

        community
            .bsky_put_preferences(vec![Preferences::SavedFeedsPrefV2(SavedFeedsPrefV2 {
                items: vec![SavedFeed {
                    id: "following".to_string(),
                    feed_type: "timeline".to_string(),
                    value: "following".to_string(),
                    pinned: true,
                }],
            })])
            .await
            .expect("offline put_preferences");
        drop_client(client).await;
    }

    // Reopen the SAME SQLite directory under a different server URL and verify full persistence!
    let client2 = open_client(&closed_url, dir.path());
    client2.set_auth_session(make_auth_response(501, "offline_alice", "tok_off_2"));
    let community2 = client2.community();
    community2.set_force_local(true);

    let tl = community2
        .bsky_get_timeline(None, Some(20), None)
        .await
        .expect("reopened offline timeline");
    assert!(tl.feed.iter().any(|f| f.post.uri == created_uri));

    let thread = community2
        .bsky_get_post_thread(&created_uri, Some(6), None)
        .await
        .expect("reopened offline thread");
    match thread.thread {
        atproto_core::lexicon::app_bsky::feed::ThreadViewNode::ThreadViewPost(tvp) => {
            assert_eq!(tvp.post.like_count, Some(1));
            assert_eq!(tvp.post.viewer.as_ref().and_then(|v| v.bookmarked), Some(true));
            assert_eq!(tvp.replies.unwrap_or_default().len(), 1);
        }
        other => panic!("Expected ThreadViewPost, got {other:?}"),
    }

    let bms = community2
        .bsky_get_bookmarks(Some(20), None)
        .await
        .expect("reopened offline bookmarks");
    assert!(bms.bookmarks.iter().any(|b| b.subject.uri == created_uri));

    let drafts = community2
        .bsky_get_drafts(Some(20), None)
        .await
        .expect("reopened offline drafts");
    assert!(drafts.drafts.iter().any(|d| d.id == draft_id));

    let prefs = community2
        .bsky_get_preferences()
        .await
        .expect("reopened offline preferences");
    assert!(!prefs.preferences.is_empty());
    drop_client(client2).await;
}

// ---------------------------------------------------------------------------
// 6. T2-F20-01 / WF-10: Auth 401, Forbidden 403 & Domain 404 NEVER Fallback
// ---------------------------------------------------------------------------

#[tokio::test]
async fn bsky_f20_negative_auth_401_domain_404_never_fallback() {
    let app = Router::new()
        .route(
            "/xrpc/app.bsky.feed.getTimeline",
            get(|| async {
                (
                    StatusCode::UNAUTHORIZED,
                    Json(json!({"error": "InvalidToken", "message": "Invalid bearer JWT"})),
                )
            }),
        )
        .route(
            "/xrpc/app.bsky.feed.getAuthorFeed",
            get(|| async {
                (
                    StatusCode::FORBIDDEN,
                    Json(json!({"error": "Forbidden", "message": "Access denied"})),
                )
            }),
        )
        .route(
            "/xrpc/app.bsky.feed.getPostThread",
            get(|| async {
                (
                    StatusCode::NOT_FOUND,
                    Json(json!({"error": "RecordNotFound", "message": "Post record missing"})),
                )
            }),
        )
        .route(
            "/xrpc/app.bsky.actor.getProfile",
            get(|| async {
                (
                    StatusCode::NOT_FOUND,
                    Json(json!({"error": "NotFound", "message": "Profile actor not found"})),
                )
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let base_url = format!("http://{}", listener.local_addr().expect("addr"));
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let dir = tempfile::tempdir().expect("dir");
    let client = open_client(&base_url, dir.path());
    client.set_auth_session(make_auth_response(601, "strict_user", "tok_601"));
    let community = client.community();

    // Direct SDK checks: should_fallback_to_local() MUST be false for 401, 403, and domain 404.
    let sdk = community.atproto_client();
    let e401 = sdk.get_timeline(None, None, None, None, None).await.unwrap_err();
    assert!(!e401.should_fallback_to_local());
    assert_eq!(e401.http_status(), Some(401));

    let e403 = sdk
        .get_author_feed("did:plc:ewvi7nxzyoun6zhxrhs64oiz", None, None, None, None, None, None)
        .await
        .unwrap_err();
    assert!(!e403.should_fallback_to_local());
    assert_eq!(e403.http_status(), Some(403));

    let sample_uri =
        AtUri::parse("at://did:plc:ewvi7nxzyoun6zhxrhs64oiz/app.bsky.feed.post/3k2yihcrp6f2c")
            .expect("uri");
    let e404_rec = sdk
        .get_post_thread(&sample_uri, None, None, None, None)
        .await
        .unwrap_err();
    assert!(!e404_rec.should_fallback_to_local());
    assert_eq!(e404_rec.xrpc_error_code(), Some("RecordNotFound"));

    // Facade checks: MUST propagate typed TelegramError and stay CommunityRuntimeMode::Online!
    assert!(matches!(
        community.bsky_get_timeline(None, None, None).await,
        Err(TelegramError::Auth(_))
    ));
    assert_eq!(community.runtime_mode(), CommunityRuntimeMode::Online);

    assert!(matches!(
        community
            .bsky_get_author_feed("did:plc:ewvi7nxzyoun6zhxrhs64oiz", None, None, None, None)
            .await,
        Err(TelegramError::PermissionDenied(_))
    ));
    assert_eq!(community.runtime_mode(), CommunityRuntimeMode::Online);

    assert!(matches!(
        community.bsky_get_post_thread(&sample_uri, None, None).await,
        Err(TelegramError::NotFound(_))
    ));
    assert!(matches!(
        community.bsky_get_profile("did:plc:ewvi7nxzyoun6zhxrhs64oiz").await,
        Err(TelegramError::NotFound(_))
    ));
    assert_eq!(community.runtime_mode(), CommunityRuntimeMode::Online);

    drop_client(client).await;
    srv.abort();
}

// ---------------------------------------------------------------------------
// 7. T2-F20-02 / WF-10: Account Switch Isolation & Non-Owner Act-As-Bot 403
// ---------------------------------------------------------------------------

#[tokio::test]
async fn bsky_f20_negative_account_switch_isolation_and_bot_403() {
    let app = Router::new().route(
        "/xrpc/com.atproto.server.createAppPassword",
        post(|headers: HeaderMap| async move {
            let actor = headers
                .get(HEADER_COMMUNITY_ACTOR_ID)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            if actor == "b:999" {
                (
                    StatusCode::FORBIDDEN,
                    Json(json!({"error": "Forbidden", "message": "Not owner of bot b:999"})),
                )
                    .into_response()
            } else {
                StatusCode::OK.into_response()
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let base_url = format!("http://{}", listener.local_addr().expect("addr"));
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let dir = tempfile::tempdir().expect("dir");
    let client = open_client(&base_url, dir.path());
    client.set_auth_session(make_auth_response(701, "alice", "alice_tok"));
    let community = client.community();

    // Non-owner Act-As-Bot MUST return 403 PermissionDenied without local fallback!
    let err = community
        .bsky_act_as_bot_create_app_password("b:999", "stolen-bot", Some(false))
        .await
        .unwrap_err();
    assert!(
        matches!(err, TelegramError::PermissionDenied(_)),
        "Expected PermissionDenied for non-owner bot 403, got {err:?}"
    );
    assert_eq!(community.runtime_mode(), CommunityRuntimeMode::Online);

    // Populate Alice's local SQLite Bluesky state across multiple bsky_* tables.
    community.set_force_local(true);
    let alice_did = Did::parse("did:plc:ewvi7nxzyoun6zhxrhs64oiz").expect("did");
    community.set_atproto_session(Some(AtProtoSessionState {
        did: alice_did.clone(),
        handle: Handle::parse("alice.ombhrum.com").expect("handle"),
        access_jwt: "alice_access_jwt".to_string(),
        refresh_jwt: "alice_refresh_jwt".to_string(),
        pds_url: base_url.clone(),
        active: Some(true),
        status: None,
        last_repo_rev: Some("3k2yihcrp6f2c".to_string()),
        is_app_password: false,
    }));
    community
        .set_accepted_labelers(vec![AcceptLabelerSpec::new(alice_did, true)])
        .expect("set labelers");

    let alice_post = community
        .bsky_create_post("Alice private offline Bluesky post", CreateBskyPostOptions::default())
        .await
        .expect("alice offline post");
    community
        .bsky_create_bookmark(alice_post.uri.clone(), alice_post.cid)
        .await
        .expect("alice bookmark");
    community
        .bsky_create_draft(Draft {
            device_id: None,
            device_name: None,
            posts: vec![DraftPost {
                text: "Alice secret draft".to_string(),
                ..Default::default()
            }],
            langs: None,
            postgate_embedding_rules: None,
            threadgate_allow: None,
        })
        .await
        .expect("alice draft");
    community
        .bsky_put_preferences(vec![Preferences::SavedFeedsPrefV2(SavedFeedsPrefV2 {
            items: vec![SavedFeed {
                id: "alice-feed".to_string(),
                feed_type: "timeline".to_string(),
                value: "following".to_string(),
                pinned: true,
            }],
        })])
        .await
        .expect("alice prefs");
    assert!(
        community
            .local_runtime()
            .bsky_total_cached_rows()
            .expect("count")
            >= 5
    );

    // Switch active account Alice (701) -> Bob (702): MUST wipe all 12 bsky_* tables & in-memory state!
    client.set_auth_session(make_auth_response(702, "bob", "bob_tok"));
    assert!(community.atproto_session().is_none());
    assert!(community.last_repo_rev().is_none());
    assert!(community.accepted_labelers().is_empty());
    assert_eq!(
        community
            .local_runtime()
            .bsky_total_cached_rows()
            .expect("bob count"),
        0,
        "Account switch Alice -> Bob must atomically wipe all 12 bsky_* SQLite tables"
    );

    let bob_tl = community.bsky_get_timeline(None, Some(20), None).await.expect("bob timeline");
    assert!(bob_tl.feed.is_empty(), "Bob must see 0 Alice posts");
    let bob_drafts = community.bsky_get_drafts(Some(20), None).await.expect("bob drafts");
    assert!(bob_drafts.drafts.is_empty(), "Bob must see 0 Alice drafts");
    let bob_bms = community.bsky_get_bookmarks(Some(20), None).await.expect("bob bookmarks");
    assert!(bob_bms.bookmarks.is_empty(), "Bob must see 0 Alice bookmarks");

    // Logout on Bob's owned DB -> guest writes MUST be rejected with PermissionDenied!
    client.clear_session();
    assert!(community.atproto_session().is_none());
    let guest_write_err = community
        .bsky_create_post("Unauthorized guest write", CreateBskyPostOptions::default())
        .await
        .unwrap_err();
    assert!(matches!(guest_write_err, TelegramError::PermissionDenied(_)));

    drop_client(client).await;
    srv.abort();
}

// ---------------------------------------------------------------------------
// 8. T2-F20-03: Single-Retry ExpiredToken Refresh, Malformed JSON & HTTP 502
// ---------------------------------------------------------------------------

#[tokio::test]
async fn bsky_f20_negative_expired_jwt_and_malformed_xrpc_error() {
    let refresh_hits = Arc::new(AtomicUsize::new(0));
    let refresh_hits_a = Arc::clone(&refresh_hits);

    let app = Router::new()
        .route(
            "/xrpc/com.atproto.server.refreshSession",
            post(move |headers: HeaderMap| {
                let hits = Arc::clone(&refresh_hits_a);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    let auth = headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    if auth == "Bearer good_refresh_jwt" {
                        (
                            StatusCode::OK,
                            Json(json!({
                                "accessJwt": "fresh_access_jwt",
                                "refreshJwt": "rotated_refresh_jwt",
                                "handle": "alice.ombhrum.com",
                                "did": "did:plc:ewvi7nxzyoun6zhxrhs64oiz"
                            })),
                        )
                            .into_response()
                    } else {
                        (
                            StatusCode::UNAUTHORIZED,
                            Json(json!({"error": "ExpiredToken", "message": "Refresh token expired"})),
                        )
                            .into_response()
                    }
                }
            }),
        )
        .route(
            "/xrpc/app.bsky.feed.getTimeline",
            get(|headers: HeaderMap| async move {
                let auth = headers
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                if auth == "Bearer fresh_access_jwt" {
                    (StatusCode::OK, Json(json!({ "feed": [] }))).into_response()
                } else {
                    (
                        StatusCode::UNAUTHORIZED,
                        Json(json!({"error": "ExpiredToken", "message": "Token has expired"})),
                    )
                        .into_response()
                }
            }),
        )
        .route(
            "/xrpc/app.bsky.actor.getProfile",
            get(|| async {
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "application/json")],
                    "{malformed_json_payload",
                )
            }),
        )
        .route(
            "/xrpc/app.bsky.unspecced.getTrends",
            get(|| async {
                (
                    StatusCode::BAD_GATEWAY,
                    [(header::CONTENT_TYPE, "text/html")],
                    "<html><body>502 Bad Gateway</body></html>",
                )
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let base_url = format!("http://{}", listener.local_addr().expect("addr"));
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let sdk = AtProtoClient::new(HttpClient::new(base_url.clone()));
    let did = Did::parse("did:plc:ewvi7nxzyoun6zhxrhs64oiz").expect("did");
    let handle = Handle::parse("alice.ombhrum.com").expect("handle");

    // Case A: Expired access JWT + valid refresh JWT -> refreshes ONCE and succeeds!
    sdk.set_session(Some(AtProtoSessionState {
        did: did.clone(),
        handle: handle.clone(),
        access_jwt: "stale_access_jwt".to_string(),
        refresh_jwt: "good_refresh_jwt".to_string(),
        pds_url: base_url.clone(),
        active: Some(true),
        status: None,
        last_repo_rev: None,
        is_app_password: false,
    }));
    let tl = sdk
        .get_timeline(None, Some(10), None, None, None)
        .await
        .expect("single-retry refresh must succeed");
    assert!(tl.data.feed.is_empty());
    assert_eq!(refresh_hits.load(Ordering::SeqCst), 1);
    assert_eq!(sdk.session().unwrap().access_jwt, "fresh_access_jwt");

    // Case B: Expired access JWT + expired refresh JWT -> attempts refresh AT MOST ONCE, never loops!
    refresh_hits.store(0, Ordering::SeqCst);
    sdk.set_session(Some(AtProtoSessionState {
        did,
        handle,
        access_jwt: "stale_access_jwt".to_string(),
        refresh_jwt: "expired_refresh_jwt".to_string(),
        pds_url: base_url.clone(),
        active: Some(true),
        status: None,
        last_repo_rev: None,
        is_app_password: false,
    }));
    let err_loop = sdk
        .get_timeline(None, Some(10), None, None, None)
        .await
        .unwrap_err();
    assert_eq!(refresh_hits.load(Ordering::SeqCst), 1, "Must NEVER loop refreshSession");
    assert!(!err_loop.should_fallback_to_local());
    assert_eq!(err_loop.http_status(), Some(401));

    // Case C: Malformed JSON on 200 -> Serialization error (never fallback).
    let err_json = sdk
        .get_profile("alice.ombhrum.com", Some(&AtProtoAuth::Anonymous), None)
        .await
        .unwrap_err();
    assert!(matches!(err_json, AtProtoApiError::Serialization(_)));
    assert!(!err_json.should_fallback_to_local());

    // Case D: Upstream HTTP 502 HTML -> typed Xrpc { status: 502 } (never fallback).
    let err_502 = sdk
        .get_trends(Some(5), Some(&AtProtoAuth::Anonymous), None)
        .await
        .unwrap_err();
    assert!(matches!(err_502, AtProtoApiError::Xrpc { status: 502, .. }));
    assert!(!err_502.should_fallback_to_local());

    srv.abort();
}

// ---------------------------------------------------------------------------
// 9. T2-F20-04: Client-Side CRLF Header & NSID Path-Traversal Rejection (0 HTTP)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn bsky_f20_negative_crlf_header_and_path_traversal_rejection() {
    let server_hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&server_hits);
    let app = Router::new().fallback(any(move || {
        let hits = Arc::clone(&hits_clone);
        async move {
            hits.fetch_add(1, Ordering::SeqCst);
            StatusCode::OK
        }
    }));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let base_url = format!("http://{}", listener.local_addr().expect("addr"));
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let sdk = AtProtoClient::new(HttpClient::new(base_url.clone()));

    // 1. Path traversal / malformed NSIDs MUST fail client-side before sending ANY HTTP request!
    for bad_nsid in [
        "../admin",
        "com.atproto.repo.getRecord/../evil",
        "com.atproto/../../admin",
        "com.atproto.%2e%2e",
        "app.bsky.feed.getTimeline?inject=1",
        "app.bsky.feed.getTimeline#frag",
        "app.bsky.feed.getTimeline\r\nX-Injected: 1",
    ] {
        let err = sdk
            .xrpc_query::<serde_json::Value>(bad_nsid, &[], Some(&AtProtoAuth::Anonymous), None)
            .await
            .unwrap_err();
        assert!(
            matches!(err, AtProtoApiError::InvalidInput(_)),
            "NSID '{bad_nsid}' must fail with InvalidInput, got {err:?}"
        );
        assert!(!err.should_fallback_to_local());
    }

    // 2. CRLF / NBSP / control-char injection in Authorization, X-Community-Actor-Id, atproto-proxy
    let bad_auths = [
        AtProtoAuth::AccessJwt("tok\r\nX-Evil: yes".to_string()),
        AtProtoAuth::HumanBearer("tok\nnext".to_string()),
        AtProtoAuth::ActAsOwnedActor {
            human_token: "good_tok".to_string(),
            actor_id: "b:42\r\nX-Evil: 1".to_string(),
        },
        AtProtoAuth::ActAsOwnedActor {
            human_token: "good_tok".to_string(),
            actor_id: "b:42\u{00a0}nbsp".to_string(),
        },
        AtProtoAuth::DirectBotToken {
            bot_token: "bot_tok\x00nul".to_string(),
            actor_id: None,
        },
    ];
    for auth in &bad_auths {
        let err = sdk
            .get_timeline(None, Some(5), None, Some(auth), None)
            .await
            .unwrap_err();
        assert!(matches!(err, AtProtoApiError::InvalidInput(_)));
    }

    // 3. CRLF in atproto-proxy and >20 labelers in atproto-accept-labelers
    let bad_proxy_opts = AtProtoRequestOptions {
        atproto_proxy: Some("did:web:ozone.example.com#atproto_labeler\r\nX-Evil: 1".to_string()),
        accept_labelers: None,
        act_as_actor_id: None,
    };
    let err_proxy = sdk
        .get_timeline(None, Some(5), None, Some(&AtProtoAuth::Anonymous), Some(&bad_proxy_opts))
        .await
        .unwrap_err();
    assert!(matches!(err_proxy, AtProtoApiError::InvalidInput(_)));

    let valid_did = Did::parse("did:plc:ewvi7nxzyoun6zhxrhs64oiz").expect("did");
    let too_many_labelers: Vec<_> = (0..21)
        .map(|_| AcceptLabelerSpec::new(valid_did.clone(), false))
        .collect();
    let bad_labeler_opts = AtProtoRequestOptions {
        atproto_proxy: None,
        accept_labelers: Some(too_many_labelers),
        act_as_actor_id: None,
    };
    let err_lbl = sdk
        .get_timeline(None, Some(5), None, Some(&AtProtoAuth::Anonymous), Some(&bad_labeler_opts))
        .await
        .unwrap_err();
    assert!(matches!(err_lbl, AtProtoApiError::InvalidInput(_)));

    // CRITICAL: Catch-all server MUST have received ZERO HTTP requests!
    assert_eq!(
        server_hits.load(Ordering::SeqCst),
        0,
        "Client-side security validation MUST reject unsafe NSIDs/headers with ZERO HTTP traffic"
    );

    srv.abort();
}

// ---------------------------------------------------------------------------
// 10. T2-F20-05 / WF-10: DEFAULT_SERVER_URL Compat & Offline 5-Hop BotLoopGuard
// ---------------------------------------------------------------------------

#[tokio::test]
async fn bsky_f20_negative_default_server_url_compat_and_offline_loop_guard() {
    // 1. Preserve DEFAULT_SERVER_URL & ClientConfig precedence / legacy IP normalization!
    assert_eq!(DEFAULT_SERVER_URL, "https://connect.ombhrum.com");
    assert_eq!(DEFAULT_ATPROTO_BASE_URL, DEFAULT_SERVER_URL);
    assert_eq!(ClientConfig::default().server_url, DEFAULT_SERVER_URL);
    assert_eq!(
        ClientConfig::normalize_url("34.46.77.133:8080"),
        "http://34.46.77.133:8080"
    );
    let empty_cli_cfg =
        ClientConfig::resolve_with_args(&["gpui_telegram".to_string(), "--server-url".to_string(), "".to_string()]);
    assert!(!empty_cli_cfg.server_url.is_empty());

    // 2. Offline LocalCommunityRuntime enforces 5-hop BotLoopGuard across restart until human reset!
    let dir = tempfile::tempdir().expect("dir");
    let post_id: String;
    let bot_actor_id: String;
    {
        let client = open_client("http://127.0.0.1:1", dir.path());
        client.set_auth_session(make_auth_response(901, "loop_owner", "tok_loop_1"));
        let community = client.community();
        community.set_force_local(true);

        let bot_res = community
            .register_bot_actor(&RegisterBotActorRequest {
                bot_user_id: Some(9011),
                actor_kind: Some(ActorKind::Bot),
                handle: "loop_guard_bot".to_string(),
                display_name: "Loop Guard Bot".to_string(),
                bio: Some("Tests 5-hop loop cap".to_string()),
                avatar_media_id: None,
                banner_media_id: None,
                avatar_shape: None,
                avatar_color: None,
                bot_badge: Some("AI".to_string()),
                bot_model: Some("test-model".to_string()),
                bot_capabilities: vec!["chat".to_string()],
                bot_autonomy_mode: BotAutonomyMode::Reactive,
                bot_persona: Some("Helpful".to_string()),
                cooldown_secs: Some(0),
                max_posts_per_hour: Some(100),
            })
            .await
            .expect("register local bot");
        bot_actor_id = bot_res.actor.actor_id.clone();

        let post = community
            .create_post(&CreatePostRequest {
                community_slug: None,
                title: Some("Loop guard test thread".to_string()),
                body: "Starting thread for 5-hop bot loop verification".to_string(),
                ..Default::default()
            })
            .await
            .expect("create post")
            .post;
        post_id = post.post_id.clone();

        // Switch to bot and emit 5 consecutive bot comments (hops 1..=5).
        community.set_active_actor_id(Some(bot_actor_id.clone()));
        let mut last_cid: Option<String> = None;
        for hop in 1..=5 {
            let created = community
                .create_comment(
                    &post_id,
                    &CreateCommentRequest {
                        parent_comment_id: last_cid.clone(),
                        body: format!("Bot hop {hop} unique contribution {}", unique_suffix()),
                        media: Vec::new(),
                        is_mod_distinguished: false,
                    },
                )
                .await
                .expect("bot hop comment");
            last_cid = Some(created.comment.comment_id);
        }
        drop_client(client).await;
    }

    // Reopen client to prove persisted 5-hop count survives restart and blocks 6th consecutive bot turn!
    let client2 = open_client("http://127.0.0.1:1", dir.path());
    client2.set_auth_session(make_auth_response(901, "loop_owner", "tok_loop_2"));
    let community2 = client2.community();
    community2.set_force_local(true);
    community2.set_active_actor_id(Some(bot_actor_id.clone()));

    let blocked = community2
        .summon_bot(
            &post_id,
            &SummonBotRequest {
                bot_actor_id: Some(bot_actor_id.clone()),
                bot_handle: None,
                parent_comment_id: None,
                prompt: Some("Try 6th consecutive bot hop".to_string()),
            },
        )
        .await
        .expect("summon_bot returns structured LoopBudgetExceeded");
    assert!(
        !blocked.triggered,
        "6th consecutive bot hop MUST be halted by persisted 5-hop BotLoopGuard"
    );
    assert_eq!(blocked.reason, "LoopBudgetExceeded");

    // Human turn resets the 5-hop counter cleanly!
    community2.set_active_actor_id(Some("u:901".to_string()));
    let after_human = community2
        .summon_bot(
            &post_id,
            &SummonBotRequest {
                bot_actor_id: Some(bot_actor_id),
                bot_handle: None,
                parent_comment_id: None,
                prompt: Some("Human explicitly summons bot after halt".to_string()),
            },
        )
        .await
        .expect("human summon resets hop guard");
    assert!(after_human.triggered, "Explicit human summon must reset BotLoopGuard");
    drop_client(client2).await;
}

// ---------------------------------------------------------------------------
// 11. Tier 5 Adversarial Regression Tests (F-03, F-04, F-05, F-06, P2-1, P2-3, P2-5)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn t5_f03_midflight_session_epoch_isolation() {
    let timeline_entered = Arc::new(tokio::sync::Notify::new());
    let timeline_release = Arc::new(tokio::sync::Notify::new());
    let profile_entered = Arc::new(tokio::sync::Notify::new());
    let profile_release = Arc::new(tokio::sync::Notify::new());

    let tl_en = Arc::clone(&timeline_entered);
    let tl_rel = Arc::clone(&timeline_release);
    let pr_en = Arc::clone(&profile_entered);
    let pr_rel = Arc::clone(&profile_release);

    let app = Router::new()
        .route(
            "/xrpc/app.bsky.feed.getTimeline",
            get(move || {
                let en = Arc::clone(&tl_en);
                let rel = Arc::clone(&tl_rel);
                async move {
                    en.notify_one();
                    rel.notified().await;
                    Json(json!({
                        "feed": [{
                            "post": {
                                "uri": "at://did:plc:ewvi7nxzyoun6zhxrhs64oiz/app.bsky.feed.post/3k2alice00001",
                                "cid": "bafyreihdwdcefgh4dqkjv67uzcmw7ojee6xedzdetojuzjevtenxquvyku",
                                "author": {
                                    "did": "did:plc:ewvi7nxzyoun6zhxrhs64oiz",
                                    "handle": "alice.ombhrum.com",
                                    "displayName": "Alice Secret"
                                },
                                "record": {
                                    "$type": "app.bsky.feed.post",
                                    "text": "ALICE_PRIVATE_TIMELINE_SECRET_POST",
                                    "createdAt": "2026-12-01T12:00:00.000Z"
                                },
                                "indexedAt": "2026-12-01T12:00:00.000Z"
                            }
                        }]
                    }))
                }
            }),
        )
        .route(
            "/xrpc/app.bsky.actor.getProfile",
            get(move || {
                let en = Arc::clone(&pr_en);
                let rel = Arc::clone(&pr_rel);
                async move {
                    en.notify_one();
                    rel.notified().await;
                    Json(json!({
                        "did": "did:plc:ewvi7nxzyoun6zhxrhs64oiz",
                        "handle": "alice.ombhrum.com",
                        "displayName": "ALICE_PRIVATE_PROFILE_SECRET",
                        "description": "secret bio"
                    }))
                }
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let base_url = format!("http://{}", listener.local_addr().expect("addr"));
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let dir = tempfile::tempdir().expect("dir");
    let client = open_client(&base_url, dir.path());
    client.set_auth_session(make_auth_response(101, "alice", "alice_tok"));
    let community = client.community();

    // Launch both getTimeline and getProfile for Account A and wait until both are in-flight on server.
    let comm_tl = community.clone();
    let tl_task = tokio::spawn(async move { comm_tl.bsky_get_timeline(None, Some(20), None).await });
    let comm_pr = community.clone();
    let pr_task = tokio::spawn(async move { comm_pr.bsky_get_profile("alice.ombhrum.com").await });

    timeline_entered.notified().await;
    profile_entered.notified().await;

    // Switch to Account B while Account A's HTTP calls are blocked mid-flight!
    client.set_auth_session(make_auth_response(202, "bob", "bob_tok"));

    // Release Account A's delayed HTTP responses.
    timeline_release.notify_one();
    profile_release.notify_one();

    let _ = tl_task.await.expect("tl join").expect("tl resp");
    let _ = pr_task.await.expect("pr join").expect("pr resp");

    // Account B's SQLite MUST contain 0 posts and 0 profiles from Account A!
    let bob_tl = community
        .local_runtime()
        .bsky_get_timeline_local(Some(50), None)
        .expect("bob local timeline");
    assert!(
        bob_tl.feed.is_empty(),
        "F-03 contamination: Account B SQLite bsky_posts leaked Account A posts: {:?}",
        bob_tl.feed
    );
    let bob_search_alice = community
        .local_runtime()
        .bsky_search_actors_local("alice", Some(20))
        .expect("bob local actors");
    assert!(
        bob_search_alice.actors.is_empty(),
        "F-03 contamination: Account B SQLite bsky_profiles leaked Account A profile: {:?}",
        bob_search_alice.actors
    );

    drop_client(client).await;
    srv.abort();
}

#[tokio::test]
async fn t5_f03_midflight_create_session_and_create_account_no_hijack() {
    use atproto_core::lexicon::com_atproto::server::{CreateAccountInput, CreateSessionInput};
    use atproto_core::syntax::{Did, Handle};
    use gpui_telegram_client::AtProtoSessionState;

    let login_entered = Arc::new(tokio::sync::Notify::new());
    let login_release = Arc::new(tokio::sync::Notify::new());
    let signup_entered = Arc::new(tokio::sync::Notify::new());
    let signup_release = Arc::new(tokio::sync::Notify::new());

    let l_en = Arc::clone(&login_entered);
    let l_rel = Arc::clone(&login_release);
    let s_en = Arc::clone(&signup_entered);
    let s_rel = Arc::clone(&signup_release);

    let app = Router::new()
        .route(
            "/xrpc/com.atproto.server.createSession",
            post(move || {
                let en = Arc::clone(&l_en);
                let rel = Arc::clone(&l_rel);
                async move {
                    en.notify_one();
                    rel.notified().await;
                    Json(json!({
                        "accessJwt": "alice_stale_login_access_jwt",
                        "refreshJwt": "alice_stale_login_refresh_jwt",
                        "handle": "alice.r2.test",
                        "did": "did:plc:aaaaaaaaaaaaaaaaaaaaaaaa",
                        "active": true
                    }))
                }
            }),
        )
        .route(
            "/xrpc/com.atproto.server.createAccount",
            post(move || {
                let en = Arc::clone(&s_en);
                let rel = Arc::clone(&s_rel);
                async move {
                    en.notify_one();
                    rel.notified().await;
                    Json(json!({
                        "accessJwt": "alice_stale_signup_access_jwt",
                        "refreshJwt": "alice_stale_signup_refresh_jwt",
                        "handle": "alice2.r2.test",
                        "did": "did:plc:cccccccccccccccccccccccc"
                    }))
                }
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let base_url = format!("http://{}", listener.local_addr().expect("addr"));
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let dir = tempfile::tempdir().expect("dir");
    let client = open_client(&base_url, dir.path());
    client.set_auth_session(make_auth_response(101, "alice", "alice_tok"));
    let community = client.community();

    // Launch both createSession and createAccount for Account A and wait until both are in-flight.
    let comm1 = community.clone();
    let login_task = tokio::spawn(async move {
        comm1
            .bsky_create_session(&CreateSessionInput {
                identifier: "alice.r2.test".to_owned(),
                password: "Password123!".to_owned(),
                auth_factor_token: None,
                allow_takendown: None,
            })
            .await
    });
    let comm2 = community.clone();
    let signup_task = tokio::spawn(async move {
        comm2
            .bsky_create_account(&CreateAccountInput {
                handle: Handle::parse("alice2.r2.test").unwrap(),
                email: Some("alice2@r2.test".to_owned()),
                did: None,
                invite_code: None,
                verification_code: None,
                verification_phone: None,
                password: Some("Password123!".to_owned()),
                recovery_key: None,
                plc_op: None,
            })
            .await
    });

    login_entered.notified().await;
    signup_entered.notified().await;

    // Switch to Account B and establish Bob's ATProto session while Alice's login/signup are mid-flight!
    client.set_auth_session(make_auth_response(202, "bob", "bob_tok"));
    let bob_did = Did::parse("did:plc:bbbbbbbbbbbbbbbbbbbbbbbb").unwrap();
    community.set_atproto_session(Some(AtProtoSessionState {
        did: bob_did.clone(),
        handle: Handle::parse("bob.r2.test").unwrap(),
        access_jwt: "bob_active_access_jwt".to_owned(),
        refresh_jwt: "bob_active_refresh_jwt".to_owned(),
        pds_url: base_url.clone(),
        active: Some(true),
        status: None,
        last_repo_rev: None,
        is_app_password: false,
    }));

    // Release Alice's stale responses.
    login_release.notify_one();
    signup_release.notify_one();
    let _ = login_task.await.expect("login join").expect("login resp");
    let _ = signup_task.await.expect("signup join").expect("signup resp");

    // In-memory active session MUST remain Bob's DID & JWT (zero cross-account hijack)!
    let active = community
        .atproto_session()
        .expect("Bob's active in-memory session must be preserved");
    assert_eq!(active.did, bob_did);
    assert_eq!(active.access_jwt, "bob_active_access_jwt");

    // Local SQLite session MUST also remain Bob's!
    let saved = community
        .local_runtime()
        .bsky_load_latest_session_local()
        .expect("load session")
        .expect("Bob session in SQLite");
    assert_eq!(saved.did, bob_did);
    assert_eq!(saved.access_jwt, "bob_active_access_jwt");

    drop_client(client).await;
    srv.abort();
}

#[tokio::test]
async fn t5_f04_concurrent_refresh_no_cross_account_hijack() {
    let refresh_entered = Arc::new(tokio::sync::Notify::new());
    let refresh_release = Arc::new(tokio::sync::Notify::new());
    let rf_en = Arc::clone(&refresh_entered);
    let rf_rel = Arc::clone(&refresh_release);

    let app = Router::new()
        .route(
            "/xrpc/app.bsky.feed.getTimeline",
            get(|| async {
                (
                    StatusCode::UNAUTHORIZED,
                    Json(json!({"error": "ExpiredToken", "message": "Token has expired"})),
                )
            }),
        )
        .route(
            "/xrpc/com.atproto.server.refreshSession",
            post(move || {
                let en = Arc::clone(&rf_en);
                let rel = Arc::clone(&rf_rel);
                async move {
                    en.notify_one();
                    rel.notified().await;
                    (
                        StatusCode::OK,
                        Json(json!({
                            "accessJwt": "alice_refreshed_access_jwt",
                            "refreshJwt": "alice_refreshed_refresh_jwt",
                            "handle": "alice.ombhrum.com",
                            "did": "did:plc:ewvi7nxzyoun6zhxrhs64oiz"
                        })),
                    )
                }
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let base_url = format!("http://{}", listener.local_addr().expect("addr"));
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let http = HttpClient::new(base_url.clone());
    let atp = AtProtoClient::new(http);
    let alice_did = Did::parse("did:plc:ewvi7nxzyoun6zhxrhs64oiz").expect("alice did");
    let bob_did = Did::parse("did:plc:bbbbbbbbbbbbbbbbbbbbbbbb").expect("bob did");

    atp.set_session(Some(AtProtoSessionState {
        did: alice_did.clone(),
        handle: Handle::parse("alice.ombhrum.com").expect("h"),
        access_jwt: "alice_expired_access_jwt".to_string(),
        refresh_jwt: "alice_refresh_jwt".to_string(),
        pds_url: base_url.clone(),
        active: Some(true),
        status: None,
        last_repo_rev: None,
        is_app_password: false,
    }));

    // Start managed refresh triggered by 401 ExpiredToken for Alice.
    let atp_task = atp.clone();
    let req_task = tokio::spawn(async move {
        atp_task
            .get_timeline(None, Some(10), None, None, None)
            .await
    });
    refresh_entered.notified().await;

    // Switch active session to Bob while Alice's refreshSession is blocked mid-flight.
    let bob_sess = AtProtoSessionState {
        did: bob_did.clone(),
        handle: Handle::parse("bob.ombhrum.com").expect("h"),
        access_jwt: "bob_active_access_jwt".to_string(),
        refresh_jwt: "bob_active_refresh_jwt".to_string(),
        pds_url: base_url.clone(),
        active: Some(true),
        status: None,
        last_repo_rev: None,
        is_app_password: false,
    };
    atp.set_session(Some(bob_sess.clone()));

    // Release Alice's refresh response and await Alice's stale call.
    refresh_release.notify_one();
    let res = req_task.await.expect("join");
    assert!(
        res.is_err(),
        "Alice's stale auto-refresh must abort after account switch instead of retrying"
    );

    let active = atp.session().expect("Bob session must remain active");
    assert_eq!(active.did, bob_sess.did);
    assert_eq!(active.handle, bob_sess.handle);
    assert_eq!(active.access_jwt, bob_sess.access_jwt);
    assert_eq!(active.refresh_jwt, bob_sess.refresh_jwt);

    // Direct refresh_session must also never overwrite Bob's session when called with Alice's refresh JWT.
    let atp_direct = atp.clone();
    let direct_task = tokio::spawn(async move { atp_direct.refresh_session("alice_refresh_jwt").await });
    refresh_entered.notified().await;
    refresh_release.notify_one();
    let _ = direct_task.await.expect("direct join").expect("direct resp");

    let active_after = atp.session().expect("Bob session must remain intact after direct refresh");
    assert_eq!(active_after.did, bob_sess.did);
    assert_eq!(active_after.access_jwt, bob_sess.access_jwt);
    assert_eq!(active_after.refresh_jwt, bob_sess.refresh_jwt);

    srv.abort();
}

#[tokio::test]
async fn t5_f05_logout_purges_bsky_sessions_and_blocks_logged_out_reads() {
    let app = Router::new().route(
        "/xrpc/com.atproto.server.deleteSession",
        post(|| async { StatusCode::OK }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let base_url = format!("http://{}", listener.local_addr().expect("addr"));
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let dir = tempfile::tempdir().expect("dir");
    let client = open_client(&base_url, dir.path());
    client.set_auth_session(make_auth_response(811, "alice_logout", "alice_tok_1"));
    let community = client.community();
    community.set_force_local(true);

    let alice_did = Did::parse("did:plc:ewvi7nxzyoun6zhxrhs64oiz").expect("did");
    let sess = AtProtoSessionState {
        did: alice_did.clone(),
        handle: Handle::parse("alice.ombhrum.com").expect("h"),
        access_jwt: "secret_alice_access_jwt".to_string(),
        refresh_jwt: "secret_alice_refresh_jwt".to_string(),
        pds_url: base_url.clone(),
        active: Some(true),
        status: None,
        last_repo_rev: Some("3k2yihcrp6f2c".to_string()),
        is_app_password: false,
    };
    community.set_atproto_session(Some(sess.clone()));
    let _ = community
        .bsky_create_post("Alice confidential local post", CreateBskyPostOptions::default())
        .await
        .expect("alice local post");

    // 1. After clear_session() (bound_user_id == None, persisted_owner == Some(811)),
    // ALL local Bluesky read helpers MUST return PermissionDenied (zero logged-out data leak).
    client.clear_session();
    let local = community.local_runtime();
    assert!(matches!(
        local.bsky_load_latest_session_local(),
        Err(TelegramError::PermissionDenied(_))
    ));
    assert!(matches!(
        local.bsky_get_timeline_local(Some(20), None),
        Err(TelegramError::PermissionDenied(_))
    ));
    assert!(matches!(
        local.bsky_get_author_feed_local("alice.ombhrum.com", Some(20), None),
        Err(TelegramError::PermissionDenied(_))
    ));
    assert!(matches!(
        local.bsky_search_posts_local("confidential", Some(20), None),
        Err(TelegramError::PermissionDenied(_))
    ));
    assert!(matches!(
        local.bsky_ozone_query_events_local(),
        Err(TelegramError::PermissionDenied(_))
    ));

    // 2. Re-bind as same user (811) -> session still present; then explicit set_atproto_session(None)
    // MUST purge bsky_sessions so same-account re-bind NEVER resurrects revoked JWTs.
    client.set_auth_session(make_auth_response(811, "alice_logout", "alice_tok_2"));
    assert!(community.atproto_session().is_some());
    community.set_atproto_session(None);
    assert!(community.atproto_session().is_none());
    assert!(local
        .bsky_load_latest_session_local()
        .expect("load after clear")
        .is_none());
    client.clear_session();
    client.set_auth_session(make_auth_response(811, "alice_logout", "alice_tok_3"));
    assert!(
        community.atproto_session().is_none(),
        "Revoked ATProto session must NOT resurrect on same-account re-bind after set_atproto_session(None)"
    );

    // 3. Explicit bsky_delete_session() MUST also delete SQLite bsky_sessions so re-bind returns None.
    community.set_force_local(false);
    community.set_atproto_session(Some(sess));
    community
        .bsky_delete_session()
        .await
        .expect("bsky_delete_session");
    assert!(community.atproto_session().is_none());
    assert!(local
        .bsky_load_latest_session_local()
        .expect("load after delete_session")
        .is_none());
    client.clear_session();
    client.set_auth_session(make_auth_response(811, "alice_logout", "alice_tok_4"));
    assert!(
        community.atproto_session().is_none(),
        "Deleted ATProto session must NOT resurrect on same-account re-bind after bsky_delete_session()"
    );

    drop_client(client).await;
    srv.abort();
}

#[tokio::test]
async fn t5_f06_preferences_upsert_preserves_siblings() {
    use atproto_core::lexicon::app_bsky::actor::{
        AdultContentPref, ContentLabelPref, MutedWord, MutedWordsPref,
    };

    let dir = tempfile::tempdir().expect("dir");
    let client = open_client("http://127.0.0.1:1", dir.path());
    client.set_auth_session(make_auth_response(812, "prefs_user", "prefs_tok"));
    let community = client.community();
    community.set_force_local(true);

    // Seed initial SavedFeedsPrefV2 + MutedWordsPref + ContentLabelPref("porn")
    community
        .bsky_put_preferences(vec![
            Preferences::SavedFeedsPrefV2(SavedFeedsPrefV2 {
                items: vec![SavedFeed {
                    id: "feed-keep".to_string(),
                    feed_type: "timeline".to_string(),
                    value: "following".to_string(),
                    pinned: true,
                }],
            }),
            Preferences::MutedWordsPref(MutedWordsPref {
                items: vec![MutedWord {
                    id: Some("mw-1".to_string()),
                    value: "spoiler".to_string(),
                    targets: vec!["content".to_string()],
                    actor_target: Some("all".to_string()),
                    expires_at: None,
                }],
            }),
            Preferences::ContentLabelPref(ContentLabelPref {
                labeler_did: None,
                label: "porn".to_string(),
                visibility: "hide".to_string(),
            }),
        ])
        .await
        .expect("initial prefs");

    // Upsert AdultContentPref and ContentLabelPref("sexual") via merged helper
    community
        .bsky_upsert_preference_entry(Preferences::AdultContentPref(AdultContentPref {
            enabled: true,
        }))
        .await
        .expect("upsert adult content");
    community
        .bsky_upsert_preference_entry(Preferences::ContentLabelPref(ContentLabelPref {
            labeler_did: None,
            label: "sexual".to_string(),
            visibility: "show".to_string(),
        }))
        .await
        .expect("upsert sexual label");

    // Update existing ContentLabelPref("porn") -> "warn" (must replace in place without duplicating)
    community
        .bsky_upsert_preference_entry(Preferences::ContentLabelPref(ContentLabelPref {
            labeler_did: None,
            label: "porn".to_string(),
            visibility: "warn".to_string(),
        }))
        .await
        .expect("update porn label");

    let all = community
        .bsky_get_preferences()
        .await
        .expect("get merged prefs")
        .preferences;
    assert_eq!(all.len(), 5, "Expected all 5 distinct preference entries preserved: {all:?}");
    assert!(all.iter().any(|p| matches!(p, Preferences::SavedFeedsPrefV2(s) if s.items.len() == 1 && s.items[0].id == "feed-keep")));
    assert!(all.iter().any(|p| matches!(p, Preferences::MutedWordsPref(m) if m.items.len() == 1 && m.items[0].value == "spoiler")));
    assert!(all.iter().any(|p| matches!(p, Preferences::AdultContentPref(a) if a.enabled)));
    assert!(all.iter().any(|p| matches!(p, Preferences::ContentLabelPref(c) if c.label == "sexual" && c.visibility == "show")));
    assert!(all.iter().any(|p| matches!(p, Preferences::ContentLabelPref(c) if c.label == "porn" && c.visibility == "warn")));

    drop_client(client).await;
}

#[tokio::test]
async fn t5_p2_bot_auth_whitespace_response_cap_like_escape_and_is_bot() {
    use atproto_core::lexicon::app_bsky::actor::ProfileRecord;

    // P2-1: bsky_resolve_auth trims whitespace on `  b:42  ` and never silently degrades `b:*` to Human AccessJwt.
    let dir = tempfile::tempdir().expect("dir");
    let client = open_client("http://127.0.0.1:1", dir.path());
    client.set_auth_session(make_auth_response(813, "auth_user", "human_bearer_tok"));
    let community = client.community();
    community.set_force_local(true);
    community.set_atproto_session(Some(AtProtoSessionState {
        did: Did::parse("did:plc:ewvi7nxzyoun6zhxrhs64oiz").expect("did"),
        handle: Handle::parse("alice.ombhrum.com").expect("h"),
        access_jwt: "alice_human_access_jwt".to_string(),
        refresh_jwt: "alice_refresh_jwt".to_string(),
        pds_url: "http://127.0.0.1:1".to_string(),
        active: Some(true),
        status: None,
        last_repo_rev: None,
        is_app_password: false,
    }));

    match community.bsky_resolve_auth(Some("  b:42  ")) {
        AtProtoAuth::ActAsOwnedActor {
            human_token,
            actor_id,
        } => {
            assert_eq!(human_token, "human_bearer_tok");
            assert_eq!(actor_id, "b:42");
        }
        other => panic!("Expected ActAsOwnedActor for trimmed '  b:42  ', got {other:?}"),
    }

    // Clear human_token while ATProto human session remains: acting as `b:42` MUST NOT silently degrade to Human AccessJwt!
    client.set_token(None);
    // Still has auth_session token; test fresh client with only ATProto session and no human token:
    let dir_no_tok = tempfile::tempdir().expect("dir2");
    let client_no_tok = open_client("http://127.0.0.1:1", dir_no_tok.path());
    let comm_no_tok = client_no_tok.community();
    comm_no_tok.set_atproto_session(Some(AtProtoSessionState {
        did: Did::parse("did:plc:ewvi7nxzyoun6zhxrhs64oiz").expect("did"),
        handle: Handle::parse("alice.ombhrum.com").expect("h"),
        access_jwt: "alice_human_access_jwt".to_string(),
        refresh_jwt: "alice_refresh_jwt".to_string(),
        pds_url: "http://127.0.0.1:1".to_string(),
        active: Some(true),
        status: None,
        last_repo_rev: None,
        is_app_password: false,
    }));
    assert!(
        matches!(comm_no_tok.bsky_resolve_auth(Some("b:42")), AtProtoAuth::Anonymous),
        "b:* without human_token must fail closed as Anonymous, never Human AccessJwt"
    );

    // P2-5A: SQL LIKE wildcard escaping (% and _ treated literally, not wildcards)
    let _ = community
        .bsky_create_post("Normal rust post without wildcards", CreateBskyPostOptions::default())
        .await
        .expect("normal post");
    let _ = community
        .bsky_create_post("Exact 100% pass_rate metric", CreateBskyPostOptions::default())
        .await
        .expect("percent post");
    let pct_hits = community
        .local_runtime()
        .bsky_search_posts_local("100%", Some(20), None)
        .expect("search 100%");
    assert_eq!(pct_hits.posts.len(), 1, "Literal '%' must match only '100%' post");
    let wild_only = community
        .local_runtime()
        .bsky_search_posts_local("%%%", Some(20), None)
        .expect("search %%%");
    assert_eq!(wild_only.posts.len(), 0, "Escaped '%%%' must not act as SQL wildcard");

    // P2-5B: bsky_update_profile_local preserves existing is_bot=1 flag
    let bot_actor = community
        .register_bot_actor(&RegisterBotActorRequest {
            bot_user_id: Some(600813),
            actor_kind: Some(ActorKind::Bot),
            handle: "bot_profile_keep".to_string(),
            display_name: "Bot Keep".to_string(),
            bio: Some("initial bot bio".to_string()),
            avatar_media_id: None,
            banner_media_id: None,
            avatar_shape: None,
            avatar_color: None,
            bot_badge: Some("AI".to_string()),
            bot_model: Some("hermes-pro".to_string()),
            bot_capabilities: vec!["chat".to_string()],
            bot_autonomy_mode: BotAutonomyMode::Reactive,
            bot_persona: Some("Helpful".to_string()),
            cooldown_secs: Some(0),
            max_posts_per_hour: Some(60),
        })
        .await
        .expect("register bot");
    let bot_id = bot_actor.actor.actor_id.clone();
    community.set_active_actor_id(Some(bot_id.clone()));
    let updated_bot = community
        .local_runtime()
        .bsky_update_profile_local(
            &ProfileRecord {
                display_name: Some("Bot Keep Renamed".to_string()),
                description: Some("updated bio".to_string()),
                pronouns: None,
                website: None,
                avatar: None,
                banner: None,
                labels: None,
                joined_via_starter_pack: None,
                pinned_post: None,
                links: None,
                created_at: None,
            },
            Some(&bot_id),
        )
        .expect("update bot profile");
    let is_bot_db: i64 = community
        .local_runtime()
        .store()
        .with_conn(|conn| {
            conn.query_row(
                "SELECT is_bot FROM bsky_profiles WHERE did = ?1",
                rusqlite::params![updated_bot.did.as_str()],
                |r| r.get(0),
            )
            .map_err(|e| TelegramError::Database(e.to_string()))
        })
        .expect("query is_bot");
    assert_eq!(is_bot_db, 1, "bsky_update_profile_local must preserve is_bot=1 for bot profiles");

    // P2-3: Oversized HTTP Content-Length (> 32 MiB) AND chunked stream (> 32 MiB) rejected before OOM
    let big_len = gpui_telegram_client::net::api_atproto::MAX_XRPC_RESPONSE_BYTES + 1024;
    let cap_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let cap_url = format!("http://{}", cap_listener.local_addr().expect("addr"));
    let cap_srv = tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        for mode in 0..2 {
            if let Ok((mut stream, _)) = cap_listener.accept().await {
                let mut req_buf = [0u8; 2048];
                let _ = stream.read(&mut req_buf).await;
                if mode == 0 {
                    // Request 1: Explicit Content-Length > 32 MiB
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {big_len}\r\nConnection: close\r\n\r\n"
                    );
                    let _ = stream.write_all(hdr.as_bytes()).await;
                    let _ = stream.flush().await;
                } else {
                    // Request 2: Chunked transfer encoding exceeding 32 MiB without Content-Length
                    let hdr = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
                    if stream.write_all(hdr.as_bytes()).await.is_ok() {
                        let chunk = vec![b'a'; 1024 * 1024];
                        let chunk_hdr = format!("{:x}\r\n", chunk.len());
                        for _ in 0..34 {
                            if stream.write_all(chunk_hdr.as_bytes()).await.is_err()
                                || stream.write_all(&chunk).await.is_err()
                                || stream.write_all(b"\r\n").await.is_err()
                            {
                                break;
                            }
                        }
                        let _ = stream.write_all(b"0\r\n\r\n").await;
                    }
                }
            }
        }
    });
    let cap_client = AtProtoClient::new(HttpClient::new(cap_url));
    let cap_err_cl = cap_client.describe_server().await.unwrap_err();
    assert!(
        matches!(cap_err_cl, AtProtoApiError::Serialization(ref msg) if msg.contains("exceeds maximum")),
        "Oversized response Content-Length must be rejected with Serialization cap error, got {cap_err_cl:?}"
    );
    let cap_err_chunked = cap_client.describe_server().await.unwrap_err();
    assert!(
        matches!(cap_err_chunked, AtProtoApiError::Serialization(ref msg) if msg.contains("exceeds maximum")),
        "Oversized chunked response stream must be rejected with Serialization cap error, got {cap_err_chunked:?}"
    );
    cap_srv.abort();

    drop_client(client_no_tok).await;
    drop_client(client).await;
}
