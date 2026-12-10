//! Fail-closed guest authentication, constant-time Bearer token verification,
//! token rotation epochs, and non-loopback bind guards for `fabushi-guestd`.

use axum::http::HeaderMap;
use hmac::{Hmac, Mac};
use parking_lot::RwLock;
use sha2::Sha256;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

type HmacSha256 = Hmac<Sha256>;

/// Default loopback listen address for `fabushi-guestd` inside local VMs & containers.
pub const DEFAULT_GUEST_LISTEN_ADDR: &str = "127.0.0.1:3211";

/// Environment variable providing the guest daemon Bearer token.
pub const GUESTD_TOKEN_ENV: &str = "FABUSHI_GUESTD_TOKEN";

/// Environment variable overriding the guest daemon listen address.
pub const GUESTD_LISTEN_ENV: &str = "FABUSHI_GUESTD_LISTEN";

/// Environment variable enabling guest daemon HTTP/WS mode.
pub const GUESTD_MODE_ENV: &str = "FABUSHI_GUEST_MODE";

/// Environment variable overriding the guest workspace/teleport confinement root.
pub const GUESTD_WORKSPACE_ENV: &str = "FABUSHI_GUESTD_WORKSPACE_DIR";

/// Constant-time comparison of arbitrary-length secrets using an ephemeral random HMAC key
/// so neither content nor byte length leaks via timing side-channels.
pub fn constant_time_eq_secret(lhs: &[u8], rhs: &[u8]) -> bool {
    let mut ephemeral_key = [0u8; 32];
    if getrandom::getrandom(&mut ephemeral_key).is_err() {
        // Fallback: constant-time compare SHA-256 digests + exact length match.
        use sha2::Digest;
        let d1 = Sha256::digest(lhs);
        let d2 = Sha256::digest(rhs);
        let eq_digest = bool::from(d1.as_slice().ct_eq(d2.as_slice()));
        let eq_len = lhs.len() == rhs.len();
        return eq_digest && eq_len;
    }
    let mut mac_lhs = HmacSha256::new_from_slice(&ephemeral_key)
        .expect("HMAC-SHA256 accepts any 32-byte key");
    mac_lhs.update(lhs);
    let tag_lhs = mac_lhs.finalize().into_bytes();

    let mut mac_rhs = HmacSha256::new_from_slice(&ephemeral_key)
        .expect("HMAC-SHA256 accepts any 32-byte key");
    mac_rhs.update(rhs);
    let tag_rhs = mac_rhs.finalize().into_bytes();

    bool::from(tag_lhs.as_slice().ct_eq(tag_rhs.as_slice()))
}

/// Generates `byte_len` cryptographically secure random bytes using OS CSPRNG.
pub fn random_bytes(byte_len: usize) -> Result<Vec<u8>, String> {
    let mut buf = vec![0u8; byte_len];
    getrandom::getrandom(&mut buf).map_err(|err| format!("OS CSPRNG failure: {err}"))?;
    Ok(buf)
}

/// Validates fail-closed listen configuration:
/// - Any non-loopback bind (`!addr.ip().is_loopback()`) MUST have a non-empty Bearer token.
/// - Loopback binds (`127.0.0.1` / `::1`) may run with or without a token (when a token is
///   configured, Bearer authentication is still strictly enforced on every protected endpoint).
pub fn validate_guest_listen_config(
    listen_addr: SocketAddr,
    token: Option<&str>,
) -> Result<Option<String>, String> {
    let normalized = token
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    if let Some(ref raw) = normalized {
        if raw.chars().any(char::is_control) {
            return Err("guest auth token must not contain control characters".to_string());
        }
    }

    if !listen_addr.ip().is_loopback() && normalized.is_none() {
        return Err(format!(
            "refusing to bind fabushi-guestd on non-loopback address '{listen_addr}' without a Bearer token (set {GUESTD_TOKEN_ENV} or pass --token)"
        ));
    }

    Ok(normalized)
}

/// Extracts a raw token from `Authorization: Bearer <token>` (case-insensitive scheme).
pub fn extract_bearer_token(headers: &HeaderMap) -> Option<&str> {
    let raw = headers.get(axum::http::header::AUTHORIZATION)?.to_str().ok()?;
    let trimmed = raw.trim();
    let (scheme, token) = trimmed.split_once(char::is_whitespace)?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let token = token.trim();
    (!token.is_empty()).then_some(token)
}

/// Shared guest authentication state supporting constant-time Bearer checks and token rotation.
pub struct GuestAuthState {
    listen_addr: SocketAddr,
    token: RwLock<Option<Zeroizing<String>>>,
    token_generation: AtomicU64,
}

impl GuestAuthState {
    /// Creates a validated `GuestAuthState`, failing closed if `listen_addr` is non-loopback
    /// without a Bearer token.
    pub fn new(listen_addr: SocketAddr, token: Option<&str>) -> Result<Self, String> {
        let normalized = validate_guest_listen_config(listen_addr, token)?;
        Ok(Self {
            listen_addr,
            token: RwLock::new(normalized.map(Zeroizing::new)),
            token_generation: AtomicU64::new(1),
        })
    }

    pub fn listen_addr(&self) -> SocketAddr {
        self.listen_addr
    }

    pub fn is_token_required(&self) -> bool {
        !self.listen_addr.ip().is_loopback() || self.token.read().is_some()
    }

    pub fn token_generation(&self) -> u64 {
        self.token_generation.load(Ordering::SeqCst)
    }

    /// Verifies an incoming HTTP request's `Authorization: Bearer <token>` header in constant time.
    /// Returns `Ok(())` when authorized, or `Err(reason)` (HTTP 401) when rejected.
    pub fn verify_http_request(&self, headers: &HeaderMap) -> Result<(), &'static str> {
        let guard = self.token.read();
        let Some(expected) = guard.as_ref() else {
            if self.listen_addr.ip().is_loopback() {
                return Ok(());
            }
            return Err("non-loopback bind requires configured Bearer token");
        };

        let Some(provided) = extract_bearer_token(headers) else {
            return Err("missing or malformed Authorization Bearer token");
        };

        if constant_time_eq_secret(provided.as_bytes(), expected.as_bytes()) {
            Ok(())
        } else {
            Err("invalid Bearer token")
        }
    }

    /// Rotates the active Bearer token and increments the monotonic `token_generation`.
    /// Callers MUST follow up by revoking all media tickets bound to earlier generations.
    pub fn rotate_token(&self, new_token: &str) -> Result<u64, String> {
        let trimmed = new_token.trim();
        if trimmed.is_empty() {
            return Err("rotated guest token must not be empty".to_string());
        }
        if trimmed.chars().any(char::is_control) {
            return Err("rotated guest token must not contain control characters".to_string());
        }
        let mut guard = self.token.write();
        *guard = Some(Zeroizing::new(trimmed.to_string()));
        let next_gen = self.token_generation.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(next_gen)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{HeaderValue, header};

    #[test]
    fn non_loopback_bind_without_token_fails_closed() {
        let addr: SocketAddr = "0.0.0.0:3211".parse().unwrap();
        let err = GuestAuthState::new(addr, None).err().expect("must fail closed");
        assert!(err.contains("non-loopback"));

        let err_blank = GuestAuthState::new(addr, Some("   "))
            .err()
            .expect("blank token must fail closed");
        assert!(err_blank.contains("non-loopback"));

        let ok = GuestAuthState::new(addr, Some("super-secret-tailnet-token"))
            .expect("non-loopback with token succeeds");
        assert!(ok.is_token_required());
    }

    #[test]
    fn loopback_bind_enforces_token_when_configured_and_allows_without_when_unset() {
        let addr: SocketAddr = "127.0.0.1:3211".parse().unwrap();
        let open_loopback = GuestAuthState::new(addr, None).expect("loopback without token");
        assert!(!open_loopback.is_token_required());
        assert!(open_loopback.verify_http_request(&HeaderMap::new()).is_ok());

        let authed = GuestAuthState::new(addr, Some("sandbox-tok-1234567890"))
            .expect("loopback with token");
        assert!(authed.is_token_required());
        assert!(authed.verify_http_request(&HeaderMap::new()).is_err());

        let mut bad_headers = HeaderMap::new();
        bad_headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer wrong-token"),
        );
        assert!(authed.verify_http_request(&bad_headers).is_err());

        let mut ok_headers = HeaderMap::new();
        ok_headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer sandbox-tok-1234567890"),
        );
        assert!(authed.verify_http_request(&ok_headers).is_ok());
    }

    #[test]
    fn token_rotation_bumps_generation_and_invalidates_old_token() {
        let addr: SocketAddr = "127.0.0.1:3211".parse().unwrap();
        let auth = GuestAuthState::new(addr, Some("tok-v1")).expect("auth");
        assert_eq!(auth.token_generation(), 1);

        let next_gen = auth.rotate_token("tok-v2").expect("rotate");
        assert_eq!(next_gen, 2);
        assert_eq!(auth.token_generation(), 2);

        let mut old_headers = HeaderMap::new();
        old_headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer tok-v1"),
        );
        assert!(auth.verify_http_request(&old_headers).is_err());

        let mut new_headers = HeaderMap::new();
        new_headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer tok-v2"),
        );
        assert!(auth.verify_http_request(&new_headers).is_ok());
    }

    #[test]
    fn constant_time_eq_secret_handles_matching_and_different_lengths() {
        assert!(constant_time_eq_secret(b"abc123", b"abc123"));
        assert!(!constant_time_eq_secret(b"abc123", b"abc124"));
        assert!(!constant_time_eq_secret(b"abc123", b"abc1234"));
        assert!(!constant_time_eq_secret(b"", b"a"));
        assert!(constant_time_eq_secret(b"", b""));
    }
}
