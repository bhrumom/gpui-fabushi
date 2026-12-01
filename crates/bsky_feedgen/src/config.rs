//! Configuration and `/.well-known/did.json` synthesis for `bsky_feedgen`.

use std::path::{Path, PathBuf};

use atproto_core::syntax::{Did, DidDocument, ServiceEndpoint};

use crate::error::FeedGenResult;

/// Configuration for [`crate::FeedGenService`].
#[derive(Clone)]
pub struct FeedGenConfig {
    /// Service DID advertising `#bsky_fg` (`BskyFeedGenerator`).
    pub service_did: Did,
    /// Default publisher DID owning built-in `app.bsky.feed.generator` URIs.
    pub publisher_did: Did,
    /// Public HTTP(S) base URL of the Feed Generator service.
    pub service_url: String,
    /// SQLite database file path (`:memory:` or empty for in-memory store).
    pub db_path: PathBuf,
    /// Optional HS256 JWT secret for direct local PDS access tokens (`typ: "at+jwt"`).
    pub jwt_secret: Option<Vec<u8>>,
    /// Whether HS256 access tokens signed with `jwt_secret` are accepted alongside ES256K/ES256 service auth JWTs.
    pub allow_dev_access_jwt: bool,
    /// Optional privacy policy link returned by `describeFeedGenerator`.
    pub privacy_policy_url: Option<String>,
    /// Optional terms of service link returned by `describeFeedGenerator`.
    pub terms_of_service_url: Option<String>,
}

impl std::fmt::Debug for FeedGenConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FeedGenConfig")
            .field("service_did", &self.service_did)
            .field("publisher_did", &self.publisher_did)
            .field("service_url", &self.service_url)
            .field("db_path", &self.db_path)
            .field("has_jwt_secret", &self.jwt_secret.is_some())
            .field("allow_dev_access_jwt", &self.allow_dev_access_jwt)
            .finish()
    }
}

impl FeedGenConfig {
    /// Builds a self-contained test configuration rooted in `dir`.
    pub fn for_testing(
        dir: &Path,
        service_did: &str,
        publisher_did: &str,
        service_url: &str,
    ) -> FeedGenResult<Self> {
        Ok(Self {
            service_did: Did::parse(service_did)?,
            publisher_did: Did::parse(publisher_did)?,
            service_url: service_url.trim_end_matches('/').to_owned(),
            db_path: dir.join("feedgen.sqlite"),
            jwt_secret: Some(b"feedgen-test-hs256-jwt-secret".to_vec()),
            allow_dev_access_jwt: true,
            privacy_policy_url: None,
            terms_of_service_url: None,
        })
    }

    /// Synthesizes `/.well-known/did.json` declaring `#bsky_fg` (`BskyFeedGenerator`).
    pub fn did_document(&self) -> DidDocument {
        DidDocument {
            context: vec!["https://www.w3.org/ns/did/v1".to_owned()],
            id: self.service_did.clone(),
            also_known_as: Vec::new(),
            verification_method: Vec::new(),
            service: vec![ServiceEndpoint {
                id: "#bsky_fg".to_owned(),
                service_type: "BskyFeedGenerator".to_owned(),
                service_endpoint: self.service_url.trim_end_matches('/').to_owned(),
            }],
        }
    }
}
