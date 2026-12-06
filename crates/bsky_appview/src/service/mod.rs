//! Core `AppViewService` orchestrating SQLite WAL store, Tantivy search, media proxy,
//! in-process/HTTP Ozone labelers, in-process/HTTP Feed Generators, and all `app.bsky.*` XRPC operations.

pub mod actor_graph_ops;
pub mod feed_ops;
pub mod notif_misc_ops;

use std::collections::HashSet;
use std::sync::{Arc, RwLock};

use axum::Router;
use chrono::Utc;
use tokio::sync::broadcast;
use tokio::task::JoinHandle;
use tracing::warn;

use atproto_core::cid::CidV1;
use atproto_core::crypto::VerifyingKey;
use atproto_core::lexicon::com_atproto::label::{Label, QueryLabelsOutput};
use atproto_core::lexicon::com_atproto::sync::{JetstreamEvent, JetstreamEventKind};
use atproto_core::syntax::{Datetime, Did, DidDocument};
use atproto_pds::PdsService;
use bsky_feedgen::FeedGenService;
use bsky_ozone::OzoneService;

use std::sync::atomic::{AtomicBool, Ordering};
use crate::auth::{AppViewAuthRegistry, BearerAuthHook, SessionValidator, VerifyingKeyResolver};
use crate::config::AppViewConfig;
use crate::error::{AppViewError, AppViewResult};
use crate::hydration::HydrationCtx;
use crate::http::build_router;
use crate::labelers::{AcceptedLabeler, parse_accept_labelers_header};
use crate::media_proxy::{
    BlobProvider, HttpPdsBlobProvider, ImagePreset, MemoryBlobProvider, PdsBlobProvider,
    process_image_preset,
};
use crate::safety::LabelContext;
use crate::search::AppViewSearchIndex;
use crate::store::AppViewStore;
use crate::store::indexer::SearchSyncAction;

/// Cloneable handle to the Bluesky AppView service (`BSKY-F11`..`BSKY-F13`).
#[derive(Clone)]
pub struct AppViewService {
    pub(crate) inner: Arc<AppViewInner>,
}

pub(crate) struct AppViewInner {
    pub config: AppViewConfig,
    pub store: AppViewStore,
    pub search: AppViewSearchIndex,
    pub auth: AppViewAuthRegistry,
    pub http_client: reqwest::Client,
    pub default_labeler: RwLock<Option<AcceptedLabeler>>,
    pub ozone_services: RwLock<Vec<OzoneService>>,
    pub feedgen_services: RwLock<Vec<FeedGenService>>,
    pub blob_providers: RwLock<Vec<Arc<dyn BlobProvider>>>,
    pub memory_blobs: MemoryBlobProvider,
    pub trusted_verifiers: RwLock<HashSet<Did>>,
    pub dev_mode: AtomicBool,
}

impl AppViewService {
    /// Initializes SQLite WAL store, Tantivy 0.22 search index, and HTTP/in-process wiring.
    pub fn new(config: AppViewConfig) -> AppViewResult<Self> {
        let store = AppViewStore::open(&config.db_path)?;
        let search = AppViewSearchIndex::open(config.search_index_dir.as_deref())?;
        let auth = AppViewAuthRegistry::new(config.jwt_secret.clone());
        let http_client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| AppViewError::Internal(format!("reqwest client init failed: {e}")))?;

        let memory_blobs = MemoryBlobProvider::new();
        let mut providers: Vec<Arc<dyn BlobProvider>> = vec![Arc::new(memory_blobs.clone())];
        if let Some(ref pds_url) = config.pds_base_url {
            providers.push(Arc::new(HttpPdsBlobProvider::new(
                pds_url.clone(),
                http_client.clone(),
            )));
        }

        let default_labeler = config.default_labeler();
        let mut trusted = HashSet::new();
        trusted.insert(config.service_did.clone());
        if let Some(ref lbl_did) = config.default_labeler_did {
            trusted.insert(lbl_did.clone());
        }
        let dev_mode = config.service_url.starts_with("http://");

        Ok(Self {
            inner: Arc::new(AppViewInner {
                config,
                store,
                search,
                auth,
                http_client,
                default_labeler: RwLock::new(default_labeler),
                ozone_services: RwLock::new(Vec::new()),
                feedgen_services: RwLock::new(Vec::new()),
                blob_providers: RwLock::new(providers),
                memory_blobs,
                trusted_verifiers: RwLock::new(trusted),
                dev_mode: AtomicBool::new(dev_mode),
            }),
        })
    }

    pub fn config(&self) -> &AppViewConfig {
        &self.inner.config
    }

    pub fn store(&self) -> &AppViewStore {
        &self.inner.store
    }

    pub fn search(&self) -> &AppViewSearchIndex {
        &self.inner.search
    }

    pub fn auth(&self) -> &AppViewAuthRegistry {
        &self.inner.auth
    }

    /// Returns the `/.well-known/did.json` document declaring `#atproto`, `#bsky_appview`, `#bsky_notif`.
    pub fn did_document(&self) -> DidDocument {
        self.inner.config.did_document()
    }

    /// Builds the Axum 0.8 router mounting all `app.bsky.*`, `/img/*`, `/xrpc/_health`, and `/.well-known/did.json`.
    pub fn router(&self) -> Router {
        build_router(self.clone())
    }

    // -----------------------------------------------------------------------
    // Service & Auth Wiring
    // -----------------------------------------------------------------------

    /// Attaches an in-process `OzoneService` for zero-hop label hydration & `labeler.getServices`.
    pub fn attach_ozone(&self, ozone: OzoneService) {
        let did = ozone.config().service_did.clone();
        let verifier_did = ozone.config().verifier_did.clone();
        self.inner.auth.register_did_document(ozone.did_document());
        {
            let mut tv = self
                .inner
                .trusted_verifiers
                .write()
                .unwrap_or_else(|e| e.into_inner());
            tv.insert(did.clone());
            if let Some(vd) = verifier_did {
                tv.insert(vd);
            }
        }
        let mut guard = self
            .inner
            .ozone_services
            .write()
            .unwrap_or_else(|e| e.into_inner());
        guard.retain(|s| s.config().service_did != did);
        guard.push(ozone);
        drop(guard);

        let mut def = self
            .inner
            .default_labeler
            .write()
            .unwrap_or_else(|e| e.into_inner());
        if def.is_none() {
            *def = Some(AcceptedLabeler {
                did,
                redact: self.inner.config.default_labeler_redact,
            });
        }
    }

    /// Attaches an in-process `FeedGenService` for zero-hop `getFeed` & `sendInteractions`.
    pub fn attach_feedgen(&self, feedgen: FeedGenService) {
        let did = feedgen.config().service_did.clone();
        self.inner.auth.register_did_document(feedgen.did_document());
        let mut guard = self
            .inner
            .feedgen_services
            .write()
            .unwrap_or_else(|e| e.into_inner());
        guard.retain(|s| s.config().service_did != did);
        guard.push(feedgen);
    }

    /// Attaches an in-process `PdsService` as the authoritative blob provider for `/img/{preset}/{did}/{cid}`.
    pub fn attach_pds_blobs(&self, pds: PdsService) {
        let mut providers = self
            .inner
            .blob_providers
            .write()
            .unwrap_or_else(|e| e.into_inner());
        providers.clear();
        providers.push(Arc::new(PdsBlobProvider::new(pds)));
        providers.push(Arc::new(self.inner.memory_blobs.clone()));
    }

    /// Prepends a custom [`BlobProvider`] implementation for thumbnail proxy lookups.
    pub fn add_blob_provider(&self, provider: Arc<dyn BlobProvider>) {
        self.inner
            .blob_providers
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(0, provider);
    }

    /// Registers a DID as a trusted verifier whose `app.bsky.graph.verification` records confer `"valid"` status.
    pub fn add_trusted_verifier(&self, did: Did) {
        self.inner
            .trusted_verifiers
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(did);
    }

    /// Configures whether outbound HTTP requests to remote FeedGens/Labelers permit dev `http://` & loopback targets.
    pub fn set_dev_mode(&self, dev_mode: bool) {
        self.inner.dev_mode.store(dev_mode, Ordering::Relaxed);
    }

    pub(crate) fn allow_dev_http(&self) -> bool {
        self.inner.dev_mode.load(Ordering::Relaxed)
    }

    /// Stores a blob in the built-in in-memory blob map (handy for tests and local uploads).
    pub fn put_memory_blob(&self, did: Did, cid: CidV1, mime_type: impl Into<String>, bytes: Vec<u8>) {
        self.inner.memory_blobs.insert(did, cid, mime_type, bytes);
    }

    pub fn register_did_document(&self, doc: DidDocument) {
        self.inner.auth.register_did_document(doc);
    }

    pub fn register_verifying_key(&self, did: Did, key: VerifyingKey) {
        self.inner.auth.register_verifying_key(did, key);
    }

    pub fn set_auth_resolver(&self, resolver: VerifyingKeyResolver) {
        self.inner.auth.set_auth_resolver(resolver);
    }

    pub fn set_jwt_secret(&self, secret: Vec<u8>) {
        self.inner.auth.set_jwt_secret(secret);
    }

    pub fn set_bearer_hook(&self, hook: BearerAuthHook) {
        self.inner.auth.set_bearer_hook(hook);
    }

    pub fn set_session_validator(&self, validator: SessionValidator) {
        self.inner.auth.set_session_validator(validator);
    }

    // -----------------------------------------------------------------------
    // Jetstream Firehose Ingestion (In-Process & Background Consumer)
    // -----------------------------------------------------------------------

    /// Ingests a single `JetstreamEvent` (`commit`, `identity`, or `account`) into SQLite WAL
    /// and synchronously updates Tantivy 0.22 for Read-After-Write search visibility.
    pub fn ingest_jetstream_event(&self, event: &JetstreamEvent) -> AppViewResult<()> {
        match event.kind {
            JetstreamEventKind::Commit => {
                if let Some(ref commit) = event.commit {
                    let sync_action = self.inner.store.index_collection_plugin(
                        &event.did,
                        event.time_us,
                        commit,
                    )?;
                    self.apply_search_sync(sync_action)?;
                }
            }
            JetstreamEventKind::Identity => {
                if let Some(ref ident) = event.identity {
                    self.inner.store.update_actor_identity(
                        &ident.did,
                        ident.handle.as_ref(),
                        &ident.time,
                    )?;
                    if let Some(actor) = self.inner.store.get_actor(ident.did.as_str())? {
                        self.inner.search.upsert_actor(&crate::search::SearchActorDoc {
                            did: actor.did,
                            handle: actor.handle,
                            display_name: actor.display_name.unwrap_or_default(),
                            description: actor.description.unwrap_or_default(),
                            is_bot: actor.is_bot,
                            followers_count: actor.followers_count,
                        })?;
                    }
                }
            }
            JetstreamEventKind::Account => {
                if let Some(ref acct) = event.account {
                    let status_str = acct
                        .status
                        .as_ref()
                        .and_then(|s| serde_json::to_string(s).ok())
                        .map(|s| s.trim_matches('"').to_owned());
                    self.inner.store.update_actor_account(
                        &acct.did,
                        acct.active,
                        status_str.as_deref(),
                        &acct.time,
                    )?;
                }
            }
        }
        Ok(())
    }

    /// Spawns a background task consuming a `RelayService::subscribe_jetstream()` broadcast channel.
    pub fn spawn_jetstream_consumer(
        &self,
        mut rx: broadcast::Receiver<JetstreamEvent>,
    ) -> JoinHandle<()> {
        let svc = self.clone();
        tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(ev) => {
                        if let Err(err) = svc.ingest_jetstream_event(&ev) {
                            warn!(error = %err, "bsky_appview failed to ingest JetstreamEvent");
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        warn!(skipped, "bsky_appview jetstream consumer lagged");
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        })
    }

    fn apply_search_sync(&self, action: SearchSyncAction) -> AppViewResult<()> {
        match action {
            SearchSyncAction::None => Ok(()),
            SearchSyncAction::UpsertPost(doc) => self.inner.search.upsert_post(&doc),
            SearchSyncAction::UpsertActor(doc) => self.inner.search.upsert_actor(&doc),
            SearchSyncAction::UpsertFeedGen(doc) => self.inner.search.upsert_feed_generator(&doc),
            SearchSyncAction::UpsertStarterPack(doc) => {
                self.inner.search.upsert_starter_pack(&doc)
            }
            SearchSyncAction::DeleteKey(key) => self.inner.search.delete_by_key(&key),
        }
    }

    // -----------------------------------------------------------------------
    // Labeler Negotiation & Active Label Hydration
    // -----------------------------------------------------------------------

    /// Parses the `atproto-accept-labelers` header using this service's default labeler fallback.
    pub fn resolve_accepted_labelers(
        &self,
        header: Option<&str>,
    ) -> AppViewResult<Vec<AcceptedLabeler>> {
        let default = self
            .inner
            .default_labeler
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        parse_accept_labelers_header(header, default.as_ref())
    }

    /// Fetches active labels from all accepted labelers (in-process `OzoneService` + HTTP fallback).
    pub async fn build_label_context(
        &self,
        accepted: Vec<AcceptedLabeler>,
        subject_uris: &[String],
    ) -> AppViewResult<LabelContext> {
        if accepted.is_empty() || subject_uris.is_empty() {
            return Ok(LabelContext::from_active_labels(accepted, Vec::new()));
        }

        let dedup_uris: Vec<String> = {
            let mut seen = HashSet::new();
            subject_uris
                .iter()
                .filter(|u| seen.insert((*u).clone()))
                .cloned()
                .collect()
        };

        let mut all_labels: Vec<Label> = Vec::new();
        for labeler in &accepted {
            let in_proc = self
                .inner
                .ozone_services
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .find(|s| s.config().service_did == labeler.did)
                .cloned();

            if let Some(ozone) = in_proc {
                if let Ok(labels) = ozone.query_active_labels(&dedup_uris, &[labeler.did.clone()]) {
                    all_labels.extend(labels);
                }
            } else if let Some(endpoint) = self
                .inner
                .auth
                .get_did_document(&labeler.did)
                .and_then(|d| d.labeler_endpoint().map(str::to_owned))
            {
                if let Ok(labels) = self
                    .fetch_remote_active_labels(&endpoint, &labeler.did, &dedup_uris)
                    .await
                {
                    all_labels.extend(labels);
                }
            }
        }

        Ok(LabelContext::from_active_labels(accepted, all_labels))
    }

    async fn fetch_remote_active_labels(
        &self,
        endpoint: &str,
        source_did: &Did,
        uris: &[String],
    ) -> AppViewResult<Vec<Label>> {
        let allow_dev_http = self.allow_dev_http();
        let validated_ep = atproto_pds::proxy::validate_outbound_url(endpoint, allow_dev_http)
            .map_err(|e| AppViewError::InvalidRequest(format!("SSRF blocked labeler endpoint: {e}")))?;
        atproto_pds::proxy::validate_resolved_host_ssrf(&validated_ep, allow_dev_http)
            .await
            .map_err(|e| AppViewError::InvalidRequest(format!("SSRF blocked labeler host: {e}")))?;
        let mut url = url::Url::parse(&format!(
            "{}/xrpc/com.atproto.label.queryLabels",
            validated_ep.as_str().trim_end_matches('/')
        ))
        .map_err(|e| AppViewError::Internal(format!("invalid labeler endpoint: {e}")))?;
        {
            let mut qp = url.query_pairs_mut();
            for u in uris {
                qp.append_pair("uriPatterns", u);
            }
            qp.append_pair("sources", source_did.as_str());
            qp.append_pair("limit", "250");
        }
        let resp = self
            .inner
            .http_client
            .get(url)
            .send()
            .await
            .map_err(|e| AppViewError::Internal(format!("remote queryLabels failed: {e}")))?;
        if !resp.status().is_success() {
            return Ok(Vec::new());
        }
        let out: QueryLabelsOutput = resp
            .json()
            .await
            .map_err(|e| AppViewError::Internal(format!("invalid remote queryLabels JSON: {e}")))?;

        let now = Utc::now();
        let mut active_map: std::collections::HashMap<(String, String, String), Label> =
            std::collections::HashMap::new();
        for lbl in out.labels {
            if let Some(exp) = &lbl.exp
                && exp.to_utc_chrono() <= now
            {
                continue;
            }
            let key = (lbl.src.to_string(), lbl.uri.clone(), lbl.val.clone());
            if lbl.neg.unwrap_or(false) {
                active_map.remove(&key);
            } else {
                active_map.insert(key, lbl);
            }
        }
        Ok(active_map.into_values().collect())
    }

    /// Creates a [`HydrationCtx`] borrowing this service's store and config.
    pub(crate) fn hydration_ctx<'a>(
        &'a self,
        viewer: Option<&'a Did>,
        labels: &'a LabelContext,
    ) -> HydrationCtx<'a> {
        HydrationCtx {
            store: &self.inner.store,
            service_url: &self.inner.config.service_url,
            viewer,
            labels,
            trusted_verifiers: self
                .inner
                .trusted_verifiers
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
        }
    }

    /// Computes the `Atproto-Repo-Rev` response header value for Read-After-Write overlay parity.
    pub fn resolve_repo_rev_header(
        &self,
        viewer: Option<&Did>,
        subject_did: Option<&Did>,
    ) -> Option<String> {
        if let Some(v) = viewer
            && let Ok(Some(rev)) = self.inner.store.latest_rev_for(v)
        {
            return Some(rev);
        }
        if let Some(s) = subject_did
            && let Ok(Some(rev)) = self.inner.store.latest_rev_for(s)
        {
            return Some(rev);
        }
        self.inner.store.global_latest_rev().ok().flatten()
    }

    // -----------------------------------------------------------------------
    // Image Proxy (`GET /img/{preset}/{did}/{cid}`)
    // -----------------------------------------------------------------------

    /// Fetches a blob across attached `BlobProvider`s and encodes it for `preset` using `image 0.25`.
    /// Enforces Ozone `!takedown`/`!suspend` redaction on the author DID & blob before serving.
    pub async fn fetch_and_render_image(
        &self,
        preset: ImagePreset,
        did: &Did,
        cid: &CidV1,
    ) -> AppViewResult<(String, Vec<u8>)> {
        if let Some(actor) = self.inner.store.get_actor(did.as_str())?
            && (!actor.active
                || matches!(
                    actor.status.as_deref(),
                    Some("takendown" | "deactivated" | "suspended" | "deleted")
                ))
        {
            return Err(AppViewError::NotFound(format!(
                "blob unavailable for inactive or takendown did='{did}'"
            )));
        }
        let accepted = self.resolve_accepted_labelers(None)?;
        if !accepted.is_empty() {
            let cid_str = cid.to_string();
            let blob_key = format!("{did}/{cid_str}");
            let subjects = vec![did.to_string(), cid_str.clone(), blob_key.clone()];
            let label_ctx = self.build_label_context(accepted, &subjects).await?;
            if label_ctx.is_redacted(did.as_str())
                || label_ctx.is_redacted(&cid_str)
                || label_ctx.is_redacted(&blob_key)
            {
                return Err(AppViewError::NotFound(format!(
                    "blob redacted for did='{did}' cid='{cid}'"
                )));
            }
        }
        let providers = self
            .inner
            .blob_providers
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        for provider in providers {
            if let Some((_mime, bytes)) = provider.fetch_blob(did, cid).await? {
                return process_image_preset(&bytes, preset);
            }
        }
        Err(AppViewError::NotFound(format!(
            "blob not found for did='{did}' cid='{cid}'"
        )))
    }

    /// Helper for validating numeric `limit` bounds.
    pub(crate) fn validate_limit(
        limit: Option<i64>,
        default: usize,
        max: usize,
    ) -> AppViewResult<usize> {
        match limit {
            None => Ok(default),
            Some(v) if v >= 1 && (v as usize) <= max => Ok(v as usize),
            Some(v) => Err(AppViewError::InvalidRequest(format!(
                "limit {v} must be in 1..={max}"
            ))),
        }
    }

    /// Helper to find an attached in-process `FeedGenService` by service DID.
    pub(crate) fn find_in_process_feedgen(&self, service_did: &Did) -> Option<FeedGenService> {
        self.inner
            .feedgen_services
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|fg| fg.config().service_did == *service_did)
            .cloned()
    }

    /// Helper to find an attached in-process `OzoneService` by service DID.
    pub(crate) fn find_in_process_ozone(&self, service_did: &Did) -> Option<OzoneService> {
        self.inner
            .ozone_services
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|oz| oz.config().service_did == *service_did)
            .cloned()
    }

    /// Collects subject URIs for a batch of posts (post URIs + author DIDs + quoted URIs + reply URIs).
    pub(crate) fn collect_post_label_subjects(
        &self,
        post_uris: &[String],
    ) -> AppViewResult<Vec<String>> {
        let mut subjects: Vec<String> = Vec::new();
        for uri in post_uris {
            subjects.push(uri.clone());
            if let Some(p) = self.inner.store.get_post(uri)? {
                subjects.push(p.author_did.clone());
                if let Some(q) = p.quote_uri {
                    subjects.push(q.clone());
                    if let Some(qp) = self.inner.store.get_post(&q)? {
                        subjects.push(qp.author_did);
                    }
                }
                if let Some(r) = p.reply_root_uri {
                    subjects.push(r);
                }
                if let Some(par) = p.reply_parent_uri {
                    subjects.push(par);
                }
            }
        }
        Ok(subjects)
    }

    /// Synthesizes a fallback `GeneratorView` from an attached `FeedGenService` when a built-in
    /// feed hasn't yet been written as a PDS record.
    pub(crate) fn fallback_builtin_generators(&self) -> Vec<crate::store::FeedGenRow> {
        let mut out = Vec::new();
        let now = Datetime::now().to_string();
        let now_ms = Utc::now().timestamp_millis();
        for fg in self
            .inner
            .feedgen_services
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
        {
            let desc = fg.describe_feed_generator();
            for feed in desc.feeds {
                let rkey = feed
                    .uri
                    .rkey()
                    .map(|r| r.as_str().to_owned())
                    .unwrap_or_default();
                let creator_did = feed
                    .uri
                    .authority()
                    .as_did()
                    .map(ToString::to_string)
                    .unwrap_or_else(|| desc.did.to_string());
                let display_name = match rkey.as_str() {
                    "discover" => "Discover".to_owned(),
                    "popular-with-friends" => "Popular With Friends".to_owned(),
                    "bot-showcase" => "AI Bot Showcase".to_owned(),
                    other => other.to_owned(),
                };
                let cid = CidV1::cid_for_raw(feed.uri.as_str().as_bytes()).to_string();
                out.push(crate::store::FeedGenRow {
                    uri: feed.uri.to_string(),
                    cid,
                    creator_did,
                    rkey,
                    service_did: desc.did.to_string(),
                    display_name,
                    description: Some("Built-in community algorithmic feed".to_owned()),
                    description_facets_json: None,
                    avatar_cid: None,
                    accepts_interactions: true,
                    content_mode: None,
                    self_labels_json: None,
                    record_json: "{}".to_owned(),
                    like_count: 0,
                    created_at: now.clone(),
                    indexed_at: now.clone(),
                    indexed_at_ms: now_ms,
                });
            }
        }
        out
    }
}
