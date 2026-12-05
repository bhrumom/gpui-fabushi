use crate::client::TelegramClient;
use crate::net::http_client::{HttpClient, HttpClientError};
use crate::net::http_helpers::percent_encode_rfc3986;
use gpui_telegram_proto::automation_apps::{
    AutomationAppDetail, InstallAutomationAppResponse, InstalledAutomationApp,
    ListAutomationAppsResponse, ListInstalledAutomationAppsResponse, PublishAutomationAppRequest,
    RecordAutomationRunRequest, RecordAutomationRunResponse, UninstallAutomationAppResponse,
};
use reqwest::Method;

const MAX_CLIENT_APP_ID_LEN: usize = 128;

fn validate_client_app_id(raw_app_id: &str) -> Result<&str, HttpClientError> {
    let app_id = raw_app_id.trim();
    if app_id.is_empty()
        || app_id.len() > MAX_CLIENT_APP_ID_LEN
        || app_id.eq_ignore_ascii_case("installed")
        || !app_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(HttpClientError::Api {
            status: 400,
            message: "app_id must be 1..=128 characters of [a-zA-Z0-9_-] and cannot be 'installed'"
                .to_string(),
        });
    }
    Ok(app_id)
}

impl HttpClient {
    pub async fn publish_automation_app(
        &self,
        token: &str,
        req: &PublishAutomationAppRequest,
    ) -> Result<AutomationAppDetail, HttpClientError> {
        self.request_json(
            Method::POST,
            "/api/v1/automation-apps",
            Some(token),
            Some(req),
        )
        .await
    }

    pub async fn search_automation_apps(
        &self,
        token: Option<&str>,
        query: Option<&str>,
        category: Option<&str>,
        domain: Option<&str>,
        limit: Option<u32>,
        offset: Option<u32>,
    ) -> Result<ListAutomationAppsResponse, HttpClientError> {
        let mut params = Vec::new();
        if let Some(q) = query.map(str::trim).filter(|s| !s.is_empty()) {
            params.push(format!("q={}", percent_encode_rfc3986(q)));
        }
        if let Some(cat) = category.map(str::trim).filter(|s| !s.is_empty()) {
            params.push(format!("category={}", percent_encode_rfc3986(cat)));
        }
        if let Some(dom) = domain.map(str::trim).filter(|s| !s.is_empty()) {
            params.push(format!("domain={}", percent_encode_rfc3986(dom)));
        }
        if let Some(lim) = limit {
            params.push(format!("limit={lim}"));
        }
        if let Some(off) = offset {
            params.push(format!("offset={off}"));
        }
        let path = if params.is_empty() {
            "/api/v1/automation-apps".to_string()
        } else {
            format!("/api/v1/automation-apps?{}", params.join("&"))
        };
        self.request_json(Method::GET, &path, token, None::<&()>)
            .await
    }

    pub async fn list_installed_automation_apps(
        &self,
        token: &str,
    ) -> Result<ListInstalledAutomationAppsResponse, HttpClientError> {
        self.request_json(
            Method::GET,
            "/api/v1/automation-apps/installed",
            Some(token),
            None::<&()>,
        )
        .await
    }

    pub async fn get_automation_app(
        &self,
        token: Option<&str>,
        app_id: &str,
    ) -> Result<AutomationAppDetail, HttpClientError> {
        let app_id = validate_client_app_id(app_id)?;
        let path = format!("/api/v1/automation-apps/{}", percent_encode_rfc3986(app_id));
        self.request_json(Method::GET, &path, token, None::<&()>)
            .await
    }

    pub async fn install_automation_app(
        &self,
        token: &str,
        app_id: &str,
    ) -> Result<InstallAutomationAppResponse, HttpClientError> {
        let app_id = validate_client_app_id(app_id)?;
        let path = format!(
            "/api/v1/automation-apps/{}/install",
            percent_encode_rfc3986(app_id)
        );
        self.request_json(Method::POST, &path, Some(token), None::<&()>)
            .await
    }

    pub async fn uninstall_automation_app(
        &self,
        token: &str,
        app_id: &str,
    ) -> Result<UninstallAutomationAppResponse, HttpClientError> {
        let app_id = validate_client_app_id(app_id)?;
        let path = format!(
            "/api/v1/automation-apps/{}/install",
            percent_encode_rfc3986(app_id)
        );
        self.request_json(Method::DELETE, &path, Some(token), None::<&()>)
            .await
    }

    pub async fn record_automation_app_run(
        &self,
        token: &str,
        app_id: &str,
        req: &RecordAutomationRunRequest,
    ) -> Result<RecordAutomationRunResponse, HttpClientError> {
        let app_id = validate_client_app_id(app_id)?;
        let path = format!(
            "/api/v1/automation-apps/{}/runs",
            percent_encode_rfc3986(app_id)
        );
        self.request_json(Method::POST, &path, Some(token), Some(req))
            .await
    }
}

impl TelegramClient {
    pub async fn publish_automation_app(
        &self,
        req: &PublishAutomationAppRequest,
    ) -> Result<AutomationAppDetail, HttpClientError> {
        let token = self.require_token()?;
        let detail = self.http_client.publish_automation_app(&token, req).await?;
        self.local_store
            .upsert_cached_automation_app(detail.clone());
        Ok(detail)
    }

    pub async fn search_automation_apps(
        &self,
        query: Option<&str>,
        category: Option<&str>,
        domain: Option<&str>,
        limit: Option<u32>,
        offset: Option<u32>,
    ) -> Result<ListAutomationAppsResponse, HttpClientError> {
        let tok = self.token();
        self.http_client
            .search_automation_apps(tok.as_deref(), query, category, domain, limit, offset)
            .await
    }

    pub async fn get_automation_app(
        &self,
        app_id: &str,
    ) -> Result<AutomationAppDetail, HttpClientError> {
        let app_id = validate_client_app_id(app_id)?;
        let tok = self.token();
        let detail = self
            .http_client
            .get_automation_app(tok.as_deref(), app_id)
            .await?;
        if !detail.app_id.trim().is_empty() {
            self.local_store
                .upsert_cached_automation_app(detail.clone());
        }
        Ok(detail)
    }

    pub async fn install_automation_app(
        &self,
        app_id: &str,
    ) -> Result<InstallAutomationAppResponse, HttpClientError> {
        let app_id = validate_client_app_id(app_id)?;
        let token = self.require_token()?;
        let resp = self
            .http_client
            .install_automation_app(&token, app_id)
            .await?;
        if !resp.app.app_id.trim().is_empty() {
            self.local_store
                .upsert_installed_automation_app(resp.app.clone());
        }
        Ok(resp)
    }

    pub async fn uninstall_automation_app(
        &self,
        app_id: &str,
    ) -> Result<UninstallAutomationAppResponse, HttpClientError> {
        let app_id = validate_client_app_id(app_id)?;
        let token = self.require_token()?;
        let resp = self
            .http_client
            .uninstall_automation_app(&token, app_id)
            .await?;
        let key = if resp.app_id.trim().is_empty() {
            app_id
        } else {
            resp.app_id.trim()
        };
        self.local_store.remove_installed_automation_app(key);
        Ok(resp)
    }

    pub async fn list_installed_automation_apps(
        &self,
    ) -> Result<ListInstalledAutomationAppsResponse, HttpClientError> {
        let token = self.require_token()?;
        let resp = self
            .http_client
            .list_installed_automation_apps(&token)
            .await?;
        self.local_store
            .replace_installed_automation_apps(resp.apps.clone());
        Ok(resp)
    }

    pub async fn record_automation_app_run(
        &self,
        app_id: &str,
        req: &RecordAutomationRunRequest,
    ) -> Result<RecordAutomationRunResponse, HttpClientError> {
        let app_id = validate_client_app_id(app_id)?;
        let token = self.require_token()?;
        let resp = self
            .http_client
            .record_automation_app_run(&token, app_id, req)
            .await?;
        let key = if resp.app_id.trim().is_empty() {
            app_id
        } else {
            resp.app_id.trim()
        };
        self.local_store
            .mark_automation_app_run(key, resp.last_run_at_ms);
        Ok(resp)
    }

    pub fn list_installed_automation_apps_cached(&self) -> Vec<InstalledAutomationApp> {
        self.local_store.list_installed_automation_apps()
    }

    pub fn get_cached_automation_app(&self, app_id: &str) -> Option<AutomationAppDetail> {
        self.local_store.get_cached_automation_app(app_id.trim())
    }
}
