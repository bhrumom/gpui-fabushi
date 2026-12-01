//! ATProto Handle syntax validation, normalization, and bidirectional DNS/HTTPS verification.

use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::{AtprotoError, HandleResolutionError, Result};
use crate::syntax::did::Did;
use crate::syntax::did_doc::DidDocument;

/// Canonical sentinel handle representing an unverified or invalid handle.
pub const INVALID_HANDLE: &str = "handle.invalid";

/// Reserved / non-resolvable top-level domains disallowed for production ATProto handles.
pub const DISALLOWED_TLDS: &[&str] = &[
    "alt",
    "arpa",
    "example",
    "internal",
    "invalid",
    "local",
    "localhost",
    "onion",
];

/// Resolution mechanism that produced a handle -> DID mapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandleResolutionMethod {
    DnsTxt,
    HttpsWellKnown,
}

/// Result of reconciling DNS TXT and HTTPS `/.well-known/atproto-did` candidates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandleResolutionOutcome {
    pub did: Did,
    pub method: HandleResolutionMethod,
    pub conflicted_with_https: bool,
}

/// Validated ATProto Handle preserving lossless original casing while comparing ASCII case-insensitively.
#[derive(Debug, Clone)]
pub struct Handle(String);

impl Handle {
    /// Maximum allowed length of a handle in ASCII bytes.
    pub const MAX_LEN: usize = 253;

    /// Maximum handle length that still fits inside a 253-byte `_atproto.<handle>` DNS query.
    pub const MAX_DNS_TXT_LEN: usize = 244;

    /// Parses and validates ATProto handle syntax while preserving raw original casing.
    pub fn parse(input: &str) -> Result<Self> {
        if input.is_empty() {
            return Err(AtprotoError::syntax("handle", "handle must not be empty"));
        }
        if input.len() > Self::MAX_LEN {
            return Err(AtprotoError::syntax(
                "handle",
                format!(
                    "handle length {} exceeds maximum {}",
                    input.len(),
                    Self::MAX_LEN
                ),
            ));
        }
        if !input.is_ascii() {
            return Err(AtprotoError::syntax("handle", "handle must be ASCII"));
        }

        let labels: Vec<&str> = input.split('.').collect();
        if labels.len() < 2 {
            return Err(AtprotoError::syntax(
                "handle",
                "handle must contain at least two labels separated by '.'",
            ));
        }

        let last_idx = labels.len() - 1;
        for (idx, label) in labels.iter().enumerate() {
            if label.is_empty() || label.len() > 63 {
                return Err(AtprotoError::syntax(
                    "handle",
                    "each handle label must be 1..=63 characters",
                ));
            }
            let bytes = label.as_bytes();
            if bytes[0] == b'-' || bytes[bytes.len() - 1] == b'-' {
                return Err(AtprotoError::syntax(
                    "handle",
                    "handle labels must not start or end with '-'",
                ));
            }
            if !bytes.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'-') {
                return Err(AtprotoError::syntax(
                    "handle",
                    "handle labels may only contain ASCII letters, digits, and '-'",
                ));
            }
            if idx == last_idx && !bytes[0].is_ascii_alphabetic() {
                return Err(AtprotoError::syntax(
                    "handle",
                    "handle TLD must start with an ASCII letter",
                ));
            }
        }

        Ok(Self(input.to_owned()))
    }

    /// Parses and immediately normalizes the handle to ASCII lowercase.
    pub fn parse_normalized(input: &str) -> Result<Self> {
        Ok(Self::parse(input)?.normalize())
    }

    /// Returns the sentinel `handle.invalid` handle.
    pub fn invalid() -> Self {
        Self(INVALID_HANDLE.to_owned())
    }

    /// Returns the raw validated string slice (preserving original casing).
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Returns an ASCII-lowercased copy of this handle.
    pub fn normalize(&self) -> Self {
        Self(self.0.to_ascii_lowercase())
    }

    /// Returns the ASCII-lowercased string form of this handle.
    pub fn normalized_str(&self) -> String {
        self.0.to_ascii_lowercase()
    }

    /// Returns the final TLD label slice (in original casing).
    pub fn tld(&self) -> &str {
        self.0.rsplit('.').next().expect("validated handle has TLD")
    }

    /// Returns `true` if this handle equals `handle.invalid` (case-insensitively).
    pub fn is_invalid_handle(&self) -> bool {
        self.0.eq_ignore_ascii_case(INVALID_HANDLE)
    }

    /// Returns `true` if the handle TLD is in the ATProto disallowed TLD set.
    pub fn is_disallowed_tld(&self) -> bool {
        let lower_tld = self.tld().to_ascii_lowercase();
        DISALLOWED_TLDS.contains(&lower_tld.as_str())
    }

    /// Returns `true` if this handle's TLD is resolvable (allowing `.test` only when `allow_test_tld`).
    pub fn is_resolvable(&self, allow_test_tld: bool) -> bool {
        if self.is_disallowed_tld() {
            return false;
        }
        if !allow_test_tld && self.tld().eq_ignore_ascii_case("test") {
            return false;
        }
        true
    }

    /// Returns `true` if `_atproto.<handle>` fits within the 253-byte DNS name limit.
    pub fn can_resolve_via_dns_txt(&self) -> bool {
        self.0.len() <= Self::MAX_DNS_TXT_LEN
    }

    /// Returns the `_atproto.<normalized-handle>` DNS TXT lookup name.
    pub fn dns_txt_query_name(&self) -> String {
        format!("_atproto.{}", self.normalized_str())
    }

    /// Returns the `https://<normalized-handle>/.well-known/atproto-did` URL.
    pub fn well_known_url(&self, use_http_dev: bool) -> String {
        let scheme = if use_http_dev { "http" } else { "https" };
        format!("{scheme}://{}/.well-known/atproto-did", self.normalized_str())
    }

    /// End-to-end pure bidirectional handle verification against a DID Document and DNS/HTTPS candidates.
    pub fn verify_bidirectional<S: AsRef<str>>(
        &self,
        did_doc: &DidDocument,
        dns_txt_records: Option<&[S]>,
        well_known_body: Option<&str>,
        allow_test_tld: bool,
    ) -> Result<HandleResolutionOutcome> {
        if !self.is_resolvable(allow_test_tld) {
            return Err(HandleResolutionError::DisallowedTld(self.tld().to_owned()).into());
        }
        let dns_arg = if self.can_resolve_via_dns_txt() {
            dns_txt_records
        } else {
            None
        };
        let outcome = resolve_handle_candidates(dns_arg, well_known_body)?;
        if did_doc.id != outcome.did {
            return Err(HandleResolutionError::DidDocumentMismatch {
                expected: outcome.did.as_str().to_owned(),
                actual: did_doc.id.as_str().to_owned(),
            }
            .into());
        }
        if !did_doc.has_also_known_as_handle(self) {
            return Err(
                HandleResolutionError::BrokenBidirectionalLink(self.normalized_str()).into(),
            );
        }
        Ok(outcome)
    }
}

/// Parses `_atproto.<handle>` DNS TXT record values.
///
/// Non-`did=` TXT records are ignored. Duplicate identical `did=` entries are accepted,
/// whereas conflicting distinct `did=` entries or malformed `did=` values return an error.
pub fn parse_dns_txt_did<S: AsRef<str>>(records: &[S]) -> Result<Option<Did>> {
    let mut found: Option<Did> = None;
    for raw in records {
        let entry = raw.as_ref().trim();
        let Some(did_str) = entry.strip_prefix("did=") else {
            continue;
        };
        let parsed = Did::parse(did_str)
            .map_err(|_| HandleResolutionError::InvalidDnsTxtDid(did_str.to_owned()))?;
        match &found {
            None => found = Some(parsed),
            Some(existing) if existing == &parsed => {}
            Some(_) => return Err(HandleResolutionError::ConflictingDnsTxtRecords.into()),
        }
    }
    Ok(found)
}

/// Parses an HTTPS `/.well-known/atproto-did` response body (bare DID, no `did=` prefix).
pub fn parse_https_well_known_did(body: &str) -> Result<Did> {
    if body.len() > Did::MAX_LEN + 64 {
        return Err(HandleResolutionError::InvalidWellKnownBody(
            "response body exceeds size limit".to_owned(),
        )
        .into());
    }
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return Err(HandleResolutionError::InvalidWellKnownBody("empty body".to_owned()).into());
    }
    if trimmed.starts_with("did=") {
        return Err(HandleResolutionError::InvalidWellKnownBody(
            "well-known body must contain a bare DID, not 'did=' prefix".to_owned(),
        )
        .into());
    }
    Did::parse(trimmed)
        .map_err(|e| HandleResolutionError::InvalidWellKnownBody(e.to_string()).into())
}

/// Reconciles DNS TXT records and HTTPS well-known body using ATProto precedence rules:
///
/// - DNS TXT takes precedence over HTTPS well-known.
/// - Conflicting or invalid `did=` DNS TXT records ALWAYS fail (never silently fall back to HTTPS).
/// - Falls back to HTTPS well-known only when DNS TXT is omitted or contains no `did=` record.
pub fn resolve_handle_candidates<S: AsRef<str>>(
    dns_txts: Option<&[S]>,
    https_body: Option<&str>,
) -> Result<HandleResolutionOutcome> {
    let dns_result = match dns_txts {
        Some(records) => parse_dns_txt_did(records)?,
        None => None,
    };

    if let Some(dns_did) = dns_result {
        let conflicted_with_https = https_body
            .and_then(|b| parse_https_well_known_did(b).ok())
            .is_some_and(|https_did| https_did != dns_did);
        return Ok(HandleResolutionOutcome {
            did: dns_did,
            method: HandleResolutionMethod::DnsTxt,
            conflicted_with_https,
        });
    }

    if let Some(body) = https_body {
        let https_did = parse_https_well_known_did(body)?;
        return Ok(HandleResolutionOutcome {
            did: https_did,
            method: HandleResolutionMethod::HttpsWellKnown,
            conflicted_with_https: false,
        });
    }

    Err(HandleResolutionError::NotFound.into())
}

/// Verifies bidirectional handle <-> DID confirmation against a resolved DID and DID Document.
///
/// Returns the normalized `Handle` on full bidirectional verification, or `Handle::invalid()`
/// (`handle.invalid`) whenever the TLD is disallowed, resolution failed, DID mismatches,
/// or `alsoKnownAs` does not canonically claim `handle`.
pub fn verify_handle_did_bidirectional(
    handle: &Handle,
    resolved_did: Option<&Did>,
    did_doc: &DidDocument,
    allow_test_tld: bool,
) -> Handle {
    if !handle.is_resolvable(allow_test_tld) {
        return Handle::invalid();
    }
    match resolved_did {
        Some(did) if did == &did_doc.id && did_doc.has_also_known_as_handle(handle) => {
            handle.normalize()
        }
        _ => Handle::invalid(),
    }
}

impl PartialEq for Handle {
    fn eq(&self, other: &Self) -> bool {
        self.0.eq_ignore_ascii_case(&other.0)
    }
}

impl Eq for Handle {}

impl PartialOrd for Handle {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Handle {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0
            .bytes()
            .map(|b| b.to_ascii_lowercase())
            .cmp(other.0.bytes().map(|b| b.to_ascii_lowercase()))
    }
}

impl Hash for Handle {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.len().hash(state);
        for b in self.0.bytes() {
            state.write_u8(b.to_ascii_lowercase());
        }
    }
}

impl fmt::Display for Handle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for Handle {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl FromStr for Handle {
    type Err = AtprotoError;

    fn from_str(s: &str) -> Result<Self> {
        Self::parse(s)
    }
}

impl TryFrom<String> for Handle {
    type Error = AtprotoError;

    fn try_from(value: String) -> Result<Self> {
        Self::parse(&value)
    }
}

impl TryFrom<&str> for Handle {
    type Error = AtprotoError;

    fn try_from(value: &str) -> Result<Self> {
        Self::parse(value)
    }
}

impl From<Handle> for String {
    fn from(value: Handle) -> Self {
        value.0
    }
}

impl Serialize for Handle {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for Handle {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}
