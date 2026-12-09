//! Cryptographic Domain Ownership Verification Engine (`fabushi_harness::apps::domain_verify`).
//!
//! Layer-1 authority for third-party HTTPS website ownership proofs:
//! - Strict domain canonicalization (HTTPS-443 only, public DNS, no IP/credentials/BiDi/reserved TLDs, UTS #46 Punycode).
//! - Fail-closed HMAC-SHA256 key loading (`FABUSHI_VERIFICATION_HMAC_KEY` or persistent `0600` keyfile).
//! - Constant-time identity-bound 72h challenge tokens & 90d re-verification cadence.
//! - SSRF-hardened live probing via `SafeHttpPolicy` / `SafeHttpClient` with DNS-pinned connectors.

use std::fmt;
use std::fs;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use thiserror::Error;
use url::{Host, Url};
use zeroize::Zeroizing;

use super::domain_verify_parse::ct_eq_str;
pub use super::domain_verify_parse::{
    match_dns_txt_records, match_html_meta_head, match_well_known_json, match_well_known_txt,
    normalize_dns_txt_value, parse_doh_txt_answer_json, verify_domain_ownership_live,
    verify_domain_ownership_with_dns_lookup,
};
use super::package::sha256_hex;
use crate::atomic_io::write_file_atomic;
use crate::brand::BrandConfigPaths;
use crate::security::policy::HttpPolicyError;

type HmacSha256 = Hmac<Sha256>;

pub const DOMAIN_VERIFY_TOKEN_PREFIX: &str = "fabushi-site-verification=v1.";
pub const DOMAIN_VERIFY_HMAC_DOMAIN: &str = "fabushi-domain-verify-v1";
pub const DOMAIN_VERIFY_WELL_KNOWN_TXT_PATH: &str = "/.well-known/fabushi-site-verification.txt";
pub const DOMAIN_VERIFY_WELL_KNOWN_JSON_PATH: &str = "/.well-known/fabushi-site-verification.json";
pub const DOMAIN_VERIFY_DNS_SUBDOMAIN_PREFIX: &str = "_fabushi-verify.";
pub const DOMAIN_VERIFY_HTML_META_NAME: &str = "fabushi-site-verification";
pub const DOMAIN_VERIFY_CHALLENGE_TTL_MS: i64 = 72 * 3600 * 1000;
pub const DOMAIN_VERIFY_REVERIFY_INTERVAL_MS: i64 = 90 * 24 * 3600 * 1000;
pub const DOMAIN_VERIFY_MAX_WELL_KNOWN_TXT_BYTES: usize = 4 * 1024;
pub const DOMAIN_VERIFY_MAX_WELL_KNOWN_JSON_BYTES: usize = 8 * 1024;
pub const DOMAIN_VERIFY_MAX_HTML_META_BYTES: usize = 64 * 1024;
pub const DOMAIN_VERIFY_MAX_DOH_JSON_BYTES: usize = 32 * 1024;
pub const DOMAIN_VERIFY_MAX_HTML_SAME_HOST_REDIRECTS: usize = 2;
pub const DOMAIN_VERIFY_PROBE_TIMEOUT_SECS: u64 = 10;
pub const DOMAIN_VERIFY_HMAC_KEY_ENV: &str = "FABUSHI_VERIFICATION_HMAC_KEY";
pub const DOMAIN_VERIFY_KEY_REL_PATH: &str = "secrets/domain_verify.key";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DomainVerificationMethod {
    WellKnownFile,
    WellKnownJson,
    DnsTxt,
    HtmlMeta,
}

impl DomainVerificationMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WellKnownFile => "well_known_file",
            Self::WellKnownJson => "well_known_json",
            Self::DnsTxt => "dns_txt",
            Self::HtmlMeta => "html_meta",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "well_known_file" | "wellknownfile" | "well_known_txt" | "well-known" => {
                Some(Self::WellKnownFile)
            }
            "well_known_json" | "wellknownjson" => Some(Self::WellKnownJson),
            "dns_txt" | "dnstxt" | "dns" => Some(Self::DnsTxt),
            "html_meta" | "htmlmeta" | "meta" => Some(Self::HtmlMeta),
            _ => None,
        }
    }
}

#[derive(Debug, Error)]
pub enum DomainVerifyError {
    #[error("domain or URL cannot be empty")]
    EmptyInput,
    #[error("domain or URL contains forbidden BiDi, whitespace, or control characters")]
    ForbiddenCharacters,
    #[error("unsupported scheme `{scheme}`: only `https://` domains on port 443 are verifiable")]
    UnsupportedScheme { scheme: String },
    #[error("non-standard port `{port}` is forbidden; domain verification requires HTTPS port 443")]
    NonStandardPort { port: u16 },
    #[error("embedded URL credentials are forbidden")]
    CredentialsForbidden,
    #[error("bare IP literal `{host}` cannot be verified; a public DNS domain name is required")]
    IpLiteralForbidden { host: String },
    #[error("host `{host}` is reserved or rejected by the public network policy")]
    ReservedOrNonPublicHost { host: String },
    #[error("invalid domain `{host}`: {reason}")]
    InvalidDomain { host: String, reason: String },
    #[error("domain verification HMAC key unavailable: {0}")]
    KeyUnavailable(String),
    #[error("domain verification probe failed: {0}")]
    ProbeFailed(String),
    #[error("redirect from `{from_host}` to `{target}` rejected by verification redirect policy")]
    RedirectRejected { from_host: String, target: String },
    #[error("unexpected Content-Type `{content_type}` for verification proof")]
    ContentTypeRejected { content_type: String },
    #[error("verification response exceeded maximum size of {max_bytes} bytes")]
    ResponseTooLarge { max_bytes: usize },
    #[error("verification token not found via {method:?}: {detail}")]
    TokenNotFound {
        method: DomainVerificationMethod,
        detail: String,
    },
}

impl From<HttpPolicyError> for DomainVerifyError {
    fn from(err: HttpPolicyError) -> Self {
        match err {
            HttpPolicyError::ResponseTooLarge { max_bytes } => Self::ResponseTooLarge { max_bytes },
            other => Self::ProbeFailed(other.to_string()),
        }
    }
}

/// Fail-closed HMAC-SHA256 signing key for domain verification challenges.
#[derive(Clone)]
pub struct DomainVerificationHmacKey {
    bytes: Zeroizing<Vec<u8>>,
}

impl fmt::Debug for DomainVerificationHmacKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DomainVerificationHmacKey")
            .field("len", &self.bytes.len())
            .field("bytes", &"<redacted>")
            .finish()
    }
}

impl DomainVerificationHmacKey {
    pub fn from_raw_bytes(bytes: Vec<u8>) -> Result<Self, DomainVerifyError> {
        if bytes.len() < 32 {
            return Err(DomainVerifyError::KeyUnavailable(
                "HMAC verification key must be at least 32 bytes".into(),
            ));
        }
        Ok(Self {
            bytes: Zeroizing::new(bytes),
        })
    }

    pub fn parse_env_value(raw: &str) -> Result<Self, DomainVerifyError> {
        let trimmed = raw.trim();
        if trimmed.len() >= 64
            && trimmed.len().is_multiple_of(2)
            && trimmed.bytes().all(|b| b.is_ascii_hexdigit())
        {
            let decoded = hex::decode(trimmed).map_err(|e| {
                DomainVerifyError::KeyUnavailable(format!("invalid hex key: {e}"))
            })?;
            return Self::from_raw_bytes(decoded);
        }
        Self::from_raw_bytes(trimmed.as_bytes().to_vec())
    }

    /// Loads `FABUSHI_VERIFICATION_HMAC_KEY` or reads/creates a persistent `0600` keyfile at `key_path`.
    pub fn load_or_create_at_path(key_path: &Path) -> Result<Self, DomainVerifyError> {
        if let Ok(env_val) = std::env::var(DOMAIN_VERIFY_HMAC_KEY_ENV) {
            if !env_val.trim().is_empty() {
                return Self::parse_env_value(&env_val);
            }
        }
        load_or_create_keyfile_0600(key_path)
    }

    /// Loads `FABUSHI_VERIFICATION_HMAC_KEY` or reads/creates `~/.fabushi/secrets/domain_verify.key`.
    pub fn load_or_create_default() -> Result<Self, DomainVerifyError> {
        if let Ok(env_val) = std::env::var(DOMAIN_VERIFY_HMAC_KEY_ENV) {
            if !env_val.trim().is_empty() {
                return Self::parse_env_value(&env_val);
            }
        }
        let paths = BrandConfigPaths::detect().ok_or_else(|| {
            DomainVerifyError::KeyUnavailable(
                "FABUSHI_VERIFICATION_HMAC_KEY unset and ~/.fabushi config dir unavailable".into(),
            )
        })?;
        let key_path: PathBuf = paths.primary_file_for_write(DOMAIN_VERIFY_KEY_REL_PATH);
        load_or_create_keyfile_0600(&key_path)
    }

    #[cfg(test)]
    pub fn for_tests(seed: [u8; 32]) -> Self {
        Self {
            bytes: Zeroizing::new(seed.to_vec()),
        }
    }

    fn as_bytes(&self) -> &[u8] {
        self.bytes.as_slice()
    }
}

fn load_or_create_keyfile_0600(
    key_path: &Path,
) -> Result<DomainVerificationHmacKey, DomainVerifyError> {
    if let Ok(meta) = fs::symlink_metadata(key_path) {
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(DomainVerifyError::KeyUnavailable(format!(
                "keyfile `{}` must be a regular non-symlink file",
                key_path.display()
            )));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = meta.permissions().mode() & 0o777;
            if (mode & 0o077) != 0 {
                return Err(DomainVerifyError::KeyUnavailable(format!(
                    "refusing broad keyfile `{}` permissions {mode:04o} (expected 0600)",
                    key_path.display()
                )));
            }
        }
        let raw = Zeroizing::new(fs::read_to_string(key_path).map_err(|e| {
            DomainVerifyError::KeyUnavailable(format!("read `{}`: {e}", key_path.display()))
        })?);
        return DomainVerificationHmacKey::parse_env_value(&raw);
    }

    if let Some(parent) = key_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|e| {
            DomainVerifyError::KeyUnavailable(format!("mkdir `{}`: {e}", parent.display()))
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
    }
    let mut random_key = Zeroizing::new([0u8; 32]);
    getrandom::getrandom(random_key.as_mut())
        .map_err(|e| DomainVerifyError::KeyUnavailable(format!("CSPRNG unavailable: {e}")))?;
    let hex_key = Zeroizing::new(hex::encode(random_key.as_slice()));
    write_file_atomic(key_path, hex_key.as_bytes(), true).map_err(|e| {
        DomainVerifyError::KeyUnavailable(format!("write `{}`: {e}", key_path.display()))
    })?;
    DomainVerificationHmacKey::from_raw_bytes(random_key.to_vec())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DomainProofInstructions {
    pub well_known_txt_url: String,
    pub well_known_json_url: String,
    pub dns_txt_host: String,
    pub dns_txt_apex_host: String,
    pub html_meta_tag: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DomainChallengeMaterial {
    pub challenge_id: String,
    pub user_id: i64,
    pub normalized_host: String,
    pub nonce: String,
    pub token: String,
    pub token_sha256_hex: String,
    pub issued_at_ms: i64,
    pub expires_at_ms: i64,
    pub instructions: DomainProofInstructions,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WellKnownJsonMatch {
    #[serde(default)]
    pub authorized_publishers: Vec<i64>,
    #[serde(default)]
    pub app_origins: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DomainVerificationProof {
    pub method: DomainVerificationMethod,
    pub normalized_host: String,
    pub challenge_id: String,
    pub verified_at_ms: i64,
    pub reverify_due_at_ms: i64,
    #[serde(default)]
    pub resolved_ips: Vec<String>,
    pub probe_target: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub authorized_publishers: Vec<i64>,
}

/// Strictly canonicalizes an `https://...` URL or bare domain into a lowercase ASCII Punycode
/// (UTS #46) public DNS hostname suitable for ownership verification.
pub fn canonicalize_verifiable_domain(url_or_host: &str) -> Result<String, DomainVerifyError> {
    let trimmed = url_or_host.trim();
    if trimmed.is_empty() {
        return Err(DomainVerifyError::EmptyInput);
    }
    if trimmed.chars().any(|c| {
        browser_policy::is_bidi_control(c)
            || c.is_control()
            || c.is_whitespace()
            || matches!(c, '\u{200B}'..='\u{200F}' | '\u{FEFF}' | '\u{2060}'..='\u{2064}')
    }) {
        return Err(DomainVerifyError::ForbiddenCharacters);
    }

    let candidate = if let Some((scheme, rest)) = trimmed.split_once("://") {
        let lower_scheme = scheme.to_ascii_lowercase();
        if lower_scheme != "https" {
            return Err(DomainVerifyError::UnsupportedScheme {
                scheme: lower_scheme,
            });
        }
        format!("https://{rest}")
    } else if let Some((prefix, rest)) = trimmed.split_once(':') {
        let looks_like_scheme = !prefix.is_empty()
            && prefix.as_bytes()[0].is_ascii_alphabetic()
            && prefix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'));
        let looks_like_port = rest
            .split(['/', '?', '#'])
            .next()
            .is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
        if looks_like_scheme && !looks_like_port {
            return Err(DomainVerifyError::UnsupportedScheme {
                scheme: prefix.to_ascii_lowercase(),
            });
        }
        format!("https://{trimmed}")
    } else {
        format!("https://{trimmed}")
    };

    if browser_policy::is_http_with_credentials(&candidate) {
        return Err(DomainVerifyError::CredentialsForbidden);
    }
    let parsed = Url::parse(&candidate).map_err(|e| DomainVerifyError::InvalidDomain {
        host: trimmed.to_string(),
        reason: e.to_string(),
    })?;
    if parsed.scheme() != "https" {
        return Err(DomainVerifyError::UnsupportedScheme {
            scheme: parsed.scheme().to_string(),
        });
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(DomainVerifyError::CredentialsForbidden);
    }
    if let Some(port) = parsed.port().filter(|&p| p != 443) {
        return Err(DomainVerifyError::NonStandardPort { port });
    }

    let raw_domain = match parsed.host() {
        Some(Host::Ipv4(ip)) => {
            return Err(DomainVerifyError::IpLiteralForbidden {
                host: ip.to_string(),
            });
        }
        Some(Host::Ipv6(ip)) => {
            return Err(DomainVerifyError::IpLiteralForbidden {
                host: ip.to_string(),
            });
        }
        Some(Host::Domain(dom)) => dom,
        None => {
            return Err(DomainVerifyError::InvalidDomain {
                host: trimmed.to_string(),
                reason: "missing hostname".into(),
            });
        }
    };

    let host = raw_domain.trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty()
        || host.len() > 253
        || !host.is_ascii()
        || host.starts_with('.')
        || host.contains("..")
    {
        return Err(DomainVerifyError::InvalidDomain {
            host: trimmed.to_string(),
            reason: "malformed DNS hostname".into(),
        });
    }
    if host.parse::<Ipv4Addr>().is_ok() {
        return Err(DomainVerifyError::IpLiteralForbidden { host });
    }

    let labels: Vec<&str> = host.split('.').collect();
    if labels.len() < 2 {
        return Err(DomainVerifyError::InvalidDomain {
            host,
            reason: "hostname must contain at least two DNS labels".into(),
        });
    }
    for label in &labels {
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            let reason = format!("invalid DNS label `{label}`");
            return Err(DomainVerifyError::InvalidDomain { host, reason });
        }
    }
    let tld = labels.last().copied().unwrap_or("");
    if tld.bytes().all(|b| b.is_ascii_digit()) {
        return Err(DomainVerifyError::IpLiteralForbidden { host });
    }
    if host == "metadata.goog"
        || host.ends_with(".metadata.goog")
        || matches!(
            tld,
            "localhost"
                | "local"
                | "localdomain"
                | "internal"
                | "arpa"
                | "example"
                | "invalid"
                | "lan"
                | "home"
                | "corp"
                | "intranet"
                | "private"
                | "localnet"
        )
    {
        return Err(DomainVerifyError::ReservedOrNonPublicHost { host });
    }
    if !browser_policy::is_public_http_url(&format!("https://{host}/")) {
        return Err(DomainVerifyError::ReservedOrNonPublicHost { host });
    }
    Ok(host)
}

fn compute_verification_token(
    key: &DomainVerificationHmacKey,
    user_id: i64,
    normalized_host: &str,
    challenge_id: &str,
    nonce: &str,
) -> Result<String, DomainVerifyError> {
    let mut mac = HmacSha256::new_from_slice(key.as_bytes())
        .map_err(|e| DomainVerifyError::KeyUnavailable(format!("HMAC init failed: {e}")))?;
    let payload = format!(
        "{DOMAIN_VERIFY_HMAC_DOMAIN}|{user_id}|{normalized_host}|{challenge_id}|{nonce}"
    );
    mac.update(payload.as_bytes());
    let mac_b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(mac.finalize().into_bytes());
    Ok(format!(
        "{DOMAIN_VERIFY_TOKEN_PREFIX}{challenge_id}.{mac_b64}"
    ))
}

pub fn build_proof_instructions(normalized_host: &str, token: &str) -> DomainProofInstructions {
    DomainProofInstructions {
        well_known_txt_url: format!("https://{normalized_host}{DOMAIN_VERIFY_WELL_KNOWN_TXT_PATH}"),
        well_known_json_url: format!(
            "https://{normalized_host}{DOMAIN_VERIFY_WELL_KNOWN_JSON_PATH}"
        ),
        dns_txt_host: format!("{DOMAIN_VERIFY_DNS_SUBDOMAIN_PREFIX}{normalized_host}"),
        dns_txt_apex_host: normalized_host.to_string(),
        html_meta_tag: format!(
            "<meta name=\"{DOMAIN_VERIFY_HTML_META_NAME}\" content=\"{token}\">"
        ),
    }
}

/// Issues a 72-hour verification challenge cryptographically bound to `(user_id, normalized_host)`.
pub fn issue_domain_challenge(
    key: &DomainVerificationHmacKey,
    user_id: i64,
    normalized_host: &str,
    now_ms: i64,
) -> Result<DomainChallengeMaterial, DomainVerifyError> {
    let host = canonicalize_verifiable_domain(normalized_host)?;
    let (mut cid_bytes, mut nonce_bytes) = ([0u8; 16], [0u8; 16]);
    getrandom::getrandom(&mut cid_bytes)
        .and_then(|()| getrandom::getrandom(&mut nonce_bytes))
        .map_err(|e| DomainVerifyError::KeyUnavailable(format!("CSPRNG failed: {e}")))?;
    let challenge_id = format!("chg_{}", hex::encode(cid_bytes));
    let nonce = hex::encode(nonce_bytes);
    let token = compute_verification_token(key, user_id, &host, &challenge_id, &nonce)?;
    let token_sha256_hex = sha256_hex(token.as_bytes());
    let instructions = build_proof_instructions(&host, &token);
    Ok(DomainChallengeMaterial {
        challenge_id,
        user_id,
        normalized_host: host,
        nonce,
        token,
        token_sha256_hex,
        issued_at_ms: now_ms,
        expires_at_ms: now_ms.saturating_add(DOMAIN_VERIFY_CHALLENGE_TTL_MS),
        instructions,
    })
}

/// Verifies in constant time that `candidate_token` is validly bound to `(user_id, host, challenge_id, nonce)`.
pub fn verify_challenge_token_binding(
    key: &DomainVerificationHmacKey,
    user_id: i64,
    normalized_host: &str,
    challenge_id: &str,
    nonce: &str,
    candidate_token: &str,
) -> bool {
    let Ok(host) = canonicalize_verifiable_domain(normalized_host) else {
        return false;
    };
    let Ok(expected) = compute_verification_token(key, user_id, &host, challenge_id, nonce) else {
        return false;
    };
    ct_eq_str(&expected, candidate_token.trim())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn canonicalize_verifiable_domain_enforces_strict_public_https_443_dns() {
        assert_eq!(
            canonicalize_verifiable_domain("Sarvakosa.COM.").unwrap(),
            "sarvakosa.com"
        );
        assert_eq!(
            canonicalize_verifiable_domain("https://App.Sarvakosa.com:443/path?q=1").unwrap(),
            "app.sarvakosa.com"
        );
        assert_eq!(
            canonicalize_verifiable_domain("https://bücher.example.com/").unwrap(),
            "xn--bcher-kva.example.com"
        );
        for bad in [
            "",
            "http://sarvakosa.com",
            "https://sarvakosa.com:8443/",
            "https://user:pass@sarvakosa.com/",
            "https://1.1.1.1/",
            "https://127.0.0.1/",
            "https://[::1]/",
            "https://[2606:4700:4700::1111]/",
            "localhost",
            "app.localhost",
            "printer.local",
            "svc.internal",
            "foo.arpa",
            "demo.example",
            "bad.invalid",
            "metadata.goog",
            "singlelabel",
            "https://sarvakosa.com/\u{202E}evil",
            "javascript:alert(1)",
        ] {
            assert!(
                canonicalize_verifiable_domain(bad).is_err(),
                "expected `{bad}` rejected"
            );
        }
    }

    #[test]
    fn hmac_challenge_token_binding_is_user_and_host_scoped_and_keyfile_is_0600() {
        let tmp = TempDir::new().unwrap();
        let key_path = tmp.path().join("secrets/domain_verify.key");
        let key1 = load_or_create_keyfile_0600(&key_path).expect("create keyfile");
        let key2 = load_or_create_keyfile_0600(&key_path).expect("reload keyfile");
        assert_eq!(key1.as_bytes(), key2.as_bytes());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&key_path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }

        let chg = issue_domain_challenge(&key1, 42, "https://Sarvakosa.com/home", 1_700_000_000_000)
            .unwrap();
        assert!(chg.challenge_id.starts_with("chg_"));
        assert!(chg.token.starts_with(DOMAIN_VERIFY_TOKEN_PREFIX));
        assert_eq!(
            chg.expires_at_ms,
            1_700_000_000_000 + DOMAIN_VERIFY_CHALLENGE_TTL_MS
        );
        assert_eq!(
            chg.instructions.dns_txt_host,
            "_fabushi-verify.sarvakosa.com"
        );
        assert!(verify_challenge_token_binding(
            &key2,
            42,
            "sarvakosa.com",
            &chg.challenge_id,
            &chg.nonce,
            &chg.token
        ));
        assert!(!verify_challenge_token_binding(
            &key2,
            99,
            "sarvakosa.com",
            &chg.challenge_id,
            &chg.nonce,
            &chg.token
        ));
        assert!(!verify_challenge_token_binding(
            &key2,
            42,
            "other.com",
            &chg.challenge_id,
            &chg.nonce,
            &chg.token
        ));
    }

    #[tokio::test]
    async fn dns_txt_verifier_falls_back_from_subdomain_to_apex() {
        let key = DomainVerificationHmacKey::for_tests([0x33; 32]);
        let chg = issue_domain_challenge(&key, 11, "sarvakosa.com", 5000).unwrap();
        let tok = chg.token.clone();
        let proof = verify_domain_ownership_with_dns_lookup(
            "sarvakosa.com",
            &chg.challenge_id,
            &chg.token,
            DomainVerificationMethod::DnsTxt,
            move |qname| {
                let tok = tok.clone();
                async move {
                    if qname == "_fabushi-verify.sarvakosa.com" {
                        Ok(vec!["\"v=spf1 ~all\"".to_string()])
                    } else if qname == "sarvakosa.com" {
                        Ok(vec![format!("\"{tok}\"")])
                    } else {
                        Ok(Vec::new())
                    }
                }
            },
        )
        .await
        .expect("apex fallback succeeds");
        assert_eq!(proof.method, DomainVerificationMethod::DnsTxt);
        assert_eq!(proof.probe_target, "sarvakosa.com");
        assert_eq!(
            proof.reverify_due_at_ms,
            proof.verified_at_ms + DOMAIN_VERIFY_REVERIFY_INTERVAL_MS
        );
    }
}
