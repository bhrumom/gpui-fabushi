use crate::client::TelegramClient;
use crate::net::http_client::{HttpClient, HttpClientError, SearchResultItemDto};
use crate::net::http_helpers::percent_encode_rfc3986;
use gpui_telegram_proto::contracts::SearchHitDto;
use gpui_telegram_proto::miniapp_contracts::{
    AcceptMiniAppTosRequest, AllowSendMessageRequest, AllowSendMessageResponse, BlockBotRequest,
    BotPublicProfileDto, BotRegistryEntry, BotTokenResponse, CanSendMessageResponse,
    ChatCallbackRequest, CloudStorageDeleteRequest, CloudStorageItem, CloudStorageSetRequest,
    CreateBotRequest, CreateFabushiBotRequest, CreateMiniAppRequest, FabushiBotCreateResponse,
    FabushiBotSummaryDto, InstallMiniAppRequest, LaunchMiniAppRequest, MiniAppActionRequest,
    MiniAppActionResponse, MiniAppCapabilityManifest, MiniAppEntry, MiniAppLaunchContext,
    MiniAppLaunchMode, MiniAppResourceSpec, NaturalLanguageCreateRequest,
    NaturalLanguageCreateResponse, PatchFabushiBotRequest, PeerBotActionResult,
    PublicBotRuntimeBundleDto, ValidateInitDataRequest, ValidateInitDataResponse,
    WebMcpToolDescriptor, sanitize_webapp_custom_url,
};
use hmac::{Hmac, Mac};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

/// Response returned by `GET /api/v1/fabushi/miniapps/{bot}/{short}/manifest`.
///
/// The top-level payload flattens the merged FAMAP v1 [`MiniAppCapabilityManifest`]
/// alongside declared/runtime provenance fields.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MiniAppManifestResponse {
    #[serde(flatten)]
    pub manifest: MiniAppCapabilityManifest,
    #[serde(default)]
    pub bot_username: String,
    #[serde(default)]
    pub web_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capability_manifest: Option<MiniAppCapabilityManifest>,
    #[serde(default)]
    pub discovered_tools: Vec<WebMcpToolDescriptor>,
    #[serde(default)]
    pub discovered_resources: Vec<MiniAppResourceSpec>,
    #[serde(default)]
    pub capabilities_updated_at: i64,
}

impl MiniAppManifestResponse {
    /// Applies fetched manifest and discovered capability metadata onto a cached [`MiniAppEntry`].
    pub fn apply_to_entry(&self, entry: &mut MiniAppEntry) {
        if let Some(ref declared) = self.capability_manifest {
            entry.capability_manifest = Some(declared.clone());
        } else if !self.manifest.tools.is_empty()
            || !self.manifest.resources.is_empty()
            || !self.manifest.domain_keywords.is_empty()
            || self.manifest.prompt_guidance.is_some()
        {
            entry.capability_manifest = Some(self.manifest.clone());
        }
        if let Some(ref url) = self.manifest_url {
            entry.manifest_url = Some(url.clone());
        }
        if !self.discovered_tools.is_empty() {
            entry.discovered_tools = self.discovered_tools.clone();
        }
        if !self.discovered_resources.is_empty() {
            entry.discovered_resources = self.discovered_resources.clone();
        }
        if self.capabilities_updated_at > entry.capabilities_updated_at {
            entry.capabilities_updated_at = self.capabilities_updated_at;
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GlobalCatalogSearchResponse {
    #[serde(default)]
    pub query: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub total: usize,
    #[serde(default)]
    pub hits: Vec<SearchHitDto>,
    #[serde(default)]
    pub results: Vec<SearchResultItemDto>,
    #[serde(default)]
    pub apps: Vec<MiniAppEntry>,
    #[serde(default)]
    pub bots: Vec<BotRegistryEntry>,
}

fn clean_bot_username(raw: &str) -> String {
    raw.trim().trim_start_matches('@').to_string()
}

fn miniapp_base_path(bot_username: &str, short_name: &str) -> String {
    let clean_bot = clean_bot_username(bot_username);
    format!(
        "/api/v1/miniapps/{}/{}",
        percent_encode_rfc3986(&clean_bot),
        percent_encode_rfc3986(short_name.trim())
    )
}

fn fabushi_miniapp_manifest_path(bot_username: &str, short_name: &str) -> String {
    let clean_bot = clean_bot_username(bot_username);
    format!(
        "/api/v1/fabushi/miniapps/{}/{}/manifest",
        percent_encode_rfc3986(&clean_bot),
        percent_encode_rfc3986(short_name.trim())
    )
}

fn percent_decode_component(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
        } else if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
            if let Some(val) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(val);
                i += 3;
                continue;
            }
            out.push(bytes[i]);
            i += 1;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).to_string()
}

fn to_hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Computes the exact Telegram Mini App HMAC-SHA256 signature:
/// `secret_key = HMAC_SHA256("WebAppData", bot_token)`
/// `hash = hex(HMAC_SHA256(secret_key, data_check_string))`
pub fn compute_telegram_init_data_hash(data_check_string: &str, bot_token: &str) -> String {
    let mut secret_mac =
        HmacSha256::new_from_slice(b"WebAppData").expect("HMAC accepts arbitrary key length");
    secret_mac.update(bot_token.as_bytes());
    let secret_key = secret_mac.finalize().into_bytes();

    let mut data_mac =
        HmacSha256::new_from_slice(&secret_key).expect("HMAC accepts 32-byte secret key");
    data_mac.update(data_check_string.as_bytes());
    to_hex_lower(&data_mac.finalize().into_bytes())
}

/// Builds Telegram's `data_check_string` (sorted `key=value` lines excluding `hash`) and extracts `hash`.
pub fn parse_init_data_check_string(raw_query_string: &str) -> Result<(String, String), String> {
    let mut pairs: Vec<(String, String)> = Vec::new();
    let mut provided_hash: Option<String> = None;
    for part in raw_query_string.trim().trim_start_matches('?').split('&') {
        if part.is_empty() {
            continue;
        }
        let (raw_k, raw_v) = match part.split_once('=') {
            Some((k, v)) => (k, v),
            None => (part, ""),
        };
        let key = percent_decode_component(raw_k);
        let val = percent_decode_component(raw_v);
        if key == "hash" {
            provided_hash = Some(val);
        } else {
            pairs.push((key, val));
        }
    }
    let hash = provided_hash
        .filter(|h| !h.is_empty())
        .ok_or_else(|| "Missing 'hash' parameter in initData".to_string())?;
    pairs.sort_by(|a, b| a.0.cmp(&b.0));
    let data_check_string = pairs
        .into_iter()
        .map(|(k, v)| format!("{}={}", k, v))
        .collect::<Vec<_>>()
        .join("\n");
    Ok((data_check_string, hash))
}

/// Verifies a Telegram Mini App `initData` query string against `bot_token`.
pub fn verify_telegram_init_data_hmac(
    raw_query_string: &str,
    bot_token: &str,
) -> Result<bool, String> {
    let (data_check_string, provided_hash) = parse_init_data_check_string(raw_query_string)?;
    let expected = compute_telegram_init_data_hash(&data_check_string, bot_token);
    let provided_lower = provided_hash.to_ascii_lowercase();
    if expected.len() != provided_lower.len() {
        return Ok(false);
    }
    let diff = expected
        .bytes()
        .zip(provided_lower.bytes())
        .fold(0u8, |acc, (a, b)| acc | (a ^ b));
    Ok(diff == 0)
}

impl HttpClient {
    pub async fn search_global_catalog(
        &self,
        token: &str,
        query: &str,
        category: Option<&str>,
    ) -> Result<GlobalCatalogSearchResponse, HttpClientError> {
        let mut path = format!("/api/v1/search?q={}", percent_encode_rfc3986(query));
        if let Some(cat) = category.filter(|c| !c.trim().is_empty()) {
            path.push_str("&category=");
            path.push_str(&percent_encode_rfc3986(cat.trim()));
        }
        self.request_json(Method::GET, &path, Some(token), None::<&()>)
            .await
    }

    pub async fn list_mini_apps(
        &self,
        token: &str,
        query: Option<&str>,
        category: Option<&str>,
    ) -> Result<Vec<MiniAppEntry>, HttpClientError> {
        let mut params = Vec::new();
        if let Some(q) = query.map(str::trim).filter(|s| !s.is_empty()) {
            params.push(format!("q={}", percent_encode_rfc3986(q)));
        }
        if let Some(cat) = category.map(str::trim).filter(|s| !s.is_empty()) {
            params.push(format!("category={}", percent_encode_rfc3986(cat)));
        }
        let path = if params.is_empty() {
            "/api/v1/miniapps".to_string()
        } else {
            format!("/api/v1/miniapps?{}", params.join("&"))
        };
        self.request_vec_or_field(
            Method::GET,
            &path,
            Some(token),
            &["apps", "miniapps", "items"],
        )
        .await
    }

    pub async fn list_installed_mini_apps(
        &self,
        token: &str,
    ) -> Result<Vec<MiniAppEntry>, HttpClientError> {
        self.request_vec_or_field(
            Method::GET,
            "/api/v1/miniapps/installed",
            Some(token),
            &["apps", "miniapps", "items"],
        )
        .await
    }

    pub async fn list_attach_menu_bots(
        &self,
        token: &str,
    ) -> Result<Vec<BotRegistryEntry>, HttpClientError> {
        self.request_vec_or_field(
            Method::GET,
            "/api/v1/bots/attach-menu",
            Some(token),
            &["bots", "items"],
        )
        .await
    }

    pub async fn list_my_bots(
        &self,
        token: &str,
    ) -> Result<Vec<BotRegistryEntry>, HttpClientError> {
        self.request_vec_or_field(
            Method::GET,
            "/api/v1/bots/my",
            Some(token),
            &["bots", "items"],
        )
        .await
    }

    pub async fn create_bot(
        &self,
        token: &str,
        req: &CreateBotRequest,
    ) -> Result<BotTokenResponse, HttpClientError> {
        self.request_json(Method::POST, "/api/v1/bots", Some(token), Some(req))
            .await
    }

    pub async fn list_fabushi_bots(
        &self,
        token: &str,
    ) -> Result<Vec<FabushiBotSummaryDto>, HttpClientError> {
        self.request_vec_or_field(
            Method::GET,
            "/api/v1/fabushi-bots",
            Some(token),
            &["bots", "items"],
        )
        .await
    }

    pub async fn get_fabushi_bot(
        &self,
        token: &str,
        bot_id: u64,
    ) -> Result<FabushiBotSummaryDto, HttpClientError> {
        let path = format!("/api/v1/fabushi-bots/{bot_id}");
        self.request_json(Method::GET, &path, Some(token), None::<&()>)
            .await
    }

    pub async fn get_fabushi_bot_public_runtime_bundle(
        &self,
        token: &str,
        bot_id: u64,
    ) -> Result<PublicBotRuntimeBundleDto, HttpClientError> {
        let path = format!("/api/v1/fabushi-bots/{bot_id}/public-runtime-bundle");
        self.request_json(Method::GET, &path, Some(token), None::<&()>)
            .await
    }

    pub async fn create_fabushi_bot(
        &self,
        token: &str,
        req: &CreateFabushiBotRequest,
    ) -> Result<FabushiBotCreateResponse, HttpClientError> {
        self.request_json(Method::POST, "/api/v1/fabushi-bots", Some(token), Some(req))
            .await
    }

    pub async fn patch_fabushi_bot(
        &self,
        token: &str,
        bot_id: u64,
        req: &PatchFabushiBotRequest,
    ) -> Result<FabushiBotSummaryDto, HttpClientError> {
        let path = format!("/api/v1/fabushi-bots/{bot_id}");
        self.request_json(Method::PATCH, &path, Some(token), Some(req))
            .await
    }

    pub async fn create_mini_app(
        &self,
        token: &str,
        req: &CreateMiniAppRequest,
    ) -> Result<MiniAppEntry, HttpClientError> {
        self.request_json(Method::POST, "/api/v1/miniapps", Some(token), Some(req))
            .await
    }

    pub async fn create_from_natural_language(
        &self,
        token: &str,
        prompt: &str,
    ) -> Result<NaturalLanguageCreateResponse, HttpClientError> {
        self.create_from_natural_language_with_avatar(token, prompt, None, None)
            .await
    }

    pub async fn create_from_natural_language_with_avatar(
        &self,
        token: &str,
        prompt: &str,
        avatar_shape: Option<String>,
        avatar_color: Option<String>,
    ) -> Result<NaturalLanguageCreateResponse, HttpClientError> {
        let req = NaturalLanguageCreateRequest {
            prompt: prompt.to_string(),
            avatar_shape,
            avatar_color,
        };
        self.request_json(
            Method::POST,
            "/api/v1/botfather/nl-create",
            Some(token),
            Some(&req),
        )
        .await
    }

    pub async fn install_mini_app(
        &self,
        token: &str,
        bot_username: &str,
        short_name: &str,
        allow_write_access: bool,
    ) -> Result<PeerBotActionResult, HttpClientError> {
        let path = format!("{}/install", miniapp_base_path(bot_username, short_name));
        let body = InstallMiniAppRequest { allow_write_access };
        self.request_json(Method::POST, &path, Some(token), Some(&body))
            .await
    }

    pub async fn uninstall_mini_app(
        &self,
        token: &str,
        bot_username: &str,
        short_name: &str,
    ) -> Result<PeerBotActionResult, HttpClientError> {
        let path = format!("{}/install", miniapp_base_path(bot_username, short_name));
        self.request_json(Method::DELETE, &path, Some(token), None::<&()>)
            .await
    }

    pub async fn launch_mini_app(
        &self,
        token: &str,
        bot_username: &str,
        short_name: &str,
        chat_id: Option<i64>,
        launch_mode: MiniAppLaunchMode,
        start_param: Option<&str>,
    ) -> Result<MiniAppLaunchContext, HttpClientError> {
        self.launch_mini_app_with_url(
            token,
            bot_username,
            short_name,
            chat_id,
            launch_mode,
            start_param,
            None,
        )
        .await
    }

    pub async fn launch_mini_app_with_url(
        &self,
        token: &str,
        bot_username: &str,
        short_name: &str,
        chat_id: Option<i64>,
        launch_mode: MiniAppLaunchMode,
        start_param: Option<&str>,
        custom_url: Option<&str>,
    ) -> Result<MiniAppLaunchContext, HttpClientError> {
        let path = format!("{}/launch", miniapp_base_path(bot_username, short_name));
        let body = LaunchMiniAppRequest {
            chat_id,
            launch_mode,
            start_param: start_param.map(|s| s.to_string()),
            custom_url: custom_url.and_then(sanitize_webapp_custom_url),
        };
        self.request_json(Method::POST, &path, Some(token), Some(&body))
            .await
    }

    pub async fn validate_mini_app_init_data(
        &self,
        token: &str,
        bot_username: &str,
        short_name: &str,
        init_data: &str,
    ) -> Result<ValidateInitDataResponse, HttpClientError> {
        let path = format!(
            "{}/validate-init-data",
            miniapp_base_path(bot_username, short_name)
        );
        let body = ValidateInitDataRequest {
            init_data: init_data.to_string(),
        };
        self.request_json(Method::POST, &path, Some(token), Some(&body))
            .await
    }

    pub async fn send_mini_app_action(
        &self,
        token: &str,
        bot_username: &str,
        short_name: &str,
        req: &MiniAppActionRequest,
    ) -> Result<MiniAppActionResponse, HttpClientError> {
        let path = format!("{}/action", miniapp_base_path(bot_username, short_name));
        self.request_json(Method::POST, &path, Some(token), Some(req))
            .await
    }

    pub async fn get_cloud_storage(
        &self,
        token: &str,
        bot_username: &str,
        short_name: &str,
    ) -> Result<Vec<CloudStorageItem>, HttpClientError> {
        let path = format!("{}/storage", miniapp_base_path(bot_username, short_name));
        self.request_vec_or_field(
            Method::GET,
            &path,
            Some(token),
            &["items", "cloud_storage", "storage"],
        )
        .await
    }

    pub async fn set_cloud_storage_item(
        &self,
        token: &str,
        bot_username: &str,
        short_name: &str,
        key: &str,
        value: &str,
    ) -> Result<CloudStorageItem, HttpClientError> {
        let path = format!("{}/storage", miniapp_base_path(bot_username, short_name));
        let body = CloudStorageSetRequest {
            key: key.to_string(),
            value: value.to_string(),
        };
        self.request_json(Method::PUT, &path, Some(token), Some(&body))
            .await
    }

    pub async fn delete_cloud_storage_item(
        &self,
        token: &str,
        bot_username: &str,
        short_name: &str,
        key: &str,
    ) -> Result<bool, HttpClientError> {
        let path = format!(
            "{}/storage?key={}",
            miniapp_base_path(bot_username, short_name),
            percent_encode_rfc3986(key)
        );
        let body = CloudStorageDeleteRequest {
            key: key.to_string(),
        };
        let val: serde_json::Value = self
            .request_json(Method::DELETE, &path, Some(token), Some(&body))
            .await?;
        Ok(val
            .get("deleted")
            .or_else(|| val.get("ok"))
            .and_then(|v| v.as_bool())
            .unwrap_or(true))
    }

    pub async fn send_chat_callback(
        &self,
        token: &str,
        chat_id: i64,
        msg_id: i64,
        callback_data: &str,
    ) -> Result<PeerBotActionResult, HttpClientError> {
        let path = format!("/api/v1/chats/{}/callback", chat_id);
        let body = ChatCallbackRequest {
            message_id: msg_id,
            callback_data: callback_data.to_string(),
        };
        self.request_json(Method::POST, &path, Some(token), Some(&body))
            .await
    }

    pub async fn get_bot_public_profile(
        &self,
        token: &str,
        target: &str,
    ) -> Result<BotPublicProfileDto, HttpClientError> {
        let path = format!(
            "/api/v1/bots/profile/{}",
            percent_encode_rfc3986(target.trim())
        );
        self.request_json(Method::GET, &path, Some(token), None::<&()>)
            .await
    }

    pub async fn list_recent_mini_apps(
        &self,
        token: &str,
    ) -> Result<Vec<MiniAppEntry>, HttpClientError> {
        self.request_vec_or_field(
            Method::GET,
            "/api/v1/miniapps/recent",
            Some(token),
            &["apps", "miniapps", "items", "recent"],
        )
        .await
    }

    pub async fn can_bot_send_message(
        &self,
        token: &str,
        bot_id: u64,
    ) -> Result<CanSendMessageResponse, HttpClientError> {
        let path = format!("/api/v1/bots/{bot_id}/can-send-message");
        self.request_json(Method::GET, &path, Some(token), None::<&()>)
            .await
    }

    pub async fn allow_bot_send_message(
        &self,
        token: &str,
        bot_id: u64,
        req: &AllowSendMessageRequest,
    ) -> Result<AllowSendMessageResponse, HttpClientError> {
        let path = format!("/api/v1/bots/{bot_id}/allow-send-message");
        self.request_json(Method::POST, &path, Some(token), Some(req))
            .await
    }

    pub async fn accept_mini_app_tos(
        &self,
        token: &str,
        bot_id: u64,
        req: &AcceptMiniAppTosRequest,
    ) -> Result<bool, HttpClientError> {
        let path = format!("/api/v1/bots/{bot_id}/accept-app-tos");
        let val: serde_json::Value = self
            .request_json(Method::POST, &path, Some(token), Some(req))
            .await?;
        Ok(val
            .as_bool()
            .or_else(|| val.get("ok").and_then(|v| v.as_bool()))
            .or_else(|| val.get("accepted").and_then(|v| v.as_bool()))
            .or_else(|| val.get("app_tos_accepted").and_then(|v| v.as_bool()))
            .unwrap_or(true))
    }

    pub async fn set_bot_blocked(
        &self,
        token: &str,
        bot_id: u64,
        blocked: bool,
    ) -> Result<bool, HttpClientError> {
        let path = format!("/api/v1/bots/{bot_id}/block");
        let body = BlockBotRequest { blocked };
        let val: serde_json::Value = self
            .request_json(Method::POST, &path, Some(token), Some(&body))
            .await?;
        Ok(val
            .as_bool()
            .or_else(|| val.get("ok").and_then(|v| v.as_bool()))
            .or_else(|| val.get("success").and_then(|v| v.as_bool()))
            .unwrap_or(true))
    }

    pub async fn get_miniapp_manifest(
        &self,
        token: &str,
        bot_username: &str,
        short_name: &str,
    ) -> Result<MiniAppManifestResponse, HttpClientError> {
        let path = fabushi_miniapp_manifest_path(bot_username, short_name);
        self.request_json(Method::GET, &path, Some(token), None::<&()>)
            .await
    }
}

impl TelegramClient {
    pub fn search_global_catalog<'a>(
        &'a self,
        query: &'a str,
        category: Option<&'a str>,
    ) -> impl std::future::Future<
        Output = std::result::Result<GlobalCatalogSearchResponse, HttpClientError>,
    > + Send
    + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.search_global_catalog_with_token(&token, expected_epoch, query, category)
                .await
        }
    }

    pub async fn list_mini_apps_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        query: Option<&str>,
        category: Option<&str>,
    ) -> std::result::Result<Vec<MiniAppEntry>, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client
            .list_mini_apps(token, query, category)
            .await
    }

    pub fn list_mini_apps<'a>(
        &'a self,
        query: Option<&'a str>,
        category: Option<&'a str>,
    ) -> impl std::future::Future<Output = std::result::Result<Vec<MiniAppEntry>, HttpClientError>>
    + Send
    + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.list_mini_apps_with_token(&token, expected_epoch, query, category)
                .await
        }
    }

    pub fn list_installed_mini_apps(
        &self,
    ) -> impl std::future::Future<Output = std::result::Result<Vec<MiniAppEntry>, HttpClientError>>
    + Send
    + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.list_installed_mini_apps_with_token(&token, expected_epoch)
                .await
        }
    }

    pub fn list_attach_menu_bots(
        &self,
    ) -> impl std::future::Future<
        Output = std::result::Result<Vec<BotRegistryEntry>, HttpClientError>,
    > + Send
    + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.list_attach_menu_bots_with_token(&token, expected_epoch)
                .await
        }
    }

    pub fn list_my_bots(
        &self,
    ) -> impl std::future::Future<
        Output = std::result::Result<Vec<BotRegistryEntry>, HttpClientError>,
    > + Send
    + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.list_my_bots_with_token(&token, expected_epoch).await
        }
    }

    pub fn create_bot<'a>(
        &'a self,
        req: &'a CreateBotRequest,
    ) -> impl std::future::Future<Output = std::result::Result<BotTokenResponse, HttpClientError>>
    + Send
    + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.create_bot_with_token(&token, expected_epoch, req)
                .await
        }
    }

    pub fn list_fabushi_bots(
        &self,
    ) -> impl std::future::Future<
        Output = std::result::Result<Vec<FabushiBotSummaryDto>, HttpClientError>,
    > + Send
    + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.list_fabushi_bots_with_token(&token, expected_epoch)
                .await
        }
    }

    pub fn get_fabushi_bot(
        &self,
        bot_id: u64,
    ) -> impl std::future::Future<
        Output = std::result::Result<FabushiBotSummaryDto, HttpClientError>,
    > + Send
    + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.get_fabushi_bot_with_token(&token, expected_epoch, bot_id)
                .await
        }
    }

    pub fn get_fabushi_bot_public_runtime_bundle(
        &self,
        bot_id: u64,
    ) -> impl std::future::Future<
        Output = std::result::Result<PublicBotRuntimeBundleDto, HttpClientError>,
    > + Send
    + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.get_fabushi_bot_public_runtime_bundle_with_token(&token, expected_epoch, bot_id)
                .await
        }
    }

    pub fn create_fabushi_bot<'a>(
        &'a self,
        req: &'a CreateFabushiBotRequest,
    ) -> impl std::future::Future<
        Output = std::result::Result<FabushiBotCreateResponse, HttpClientError>,
    > + Send
    + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.create_fabushi_bot_with_token(&token, expected_epoch, req)
                .await
        }
    }

    pub fn patch_fabushi_bot<'a>(
        &'a self,
        bot_id: u64,
        req: &'a PatchFabushiBotRequest,
    ) -> impl std::future::Future<
        Output = std::result::Result<FabushiBotSummaryDto, HttpClientError>,
    > + Send
    + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.patch_fabushi_bot_with_token(&token, expected_epoch, bot_id, req)
                .await
        }
    }

    pub fn create_mini_app<'a>(
        &'a self,
        req: &'a CreateMiniAppRequest,
    ) -> impl std::future::Future<Output = std::result::Result<MiniAppEntry, HttpClientError>> + Send + 'a
    {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client.create_mini_app(&token, req).await
        }
    }

    pub fn create_from_natural_language<'a>(
        &'a self,
        prompt: &'a str,
    ) -> impl std::future::Future<
        Output = std::result::Result<NaturalLanguageCreateResponse, HttpClientError>,
    > + Send
    + 'a {
        self.create_from_natural_language_with_avatar(prompt, None, None)
    }

    pub fn create_from_natural_language_with_avatar<'a>(
        &'a self,
        prompt: &'a str,
        avatar_shape: Option<String>,
        avatar_color: Option<String>,
    ) -> impl std::future::Future<
        Output = std::result::Result<NaturalLanguageCreateResponse, HttpClientError>,
    > + Send
    + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.create_from_natural_language_with_avatar_with_token(
                &token,
                expected_epoch,
                prompt,
                avatar_shape,
                avatar_color,
            )
            .await
        }
    }

    pub fn install_mini_app<'a>(
        &'a self,
        bot_username: &'a str,
        short_name: &'a str,
        allow_write_access: bool,
    ) -> impl std::future::Future<Output = std::result::Result<PeerBotActionResult, HttpClientError>>
    + Send
    + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.install_mini_app_with_token(
                &token,
                expected_epoch,
                bot_username,
                short_name,
                allow_write_access,
            )
            .await
        }
    }

    pub fn uninstall_mini_app<'a>(
        &'a self,
        bot_username: &'a str,
        short_name: &'a str,
    ) -> impl std::future::Future<Output = std::result::Result<PeerBotActionResult, HttpClientError>>
    + Send
    + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.uninstall_mini_app_with_token(&token, expected_epoch, bot_username, short_name)
                .await
        }
    }

    pub fn launch_mini_app<'a>(
        &'a self,
        bot_username: &'a str,
        short_name: &'a str,
        chat_id: Option<i64>,
        launch_mode: MiniAppLaunchMode,
        start_param: Option<&'a str>,
    ) -> impl std::future::Future<
        Output = std::result::Result<MiniAppLaunchContext, HttpClientError>,
    > + Send
    + 'a {
        self.launch_mini_app_with_url(
            bot_username,
            short_name,
            chat_id,
            launch_mode,
            start_param,
            None,
        )
    }

    pub fn launch_mini_app_with_url<'a>(
        &'a self,
        bot_username: &'a str,
        short_name: &'a str,
        chat_id: Option<i64>,
        launch_mode: MiniAppLaunchMode,
        start_param: Option<&'a str>,
        custom_url: Option<&'a str>,
    ) -> impl std::future::Future<
        Output = std::result::Result<MiniAppLaunchContext, HttpClientError>,
    > + Send
    + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.launch_mini_app_with_url_with_token(
                &token,
                expected_epoch,
                bot_username,
                short_name,
                chat_id,
                launch_mode,
                start_param,
                custom_url,
            )
            .await
        }
    }

    pub fn validate_mini_app_init_data<'a>(
        &'a self,
        bot_username: &'a str,
        short_name: &'a str,
        init_data: &'a str,
    ) -> impl std::future::Future<
        Output = std::result::Result<ValidateInitDataResponse, HttpClientError>,
    > + Send
    + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client
                .validate_mini_app_init_data(&token, bot_username, short_name, init_data)
                .await
        }
    }

    pub async fn send_mini_app_action_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        bot_username: &str,
        short_name: &str,
        req: &MiniAppActionRequest,
    ) -> std::result::Result<MiniAppActionResponse, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client
            .send_mini_app_action(token, bot_username, short_name, req)
            .await
    }

    pub fn send_mini_app_action<'a>(
        &'a self,
        bot_username: &'a str,
        short_name: &'a str,
        req: &'a MiniAppActionRequest,
    ) -> impl std::future::Future<
        Output = std::result::Result<MiniAppActionResponse, HttpClientError>,
    > + Send
    + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.send_mini_app_action_with_token(
                &token,
                expected_epoch,
                bot_username,
                short_name,
                req,
            )
            .await
        }
    }

    pub async fn get_cloud_storage_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        bot_username: &str,
        short_name: &str,
    ) -> std::result::Result<Vec<CloudStorageItem>, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client
            .get_cloud_storage(token, bot_username, short_name)
            .await
    }

    pub fn get_cloud_storage<'a>(
        &'a self,
        bot_username: &'a str,
        short_name: &'a str,
    ) -> impl std::future::Future<
        Output = std::result::Result<Vec<CloudStorageItem>, HttpClientError>,
    > + Send
    + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.get_cloud_storage_with_token(&token, expected_epoch, bot_username, short_name)
                .await
        }
    }

    pub async fn set_cloud_storage_item_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        bot_username: &str,
        short_name: &str,
        key: &str,
        value: &str,
    ) -> std::result::Result<CloudStorageItem, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client
            .set_cloud_storage_item(token, bot_username, short_name, key, value)
            .await
    }

    pub fn set_cloud_storage_item<'a>(
        &'a self,
        bot_username: &'a str,
        short_name: &'a str,
        key: &'a str,
        value: &'a str,
    ) -> impl std::future::Future<Output = std::result::Result<CloudStorageItem, HttpClientError>>
    + Send
    + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.set_cloud_storage_item_with_token(
                &token,
                expected_epoch,
                bot_username,
                short_name,
                key,
                value,
            )
            .await
        }
    }

    pub async fn delete_cloud_storage_item_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        bot_username: &str,
        short_name: &str,
        key: &str,
    ) -> std::result::Result<bool, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client
            .delete_cloud_storage_item(token, bot_username, short_name, key)
            .await
    }

    pub fn delete_cloud_storage_item<'a>(
        &'a self,
        bot_username: &'a str,
        short_name: &'a str,
        key: &'a str,
    ) -> impl std::future::Future<Output = std::result::Result<bool, HttpClientError>> + Send + 'a
    {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.delete_cloud_storage_item_with_token(
                &token,
                expected_epoch,
                bot_username,
                short_name,
                key,
            )
            .await
        }
    }

    pub fn send_chat_callback<'a>(
        &'a self,
        chat_id: i64,
        msg_id: i64,
        callback_data: &'a str,
    ) -> impl std::future::Future<Output = std::result::Result<PeerBotActionResult, HttpClientError>>
    + Send
    + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.send_chat_callback_with_token(
                &token,
                expected_epoch,
                chat_id,
                msg_id,
                callback_data,
            )
            .await
        }
    }

    pub fn get_bot_public_profile<'a>(
        &'a self,
        target: &'a str,
    ) -> impl std::future::Future<Output = std::result::Result<BotPublicProfileDto, HttpClientError>>
    + Send
    + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.get_bot_public_profile_with_token(&token, expected_epoch, target)
                .await
        }
    }

    pub fn list_recent_mini_apps(
        &self,
    ) -> impl std::future::Future<Output = std::result::Result<Vec<MiniAppEntry>, HttpClientError>>
    + Send
    + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.list_recent_mini_apps_with_token(&token, expected_epoch)
                .await
        }
    }

    pub fn can_bot_send_message(
        &self,
        bot_id: u64,
    ) -> impl std::future::Future<
        Output = std::result::Result<CanSendMessageResponse, HttpClientError>,
    > + Send
    + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client.can_bot_send_message(&token, bot_id).await
        }
    }

    pub async fn allow_bot_send_message_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        bot_id: u64,
        req: &AllowSendMessageRequest,
    ) -> std::result::Result<AllowSendMessageResponse, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client
            .allow_bot_send_message(token, bot_id, req)
            .await
    }

    pub fn allow_bot_send_message<'a>(
        &'a self,
        bot_id: u64,
        req: &'a AllowSendMessageRequest,
    ) -> impl std::future::Future<
        Output = std::result::Result<AllowSendMessageResponse, HttpClientError>,
    > + Send
    + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.allow_bot_send_message_with_token(&token, expected_epoch, bot_id, req)
                .await
        }
    }

    pub async fn accept_mini_app_tos_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        bot_id: u64,
        req: &AcceptMiniAppTosRequest,
    ) -> std::result::Result<bool, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client
            .accept_mini_app_tos(token, bot_id, req)
            .await
    }

    pub fn accept_mini_app_tos<'a>(
        &'a self,
        bot_id: u64,
        req: &'a AcceptMiniAppTosRequest,
    ) -> impl std::future::Future<Output = std::result::Result<bool, HttpClientError>> + Send + 'a
    {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.accept_mini_app_tos_with_token(&token, expected_epoch, bot_id, req)
                .await
        }
    }

    pub fn set_bot_blocked(
        &self,
        bot_id: u64,
        blocked: bool,
    ) -> impl std::future::Future<Output = std::result::Result<bool, HttpClientError>> + Send + '_
    {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.set_bot_blocked_with_token(&token, expected_epoch, bot_id, blocked)
                .await
        }
    }

    pub async fn search_global_catalog_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        query: &str,
        category: Option<&str>,
    ) -> std::result::Result<GlobalCatalogSearchResponse, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client
            .search_global_catalog(token, query, category)
            .await
    }

    pub async fn list_installed_mini_apps_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
    ) -> std::result::Result<Vec<MiniAppEntry>, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client.list_installed_mini_apps(token).await
    }

    pub async fn list_attach_menu_bots_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
    ) -> std::result::Result<Vec<BotRegistryEntry>, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client.list_attach_menu_bots(token).await
    }

    pub async fn list_my_bots_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
    ) -> std::result::Result<Vec<BotRegistryEntry>, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client.list_my_bots(token).await
    }

    pub async fn create_bot_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        req: &CreateBotRequest,
    ) -> std::result::Result<BotTokenResponse, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client.create_bot(token, req).await
    }

    pub async fn list_fabushi_bots_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
    ) -> std::result::Result<Vec<FabushiBotSummaryDto>, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client.list_fabushi_bots(token).await
    }

    pub async fn get_fabushi_bot_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        bot_id: u64,
    ) -> std::result::Result<FabushiBotSummaryDto, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client.get_fabushi_bot(token, bot_id).await
    }

    pub async fn get_fabushi_bot_public_runtime_bundle_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        bot_id: u64,
    ) -> std::result::Result<PublicBotRuntimeBundleDto, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client
            .get_fabushi_bot_public_runtime_bundle(token, bot_id)
            .await
    }

    pub async fn create_fabushi_bot_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        req: &CreateFabushiBotRequest,
    ) -> std::result::Result<FabushiBotCreateResponse, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client.create_fabushi_bot(token, req).await
    }

    pub async fn patch_fabushi_bot_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        bot_id: u64,
        req: &PatchFabushiBotRequest,
    ) -> std::result::Result<FabushiBotSummaryDto, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client.patch_fabushi_bot(token, bot_id, req).await
    }

    pub async fn create_from_natural_language_with_avatar_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        prompt: &str,
        avatar_shape: Option<String>,
        avatar_color: Option<String>,
    ) -> std::result::Result<NaturalLanguageCreateResponse, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client
            .create_from_natural_language_with_avatar(token, prompt, avatar_shape, avatar_color)
            .await
    }

    pub async fn install_mini_app_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        bot_username: &str,
        short_name: &str,
        allow_write_access: bool,
    ) -> std::result::Result<PeerBotActionResult, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client
            .install_mini_app(token, bot_username, short_name, allow_write_access)
            .await
    }

    pub async fn uninstall_mini_app_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        bot_username: &str,
        short_name: &str,
    ) -> std::result::Result<PeerBotActionResult, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client
            .uninstall_mini_app(token, bot_username, short_name)
            .await
    }

    pub async fn launch_mini_app_with_url_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        bot_username: &str,
        short_name: &str,
        chat_id: Option<i64>,
        launch_mode: MiniAppLaunchMode,
        start_param: Option<&str>,
        custom_url: Option<&str>,
    ) -> std::result::Result<MiniAppLaunchContext, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client
            .launch_mini_app_with_url(
                token,
                bot_username,
                short_name,
                chat_id,
                launch_mode,
                start_param,
                custom_url,
            )
            .await
    }

    pub async fn send_chat_callback_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        chat_id: i64,
        msg_id: i64,
        callback_data: &str,
    ) -> std::result::Result<PeerBotActionResult, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client
            .send_chat_callback(token, chat_id, msg_id, callback_data)
            .await
    }

    pub async fn get_bot_public_profile_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        target: &str,
    ) -> std::result::Result<BotPublicProfileDto, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client.get_bot_public_profile(token, target).await
    }

    pub async fn list_recent_mini_apps_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
    ) -> std::result::Result<Vec<MiniAppEntry>, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client.list_recent_mini_apps(token).await
    }

    pub async fn set_bot_blocked_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        bot_id: u64,
        blocked: bool,
    ) -> std::result::Result<bool, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client
            .set_bot_blocked(token, bot_id, blocked)
            .await
    }

    pub async fn get_miniapp_manifest_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        bot_username: &str,
        short_name: &str,
    ) -> std::result::Result<MiniAppManifestResponse, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client
            .get_miniapp_manifest(token, bot_username, short_name)
            .await
    }

    pub fn get_miniapp_manifest<'a>(
        &'a self,
        bot_username: &'a str,
        short_name: &'a str,
    ) -> impl std::future::Future<
        Output = std::result::Result<MiniAppManifestResponse, HttpClientError>,
    > + Send
    + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.get_miniapp_manifest_with_token(&token, expected_epoch, bot_username, short_name)
                .await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_fabushi_miniapp_manifest_path_and_response_deserialization() {
        assert_eq!(
            fabushi_miniapp_manifest_path("@fabushi_bot", "fabushi"),
            "/api/v1/fabushi/miniapps/fabushi_bot/fabushi/manifest"
        );

        let raw = serde_json::json!({
            "schema_version": 1,
            "app_id": "app_fabushi",
            "bot_username": "fabushi_bot",
            "short_name": "fabushi",
            "title": "全球法布施",
            "description": "Global Dharma Offering",
            "web_url": "https://fabushi.app/",
            "routing_policy": "primary_domain_surface",
            "server_action_url": "https://fabushi.app/api/v1/fabushi-miniapp/agent-action",
            "state_schema": { "type": "object" },
            "tools": [
                {
                    "name": "fabushi_send_dharma",
                    "title": "发送法布施",
                    "description": "Send a sutra",
                    "input_schema": { "type": "object", "properties": { "sutra": { "type": "string" } } },
                    "execution_surface": "hybrid",
                    "ui_mode": "pip",
                    "intents": ["发送金刚经"]
                }
            ],
            "resources": [
                {
                    "uri": "miniapp://fabushi/sutras",
                    "name": "Canonical Sutras",
                    "description": "8 sutras",
                    "mime_type": "application/json",
                    "read_only": true,
                    "inline_preview": "金刚经"
                }
            ],
            "domain_keywords": ["法布施", "金刚经"],
            "prompt_guidance": "Call fabushi_send_dharma directly.",
            "manifest_url": "https://fabushi.app/.well-known/fabushi-miniapp.json",
            "capability_manifest": {
                "schema_version": 1,
                "short_name": "fabushi",
                "title": "全球法布施",
                "tools": [
                    { "name": "fabushi_send_dharma", "description": "Send a sutra" }
                ]
            },
            "discovered_tools": [
                { "name": "fabushi_get_status", "description": "Status", "read_only": true }
            ],
            "discovered_resources": [
                { "uri": "miniapp://fabushi/sutras", "name": "Sutras" }
            ],
            "capabilities_updated_at": 1_733_500_200,
            "merged": { "tools": [], "resources": [] }
        });

        let parsed: MiniAppManifestResponse =
            serde_json::from_value(raw).expect("parse MiniAppManifestResponse");
        assert_eq!(parsed.bot_username, "fabushi_bot");
        assert_eq!(parsed.manifest.short_name.as_deref(), Some("fabushi"));
        assert_eq!(parsed.manifest.tools.len(), 1);
        assert_eq!(parsed.manifest.resources.len(), 1);
        assert_eq!(parsed.discovered_tools.len(), 1);
        assert_eq!(parsed.discovered_resources.len(), 1);
        assert_eq!(parsed.capabilities_updated_at, 1_733_500_200);

        let mut entry = MiniAppEntry::default();
        parsed.apply_to_entry(&mut entry);
        assert!(entry.capability_manifest.is_some());
        assert_eq!(
            entry.manifest_url.as_deref(),
            Some("https://fabushi.app/.well-known/fabushi-miniapp.json")
        );
        assert_eq!(entry.discovered_tools.len(), 1);
        assert_eq!(entry.discovered_resources.len(), 1);
        assert_eq!(entry.capabilities_updated_at, 1_733_500_200);
    }
}
