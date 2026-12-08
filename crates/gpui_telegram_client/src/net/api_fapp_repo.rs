#![forbid(unsafe_code)]

//! Typed HTTP client methods for Fabushi MiniApp Cloud Repositories, Revisions, Diffs,
//! SemVer Auto-Bump, Release Channels, GitHub Sync, Community Remix/Fork, and
//! E2EE Developer Ed25519 Signing Key Sync via `UserVault` (`/api/v1/fabushi/apps/*`).

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use ed25519_dalek::SigningKey;
use gpui_telegram_proto::miniapp_package_contracts::FABUSHI_FAPP_MIME_TYPE;
use gpui_telegram_proto::miniapp_repo_contracts::{
    DEVELOPER_KEY_VAULT_SCHEMA_V1, DeveloperKeyVaultPayloadDto, MiniAppBumpVersionRequest,
    MiniAppBumpVersionResponse, MiniAppChannelUpdateRequest, MiniAppChannelUpdateResponse,
    MiniAppCommitRequest, MiniAppCommitResponse, MiniAppDiffResponse, MiniAppForkRequest,
    MiniAppForkResponse, MiniAppGitHubLinkRequest, MiniAppRepoInfoDto,
    MiniAppRepoPreflightResponse, MiniAppRevertRequest, MiniAppRevisionsResponse,
    MiniAppTreeResponse, USER_VAULT_CATEGORY_DEVELOPER_KEYS,
    USER_VAULT_ITEM_DEVELOPER_SIGNING_KEY_V1,
};
use gpui_telegram_proto::user_vault::{
    UpsertUserVaultItemRequest, UpsertUserVaultItemResponse, UserVaultItemDto,
};
use hkdf::Hkdf;
use reqwest::{Method, header};
use serde::Serialize;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::net::api_fapp_apps::{
    MAX_FAPP_PACKAGE_BYTES, digest_to_hex_lower, eq_hex_constant_time,
    parse_expected_package_sha256, validate_fapp_app_id,
};
use crate::net::http_client::{HttpClient, HttpClientError};
use crate::net::http_helpers::{extract_api_error, percent_encode_rfc3986};

/// HKDF salt matching `bot-browser`'s `UserVault` item encryption format 1:1.
const USER_VAULT_ITEM_HKDF_SALT: &[u8] = b"gpui-user-vault-item-hkdf-v1";

/// Maximum optimistic-retry attempts when aligning `UserVault` AAD revision with server DB revision.
const MAX_VAULT_SEAL_ATTEMPTS: usize = 4;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RepoPreflightBody<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    rev_id: Option<&'a str>,
}

fn validate_optional_ref(field: &str, raw: Option<&str>) -> Result<Option<String>, HttpClientError> {
    let Some(val) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if val.len() > 128
        || val.contains("..")
        || val.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '/' | '\\'))
    {
        return Err(HttpClientError::Api {
            status: 400,
            message: format!("Invalid MiniApp {field} '{val}'"),
        });
    }
    Ok(Some(val.to_string()))
}

fn validate_required_non_empty<'a>(field: &str, raw: &'a str) -> Result<&'a str, HttpClientError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(HttpClientError::Api {
            status: 400,
            message: format!("MiniApp {field} cannot be empty"),
        });
    }
    Ok(trimmed)
}

fn decode_hex_32(raw: &str, label: &str) -> Result<Zeroizing<[u8; 32]>, HttpClientError> {
    let trimmed = raw.trim();
    if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(HttpClientError::Api {
            status: 400,
            message: format!("Invalid {label}: expected 64 hex characters"),
        });
    }
    let mut out = Zeroizing::new([0u8; 32]);
    let bytes = trimmed.as_bytes();
    for i in 0..32 {
        let hi = hex_nibble(bytes[i * 2])?;
        let lo = hex_nibble(bytes[i * 2 + 1])?;
        out[i] = (hi << 4) | lo;
    }
    Ok(out)
}

fn hex_nibble(b: u8) -> Result<u8, HttpClientError> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(HttpClientError::Api {
            status: 400,
            message: "Invalid hex digit in developer key material".to_string(),
        }),
    }
}

fn derive_user_vault_item_subkey(
    vault_root_key: &[u8; 32],
    user_id: u64,
    category: &str,
    item_key: &str,
) -> Result<Zeroizing<[u8; 32]>, HttpClientError> {
    let hk = Hkdf::<Sha256>::new(Some(USER_VAULT_ITEM_HKDF_SALT), vault_root_key);
    let info = format!("gpui-user-vault:subkey:v1|{user_id}|{category}|{item_key}");
    let mut subkey = Zeroizing::new([0u8; 32]);
    hk.expand(info.as_bytes(), &mut *subkey).map_err(|e| HttpClientError::Api {
        status: 500,
        message: format!("UserVault HKDF item subkey derivation failed: {e}"),
    })?;
    Ok(subkey)
}

fn build_user_vault_item_aad(
    user_id: u64,
    category: &str,
    item_key: &str,
    revision: i64,
) -> String {
    format!("gpui-user-vault:item:v1|{user_id}|{category}|{item_key}|{revision}")
}

fn validate_developer_key_payload(
    payload: &DeveloperKeyVaultPayloadDto,
) -> Result<(), HttpClientError> {
    if payload.schema_version != DEVELOPER_KEY_VAULT_SCHEMA_V1 {
        return Err(HttpClientError::Api {
            status: 400,
            message: format!(
                "Unsupported DeveloperKeyVaultPayloadDto schemaVersion {} (expected {DEVELOPER_KEY_VAULT_SCHEMA_V1})",
                payload.schema_version
            ),
        });
    }
    let secret_bytes = decode_hex_32(&payload.signing_key_hex, "signingKeyHex")?;
    let signing_key = SigningKey::from_bytes(&secret_bytes);
    let expected_pub = digest_to_hex_lower(&signing_key.verifying_key().to_bytes());
    if !eq_hex_constant_time(&payload.public_key_hex, &expected_pub) {
        return Err(HttpClientError::Api {
            status: 400,
            message: "Developer key vault payload publicKeyHex does not match Ed25519 signingKeyHex"
                .to_string(),
        });
    }
    let expected_key_id = format!("dev-ed25519-{}", &expected_pub[..16]);
    if payload.key_id.trim() != expected_key_id {
        return Err(HttpClientError::Api {
            status: 400,
            message: format!(
                "Developer key vault payload keyId '{}' does not match derived keyId '{expected_key_id}'",
                payload.key_id
            ),
        });
    }
    Ok(())
}

/// Seals a [`DeveloperKeyVaultPayloadDto`] client-side using the canonical `UserVault`
/// HKDF-SHA256 + ChaCha20-Poly1305 AEAD scheme so the server NEVER observes plaintext key bytes.
pub fn seal_developer_key_vault_payload(
    vault_root_key: &[u8; 32],
    user_id: u64,
    revision: i64,
    expected_revision: Option<i64>,
    payload: &DeveloperKeyVaultPayloadDto,
) -> Result<UpsertUserVaultItemRequest, HttpClientError> {
    validate_developer_key_payload(payload)?;
    let plaintext = Zeroizing::new(serde_json::to_vec(payload)?);
    let subkey = derive_user_vault_item_subkey(
        vault_root_key,
        user_id,
        USER_VAULT_CATEGORY_DEVELOPER_KEYS,
        USER_VAULT_ITEM_DEVELOPER_SIGNING_KEY_V1,
    )?;
    let aad = build_user_vault_item_aad(
        user_id,
        USER_VAULT_CATEGORY_DEVELOPER_KEYS,
        USER_VAULT_ITEM_DEVELOPER_SIGNING_KEY_V1,
        revision,
    );

    let mut nonce_bytes = [0u8; 12];
    getrandom::getrandom(&mut nonce_bytes).map_err(|e| HttpClientError::Api {
        status: 500,
        message: format!("OS CSPRNG failed while generating UserVault nonce: {e}"),
    })?;

    let cipher = ChaCha20Poly1305::new(Key::from_slice(&*subkey));
    let ciphertext = cipher
        .encrypt(
            Nonce::from_slice(&nonce_bytes),
            Payload {
                msg: &plaintext,
                aad: aad.as_bytes(),
            },
        )
        .map_err(|e| HttpClientError::Api {
            status: 500,
            message: format!("UserVault AEAD encryption failed for developer signing key: {e}"),
        })?;

    Ok(UpsertUserVaultItemRequest {
        expected_revision,
        nonce_b64: BASE64_STANDARD.encode(nonce_bytes),
        ciphertext_b64: BASE64_STANDARD.encode(ciphertext),
        deleted: false,
    })
}

/// Decrypts and cryptographically verifies a [`UserVaultItemDto`] containing a
/// [`DeveloperKeyVaultPayloadDto`] using the canonical `UserVault` AEAD scheme.
pub fn open_developer_key_vault_payload(
    vault_root_key: &[u8; 32],
    user_id: u64,
    item: &UserVaultItemDto,
) -> Result<DeveloperKeyVaultPayloadDto, HttpClientError> {
    if item.category.trim() != USER_VAULT_CATEGORY_DEVELOPER_KEYS
        || item.item_key.trim() != USER_VAULT_ITEM_DEVELOPER_SIGNING_KEY_V1
    {
        return Err(HttpClientError::Api {
            status: 400,
            message: format!(
                "Unexpected UserVault item '{}/{}' (expected '{USER_VAULT_CATEGORY_DEVELOPER_KEYS}/{USER_VAULT_ITEM_DEVELOPER_SIGNING_KEY_V1}')",
                item.category, item.item_key
            ),
        });
    }
    if item.deleted {
        return Err(HttpClientError::Api {
            status: 404,
            message: "Developer signing key vault item is marked deleted".to_string(),
        });
    }
    let nonce_bytes = BASE64_STANDARD
        .decode(item.nonce_b64.trim())
        .map_err(|e| HttpClientError::Api {
            status: 400,
            message: format!("Malformed UserVault nonce_b64: {e}"),
        })?;
    if nonce_bytes.len() != 12 {
        return Err(HttpClientError::Api {
            status: 400,
            message: format!(
                "Invalid UserVault nonce length: {} bytes (expected 12)",
                nonce_bytes.len()
            ),
        });
    }
    let ciphertext = BASE64_STANDARD
        .decode(item.ciphertext_b64.trim())
        .map_err(|e| HttpClientError::Api {
            status: 400,
            message: format!("Malformed UserVault ciphertext_b64: {e}"),
        })?;

    let subkey = derive_user_vault_item_subkey(
        vault_root_key,
        user_id,
        USER_VAULT_CATEGORY_DEVELOPER_KEYS,
        USER_VAULT_ITEM_DEVELOPER_SIGNING_KEY_V1,
    )?;
    let aad = build_user_vault_item_aad(
        user_id,
        USER_VAULT_CATEGORY_DEVELOPER_KEYS,
        USER_VAULT_ITEM_DEVELOPER_SIGNING_KEY_V1,
        item.revision,
    );
    let cipher = ChaCha20Poly1305::new(Key::from_slice(&*subkey));
    let plaintext = Zeroizing::new(
        cipher
            .decrypt(
                Nonce::from_slice(&nonce_bytes),
                Payload {
                    msg: &ciphertext,
                    aad: aad.as_bytes(),
                },
            )
            .map_err(|_| HttpClientError::Api {
                status: 400,
                message: "UserVault AEAD authentication failed for developer signing key (wrong vault root key, user_id, revision, or tampered ciphertext)".to_string(),
            })?,
    );

    let payload: DeveloperKeyVaultPayloadDto = serde_json::from_slice(&plaintext)?;
    validate_developer_key_payload(&payload)?;
    Ok(payload)
}

impl HttpClient {
    /// Fetches cloud repository metadata via `GET /api/v1/fabushi/apps/{app_id}/repo`.
    pub async fn get_fapp_repo(
        &self,
        token: Option<&str>,
        app_id: &str,
    ) -> Result<MiniAppRepoInfoDto, HttpClientError> {
        let app_id = validate_fapp_app_id(app_id)?;
        let path = format!("/api/v1/fabushi/apps/{}/repo", percent_encode_rfc3986(app_id));
        self.request_json(Method::GET, &path, token, None::<&()>).await
    }

    /// Lists cloud repository revision history via `GET /api/v1/fabushi/apps/{app_id}/repo/revisions`.
    pub async fn list_fapp_repo_revisions(
        &self,
        token: Option<&str>,
        app_id: &str,
    ) -> Result<MiniAppRevisionsResponse, HttpClientError> {
        let app_id = validate_fapp_app_id(app_id)?;
        let path = format!(
            "/api/v1/fabushi/apps/{}/repo/revisions",
            percent_encode_rfc3986(app_id)
        );
        self.request_json(Method::GET, &path, token, None::<&()>).await
    }

    /// Fetches the file tree and file contents at `rev_id` (or `HEAD`) via
    /// `GET /api/v1/fabushi/apps/{app_id}/repo/tree`.
    pub async fn get_fapp_repo_tree(
        &self,
        token: Option<&str>,
        app_id: &str,
        rev_id: Option<&str>,
    ) -> Result<MiniAppTreeResponse, HttpClientError> {
        let app_id = validate_fapp_app_id(app_id)?;
        let rev = validate_optional_ref("rev_id", rev_id)?;
        let path = match rev {
            Some(r) => format!(
                "/api/v1/fabushi/apps/{}/repo/tree?rev_id={}",
                percent_encode_rfc3986(app_id),
                percent_encode_rfc3986(&r)
            ),
            None => format!(
                "/api/v1/fabushi/apps/{}/repo/tree",
                percent_encode_rfc3986(app_id)
            ),
        };
        self.request_json(Method::GET, &path, token, None::<&()>).await
    }

    /// Computes file diffs, permission diff, and suggested release notes between revisions via
    /// `GET /api/v1/fabushi/apps/{app_id}/repo/diff`.
    pub async fn get_fapp_repo_diff(
        &self,
        token: Option<&str>,
        app_id: &str,
        from_rev_id: Option<&str>,
        to_rev_id: Option<&str>,
    ) -> Result<MiniAppDiffResponse, HttpClientError> {
        let app_id = validate_fapp_app_id(app_id)?;
        let from = validate_optional_ref("from", from_rev_id)?;
        let to = validate_optional_ref("to", to_rev_id)?;
        let mut params = Vec::new();
        if let Some(f) = from {
            params.push(format!("from={}", percent_encode_rfc3986(&f)));
        }
        if let Some(t) = to {
            params.push(format!("to={}", percent_encode_rfc3986(&t)));
        }
        let path = if params.is_empty() {
            format!(
                "/api/v1/fabushi/apps/{}/repo/diff",
                percent_encode_rfc3986(app_id)
            )
        } else {
            format!(
                "/api/v1/fabushi/apps/{}/repo/diff?{}",
                percent_encode_rfc3986(app_id),
                params.join("&")
            )
        };
        self.request_json(Method::GET, &path, token, None::<&()>).await
    }

    /// Commits file upserts/deletes to a cloud MiniApp repository via
    /// `POST /api/v1/fabushi/apps/{app_id}/repo/commits` (with optimistic `expectedParentRevId`).
    pub async fn commit_fapp_repo(
        &self,
        token: &str,
        app_id: &str,
        req: &MiniAppCommitRequest,
    ) -> Result<MiniAppCommitResponse, HttpClientError> {
        let app_id = validate_fapp_app_id(app_id)?;
        validate_required_non_empty("commit message", &req.message)?;
        let path = format!(
            "/api/v1/fabushi/apps/{}/repo/commits",
            percent_encode_rfc3986(app_id)
        );
        self.request_json(Method::POST, &path, Some(token), Some(req))
            .await
    }

    /// Non-destructively reverts a cloud MiniApp repository to `req.target_rev_id` via
    /// `POST /api/v1/fabushi/apps/{app_id}/repo/revert`.
    pub async fn revert_fapp_repo(
        &self,
        token: &str,
        app_id: &str,
        req: &MiniAppRevertRequest,
    ) -> Result<MiniAppCommitResponse, HttpClientError> {
        let app_id = validate_fapp_app_id(app_id)?;
        validate_required_non_empty("target_rev_id", &req.target_rev_id)?;
        let path = format!(
            "/api/v1/fabushi/apps/{}/repo/revert",
            percent_encode_rfc3986(app_id)
        );
        self.request_json(Method::POST, &path, Some(token), Some(req))
            .await
    }

    /// Bumps the SemVer version & release notes in a cloud MiniApp repository via
    /// `POST /api/v1/fabushi/apps/{app_id}/repo/bump-version`.
    pub async fn bump_fapp_repo_version(
        &self,
        token: &str,
        app_id: &str,
        req: &MiniAppBumpVersionRequest,
    ) -> Result<MiniAppBumpVersionResponse, HttpClientError> {
        let app_id = validate_fapp_app_id(app_id)?;
        let path = format!(
            "/api/v1/fabushi/apps/{}/repo/bump-version",
            percent_encode_rfc3986(app_id)
        );
        self.request_json(Method::POST, &path, Some(token), Some(req))
            .await
    }

    /// Runs server-side Stage-1 deterministic preflight & upgrade diff against a cloud revision via
    /// `POST /api/v1/fabushi/apps/{app_id}/repo/preflight`.
    pub async fn preflight_fapp_repo(
        &self,
        token: &str,
        app_id: &str,
        rev_id: Option<&str>,
    ) -> Result<MiniAppRepoPreflightResponse, HttpClientError> {
        let app_id = validate_fapp_app_id(app_id)?;
        let rev = validate_optional_ref("rev_id", rev_id)?;
        let path = match rev.as_deref() {
            Some(r) => format!(
                "/api/v1/fabushi/apps/{}/repo/preflight?rev_id={}",
                percent_encode_rfc3986(app_id),
                percent_encode_rfc3986(r)
            ),
            None => format!(
                "/api/v1/fabushi/apps/{}/repo/preflight",
                percent_encode_rfc3986(app_id)
            ),
        };
        let body = RepoPreflightBody {
            rev_id: rev.as_deref(),
        };
        self.request_json(Method::POST, &path, Some(token), Some(&body))
            .await
    }

    /// Downloads an on-the-fly deterministic `localDev` `.fapp` preview archive via
    /// `GET /api/v1/fabushi/apps/{app_id}/repo/preview.fapp`, enforcing the 64 MiB hard cap and
    /// constant-time `X-Fabushi-Package-Sha256` verification when present.
    pub async fn download_fapp_repo_preview(
        &self,
        token: &str,
        app_id: &str,
        rev_id: Option<&str>,
    ) -> Result<Vec<u8>, HttpClientError> {
        self.download_fapp_repo_preview_with_limit(token, app_id, rev_id, MAX_FAPP_PACKAGE_BYTES)
            .await
    }

    async fn download_fapp_repo_preview_with_limit(
        &self,
        token: &str,
        app_id: &str,
        rev_id: Option<&str>,
        max_bytes: usize,
    ) -> Result<Vec<u8>, HttpClientError> {
        let app_id = validate_fapp_app_id(app_id)?;
        let rev = validate_optional_ref("rev_id", rev_id)?;
        let path = match rev.as_deref() {
            Some(r) => format!(
                "/api/v1/fabushi/apps/{}/repo/preview.fapp?rev_id={}",
                percent_encode_rfc3986(app_id),
                percent_encode_rfc3986(r)
            ),
            None => format!(
                "/api/v1/fabushi/apps/{}/repo/preview.fapp",
                percent_encode_rfc3986(app_id)
            ),
        };
        let client = self.client.clone();
        let url = self.endpoint_url(&path);
        let bearer = token.to_string();
        self.run_on_tokio(async move {
            let mut resp = client
                .get(&url)
                .bearer_auth(&bearer)
                .header(header::ACCEPT, FABUSHI_FAPP_MIME_TYPE)
                .send()
                .await?;
            let status = resp.status();
            if !status.is_success() {
                const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;
                let mut err_buf = Vec::new();
                while let Ok(Some(chunk)) = resp.chunk().await {
                    let take = MAX_ERROR_BODY_BYTES.saturating_sub(err_buf.len());
                    if take == 0 {
                        break;
                    }
                    err_buf.extend_from_slice(&chunk[..chunk.len().min(take)]);
                    if err_buf.len() >= MAX_ERROR_BODY_BYTES {
                        break;
                    }
                }
                let text = String::from_utf8_lossy(&err_buf);
                return Err(extract_api_error(status, &text));
            }
            if let Some(content_len) = resp.content_length() {
                if content_len > max_bytes as u64 {
                    return Err(HttpClientError::Api {
                        status: 413,
                        message: format!(
                            "Preview .fapp Content-Length ({content_len} bytes) exceeds limit of {max_bytes} bytes"
                        ),
                    });
                }
            }
            let expected_sha = parse_expected_package_sha256(resp.headers())?;
            let initial_cap = resp
                .content_length()
                .and_then(|n| usize::try_from(n).ok())
                .map(|n| n.min(max_bytes).min(1024 * 1024))
                .unwrap_or(0);
            let mut bytes = Vec::with_capacity(initial_cap);
            let mut hasher = Sha256::new();
            while let Some(chunk) = resp.chunk().await? {
                if bytes.len().saturating_add(chunk.len()) > max_bytes {
                    return Err(HttpClientError::Api {
                        status: 413,
                        message: format!(
                            "Preview .fapp stream exceeds limit of {max_bytes} bytes"
                        ),
                    });
                }
                hasher.update(&chunk);
                bytes.extend_from_slice(&chunk);
            }
            let actual_sha = digest_to_hex_lower(&hasher.finalize());
            if let Some(expected) = expected_sha {
                if !eq_hex_constant_time(&actual_sha, &expected) {
                    return Err(HttpClientError::Api {
                        status: 502,
                        message: format!(
                            "Preview .fapp SHA-256 mismatch (header={expected}, actual={actual_sha})"
                        ),
                    });
                }
            }
            Ok(bytes)
        })
        .await
    }

    /// Updates a `stable` or `beta` release channel pointer (including instant zero-re-review
    /// rollback to a previously published immutable version) via
    /// `PUT /api/v1/fabushi/apps/{app_id}/channels`.
    pub async fn update_fapp_channel(
        &self,
        token: &str,
        app_id: &str,
        req: &MiniAppChannelUpdateRequest,
    ) -> Result<MiniAppChannelUpdateResponse, HttpClientError> {
        let app_id = validate_fapp_app_id(app_id)?;
        validate_required_non_empty("channel version", &req.version)?;
        let path = format!(
            "/api/v1/fabushi/apps/{}/channels",
            percent_encode_rfc3986(app_id)
        );
        self.request_json(Method::PUT, &path, Some(token), Some(req))
            .await
    }

    /// Links a public HTTPS GitHub `repositoryUrl` and/or toggles `allowRemix` via
    /// `PUT /api/v1/fabushi/apps/{app_id}/repo/github`.
    pub async fn update_fapp_github_settings(
        &self,
        token: &str,
        app_id: &str,
        req: &MiniAppGitHubLinkRequest,
    ) -> Result<MiniAppRepoInfoDto, HttpClientError> {
        let app_id = validate_fapp_app_id(app_id)?;
        let path = format!(
            "/api/v1/fabushi/apps/{}/repo/github",
            percent_encode_rfc3986(app_id)
        );
        self.request_json(Method::PUT, &path, Some(token), Some(req))
            .await
    }

    /// Forks/remixes a published `allowRemix: true` MiniApp (or own app) into a new MiniApp repo
    /// via `POST /api/v1/fabushi/apps/{app_id}/fork`.
    pub async fn fork_fapp_app(
        &self,
        token: &str,
        app_id: &str,
        req: &MiniAppForkRequest,
    ) -> Result<MiniAppForkResponse, HttpClientError> {
        let app_id = validate_fapp_app_id(app_id)?;
        validate_required_non_empty("fork new_slug", &req.new_slug)?;
        let path = format!("/api/v1/fabushi/apps/{}/fork", percent_encode_rfc3986(app_id));
        self.request_json(Method::POST, &path, Some(token), Some(req))
            .await
    }

    /// Encrypts a developer's Ed25519 signing key record client-side and uploads it to `UserVault`
    /// under `developer_keys/fabushi_miniapp_ed25519_v1` (zero server plaintext).
    pub async fn backup_developer_signing_key_to_vault(
        &self,
        token: &str,
        user_id: u64,
        vault_root_key: &[u8; 32],
        payload: &DeveloperKeyVaultPayloadDto,
    ) -> Result<UpsertUserVaultItemResponse, HttpClientError> {
        validate_developer_key_payload(payload)?;
        let pulled = self
            .pull_user_vault_items(token, None, Some(USER_VAULT_CATEGORY_DEVELOPER_KEYS))
            .await?;
        let mut known_latest_rev = pulled.latest_revision;
        let mut last_item_rev: Option<i64> = None;

        for attempt in 0..MAX_VAULT_SEAL_ATTEMPTS {
            let predicted_rev = known_latest_rev.max(0) + 1;
            let expected_revision = if attempt > 0 { last_item_rev } else { None };
            let req = seal_developer_key_vault_payload(
                vault_root_key,
                user_id,
                predicted_rev,
                expected_revision,
                payload,
            )?;
            let resp = self
                .put_user_vault_item(
                    token,
                    USER_VAULT_CATEGORY_DEVELOPER_KEYS,
                    USER_VAULT_ITEM_DEVELOPER_SIGNING_KEY_V1,
                    &req,
                )
                .await?;
            known_latest_rev = resp.revision;
            last_item_rev = Some(resp.revision);
            if resp.revision == predicted_rev {
                return Ok(resp);
            }
        }

        Err(HttpClientError::Conflict(
            "Concurrent UserVault revision mismatch while sealing developer signing key"
                .to_string(),
        ))
    }

    /// Pulls and E2EE-decrypts the developer's Ed25519 signing key record from `UserVault`
    /// (`developer_keys/fabushi_miniapp_ed25519_v1`), verifying keypair integrity fail-closed.
    pub async fn restore_developer_signing_key_from_vault(
        &self,
        token: &str,
        user_id: u64,
        vault_root_key: &[u8; 32],
    ) -> Result<Option<DeveloperKeyVaultPayloadDto>, HttpClientError> {
        let pulled = self
            .pull_user_vault_items(token, Some(0), Some(USER_VAULT_CATEGORY_DEVELOPER_KEYS))
            .await?;
        let latest = pulled
            .items
            .iter()
            .filter(|it| {
                it.category.trim() == USER_VAULT_CATEGORY_DEVELOPER_KEYS
                    && it.item_key.trim() == USER_VAULT_ITEM_DEVELOPER_SIGNING_KEY_V1
            })
            .max_by_key(|it| it.revision);
        let Some(item) = latest else {
            return Ok(None);
        };
        if item.deleted {
            return Ok(None);
        }
        open_developer_key_vault_payload(vault_root_key, user_id, item).map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::api_fapp_apps::HEADER_FABUSHI_PACKAGE_SHA256;
    use axum::extract::{Path as AxumPath, Query, State};
    use axum::http::{HeaderMap, HeaderValue, StatusCode};
    use axum::response::IntoResponse;
    use axum::routing::{get, post, put};
    use axum::{Json, Router};
    use gpui_telegram_proto::miniapp_package_contracts::{
        AppDistributionKind, AppForkSourceSpec,
    };
    use gpui_telegram_proto::miniapp_repo_contracts::{
        MiniAppFileChangeKind, MiniAppFileContentDto, MiniAppFileDiffDto, MiniAppFileUpsertDto,
        MiniAppReleaseChannel, MiniAppRepoAuthorKind, MiniAppRevisionDto, MiniAppTreeEntryDto,
        SemVerBumpKind,
    };
    use gpui_telegram_proto::miniapp_submission_contracts::PreflightReportDto;
    use gpui_telegram_proto::user_vault::UserVaultSyncPullResponse;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    fn sample_repo_info() -> MiniAppRepoInfoDto {
        MiniAppRepoInfoDto {
            app_id: "com.fabushi.zen-timer".to_string(),
            slug: "zen-timer".to_string(),
            owner_user_id: 42,
            default_branch: "main".to_string(),
            head_rev_id: Some("rev_002".to_string()),
            active_stable_version: Some("1.0.0".to_string()),
            active_beta_version: Some("1.1.0".to_string()),
            repository_url: Some("https://github.com/fabushi/zen-timer".to_string()),
            allow_remix: true,
            forked_from: None,
            revision_count: 2,
            updated_at: "2026-12-08T03:00:00Z".to_string(),
        }
    }

    fn sample_revision(rev_id: &str) -> MiniAppRevisionDto {
        MiniAppRevisionDto {
            rev_id: rev_id.to_string(),
            app_id: "com.fabushi.zen-timer".to_string(),
            parent_rev_id: Some("rev_001".to_string()),
            branch: "main".to_string(),
            message: "feat: add bell toggle".to_string(),
            author_kind: MiniAppRepoAuthorKind::User,
            tree_sha256: "a".repeat(64),
            file_count: 3,
            release_version: Some("1.1.0".to_string()),
            release_channel: Some(MiniAppReleaseChannel::Beta),
            created_at: "2026-12-08T03:00:00Z".to_string(),
        }
    }

    fn make_valid_developer_key_payload() -> DeveloperKeyVaultPayloadDto {
        let seed = [0x37u8; 32];
        let sk = SigningKey::from_bytes(&seed);
        let pub_hex = digest_to_hex_lower(&sk.verifying_key().to_bytes());
        let key_id = format!("dev-ed25519-{}", &pub_hex[..16]);
        DeveloperKeyVaultPayloadDto {
            schema_version: DEVELOPER_KEY_VAULT_SCHEMA_V1,
            key_id,
            public_key_hex: pub_hex,
            signing_key_hex: digest_to_hex_lower(&seed),
            created_at: "2026-12-08T03:00:00Z".to_string(),
        }
    }

    #[tokio::test]
    async fn all_twelve_fapp_repo_routes_roundtrip_and_handle_409_and_sha_check() {
        let preview_bytes = b"PK\x03\x04preview-fapp-bytes".to_vec();
        let preview_sha = digest_to_hex_lower(&Sha256::digest(&preview_bytes));
        let p_bytes_ok = preview_bytes.clone();
        let p_sha_ok = preview_sha.clone();

        let router = Router::new()
            .route(
                "/api/v1/fabushi/apps/{app_id}/repo",
                get(|AxumPath(app_id): AxumPath<String>| async move {
                    assert_eq!(app_id, "com.fabushi.zen-timer");
                    Json(sample_repo_info())
                }),
            )
            .route(
                "/api/v1/fabushi/apps/{app_id}/repo/revisions",
                get(|AxumPath(app_id): AxumPath<String>| async move {
                    Json(MiniAppRevisionsResponse {
                        app_id,
                        head_rev_id: Some("rev_002".to_string()),
                        revisions: vec![sample_revision("rev_002")],
                    })
                }),
            )
            .route(
                "/api/v1/fabushi/apps/{app_id}/repo/tree",
                get(
                    |AxumPath(app_id): AxumPath<String>, Query(q): Query<HashMap<String, String>>| async move {
                        let rev_id = q
                            .get("rev_id")
                            .cloned()
                            .unwrap_or_else(|| "rev_002".to_string());
                        Json(MiniAppTreeResponse {
                            app_id,
                            rev_id,
                            tree_sha256: "b".repeat(64),
                            manifest_json: Some("{\"id\":\"com.fabushi.zen-timer\"}".to_string()),
                            entries: vec![MiniAppTreeEntryDto {
                                path: "manifest.json".to_string(),
                                sha256: "c".repeat(64),
                                size_bytes: 32,
                                mime_type: "application/json".to_string(),
                                is_binary: false,
                            }],
                            files: vec![MiniAppFileContentDto {
                                path: "manifest.json".to_string(),
                                sha256: "c".repeat(64),
                                size_bytes: 32,
                                is_binary: false,
                                text_content: Some("{\"id\":\"com.fabushi.zen-timer\"}".to_string()),
                                base64_content: None,
                            }],
                        })
                    },
                ),
            )
            .route(
                "/api/v1/fabushi/apps/{app_id}/repo/diff",
                get(
                    |AxumPath(app_id): AxumPath<String>, Query(q): Query<HashMap<String, String>>| async move {
                        assert_eq!(q.get("from").map(String::as_str), Some("rev_001"));
                        assert_eq!(q.get("to").map(String::as_str), Some("rev_002"));
                        Json(MiniAppDiffResponse {
                            app_id,
                            from_rev_id: Some("rev_001".to_string()),
                            to_rev_id: "rev_002".to_string(),
                            files: vec![MiniAppFileDiffDto {
                                path: "ui/web/app.js".to_string(),
                                kind: MiniAppFileChangeKind::Modified,
                                old_sha256: Some("1".repeat(64)),
                                new_sha256: Some("2".repeat(64)),
                                is_binary: false,
                                unified_diff: Some("@@ -1 +1 @@\n-old\n+new".to_string()),
                                lines_added: 1,
                                lines_removed: 1,
                            }],
                            total_added: 1,
                            total_removed: 1,
                            added_capabilities: vec![],
                            removed_capabilities: vec![],
                            added_hosts: vec![],
                            requires_permission_approval: false,
                            suggested_release_notes: "Updated ui/web/app.js".to_string(),
                        })
                    },
                ),
            )
            .route(
                "/api/v1/fabushi/apps/{app_id}/repo/commits",
                post(
                    |headers: HeaderMap, Json(body): Json<MiniAppCommitRequest>| async move {
                        assert_eq!(
                            headers
                                .get(axum::http::header::AUTHORIZATION)
                                .and_then(|v| v.to_str().ok()),
                            Some("Bearer tok-repo")
                        );
                        if body.expected_parent_rev_id.as_deref() == Some("stale_rev") {
                            return (
                                StatusCode::CONFLICT,
                                Json(serde_json::json!({
                                    "error": "revision_conflict",
                                    "message": "expectedParentRevId does not match head"
                                })),
                            )
                                .into_response();
                        }
                        (
                            StatusCode::CREATED,
                            Json(MiniAppCommitResponse {
                                repo: sample_repo_info(),
                                revision: sample_revision("rev_003"),
                                preview_url: "/api/v1/fabushi/apps/com.fabushi.zen-timer/repo/preview.fapp?rev_id=rev_003".to_string(),
                            }),
                        )
                            .into_response()
                    },
                ),
            )
            .route(
                "/api/v1/fabushi/apps/{app_id}/repo/revert",
                post(|Json(body): Json<MiniAppRevertRequest>| async move {
                    assert_eq!(body.target_rev_id, "rev_001");
                    (
                        StatusCode::CREATED,
                        Json(MiniAppCommitResponse {
                            repo: sample_repo_info(),
                            revision: sample_revision("rev_004"),
                            preview_url: "/api/v1/fabushi/apps/com.fabushi.zen-timer/repo/preview.fapp?rev_id=rev_004".to_string(),
                        }),
                    )
                }),
            )
            .route(
                "/api/v1/fabushi/apps/{app_id}/repo/bump-version",
                post(
                    |AxumPath(app_id): AxumPath<String>, Json(body): Json<MiniAppBumpVersionRequest>| async move {
                        assert_eq!(body.bump, SemVerBumpKind::Minor);
                        (
                            StatusCode::CREATED,
                            Json(MiniAppBumpVersionResponse {
                                app_id,
                                previous_version: "1.0.0".to_string(),
                                new_version: "1.1.0".to_string(),
                                release_notes: body
                                    .release_notes
                                    .unwrap_or_else(|| "Minor release".to_string()),
                                revision: sample_revision("rev_005"),
                            }),
                        )
                    },
                ),
            )
            .route(
                "/api/v1/fabushi/apps/{app_id}/repo/preflight",
                post(
                    |AxumPath(app_id): AxumPath<String>,
                     Query(q): Query<HashMap<String, String>>,
                     Json(body): Json<serde_json::Value>| async move {
                        assert_eq!(q.get("rev_id").map(String::as_str), Some("rev_005"));
                        assert_eq!(body["revId"], "rev_005");
                        Json(MiniAppRepoPreflightResponse {
                            app_id,
                            rev_id: "rev_005".to_string(),
                            preflight_report: PreflightReportDto {
                                passed: true,
                                distribution_kind: AppDistributionKind::FappBundle,
                                content_sha256: "d".repeat(64),
                                report_hash: "e".repeat(64),
                                summary: "Passed".to_string(),
                                ..PreflightReportDto::default()
                            },
                            upgrade_diff: None,
                        })
                    },
                ),
            )
            .route(
                "/api/v1/fabushi/apps/{app_id}/repo/preview.fapp",
                get(move |Query(q): Query<HashMap<String, String>>| {
                    let body = p_bytes_ok.clone();
                    let sha = p_sha_ok.clone();
                    async move {
                        let bad_sha = q.get("rev_id").map(String::as_str) == Some("rev_bad_sha");
                        let mut resp = (StatusCode::OK, body).into_response();
                        resp.headers_mut().insert(
                            HEADER_FABUSHI_PACKAGE_SHA256,
                            HeaderValue::from_str(if bad_sha {
                                "0000000000000000000000000000000000000000000000000000000000000000"
                            } else {
                                &sha
                            })
                            .unwrap(),
                        );
                        resp
                    }
                }),
            )
            .route(
                "/api/v1/fabushi/apps/{app_id}/channels",
                put(
                    |AxumPath(app_id): AxumPath<String>, Json(body): Json<MiniAppChannelUpdateRequest>| async move {
                        assert_eq!(body.channel, MiniAppReleaseChannel::Stable);
                        assert_eq!(body.version, "1.0.0");
                        Json(MiniAppChannelUpdateResponse {
                            app_id,
                            channel: body.channel,
                            active_version: body.version,
                            previous_version: Some("1.1.0".to_string()),
                            message: "Rolled back stable channel".to_string(),
                        })
                    },
                ),
            )
            .route(
                "/api/v1/fabushi/apps/{app_id}/repo/github",
                put(|Json(body): Json<MiniAppGitHubLinkRequest>| async move {
                    let mut repo = sample_repo_info();
                    repo.repository_url = body.repository_url;
                    repo.allow_remix = body.allow_remix.unwrap_or(false);
                    Json(repo)
                }),
            )
            .route(
                "/api/v1/fabushi/apps/{app_id}/fork",
                post(
                    |AxumPath(app_id): AxumPath<String>, Json(body): Json<MiniAppForkRequest>| async move {
                        let mut repo = sample_repo_info();
                        repo.app_id = format!("community.fabushi-studio.{}", body.new_slug);
                        repo.slug = body.new_slug.clone();
                        (
                            StatusCode::CREATED,
                            Json(MiniAppForkResponse {
                                new_app_id: repo.app_id.clone(),
                                new_slug: body.new_slug,
                                forked_from: AppForkSourceSpec {
                                    app_id,
                                    version: "1.0.0".to_string(),
                                    author_name: Some("Fabushi".to_string()),
                                },
                                repo,
                                head_rev_id: "rev_fork_001".to_string(),
                            }),
                        )
                    },
                ),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let client = HttpClient::new(format!("http://{addr}"));
        let app_id = "com.fabushi.zen-timer";

        let repo = client.get_fapp_repo(Some("tok-repo"), app_id).await.unwrap();
        assert_eq!(repo.slug, "zen-timer");

        let revs = client
            .list_fapp_repo_revisions(Some("tok-repo"), app_id)
            .await
            .unwrap();
        assert_eq!(revs.revisions.len(), 1);

        let tree = client
            .get_fapp_repo_tree(Some("tok-repo"), app_id, Some("rev_002"))
            .await
            .unwrap();
        assert_eq!(tree.rev_id, "rev_002");
        assert_eq!(tree.files.len(), 1);

        let diff = client
            .get_fapp_repo_diff(Some("tok-repo"), app_id, Some("rev_001"), Some("rev_002"))
            .await
            .unwrap();
        assert_eq!(diff.total_added, 1);

        let commit = client
            .commit_fapp_repo(
                "tok-repo",
                app_id,
                &MiniAppCommitRequest {
                    expected_parent_rev_id: Some("rev_002".to_string()),
                    branch: Some("main".to_string()),
                    message: "feat: add chime".to_string(),
                    author_kind: MiniAppRepoAuthorKind::User,
                    upserts: vec![MiniAppFileUpsertDto {
                        path: "ui/web/app.js".to_string(),
                        text_content: Some("console.log('chime');".to_string()),
                        base64_content: None,
                    }],
                    deletes: vec![],
                },
            )
            .await
            .unwrap();
        assert_eq!(commit.revision.rev_id, "rev_003");

        // Optimistic lock mismatch -> HttpClientError::Conflict (409)
        match client
            .commit_fapp_repo(
                "tok-repo",
                app_id,
                &MiniAppCommitRequest {
                    expected_parent_rev_id: Some("stale_rev".to_string()),
                    message: "conflict test".to_string(),
                    ..MiniAppCommitRequest::default()
                },
            )
            .await
        {
            Err(HttpClientError::Conflict(_)) => {}
            other => panic!("expected Conflict (409), got {other:?}"),
        }

        let reverted = client
            .revert_fapp_repo(
                "tok-repo",
                app_id,
                &MiniAppRevertRequest {
                    target_rev_id: "rev_001".to_string(),
                    expected_parent_rev_id: Some("rev_003".to_string()),
                    message: Some("revert to rev_001".to_string()),
                },
            )
            .await
            .unwrap();
        assert_eq!(reverted.revision.rev_id, "rev_004");

        let bumped = client
            .bump_fapp_repo_version(
                "tok-repo",
                app_id,
                &MiniAppBumpVersionRequest {
                    expected_parent_rev_id: Some("rev_004".to_string()),
                    bump: SemVerBumpKind::Minor,
                    explicit_version: None,
                    release_notes: Some("Add bell toggle".to_string()),
                },
            )
            .await
            .unwrap();
        assert_eq!(bumped.new_version, "1.1.0");

        let preflight = client
            .preflight_fapp_repo("tok-repo", app_id, Some("rev_005"))
            .await
            .unwrap();
        assert!(preflight.preflight_report.passed);

        let downloaded = client
            .download_fapp_repo_preview("tok-repo", app_id, Some("rev_005"))
            .await
            .unwrap();
        assert_eq!(downloaded, preview_bytes);

        match client
            .download_fapp_repo_preview("tok-repo", app_id, Some("rev_bad_sha"))
            .await
        {
            Err(HttpClientError::Api { status: 502, .. }) => {}
            other => panic!("expected 502 on preview SHA mismatch, got {other:?}"),
        }

        let ch = client
            .update_fapp_channel(
                "tok-repo",
                app_id,
                &MiniAppChannelUpdateRequest {
                    channel: MiniAppReleaseChannel::Stable,
                    version: "1.0.0".to_string(),
                    reason: Some("instant rollback".to_string()),
                },
            )
            .await
            .unwrap();
        assert_eq!(ch.active_version, "1.0.0");

        let gh = client
            .update_fapp_github_settings(
                "tok-repo",
                app_id,
                &MiniAppGitHubLinkRequest {
                    repository_url: Some("https://github.com/fabushi/zen-timer-v2".to_string()),
                    allow_remix: Some(true),
                },
            )
            .await
            .unwrap();
        assert_eq!(
            gh.repository_url.as_deref(),
            Some("https://github.com/fabushi/zen-timer-v2")
        );

        let forked = client
            .fork_fapp_app(
                "tok-repo",
                app_id,
                &MiniAppForkRequest {
                    new_slug: "my-zen-timer".to_string(),
                    new_name: Some("My Zen Timer".to_string()),
                    description: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(forked.new_app_id, "community.fabushi-studio.my-zen-timer");
        assert_eq!(forked.forked_from.app_id, app_id);
    }

    #[tokio::test]
    async fn e2ee_developer_signing_key_vault_sync_roundtrip_and_zero_plaintext() {
        #[derive(Default)]
        struct VaultMemState {
            rev: i64,
            items: Vec<UserVaultItemDto>,
            raw_uploaded_bodies: Vec<String>,
        }

        let state = Arc::new(Mutex::new(VaultMemState::default()));
        let app = Router::new()
            .route(
                "/api/v1/user-vault/items",
                get(
                    |State(st): State<Arc<Mutex<VaultMemState>>>,
                     Query(q): Query<HashMap<String, String>>| async move {
                        let guard = st.lock().unwrap();
                        let cat = q.get("category").map(String::as_str);
                        let items = guard
                            .items
                            .iter()
                            .filter(|i| cat.is_none_or(|c| i.category == c))
                            .cloned()
                            .collect();
                        Json(UserVaultSyncPullResponse {
                            latest_revision: guard.rev,
                            items,
                        })
                    },
                ),
            )
            .route(
                "/api/v1/user-vault/items/{category}/{item_key}",
                put(
                    |State(st): State<Arc<Mutex<VaultMemState>>>,
                     AxumPath((category, item_key)): AxumPath<(String, String)>,
                     body: String| async move {
                        let req: UpsertUserVaultItemRequest =
                            serde_json::from_str(&body).expect("valid vault upsert");
                        let mut guard = st.lock().unwrap();
                        guard.raw_uploaded_bodies.push(body);
                        guard.rev += 1;
                        let rev = guard.rev;
                        guard
                            .items
                            .retain(|i| !(i.category == category && i.item_key == item_key));
                        guard.items.push(UserVaultItemDto {
                            category: category.clone(),
                            item_key: item_key.clone(),
                            revision: rev,
                            nonce_b64: req.nonce_b64,
                            ciphertext_b64: req.ciphertext_b64,
                            deleted: req.deleted,
                            updated_at_ms: 1_765_162_800_000,
                        });
                        Json(UpsertUserVaultItemResponse {
                            ok: true,
                            category,
                            item_key,
                            revision: rev,
                            updated_at_ms: 1_765_162_800_000,
                        })
                    },
                ),
            )
            .with_state(Arc::clone(&state));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = HttpClient::new(format!("http://{addr}"));
        let root_key = [0x99u8; 32];
        let payload = make_valid_developer_key_payload();

        let resp = client
            .backup_developer_signing_key_to_vault("tok-vault", 42, &root_key, &payload)
            .await
            .expect("backup to vault");
        assert!(resp.ok);
        assert_eq!(resp.category, USER_VAULT_CATEGORY_DEVELOPER_KEYS);
        assert_eq!(resp.item_key, USER_VAULT_ITEM_DEVELOPER_SIGNING_KEY_V1);
        assert_eq!(resp.revision, 1);

        // Verify ZERO plaintext secret material leaked to server!
        {
            let guard = state.lock().unwrap();
            assert_eq!(guard.raw_uploaded_bodies.len(), 1);
            let wire = &guard.raw_uploaded_bodies[0];
            assert!(!wire.contains(&payload.signing_key_hex));
            assert!(!wire.contains(&payload.public_key_hex));
            assert!(!wire.contains(&payload.key_id));
        }

        // Restore with matching user_id & root_key succeeds identically.
        let restored = client
            .restore_developer_signing_key_from_vault("tok-vault", 42, &root_key)
            .await
            .expect("restore from vault")
            .expect("payload present");
        assert_eq!(restored, payload);

        // Wrong user_id or wrong root key MUST fail closed (AEAD auth error).
        assert!(
            client
                .restore_developer_signing_key_from_vault("tok-vault", 43, &root_key)
                .await
                .is_err()
        );
        let wrong_key = [0x11u8; 32];
        assert!(
            client
                .restore_developer_signing_key_from_vault("tok-vault", 42, &wrong_key)
                .await
                .is_err()
        );
    }
}
