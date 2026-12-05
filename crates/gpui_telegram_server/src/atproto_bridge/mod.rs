//! Embedded ATProto/Bluesky service stack (`AtprotoStack`) and synchronous firehose/AutoMod pump.
//!
//! Wires `PdsService`, `RelayService`, `AppViewService`, `FeedGenService`, and `OzoneService`
//! in-process inside `gpui_telegram_server` without holding any `Arc<AppState>` cycles.

pub mod auth_bridge;
pub mod bot_runner;
pub mod config;
pub mod creations_bridge;
pub mod identity;
pub mod projector;
pub mod router;
pub mod well_known;

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use atproto_core::lexicon::app_bsky::feed::PostRecord;
use atproto_core::lexicon::com_atproto::repo::StrongRef;
use atproto_core::lexicon::com_atproto::sync::{
    FirehoseFrame, JetstreamEvent, JetstreamEventKind, decode_firehose_frame,
};
use atproto_core::lexicon::fabushi_bot::CREATION_ITEM_COLLECTION;
use atproto_core::lexicon::tools_ozone::moderation::OzoneSubject;
use atproto_core::syntax::{AtUri, Did, DidDocument, ServiceEndpoint, VerificationMethod};
use atproto_pds::PdsService;
use atproto_relay::RelayService;
use bsky_appview::AppViewService;
use bsky_feedgen::FeedGenService;
use bsky_ozone::{AutoModInput, OzoneService};
use parking_lot::{Mutex as SyncMutex, RwLock};
use tokio::sync::Mutex as AsyncMutex;

use crate::auth::session_manager::SessionManager;
use crate::auth::session_store::PersistentSessionStore;
use crate::config::ServerConfig;
use crate::db::ServerDatabase;

use self::auth_bridge::{AuthBridgeCache, verify_legacy_human_session};
use self::config::AtprotoBridgeConfigs;

/// Callback invoked for every verified [`JetstreamEvent`] drained through [`AtprotoStack::flush_pds_events`].
pub type JetstreamProjectorCallback = Arc<dyn Fn(&JetstreamEvent) + Send + Sync>;

/// Unified in-process ATProto/Bluesky stack owned by `AppState`.
///
/// `_temp_dir` MUST remain the LAST field so all 5 SQLite WAL handles drop cleanly before
/// ephemeral directory removal in in-memory/test mode.
pub struct AtprotoStack {
    pub pds: PdsService,
    pub relay: RelayService,
    pub appview: AppViewService,
    pub feedgen: FeedGenService,
    pub ozone: OzoneService,
    pub service_did: Did,
    pub pds_hostname: String,
    pub public_url: String,
    pub relay_origin_host: String,
    pub dev_mode: bool,
    pub auth_bridge_cache: Arc<AuthBridgeCache>,
    last_ingested_pds_seq: Arc<AsyncMutex<i64>>,
    last_ingested_jetstream_id: Arc<SyncMutex<i64>>,
    projector_callbacks: Arc<RwLock<Vec<JetstreamProjectorCallback>>>,
    legacy_origin_uris: Arc<RwLock<HashSet<String>>>,
    bot_runner_started: Arc<AtomicBool>,
    projector_registered: Arc<AtomicBool>,
    _temp_dir: Option<Arc<tempfile::TempDir>>,
}

impl AtprotoStack {
    /// Initializes and wires all 5 ATProto/Bluesky services in-process.
    ///
    /// Captures ONLY lightweight handles (`ServerDatabase`, `PersistentSessionStore`,
    /// `SessionManager`, `PdsService`) inside auth closures — NEVER `Arc<AppState>`.
    pub fn try_new(
        server_cfg: &ServerConfig,
        db: Arc<ServerDatabase>,
        session_store: Arc<PersistentSessionStore>,
        session_manager: Arc<SessionManager>,
    ) -> Result<Self, String> {
        let cfgs = AtprotoBridgeConfigs::build(server_cfg, &db)?;

        let pds = PdsService::new(cfgs.pds)
            .map_err(|e| format!("Failed to initialize PdsService: {e}"))?;
        let relay = RelayService::new(cfgs.relay)
            .map_err(|e| format!("Failed to initialize RelayService: {e}"))?;
        let appview = AppViewService::new(cfgs.appview)
            .map_err(|e| format!("Failed to initialize AppViewService: {e}"))?;
        let feedgen = FeedGenService::new(cfgs.feedgen)
            .map_err(|e| format!("Failed to initialize FeedGenService: {e}"))?;
        let ozone = OzoneService::new(cfgs.ozone)
            .map_err(|e| format!("Failed to initialize OzoneService: {e}"))?;

        // Zero-hop in-process wiring across AppView, Ozone, FeedGen, and PDS blobs
        appview.attach_ozone(ozone.clone());
        appview.attach_feedgen(feedgen.clone());
        appview.attach_pds_blobs(pds.clone());
        appview.set_dev_mode(cfgs.dev_mode);

        // Shared HS256 JWT secret across PDS, AppView, FeedGen, and Ozone
        let secret_bytes = cfgs.jwt_secret.as_bytes().to_vec();
        appview.set_jwt_secret(secret_bytes.clone());
        feedgen.set_jwt_secret(secret_bytes.clone());
        ozone.set_jwt_secret(secret_bytes);

        // Live PDS session liveness & account revocation validator across AppView, Ozone, and FeedGen (P0-3)
        let pds_for_sessions = pds.clone();
        let session_validator: bsky_appview::SessionValidator =
            Arc::new(move |did: &Did, jti: Option<&str>, _scope: Option<&str>| {
                let jti = jti.ok_or_else(|| "missing session jti claim".to_owned())?;
                let sess = pds_for_sessions
                    .store()
                    .get_session(jti)
                    .map_err(|e| format!("session lookup failed: {e}"))?
                    .ok_or_else(|| "unknown session".to_owned())?;
                if sess.revoked {
                    return Err("session has been revoked".to_owned());
                }
                if sess.did != *did {
                    return Err("session subject mismatch".to_owned());
                }
                let acct = pds_for_sessions
                    .store()
                    .get_account_by_did(did)
                    .map_err(|e| format!("account lookup failed: {e}"))?
                    .ok_or_else(|| "account no longer exists".to_owned())?;
                if matches!(
                    acct.status,
                    Some(
                        atproto_core::lexicon::com_atproto::server::AccountStatus::Takendown
                            | atproto_core::lexicon::com_atproto::server::AccountStatus::Deleted
                            | atproto_core::lexicon::com_atproto::server::AccountStatus::Suspended
                    )
                ) {
                    return Err("account is takendown or suspended".to_owned());
                }
                Ok(())
            });
        appview.set_session_validator(Arc::clone(&session_validator));
        ozone.set_session_validator(Arc::clone(&session_validator));
        feedgen.set_session_validator(session_validator);

        // Cryptographic Ozone "creation-approved" label verifier for FeedGen (P2-4)
        let ozone_for_creations = ozone.clone();
        let labeler_did = cfgs.service_did.clone();
        let label_vk = ozone.config().label_signing_key.verifying_key();
        feedgen.set_creation_approval_verifier(Arc::new(move |creation_uri: &str| {
            let Ok(active) = ozone_for_creations.query_active_labels(
                &[creation_uri.to_owned()],
                std::slice::from_ref(&labeler_did),
            ) else {
                return false;
            };
            active.into_iter().any(|lbl| {
                if lbl.val != "creation-approved"
                    || lbl.src != labeler_did
                    || lbl.neg.unwrap_or(false)
                {
                    return false;
                }
                let Some(sig) = lbl.sig else {
                    return false;
                };
                let signed = atproto_core::label::SignedLabel {
                    label: atproto_core::label::UnsignedLabel {
                        ver: lbl.ver.unwrap_or(atproto_core::label::LABEL_VERSION_V1),
                        src: lbl.src,
                        uri: lbl.uri,
                        cid: lbl.cid,
                        val: lbl.val,
                        neg: lbl.neg.unwrap_or(false),
                        cts: lbl.cts,
                        exp: lbl.exp,
                    },
                    sig: sig.0,
                };
                signed.verify(&label_vk).is_ok()
            })
        }));

        // Shared account #atproto verifying-key resolver backed by local PDS (revokes takendown/suspended/deleted accounts)
        let pds_for_keys = pds.clone();
        let key_resolver: bsky_appview::VerifyingKeyResolver = Arc::new(move |did: &Did| {
            let acct = pds_for_keys
                .store()
                .get_account_by_did(did)
                .ok()
                .flatten()?;
            if matches!(
                acct.status,
                Some(
                    atproto_core::lexicon::com_atproto::server::AccountStatus::Takendown
                        | atproto_core::lexicon::com_atproto::server::AccountStatus::Deleted
                        | atproto_core::lexicon::com_atproto::server::AccountStatus::Suspended
                )
            ) {
                return None;
            }
            atproto_core::crypto::VerifyingKey::from_multikey(&acct.signing_key_multikey).ok()
        });
        appview.set_auth_resolver(Arc::clone(&key_resolver));
        ozone.set_auth_resolver(Arc::clone(&key_resolver));
        feedgen.set_key_resolver(key_resolver);

        // Shared legacy Bearer token hook resolving gpui_telegram session -> user's DID
        let db_for_hook = Arc::clone(&db);
        let ss_for_hook = Arc::clone(&session_store);
        let sm_for_hook = Arc::clone(&session_manager);
        let bearer_hook: bsky_appview::BearerAuthHook = Arc::new(move |raw_token: &str| {
            let uid = verify_legacy_human_session(&ss_for_hook, &sm_for_hook, raw_token)?;
            let row = db_for_hook
                .get_atproto_actor_link_by_user_id(uid.0 as i64)
                .ok()
                .flatten()?;
            Did::parse(&row.did).ok()
        });
        appview.set_bearer_hook(Arc::clone(&bearer_hook));
        ozone.set_bearer_hook(bearer_hook);

        let initial_js_id = relay.store().latest_jetstream_id().unwrap_or(0);
        let initial_pds_seq = if initial_js_id > 0 {
            pds.store()
                .sequencer_bounds()
                .ok()
                .and_then(|(_, max)| max)
                .unwrap_or(0)
        } else {
            0
        };

        let stack = Self {
            pds,
            relay,
            appview,
            feedgen,
            ozone,
            service_did: cfgs.service_did,
            pds_hostname: cfgs.pds_hostname,
            public_url: cfgs.public_url.clone(),
            relay_origin_host: cfgs.relay_origin_host,
            dev_mode: cfgs.dev_mode,
            auth_bridge_cache: Arc::new(AuthBridgeCache::new()),
            last_ingested_pds_seq: Arc::new(AsyncMutex::new(initial_pds_seq)),
            last_ingested_jetstream_id: Arc::new(SyncMutex::new(initial_js_id)),
            projector_callbacks: Arc::new(RwLock::new(Vec::new())),
            legacy_origin_uris: Arc::new(RwLock::new(HashSet::new())),
            bot_runner_started: Arc::new(AtomicBool::new(false)),
            projector_registered: Arc::new(AtomicBool::new(false)),
            _temp_dir: cfgs.temp_dir,
        };

        // Register unified fused DID document & service signing keys across all subsystems
        let fused_doc = stack.did_document(&cfgs.public_url);
        let service_vk = stack.appview.config().signing_key.verifying_key();
        stack.relay.register_did_document(fused_doc.clone());
        stack
            .relay
            .register_in_process_pds_host(&stack.pds_hostname);
        stack
            .relay
            .register_in_process_pds_host(&stack.relay_origin_host);
        stack
            .relay
            .register_in_process_pds_host(&format!("{}:{}", stack.pds_hostname, server_cfg.port));
        stack.appview.register_did_document(fused_doc.clone());
        stack.feedgen.register_did_document(fused_doc.clone());
        stack.ozone.register_did_document(fused_doc);
        stack
            .appview
            .register_verifying_key(stack.service_did.clone(), service_vk.clone());
        stack
            .feedgen
            .register_verifying_key(stack.service_did.clone(), service_vk.clone());
        stack
            .ozone
            .register_verifying_key(stack.service_did.clone(), service_vk);

        Ok(stack)
    }

    /// Synthesizes the unified W3C DID Document exposing `#atproto`, `#atproto_label`,
    /// and all 5 services (`#atproto_pds`, `#bsky_appview`, `#bsky_notif`, `#bsky_fg`,
    /// `#atproto_labeler`) anchored at `public_base`.
    pub fn did_document(&self, public_base: &str) -> DidDocument {
        let endpoint = public_base.trim_end_matches('/').to_owned();
        let atproto_mk = self
            .appview
            .config()
            .signing_key
            .verifying_key()
            .to_multikey();
        let label_mk = self
            .ozone
            .config()
            .label_signing_key
            .verifying_key()
            .to_multikey();
        DidDocument {
            context: vec![
                "https://www.w3.org/ns/did/v1".to_owned(),
                "https://w3id.org/security/multikey/v1".to_owned(),
            ],
            id: self.service_did.clone(),
            also_known_as: Vec::new(),
            verification_method: vec![
                VerificationMethod {
                    id: format!("{}#atproto", self.service_did),
                    key_type: "Multikey".to_owned(),
                    controller: self.service_did.to_string(),
                    public_key_multibase: Some(atproto_mk),
                },
                VerificationMethod {
                    id: format!("{}#atproto_label", self.service_did),
                    key_type: "Multikey".to_owned(),
                    controller: self.service_did.to_string(),
                    public_key_multibase: Some(label_mk),
                },
            ],
            service: vec![
                ServiceEndpoint {
                    id: "#atproto_pds".to_owned(),
                    service_type: "AtprotoPersonalDataServer".to_owned(),
                    service_endpoint: endpoint.clone(),
                },
                ServiceEndpoint {
                    id: "#bsky_appview".to_owned(),
                    service_type: "BskyAppView".to_owned(),
                    service_endpoint: endpoint.clone(),
                },
                ServiceEndpoint {
                    id: "#bsky_notif".to_owned(),
                    service_type: "BskyNotificationService".to_owned(),
                    service_endpoint: endpoint.clone(),
                },
                ServiceEndpoint {
                    id: "#bsky_fg".to_owned(),
                    service_type: "BskyFeedGenerator".to_owned(),
                    service_endpoint: endpoint.clone(),
                },
                ServiceEndpoint {
                    id: "#atproto_labeler".to_owned(),
                    service_type: "AtprotoLabeler".to_owned(),
                    service_endpoint: endpoint,
                },
            ],
        }
    }
}

impl AtprotoStack {
    /// Registers a downstream callback invoked for every verified [`JetstreamEvent`] drained
    /// by [`Self::flush_pds_events`]. Callbacks MUST NOT capture `Arc<AppState>`.
    pub fn register_jetstream_projector(&self, callback: JetstreamProjectorCallback) {
        self.projector_callbacks.write().push(callback);
    }

    /// Registers an account DID document with Relay for Sync 1.1 commit verification.
    /// AppView, FeedGen, and Ozone resolve local account keys live via `key_resolver` so
    /// account takedown/suspension revokes ES256K service-auth JWTs immediately.
    pub fn register_account_did_doc(&self, doc: DidDocument) {
        self.relay.register_did_document(doc);
    }

    /// Marks an AT-URI as originated by legacy write-through so the Jetstream bot runner
    /// does not duplicate reactive wakes already handled by `bot_dispatch`.
    pub fn mark_legacy_origin_uri(&self, uri: &str) {
        let mut guard = self.legacy_origin_uris.write();
        if guard.len() >= 4096 {
            guard.clear();
        }
        guard.insert(uri.to_owned());
    }

    /// Returns `true` if `uri` was written via legacy REST/BotAPI/Hermes write-through.
    pub fn is_legacy_origin_uri(&self, uri: &str) -> bool {
        self.legacy_origin_uris.read().contains(uri)
    }

    /// Atomically claims one-time initialization for the Jetstream AI Bot runner.
    pub fn try_start_bot_runner(&self) -> bool {
        !self.bot_runner_started.swap(true, Ordering::AcqRel)
    }

    /// Atomically claims one-time registration for the ATProto -> Legacy projector.
    pub fn try_register_legacy_projector(&self) -> bool {
        !self.projector_registered.swap(true, Ordering::AcqRel)
    }

    /// Deterministically drains all newly sequenced local PDS events through Relay (Sync 1.1
    /// verification + global firehose + Jetstream persistence), then fans every resulting
    /// `JetstreamEvent` synchronously into AppView, FeedGen, Ozone, AutoMod, and registered
    /// projector callbacks.
    ///
    /// Serialized by an async mutex so concurrent HTTP/Bot writes drain strictly in monotonic
    /// sequence order with zero missed or duplicate events.
    pub async fn flush_pds_events(&self) -> usize {
        let mut last_seq = self.last_ingested_pds_seq.lock().await;

        loop {
            let rows = match self.pds.store().load_sequencer_events_after(*last_seq, 500) {
                Ok(rows) if !rows.is_empty() => rows,
                Ok(_) => break,
                Err(err) => {
                    tracing::warn!(error = %err, "ATProto PDS sequencer load failed");
                    break;
                }
            };
            let batch_len = rows.len();

            for row in rows {
                match decode_firehose_frame(&row.payload_cbor) {
                    Ok(FirehoseFrame::Message(msg)) => {
                        let did_doc = self.pds.get_did_document(&row.did).ok().flatten();
                        if let Some(ref doc) = did_doc {
                            self.relay.register_did_document(doc.clone());
                        }
                        if let Err(err) = self
                            .relay
                            .ingest_local_event(&self.relay_origin_host, &msg, did_doc.as_ref())
                            .await
                        {
                            tracing::warn!(
                                seq = row.seq,
                                did = %row.did,
                                event_type = %row.event_type,
                                error = %err,
                                "ATProto Relay local event ingestion skipped"
                            );
                        }
                    }
                    Ok(FirehoseFrame::Error(err_frame)) => {
                        tracing::warn!(
                            seq = row.seq,
                            error = %err_frame.error,
                            "Skipping PDS firehose error frame during local flush"
                        );
                    }
                    Err(err) => {
                        tracing::warn!(seq = row.seq, error = %err, "Failed to decode local PDS firehose frame");
                    }
                }
                *last_seq = row.seq;
            }

            if batch_len < 500 {
                break;
            }
        }

        let mut processed = 0usize;
        loop {
            let after_id = *self.last_ingested_jetstream_id.lock();
            let js_rows = match self
                .relay
                .store()
                .load_jetstream_events_from(0, after_id, 500)
            {
                Ok(rows) if !rows.is_empty() => rows,
                Ok(_) => break,
                Err(err) => {
                    tracing::warn!(error = %err, "ATProto Relay Jetstream load failed");
                    break;
                }
            };
            let batch_len = js_rows.len();
            let mut max_id = after_id;
            let callbacks: Vec<JetstreamProjectorCallback> =
                self.projector_callbacks.read().clone();

            for js_row in js_rows {
                if js_row.id > max_id {
                    max_id = js_row.id;
                }
                let js_ev: JetstreamEvent = match serde_json::from_str(&js_row.payload_json) {
                    Ok(ev) => ev,
                    Err(err) => {
                        tracing::warn!(
                            js_id = js_row.id,
                            error = %err,
                            "Failed to parse persisted Jetstream event JSON"
                        );
                        continue;
                    }
                };

                if let Err(err) = self.appview.ingest_jetstream_event(&js_ev) {
                    tracing::warn!(js_id = js_row.id, error = %err, "AppView Jetstream ingest error");
                }
                if let Err(err) = self.feedgen.ingest_jetstream_event(&js_ev) {
                    tracing::warn!(js_id = js_row.id, error = %err, "FeedGen Jetstream ingest error");
                }
                if let Err(err) = self.ozone.ingest_jetstream_event(&js_ev) {
                    tracing::warn!(js_id = js_row.id, error = %err, "Ozone Jetstream ingest error");
                }

                self.run_automod_hook(&js_ev);

                for cb in &callbacks {
                    cb(&js_ev);
                }
                processed += 1;
            }

            *self.last_ingested_jetstream_id.lock() = max_id;

            if batch_len < 500 {
                break;
            }
        }

        processed
    }

    fn run_automod_hook(&self, js_ev: &JetstreamEvent) {
        if js_ev.kind != JetstreamEventKind::Commit {
            return;
        }
        let Some(ref commit) = js_ev.commit else {
            return;
        };
        if !matches!(commit.operation.as_str(), "create" | "update") {
            return;
        }
        let col = commit.collection.as_str();
        if col != PostRecord::COLLECTION && col != CREATION_ITEM_COLLECTION {
            return;
        }
        let Some(ref record_json) = commit.record else {
            return;
        };

        let text = extract_automod_text(col, record_json);
        let uri_str = format!("at://{}/{}/{}", js_ev.did, col, commit.rkey);
        let subject = match (AtUri::parse(&uri_str), commit.cid) {
            (Ok(uri), Some(cid)) => OzoneSubject::StrongRef(StrongRef { uri, cid }),
            _ => OzoneSubject::RepoRef {
                did: js_ev.did.clone(),
            },
        };

        let input = AutoModInput {
            subject,
            author_did: js_ev.did.clone(),
            text,
            collection: Some(col.to_owned()),
            record_json: Some(record_json.clone()),
            created_at_ms: js_ev.time_us / 1_000,
        };
        if let Err(err) = self.ozone.evaluate_and_label_automod(&input) {
            tracing::warn!(uri = %uri_str, error = %err, "Ozone AutoMod evaluation failed");
        }
    }
}

fn extract_automod_text(collection: &str, record: &serde_json::Value) -> String {
    if collection == PostRecord::COLLECTION {
        return record
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_owned();
    }
    let mut parts = Vec::new();
    for key in ["title", "summary", "contentMarkdown", "description", "text"] {
        if let Some(s) = record.get(key).and_then(|v| v.as_str())
            && !s.trim().is_empty()
        {
            parts.push(s.trim());
        }
    }
    parts.join("\n")
}
