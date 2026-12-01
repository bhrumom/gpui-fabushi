//! Cached DID Document resolver supporting `did:plc`, `did:web`, SSRF validation,
//! local registration, and one-time force-refresh on signature mismatch.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::RwLock;

use atproto_core::syntax::{Did, DidDocument};

use crate::error::{RelayError, RelayResult};
use crate::security::validate_outbound_url_with_dns;
use crate::store::RelayStore;

/// Resolves and caches W3C/ATProto [`DidDocument`]s across memory, SQLite, local registry, and HTTP.
#[derive(Clone)]
pub struct DidResolver {
    store: RelayStore,
    http: reqwest::Client,
    plc_url: String,
    dev_mode: bool,
    cache: Arc<RwLock<HashMap<Did, DidDocument>>>,
    registered: Arc<RwLock<HashMap<Did, DidDocument>>>,
}

impl DidResolver {
    /// Creates a new resolver backed by `store` and `plc_url`.
    pub fn new(store: RelayStore, plc_url: String, dev_mode: bool) -> RelayResult<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| RelayError::Internal(format!("failed to build HTTP client: {e}")))?;
        Ok(Self {
            store,
            http,
            plc_url: plc_url.trim_end_matches('/').to_owned(),
            dev_mode,
            cache: Arc::new(RwLock::new(HashMap::new())),
            registered: Arc::new(RwLock::new(HashMap::new())),
        })
    }

    /// Registers a local/in-process DID Document (used by co-located PDS services and offline tests).
    pub fn register_did_document(&self, doc: DidDocument) {
        let did = doc.id.clone();
        if let Ok(json) = serde_json::to_string(&doc) {
            let _ = self.store.save_cached_did_doc(&did, &json);
        }
        self.registered.write().insert(did.clone(), doc.clone());
        self.cache.write().insert(did, doc);
    }

    /// Resolves the [`DidDocument`] for `did`.
    ///
    /// When `force_refresh` is `false`, consults in-memory cache, local registry, and SQLite cache
    /// before performing SSRF-validated outbound HTTP resolution (`did:plc` or `did:web`).
    /// When `force_refresh` is `true`, bypasses caches and re-fetches from the authoritative source
    /// (falling back to any locally registered DID document when present).
    pub async fn resolve(&self, did: &Did, force_refresh: bool) -> RelayResult<DidDocument> {
        if !force_refresh {
            if let Some(doc) = self.cache.read().get(did).cloned() {
                return Ok(doc);
            }
            if let Some(doc) = self.registered.read().get(did).cloned() {
                self.cache.write().insert(did.clone(), doc.clone());
                return Ok(doc);
            }
            if let Some(json) = self.store.get_cached_did_doc(did)?
                && let Ok(doc) = serde_json::from_str::<DidDocument>(&json)
                && doc.validate_id(did).is_ok()
            {
                self.cache.write().insert(did.clone(), doc.clone());
                return Ok(doc);
            }
        } else if let Some(doc) = self.registered.read().get(did).cloned() {
            self.cache.write().insert(did.clone(), doc.clone());
            return Ok(doc);
        }

        let target_url = if did.is_plc() {
            if !did.is_valid_plc() {
                return Err(RelayError::InvalidCommit(format!("invalid did:plc '{did}'")));
            }
            format!("{}/{}", self.plc_url, did.as_str())
        } else if did.is_web() {
            did.web_resolution_url(self.dev_mode)?
        } else {
            return Err(RelayError::InvalidCommit(format!(
                "unsupported DID method '{}' for '{did}'",
                did.method()
            )));
        };

        let validated_url = validate_outbound_url_with_dns(&target_url, self.dev_mode).await?;
        let resp = self
            .http
            .get(validated_url)
            .header(reqwest::header::ACCEPT, "application/did+ld+json, application/json")
            .send()
            .await
            .map_err(|e| RelayError::Upstream(format!("DID resolution request failed for '{did}': {e}")))?;

        if !resp.status().is_success() {
            return Err(RelayError::Upstream(format!(
                "DID resolution for '{did}' returned HTTP {}",
                resp.status()
            )));
        }

        let body = resp
            .text()
            .await
            .map_err(|e| RelayError::Upstream(format!("failed reading DID document body for '{did}': {e}")))?;
        let doc: DidDocument = serde_json::from_str(&body).map_err(|e| {
            RelayError::InvalidCommit(format!("invalid DID document JSON for '{did}': {e}"))
        })?;
        doc.validate_id(did)?;

        let _ = self.store.save_cached_did_doc(did, &body);
        self.cache.write().insert(did.clone(), doc.clone());
        Ok(doc)
    }

    /// Evicts `did` from the in-memory cache so the next lookup refreshes it.
    pub fn invalidate(&self, did: &Did) {
        self.cache.write().remove(did);
    }
}
