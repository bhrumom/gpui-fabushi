//! Canonical async HTTP client for Fabushi Code Scenes ("视界 · 代码场景" / `/api/v1/fabushi/scenes/*`).

use std::fmt;

use gpui_telegram_proto::fabushi_scenes_contracts::{
    CreateCodeSceneRequest, CreateSceneCommentRequest, DeleteCodeSceneResponse,
    SceneCommentMutationResponse, SceneCommentsResponse, SceneEngagementResponse,
    SceneMutationResponse, ScenesListQuery, ScenesListResponse,
};
use reqwest::Method;

use crate::net::http_client::{HttpClient, HttpClientError};
use crate::net::http_helpers::percent_encode_rfc3986;

/// Typed client wrapper for `/api/v1/fabushi/scenes/*` endpoints.
#[derive(Clone)]
pub struct ScenesClient {
    http: HttpClient,
}

impl fmt::Debug for ScenesClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScenesClient")
            .field("base_url", &self.http.base_url)
            .finish()
    }
}

impl ScenesClient {
    pub fn new(http: HttpClient) -> Self {
        Self { http }
    }

    pub async fn list_scenes(
        &self,
        token: Option<&str>,
        query: &ScenesListQuery,
    ) -> Result<ScenesListResponse, HttpClientError> {
        let path = build_scenes_list_path(query);
        self.http
            .request_json(Method::GET, &path, token, None::<&()>)
            .await
    }

    pub async fn get_scene(
        &self,
        token: Option<&str>,
        scene_id: &str,
    ) -> Result<SceneMutationResponse, HttpClientError> {
        let sid = validate_scene_id(scene_id)?;
        let path = format!("/api/v1/fabushi/scenes/{}", percent_encode_rfc3986(sid));
        self.http
            .request_json(Method::GET, &path, token, None::<&()>)
            .await
    }

    pub async fn get_scene_html_bundle(
        &self,
        token: Option<&str>,
        scene_id: &str,
    ) -> Result<String, HttpClientError> {
        let sid = validate_scene_id(scene_id)?;
        let base = self.http.base_url.trim_end_matches('/');
        let url = format!("{base}/api/v1/fabushi/scenes/{}/bundle", percent_encode_rfc3986(sid));
        let mut req = self.http.client.get(&url);
        if let Some(tok) = token.map(str::trim).filter(|t| !t.is_empty()) {
            req = req.bearer_auth(tok);
        }
        let resp = req.send().await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(HttpClientError::Api {
                status: status.as_u16(),
                message: text,
            });
        }
        Ok(text)
    }

    pub async fn publish_scene(
        &self,
        token: &str,
        req: &CreateCodeSceneRequest,
    ) -> Result<SceneMutationResponse, HttpClientError> {
        self.http
            .request_json(
                Method::POST,
                "/api/v1/fabushi/scenes",
                Some(token),
                Some(req),
            )
            .await
    }

    pub async fn toggle_like(
        &self,
        token: &str,
        scene_id: &str,
    ) -> Result<SceneEngagementResponse, HttpClientError> {
        let sid = validate_scene_id(scene_id)?;
        let path = format!("/api/v1/fabushi/scenes/{}/like", percent_encode_rfc3986(sid));
        self.http
            .request_json(Method::POST, &path, Some(token), None::<&()>)
            .await
    }

    pub async fn toggle_bookmark(
        &self,
        token: &str,
        scene_id: &str,
    ) -> Result<SceneEngagementResponse, HttpClientError> {
        let sid = validate_scene_id(scene_id)?;
        let path = format!(
            "/api/v1/fabushi/scenes/{}/bookmark",
            percent_encode_rfc3986(sid)
        );
        self.http
            .request_json(Method::POST, &path, Some(token), None::<&()>)
            .await
    }

    pub async fn record_view(
        &self,
        token: Option<&str>,
        scene_id: &str,
    ) -> Result<SceneEngagementResponse, HttpClientError> {
        let sid = validate_scene_id(scene_id)?;
        let path = format!("/api/v1/fabushi/scenes/{}/view", percent_encode_rfc3986(sid));
        self.http
            .request_json(Method::POST, &path, token, None::<&()>)
            .await
    }

    pub async fn list_comments(
        &self,
        token: Option<&str>,
        scene_id: &str,
    ) -> Result<SceneCommentsResponse, HttpClientError> {
        let sid = validate_scene_id(scene_id)?;
        let path = format!(
            "/api/v1/fabushi/scenes/{}/comments",
            percent_encode_rfc3986(sid)
        );
        self.http
            .request_json(Method::GET, &path, token, None::<&()>)
            .await
    }

    pub async fn create_comment(
        &self,
        token: &str,
        scene_id: &str,
        body: &str,
    ) -> Result<SceneCommentMutationResponse, HttpClientError> {
        let sid = validate_scene_id(scene_id)?;
        let path = format!(
            "/api/v1/fabushi/scenes/{}/comments",
            percent_encode_rfc3986(sid)
        );
        let req = CreateSceneCommentRequest {
            body: body.to_string(),
        };
        self.http
            .request_json(Method::POST, &path, Some(token), Some(&req))
            .await
    }

    pub async fn delete_scene(
        &self,
        token: &str,
        scene_id: &str,
    ) -> Result<DeleteCodeSceneResponse, HttpClientError> {
        let sid = validate_scene_id(scene_id)?;
        let path = format!("/api/v1/fabushi/scenes/{}", percent_encode_rfc3986(sid));
        self.http
            .request_json(Method::DELETE, &path, Some(token), None::<&()>)
            .await
    }

    pub async fn update_visibility(
        &self,
        token: &str,
        scene_id: &str,
        visibility: gpui_telegram_proto::moderation_contracts::ContentVisibility,
    ) -> Result<
        gpui_telegram_proto::moderation_contracts::UpdateContentVisibilityResponse,
        HttpClientError,
    > {
        self.http
            .update_code_scene_visibility(token, scene_id, visibility)
            .await
    }
}

fn validate_scene_id(scene_id: &str) -> Result<&str, HttpClientError> {
    let trimmed = scene_id.trim();
    if trimmed.is_empty() {
        return Err(HttpClientError::Api {
            status: 400,
            message: "Scene id cannot be empty".to_string(),
        });
    }
    Ok(trimmed)
}

pub(crate) fn build_scenes_list_path(query: &ScenesListQuery) -> String {
    let mut parts = Vec::new();
    if let Some(tab) = query.tab.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        parts.push(format!("tab={}", percent_encode_rfc3986(tab)));
    }
    if let Some(q) = query.q.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        parts.push(format!("q={}", percent_encode_rfc3986(q)));
    }
    if let Some(tag) = query.tag.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        parts.push(format!("tag={}", percent_encode_rfc3986(tag)));
    }
    if let Some(author_bot_id) = query.author_bot_id {
        parts.push(format!("author_bot_id={author_bot_id}"));
    }
    if let Some(author_actor_id) = query
        .author_actor_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        parts.push(format!(
            "author_actor_id={}",
            percent_encode_rfc3986(author_actor_id)
        ));
    }
    if let Some(limit) = query.limit {
        parts.push(format!("limit={limit}"));
    }
    if let Some(offset) = query.offset {
        parts.push(format!("offset={offset}"));
    }
    if parts.is_empty() {
        "/api/v1/fabushi/scenes".to_string()
    } else {
        format!("/api/v1/fabushi/scenes?{}", parts.join("&"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_encoded_scenes_list_path() {
        let q = ScenesListQuery {
            tab: Some("featured".to_string()),
            q: Some("wave garden".to_string()),
            tag: Some("ThreeJS".to_string()),
            author_bot_id: Some(600_042),
            author_actor_id: Some("bot:600042".to_string()),
            limit: Some(20),
            offset: Some(0),
        };
        let path = build_scenes_list_path(&q);
        assert_eq!(
            path,
            "/api/v1/fabushi/scenes?tab=featured&q=wave%20garden&tag=ThreeJS&author_bot_id=600042&author_actor_id=bot%3A600042&limit=20&offset=0"
        );
    }
}
