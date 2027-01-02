use crate::net::http_client::{HttpClient, HttpClientError};
use crate::net::http_helpers::percent_encode_rfc3986;
use fabushi_proto::user_vault::{
    AccountWrapKeyResponse, ApproveDeviceSyncRequest, ArchiveLocalBotReplyRequest,
    ArchiveLocalBotReplyResponse, DeviceSyncActionResponse, DeviceSyncRequestBody,
    DeviceSyncRequestResponse, DeviceSyncStatusResponse, PendingDeviceSyncListResponse,
    UpsertUserVaultItemRequest, UpsertUserVaultItemResponse, UpsertUserVaultItemV2Request,
    UserVaultEnvelopeResponse, UserVaultEnvelopeV2Response, UserVaultKeyEnvelopeDto,
    UserVaultKeyEnvelopeV2Dto, UserVaultSyncPullResponse, UserVaultSyncPullV2Response,
    is_legacy_v1_sync_pull_category,
};
use reqwest::Method;

impl HttpClient {
    pub async fn get_user_vault_envelope(
        &self,
        token: &str,
    ) -> Result<UserVaultEnvelopeResponse, HttpClientError> {
        self.request_json(
            Method::GET,
            "/api/v1/user-vault/envelope",
            Some(token),
            None::<&()>,
        )
        .await
    }

    pub async fn get_user_vault_envelope_v2(
        &self,
        token: &str,
    ) -> Result<UserVaultEnvelopeV2Response, HttpClientError> {
        self.request_json(
            Method::GET,
            "/api/v1/user-vault/envelope",
            Some(token),
            None::<&()>,
        )
        .await
    }

    pub async fn get_user_vault_account_wrap_key(
        &self,
        token: &str,
    ) -> Result<AccountWrapKeyResponse, HttpClientError> {
        self.request_json(
            Method::GET,
            "/api/v1/user-vault/account-wrap-key",
            Some(token),
            None::<&()>,
        )
        .await
    }

    pub async fn put_user_vault_envelope(
        &self,
        token: &str,
        envelope: &UserVaultKeyEnvelopeDto,
    ) -> Result<UserVaultEnvelopeResponse, HttpClientError> {
        self.request_json(
            Method::PUT,
            "/api/v1/user-vault/envelope",
            Some(token),
            Some(envelope),
        )
        .await
    }

    pub async fn put_user_vault_envelope_v2(
        &self,
        token: &str,
        envelope: &UserVaultKeyEnvelopeV2Dto,
    ) -> Result<UserVaultEnvelopeV2Response, HttpClientError> {
        self.request_json(
            Method::PUT,
            "/api/v1/user-vault/envelope",
            Some(token),
            Some(envelope),
        )
        .await
    }

    pub async fn pull_user_vault_items(
        &self,
        token: &str,
        since_revision: Option<i64>,
        category: Option<&str>,
    ) -> Result<UserVaultSyncPullResponse, HttpClientError> {
        let mut params = Vec::new();
        if let Some(rev) = since_revision {
            params.push(format!("since_revision={rev}"));
        }
        let has_explicit_category = category.map(str::trim).is_some_and(|s| !s.is_empty());
        if let Some(cat) = category.map(str::trim).filter(|s| !s.is_empty()) {
            params.push(format!("category={}", percent_encode_rfc3986(cat)));
        }
        let path = if params.is_empty() {
            "/api/v1/user-vault/items".to_string()
        } else {
            format!("/api/v1/user-vault/items?{}", params.join("&"))
        };
        let mut resp: UserVaultSyncPullResponse = self
            .request_json(Method::GET, &path, Some(token), None::<&()>)
            .await?;
        if !has_explicit_category {
            // Forward-compatibility for legacy v1 sync consumers: advance `latest_revision`
            // across all items while skipping unknown Envelope v2/future categories without
            // overwriting or deleting them.
            let max_item_rev = resp.items.iter().map(|i| i.revision).max().unwrap_or(0);
            resp.latest_revision = resp.latest_revision.max(max_item_rev);
            resp.items
                .retain(|item| is_legacy_v1_sync_pull_category(&item.category));
        }
        Ok(resp)
    }

    pub async fn pull_user_vault_items_v2(
        &self,
        token: &str,
        since_revision: Option<i64>,
        category: Option<&str>,
    ) -> Result<UserVaultSyncPullV2Response, HttpClientError> {
        let mut params = Vec::new();
        if let Some(rev) = since_revision {
            params.push(format!("since_revision={rev}"));
        }
        if let Some(cat) = category.map(str::trim).filter(|s| !s.is_empty()) {
            params.push(format!("category={}", percent_encode_rfc3986(cat)));
        }
        let path = if params.is_empty() {
            "/api/v1/user-vault/items".to_string()
        } else {
            format!("/api/v1/user-vault/items?{}", params.join("&"))
        };
        self.request_json(Method::GET, &path, Some(token), None::<&()>)
            .await
    }

    pub async fn put_user_vault_item(
        &self,
        token: &str,
        category: &str,
        item_key: &str,
        req: &UpsertUserVaultItemRequest,
    ) -> Result<UpsertUserVaultItemResponse, HttpClientError> {
        let path = format!(
            "/api/v1/user-vault/items/{}/{}",
            percent_encode_rfc3986(category.trim()),
            percent_encode_rfc3986(item_key.trim())
        );
        self.request_json(Method::PUT, &path, Some(token), Some(req))
            .await
    }

    pub async fn put_user_vault_item_v2(
        &self,
        token: &str,
        category: &str,
        item_key: &str,
        req: &UpsertUserVaultItemV2Request,
    ) -> Result<UpsertUserVaultItemResponse, HttpClientError> {
        let path = format!(
            "/api/v1/user-vault/items/{}/{}",
            percent_encode_rfc3986(category.trim()),
            percent_encode_rfc3986(item_key.trim())
        );
        self.request_json(Method::PUT, &path, Some(token), Some(req))
            .await
    }

    pub async fn delete_user_vault_item(
        &self,
        token: &str,
        category: &str,
        item_key: &str,
        expected_revision: Option<i64>,
    ) -> Result<UpsertUserVaultItemResponse, HttpClientError> {
        let mut path = format!(
            "/api/v1/user-vault/items/{}/{}",
            percent_encode_rfc3986(category.trim()),
            percent_encode_rfc3986(item_key.trim())
        );
        if let Some(rev) = expected_revision {
            path.push_str(&format!("?expected_revision={rev}"));
        }
        self.request_json(Method::DELETE, &path, Some(token), None::<&()>)
            .await
    }

    pub async fn archive_local_bot_reply(
        &self,
        token: &str,
        chat_id: i64,
        req: &ArchiveLocalBotReplyRequest,
    ) -> Result<ArchiveLocalBotReplyResponse, HttpClientError> {
        let path = format!("/api/v1/chats/{}/messages/archive-local-bot-reply", chat_id);
        self.request_json(Method::POST, &path, Some(token), Some(req))
            .await
    }

    pub async fn device_sync_request(
        &self,
        token: &str,
        req: &DeviceSyncRequestBody,
    ) -> Result<DeviceSyncRequestResponse, HttpClientError> {
        self.request_json(
            Method::POST,
            "/api/v1/user-vault/device-sync/request",
            Some(token),
            Some(req),
        )
        .await
    }

    pub async fn device_sync_pending(
        &self,
        token: &str,
    ) -> Result<PendingDeviceSyncListResponse, HttpClientError> {
        self.request_json(
            Method::GET,
            "/api/v1/user-vault/device-sync/pending",
            Some(token),
            None::<&()>,
        )
        .await
    }

    pub async fn device_sync_approve(
        &self,
        token: &str,
        request_id: &str,
        req: &ApproveDeviceSyncRequest,
    ) -> Result<DeviceSyncActionResponse, HttpClientError> {
        let path = format!(
            "/api/v1/user-vault/device-sync/{}/approve",
            percent_encode_rfc3986(request_id.trim())
        );
        self.request_json(Method::POST, &path, Some(token), Some(req))
            .await
    }

    pub async fn device_sync_deny(
        &self,
        token: &str,
        request_id: &str,
    ) -> Result<DeviceSyncActionResponse, HttpClientError> {
        let path = format!(
            "/api/v1/user-vault/device-sync/{}/deny",
            percent_encode_rfc3986(request_id.trim())
        );
        self.request_json(Method::POST, &path, Some(token), None::<&()>)
            .await
    }

    pub async fn device_sync_status(
        &self,
        token: &str,
        request_id: &str,
    ) -> Result<DeviceSyncStatusResponse, HttpClientError> {
        let path = format!(
            "/api/v1/user-vault/device-sync/{}/status",
            percent_encode_rfc3986(request_id.trim())
        );
        self.request_json(Method::GET, &path, Some(token), None::<&()>)
            .await
    }
}
