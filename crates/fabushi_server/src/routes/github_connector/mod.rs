//! Official GitHub MCP Server parity driver for Fabushi's native `connector:github`.
//!
//! Preserves 100% backward compatibility for all 16 original `github_*` tools while expanding
//! coverage to match the official `github/github-mcp-server` v2 toolsets:
//! - Context & Users (`github_get_user`, `github_teams`, `github_search`)
//! - Repositories & Git (`github_list_repos`, `github_get_repo`, `github_create_repository`,
//!   `github_fork_repository`, `github_delete_repository`, `github_get_file_contents`,
//!   `github_create_or_update_file`, `github_delete_file`, `github_push_files`,
//!   `github_list_branches`, `github_create_branch`, `github_delete_branch`,
//!   `github_list_commits`, `github_get_commit`, `github_compare_commits`,
//!   `github_get_repository_tree`, `github_releases_and_tags`,
//!   `github_list_repository_collaborators`, `github_search_code`)
//! - Pull Requests (`github_list_pull_requests`, `github_get_pull_request`,
//!   `github_create_pull_request`, `github_merge_pull_request`, `github_update_pull_request`,
//!   `github_update_pull_request_branch`, `github_pull_request_read`,
//!   `github_pull_request_review`, `github_enable_pull_request_auto_merge`,
//!   `github_search_pull_requests`)
//! - Issues & Labels (`github_list_issues`, `github_create_issue`, `github_add_comment`,
//!   `github_issue_read`, `github_issue_write`, `github_labels`, `github_search_issues`)
//! - GitHub Actions (`github_actions_list`, `github_actions_get`,
//!   `github_actions_run_trigger`, `github_get_job_logs`)
//! - Collaboration & Security (`github_gists`, `github_notifications`,
//!   `github_stargazers`, `github_security_alerts`)

mod actions;
mod collab;
mod issues;
mod pulls;
mod repos;
mod schemas;

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;

use serde_json::{Value as JsonValue, json};

use crate::routes::marketplace_support::{
    DriverResult, MarketplaceDriverError, api_base, encode_github_path_segment,
    encode_github_repo_path, github_api_request, parse_github_response, redact_secrets,
};

pub use schemas::github_connector_tools;

pub async fn execute_github_connector_tool(
    http: &reqwest::Client,
    credential: &str,
    metadata: &BTreeMap<String, String>,
    tool_name: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let base = api_base(metadata, "https://api.github.com");
    let tok = credential.trim();
    if tok.is_empty() {
        return Err(MarketplaceDriverError::Unauthorized(
            "GitHub connector access token is missing. Connect GitHub in Marketplace > Apps > GitHub.".into(),
        ));
    }

    match tool_name {
        // Repositories, Git, Tags, Releases & Search
        "github_get_user"
        | "github_list_repos"
        | "github_get_repo"
        | "github_create_repository"
        | "github_fork_repository"
        | "github_delete_repository"
        | "github_get_file_contents"
        | "github_create_or_update_file"
        | "github_delete_file"
        | "github_push_files"
        | "github_list_branches"
        | "github_create_branch"
        | "github_delete_branch"
        | "github_list_commits"
        | "github_get_commit"
        | "github_compare_commits"
        | "github_get_repository_tree"
        | "github_releases_and_tags"
        | "github_list_repository_collaborators"
        | "github_search_code"
        | "github_search" => repos::execute(http, &base, tok, tool_name, args).await,

        // Pull Requests
        "github_list_pull_requests"
        | "github_get_pull_request"
        | "github_create_pull_request"
        | "github_merge_pull_request"
        | "github_update_pull_request"
        | "github_update_pull_request_branch"
        | "github_pull_request_read"
        | "github_pull_request_review"
        | "github_enable_pull_request_auto_merge"
        | "github_search_pull_requests" => pulls::execute(http, &base, tok, tool_name, args).await,

        // Issues & Labels
        "github_list_issues"
        | "github_create_issue"
        | "github_add_comment"
        | "github_issue_read"
        | "github_issue_write"
        | "github_labels"
        | "github_search_issues" => issues::execute(http, &base, tok, tool_name, args).await,

        // GitHub Actions
        "github_actions_list"
        | "github_actions_get"
        | "github_actions_run_trigger"
        | "github_get_job_logs" => actions::execute(http, &base, tok, tool_name, args).await,

        // Gists, Notifications, Stargazers, Teams & Security Alerts
        "github_gists"
        | "github_notifications"
        | "github_stargazers"
        | "github_teams"
        | "github_security_alerts" => collab::execute(http, &base, tok, tool_name, args).await,

        _ => Err(MarketplaceDriverError::NotFound(format!(
            "Unknown native connector tool '{tool_name}' for connector 'github'."
        ))),
    }
}

pub(super) fn opt_str<'a>(args: &'a JsonValue, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

pub(super) fn require_str<'a>(args: &'a JsonValue, key: &str) -> DriverResult<&'a str> {
    opt_str(args, key)
        .ok_or_else(|| MarketplaceDriverError::Validation(format!("{key} is required")))
}

pub(super) fn require_u64(args: &JsonValue, key: &str) -> DriverResult<u64> {
    args.get(key)
        .and_then(JsonValue::as_u64)
        .ok_or_else(|| MarketplaceDriverError::Validation(format!("{key} is required")))
}

pub(super) fn opt_u64(args: &JsonValue, key: &str) -> Option<u64> {
    args.get(key).and_then(JsonValue::as_u64)
}

pub(super) fn opt_bool(args: &JsonValue, key: &str) -> Option<bool> {
    args.get(key).and_then(JsonValue::as_bool)
}

pub(super) fn opt_string_vec(args: &JsonValue, key: &str) -> Option<Vec<String>> {
    args.get(key).and_then(JsonValue::as_array).map(|arr| {
        arr.iter()
            .filter_map(JsonValue::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect()
    })
}

pub(super) fn page_params(args: &JsonValue, default_per_page: u64, max_per_page: u64) -> (u64, u64) {
    let per_page = args
        .get("per_page")
        .or_else(|| args.get("perPage"))
        .and_then(JsonValue::as_u64)
        .unwrap_or(default_per_page)
        .clamp(1, max_per_page);
    let page = args
        .get("page")
        .and_then(JsonValue::as_u64)
        .unwrap_or(1)
        .max(1);
    (page, per_page)
}

pub(super) fn repo_url(base: &str, owner: &str, repo: &str, suffix: &str) -> String {
    format!(
        "{base}/repos/{}/{}{suffix}",
        encode_github_path_segment(owner),
        encode_github_path_segment(repo)
    )
}

pub(super) fn graphql_endpoint(base: &str) -> String {
    let trimmed = base.trim_end_matches('/');
    if let Some(prefix) = trimmed.strip_suffix("/api/v3") {
        format!("{prefix}/api/graphql")
    } else {
        format!("{trimmed}/graphql")
    }
}

pub(super) async fn execute_github_graphql(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    query: &str,
    variables: JsonValue,
    repo_hint: Option<&str>,
) -> DriverResult<JsonValue> {
    let url = graphql_endpoint(base);
    let resp = github_api_request(http.post(&url), tok)
        .json(&json!({ "query": query, "variables": variables }))
        .send()
        .await
        .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
    let val = parse_github_response(resp, repo_hint).await?;
    if let Some(errors) = val.get("errors").and_then(JsonValue::as_array) {
        if !errors.is_empty() {
            let msgs: Vec<String> = errors
                .iter()
                .filter_map(|e| e.get("message").and_then(JsonValue::as_str))
                .map(redact_secrets)
                .collect();
            let combined = if msgs.is_empty() {
                "GitHub GraphQL mutation failed".to_string()
            } else {
                msgs.join("; ")
            };
            return Err(MarketplaceDriverError::Execution(format!(
                "GitHub GraphQL error: {combined}"
            )));
        }
    }
    Ok(val.get("data").cloned().unwrap_or(JsonValue::Null))
}

pub(super) async fn parse_github_empty_or_json(
    resp: reqwest::Response,
    repo_hint: Option<&str>,
) -> DriverResult<JsonValue> {
    let status = resp.status();
    if status == reqwest::StatusCode::NO_CONTENT || status == reqwest::StatusCode::ACCEPTED || status == reqwest::StatusCode::RESET_CONTENT {
        let text = resp.text().await.unwrap_or_default();
        if text.trim().is_empty() {
            return Ok(json!({ "ok": true, "status": status.as_u16() }));
        }
        return Ok(
            serde_json::from_str(&text).unwrap_or_else(|_| json!({ "ok": true, "status": status.as_u16() }))
        );
    }
    parse_github_response(resp, repo_hint).await
}

pub(super) fn encode_ref_path(git_ref: &str) -> String {
    encode_github_repo_path(git_ref)
}


pub(super) fn has_next_page(resp: &reqwest::Response) -> bool {
    crate::routes::marketplace_support::response_has_next_link(resp.headers()).unwrap_or(false)
}
