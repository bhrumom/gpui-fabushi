//! Configuration, DID document synthesis, and metadata discovery for `bsky_ozone`.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use atproto_core::crypto::{KeyCurve, SigningKey};
use atproto_core::syntax::{Did, DidDocument, ServiceEndpoint, VerificationMethod};

use crate::error::OzoneResult;

/// Default maximum sequence window retained for `subscribeLabels` cursor backfill.
pub const DEFAULT_BACKFILL_WINDOW_SEQ: i64 = 100_000;

/// Default live broadcast buffer capacity for `subscribeLabels`.
pub const DEFAULT_OUTBOX_BUFFER_SIZE: usize = 2_048;

/// Well-known `/.well-known/ozone-metadata.json` payload.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OzoneMetadata {
    pub did: Did,
    pub url: String,
    pub public_key: String,
}

/// Configuration for [`crate::OzoneService`].
pub struct OzoneConfig {
    /// Service DID (e.g. `did:web:ozone.example.com` or `did:plc:...`).
    pub service_did: Did,
    /// Public HTTP(S) base URL of the Ozone labeler service.
    pub service_url: String,
    /// SQLite database file path (`:memory:` if empty or via store helper).
    pub db_path: PathBuf,
    /// Dedicated `#atproto_label` signing key (`K256` or `P256`) used for signed DRISL-CBOR labels.
    pub label_signing_key: SigningKey,
    /// Optional `#atproto` repository/identity signing key published in `/.well-known/did.json`.
    pub atproto_signing_key: Option<SigningKey>,
    /// Bootstrap admin DID automatically seeded with `#roleAdmin` in `team_members`.
    pub admin_did: Did,
    /// Admin password for constant-time HTTP Basic auth (`admin:<admin_password>`).
    pub admin_password: String,
    /// Optional AppView URL advertised by `tools.ozone.server.getConfig` / `getCapabilities`.
    pub appview_url: Option<String>,
    /// Optional PDS URL advertised by `tools.ozone.server.getConfig` / `getCapabilities`.
    pub pds_url: Option<String>,
    /// Optional trusted verifier DID advertised by `tools.ozone.server.getConfig`.
    pub verifier_did: Option<Did>,
    /// Number of trailing sequence numbers retained before `OutdatedCursor` is signaled.
    pub backfill_window_seq: i64,
    /// Live broadcast channel capacity for `com.atproto.label.subscribeLabels`.
    pub outbox_buffer_size: usize,
    /// Optional shared HS256 JWT secret for direct local PDS access tokens (`typ: "at+jwt"`).
    pub jwt_secret: Option<Vec<u8>>,
}

impl Clone for OzoneConfig {
    fn clone(&self) -> Self {
        let clone_key = |k: &SigningKey| {
            let bytes = k.to_bytes();
            SigningKey::from_bytes(k.curve(), &bytes).expect("existing SigningKey is valid")
        };
        Self {
            service_did: self.service_did.clone(),
            service_url: self.service_url.clone(),
            db_path: self.db_path.clone(),
            label_signing_key: clone_key(&self.label_signing_key),
            atproto_signing_key: self.atproto_signing_key.as_ref().map(clone_key),
            admin_did: self.admin_did.clone(),
            admin_password: self.admin_password.clone(),
            appview_url: self.appview_url.clone(),
            pds_url: self.pds_url.clone(),
            verifier_did: self.verifier_did.clone(),
            backfill_window_seq: self.backfill_window_seq,
            outbox_buffer_size: self.outbox_buffer_size,
            jwt_secret: self.jwt_secret.clone(),
        }
    }
}

impl std::fmt::Debug for OzoneConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OzoneConfig")
            .field("service_did", &self.service_did)
            .field("service_url", &self.service_url)
            .field("db_path", &self.db_path)
            .field(
                "label_public_key",
                &self.label_signing_key.verifying_key().to_multikey(),
            )
            .field("admin_did", &self.admin_did)
            .field("appview_url", &self.appview_url)
            .field("pds_url", &self.pds_url)
            .field("verifier_did", &self.verifier_did)
            .field("backfill_window_seq", &self.backfill_window_seq)
            .field("outbox_buffer_size", &self.outbox_buffer_size)
            .field("has_jwt_secret", &self.jwt_secret.is_some())
            .finish()
    }
}

impl OzoneConfig {
    /// Builds a self-contained test configuration rooted in `dir` with freshly generated K-256 keys.
    pub fn for_testing(dir: &Path, service_did: &str, service_url: &str) -> OzoneResult<Self> {
        let did = Did::parse(service_did)?;
        let label_signing_key = SigningKey::generate(KeyCurve::K256)?;
        let atproto_signing_key = SigningKey::generate(KeyCurve::K256)?;
        Ok(Self {
            service_did: did.clone(),
            service_url: service_url.trim_end_matches('/').to_owned(),
            db_path: dir.join("ozone.sqlite"),
            label_signing_key,
            atproto_signing_key: Some(atproto_signing_key),
            admin_did: did,
            admin_password: "ozone-test-admin-password".to_owned(),
            appview_url: Some(service_url.trim_end_matches('/').to_owned()),
            pds_url: Some(service_url.trim_end_matches('/').to_owned()),
            verifier_did: None,
            backfill_window_seq: DEFAULT_BACKFILL_WINDOW_SEQ,
            outbox_buffer_size: DEFAULT_OUTBOX_BUFFER_SIZE,
            jwt_secret: Some(b"ozone-test-hs256-jwt-secret".to_vec()),
        })
    }

    /// Synthesizes the canonical `/.well-known/did.json` document declaring `#atproto_label`,
    /// optional `#atproto`, and `#atproto_labeler` (`AtprotoLabeler`).
    pub fn did_document(&self) -> DidDocument {
        let mut verification_method = Vec::new();
        if let Some(atproto_key) = &self.atproto_signing_key {
            verification_method.push(VerificationMethod {
                id: format!("{}#atproto", self.service_did),
                key_type: "Multikey".to_owned(),
                controller: self.service_did.as_str().to_owned(),
                public_key_multibase: Some(atproto_key.verifying_key().to_multikey()),
            });
        }
        verification_method.push(VerificationMethod {
            id: format!("{}#atproto_label", self.service_did),
            key_type: "Multikey".to_owned(),
            controller: self.service_did.as_str().to_owned(),
            public_key_multibase: Some(self.label_signing_key.verifying_key().to_multikey()),
        });

        let service = vec![ServiceEndpoint {
            id: "#atproto_labeler".to_owned(),
            service_type: "AtprotoLabeler".to_owned(),
            service_endpoint: self.service_url.trim_end_matches('/').to_owned(),
        }];

        DidDocument {
            context: vec![
                "https://www.w3.org/ns/did/v1".to_owned(),
                "https://w3id.org/security/multikey/v1".to_owned(),
            ],
            id: self.service_did.clone(),
            also_known_as: Vec::new(),
            verification_method,
            service,
        }
    }

    /// Synthesizes the `/.well-known/ozone-metadata.json` payload.
    pub fn metadata(&self) -> OzoneMetadata {
        OzoneMetadata {
            did: self.service_did.clone(),
            url: self.service_url.trim_end_matches('/').to_owned(),
            public_key: self.label_signing_key.verifying_key().to_multikey(),
        }
    }
}
