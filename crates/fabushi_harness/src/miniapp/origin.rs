//! Layer-1 FAMAP v1 URL, SSRF, HTTP(S) origin, and offline `fabushi-app://` origin validation.

use thiserror::Error;
use url::Url;

use crate::apps::{FABUSHI_APP_URI_SCHEME, parse_fabushi_app_uri};
use crate::security::policy::SafeHttpPolicy;

/// Errors raised when validating Mini-App manifest URLs or runtime origins.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum MiniAppUrlPolicyError {
    #[error("invalid Mini-App URL or origin `{url}`: {reason}")]
    InvalidUrl { url: String, reason: String },
    #[error("Mini-App URL blocked by SSRF / public HTTP policy: `{url}`")]
    BlockedBySsrfPolicy { url: String },
    #[error("Mini-App origin mismatch: expected `{expected}`, observed `{observed}`")]
    OriginMismatch { expected: String, observed: String },
    #[error("Mini-App origin is empty or opaque: `{raw}`")]
    MissingOrigin { raw: String },
}

/// Canonical return type for Mini-App origin verification (matching [`validate_miniapp_origin`]).
pub type MiniAppOriginVerdict = Result<String, MiniAppUrlPolicyError>;

/// Validates a remote Mini-App manifest fetch URL against SSRF, private-network, loopback,
/// IMDS, obfuscated IPv4, and embedded-credential rules via [`SafeHttpPolicy`] / `browser_policy`.
///
/// Strictly HTTP(S)-only — rejects `fabushi-app://`, `file://`, and private/loopback hosts.
pub fn validate_manifest_fetch_url(url: &str) -> Result<Url, MiniAppUrlPolicyError> {
    let trimmed = url.trim();
    SafeHttpPolicy::validate_url_syntax(trimmed).map_err(|err| match err {
        crate::security::policy::HttpPolicyError::UrlNotPublic { url } => {
            MiniAppUrlPolicyError::BlockedBySsrfPolicy { url }
        }
        other => MiniAppUrlPolicyError::InvalidUrl {
            url: trimmed.to_string(),
            reason: other.to_string(),
        },
    })
}

/// Extracts a canonical HTTP(S) origin (`scheme://host[:non_default_port]`), rejecting opaque
/// origins (`null`, `*`), embedded credentials, and non-HTTP(S) schemes.
pub fn extract_canonical_origin(url_or_origin: &str) -> Result<String, MiniAppUrlPolicyError> {
    let trimmed = url_or_origin.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("null") || trimmed == "*" {
        return Err(MiniAppUrlPolicyError::MissingOrigin {
            raw: trimmed.to_string(),
        });
    }
    let raw_origin = browser_policy::destination_origin(trimmed).ok_or_else(|| {
        MiniAppUrlPolicyError::InvalidUrl {
            url: trimmed.to_string(),
            reason: "expected credential-free http(s) origin or URL".to_string(),
        }
    })?;
    let parsed = Url::parse(&raw_origin).map_err(|e| MiniAppUrlPolicyError::InvalidUrl {
        url: trimmed.to_string(),
        reason: e.to_string(),
    })?;
    let scheme = parsed.scheme();
    let host = parsed
        .host_str()
        .ok_or_else(|| MiniAppUrlPolicyError::MissingOrigin {
            raw: trimmed.to_string(),
        })?;
    match (scheme, parsed.port()) {
        ("https", Some(443)) | ("http", Some(80)) | (_, None) => Ok(format!("{scheme}://{host}")),
        (_, Some(port)) => Ok(format!("{scheme}://{host}:{port}")),
    }
}

/// Extracts a canonical offline `.fapp` origin (`fabushi-app://<app_id>`) validated via
/// [`parse_fabushi_app_uri`], returning `None` for non-`.fapp` or invalid URIs.
pub fn extract_canonical_fapp_origin(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.len() <= FABUSHI_APP_URI_SCHEME.len() + 3
        || trimmed.chars().any(char::is_control)
    {
        return None;
    }
    let prefix = format!("{FABUSHI_APP_URI_SCHEME}://");
    if !trimmed
        .get(..prefix.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(&prefix))
    {
        return None;
    }
    let normalized = format!("{prefix}{}", &trimmed[prefix.len()..]);
    let (app_id, _rel) = parse_fabushi_app_uri(&normalized).ok()?;
    Some(format!("{prefix}{app_id}"))
}

/// Extracts either a canonical HTTP(S) origin OR a canonical offline `fabushi-app://<app_id>` origin.
pub fn extract_canonical_miniapp_origin(raw: &str) -> Option<String> {
    extract_canonical_origin(raw)
        .ok()
        .or_else(|| extract_canonical_fapp_origin(raw))
}

/// Verifies that an observed runtime Mini-App HTTP(S) origin strictly equals the canonical
/// origin of the Mini App's registered `web_url`.
pub fn validate_miniapp_origin(
    expected_web_url: &str,
    observed_origin: &str,
) -> MiniAppOriginVerdict {
    let expected = extract_canonical_origin(expected_web_url)?;
    let observed = extract_canonical_origin(observed_origin)?;
    if expected != observed {
        return Err(MiniAppUrlPolicyError::OriginMismatch { expected, observed });
    }
    Ok(observed)
}

/// Verifies an observed runtime Mini-App origin against either its registered `web_url`
/// (HTTP(S) or `fabushi-app://`) or its host-authoritative paired `expected_fapp_app_id`.
///
/// Accepts `fabushi-app://<expected_fapp_app_id>` for both offline-only and dual-mode apps,
/// while rejecting mismatched app IDs, opaque `"null"`/`"*"` origins, and credentialed URLs.
pub fn validate_miniapp_origin_with_fapp(
    registered_web_url: Option<&str>,
    expected_fapp_app_id: Option<&str>,
    observed_origin: Option<&str>,
) -> MiniAppOriginVerdict {
    let raw_obs = observed_origin.map(str::trim).unwrap_or("");
    if raw_obs.is_empty() || raw_obs.eq_ignore_ascii_case("null") || raw_obs == "*" {
        return Err(MiniAppUrlPolicyError::MissingOrigin {
            raw: raw_obs.to_string(),
        });
    }
    let observed = extract_canonical_miniapp_origin(raw_obs).ok_or_else(|| {
        MiniAppUrlPolicyError::InvalidUrl {
            url: raw_obs.to_string(),
            reason: "expected credential-free http(s) or fabushi-app:// origin".to_string(),
        }
    })?;

    let clean_web = registered_web_url.map(str::trim).filter(|s| !s.is_empty());
    let expected_web = clean_web.and_then(extract_canonical_miniapp_origin);

    let expected_fapp = expected_fapp_app_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|id| {
            if id.contains("://") {
                extract_canonical_fapp_origin(id)
            } else {
                extract_canonical_fapp_origin(&format!("{FABUSHI_APP_URI_SCHEME}://{id}"))
            }
        });

    if expected_web.is_none() && expected_fapp.is_none() {
        if let Some(bad_web) = clean_web {
            return Err(MiniAppUrlPolicyError::InvalidUrl {
                url: bad_web.to_string(),
                reason: "registered web_url is neither a valid http(s) nor fabushi-app:// URI"
                    .to_string(),
            });
        }
        return Err(MiniAppUrlPolicyError::MissingOrigin { raw: String::new() });
    }

    if expected_web.as_deref() == Some(observed.as_str())
        || expected_fapp.as_deref() == Some(observed.as_str())
    {
        return Ok(observed);
    }

    let expected = if observed.starts_with(&format!("{FABUSHI_APP_URI_SCHEME}://")) {
        expected_fapp
            .or(expected_web)
            .unwrap_or_else(|| "none".to_string())
    } else {
        expected_web
            .or(expected_fapp)
            .unwrap_or_else(|| "none".to_string())
    };
    Err(MiniAppUrlPolicyError::OriginMismatch { expected, observed })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_ssrf_http_and_fapp_origins_strictly() {
        for bad in [
            "http://127.0.0.1:8080/.well-known/fabushi-miniapp.json",
            "http://169.254.169.254/latest/meta-data/",
            "http://10.0.0.5/manifest.json",
            "http://0x7f000001/manifest.json",
            "https://user:pass@example.com/manifest.json",
            "file:///etc/passwd",
            "fabushi-app://com.fabushi.global-dharma/manifest.json",
        ] {
            assert!(validate_manifest_fetch_url(bad).is_err(), "must reject {bad}");
        }
        assert!(
            validate_manifest_fetch_url("https://app.example.com/.well-known/fabushi-miniapp.json")
                .is_ok()
        );

        assert_eq!(
            extract_canonical_fapp_origin("fabushi-app://com.fabushi.global-dharma/ui/web/index.html"),
            Some("fabushi-app://com.fabushi.global-dharma".to_string())
        );
        assert_eq!(
            extract_canonical_fapp_origin("fabushi-app://com.fabushi.global-dharma"),
            Some("fabushi-app://com.fabushi.global-dharma".to_string())
        );
        assert_eq!(extract_canonical_fapp_origin("https://example.com"), None);
        assert_eq!(extract_canonical_fapp_origin("fabushi-app://INVALID"), None);

        // Online HTTP(S) origin verification.
        assert_eq!(
            validate_miniapp_origin("https://app.example.com:443/home", "https://app.example.com")
                .expect("default port normalized"),
            "https://app.example.com"
        );
        assert!(validate_miniapp_origin("https://app.example.com", "https://evil.example.com").is_err());
        assert!(validate_miniapp_origin("https://app.example.com", "null").is_err());
        assert!(validate_miniapp_origin("https://app.example.com", "*").is_err());

        // Dual-mode online + offline .fapp origin verification.
        assert_eq!(
            validate_miniapp_origin_with_fapp(
                Some("https://dharma.fabushi.app/"),
                Some("com.fabushi.global-dharma"),
                Some("fabushi-app://com.fabushi.global-dharma"),
            )
            .expect("dual-mode fapp verified"),
            "fabushi-app://com.fabushi.global-dharma"
        );
        // Offline-only .fapp verification.
        assert_eq!(
            validate_miniapp_origin_with_fapp(
                Some("fabushi-app://com.thirdparty.notes/ui/web/index.html"),
                Some("com.thirdparty.notes"),
                Some("fabushi-app://com.thirdparty.notes"),
            )
            .expect("offline-only fapp verified"),
            "fabushi-app://com.thirdparty.notes"
        );
        // Spoofed app_id and opaque origins rejected.
        assert!(matches!(
            validate_miniapp_origin_with_fapp(
                Some("https://dharma.fabushi.app/"),
                Some("com.fabushi.global-dharma"),
                Some("fabushi-app://com.evil.spoof"),
            ),
            Err(MiniAppUrlPolicyError::OriginMismatch { .. })
        ));
        assert!(matches!(
            validate_miniapp_origin_with_fapp(
                None,
                Some("com.fabushi.global-dharma"),
                Some("null"),
            ),
            Err(MiniAppUrlPolicyError::MissingOrigin { .. })
        ));
    }
}
