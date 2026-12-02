//! Typed AT Protocol & Bluesky XRPC + Jetstream WebSocket SDK (`BSKY-F20`).
//!
//! Inherits `HttpClient`'s `X-Device-Id`, `.no_proxy()`, fail-closed proxy enforcement,
//! timeouts, and Tokio runtime hopping. Strictly separates transport/unmounted-route fallback
//! failures from genuine XRPC API errors (`400`/`401`/`403`/domain-`404`/`409`/`413`/`422`/
//! `429`/`5xx`), validates all NSIDs and headers client-side before sending any network I/O,
//! supports 3-mode Act-As-Bot authentication, and implements mutex-serialized single-retry
//! `ExpiredToken` session refresh.

use crate::config::{ClientConfig, DEFAULT_SERVER_URL};
use crate::net::api_community::{validate_and_normalize_actor_id, HEADER_COMMUNITY_ACTOR_ID};
use crate::net::http_client::{HttpClient, HttpClientError};
use crate::net::http_helpers::percent_encode_rfc3986;
use crate::net::proxy::open_tunneled_tcp;
use atproto_core::cid::CidV1;
use atproto_core::lexicon::app_bsky::actor::{
    GetPreferencesOutput, ProfileView, ProfileViewBasic, ProfileViewDetailed, PutPreferencesInput,
};
use atproto_core::lexicon::app_bsky::bookmark::{
    CreateBookmarkInput, DeleteBookmarkInput, GetBookmarksOutput,
};
use atproto_core::lexicon::app_bsky::draft::{Draft, GetDraftsOutput};
use atproto_core::lexicon::app_bsky::feed::{
    DescribeFeedGeneratorOutput, FeedViewPost, GeneratorView, GetFeedSkeletonOutput, PostView,
    SendInteractionsInput, ThreadViewNode, ThreadgateView,
};
use atproto_core::lexicon::app_bsky::graph::{
    ListItemView, ListView, RelationshipResult, StarterPackView, StarterPackViewBasic,
};
use atproto_core::lexicon::app_bsky::labeler::{LabelerView, LabelerViewDetailed};
use atproto_core::lexicon::app_bsky::notification::{
    GetUnreadCountOutput, GroupedNotification, ListNotificationsOutput, UpdateSeenInput,
};
use atproto_core::lexicon::app_bsky::richtext::Facet;
use atproto_core::lexicon::app_bsky::unspecced::{
    GetConfigOutput as UnspeccedGetConfigOutput, GetTrendsOutput, TrendingTopic,
};
use atproto_core::lexicon::app_bsky::video::{GetJobStatusOutput, JobStatus, UploadLimits};
use atproto_core::lexicon::com_atproto::identity::{
    GetRecommendedDidCredentialsOutput, ResolveHandleOutput, UpdateHandleInput,
};
use atproto_core::lexicon::com_atproto::label::QueryLabelsOutput;
use atproto_core::lexicon::com_atproto::moderation::{CreateReportInput, CreateReportOutput};
use atproto_core::lexicon::com_atproto::repo::{
    ApplyWritesInput, ApplyWritesOutput, CreateRecordInput, CreateRecordOutput, DeleteRecordInput,
    DeleteRecordOutput, DescribeRepoOutput, GetRecordOutput, ListMissingBlobsOutput,
    ListRecordsOutput, PutRecordInput, PutRecordOutput, UploadBlobOutput,
};
use atproto_core::lexicon::com_atproto::server::{
    AccountStatus, AppPassword, CheckAccountStatusOutput, CreateAccountInput, CreateAccountOutput,
    CreateAppPasswordInput, CreateInviteCodeInput, CreateInviteCodeOutput, CreateSessionInput,
    CreateSessionOutput, DescribeServerOutput, GetServiceAuthOutput, GetSessionOutput, InviteCode,
    ListAppPasswordsOutput, RefreshSessionOutput, RevokeAppPasswordInput,
};
use atproto_core::lexicon::com_atproto::sync::{
    GetLatestCommitOutput, GetRepoStatusOutput, HostInfo, JetstreamEvent, JetstreamOptionsUpdate,
    ListBlobsOutput, ListHostsOutput, ListReposOutput, RequestCrawlInput,
    MAX_JETSTREAM_WANTED_COLLECTIONS, MAX_JETSTREAM_WANTED_DIDS,
};
use atproto_core::lexicon::fabushi_bot::BotDeclaration;
use atproto_core::lexicon::tools_ozone::moderation::{
    EmitEventInput, ModEventView, ModEventViewDetail, QueryEventsOutput, QueryStatusesOutput,
    SubjectReviewState, SubjectStatusView,
};
use atproto_core::lexicon::tools_ozone::server::GetCapabilitiesOutput;
use atproto_core::lexicon::tools_ozone::team::{
    AddMemberInput, DeleteMemberInput, ListMembersOutput, TeamMember, UpdateMemberInput,
};
use atproto_core::lexicon::XrpcErrorBody;
use atproto_core::syntax::{
    AtIdentifier, AtUri, Datetime, Did, DidDocument, Handle, Nsid, NsidPattern, RecordKey, Tid,
};
use base64::Engine as _;
use futures::{SinkExt, StreamExt};
use gpui_telegram_core::error::TelegramError;
use parking_lot::RwLock;
use reqwest::header::{HeaderName, HeaderValue, AUTHORIZATION, CONTENT_TYPE};
use reqwest::Method;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::io::Read as _;
use std::sync::Arc;
use thiserror::Error;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::{client_async_tls_with_config, connect_async, MaybeTlsStream, WebSocketStream};

/// Default ATProto / Bluesky base URL, inheriting `DEFAULT_SERVER_URL` (`https://connect.ombhrum.com`).
pub const DEFAULT_ATPROTO_BASE_URL: &str = DEFAULT_SERVER_URL;
/// ATProto service-proxying header (`<did>#<serviceId>`).
pub const HEADER_ATPROTO_PROXY: &str = "atproto-proxy";
/// Client labeler subscription preference header (RFC-9651 `;redact`, max 20).
pub const HEADER_ATPROTO_ACCEPT_LABELERS: &str = "atproto-accept-labelers";
/// Server response header enumerating labeler DIDs applied to a hydrated response.
pub const HEADER_ATPROTO_CONTENT_LABELERS: &str = "atproto-content-labelers";
/// Server response header reporting latest indexed repo revision TID for Read-After-Write overlay.
pub const HEADER_ATPROTO_REPO_REV: &str = "atproto-repo-rev";
/// Jetstream WebSocket compression header (`Socket-Encoding: zstd`).
pub const HEADER_SOCKET_ENCODING: &str = "Socket-Encoding";
/// Maximum labeler DIDs allowed in `atproto-accept-labelers`.
pub const MAX_ACCEPT_LABELERS: usize = 20;
/// Upper bound on decompressed Jetstream zstd payload size (`16 MiB`) to prevent OOM zip-bombs.
pub const MAX_JETSTREAM_DECOMPRESSED_BYTES: usize = 16 * 1024 * 1024;
/// Upper bound on HTTP XRPC response body reads (`32 MiB`) to prevent unbounded memory exhaustion.
pub const MAX_XRPC_RESPONSE_BYTES: usize = 32 * 1024 * 1024;

/// Unambiguous ATProto / Bluesky XRPC + Jetstream error enum.
#[derive(Debug, Clone, Error)]
pub enum AtProtoApiError {
    /// TCP connect refused, closed port, DNS failure, timeout, reset, TLS, or body read failure.
    #[error("ATProto transport error: {message}")]
    Transport {
        message: String,
        is_timeout: bool,
        is_connect: bool,
    },
    /// Legacy server lacking `/xrpc/*` routes (empty/HTML/non-ATProto 404).
    #[error("ATProto XRPC route not mounted on server (HTTP {status}): {message}")]
    UnmountedXrpcFallback { status: u16, message: String },
    /// Structured ATProto XRPC error (`{"error": "...", "message": "..."}`) or non-fallback HTTP error.
    #[error("ATProto XRPC error (HTTP {status} {error}): {message}")]
    Xrpc {
        status: u16,
        error: String,
        message: String,
    },
    /// Fail-closed proxy configuration error (MUST NOT fall back locally).
    #[error("ATProto proxy error: {0}")]
    Proxy(String),
    /// Client-side NSID traversal / CRLF / header / parameter validation rejection (0 HTTP requests sent).
    #[error("ATProto invalid input: {0}")]
    InvalidInput(String),
    /// Malformed JSON / CBOR / CAR / zstd decoding or serialization error (MUST NOT fall back).
    #[error("ATProto serialization error: {0}")]
    Serialization(String),
    /// WebSocket handshake or stream framing error.
    #[error("ATProto WebSocket error: {0}")]
    WebSocket(String),
}

impl AtProtoApiError {
    /// Returns `true` ONLY for connectivity failures and unmounted legacy 404 routes.
    /// ALL structured XRPC errors (`400`/`401`/`403`/domain-`404`/`409`/`413`/`422`/`429`/`5xx`),
    /// proxy errors, validation rejections, serialization errors, and WS errors return `false`.
    pub fn should_fallback_to_local(&self) -> bool {
        matches!(
            self,
            Self::Transport { .. } | Self::UnmountedXrpcFallback { .. }
        )
    }

    pub fn http_status(&self) -> Option<u16> {
        match self {
            Self::UnmountedXrpcFallback { status, .. } => Some(*status),
            Self::Xrpc { status, .. } => Some(*status),
            _ => None,
        }
    }

    pub fn is_timeout(&self) -> bool {
        matches!(self, Self::Transport { is_timeout: true, .. })
    }

    pub fn xrpc_error_code(&self) -> Option<&str> {
        match self {
            Self::Xrpc { error, .. } => Some(error.as_str()),
            _ => None,
        }
    }

    pub fn is_expired_token(&self) -> bool {
        match self {
            Self::Xrpc {
                status: 401,
                error,
                message,
            } => {
                error.eq_ignore_ascii_case("ExpiredToken")
                    || message.to_ascii_lowercase().contains("expired")
            }
            _ => false,
        }
    }
}

impl From<AtProtoApiError> for TelegramError {
    fn from(err: AtProtoApiError) -> Self {
        match err {
            AtProtoApiError::Transport { message, .. } => TelegramError::Network(message),
            AtProtoApiError::Proxy(m) => TelegramError::Network(format!("Proxy error: {m}")),
            AtProtoApiError::WebSocket(m) => TelegramError::Network(format!("WebSocket error: {m}")),
            AtProtoApiError::UnmountedXrpcFallback { message, .. } => {
                TelegramError::NotFound(message)
            }
            AtProtoApiError::Xrpc {
                status: 401,
                error,
                message,
            } => TelegramError::Auth(format!("HTTP 401 {error}: {message}")),
            AtProtoApiError::Xrpc {
                status: 403,
                error,
                message,
            } => TelegramError::PermissionDenied(format!("HTTP 403 {error}: {message}")),
            AtProtoApiError::Xrpc {
                status: 404,
                error,
                message,
            } => TelegramError::NotFound(format!("HTTP 404 {error}: {message}")),
            AtProtoApiError::Xrpc {
                status: status @ (400 | 409 | 413 | 422 | 429),
                error,
                message,
            } => TelegramError::Validation(format!("HTTP {status} {error}: {message}")),
            AtProtoApiError::Xrpc {
                status,
                error,
                message,
            } => TelegramError::Internal(format!("HTTP {status} {error}: {message}")),
            AtProtoApiError::InvalidInput(m) => TelegramError::Validation(m),
            AtProtoApiError::Serialization(m) => TelegramError::Serialization(m),
        }
    }
}

/// Labeler subscription entry serialized into `atproto-accept-labelers` (RFC-9651).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcceptLabelerSpec {
    pub did: Did,
    #[serde(default)]
    pub redact: bool,
}

impl AcceptLabelerSpec {
    pub fn new(did: Did, redact: bool) -> Self {
        Self { did, redact }
    }
}

/// Resolves the active ATProto base URL (explicit override -> server URL -> `DEFAULT_ATPROTO_BASE_URL`).
pub fn resolve_atproto_base_url(override_url: Option<&str>, server_url: &str) -> String {
    let raw = override_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let trimmed = server_url.trim();
            (!trimmed.is_empty()).then_some(trimmed)
        })
        .unwrap_or(DEFAULT_ATPROTO_BASE_URL);
    ClientConfig::normalize_url(raw)
}

/// Builds a validated ATProto image proxy URL: `{base_url}/img/{preset}/{did}/{cid}`.
pub fn image_proxy_url(
    base_url: &str,
    preset: &str,
    did: &Did,
    cid: &CidV1,
) -> Result<String, AtProtoApiError> {
    if !matches!(
        preset,
        "avatar" | "avatar_thumbnail" | "banner" | "feed_thumbnail" | "feed_fullsize"
    ) {
        return Err(AtProtoApiError::InvalidInput(format!(
            "Unsupported image proxy preset '{preset}'"
        )));
    }
    let normalized = resolve_atproto_base_url(None, base_url);
    Ok(format!(
        "{normalized}/img/{preset}/{}/{}",
        percent_encode_rfc3986(did.as_str()),
        percent_encode_rfc3986(&cid.to_string())
    ))
}

/// Counts Unicode UAX #29 extended grapheme clusters in Bluesky post/profile text.
pub fn count_bsky_graphemes(text: &str) -> usize {
    atproto_core::richtext::grapheme_len(text)
}

/// Extracts UTF-8 byte-offset Bluesky RichText facets (links, tags, resolved DID mentions).
pub fn extract_bsky_facets(text: &str) -> Vec<Facet> {
    atproto_core::richtext::extract_facets(text)
}

/// Strictly validates an XRPC NSID client-side BEFORE issuing any HTTP request.
/// Rejects path traversal (`..`), slashes, query/fragment delimiters, percent encoding,
/// whitespace, ASCII control chars, and non-ASCII bytes.
pub fn validate_xrpc_nsid(nsid: &str) -> Result<Nsid, AtProtoApiError> {
    if nsid.is_empty()
        || nsid.contains("..")
        || nsid.bytes().any(|b| {
            b < 0x21
                || b >= 0x7f
                || matches!(b, b'/' | b'\\' | b'?' | b'#' | b'%')
        })
    {
        return Err(AtProtoApiError::InvalidInput(format!(
            "Rejected unsafe or malformed XRPC NSID '{nsid}'"
        )));
    }
    Nsid::parse(nsid)
        .map_err(|e| AtProtoApiError::InvalidInput(format!("Invalid XRPC NSID '{nsid}': {e}")))
}

/// Strictly validates an HTTP header value client-side, rejecting CRLF (`\r`/`\n`), NUL,
/// ASCII control chars (`< 0x20`), DEL/non-ASCII (`>= 0x7f`, incl. NBSP/obs-text), and empties.
pub fn validate_xrpc_header_value(name: &str, raw: &str) -> Result<HeaderValue, AtProtoApiError> {
    if raw.bytes().any(|b| b < 0x20 || b >= 0x7f) {
        return Err(AtProtoApiError::InvalidInput(format!(
            "Header '{name}' contains forbidden control or non-ASCII bytes"
        )));
    }
    let trimmed = raw.trim_matches(' ');
    if trimmed.is_empty() {
        return Err(AtProtoApiError::InvalidInput(format!(
            "Header '{name}' must not be empty"
        )));
    }
    HeaderValue::from_str(trimmed).map_err(|e| {
        AtProtoApiError::InvalidInput(format!("Invalid HTTP header '{name}': {e}"))
    })
}

/// Validates an `atproto-proxy` header (`<did>#<serviceId>`).
pub fn validate_atproto_proxy(raw: &str) -> Result<String, AtProtoApiError> {
    let hv = validate_xrpc_header_value(HEADER_ATPROTO_PROXY, raw)?;
    let s = hv
        .to_str()
        .map_err(|_| AtProtoApiError::InvalidInput("Invalid atproto-proxy UTF-8".to_string()))?;
    if s.bytes().any(|b| b.is_ascii_whitespace()) {
        return Err(AtProtoApiError::InvalidInput(
            "atproto-proxy must not contain whitespace".to_string(),
        ));
    }
    let (did_part, service_id) = s.split_once('#').ok_or_else(|| {
        AtProtoApiError::InvalidInput(
            "atproto-proxy must have format '<did>#<serviceId>'".to_string(),
        )
    })?;
    Did::parse(did_part).map_err(|e| {
        AtProtoApiError::InvalidInput(format!("Invalid atproto-proxy DID '{did_part}': {e}"))
    })?;
    if service_id.is_empty()
        || !service_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(AtProtoApiError::InvalidInput(format!(
            "Invalid atproto-proxy service fragment '{service_id}'"
        )));
    }
    Ok(s.to_string())
}

/// Formats `atproto-accept-labelers` per RFC-9651 (`<did>` or `<did>;redact`), capped at 20.
pub fn format_accept_labelers(labelers: &[AcceptLabelerSpec]) -> Result<String, AtProtoApiError> {
    if labelers.len() > MAX_ACCEPT_LABELERS {
        return Err(AtProtoApiError::InvalidInput(format!(
            "atproto-accept-labelers count {} exceeds max {MAX_ACCEPT_LABELERS}",
            labelers.len()
        )));
    }
    let mut parts = Vec::with_capacity(labelers.len());
    for spec in labelers {
        if spec.redact {
            parts.push(format!("{};redact", spec.did.as_str()));
        } else {
            parts.push(spec.did.as_str().to_string());
        }
    }
    Ok(parts.join(", "))
}

/// Deterministic classifier separating legacy unmounted 404 routes from live ATProto XRPC errors.
pub(crate) fn classify_xrpc_non_success(
    status: u16,
    content_type: Option<&str>,
    body: &str,
) -> AtProtoApiError {
    let trimmed = body.trim();
    let is_html = content_type
        .map(|ct| ct.to_ascii_lowercase().starts_with("text/html"))
        .unwrap_or(false)
        || trimmed.starts_with("<!DOCTYPE")
        || trimmed.starts_with("<html")
        || trimmed.starts_with("<HTML");

    if status == 404 {
        if trimmed.is_empty() || is_html {
            return AtProtoApiError::UnmountedXrpcFallback {
                status: 404,
                message: if trimmed.is_empty() {
                    "HTTP 404 Not Found (unmounted XRPC route)".to_string()
                } else {
                    "HTTP 404 HTML page (unmounted XRPC route)".to_string()
                },
            };
        }
        if let Ok(xrpc_err) = serde_json::from_str::<XrpcErrorBody>(trimmed) {
            let code = xrpc_err.error.trim();
            if code.is_empty() {
                return AtProtoApiError::UnmountedXrpcFallback {
                    status: 404,
                    message: xrpc_err
                        .message
                        .unwrap_or_else(|| "HTTP 404 empty error code".to_string()),
                };
            }
            if matches!(
                code.to_ascii_lowercase().as_str(),
                "route_not_found" | "endpoint_not_found" | "path_not_found"
            ) {
                return AtProtoApiError::UnmountedXrpcFallback {
                    status: 404,
                    message: xrpc_err.message.unwrap_or_else(|| code.to_string()),
                };
            }
            return AtProtoApiError::Xrpc {
                status: 404,
                error: code.to_string(),
                message: xrpc_err.message.unwrap_or_else(|| code.to_string()),
            };
        }
        return AtProtoApiError::UnmountedXrpcFallback {
            status: 404,
            message: trimmed.to_string(),
        };
    }

    if let Ok(xrpc_err) = serde_json::from_str::<XrpcErrorBody>(trimmed) {
        let code = if xrpc_err.error.trim().is_empty() {
            format!("HTTP_{status}")
        } else {
            xrpc_err.error
        };
        let message = xrpc_err.message.unwrap_or_else(|| code.clone());
        return AtProtoApiError::Xrpc {
            status,
            error: code,
            message,
        };
    }

    let fallback_msg = if trimmed.is_empty() {
        format!("HTTP {status}")
    } else if is_html {
        format!("Upstream HTTP {status} HTML response")
    } else {
        trimmed.chars().take(256).collect()
    };
    AtProtoApiError::Xrpc {
        status,
        error: format!("HTTP_{status}"),
        message: fallback_msg,
    }
}

/// Decoded XRPC response paired with ATProto response headers (`Atproto-Repo-Rev` & `atproto-content-labelers`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XrpcResponse<T> {
    pub data: T,
    pub repo_rev: Option<String>,
    pub content_labelers: Vec<String>,
}

/// Optional per-request ATProto protocol headers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AtProtoRequestOptions {
    pub atproto_proxy: Option<String>,
    pub accept_labelers: Option<Vec<AcceptLabelerSpec>>,
    pub act_as_actor_id: Option<String>,
}

/// Authentication modes supported by `AtProtoClient` (native ATProto + 3-mode Act-As-Bot bridge).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AtProtoAuth {
    Anonymous,
    /// Native PDS HS256 `at+jwt` (eligible for single-retry refresh when managed by session).
    AccessJwt(String),
    /// Native PDS HS256 `refresh+jwt` (for `refreshSession` / `deleteSession`).
    RefreshJwt(String),
    /// ES256K / ES256 Service Auth JWT (from `com.atproto.server.getServiceAuth`).
    ServiceAuthJwt(String),
    /// Admin HTTP Basic Auth (`admin:<password>`) for PDS / Ozone admin routes.
    AdminBasic { username: String, password: String },
    /// Mode 1: Human Bearer token transparently bridged by unified server `/xrpc/*` middleware.
    HumanBearer(String),
    /// Mode 2: Human Bearer token + `X-Community-Actor-Id: <bot_actor_id>` for owned AI Bots.
    ActAsOwnedActor {
        human_token: String,
        actor_id: String,
    },
    /// Mode 3: Direct `Authorization: Bot <bot_token>` (+ optional validated `X-Community-Actor-Id`).
    DirectBotToken {
        bot_token: String,
        actor_id: Option<String>,
    },
}

/// Managed ATProto PDS session state with refreshable JWT pair and Read-After-Write rev tracking.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AtProtoSessionState {
    pub did: Did,
    pub handle: Handle,
    pub access_jwt: String,
    pub refresh_jwt: String,
    pub pds_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<AccountStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_repo_rev: Option<String>,
    #[serde(default)]
    pub is_app_password: bool,
}

// ---------------------------------------------------------------------------
// Thin XRPC Wire Envelopes (matching PDS / AppView / Ozone JSON schemas 1:1)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OzoneMetadataDto {
    pub did: Did,
    pub url: String,
    pub public_key: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct XrpcHealthOutput {
    pub version: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerDeleteAccountInput {
    pub did: Did,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetAccountInviteCodesOutput {
    pub codes: Vec<InviteCode>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReserveSigningKeyInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub did: Option<Did>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReserveSigningKeyOutput {
    pub signing_key: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetTimelineOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    pub feed: Vec<FeedViewPost>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetAuthorFeedOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    pub feed: Vec<FeedViewPost>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetFeedOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    pub feed: Vec<FeedViewPost>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub req_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetListFeedOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    pub feed: Vec<FeedViewPost>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetActorLikesOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    pub feed: Vec<FeedViewPost>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetPostsOutput {
    pub posts: Vec<PostView>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetPostThreadOutput {
    pub thread: ThreadViewNode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threadgate: Option<ThreadgateView>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LikeView {
    pub actor: ProfileView,
    pub created_at: Datetime,
    pub indexed_at: Datetime,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetLikesOutput {
    pub uri: AtUri,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "atproto_core::cid::opt_cid_as_string"
    )]
    pub cid: Option<CidV1>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    pub likes: Vec<LikeView>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetRepostedByOutput {
    pub uri: AtUri,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "atproto_core::cid::opt_cid_as_string"
    )]
    pub cid: Option<CidV1>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    pub reposted_by: Vec<ProfileView>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetQuotesOutput {
    pub uri: AtUri,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "atproto_core::cid::opt_cid_as_string"
    )]
    pub cid: Option<CidV1>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    pub posts: Vec<PostView>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetFeedGeneratorOutput {
    pub view: GeneratorView,
    pub is_online: bool,
    pub is_valid: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetFeedGeneratorsOutput {
    pub feeds: Vec<GeneratorView>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetActorFeedsOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    pub feeds: Vec<GeneratorView>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetSuggestedFeedsOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    pub feeds: Vec<GeneratorView>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchPostsParams {
    pub q: String,
    pub sort: Option<String>,
    pub since: Option<String>,
    pub until: Option<String>,
    pub mentions: Option<String>,
    pub author: Option<String>,
    pub lang: Option<String>,
    pub domain: Option<String>,
    pub url: Option<String>,
    pub tags: Vec<String>,
    pub limit: Option<u32>,
    pub cursor: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchPostsOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hits_total: Option<u64>,
    pub posts: Vec<PostView>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetProfilesOutput {
    pub profiles: Vec<ProfileViewDetailed>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchActorsOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    pub actors: Vec<ProfileView>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchActorsTypeaheadOutput {
    pub actors: Vec<ProfileViewBasic>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetSuggestionsOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    pub actors: Vec<ProfileView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rec_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotDeclarationView {
    pub uri: AtUri,
    #[serde(with = "atproto_core::cid::cid_as_string")]
    pub cid: CidV1,
    pub did: Did,
    pub declaration: BotDeclaration,
    pub indexed_at: Datetime,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetBotDeclarationOutput {
    pub declaration: BotDeclarationView,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetFollowsOutput {
    pub subject: ProfileView,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    pub follows: Vec<ProfileView>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetFollowersOutput {
    pub subject: ProfileView,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    pub followers: Vec<ProfileView>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetKnownFollowersOutput {
    pub subject: ProfileView,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    pub followers: Vec<ProfileView>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetBlocksOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    pub blocks: Vec<ProfileView>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetMutesOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    pub mutes: Vec<ProfileView>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetListsOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    pub lists: Vec<ListView>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetListOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    pub list: ListView,
    pub items: Vec<ListItemView>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetListBlocksOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    pub lists: Vec<ListView>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetListMutesOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    pub lists: Vec<ListView>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetRelationshipsOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<Did>,
    pub relationships: Vec<RelationshipResult>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetStarterPackOutput {
    pub starter_pack: StarterPackView,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetStarterPacksOutput {
    pub starter_packs: Vec<StarterPackViewBasic>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetActorStarterPacksOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    pub starter_packs: Vec<StarterPackViewBasic>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchStarterPacksOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    pub starter_packs: Vec<StarterPackViewBasic>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetSuggestedFollowsByActorOutput {
    pub suggestions: Vec<ProfileView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_fallback: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rec_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MuteActorInput {
    pub actor: AtIdentifier,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub only_reposts: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub only_quoteposts: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MuteActorListInput {
    pub list: AtUri,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MuteThreadInput {
    pub root: AtUri,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "$type")]
pub enum LabelerServiceViewUnion {
    #[serde(rename = "app.bsky.labeler.defs#labelerView")]
    LabelerView(Box<LabelerView>),
    #[serde(rename = "app.bsky.labeler.defs#labelerViewDetailed")]
    LabelerViewDetailed(Box<LabelerViewDetailed>),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetLabelerServicesOutput {
    pub views: Vec<LabelerServiceViewUnion>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetGroupedNotificationsOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    pub notifications: Vec<GroupedNotification>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seen_at: Option<Datetime>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateDraftInput {
    pub draft: Draft,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateDraftOutput {
    pub id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DraftWithId {
    pub id: String,
    pub draft: Draft,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateDraftInput {
    pub draft: DraftWithId,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteDraftInput {
    pub id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetPopularFeedGeneratorsOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    pub feeds: Vec<GeneratorView>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetTrendingTopicsOutput {
    pub topics: Vec<TrendingTopic>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested: Option<Vec<TrendingTopic>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaggedSuggestion {
    pub tag: String,
    pub subject_type: String,
    pub subject: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetTaggedSuggestionsOutput {
    pub suggestions: Vec<TaggedSuggestion>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OzoneModerationDetail {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_status: Option<SubjectStatusView>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OzoneRepoView {
    pub did: Did,
    pub handle: Handle,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    pub related_records: Vec<serde_json::Value>,
    pub indexed_at: Datetime,
    pub moderation: OzoneModerationDetail,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invites_disabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invite_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deactivated_at: Option<Datetime>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OzoneRepoViewDetail {
    pub did: Did,
    pub handle: Handle,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    pub related_records: Vec<serde_json::Value>,
    pub indexed_at: Datetime,
    pub moderation: OzoneModerationDetail,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<Vec<atproto_core::lexicon::com_atproto::label::Label>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invites_disabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invite_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email_confirmed_at: Option<Datetime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deactivated_at: Option<Datetime>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OzoneRecordViewDetail {
    pub uri: AtUri,
    #[serde(with = "atproto_core::cid::cid_as_string")]
    pub cid: CidV1,
    pub value: serde_json::Value,
    pub blobs: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<Vec<atproto_core::lexicon::com_atproto::label::Label>>,
    pub indexed_at: Datetime,
    pub moderation: OzoneModerationDetail,
    pub repo: OzoneRepoView,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OzoneSearchReposOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    pub repos: Vec<OzoneRepoView>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OzoneQueryEventsParams {
    pub subject: Option<String>,
    pub types: Vec<String>,
    pub created_by: Option<Did>,
    pub sort_direction: Option<String>,
    pub has_comment: Option<bool>,
    pub limit: Option<u32>,
    pub cursor: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OzoneQueryStatusesParams {
    pub subject: Option<String>,
    pub review_state: Option<SubjectReviewState>,
    pub takendown: Option<bool>,
    pub appealed: Option<bool>,
    pub tags: Vec<String>,
    pub exclude_tags: Vec<String>,
    pub min_priority_score: Option<u32>,
    pub only_muted: Option<bool>,
    pub limit: Option<u32>,
    pub cursor: Option<String>,
}

// ---------------------------------------------------------------------------
// AtProtoClient: Typed XRPC Transport + Single-Retry ExpiredToken Refresh
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct RawXrpcHttpResponse {
    status: u16,
    content_type: Option<String>,
    repo_rev: Option<String>,
    content_labelers: Vec<String>,
    body: Vec<u8>,
}

/// Typed async AT Protocol & Bluesky XRPC client built on `HttpClient`.
#[derive(Clone)]
pub struct AtProtoClient {
    http_client: HttpClient,
    base_url_override: Option<String>,
    session: Arc<RwLock<Option<AtProtoSessionState>>>,
    refresh_lock: Arc<tokio::sync::Mutex<()>>,
    default_options: Arc<RwLock<AtProtoRequestOptions>>,
}

impl AtProtoClient {
    pub fn new(http_client: HttpClient) -> Self {
        Self::with_base_url(http_client, None)
    }

    pub fn with_base_url(http_client: HttpClient, base_url_override: Option<String>) -> Self {
        let normalized_override = base_url_override
            .map(|u| u.trim().to_string())
            .filter(|u| !u.is_empty())
            .map(|u| ClientConfig::normalize_url(&u));
        Self {
            http_client,
            base_url_override: normalized_override,
            session: Arc::new(RwLock::new(None)),
            refresh_lock: Arc::new(tokio::sync::Mutex::new(())),
            default_options: Arc::new(RwLock::new(AtProtoRequestOptions::default())),
        }
    }

    pub(crate) fn with_shared_state(
        http_client: HttpClient,
        base_url_override: Option<String>,
        session: Arc<RwLock<Option<AtProtoSessionState>>>,
        refresh_lock: Arc<tokio::sync::Mutex<()>>,
        default_options: AtProtoRequestOptions,
    ) -> Self {
        let normalized_override = base_url_override
            .map(|u| u.trim().to_string())
            .filter(|u| !u.is_empty())
            .map(|u| ClientConfig::normalize_url(&u));
        Self {
            http_client,
            base_url_override: normalized_override,
            session,
            refresh_lock,
            default_options: Arc::new(RwLock::new(default_options)),
        }
    }

    pub fn base_url(&self) -> String {
        resolve_atproto_base_url(
            self.base_url_override.as_deref(),
            &self.http_client.base_url,
        )
    }

    pub fn http_client(&self) -> &HttpClient {
        &self.http_client
    }

    pub fn session(&self) -> Option<AtProtoSessionState> {
        self.session.read().clone()
    }

    pub fn set_session(&self, session: Option<AtProtoSessionState>) {
        *self.session.write() = session;
    }

    pub fn last_repo_rev(&self) -> Option<String> {
        self.session
            .read()
            .as_ref()
            .and_then(|s| s.last_repo_rev.clone())
    }

    pub fn default_options(&self) -> AtProtoRequestOptions {
        self.default_options.read().clone()
    }

    pub fn set_default_options(&self, opts: AtProtoRequestOptions) {
        *self.default_options.write() = opts;
    }

    fn record_repo_rev(&self, rev: Option<&str>) {
        let Some(rev_str) = rev.map(str::trim).filter(|s| !s.is_empty()) else {
            return;
        };
        if let Some(sess) = self.session.write().as_mut() {
            sess.last_repo_rev = Some(rev_str.to_string());
        }
    }
}

fn build_query_string(params: &[(String, String)]) -> String {
    if params.is_empty() {
        return String::new();
    }
    let mut out = String::from("?");
    for (idx, (k, v)) in params.iter().enumerate() {
        if idx > 0 {
            out.push('&');
        }
        out.push_str(&percent_encode_rfc3986(k));
        out.push('=');
        out.push_str(&percent_encode_rfc3986(v));
    }
    out
}

fn push_opt_param(params: &mut Vec<(String, String)>, key: &str, val: Option<&str>) {
    if let Some(v) = val.map(str::trim).filter(|s| !s.is_empty()) {
        params.push((key.to_string(), v.to_string()));
    }
}

fn build_auth_and_option_headers(
    auth: &AtProtoAuth,
    opts: &AtProtoRequestOptions,
) -> Result<Vec<(HeaderName, HeaderValue)>, AtProtoApiError> {
    let mut headers: Vec<(HeaderName, HeaderValue)> = Vec::new();
    let mut actor_id_from_auth: Option<&str> = None;

    match auth {
        AtProtoAuth::Anonymous => {}
        AtProtoAuth::AccessJwt(tok)
        | AtProtoAuth::RefreshJwt(tok)
        | AtProtoAuth::ServiceAuthJwt(tok)
        | AtProtoAuth::HumanBearer(tok) => {
            let clean = validate_xrpc_header_value("Authorization", tok)?;
            let bearer = HeaderValue::from_str(&format!(
                "Bearer {}",
                clean.to_str().map_err(|_| {
                    AtProtoApiError::InvalidInput("Invalid Authorization token UTF-8".to_string())
                })?
            ))
            .map_err(|e| AtProtoApiError::InvalidInput(format!("Invalid Bearer header: {e}")))?;
            headers.push((AUTHORIZATION, bearer));
        }
        AtProtoAuth::AdminBasic { username, password } => {
            let _ = validate_xrpc_header_value("Authorization(username)", username)?;
            let _ = validate_xrpc_header_value("Authorization(password)", password)?;
            let encoded = base64::engine::general_purpose::STANDARD
                .encode(format!("{username}:{password}").as_bytes());
            let basic = HeaderValue::from_str(&format!("Basic {encoded}"))
                .map_err(|e| AtProtoApiError::InvalidInput(format!("Invalid Basic header: {e}")))?;
            headers.push((AUTHORIZATION, basic));
        }
        AtProtoAuth::ActAsOwnedActor {
            human_token,
            actor_id,
        } => {
            let clean = validate_xrpc_header_value("Authorization", human_token)?;
            let bearer = HeaderValue::from_str(&format!(
                "Bearer {}",
                clean.to_str().map_err(|_| {
                    AtProtoApiError::InvalidInput("Invalid Authorization token UTF-8".to_string())
                })?
            ))
            .map_err(|e| AtProtoApiError::InvalidInput(format!("Invalid Bearer header: {e}")))?;
            headers.push((AUTHORIZATION, bearer));
            actor_id_from_auth = Some(actor_id.as_str());
        }
        AtProtoAuth::DirectBotToken {
            bot_token,
            actor_id,
        } => {
            let clean = validate_xrpc_header_value("Authorization", bot_token)?;
            let bot_hdr = HeaderValue::from_str(&format!(
                "Bot {}",
                clean.to_str().map_err(|_| {
                    AtProtoApiError::InvalidInput("Invalid Bot token UTF-8".to_string())
                })?
            ))
            .map_err(|e| AtProtoApiError::InvalidInput(format!("Invalid Bot header: {e}")))?;
            headers.push((AUTHORIZATION, bot_hdr));
            actor_id_from_auth = actor_id.as_deref();
        }
    }

    if let Some(raw_actor) = opts.act_as_actor_id.as_deref().or(actor_id_from_auth) {
        let normalized = validate_and_normalize_actor_id(raw_actor).map_err(|msg| {
            AtProtoApiError::InvalidInput(format!("Invalid {HEADER_COMMUNITY_ACTOR_ID}: {msg}"))
        })?;
        let hv = validate_xrpc_header_value(HEADER_COMMUNITY_ACTOR_ID, normalized)?;
        headers.push((HeaderName::from_static("x-community-actor-id"), hv));
    }

    if let Some(proxy_raw) = opts.atproto_proxy.as_deref() {
        let validated = validate_atproto_proxy(proxy_raw)?;
        let hv = validate_xrpc_header_value(HEADER_ATPROTO_PROXY, &validated)?;
        headers.push((HeaderName::from_static(HEADER_ATPROTO_PROXY), hv));
    }

    if let Some(labelers) = opts.accept_labelers.as_ref() {
        let formatted = format_accept_labelers(labelers)?;
        let hv = if formatted.is_empty() {
            HeaderValue::from_static("")
        } else {
            validate_xrpc_header_value(HEADER_ATPROTO_ACCEPT_LABELERS, &formatted)?
        };
        headers.push((HeaderName::from_static(HEADER_ATPROTO_ACCEPT_LABELERS), hv));
    }

    Ok(headers)
}

impl AtProtoClient {
    fn resolve_effective_auth(
        &self,
        explicit: Option<&AtProtoAuth>,
    ) -> (AtProtoAuth, bool, Option<Did>) {
        if let Some(a) = explicit {
            let managed_did = match a {
                AtProtoAuth::AccessJwt(tok) => self
                    .session
                    .read()
                    .as_ref()
                    .filter(|s| !s.refresh_jwt.is_empty() && s.access_jwt == *tok)
                    .map(|s| s.did.clone()),
                _ => None,
            };
            let uses_managed = managed_did.is_some();
            return (a.clone(), uses_managed, managed_did);
        }
        if let Some(sess) = self.session.read().as_ref() {
            let uses_managed = !sess.refresh_jwt.is_empty();
            return (
                AtProtoAuth::AccessJwt(sess.access_jwt.clone()),
                uses_managed,
                uses_managed.then(|| sess.did.clone()),
            );
        }
        (AtProtoAuth::Anonymous, false, None)
    }

    fn resolve_effective_options(&self, explicit: Option<&AtProtoRequestOptions>) -> AtProtoRequestOptions {
        let defaults = self.default_options.read().clone();
        match explicit {
            None => defaults,
            Some(over) => AtProtoRequestOptions {
                atproto_proxy: over.atproto_proxy.clone().or(defaults.atproto_proxy),
                accept_labelers: over.accept_labelers.clone().or(defaults.accept_labelers),
                act_as_actor_id: over.act_as_actor_id.clone().or(defaults.act_as_actor_id),
            },
        }
    }

    async fn send_raw_once(
        &self,
        method: Method,
        url: String,
        headers: Vec<(HeaderName, HeaderValue)>,
        content_type: Option<HeaderValue>,
        body_bytes: Option<Vec<u8>>,
    ) -> Result<RawXrpcHttpResponse, AtProtoApiError> {
        let client = self.http_client.client.clone();
        let fut = async move {
            let mut req = client.request(method, &url);
            for (k, v) in headers {
                req = req.header(k, v);
            }
            if let Some(ct) = content_type {
                req = req.header(CONTENT_TYPE, ct);
            }
            if let Some(bytes) = body_bytes {
                req = req.body(bytes);
            }
            match req.send().await {
                Ok(mut resp) => {
                    let status = resp.status().as_u16();
                    let ct = resp
                        .headers()
                        .get(CONTENT_TYPE)
                        .and_then(|v| v.to_str().ok())
                        .map(|s| s.to_string());
                    let repo_rev = resp
                        .headers()
                        .get(HEADER_ATPROTO_REPO_REV)
                        .and_then(|v| v.to_str().ok())
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty());
                    let content_labelers = resp
                        .headers()
                        .get_all(HEADER_ATPROTO_CONTENT_LABELERS)
                        .iter()
                        .filter_map(|v| v.to_str().ok())
                        .flat_map(|s| s.split(','))
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect();
                    if resp
                        .content_length()
                        .is_some_and(|len| len > MAX_XRPC_RESPONSE_BYTES as u64)
                    {
                        return Ok(Err(AtProtoApiError::Serialization(format!(
                            "XRPC response body exceeds maximum {MAX_XRPC_RESPONSE_BYTES} bytes"
                        ))));
                    }
                    let mut body = Vec::new();
                    loop {
                        match resp.chunk().await {
                            Ok(Some(chunk)) => {
                                if body.len().saturating_add(chunk.len()) > MAX_XRPC_RESPONSE_BYTES
                                {
                                    return Ok(Err(AtProtoApiError::Serialization(format!(
                                        "XRPC response body exceeds maximum {MAX_XRPC_RESPONSE_BYTES} bytes"
                                    ))));
                                }
                                body.extend_from_slice(&chunk);
                            }
                            Ok(None) => break,
                            Err(e) => {
                                return Ok(Err(AtProtoApiError::Transport {
                                    message: e.to_string(),
                                    is_timeout: e.is_timeout(),
                                    is_connect: e.is_connect(),
                                }));
                            }
                        }
                    }
                    Ok(Ok(RawXrpcHttpResponse {
                        status,
                        content_type: ct,
                        repo_rev,
                        content_labelers,
                        body,
                    }))
                }
                Err(e) => Ok(Err(AtProtoApiError::Transport {
                    message: e.to_string(),
                    is_timeout: e.is_timeout(),
                    is_connect: e.is_connect(),
                })),
            }
        };

        match self.http_client.run_on_tokio(fut).await {
            Ok(inner) => inner,
            Err(HttpClientError::Proxy(m)) => Err(AtProtoApiError::Proxy(m)),
            Err(e) => Err(AtProtoApiError::Transport {
                message: e.to_string(),
                is_timeout: false,
                is_connect: false,
            }),
        }
    }
}

impl AtProtoClient {
    async fn refresh_managed_session_once(
        &self,
        failed_access_jwt: &str,
        expected_did: Option<&Did>,
    ) -> Result<String, AtProtoApiError> {
        let _guard = self.refresh_lock.lock().await;
        // Double-check if another concurrent request for the SAME DID already refreshed,
        // or if the active account switched before we acquired the refresh lock.
        let (original_did, original_refresh_jwt) = {
            let current = self.session.read();
            let Some(sess) = current.as_ref() else {
                return Err(AtProtoApiError::Xrpc {
                    status: 401,
                    error: "ExpiredToken".to_string(),
                    message: "No active session available to refresh".to_string(),
                });
            };
            if expected_did.is_some_and(|did| &sess.did != did) {
                return Err(AtProtoApiError::Xrpc {
                    status: 401,
                    error: "SessionChanged".to_string(),
                    message: "Active ATProto session changed before token refresh".to_string(),
                });
            }
            if sess.access_jwt != failed_access_jwt && !sess.access_jwt.is_empty() {
                return Ok(sess.access_jwt.clone());
            }
            if sess.refresh_jwt.is_empty() {
                return Err(AtProtoApiError::Xrpc {
                    status: 401,
                    error: "ExpiredToken".to_string(),
                    message: "Missing refreshJwt for expired session".to_string(),
                });
            }
            (sess.did.clone(), sess.refresh_jwt.clone())
        };

        let url = format!("{}/xrpc/com.atproto.server.refreshSession", self.base_url());
        let headers = build_auth_and_option_headers(
            &AtProtoAuth::RefreshJwt(original_refresh_jwt.clone()),
            &AtProtoRequestOptions::default(),
        )?;
        let raw = self
            .send_raw_once(Method::POST, url, headers, None, None)
            .await?;
        if !(200..300).contains(&raw.status) {
            let body_text = String::from_utf8_lossy(&raw.body);
            return Err(classify_xrpc_non_success(
                raw.status,
                raw.content_type.as_deref(),
                &body_text,
            ));
        }
        let refreshed: RefreshSessionOutput = serde_json::from_slice(&raw.body).map_err(|e| {
            AtProtoApiError::Serialization(format!("Invalid refreshSession JSON response: {e}"))
        })?;
        let new_access = refreshed.access_jwt.clone();
        {
            let mut guard = self.session.write();
            let still_matches = guard.as_ref().is_some_and(|sess| {
                sess.did == original_did
                    && sess.access_jwt == failed_access_jwt
                    && sess.refresh_jwt == original_refresh_jwt
            });
            if !still_matches {
                return Err(AtProtoApiError::Xrpc {
                    status: 401,
                    error: "SessionChanged".to_string(),
                    message: "Active ATProto session changed during token refresh".to_string(),
                });
            }
            if let Some(sess) = guard.as_mut() {
                sess.access_jwt = refreshed.access_jwt;
                sess.refresh_jwt = refreshed.refresh_jwt;
                sess.handle = refreshed.handle;
                sess.did = refreshed.did;
                if refreshed.active.is_some() {
                    sess.active = refreshed.active;
                }
                if refreshed.status.is_some() {
                    sess.status = refreshed.status;
                }
            }
        }
        Ok(new_access)
    }

    async fn send_xrpc_raw(
        &self,
        method: Method,
        nsid: &str,
        params: &[(String, String)],
        content_type: Option<HeaderValue>,
        body_bytes: Option<Vec<u8>>,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<RawXrpcHttpResponse, AtProtoApiError> {
        let valid_nsid = validate_xrpc_nsid(nsid)?;
        let url = format!(
            "{}/xrpc/{}{}",
            self.base_url(),
            valid_nsid.as_str(),
            build_query_string(params)
        );
        let (effective_auth, uses_managed_session, managed_did) = self.resolve_effective_auth(auth);
        let effective_opts = self.resolve_effective_options(opts);
        let headers = build_auth_and_option_headers(&effective_auth, &effective_opts)?;

        let raw = self
            .send_raw_once(
                method.clone(),
                url.clone(),
                headers,
                content_type.clone(),
                body_bytes.clone(),
            )
            .await?;

        if (200..300).contains(&raw.status) {
            if let Some(rev) = raw.repo_rev.as_deref() {
                self.record_repo_rev(Some(rev));
            }
            return Ok(raw);
        }

        let body_text = String::from_utf8_lossy(&raw.body);
        let first_err =
            classify_xrpc_non_success(raw.status, raw.content_type.as_deref(), &body_text);

        // Single-retry ExpiredToken auto-refresh (strictly at most ONCE; never for refreshSession itself).
        if uses_managed_session
            && first_err.is_expired_token()
            && valid_nsid.as_str() != "com.atproto.server.refreshSession"
            && valid_nsid.as_str() != "com.atproto.server.deleteSession"
        {
            if let AtProtoAuth::AccessJwt(failed_tok) = effective_auth {
                let new_access = self
                    .refresh_managed_session_once(&failed_tok, managed_did.as_ref())
                    .await?;
                let retry_headers = build_auth_and_option_headers(
                    &AtProtoAuth::AccessJwt(new_access),
                    &effective_opts,
                )?;
                let retry_raw = self
                    .send_raw_once(method, url, retry_headers, content_type, body_bytes)
                    .await?;
                if (200..300).contains(&retry_raw.status) {
                    if let Some(rev) = retry_raw.repo_rev.as_deref() {
                        self.record_repo_rev(Some(rev));
                    }
                    return Ok(retry_raw);
                }
                let retry_body = String::from_utf8_lossy(&retry_raw.body);
                return Err(classify_xrpc_non_success(
                    retry_raw.status,
                    retry_raw.content_type.as_deref(),
                    &retry_body,
                ));
            }
        }

        Err(first_err)
    }

    pub async fn xrpc_query<R: DeserializeOwned + Send + 'static>(
        &self,
        nsid: &str,
        params: &[(String, String)],
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<R>, AtProtoApiError> {
        let raw = self
            .send_xrpc_raw(Method::GET, nsid, params, None, None, auth, opts)
            .await?;
        let data: R = serde_json::from_slice(&raw.body).map_err(|e| {
            AtProtoApiError::Serialization(format!("Invalid JSON response for {nsid}: {e}"))
        })?;
        Ok(XrpcResponse {
            data,
            repo_rev: raw.repo_rev,
            content_labelers: raw.content_labelers,
        })
    }

    pub async fn xrpc_procedure<B: Serialize + ?Sized, R: DeserializeOwned + Send + 'static>(
        &self,
        nsid: &str,
        body: Option<&B>,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<R>, AtProtoApiError> {
        let (ct, bytes) = match body {
            Some(b) => {
                let serialized = serde_json::to_vec(b).map_err(|e| {
                    AtProtoApiError::Serialization(format!("Serialize request {nsid}: {e}"))
                })?;
                (Some(HeaderValue::from_static("application/json")), Some(serialized))
            }
            None => (None, None),
        };
        let raw = self
            .send_xrpc_raw(Method::POST, nsid, &[], ct, bytes, auth, opts)
            .await?;
        let data: R = serde_json::from_slice(&raw.body).map_err(|e| {
            AtProtoApiError::Serialization(format!("Invalid JSON response for {nsid}: {e}"))
        })?;
        Ok(XrpcResponse {
            data,
            repo_rev: raw.repo_rev,
            content_labelers: raw.content_labelers,
        })
    }

    pub async fn xrpc_procedure_empty<B: Serialize + ?Sized>(
        &self,
        nsid: &str,
        body: Option<&B>,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<()>, AtProtoApiError> {
        let (ct, bytes) = match body {
            Some(b) => {
                let serialized = serde_json::to_vec(b).map_err(|e| {
                    AtProtoApiError::Serialization(format!("Serialize request {nsid}: {e}"))
                })?;
                (Some(HeaderValue::from_static("application/json")), Some(serialized))
            }
            None => (None, None),
        };
        let raw = self
            .send_xrpc_raw(Method::POST, nsid, &[], ct, bytes, auth, opts)
            .await?;
        Ok(XrpcResponse {
            data: (),
            repo_rev: raw.repo_rev,
            content_labelers: raw.content_labelers,
        })
    }

    pub async fn xrpc_query_bytes(
        &self,
        nsid: &str,
        params: &[(String, String)],
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<(String, Vec<u8>)>, AtProtoApiError> {
        let raw = self
            .send_xrpc_raw(Method::GET, nsid, params, None, None, auth, opts)
            .await?;
        let mime = raw
            .content_type
            .unwrap_or_else(|| "application/octet-stream".to_string());
        Ok(XrpcResponse {
            data: (mime, raw.body),
            repo_rev: raw.repo_rev,
            content_labelers: raw.content_labelers,
        })
    }

    pub async fn xrpc_procedure_bytes<R: DeserializeOwned + Send + 'static>(
        &self,
        nsid: &str,
        content_type: &str,
        bytes: Vec<u8>,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<R>, AtProtoApiError> {
        let ct = validate_xrpc_header_value("Content-Type", content_type)?;
        let raw = self
            .send_xrpc_raw(Method::POST, nsid, &[], Some(ct), Some(bytes), auth, opts)
            .await?;
        let data: R = serde_json::from_slice(&raw.body).map_err(|e| {
            AtProtoApiError::Serialization(format!("Invalid JSON response for {nsid}: {e}"))
        })?;
        Ok(XrpcResponse {
            data,
            repo_rev: raw.repo_rev,
            content_labelers: raw.content_labelers,
        })
    }

    pub async fn xrpc_procedure_bytes_empty(
        &self,
        nsid: &str,
        content_type: &str,
        bytes: Vec<u8>,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<()>, AtProtoApiError> {
        let ct = validate_xrpc_header_value("Content-Type", content_type)?;
        let raw = self
            .send_xrpc_raw(Method::POST, nsid, &[], Some(ct), Some(bytes), auth, opts)
            .await?;
        Ok(XrpcResponse {
            data: (),
            repo_rev: raw.repo_rev,
            content_labelers: raw.content_labelers,
        })
    }
}

// ---------------------------------------------------------------------------
// Well-Known, Health & PDS Server Endpoints (20 methods)
// ---------------------------------------------------------------------------

impl AtProtoClient {
    async fn get_plain_path(&self, path: &str) -> Result<RawXrpcHttpResponse, AtProtoApiError> {
        let url = format!("{}{}", self.base_url(), path);
        let raw = self
            .send_raw_once(Method::GET, url, Vec::new(), None, None)
            .await?;
        if (200..300).contains(&raw.status) {
            Ok(raw)
        } else {
            let body_text = String::from_utf8_lossy(&raw.body);
            Err(classify_xrpc_non_success(
                raw.status,
                raw.content_type.as_deref(),
                &body_text,
            ))
        }
    }

    pub async fn get_well_known_did_json(&self) -> Result<DidDocument, AtProtoApiError> {
        let raw = self.get_plain_path("/.well-known/did.json").await?;
        serde_json::from_slice(&raw.body)
            .map_err(|e| AtProtoApiError::Serialization(format!("Invalid did.json: {e}")))
    }

    pub async fn get_well_known_ozone_metadata(&self) -> Result<OzoneMetadataDto, AtProtoApiError> {
        let raw = self.get_plain_path("/.well-known/ozone-metadata.json").await?;
        serde_json::from_slice(&raw.body).map_err(|e| {
            AtProtoApiError::Serialization(format!("Invalid ozone-metadata.json: {e}"))
        })
    }

    pub async fn get_well_known_atproto_did(&self) -> Result<Did, AtProtoApiError> {
        let raw = self.get_plain_path("/.well-known/atproto-did").await?;
        let text = String::from_utf8(raw.body)
            .map_err(|e| AtProtoApiError::Serialization(format!("Invalid UTF-8 atproto-did: {e}")))?;
        Did::parse(text.trim())
            .map_err(|e| AtProtoApiError::Serialization(format!("Invalid DID in atproto-did: {e}")))
    }

    pub async fn health(&self) -> Result<XrpcHealthOutput, AtProtoApiError> {
        let raw = self.get_plain_path("/xrpc/_health").await?;
        serde_json::from_slice(&raw.body)
            .map_err(|e| AtProtoApiError::Serialization(format!("Invalid /xrpc/_health JSON: {e}")))
    }

    pub async fn describe_server(&self) -> Result<XrpcResponse<DescribeServerOutput>, AtProtoApiError> {
        self.xrpc_query(
            "com.atproto.server.describeServer",
            &[],
            Some(&AtProtoAuth::Anonymous),
            None,
        )
        .await
    }

    /// Executes `com.atproto.server.createAccount` without mutating `self.session`.
    pub async fn create_account_detached(
        &self,
        input: &CreateAccountInput,
    ) -> Result<(XrpcResponse<CreateAccountOutput>, AtProtoSessionState), AtProtoApiError> {
        let resp: XrpcResponse<CreateAccountOutput> = self
            .xrpc_procedure(
                "com.atproto.server.createAccount",
                Some(input),
                Some(&AtProtoAuth::Anonymous),
                None,
            )
            .await?;
        let sess = AtProtoSessionState {
            did: resp.data.did.clone(),
            handle: resp.data.handle.clone(),
            access_jwt: resp.data.access_jwt.clone(),
            refresh_jwt: resp.data.refresh_jwt.clone(),
            pds_url: self.base_url(),
            active: Some(true),
            status: None,
            last_repo_rev: resp.repo_rev.clone(),
            is_app_password: false,
        };
        Ok((resp, sess))
    }

    pub async fn create_account(
        &self,
        input: &CreateAccountInput,
    ) -> Result<XrpcResponse<CreateAccountOutput>, AtProtoApiError> {
        let (resp, sess) = self.create_account_detached(input).await?;
        self.set_session(Some(sess));
        Ok(resp)
    }

    /// Executes `com.atproto.server.createSession` without mutating `self.session`.
    pub async fn create_session_detached(
        &self,
        input: &CreateSessionInput,
    ) -> Result<(XrpcResponse<CreateSessionOutput>, AtProtoSessionState), AtProtoApiError> {
        let resp: XrpcResponse<CreateSessionOutput> = self
            .xrpc_procedure(
                "com.atproto.server.createSession",
                Some(input),
                Some(&AtProtoAuth::Anonymous),
                None,
            )
            .await?;
        let is_app_pass = input.password.len() == 19
            && input.password.as_bytes().get(4) == Some(&b'-')
            && input.password.as_bytes().get(9) == Some(&b'-')
            && input.password.as_bytes().get(14) == Some(&b'-');
        let sess = AtProtoSessionState {
            did: resp.data.did.clone(),
            handle: resp.data.handle.clone(),
            access_jwt: resp.data.access_jwt.clone(),
            refresh_jwt: resp.data.refresh_jwt.clone(),
            pds_url: self.base_url(),
            active: resp.data.active,
            status: resp.data.status,
            last_repo_rev: resp.repo_rev.clone(),
            is_app_password: is_app_pass,
        };
        Ok((resp, sess))
    }

    pub async fn create_session(
        &self,
        input: &CreateSessionInput,
    ) -> Result<XrpcResponse<CreateSessionOutput>, AtProtoApiError> {
        let (resp, sess) = self.create_session_detached(input).await?;
        self.set_session(Some(sess));
        Ok(resp)
    }

    pub async fn refresh_session(
        &self,
        refresh_jwt: &str,
    ) -> Result<XrpcResponse<RefreshSessionOutput>, AtProtoApiError> {
        let original_did = self
            .session
            .read()
            .as_ref()
            .filter(|s| s.refresh_jwt == refresh_jwt)
            .map(|s| s.did.clone());
        let auth = AtProtoAuth::RefreshJwt(refresh_jwt.to_string());
        let resp: XrpcResponse<RefreshSessionOutput> = self
            .xrpc_procedure::<serde_json::Value, RefreshSessionOutput>(
                "com.atproto.server.refreshSession",
                None,
                Some(&auth),
                None,
            )
            .await?;
        if let Some(sess) = self.session.write().as_mut() {
            let matches_origin = sess.refresh_jwt == refresh_jwt
                && original_did.as_ref().is_some_and(|did| &sess.did == did);
            if matches_origin {
                sess.access_jwt = resp.data.access_jwt.clone();
                sess.refresh_jwt = resp.data.refresh_jwt.clone();
                sess.handle = resp.data.handle.clone();
                sess.did = resp.data.did.clone();
                if resp.data.active.is_some() {
                    sess.active = resp.data.active;
                }
                if resp.data.status.is_some() {
                    sess.status = resp.data.status;
                }
            }
        }
        Ok(resp)
    }

    pub async fn get_session(
        &self,
        auth: Option<&AtProtoAuth>,
    ) -> Result<XrpcResponse<GetSessionOutput>, AtProtoApiError> {
        self.xrpc_query("com.atproto.server.getSession", &[], auth, None)
            .await
    }

    pub async fn delete_session(&self, refresh_jwt: &str) -> Result<XrpcResponse<()>, AtProtoApiError> {
        let original_did = self
            .session
            .read()
            .as_ref()
            .filter(|s| s.refresh_jwt == refresh_jwt)
            .map(|s| s.did.clone());
        let auth = AtProtoAuth::RefreshJwt(refresh_jwt.to_string());
        let resp = self
            .xrpc_procedure_empty::<serde_json::Value>(
                "com.atproto.server.deleteSession",
                None,
                Some(&auth),
                None,
            )
            .await?;
        let mut guard = self.session.write();
        if guard.as_ref().is_some_and(|s| {
            s.refresh_jwt == refresh_jwt && original_did.as_ref().is_some_and(|d| &s.did == d)
        }) {
            *guard = None;
        }
        Ok(resp)
    }

    pub async fn create_app_password(
        &self,
        input: &CreateAppPasswordInput,
        auth: Option<&AtProtoAuth>,
    ) -> Result<XrpcResponse<AppPassword>, AtProtoApiError> {
        self.xrpc_procedure("com.atproto.server.createAppPassword", Some(input), auth, None)
            .await
    }

    pub async fn list_app_passwords(
        &self,
        auth: Option<&AtProtoAuth>,
    ) -> Result<XrpcResponse<ListAppPasswordsOutput>, AtProtoApiError> {
        self.xrpc_query("com.atproto.server.listAppPasswords", &[], auth, None)
            .await
    }

    pub async fn revoke_app_password(
        &self,
        input: &RevokeAppPasswordInput,
        auth: Option<&AtProtoAuth>,
    ) -> Result<XrpcResponse<()>, AtProtoApiError> {
        self.xrpc_procedure_empty("com.atproto.server.revokeAppPassword", Some(input), auth, None)
            .await
    }

    pub async fn get_service_auth(
        &self,
        aud: &Did,
        exp: Option<i64>,
        lxm: Option<&str>,
        auth: Option<&AtProtoAuth>,
    ) -> Result<XrpcResponse<GetServiceAuthOutput>, AtProtoApiError> {
        let mut params = vec![("aud".to_string(), aud.as_str().to_string())];
        if let Some(e) = exp {
            params.push(("exp".to_string(), e.to_string()));
        }
        if let Some(method_nsid) = lxm {
            let valid = validate_xrpc_nsid(method_nsid)?;
            params.push(("lxm".to_string(), valid.as_str().to_string()));
        }
        self.xrpc_query("com.atproto.server.getServiceAuth", &params, auth, None)
            .await
    }

    pub async fn check_account_status(
        &self,
        auth: Option<&AtProtoAuth>,
    ) -> Result<XrpcResponse<CheckAccountStatusOutput>, AtProtoApiError> {
        self.xrpc_query("com.atproto.server.checkAccountStatus", &[], auth, None)
            .await
    }

    pub async fn activate_account(
        &self,
        auth: Option<&AtProtoAuth>,
    ) -> Result<XrpcResponse<()>, AtProtoApiError> {
        self.xrpc_procedure_empty::<serde_json::Value>(
            "com.atproto.server.activateAccount",
            None,
            auth,
            None,
        )
        .await
    }

    pub async fn deactivate_account(
        &self,
        auth: Option<&AtProtoAuth>,
    ) -> Result<XrpcResponse<()>, AtProtoApiError> {
        self.xrpc_procedure_empty::<serde_json::Value>(
            "com.atproto.server.deactivateAccount",
            None,
            auth,
            None,
        )
        .await
    }

    pub async fn delete_account(
        &self,
        input: &ServerDeleteAccountInput,
        auth: Option<&AtProtoAuth>,
    ) -> Result<XrpcResponse<()>, AtProtoApiError> {
        self.xrpc_procedure_empty("com.atproto.server.deleteAccount", Some(input), auth, None)
            .await
    }

    pub async fn create_invite_code(
        &self,
        input: &CreateInviteCodeInput,
        auth: &AtProtoAuth,
    ) -> Result<XrpcResponse<CreateInviteCodeOutput>, AtProtoApiError> {
        self.xrpc_procedure("com.atproto.server.createInviteCode", Some(input), Some(auth), None)
            .await
    }

    pub async fn get_account_invite_codes(
        &self,
        include_used: Option<bool>,
        create_available: Option<bool>,
        auth: Option<&AtProtoAuth>,
    ) -> Result<XrpcResponse<GetAccountInviteCodesOutput>, AtProtoApiError> {
        let mut params = Vec::new();
        if let Some(v) = include_used {
            params.push(("includeUsed".to_string(), v.to_string()));
        }
        if let Some(v) = create_available {
            params.push(("createAvailable".to_string(), v.to_string()));
        }
        self.xrpc_query("com.atproto.server.getAccountInviteCodes", &params, auth, None)
            .await
    }

    pub async fn reserve_signing_key(
        &self,
        input: &ReserveSigningKeyInput,
        auth: Option<&AtProtoAuth>,
    ) -> Result<XrpcResponse<ReserveSigningKeyOutput>, AtProtoApiError> {
        self.xrpc_procedure("com.atproto.server.reserveSigningKey", Some(input), auth, None)
            .await
    }
}

// ---------------------------------------------------------------------------
// PDS Repo (10), PDS/Relay Sync (11), Identity/Prefs (5) & Label/Moderation (2)
// ---------------------------------------------------------------------------

impl AtProtoClient {
    pub async fn describe_repo(
        &self,
        repo: &AtIdentifier,
    ) -> Result<XrpcResponse<DescribeRepoOutput>, AtProtoApiError> {
        let params = vec![("repo".to_string(), repo.to_string())];
        self.xrpc_query(
            "com.atproto.repo.describeRepo",
            &params,
            Some(&AtProtoAuth::Anonymous),
            None,
        )
        .await
    }

    pub async fn create_record(
        &self,
        input: &CreateRecordInput,
        auth: Option<&AtProtoAuth>,
    ) -> Result<XrpcResponse<CreateRecordOutput>, AtProtoApiError> {
        let resp: XrpcResponse<CreateRecordOutput> = self
            .xrpc_procedure("com.atproto.repo.createRecord", Some(input), auth, None)
            .await?;
        if let Some(ref commit) = resp.data.commit {
            self.record_repo_rev(Some(commit.rev.as_str()));
        }
        Ok(resp)
    }

    pub async fn put_record(
        &self,
        input: &PutRecordInput,
        auth: Option<&AtProtoAuth>,
    ) -> Result<XrpcResponse<PutRecordOutput>, AtProtoApiError> {
        let resp: XrpcResponse<PutRecordOutput> = self
            .xrpc_procedure("com.atproto.repo.putRecord", Some(input), auth, None)
            .await?;
        if let Some(ref commit) = resp.data.commit {
            self.record_repo_rev(Some(commit.rev.as_str()));
        }
        Ok(resp)
    }

    pub async fn delete_record(
        &self,
        input: &DeleteRecordInput,
        auth: Option<&AtProtoAuth>,
    ) -> Result<XrpcResponse<DeleteRecordOutput>, AtProtoApiError> {
        let resp: XrpcResponse<DeleteRecordOutput> = self
            .xrpc_procedure("com.atproto.repo.deleteRecord", Some(input), auth, None)
            .await?;
        if let Some(ref commit) = resp.data.commit {
            self.record_repo_rev(Some(commit.rev.as_str()));
        }
        Ok(resp)
    }

    pub async fn apply_writes(
        &self,
        input: &ApplyWritesInput,
        auth: Option<&AtProtoAuth>,
    ) -> Result<XrpcResponse<ApplyWritesOutput>, AtProtoApiError> {
        let resp: XrpcResponse<ApplyWritesOutput> = self
            .xrpc_procedure("com.atproto.repo.applyWrites", Some(input), auth, None)
            .await?;
        if let Some(ref commit) = resp.data.commit {
            self.record_repo_rev(Some(commit.rev.as_str()));
        }
        Ok(resp)
    }

    pub async fn get_record(
        &self,
        repo: &AtIdentifier,
        collection: &Nsid,
        rkey: &RecordKey,
        cid: Option<&CidV1>,
    ) -> Result<XrpcResponse<GetRecordOutput>, AtProtoApiError> {
        let mut params = vec![
            ("repo".to_string(), repo.to_string()),
            ("collection".to_string(), collection.as_str().to_string()),
            ("rkey".to_string(), rkey.as_str().to_string()),
        ];
        if let Some(c) = cid {
            params.push(("cid".to_string(), c.to_string()));
        }
        self.xrpc_query(
            "com.atproto.repo.getRecord",
            &params,
            Some(&AtProtoAuth::Anonymous),
            None,
        )
        .await
    }

    pub async fn list_records(
        &self,
        repo: &AtIdentifier,
        collection: &Nsid,
        limit: Option<u32>,
        cursor: Option<&str>,
        reverse: Option<bool>,
    ) -> Result<XrpcResponse<ListRecordsOutput>, AtProtoApiError> {
        let mut params = vec![
            ("repo".to_string(), repo.to_string()),
            ("collection".to_string(), collection.as_str().to_string()),
        ];
        if let Some(l) = limit {
            params.push(("limit".to_string(), l.to_string()));
        }
        push_opt_param(&mut params, "cursor", cursor);
        if let Some(r) = reverse {
            params.push(("reverse".to_string(), r.to_string()));
        }
        self.xrpc_query(
            "com.atproto.repo.listRecords",
            &params,
            Some(&AtProtoAuth::Anonymous),
            None,
        )
        .await
    }

    pub async fn import_repo(
        &self,
        car_bytes: Vec<u8>,
        auth: Option<&AtProtoAuth>,
    ) -> Result<XrpcResponse<()>, AtProtoApiError> {
        self.xrpc_procedure_bytes_empty(
            "com.atproto.repo.importRepo",
            "application/vnd.ipld.car",
            car_bytes,
            auth,
            None,
        )
        .await
    }

    pub async fn upload_blob(
        &self,
        mime_type: &str,
        bytes: Vec<u8>,
        auth: Option<&AtProtoAuth>,
    ) -> Result<XrpcResponse<UploadBlobOutput>, AtProtoApiError> {
        self.xrpc_procedure_bytes("com.atproto.repo.uploadBlob", mime_type, bytes, auth, None)
            .await
    }

    pub async fn list_missing_blobs(
        &self,
        limit: Option<u32>,
        cursor: Option<&str>,
        auth: Option<&AtProtoAuth>,
    ) -> Result<XrpcResponse<ListMissingBlobsOutput>, AtProtoApiError> {
        let mut params = Vec::new();
        if let Some(l) = limit {
            params.push(("limit".to_string(), l.to_string()));
        }
        push_opt_param(&mut params, "cursor", cursor);
        self.xrpc_query("com.atproto.repo.listMissingBlobs", &params, auth, None)
            .await
    }

    pub async fn sync_get_repo(
        &self,
        did: &Did,
        since: Option<&Tid>,
    ) -> Result<XrpcResponse<Vec<u8>>, AtProtoApiError> {
        let mut params = vec![("did".to_string(), did.as_str().to_string())];
        if let Some(s) = since {
            params.push(("since".to_string(), s.as_str().to_string()));
        }
        let resp = self
            .xrpc_query_bytes(
                "com.atproto.sync.getRepo",
                &params,
                Some(&AtProtoAuth::Anonymous),
                None,
            )
            .await?;
        Ok(XrpcResponse {
            data: resp.data.1,
            repo_rev: resp.repo_rev,
            content_labelers: resp.content_labelers,
        })
    }

    pub async fn sync_get_blocks(
        &self,
        did: &Did,
        cids: &[CidV1],
    ) -> Result<XrpcResponse<Vec<u8>>, AtProtoApiError> {
        let mut params = vec![("did".to_string(), did.as_str().to_string())];
        for cid in cids {
            params.push(("cids".to_string(), cid.to_string()));
        }
        let resp = self
            .xrpc_query_bytes(
                "com.atproto.sync.getBlocks",
                &params,
                Some(&AtProtoAuth::Anonymous),
                None,
            )
            .await?;
        Ok(XrpcResponse {
            data: resp.data.1,
            repo_rev: resp.repo_rev,
            content_labelers: resp.content_labelers,
        })
    }

    pub async fn sync_get_record(
        &self,
        did: &Did,
        collection: &Nsid,
        rkey: &RecordKey,
    ) -> Result<XrpcResponse<Vec<u8>>, AtProtoApiError> {
        let params = vec![
            ("did".to_string(), did.as_str().to_string()),
            ("collection".to_string(), collection.as_str().to_string()),
            ("rkey".to_string(), rkey.as_str().to_string()),
        ];
        let resp = self
            .xrpc_query_bytes(
                "com.atproto.sync.getRecord",
                &params,
                Some(&AtProtoAuth::Anonymous),
                None,
            )
            .await?;
        Ok(XrpcResponse {
            data: resp.data.1,
            repo_rev: resp.repo_rev,
            content_labelers: resp.content_labelers,
        })
    }

    pub async fn sync_get_blob(
        &self,
        did: &Did,
        cid: &CidV1,
    ) -> Result<XrpcResponse<(String, Vec<u8>)>, AtProtoApiError> {
        let params = vec![
            ("did".to_string(), did.as_str().to_string()),
            ("cid".to_string(), cid.to_string()),
        ];
        self.xrpc_query_bytes(
            "com.atproto.sync.getBlob",
            &params,
            Some(&AtProtoAuth::Anonymous),
            None,
        )
        .await
    }

    pub async fn sync_get_latest_commit(
        &self,
        did: &Did,
    ) -> Result<XrpcResponse<GetLatestCommitOutput>, AtProtoApiError> {
        let params = vec![("did".to_string(), did.as_str().to_string())];
        self.xrpc_query(
            "com.atproto.sync.getLatestCommit",
            &params,
            Some(&AtProtoAuth::Anonymous),
            None,
        )
        .await
    }

    pub async fn sync_get_repo_status(
        &self,
        did: &Did,
    ) -> Result<XrpcResponse<GetRepoStatusOutput>, AtProtoApiError> {
        let params = vec![("did".to_string(), did.as_str().to_string())];
        self.xrpc_query(
            "com.atproto.sync.getRepoStatus",
            &params,
            Some(&AtProtoAuth::Anonymous),
            None,
        )
        .await
    }

    pub async fn sync_list_repos(
        &self,
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> Result<XrpcResponse<ListReposOutput>, AtProtoApiError> {
        let mut params = Vec::new();
        if let Some(l) = limit {
            params.push(("limit".to_string(), l.to_string()));
        }
        push_opt_param(&mut params, "cursor", cursor);
        self.xrpc_query(
            "com.atproto.sync.listRepos",
            &params,
            Some(&AtProtoAuth::Anonymous),
            None,
        )
        .await
    }

    pub async fn sync_list_blobs(
        &self,
        did: &Did,
        since: Option<&Tid>,
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> Result<XrpcResponse<ListBlobsOutput>, AtProtoApiError> {
        let mut params = vec![("did".to_string(), did.as_str().to_string())];
        if let Some(s) = since {
            params.push(("since".to_string(), s.as_str().to_string()));
        }
        if let Some(l) = limit {
            params.push(("limit".to_string(), l.to_string()));
        }
        push_opt_param(&mut params, "cursor", cursor);
        self.xrpc_query(
            "com.atproto.sync.listBlobs",
            &params,
            Some(&AtProtoAuth::Anonymous),
            None,
        )
        .await
    }

    pub async fn sync_request_crawl(
        &self,
        input: &RequestCrawlInput,
    ) -> Result<XrpcResponse<()>, AtProtoApiError> {
        self.xrpc_procedure_empty(
            "com.atproto.sync.requestCrawl",
            Some(input),
            Some(&AtProtoAuth::Anonymous),
            None,
        )
        .await
    }

    pub async fn sync_list_hosts(
        &self,
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> Result<XrpcResponse<ListHostsOutput>, AtProtoApiError> {
        let mut params = Vec::new();
        if let Some(l) = limit {
            params.push(("limit".to_string(), l.to_string()));
        }
        push_opt_param(&mut params, "cursor", cursor);
        self.xrpc_query(
            "com.atproto.sync.listHosts",
            &params,
            Some(&AtProtoAuth::Anonymous),
            None,
        )
        .await
    }

    pub async fn sync_get_host_status(
        &self,
        hostname: &str,
    ) -> Result<XrpcResponse<HostInfo>, AtProtoApiError> {
        let params = vec![("hostname".to_string(), hostname.to_string())];
        self.xrpc_query(
            "com.atproto.sync.getHostStatus",
            &params,
            Some(&AtProtoAuth::Anonymous),
            None,
        )
        .await
    }

    pub async fn resolve_handle(
        &self,
        handle: &Handle,
    ) -> Result<XrpcResponse<ResolveHandleOutput>, AtProtoApiError> {
        let params = vec![("handle".to_string(), handle.as_str().to_string())];
        self.xrpc_query(
            "com.atproto.identity.resolveHandle",
            &params,
            Some(&AtProtoAuth::Anonymous),
            None,
        )
        .await
    }

    pub async fn update_handle(
        &self,
        input: &UpdateHandleInput,
        auth: Option<&AtProtoAuth>,
    ) -> Result<XrpcResponse<()>, AtProtoApiError> {
        self.xrpc_procedure_empty("com.atproto.identity.updateHandle", Some(input), auth, None)
            .await
    }

    pub async fn get_recommended_did_credentials(
        &self,
        auth: Option<&AtProtoAuth>,
    ) -> Result<XrpcResponse<GetRecommendedDidCredentialsOutput>, AtProtoApiError> {
        self.xrpc_query(
            "com.atproto.identity.getRecommendedDidCredentials",
            &[],
            auth,
            None,
        )
        .await
    }

    pub async fn get_preferences(
        &self,
        auth: Option<&AtProtoAuth>,
    ) -> Result<XrpcResponse<GetPreferencesOutput>, AtProtoApiError> {
        self.xrpc_query("app.bsky.actor.getPreferences", &[], auth, None)
            .await
    }

    pub async fn put_preferences(
        &self,
        input: &PutPreferencesInput,
        auth: Option<&AtProtoAuth>,
    ) -> Result<XrpcResponse<()>, AtProtoApiError> {
        self.xrpc_procedure_empty("app.bsky.actor.putPreferences", Some(input), auth, None)
            .await
    }

    pub async fn create_report(
        &self,
        input: &CreateReportInput,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<CreateReportOutput>, AtProtoApiError> {
        self.xrpc_procedure("com.atproto.moderation.createReport", Some(input), auth, opts)
            .await
    }

    pub async fn query_labels(
        &self,
        uri_patterns: &[String],
        sources: &[Did],
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> Result<XrpcResponse<QueryLabelsOutput>, AtProtoApiError> {
        let mut params = Vec::new();
        for pat in uri_patterns {
            params.push(("uriPatterns".to_string(), pat.clone()));
        }
        for src in sources {
            params.push(("sources".to_string(), src.as_str().to_string()));
        }
        if let Some(l) = limit {
            params.push(("limit".to_string(), l.to_string()));
        }
        push_opt_param(&mut params, "cursor", cursor);
        self.xrpc_query(
            "com.atproto.label.queryLabels",
            &params,
            Some(&AtProtoAuth::Anonymous),
            None,
        )
        .await
    }
}

// ---------------------------------------------------------------------------
// AppView Feed (16), FeedGen (2) & Actor/Bot (6) Endpoints
// ---------------------------------------------------------------------------

impl AtProtoClient {
    pub async fn get_timeline(
        &self,
        algorithm: Option<&str>,
        limit: Option<u32>,
        cursor: Option<&str>,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<GetTimelineOutput>, AtProtoApiError> {
        let mut params = Vec::new();
        push_opt_param(&mut params, "algorithm", algorithm);
        if let Some(l) = limit {
            params.push(("limit".to_string(), l.to_string()));
        }
        push_opt_param(&mut params, "cursor", cursor);
        self.xrpc_query("app.bsky.feed.getTimeline", &params, auth, opts)
            .await
    }

    pub async fn get_author_feed(
        &self,
        actor: &str,
        limit: Option<u32>,
        cursor: Option<&str>,
        filter: Option<&str>,
        include_pins: Option<bool>,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<GetAuthorFeedOutput>, AtProtoApiError> {
        let mut params = vec![("actor".to_string(), actor.to_string())];
        if let Some(l) = limit {
            params.push(("limit".to_string(), l.to_string()));
        }
        push_opt_param(&mut params, "cursor", cursor);
        push_opt_param(&mut params, "filter", filter);
        if let Some(p) = include_pins {
            params.push(("includePins".to_string(), p.to_string()));
        }
        self.xrpc_query("app.bsky.feed.getAuthorFeed", &params, auth, opts)
            .await
    }

    pub async fn get_post_thread(
        &self,
        uri: &AtUri,
        depth: Option<u32>,
        parent_height: Option<u32>,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<GetPostThreadOutput>, AtProtoApiError> {
        let mut params = vec![("uri".to_string(), uri.as_str().to_string())];
        if let Some(d) = depth {
            params.push(("depth".to_string(), d.to_string()));
        }
        if let Some(ph) = parent_height {
            params.push(("parentHeight".to_string(), ph.to_string()));
        }
        self.xrpc_query("app.bsky.feed.getPostThread", &params, auth, opts)
            .await
    }

    pub async fn get_posts(
        &self,
        uris: &[AtUri],
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<GetPostsOutput>, AtProtoApiError> {
        let params: Vec<(String, String)> = uris
            .iter()
            .map(|u| ("uris".to_string(), u.as_str().to_string()))
            .collect();
        self.xrpc_query("app.bsky.feed.getPosts", &params, auth, opts)
            .await
    }

    pub async fn get_likes(
        &self,
        uri: &AtUri,
        cid: Option<&CidV1>,
        limit: Option<u32>,
        cursor: Option<&str>,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<GetLikesOutput>, AtProtoApiError> {
        let mut params = vec![("uri".to_string(), uri.as_str().to_string())];
        if let Some(c) = cid {
            params.push(("cid".to_string(), c.to_string()));
        }
        if let Some(l) = limit {
            params.push(("limit".to_string(), l.to_string()));
        }
        push_opt_param(&mut params, "cursor", cursor);
        self.xrpc_query("app.bsky.feed.getLikes", &params, auth, opts)
            .await
    }

    pub async fn get_reposted_by(
        &self,
        uri: &AtUri,
        cid: Option<&CidV1>,
        limit: Option<u32>,
        cursor: Option<&str>,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<GetRepostedByOutput>, AtProtoApiError> {
        let mut params = vec![("uri".to_string(), uri.as_str().to_string())];
        if let Some(c) = cid {
            params.push(("cid".to_string(), c.to_string()));
        }
        if let Some(l) = limit {
            params.push(("limit".to_string(), l.to_string()));
        }
        push_opt_param(&mut params, "cursor", cursor);
        self.xrpc_query("app.bsky.feed.getRepostedBy", &params, auth, opts)
            .await
    }

    pub async fn get_quotes(
        &self,
        uri: &AtUri,
        cid: Option<&CidV1>,
        limit: Option<u32>,
        cursor: Option<&str>,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<GetQuotesOutput>, AtProtoApiError> {
        let mut params = vec![("uri".to_string(), uri.as_str().to_string())];
        if let Some(c) = cid {
            params.push(("cid".to_string(), c.to_string()));
        }
        if let Some(l) = limit {
            params.push(("limit".to_string(), l.to_string()));
        }
        push_opt_param(&mut params, "cursor", cursor);
        self.xrpc_query("app.bsky.feed.getQuotes", &params, auth, opts)
            .await
    }

    pub async fn get_actor_likes(
        &self,
        actor: &str,
        limit: Option<u32>,
        cursor: Option<&str>,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<GetActorLikesOutput>, AtProtoApiError> {
        let mut params = vec![("actor".to_string(), actor.to_string())];
        if let Some(l) = limit {
            params.push(("limit".to_string(), l.to_string()));
        }
        push_opt_param(&mut params, "cursor", cursor);
        self.xrpc_query("app.bsky.feed.getActorLikes", &params, auth, opts)
            .await
    }

    pub async fn search_posts(
        &self,
        query: &SearchPostsParams,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<SearchPostsOutput>, AtProtoApiError> {
        let mut params = vec![("q".to_string(), query.q.clone())];
        push_opt_param(&mut params, "sort", query.sort.as_deref());
        push_opt_param(&mut params, "since", query.since.as_deref());
        push_opt_param(&mut params, "until", query.until.as_deref());
        push_opt_param(&mut params, "mentions", query.mentions.as_deref());
        push_opt_param(&mut params, "author", query.author.as_deref());
        push_opt_param(&mut params, "lang", query.lang.as_deref());
        push_opt_param(&mut params, "domain", query.domain.as_deref());
        push_opt_param(&mut params, "url", query.url.as_deref());
        for tag in &query.tags {
            params.push(("tag".to_string(), tag.clone()));
        }
        if let Some(l) = query.limit {
            params.push(("limit".to_string(), l.to_string()));
        }
        push_opt_param(&mut params, "cursor", query.cursor.as_deref());
        self.xrpc_query("app.bsky.feed.searchPosts", &params, auth, opts)
            .await
    }

    pub async fn get_feed(
        &self,
        feed: &AtUri,
        limit: Option<u32>,
        cursor: Option<&str>,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<GetFeedOutput>, AtProtoApiError> {
        let mut params = vec![("feed".to_string(), feed.as_str().to_string())];
        if let Some(l) = limit {
            params.push(("limit".to_string(), l.to_string()));
        }
        push_opt_param(&mut params, "cursor", cursor);
        self.xrpc_query("app.bsky.feed.getFeed", &params, auth, opts)
            .await
    }

    pub async fn get_feed_generator(
        &self,
        feed: &AtUri,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<GetFeedGeneratorOutput>, AtProtoApiError> {
        let params = vec![("feed".to_string(), feed.as_str().to_string())];
        self.xrpc_query("app.bsky.feed.getFeedGenerator", &params, auth, opts)
            .await
    }

    pub async fn get_feed_generators(
        &self,
        feeds: &[AtUri],
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<GetFeedGeneratorsOutput>, AtProtoApiError> {
        let params: Vec<(String, String)> = feeds
            .iter()
            .map(|u| ("feeds".to_string(), u.as_str().to_string()))
            .collect();
        self.xrpc_query("app.bsky.feed.getFeedGenerators", &params, auth, opts)
            .await
    }

    pub async fn get_actor_feeds(
        &self,
        actor: &str,
        limit: Option<u32>,
        cursor: Option<&str>,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<GetActorFeedsOutput>, AtProtoApiError> {
        let mut params = vec![("actor".to_string(), actor.to_string())];
        if let Some(l) = limit {
            params.push(("limit".to_string(), l.to_string()));
        }
        push_opt_param(&mut params, "cursor", cursor);
        self.xrpc_query("app.bsky.feed.getActorFeeds", &params, auth, opts)
            .await
    }

    pub async fn get_suggested_feeds(
        &self,
        limit: Option<u32>,
        cursor: Option<&str>,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<GetSuggestedFeedsOutput>, AtProtoApiError> {
        let mut params = Vec::new();
        if let Some(l) = limit {
            params.push(("limit".to_string(), l.to_string()));
        }
        push_opt_param(&mut params, "cursor", cursor);
        self.xrpc_query("app.bsky.feed.getSuggestedFeeds", &params, auth, opts)
            .await
    }

    pub async fn get_list_feed(
        &self,
        list: &AtUri,
        limit: Option<u32>,
        cursor: Option<&str>,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<GetListFeedOutput>, AtProtoApiError> {
        let mut params = vec![("list".to_string(), list.as_str().to_string())];
        if let Some(l) = limit {
            params.push(("limit".to_string(), l.to_string()));
        }
        push_opt_param(&mut params, "cursor", cursor);
        self.xrpc_query("app.bsky.feed.getListFeed", &params, auth, opts)
            .await
    }

    pub async fn send_interactions(
        &self,
        input: &SendInteractionsInput,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<()>, AtProtoApiError> {
        self.xrpc_procedure_empty("app.bsky.feed.sendInteractions", Some(input), auth, opts)
            .await
    }

    pub async fn describe_feed_generator(
        &self,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<DescribeFeedGeneratorOutput>, AtProtoApiError> {
        self.xrpc_query(
            "app.bsky.feed.describeFeedGenerator",
            &[],
            Some(&AtProtoAuth::Anonymous),
            opts,
        )
        .await
    }

    pub async fn get_feed_skeleton(
        &self,
        feed: &AtUri,
        limit: Option<u32>,
        cursor: Option<&str>,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<GetFeedSkeletonOutput>, AtProtoApiError> {
        let mut params = vec![("feed".to_string(), feed.as_str().to_string())];
        if let Some(l) = limit {
            params.push(("limit".to_string(), l.to_string()));
        }
        push_opt_param(&mut params, "cursor", cursor);
        self.xrpc_query("app.bsky.feed.getFeedSkeleton", &params, auth, opts)
            .await
    }

    pub async fn get_profile(
        &self,
        actor: &str,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<ProfileViewDetailed>, AtProtoApiError> {
        let params = vec![("actor".to_string(), actor.to_string())];
        self.xrpc_query("app.bsky.actor.getProfile", &params, auth, opts)
            .await
    }

    pub async fn get_profiles(
        &self,
        actors: &[String],
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<GetProfilesOutput>, AtProtoApiError> {
        let params: Vec<(String, String)> = actors
            .iter()
            .map(|a| ("actors".to_string(), a.clone()))
            .collect();
        self.xrpc_query("app.bsky.actor.getProfiles", &params, auth, opts)
            .await
    }

    pub async fn search_actors(
        &self,
        q: &str,
        limit: Option<u32>,
        cursor: Option<&str>,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<SearchActorsOutput>, AtProtoApiError> {
        let mut params = vec![("q".to_string(), q.to_string())];
        if let Some(l) = limit {
            params.push(("limit".to_string(), l.to_string()));
        }
        push_opt_param(&mut params, "cursor", cursor);
        self.xrpc_query("app.bsky.actor.searchActors", &params, auth, opts)
            .await
    }

    pub async fn search_actors_typeahead(
        &self,
        q: &str,
        limit: Option<u32>,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<SearchActorsTypeaheadOutput>, AtProtoApiError> {
        let mut params = vec![("q".to_string(), q.to_string())];
        if let Some(l) = limit {
            params.push(("limit".to_string(), l.to_string()));
        }
        self.xrpc_query("app.bsky.actor.searchActorsTypeahead", &params, auth, opts)
            .await
    }

    pub async fn get_suggestions(
        &self,
        limit: Option<u32>,
        cursor: Option<&str>,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<GetSuggestionsOutput>, AtProtoApiError> {
        let mut params = Vec::new();
        if let Some(l) = limit {
            params.push(("limit".to_string(), l.to_string()));
        }
        push_opt_param(&mut params, "cursor", cursor);
        self.xrpc_query("app.bsky.actor.getSuggestions", &params, auth, opts)
            .await
    }

    pub async fn get_bot_declaration(
        &self,
        actor: &str,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<GetBotDeclarationOutput>, AtProtoApiError> {
        let params = vec![("actor".to_string(), actor.to_string())];
        self.xrpc_query("app.fabushi.bot.getDeclaration", &params, auth, opts)
            .await
    }
}

// ---------------------------------------------------------------------------
// AppView Graph Endpoints (21 methods)
// ---------------------------------------------------------------------------

impl AtProtoClient {
    pub async fn get_followers(
        &self,
        actor: &str,
        limit: Option<u32>,
        cursor: Option<&str>,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<GetFollowersOutput>, AtProtoApiError> {
        let mut params = vec![("actor".to_string(), actor.to_string())];
        if let Some(l) = limit {
            params.push(("limit".to_string(), l.to_string()));
        }
        push_opt_param(&mut params, "cursor", cursor);
        self.xrpc_query("app.bsky.graph.getFollowers", &params, auth, opts)
            .await
    }

    pub async fn get_follows(
        &self,
        actor: &str,
        limit: Option<u32>,
        cursor: Option<&str>,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<GetFollowsOutput>, AtProtoApiError> {
        let mut params = vec![("actor".to_string(), actor.to_string())];
        if let Some(l) = limit {
            params.push(("limit".to_string(), l.to_string()));
        }
        push_opt_param(&mut params, "cursor", cursor);
        self.xrpc_query("app.bsky.graph.getFollows", &params, auth, opts)
            .await
    }

    pub async fn get_known_followers(
        &self,
        actor: &str,
        limit: Option<u32>,
        cursor: Option<&str>,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<GetKnownFollowersOutput>, AtProtoApiError> {
        let mut params = vec![("actor".to_string(), actor.to_string())];
        if let Some(l) = limit {
            params.push(("limit".to_string(), l.to_string()));
        }
        push_opt_param(&mut params, "cursor", cursor);
        self.xrpc_query("app.bsky.graph.getKnownFollowers", &params, auth, opts)
            .await
    }

    pub async fn get_relationships(
        &self,
        actor: &str,
        others: &[String],
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<GetRelationshipsOutput>, AtProtoApiError> {
        let mut params = vec![("actor".to_string(), actor.to_string())];
        for o in others {
            params.push(("others".to_string(), o.clone()));
        }
        self.xrpc_query("app.bsky.graph.getRelationships", &params, auth, opts)
            .await
    }

    pub async fn get_lists(
        &self,
        actor: &str,
        limit: Option<u32>,
        cursor: Option<&str>,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<GetListsOutput>, AtProtoApiError> {
        let mut params = vec![("actor".to_string(), actor.to_string())];
        if let Some(l) = limit {
            params.push(("limit".to_string(), l.to_string()));
        }
        push_opt_param(&mut params, "cursor", cursor);
        self.xrpc_query("app.bsky.graph.getLists", &params, auth, opts)
            .await
    }

    pub async fn get_list(
        &self,
        list: &AtUri,
        limit: Option<u32>,
        cursor: Option<&str>,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<GetListOutput>, AtProtoApiError> {
        let mut params = vec![("list".to_string(), list.as_str().to_string())];
        if let Some(l) = limit {
            params.push(("limit".to_string(), l.to_string()));
        }
        push_opt_param(&mut params, "cursor", cursor);
        self.xrpc_query("app.bsky.graph.getList", &params, auth, opts)
            .await
    }

    pub async fn get_blocks(
        &self,
        limit: Option<u32>,
        cursor: Option<&str>,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<GetBlocksOutput>, AtProtoApiError> {
        let mut params = Vec::new();
        if let Some(l) = limit {
            params.push(("limit".to_string(), l.to_string()));
        }
        push_opt_param(&mut params, "cursor", cursor);
        self.xrpc_query("app.bsky.graph.getBlocks", &params, auth, opts)
            .await
    }

    pub async fn get_list_blocks(
        &self,
        limit: Option<u32>,
        cursor: Option<&str>,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<GetListBlocksOutput>, AtProtoApiError> {
        let mut params = Vec::new();
        if let Some(l) = limit {
            params.push(("limit".to_string(), l.to_string()));
        }
        push_opt_param(&mut params, "cursor", cursor);
        self.xrpc_query("app.bsky.graph.getListBlocks", &params, auth, opts)
            .await
    }

    pub async fn get_mutes(
        &self,
        limit: Option<u32>,
        cursor: Option<&str>,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<GetMutesOutput>, AtProtoApiError> {
        let mut params = Vec::new();
        if let Some(l) = limit {
            params.push(("limit".to_string(), l.to_string()));
        }
        push_opt_param(&mut params, "cursor", cursor);
        self.xrpc_query("app.bsky.graph.getMutes", &params, auth, opts)
            .await
    }

    pub async fn get_list_mutes(
        &self,
        limit: Option<u32>,
        cursor: Option<&str>,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<GetListMutesOutput>, AtProtoApiError> {
        let mut params = Vec::new();
        if let Some(l) = limit {
            params.push(("limit".to_string(), l.to_string()));
        }
        push_opt_param(&mut params, "cursor", cursor);
        self.xrpc_query("app.bsky.graph.getListMutes", &params, auth, opts)
            .await
    }

    pub async fn get_starter_pack(
        &self,
        starter_pack: &AtUri,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<GetStarterPackOutput>, AtProtoApiError> {
        let params = vec![("starterPack".to_string(), starter_pack.as_str().to_string())];
        self.xrpc_query("app.bsky.graph.getStarterPack", &params, auth, opts)
            .await
    }

    pub async fn get_starter_packs(
        &self,
        uris: &[AtUri],
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<GetStarterPacksOutput>, AtProtoApiError> {
        let params: Vec<(String, String)> = uris
            .iter()
            .map(|u| ("uris".to_string(), u.as_str().to_string()))
            .collect();
        self.xrpc_query("app.bsky.graph.getStarterPacks", &params, auth, opts)
            .await
    }

    pub async fn get_actor_starter_packs(
        &self,
        actor: &str,
        limit: Option<u32>,
        cursor: Option<&str>,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<GetActorStarterPacksOutput>, AtProtoApiError> {
        let mut params = vec![("actor".to_string(), actor.to_string())];
        if let Some(l) = limit {
            params.push(("limit".to_string(), l.to_string()));
        }
        push_opt_param(&mut params, "cursor", cursor);
        self.xrpc_query("app.bsky.graph.getActorStarterPacks", &params, auth, opts)
            .await
    }

    pub async fn search_starter_packs(
        &self,
        q: &str,
        limit: Option<u32>,
        cursor: Option<&str>,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<SearchStarterPacksOutput>, AtProtoApiError> {
        let mut params = vec![("q".to_string(), q.to_string())];
        if let Some(l) = limit {
            params.push(("limit".to_string(), l.to_string()));
        }
        push_opt_param(&mut params, "cursor", cursor);
        self.xrpc_query("app.bsky.graph.searchStarterPacks", &params, auth, opts)
            .await
    }

    pub async fn get_suggested_follows_by_actor(
        &self,
        actor: &str,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<GetSuggestedFollowsByActorOutput>, AtProtoApiError> {
        let params = vec![("actor".to_string(), actor.to_string())];
        self.xrpc_query(
            "app.bsky.graph.getSuggestedFollowsByActor",
            &params,
            auth,
            opts,
        )
        .await
    }

    pub async fn mute_actor(
        &self,
        input: &MuteActorInput,
        auth: Option<&AtProtoAuth>,
    ) -> Result<XrpcResponse<()>, AtProtoApiError> {
        self.xrpc_procedure_empty("app.bsky.graph.muteActor", Some(input), auth, None)
            .await
    }

    pub async fn unmute_actor(
        &self,
        input: &MuteActorInput,
        auth: Option<&AtProtoAuth>,
    ) -> Result<XrpcResponse<()>, AtProtoApiError> {
        self.xrpc_procedure_empty("app.bsky.graph.unmuteActor", Some(input), auth, None)
            .await
    }

    pub async fn mute_actor_list(
        &self,
        input: &MuteActorListInput,
        auth: Option<&AtProtoAuth>,
    ) -> Result<XrpcResponse<()>, AtProtoApiError> {
        self.xrpc_procedure_empty("app.bsky.graph.muteActorList", Some(input), auth, None)
            .await
    }

    pub async fn unmute_actor_list(
        &self,
        input: &MuteActorListInput,
        auth: Option<&AtProtoAuth>,
    ) -> Result<XrpcResponse<()>, AtProtoApiError> {
        self.xrpc_procedure_empty("app.bsky.graph.unmuteActorList", Some(input), auth, None)
            .await
    }

    pub async fn mute_thread(
        &self,
        input: &MuteThreadInput,
        auth: Option<&AtProtoAuth>,
    ) -> Result<XrpcResponse<()>, AtProtoApiError> {
        self.xrpc_procedure_empty("app.bsky.graph.muteThread", Some(input), auth, None)
            .await
    }

    pub async fn unmute_thread(
        &self,
        input: &MuteThreadInput,
        auth: Option<&AtProtoAuth>,
    ) -> Result<XrpcResponse<()>, AtProtoApiError> {
        self.xrpc_procedure_empty("app.bsky.graph.unmuteThread", Some(input), auth, None)
            .await
    }
}

// ---------------------------------------------------------------------------
// AppView Notifications (4), Bookmarks (3), Drafts (4), Labeler (1),
// Unspecced (5) & Video (3) Endpoints
// ---------------------------------------------------------------------------

impl AtProtoClient {
    pub async fn list_notifications(
        &self,
        reasons: &[String],
        limit: Option<u32>,
        cursor: Option<&str>,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<ListNotificationsOutput>, AtProtoApiError> {
        let mut params = Vec::new();
        for r in reasons {
            params.push(("reasons".to_string(), r.clone()));
        }
        if let Some(l) = limit {
            params.push(("limit".to_string(), l.to_string()));
        }
        push_opt_param(&mut params, "cursor", cursor);
        self.xrpc_query("app.bsky.notification.listNotifications", &params, auth, opts)
            .await
    }

    pub async fn get_grouped_notifications(
        &self,
        reasons: &[String],
        limit: Option<u32>,
        cursor: Option<&str>,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<GetGroupedNotificationsOutput>, AtProtoApiError> {
        let mut params = Vec::new();
        for r in reasons {
            params.push(("reasons".to_string(), r.clone()));
        }
        if let Some(l) = limit {
            params.push(("limit".to_string(), l.to_string()));
        }
        push_opt_param(&mut params, "cursor", cursor);
        self.xrpc_query(
            "app.bsky.notification.getGroupedNotifications",
            &params,
            auth,
            opts,
        )
        .await
    }

    pub async fn get_unread_count(
        &self,
        seen_at: Option<&str>,
        auth: Option<&AtProtoAuth>,
    ) -> Result<XrpcResponse<GetUnreadCountOutput>, AtProtoApiError> {
        let mut params = Vec::new();
        push_opt_param(&mut params, "seenAt", seen_at);
        self.xrpc_query("app.bsky.notification.getUnreadCount", &params, auth, None)
            .await
    }

    pub async fn update_seen(
        &self,
        input: &UpdateSeenInput,
        auth: Option<&AtProtoAuth>,
    ) -> Result<XrpcResponse<()>, AtProtoApiError> {
        self.xrpc_procedure_empty("app.bsky.notification.updateSeen", Some(input), auth, None)
            .await
    }

    pub async fn create_bookmark(
        &self,
        input: &CreateBookmarkInput,
        auth: Option<&AtProtoAuth>,
    ) -> Result<XrpcResponse<()>, AtProtoApiError> {
        self.xrpc_procedure_empty("app.bsky.bookmark.createBookmark", Some(input), auth, None)
            .await
    }

    pub async fn delete_bookmark(
        &self,
        input: &DeleteBookmarkInput,
        auth: Option<&AtProtoAuth>,
    ) -> Result<XrpcResponse<()>, AtProtoApiError> {
        self.xrpc_procedure_empty("app.bsky.bookmark.deleteBookmark", Some(input), auth, None)
            .await
    }

    pub async fn get_bookmarks(
        &self,
        limit: Option<u32>,
        cursor: Option<&str>,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<GetBookmarksOutput>, AtProtoApiError> {
        let mut params = Vec::new();
        if let Some(l) = limit {
            params.push(("limit".to_string(), l.to_string()));
        }
        push_opt_param(&mut params, "cursor", cursor);
        self.xrpc_query("app.bsky.bookmark.getBookmarks", &params, auth, opts)
            .await
    }

    pub async fn create_draft(
        &self,
        input: &CreateDraftInput,
        auth: Option<&AtProtoAuth>,
    ) -> Result<XrpcResponse<CreateDraftOutput>, AtProtoApiError> {
        self.xrpc_procedure("app.bsky.draft.createDraft", Some(input), auth, None)
            .await
    }

    pub async fn update_draft(
        &self,
        input: &UpdateDraftInput,
        auth: Option<&AtProtoAuth>,
    ) -> Result<XrpcResponse<()>, AtProtoApiError> {
        self.xrpc_procedure_empty("app.bsky.draft.updateDraft", Some(input), auth, None)
            .await
    }

    pub async fn delete_draft(
        &self,
        input: &DeleteDraftInput,
        auth: Option<&AtProtoAuth>,
    ) -> Result<XrpcResponse<()>, AtProtoApiError> {
        self.xrpc_procedure_empty("app.bsky.draft.deleteDraft", Some(input), auth, None)
            .await
    }

    pub async fn get_drafts(
        &self,
        limit: Option<u32>,
        cursor: Option<&str>,
        auth: Option<&AtProtoAuth>,
    ) -> Result<XrpcResponse<GetDraftsOutput>, AtProtoApiError> {
        let mut params = Vec::new();
        if let Some(l) = limit {
            params.push(("limit".to_string(), l.to_string()));
        }
        push_opt_param(&mut params, "cursor", cursor);
        self.xrpc_query("app.bsky.draft.getDrafts", &params, auth, None)
            .await
    }

    pub async fn get_labeler_services(
        &self,
        dids: &[Did],
        detailed: Option<bool>,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<GetLabelerServicesOutput>, AtProtoApiError> {
        let mut params: Vec<(String, String)> = dids
            .iter()
            .map(|d| ("dids".to_string(), d.as_str().to_string()))
            .collect();
        if let Some(det) = detailed {
            params.push(("detailed".to_string(), det.to_string()));
        }
        self.xrpc_query("app.bsky.labeler.getServices", &params, auth, opts)
            .await
    }

    pub async fn get_trending_topics(
        &self,
        limit: Option<u32>,
    ) -> Result<XrpcResponse<GetTrendingTopicsOutput>, AtProtoApiError> {
        let mut params = Vec::new();
        if let Some(l) = limit {
            params.push(("limit".to_string(), l.to_string()));
        }
        self.xrpc_query(
            "app.bsky.unspecced.getTrendingTopics",
            &params,
            Some(&AtProtoAuth::Anonymous),
            None,
        )
        .await
    }

    pub async fn get_trends(
        &self,
        limit: Option<u32>,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<GetTrendsOutput>, AtProtoApiError> {
        let mut params = Vec::new();
        if let Some(l) = limit {
            params.push(("limit".to_string(), l.to_string()));
        }
        self.xrpc_query("app.bsky.unspecced.getTrends", &params, auth, opts)
            .await
    }

    pub async fn get_popular_feed_generators(
        &self,
        query: Option<&str>,
        limit: Option<u32>,
        cursor: Option<&str>,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<GetPopularFeedGeneratorsOutput>, AtProtoApiError> {
        let mut params = Vec::new();
        push_opt_param(&mut params, "query", query);
        if let Some(l) = limit {
            params.push(("limit".to_string(), l.to_string()));
        }
        push_opt_param(&mut params, "cursor", cursor);
        self.xrpc_query(
            "app.bsky.unspecced.getPopularFeedGenerators",
            &params,
            auth,
            opts,
        )
        .await
    }

    pub async fn get_tagged_suggestions(
        &self,
    ) -> Result<XrpcResponse<GetTaggedSuggestionsOutput>, AtProtoApiError> {
        self.xrpc_query(
            "app.bsky.unspecced.getTaggedSuggestions",
            &[],
            Some(&AtProtoAuth::Anonymous),
            None,
        )
        .await
    }

    pub async fn get_unspecced_config(
        &self,
    ) -> Result<XrpcResponse<UnspeccedGetConfigOutput>, AtProtoApiError> {
        self.xrpc_query(
            "app.bsky.unspecced.getConfig",
            &[],
            Some(&AtProtoAuth::Anonymous),
            None,
        )
        .await
    }

    pub async fn upload_video(
        &self,
        mime_type: &str,
        bytes: Vec<u8>,
        auth: Option<&AtProtoAuth>,
    ) -> Result<XrpcResponse<JobStatus>, AtProtoApiError> {
        self.xrpc_procedure_bytes("app.bsky.video.uploadVideo", mime_type, bytes, auth, None)
            .await
    }

    pub async fn get_video_job_status(
        &self,
        job_id: &str,
    ) -> Result<XrpcResponse<GetJobStatusOutput>, AtProtoApiError> {
        let params = vec![("jobId".to_string(), job_id.to_string())];
        self.xrpc_query(
            "app.bsky.video.getJobStatus",
            &params,
            Some(&AtProtoAuth::Anonymous),
            None,
        )
        .await
    }

    pub async fn get_video_upload_limits(
        &self,
        auth: Option<&AtProtoAuth>,
    ) -> Result<XrpcResponse<UploadLimits>, AtProtoApiError> {
        self.xrpc_query("app.bsky.video.getUploadLimits", &[], auth, None)
            .await
    }
}

// ---------------------------------------------------------------------------
// Ozone Moderation & Team Endpoints (13 methods)
// ---------------------------------------------------------------------------

fn ozone_review_state_str(state: SubjectReviewState) -> &'static str {
    match state {
        SubjectReviewState::ReviewOpen => "tools.ozone.moderation.defs#reviewOpen",
        SubjectReviewState::ReviewEscalated => "tools.ozone.moderation.defs#reviewEscalated",
        SubjectReviewState::ReviewClosed => "tools.ozone.moderation.defs#reviewClosed",
        SubjectReviewState::ReviewNone => "tools.ozone.moderation.defs#reviewNone",
    }
}

impl AtProtoClient {
    pub async fn ozone_get_capabilities(
        &self,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<GetCapabilitiesOutput>, AtProtoApiError> {
        self.xrpc_query("tools.ozone.server.getCapabilities", &[], auth, opts)
            .await
    }

    pub async fn ozone_get_config(
        &self,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<GetCapabilitiesOutput>, AtProtoApiError> {
        self.xrpc_query("tools.ozone.server.getConfig", &[], auth, opts)
            .await
    }

    pub async fn ozone_add_member(
        &self,
        input: &AddMemberInput,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<TeamMember>, AtProtoApiError> {
        self.xrpc_procedure("tools.ozone.team.addMember", Some(input), auth, opts)
            .await
    }

    pub async fn ozone_update_member(
        &self,
        input: &UpdateMemberInput,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<TeamMember>, AtProtoApiError> {
        self.xrpc_procedure("tools.ozone.team.updateMember", Some(input), auth, opts)
            .await
    }

    pub async fn ozone_delete_member(
        &self,
        input: &DeleteMemberInput,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<()>, AtProtoApiError> {
        self.xrpc_procedure_empty("tools.ozone.team.deleteMember", Some(input), auth, opts)
            .await
    }

    pub async fn ozone_list_members(
        &self,
        limit: Option<u32>,
        cursor: Option<&str>,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<ListMembersOutput>, AtProtoApiError> {
        let mut params = Vec::new();
        if let Some(l) = limit {
            params.push(("limit".to_string(), l.to_string()));
        }
        push_opt_param(&mut params, "cursor", cursor);
        self.xrpc_query("tools.ozone.team.listMembers", &params, auth, opts)
            .await
    }

    pub async fn ozone_emit_event(
        &self,
        input: &EmitEventInput,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<ModEventView>, AtProtoApiError> {
        self.xrpc_procedure("tools.ozone.moderation.emitEvent", Some(input), auth, opts)
            .await
    }

    pub async fn ozone_query_events(
        &self,
        query: &OzoneQueryEventsParams,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<QueryEventsOutput>, AtProtoApiError> {
        let mut params = Vec::new();
        push_opt_param(&mut params, "subject", query.subject.as_deref());
        for t in &query.types {
            params.push(("types".to_string(), t.clone()));
        }
        if let Some(cb) = &query.created_by {
            params.push(("createdBy".to_string(), cb.as_str().to_string()));
        }
        push_opt_param(&mut params, "sortDirection", query.sort_direction.as_deref());
        if let Some(hc) = query.has_comment {
            params.push(("hasComment".to_string(), hc.to_string()));
        }
        if let Some(l) = query.limit {
            params.push(("limit".to_string(), l.to_string()));
        }
        push_opt_param(&mut params, "cursor", query.cursor.as_deref());
        self.xrpc_query("tools.ozone.moderation.queryEvents", &params, auth, opts)
            .await
    }

    pub async fn ozone_query_statuses(
        &self,
        query: &OzoneQueryStatusesParams,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<QueryStatusesOutput>, AtProtoApiError> {
        let mut params = Vec::new();
        push_opt_param(&mut params, "subject", query.subject.as_deref());
        if let Some(rs) = query.review_state {
            params.push((
                "reviewState".to_string(),
                ozone_review_state_str(rs).to_string(),
            ));
        }
        if let Some(td) = query.takendown {
            params.push(("takendown".to_string(), td.to_string()));
        }
        if let Some(ap) = query.appealed {
            params.push(("appealed".to_string(), ap.to_string()));
        }
        for tag in &query.tags {
            params.push(("tags".to_string(), tag.clone()));
        }
        for ex in &query.exclude_tags {
            params.push(("excludeTags".to_string(), ex.clone()));
        }
        if let Some(mp) = query.min_priority_score {
            params.push(("minPriorityScore".to_string(), mp.to_string()));
        }
        if let Some(om) = query.only_muted {
            params.push(("onlyMuted".to_string(), om.to_string()));
        }
        if let Some(l) = query.limit {
            params.push(("limit".to_string(), l.to_string()));
        }
        push_opt_param(&mut params, "cursor", query.cursor.as_deref());
        self.xrpc_query("tools.ozone.moderation.queryStatuses", &params, auth, opts)
            .await
    }

    pub async fn ozone_get_event(
        &self,
        id: i64,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<ModEventViewDetail>, AtProtoApiError> {
        let params = vec![("id".to_string(), id.to_string())];
        self.xrpc_query("tools.ozone.moderation.getEvent", &params, auth, opts)
            .await
    }

    pub async fn ozone_get_record(
        &self,
        uri: &AtUri,
        cid: Option<&CidV1>,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<OzoneRecordViewDetail>, AtProtoApiError> {
        let mut params = vec![("uri".to_string(), uri.as_str().to_string())];
        if let Some(c) = cid {
            params.push(("cid".to_string(), c.to_string()));
        }
        self.xrpc_query("tools.ozone.moderation.getRecord", &params, auth, opts)
            .await
    }

    pub async fn ozone_get_repo(
        &self,
        did: &Did,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<OzoneRepoViewDetail>, AtProtoApiError> {
        let params = vec![("did".to_string(), did.as_str().to_string())];
        self.xrpc_query("tools.ozone.moderation.getRepo", &params, auth, opts)
            .await
    }

    pub async fn ozone_search_repos(
        &self,
        q: Option<&str>,
        limit: Option<u32>,
        cursor: Option<&str>,
        auth: Option<&AtProtoAuth>,
        opts: Option<&AtProtoRequestOptions>,
    ) -> Result<XrpcResponse<OzoneSearchReposOutput>, AtProtoApiError> {
        let mut params = Vec::new();
        push_opt_param(&mut params, "q", q);
        if let Some(l) = limit {
            params.push(("limit".to_string(), l.to_string()));
        }
        push_opt_param(&mut params, "cursor", cursor);
        self.xrpc_query("tools.ozone.moderation.searchRepos", &params, auth, opts)
            .await
    }
}

// ---------------------------------------------------------------------------
// Jetstream WS `/subscribe` Client + Bounded Zstd Decompression
// ---------------------------------------------------------------------------

/// Subscription configuration for Jetstream `WS /subscribe`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JetstreamSubscribeOptions {
    pub wanted_collections: Vec<NsidPattern>,
    pub wanted_dids: Vec<Did>,
    pub cursor: Option<i64>,
    pub compress: bool,
    pub max_message_size_bytes: Option<u64>,
    pub require_hello: bool,
    pub zstd_dictionary: Option<Vec<u8>>,
}

/// Formats and validates a Jetstream `ws://` or `wss://` `/subscribe` URL from an HTTP(S) base URL.
pub fn format_jetstream_ws_url(
    base_http_url: &str,
    opts: &JetstreamSubscribeOptions,
) -> Result<String, AtProtoApiError> {
    if opts.wanted_collections.len() > MAX_JETSTREAM_WANTED_COLLECTIONS {
        return Err(AtProtoApiError::InvalidInput(format!(
            "Jetstream wantedCollections {} exceeds max {MAX_JETSTREAM_WANTED_COLLECTIONS}",
            opts.wanted_collections.len()
        )));
    }
    if opts.wanted_dids.len() > MAX_JETSTREAM_WANTED_DIDS {
        return Err(AtProtoApiError::InvalidInput(format!(
            "Jetstream wantedDids {} exceeds max {MAX_JETSTREAM_WANTED_DIDS}",
            opts.wanted_dids.len()
        )));
    }

    let normalized = resolve_atproto_base_url(None, base_http_url);
    let ws_base = if let Some(rest) = normalized.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = normalized.strip_prefix("http://") {
        format!("ws://{rest}")
    } else if normalized.starts_with("wss://") || normalized.starts_with("ws://") {
        normalized
    } else {
        return Err(AtProtoApiError::InvalidInput(format!(
            "Unsupported Jetstream base URL scheme: '{base_http_url}'"
        )));
    };

    let mut params: Vec<(String, String)> = Vec::new();
    for pat in &opts.wanted_collections {
        params.push(("wantedCollections".to_string(), pat.to_string()));
    }
    for did in &opts.wanted_dids {
        params.push(("wantedDids".to_string(), did.as_str().to_string()));
    }
    if let Some(c) = opts.cursor {
        params.push(("cursor".to_string(), c.to_string()));
    }
    if opts.compress {
        params.push(("compress".to_string(), "true".to_string()));
    }
    if let Some(max_bytes) = opts.max_message_size_bytes {
        params.push(("maxMessageSizeBytes".to_string(), max_bytes.to_string()));
    }
    if opts.require_hello {
        params.push(("requireHello".to_string(), "true".to_string()));
    }

    Ok(format!(
        "{}/subscribe{}",
        ws_base.trim_end_matches('/'),
        build_query_string(&params)
    ))
}

/// Decompresses a zstd-encoded Jetstream binary frame with a hard `16 MiB` upper bound.
pub fn decompress_jetstream_payload(
    compressed: &[u8],
    dictionary: Option<&[u8]>,
) -> Result<Vec<u8>, AtProtoApiError> {
    let cap = (MAX_JETSTREAM_DECOMPRESSED_BYTES as u64) + 1;
    let mut out = Vec::new();
    match dictionary {
        Some(dict) if !dict.is_empty() => {
            let decoder = zstd::stream::Decoder::with_dictionary(compressed, dict).map_err(|e| {
                AtProtoApiError::Serialization(format!("Jetstream zstd dict decoder init: {e}"))
            })?;
            decoder
                .take(cap)
                .read_to_end(&mut out)
                .map_err(|e| AtProtoApiError::Serialization(format!("Jetstream zstd decode: {e}")))?;
        }
        _ => {
            let decoder = zstd::stream::Decoder::new(compressed).map_err(|e| {
                AtProtoApiError::Serialization(format!("Jetstream zstd decoder init: {e}"))
            })?;
            decoder
                .take(cap)
                .read_to_end(&mut out)
                .map_err(|e| AtProtoApiError::Serialization(format!("Jetstream zstd decode: {e}")))?;
        }
    }
    if out.len() > MAX_JETSTREAM_DECOMPRESSED_BYTES {
        return Err(AtProtoApiError::Serialization(format!(
            "Jetstream decompressed payload exceeded max {MAX_JETSTREAM_DECOMPRESSED_BYTES} bytes"
        )));
    }
    Ok(out)
}

/// Async Jetstream WebSocket connector inheriting `HttpClient` proxy & TLS setup.
#[derive(Clone)]
pub struct JetstreamClient {
    base_url: String,
    http_client: HttpClient,
}

impl JetstreamClient {
    pub fn new(http_client: HttpClient, base_url_override: Option<String>) -> Self {
        let base_url = resolve_atproto_base_url(base_url_override.as_deref(), &http_client.base_url);
        Self {
            base_url,
            http_client,
        }
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub async fn connect(
        &self,
        opts: &JetstreamSubscribeOptions,
    ) -> Result<JetstreamStream, AtProtoApiError> {
        let ws_url = format_jetstream_ws_url(&self.base_url, opts)?;
        let compress = opts.compress;
        let dict = opts.zstd_dictionary.clone();
        let proxy = self.http_client.proxy();

        let ws_stream = self
            .http_client
            .run_on_tokio(async move {
                crate::ensure_rustls_crypto_provider();
                let mut req = ws_url.as_str().into_client_request().map_err(|e| {
                    HttpClientError::Api {
                        status: 400,
                        message: format!("Invalid Jetstream WS request: {e}"),
                    }
                })?;
                if compress {
                    req.headers_mut().insert(
                        HeaderName::from_static("socket-encoding"),
                        HeaderValue::from_static("zstd"),
                    );
                }

                let stream: WebSocketStream<MaybeTlsStream<TcpStream>> = match proxy {
                    Some(ref cfg) if !cfg.is_direct() => {
                        let parsed = reqwest::Url::parse(&ws_url).map_err(|e| {
                            HttpClientError::Proxy(format!("Invalid Jetstream WS URL: {e}"))
                        })?;
                        let host = parsed
                            .host_str()
                            .ok_or_else(|| {
                                HttpClientError::Proxy("Jetstream WS URL missing host".into())
                            })?
                            .trim_matches(|c| c == '[' || c == ']')
                            .to_string();
                        let port = parsed.port_or_known_default().unwrap_or_else(|| {
                            if parsed.scheme().eq_ignore_ascii_case("wss") {
                                443
                            } else {
                                80
                            }
                        });
                        match open_tunneled_tcp(&host, port, cfg).await {
                            Ok(tcp) => {
                                let (ws, _) = client_async_tls_with_config(req, tcp, None, None)
                                    .await
                                    .map_err(|e| HttpClientError::Api {
                                        status: 502,
                                        message: format!("Jetstream proxied WS handshake: {e}"),
                                    })?;
                                ws
                            }
                            Err(HttpClientError::Proxy(_)) if cfg.fallback_to_direct => {
                                let (ws, _) = connect_async(req).await.map_err(|e| {
                                    HttpClientError::Api {
                                        status: 502,
                                        message: format!("Jetstream WS connect: {e}"),
                                    }
                                })?;
                                ws
                            }
                            Err(e) => return Err(e),
                        }
                    }
                    _ => {
                        let (ws, _) = connect_async(req).await.map_err(|e| HttpClientError::Api {
                            status: 502,
                            message: format!("Jetstream WS connect: {e}"),
                        })?;
                        ws
                    }
                };
                Ok(stream)
            })
            .await
            .map_err(|e| match e {
                HttpClientError::Proxy(m) => AtProtoApiError::Proxy(m),
                other => AtProtoApiError::WebSocket(other.to_string()),
            })?;

        Ok(JetstreamStream {
            ws: ws_stream,
            zstd_dictionary: dict,
        })
    }
}

impl AtProtoClient {
    pub fn jetstream(&self) -> JetstreamClient {
        JetstreamClient::new(self.http_client.clone(), self.base_url_override.clone())
    }
}

/// Active live Jetstream WebSocket event stream (`WS /subscribe`).
pub struct JetstreamStream {
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
    zstd_dictionary: Option<Vec<u8>>,
}

impl JetstreamStream {
    /// Reads the next decoded `JetstreamEvent`, transparently handling Ping/Pong and zstd frames.
    pub async fn next_event(&mut self) -> Option<Result<JetstreamEvent, AtProtoApiError>> {
        loop {
            match self.ws.next().await? {
                Ok(WsMessage::Text(txt)) => {
                    let parsed = serde_json::from_str::<JetstreamEvent>(&txt).map_err(|e| {
                        AtProtoApiError::Serialization(format!("Invalid Jetstream JSON frame: {e}"))
                    });
                    return Some(parsed);
                }
                Ok(WsMessage::Binary(bin)) => {
                    let json_bytes = match decompress_jetstream_payload(
                        &bin,
                        self.zstd_dictionary.as_deref(),
                    ) {
                        Ok(b) => b,
                        Err(e) => return Some(Err(e)),
                    };
                    let parsed =
                        serde_json::from_slice::<JetstreamEvent>(&json_bytes).map_err(|e| {
                            AtProtoApiError::Serialization(format!(
                                "Invalid Jetstream zstd JSON frame: {e}"
                            ))
                        });
                    return Some(parsed);
                }
                Ok(WsMessage::Ping(payload)) => {
                    if let Err(e) = self.ws.send(WsMessage::Pong(payload)).await {
                        return Some(Err(AtProtoApiError::WebSocket(format!(
                            "Jetstream pong send error: {e}"
                        ))));
                    }
                }
                Ok(WsMessage::Pong(_)) | Ok(WsMessage::Frame(_)) => continue,
                Ok(WsMessage::Close(_)) => return None,
                Err(e) => {
                    return Some(Err(AtProtoApiError::WebSocket(format!(
                        "Jetstream read error: {e}"
                    ))));
                }
            }
        }
    }

    /// Sends a dynamic `options_update` JSON frame to adjust subscribed collections/DIDs live.
    pub async fn send_options_update(
        &mut self,
        update: &JetstreamOptionsUpdate,
    ) -> Result<(), AtProtoApiError> {
        update
            .validate()
            .map_err(|e| AtProtoApiError::InvalidInput(format!("Invalid options_update: {e}")))?;
        let text = serde_json::to_string(update).map_err(|e| {
            AtProtoApiError::Serialization(format!("Serialize options_update: {e}"))
        })?;
        self.ws
            .send(WsMessage::Text(text))
            .await
            .map_err(|e| AtProtoApiError::WebSocket(format!("Jetstream options_update send: {e}")))
    }

    /// Gracefully closes the Jetstream WebSocket connection.
    pub async fn close(&mut self) -> Result<(), AtProtoApiError> {
        self.ws
            .close(None)
            .await
            .map_err(|e| AtProtoApiError::WebSocket(format!("Jetstream close: {e}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_resolve_atproto_base_url_and_defaults() {
        assert_eq!(DEFAULT_ATPROTO_BASE_URL, "https://connect.ombhrum.com");
        assert_eq!(
            resolve_atproto_base_url(None, ""),
            "https://connect.ombhrum.com"
        );
        assert_eq!(
            resolve_atproto_base_url(None, "https://connect.ombhrum.com/"),
            "https://connect.ombhrum.com"
        );
        assert_eq!(
            resolve_atproto_base_url(Some("bsky.social/"), "https://connect.ombhrum.com"),
            "http://bsky.social"
        );
        assert_eq!(
            resolve_atproto_base_url(Some("https://pds.example.com/"), "http://127.0.0.1:8080"),
            "https://pds.example.com"
        );
    }

    #[test]
    fn test_nsid_and_header_security_validators() {
        assert!(validate_xrpc_nsid("app.bsky.feed.getTimeline").is_ok());
        assert!(validate_xrpc_nsid("../admin").is_err());
        assert!(validate_xrpc_nsid("com.atproto.repo.getRecord/../evil").is_err());
        assert!(validate_xrpc_nsid("com.atproto/evil").is_err());
        assert!(validate_xrpc_nsid("com.atproto.repo.getRecord?x=1").is_err());
        assert!(validate_xrpc_nsid("com.atproto.%2e%2e").is_err());

        assert!(validate_xrpc_header_value("Authorization", "tok123").is_ok());
        assert!(validate_xrpc_header_value("Authorization", "tok\r\nX-Evil: 1").is_err());
        assert!(validate_xrpc_header_value("Authorization", "tok\nnext").is_err());
        assert!(validate_xrpc_header_value("Authorization", "tok\u{00a0}nbsp").is_err());

        assert!(validate_atproto_proxy("did:web:ozone.example.com#atproto_labeler").is_ok());
        assert!(validate_atproto_proxy("did:web:ozone.example.com").is_err());
        assert!(validate_atproto_proxy("not-a-did#svc").is_err());
        assert!(validate_atproto_proxy("did:web:ozone.example.com#bad\r\n").is_err());
    }

    #[test]
    fn test_accept_labelers_rfc9651_and_cap_20() {
        let did1 = Did::parse("did:plc:ewvi7nxzyoun6zhxrhs64oiz").expect("valid did");
        let did2 = Did::parse("did:web:ozone.example.com").expect("valid did");
        let hdr = format_accept_labelers(&[
            AcceptLabelerSpec::new(did1.clone(), false),
            AcceptLabelerSpec::new(did2.clone(), true),
        ])
        .expect("format");
        assert_eq!(
            hdr,
            "did:plc:ewvi7nxzyoun6zhxrhs64oiz, did:web:ozone.example.com;redact"
        );
        let too_many: Vec<_> = (0..=MAX_ACCEPT_LABELERS)
            .map(|_| AcceptLabelerSpec::new(did1.clone(), false))
            .collect();
        assert!(format_accept_labelers(&too_many).is_err());
    }

    #[test]
    fn test_classify_xrpc_404_and_error_fallback_rules() {
        let html_404 = classify_xrpc_non_success(404, Some("text/html"), "<html>404</html>");
        assert!(html_404.should_fallback_to_local());

        let empty_404 = classify_xrpc_non_success(404, None, "");
        assert!(empty_404.should_fallback_to_local());

        let domain_404 = classify_xrpc_non_success(
            404,
            Some("application/json"),
            r#"{"error":"RecordNotFound","message":"post missing"}"#,
        );
        assert!(!domain_404.should_fallback_to_local());
        assert_eq!(domain_404.xrpc_error_code(), Some("RecordNotFound"));

        let expired_401 = classify_xrpc_non_success(
            401,
            Some("application/json"),
            r#"{"error":"ExpiredToken","message":"token expired"}"#,
        );
        assert!(!expired_401.should_fallback_to_local());
        assert!(expired_401.is_expired_token());

        let bad_gw = classify_xrpc_non_success(502, Some("text/html"), "<html>Bad Gateway</html>");
        assert!(!bad_gw.should_fallback_to_local());
        assert_eq!(bad_gw.http_status(), Some(502));
    }

    #[test]
    fn test_jetstream_url_zstd_image_proxy_and_richtext_helpers() {
        let opts = JetstreamSubscribeOptions {
            wanted_collections: vec![NsidPattern::parse("app.bsky.feed.*").expect("pat")],
            wanted_dids: vec![Did::parse("did:plc:ewvi7nxzyoun6zhxrhs64oiz").expect("did")],
            cursor: Some(123_456),
            compress: true,
            max_message_size_bytes: Some(65_536),
            require_hello: true,
            zstd_dictionary: None,
        };
        let url = format_jetstream_ws_url("https://connect.ombhrum.com/", &opts).expect("ws url");
        assert!(url.starts_with("wss://connect.ombhrum.com/subscribe?"));
        assert!(url.contains("wantedCollections=app.bsky.feed.%2A"));
        assert!(url.contains("compress=true"));
        assert!(url.contains("requireHello=true"));

        let compressed = zstd::stream::encode_all(&b"{\"kind\":\"commit\"}"[..], 3).expect("zstd");
        let decompressed = decompress_jetstream_payload(&compressed, None).expect("decomp");
        assert_eq!(decompressed, b"{\"kind\":\"commit\"}");

        let cid = CidV1::cid_for_dag_cbor(b"hello");
        let did = Did::parse("did:plc:ewvi7nxzyoun6zhxrhs64oiz").expect("did");
        let img_url = image_proxy_url("https://connect.ombhrum.com", "avatar", &did, &cid).expect("img");
        assert!(img_url.starts_with("https://connect.ombhrum.com/img/avatar/"));
        assert!(image_proxy_url("https://connect.ombhrum.com", "../evil", &did, &cid).is_err());

        let sample = "你好👨‍👩‍👧‍👦 @alice.bsky.social #rust";
        assert_eq!(count_bsky_graphemes(sample), 28);
        let facets = extract_bsky_facets("Check https://bsky.app #rust");
        assert_eq!(facets.len(), 2);
    }
}
