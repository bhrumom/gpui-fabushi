//! ATProto DID Document structures and strict key/service lookup helpers.

use serde::{Deserialize, Serialize};

use crate::error::{AtprotoError, Result};
use crate::syntax::did::Did;
use crate::syntax::handle::Handle;

/// A cryptographic verification method entry in a DID Document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerificationMethod {
    /// Fragment (`#atproto`) or full DID fragment (`did:plc:...#atproto`).
    pub id: String,
    /// Verification method type (e.g. `"Multikey"`, `"EcdsaSecp256k1VerificationKey2019"`).
    #[serde(rename = "type")]
    pub key_type: String,
    /// Controller DID string; MUST match the containing `DidDocument.id`.
    pub controller: String,
    /// Multibase-encoded public key string (e.g. `zQ3sh...` or `zDn...`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_key_multibase: Option<String>,
}

/// A service endpoint entry in a DID Document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceEndpoint {
    /// Service fragment (`#atproto_pds`) or full DID fragment (`did:plc:...#atproto_pds`).
    pub id: String,
    /// Service type (e.g. `"AtprotoPersonalDataServer"`, `"BskyAppView"`).
    #[serde(rename = "type")]
    pub service_type: String,
    /// HTTPS (or dev HTTP) endpoint URL.
    pub service_endpoint: String,
}

/// ATProto DID Document representation (`did:plc` / `did:web`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DidDocument {
    #[serde(rename = "@context", default, skip_serializing_if = "Vec::is_empty")]
    pub context: Vec<String>,
    pub id: Did,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub also_known_as: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verification_method: Vec<VerificationMethod>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub service: Vec<ServiceEndpoint>,
}

impl DidDocument {
    /// Validates that `self.id` matches `expected_did`.
    pub fn validate_id(&self, expected_did: &Did) -> Result<()> {
        if &self.id == expected_did {
            Ok(())
        } else {
            Err(AtprotoError::syntax(
                "did_document",
                format!(
                    "DID document id '{}' does not match expected '{}'",
                    self.id, expected_did
                ),
            ))
        }
    }

    /// Matches a fragment id (accepting either `"frag"` or `"#frag"`) against either
    /// `"#<frag>"` or `"<doc.id>#<frag>"`.
    fn matches_fragment(&self, candidate_id: &str, fragment: &str) -> bool {
        let frag = fragment.strip_prefix('#').unwrap_or(fragment);
        if let Some(rest) = candidate_id.strip_prefix('#') {
            return rest == frag;
        }
        if let Some(rest) = candidate_id.strip_prefix(self.id.as_str())
            && let Some(rest_frag) = rest.strip_prefix('#')
        {
            return rest_frag == frag;
        }
        false
    }

    /// Finds the first `VerificationMethod` matching `#<fragment>` or `<doc.id>#<fragment>`
    /// whose `controller` matches `self.id`.
    pub fn verification_method(&self, fragment: &str) -> Option<&VerificationMethod> {
        self.verification_method.iter().find(|vm| {
            vm.controller == self.id.as_str() && self.matches_fragment(&vm.id, fragment)
        })
    }

    /// Returns the account's repository/commit signing key (`#atproto`).
    pub fn atproto_signing_key(&self) -> Option<&VerificationMethod> {
        self.verification_method("atproto")
    }

    /// Returns the labeler's dedicated label signing key (`#atproto_label`).
    ///
    /// Per ATProto specification, this NEVER falls back to `#atproto`.
    pub fn atproto_label_key(&self) -> Option<&VerificationMethod> {
        self.verification_method("atproto_label")
    }

    /// Returns the optional key-encapsulation verification method (`#atproto_kem`).
    pub fn atproto_kem_key(&self) -> Option<&VerificationMethod> {
        self.verification_method("atproto_kem")
    }

    /// Finds the first valid service endpoint URL matching `id` (`#frag` or `<doc.id>#frag`)
    /// and optional `expected_type`. Rejects empty, non-HTTP(S), or `@`-userinfo URLs.
    pub fn service_endpoint(&self, id: &str, expected_type: Option<&str>) -> Option<&str> {
        let entry = self.service.iter().find(|svc| {
            self.matches_fragment(&svc.id, id)
                && expected_type.is_none_or(|t| svc.service_type == t)
        })?;
        let url = entry.service_endpoint.as_str();
        if is_valid_service_url(url) {
            Some(url)
        } else {
            None
        }
    }

    /// Returns the account's PDS endpoint (`#atproto_pds`, type `AtprotoPersonalDataServer`).
    pub fn pds_endpoint(&self) -> Option<&str> {
        self.service_endpoint("#atproto_pds", Some("AtprotoPersonalDataServer"))
    }

    /// Returns the AppView service endpoint (`#bsky_appview`, type `BskyAppView`).
    pub fn appview_endpoint(&self) -> Option<&str> {
        self.service_endpoint("#bsky_appview", Some("BskyAppView"))
    }

    /// Returns the Feed Generator service endpoint (`#bsky_fg`, type `BskyFeedGenerator`).
    pub fn feedgen_endpoint(&self) -> Option<&str> {
        self.service_endpoint("#bsky_fg", Some("BskyFeedGenerator"))
    }

    /// Returns the Labeler service endpoint (`#atproto_labeler`, type `AtprotoLabeler`).
    pub fn labeler_endpoint(&self) -> Option<&str> {
        self.service_endpoint("#atproto_labeler", Some("AtprotoLabeler"))
    }

    /// Extracts the first valid `at://<handle>` from `alsoKnownAs`, normalized to lowercase.
    ///
    /// Note: this handle is unverified until confirmed bidirectionally via DNS TXT or HTTPS.
    pub fn claimed_handle(&self) -> Option<Handle> {
        for aka in &self.also_known_as {
            if let Some(rest) = aka.strip_prefix("at://")
                && let Ok(handle) = Handle::parse(rest)
            {
                return Some(handle.normalize());
            }
        }
        None
    }

    /// Returns `true` iff the canonical claimed handle (first valid `at://<handle>` in
    /// `alsoKnownAs`) matches `handle` ASCII case-insensitively.
    pub fn has_also_known_as_handle(&self, handle: &Handle) -> bool {
        self.claimed_handle().as_ref() == Some(handle)
    }

    /// Returns the verified normalized handle if the claimed handle has an allowed TLD
    /// and `resolved_handle_did` confirms `self.id`; otherwise returns `handle.invalid`.
    pub fn verified_handle(
        &self,
        resolved_handle_did: Option<&Did>,
        allow_test_tld: bool,
    ) -> Handle {
        match (self.claimed_handle(), resolved_handle_did) {
            (Some(claimed), Some(resolved))
                if resolved == &self.id && claimed.is_resolvable(allow_test_tld) =>
            {
                claimed.normalize()
            }
            _ => Handle::invalid(),
        }
    }
}

fn is_valid_service_url(url: &str) -> bool {
    let rest = if let Some(r) = url.strip_prefix("https://") {
        r
    } else if let Some(r) = url.strip_prefix("http://") {
        r
    } else {
        return false;
    };
    if rest.is_empty() || !url.is_ascii() || url.bytes().any(|b| b.is_ascii_whitespace()) {
        return false;
    }
    let authority = rest.split('/').next().unwrap_or("");
    !authority.is_empty() && !authority.contains('@')
}
