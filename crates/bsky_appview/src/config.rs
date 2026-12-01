//! Configuration and DID document synthesis for `bsky_appview`.

use std::path::{Path, PathBuf};

use atproto_core::crypto::{KeyCurve, SigningKey};
use atproto_core::syntax::{Did, DidDocument, ServiceEndpoint, VerificationMethod};

use crate::error::{AppViewError, AppViewResult};
use crate::labelers::AcceptedLabeler;

/// Configuration for a `bsky_appview` instance.
#[derive(Debug)]
pub struct AppViewConfig {
    /// Service identity DID (typically `did:web:<host>`).
    pub service_did: Did,
    /// Public HTTP(S) base URL of this AppView (used for DID doc & `/img/...` URLs).
    pub service_url: String,
    /// SQLite WAL database file path.
    pub db_path: PathBuf,
    /// Optional persistent Tantivy directory (`*.bsky_appview.idx`). `None` uses in-RAM index.
    pub search_index_dir: Option<PathBuf>,
    /// Service signing key (`#atproto` Multikey) used to sign outbound service-auth JWTs.
    pub signing_key: SigningKey,
    /// Default community Ozone labeler DID applied when `atproto-accept-labelers` header is omitted.
    pub default_labeler_did: Option<Did>,
    /// Whether the default labeler has `;redact` authority for `!takedown`/`!suspend`.
    pub default_labeler_redact: bool,
    /// Optional PDS base URL for HTTP `com.atproto.sync.getBlob` fallback.
    pub pds_base_url: Option<String>,
    /// Optional HS256 JWT secret for authenticating local PDS `at+jwt` access tokens.
    pub jwt_secret: Option<Vec<u8>>,
}

impl AppViewConfig {
    /// Constructs a test configuration rooted in `dir` with an in-RAM Tantivy index.
    pub fn for_testing(dir: &Path, service_did: &str, service_url: &str) -> AppViewResult<Self> {
        let did = Did::parse(service_did)
            .map_err(|e| AppViewError::InvalidRequest(format!("invalid service_did: {e}")))?;
        let signing_key = SigningKey::generate(KeyCurve::K256)
            .map_err(|e| AppViewError::Internal(format!("keygen failed: {e}")))?;
        Ok(Self {
            service_did: did,
            service_url: service_url.trim_end_matches('/').to_owned(),
            db_path: dir.join("bsky_appview.sqlite"),
            search_index_dir: None,
            signing_key,
            default_labeler_did: None,
            default_labeler_redact: true,
            pds_base_url: None,
            jwt_secret: None,
        })
    }

    /// Returns the service URL without a trailing slash.
    pub fn normalized_service_url(&self) -> String {
        self.service_url.trim_end_matches('/').to_owned()
    }

    /// Returns the configured default labeler entry, if any.
    pub fn default_labeler(&self) -> Option<AcceptedLabeler> {
        self.default_labeler_did
            .as_ref()
            .map(|did| AcceptedLabeler {
                did: did.clone(),
                redact: self.default_labeler_redact,
            })
    }

    /// Builds the `/.well-known/did.json` DID Document for this AppView service.
    ///
    /// Declares `#atproto` (`Multikey`), `#bsky_appview` (`BskyAppView`), and
    /// `#bsky_notif` (`BskyNotificationService`).
    pub fn did_document(&self) -> DidDocument {
        let endpoint = self.normalized_service_url();
        DidDocument {
            context: vec![
                "https://www.w3.org/ns/did/v1".to_owned(),
                "https://w3id.org/security/multikey/v1".to_owned(),
            ],
            id: self.service_did.clone(),
            also_known_as: Vec::new(),
            verification_method: vec![VerificationMethod {
                id: format!("{}#atproto", self.service_did),
                key_type: "Multikey".to_owned(),
                controller: self.service_did.to_string(),
                public_key_multibase: Some(self.signing_key.verifying_key().to_multikey()),
            }],
            service: vec![
                ServiceEndpoint {
                    id: "#bsky_appview".to_owned(),
                    service_type: "BskyAppView".to_owned(),
                    service_endpoint: endpoint.clone(),
                },
                ServiceEndpoint {
                    id: "#bsky_notif".to_owned(),
                    service_type: "BskyNotificationService".to_owned(),
                    service_endpoint: endpoint,
                },
            ],
        }
    }
}
