//! DID Document resolver (`did:plc` & `did:web`) with local registry, SQLite cache, SSRF guard,
//! and bounded streaming HTTP response reads.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use atproto_core::syntax::{Did, DidDocument};

use crate::error::{RelayError, RelayResult};
use crate::security::validate_outbound_url_with_dns;
use crate::store::RelayStore;

/// Hard upper bound on DID document response bodies (`1 MiB`) to prevent OOM DoS from untrusted hosts.
pub const MAX_DID_DOC_BYTES: usize = 1024 * 1024;

/// Cached DID document resolver with strict SSRF protection and key-rotation refresh support.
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
    /// Creates a new `DidResolver` backed by `store` and outbound `plc_url`.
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
        match serde_json::to_string(&doc) {
            Ok(json) => {
                if let Err(err) = self.store.save_cached_did_doc(&did, &json) {
                    tracing::warn!(
                        did = %did,
                        error = %err,
                        "failed to persist registered DID document to relay cache"
                    );
                }
            }
            Err(err) => {
                tracing::warn!(
                    did = %did,
                    error = %err,
                    "failed to serialize registered DID document"
                );
            }
        }
        self.registered
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(did.clone(), doc.clone());
        self.cache
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(did, doc);
    }

    /// Resolves the [`DidDocument`] for `did`.
    ///
    /// When `force_refresh` is `false`, consults in-memory cache, local registry, and SQLite cache
    /// before performing SSRF-validated outbound HTTP resolution (`did:plc` or `did:web`).
    /// When `force_refresh` is `true`, bypasses caches and re-fetches from the authoritative source
    /// (falling back to any locally registered DID document when present).
    pub async fn resolve(&self, did: &Did, force_refresh: bool) -> RelayResult<DidDocument> {
        if !force_refresh {
            if let Some(doc) = self
                .cache
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .get(did)
                .cloned()
            {
                return Ok(doc);
            }
            if let Some(doc) = self
                .registered
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .get(did)
                .cloned()
            {
                self.cache
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(did.clone(), doc.clone());
                return Ok(doc);
            }
            if let Some(json) = self.store.get_cached_did_doc(did)?
                && let Ok(doc) = serde_json::from_str::<DidDocument>(&json)
                && doc.validate_id(did).is_ok()
            {
                self.cache
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(did.clone(), doc.clone());
                return Ok(doc);
            }
        } else if let Some(doc) = self
            .registered
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(did)
            .cloned()
        {
            self.cache
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .insert(did.clone(), doc.clone());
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
        let mut resp = self
            .http
            .get(validated_url)
            .header(
                reqwest::header::ACCEPT,
                "application/did+ld+json, application/json",
            )
            .send()
            .await
            .map_err(|e| {
                RelayError::Upstream(format!("DID resolution request failed for '{did}': {e}"))
            })?;

        if !resp.status().is_success() {
            return Err(RelayError::Upstream(format!(
                "DID resolution for '{did}' returned HTTP {}",
                resp.status()
            )));
        }

        if let Some(cl) = resp.content_length()
            && cl > MAX_DID_DOC_BYTES as u64
        {
            return Err(RelayError::Upstream(format!(
                "DID document for '{did}' exceeds maximum allowed size of {MAX_DID_DOC_BYTES} bytes (content-length {cl})"
            )));
        }

        let mut raw = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|e| {
            RelayError::Upstream(format!("failed reading DID document body for '{did}': {e}"))
        })? {
            if raw.len().saturating_add(chunk.len()) > MAX_DID_DOC_BYTES {
                return Err(RelayError::Upstream(format!(
                    "DID document for '{did}' exceeds maximum allowed size of {MAX_DID_DOC_BYTES} bytes"
                )));
            }
            raw.extend_from_slice(&chunk);
        }

        let body = String::from_utf8(raw).map_err(|e| {
            RelayError::InvalidCommit(format!("DID document for '{did}' is not valid UTF-8: {e}"))
        })?;
        let doc: DidDocument = serde_json::from_str(&body).map_err(|e| {
            RelayError::InvalidCommit(format!("invalid DID document JSON for '{did}': {e}"))
        })?;
        doc.validate_id(did)?;

        if let Err(err) = self.store.save_cached_did_doc(did, &body) {
            tracing::warn!(
                did = %did,
                error = %err,
                "failed to persist resolved DID document to relay SQLite cache"
            );
        }
        self.cache
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(did.clone(), doc.clone());
        Ok(doc)
    }

    /// Evicts `did` from the in-memory cache so the next lookup refreshes it.
    pub fn invalidate(&self, did: &Did) {
        self.cache
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(did);
    }
}
