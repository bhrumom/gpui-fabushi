//! HTTP client methods for the live server-published OpenBot Marketplace (`/api/v1/marketplace/*`).

use gpui_telegram_proto::marketplace::{
    CallMarketplaceToolRequest, CallMarketplaceToolResponse, ConnectMarketplaceAppRequest,
    ConnectMarketplaceAppResponse, ConnectorOAuthAttemptStatusResponse, MarketplaceAppListingDto,
    MarketplaceCatalogResponse, MarketplaceConnectionDto, MarketplaceInstallResponse,
    MarketplaceOAuthConfigResponse, PublishMarketplaceAppRequest, StartConnectorOAuthRequest,
    StartConnectorOAuthResponse,
};
use reqwest::Method;

use crate::net::http_client::{HttpClient, HttpClientError};
use crate::net::http_helpers::percent_encode_rfc3986;

impl HttpClient {
    pub async fn get_marketplace_catalog(
        &self,
        token: &str,
    ) -> Result<MarketplaceCatalogResponse, HttpClientError> {
        self.request_json(
            Method::GET,
            "/api/v1/marketplace/catalog",
            Some(token),
            Option::<&()>::None,
        )
        .await
    }

    pub async fn connect_marketplace_app(
        &self,
        token: &str,
        req: &ConnectMarketplaceAppRequest,
    ) -> Result<ConnectMarketplaceAppResponse, HttpClientError> {
        self.request_json(
            Method::POST,
            "/api/v1/marketplace/connections/connect",
            Some(token),
            Some(req),
        )
        .await
    }

    pub async fn disconnect_marketplace_app(
        &self,
        token: &str,
        app_id: &str,
    ) -> Result<serde_json::Value, HttpClientError> {
        let path = format!(
            "/api/v1/marketplace/connections/{}",
            percent_encode_rfc3986(app_id)
        );
        self.request_json(Method::DELETE, &path, Some(token), Option::<&()>::None)
            .await
    }

    pub async fn delete_mcp_server(
        &self,
        token: &str,
        server_id: &str,
    ) -> Result<serde_json::Value, HttpClientError> {
        let path = format!("/api/v1/mcp/servers/{}", percent_encode_rfc3986(server_id));
        self.request_json(Method::DELETE, &path, Some(token), Option::<&()>::None)
            .await
    }
}
