//! GitHub Gists, Notifications, Stargazers, Teams & Security Alerts tool implementations.
//!
//! Covers:
//! - `github_gists` (`list`, `get`, `create`, `update`)
//! - `github_notifications` (`list`, `get`, `mark_read`, `mark_done`, `mark_all_read`,
//!   `manage_subscription`, `manage_repo_subscription`)
//! - `github_stargazers` (`list_starred`, `star`, `unstar`)
//! - `github_teams` (`list_user_teams`, `list_org_teams`, `get_team_members`)
//! - `github_security_alerts` (`dependabot`, `code_scanning`, `secret_scanning` × `list`/`get`/`update`)

use serde_json::{Value as JsonValue, json};

use crate::routes::marketplace_support::{
    DriverResult, MarketplaceDriverError, encode_github_path_segment, github_api_request,
    parse_github_response, redact_secrets, require_gh_owner_repo,
};

use super::{
    opt_bool, opt_str, page_params, parse_github_empty_or_json, repo_url, require_str, require_u64,
};

pub(super) async fn execute(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    tool_name: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    match tool_name {
        "github_gists" => gists(http, base, tok, args).await,
        "github_notifications" => notifications(http, base, tok, args).await,
        "github_stargazers" => stargazers(http, base, tok, args).await,
        "github_teams" => teams(http, base, tok, args).await,
        "github_security_alerts" => security_alerts(http, base, tok, args).await,
        _ => Err(MarketplaceDriverError::NotFound(format!(
            "Unknown collaboration/security tool '{tool_name}'"
        ))),
    }
}

async fn gists(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let method = require_str(args, "method")?;
    let (page, per_page) = page_params(args, 30, 100);

    match method {
        "list" => {
            let url = if let Some(username) = opt_str(args, "username") {
                format!("{base}/users/{}/gists", encode_github_path_segment(username))
            } else {
                format!("{base}/gists")
            };
            let mut query = vec![
                ("per_page", per_page.to_string()),
                ("page", page.to_string()),
            ];
            if let Some(since) = opt_str(args, "since") {
                query.push(("since", since.to_string()));
            }
            let resp = github_api_request(http.get(&url), tok)
                .query(&query)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let has_more = super::has_next_page(&resp);
            let val = parse_github_response(resp, None).await?;
            let gists: Vec<JsonValue> = val
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .map(|g| {
                            let files: Vec<&str> = g
                                .get("files")
                                .and_then(JsonValue::as_object)
                                .map(|m| m.keys().map(String::as_str).collect())
                                .unwrap_or_default();
                            json!({
                                "id": g.get("id").cloned().unwrap_or(JsonValue::Null),
                                "description": g.get("description").cloned().unwrap_or(JsonValue::Null),
                                "public": g.get("public").cloned().unwrap_or(JsonValue::Null),
                                "files": files,
                                "created_at": g.get("created_at").cloned().unwrap_or(JsonValue::Null),
                                "updated_at": g.get("updated_at").cloned().unwrap_or(JsonValue::Null),
                                "html_url": g.get("html_url").cloned().unwrap_or(JsonValue::Null),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            Ok(json!({
                "page": page,
                "per_page": per_page,
                "count": gists.len(),
                "has_more": has_more,
                "gists": gists,
            }))
        }
        "get" => {
            let gist_id = require_str(args, "gist_id")?;
            let url = format!("{base}/gists/{}", encode_github_path_segment(gist_id));
            let resp = github_api_request(http.get(&url), tok)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_github_response(resp, None).await
        }
        "create" => {
            let filename = require_str(args, "filename")?;
            let content = args
                .get("content")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| MarketplaceDriverError::Validation("content is required".into()))?;
            let mut files = serde_json::Map::new();
            files.insert(filename.to_string(), json!({ "content": content }));
            let mut body = json!({
                "files": JsonValue::Object(files),
                "public": opt_bool(args, "public").unwrap_or(false),
            });
            if let Some(desc) = opt_str(args, "description") {
                body["description"] = json!(desc);
            }
            let url = format!("{base}/gists");
            let resp = github_api_request(http.post(&url), tok)
                .json(&body)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_github_response(resp, None).await
        }
        "update" => {
            let gist_id = require_str(args, "gist_id")?;
            let mut body = serde_json::Map::new();
            if let Some(desc) = opt_str(args, "description") {
                body.insert("description".into(), json!(desc));
            }
            if let Some(filename) = opt_str(args, "filename") {
                let content = args.get("content").and_then(JsonValue::as_str).ok_or_else(|| {
                    MarketplaceDriverError::Validation(
                        "content is required when filename is provided for gist update".into(),
                    )
                })?;
                let mut files = serde_json::Map::new();
                files.insert(filename.to_string(), json!({ "content": content }));
                body.insert("files".into(), JsonValue::Object(files));
            }
            let url = format!("{base}/gists/{}", encode_github_path_segment(gist_id));
            let resp = github_api_request(http.patch(&url), tok)
                .json(&JsonValue::Object(body))
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_github_response(resp, None).await
        }
        other => Err(MarketplaceDriverError::Validation(format!(
            "Unsupported github_gists method '{other}'"
        ))),
    }
}

async fn notifications(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let method = require_str(args, "method")?;
    let (page, per_page) = page_params(args, 30, 100);

    match method {
        "list" => {
            let url = if let (Some(owner), Some(repo)) = (opt_str(args, "owner"), opt_str(args, "repo"))
            {
                repo_url(base, owner, repo, "/notifications")
            } else {
                format!("{base}/notifications")
            };
            let mut query = vec![
                ("per_page", per_page.to_string()),
                ("page", page.to_string()),
            ];
            if let Some(all) = opt_bool(args, "all") {
                query.push(("all", all.to_string()));
            }
            if let Some(participating) = opt_bool(args, "participating") {
                query.push(("participating", participating.to_string()));
            }
            if let Some(since) = opt_str(args, "since") {
                query.push(("since", since.to_string()));
            }
            if let Some(before) = opt_str(args, "before") {
                query.push(("before", before.to_string()));
            }
            let resp = github_api_request(http.get(&url), tok)
                .query(&query)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let has_more = super::has_next_page(&resp);
            let val = parse_github_response(resp, None).await?;
            let count = val.as_array().map(|a| a.len()).unwrap_or(0);
            Ok(json!({
                "page": page,
                "per_page": per_page,
                "count": count,
                "has_more": has_more,
                "notifications": val,
            }))
        }
        "get" => {
            let thread_id = require_str(args, "thread_id")?;
            let url = format!(
                "{base}/notifications/threads/{}",
                encode_github_path_segment(thread_id)
            );
            let resp = github_api_request(http.get(&url), tok)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_github_response(resp, None).await
        }
        "mark_read" => {
            let thread_id = require_str(args, "thread_id")?;
            let url = format!(
                "{base}/notifications/threads/{}",
                encode_github_path_segment(thread_id)
            );
            let resp = github_api_request(http.patch(&url), tok)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_github_empty_or_json(resp, None).await
        }
        "mark_done" => {
            let thread_id = require_str(args, "thread_id")?;
            let url = format!(
                "{base}/notifications/threads/{}",
                encode_github_path_segment(thread_id)
            );
            let resp = github_api_request(http.delete(&url), tok)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_github_empty_or_json(resp, None).await
        }
        "mark_all_read" => {
            let url = if let (Some(owner), Some(repo)) = (opt_str(args, "owner"), opt_str(args, "repo"))
            {
                repo_url(base, owner, repo, "/notifications")
            } else {
                format!("{base}/notifications")
            };
            let mut body = serde_json::Map::new();
            if let Some(last_read_at) = opt_str(args, "last_read_at") {
                body.insert("last_read_at".into(), json!(last_read_at));
            }
            let resp = github_api_request(http.put(&url), tok)
                .json(&JsonValue::Object(body))
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_github_empty_or_json(resp, None).await
        }
        "manage_subscription" => {
            let thread_id = require_str(args, "thread_id")?;
            let action = require_str(args, "action")?;
            let url = format!(
                "{base}/notifications/threads/{}/subscription",
                encode_github_path_segment(thread_id)
            );
            let resp = match action {
                "delete" => github_api_request(http.delete(&url), tok).send().await,
                "ignore" => {
                    github_api_request(http.put(&url), tok)
                        .json(&json!({ "ignored": true }))
                        .send()
                        .await
                }
                "watch" => {
                    github_api_request(http.put(&url), tok)
                        .json(&json!({ "ignored": false }))
                        .send()
                        .await
                }
                other => {
                    return Err(MarketplaceDriverError::Validation(format!(
                        "Unsupported notification subscription action '{other}'"
                    )));
                }
            }
            .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_github_empty_or_json(resp, None).await
        }
        "manage_repo_subscription" => {
            let (owner, repo, _full) = require_gh_owner_repo(args)?;
            let action = require_str(args, "action")?;
            let url = repo_url(base, &owner, &repo, "/subscription");
            let hint = format!("{owner}/{repo}");
            let resp = match action {
                "delete" => github_api_request(http.delete(&url), tok).send().await,
                "ignore" => {
                    github_api_request(http.put(&url), tok)
                        .json(&json!({ "subscribed": false, "ignored": true }))
                        .send()
                        .await
                }
                "watch" => {
                    github_api_request(http.put(&url), tok)
                        .json(&json!({ "subscribed": true, "ignored": false }))
                        .send()
                        .await
                }
                other => {
                    return Err(MarketplaceDriverError::Validation(format!(
                        "Unsupported repo subscription action '{other}'"
                    )));
                }
            }
            .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_github_empty_or_json(resp, Some(&hint)).await
        }
        other => Err(MarketplaceDriverError::Validation(format!(
            "Unsupported github_notifications method '{other}'"
        ))),
    }
}

async fn stargazers(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let method = require_str(args, "method")?;
    let (page, per_page) = page_params(args, 30, 100);

    match method {
        "list_starred" => {
            let url = if let Some(username) = opt_str(args, "username") {
                format!(
                    "{base}/users/{}/starred",
                    encode_github_path_segment(username)
                )
            } else {
                format!("{base}/user/starred")
            };
            let mut query = vec![
                ("per_page", per_page.to_string()),
                ("page", page.to_string()),
            ];
            if let Some(sort) = opt_str(args, "sort") {
                query.push(("sort", sort.to_string()));
            }
            if let Some(direction) = opt_str(args, "direction") {
                query.push(("direction", direction.to_string()));
            }
            let resp = github_api_request(http.get(&url), tok)
                .query(&query)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let has_more = super::has_next_page(&resp);
            let val = parse_github_response(resp, None).await?;
            let repos: Vec<JsonValue> = val
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .map(|r| {
                            json!({
                                "full_name": r.get("full_name").cloned().unwrap_or(JsonValue::Null),
                                "description": r.get("description").cloned().unwrap_or(JsonValue::Null),
                                "language": r.get("language").cloned().unwrap_or(JsonValue::Null),
                                "stargazers_count": r.get("stargazers_count").cloned().unwrap_or(JsonValue::Null),
                                "html_url": r.get("html_url").cloned().unwrap_or(JsonValue::Null),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            Ok(json!({
                "page": page,
                "per_page": per_page,
                "count": repos.len(),
                "has_more": has_more,
                "repositories": repos,
            }))
        }
        "star" | "unstar" => {
            let (owner, repo, _full) = require_gh_owner_repo(args)?;
            let url = format!(
                "{base}/user/starred/{}/{}",
                encode_github_path_segment(&owner),
                encode_github_path_segment(&repo)
            );
            let hint = format!("{owner}/{repo}");
            let req = if method == "star" {
                github_api_request(http.put(&url), tok).header(reqwest::header::CONTENT_LENGTH, "0")
            } else {
                github_api_request(http.delete(&url), tok)
            };
            let resp = req
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let mut out = parse_github_empty_or_json(resp, Some(&hint)).await?;
            if let Some(obj) = out.as_object_mut() {
                obj.insert("repo".into(), json!(hint));
                obj.insert("starred".into(), json!(method == "star"));
            }
            Ok(out)
        }
        other => Err(MarketplaceDriverError::Validation(format!(
            "Unsupported github_stargazers method '{other}'"
        ))),
    }
}

async fn teams(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let method = require_str(args, "method")?;
    let (page, per_page) = page_params(args, 30, 100);

    match method {
        "list_user_teams" => {
            let url = format!("{base}/user/teams");
            let resp = github_api_request(http.get(&url), tok)
                .query(&[
                    ("per_page", per_page.to_string()),
                    ("page", page.to_string()),
                ])
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let has_more = super::has_next_page(&resp);
            let val = parse_github_response(resp, None).await?;
            let count = val.as_array().map(|a| a.len()).unwrap_or(0);
            Ok(json!({
                "page": page,
                "per_page": per_page,
                "count": count,
                "has_more": has_more,
                "teams": val,
            }))
        }
        "list_org_teams" => {
            let org = require_str(args, "org")?;
            let url = format!("{base}/orgs/{}/teams", encode_github_path_segment(org));
            let resp = github_api_request(http.get(&url), tok)
                .query(&[
                    ("per_page", per_page.to_string()),
                    ("page", page.to_string()),
                ])
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let has_more = super::has_next_page(&resp);
            let val = parse_github_response(resp, None).await?;
            let count = val.as_array().map(|a| a.len()).unwrap_or(0);
            Ok(json!({
                "org": org,
                "page": page,
                "per_page": per_page,
                "count": count,
                "has_more": has_more,
                "teams": val,
            }))
        }
        "get_team_members" => {
            let org = require_str(args, "org")?;
            let team_slug = require_str(args, "team_slug")?;
            let url = format!(
                "{base}/orgs/{}/teams/{}/members",
                encode_github_path_segment(org),
                encode_github_path_segment(team_slug)
            );
            let resp = github_api_request(http.get(&url), tok)
                .query(&[
                    ("per_page", per_page.to_string()),
                    ("page", page.to_string()),
                ])
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let has_more = super::has_next_page(&resp);
            let val = parse_github_response(resp, None).await?;
            let count = val.as_array().map(|a| a.len()).unwrap_or(0);
            Ok(json!({
                "org": org,
                "team_slug": team_slug,
                "page": page,
                "per_page": per_page,
                "count": count,
                "has_more": has_more,
                "members": val,
            }))
        }
        other => Err(MarketplaceDriverError::Validation(format!(
            "Unsupported github_teams method '{other}'"
        ))),
    }
}

async fn security_alerts(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let (owner, repo, _full) = require_gh_owner_repo(args)?;
    let domain = require_str(args, "domain")?;
    let method = require_str(args, "method")?;
    let (page, per_page) = page_params(args, 30, 100);
    let hint = format!("{owner}/{repo}");

    let base_path = match domain {
        "dependabot" => "/dependabot/alerts",
        "code_scanning" => "/code-scanning/alerts",
        "secret_scanning" => "/secret-scanning/alerts",
        other => {
            return Err(MarketplaceDriverError::Validation(format!(
                "Unsupported github_security_alerts domain '{other}'"
            )));
        }
    };

    match method {
        "list" => {
            let url = repo_url(base, &owner, &repo, base_path);
            let mut query = vec![
                ("per_page", per_page.to_string()),
                ("page", page.to_string()),
            ];
            if let Some(state) = opt_str(args, "state") {
                query.push(("state", state.to_string()));
            }
            if let Some(severity) = opt_str(args, "severity") {
                query.push(("severity", severity.to_string()));
            }
            if let Some(tool_name) = opt_str(args, "tool_name") {
                query.push(("tool_name", tool_name.to_string()));
            }
            if let Some(git_ref) = opt_str(args, "ref") {
                query.push(("ref", git_ref.to_string()));
            }
            let resp = github_api_request(http.get(&url), tok)
                .query(&query)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let has_more = super::has_next_page(&resp);
            let val = parse_github_response(resp, Some(&hint)).await?;
            let count = val.as_array().map(|a| a.len()).unwrap_or(0);
            Ok(json!({
                "owner": owner,
                "repo": repo,
                "domain": domain,
                "page": page,
                "per_page": per_page,
                "count": count,
                "has_more": has_more,
                "alerts": val,
            }))
        }
        "get" => {
            let alert_number = require_u64(args, "alert_number")?;
            let url = repo_url(base, &owner, &repo, &format!("{base_path}/{alert_number}"));
            let resp = github_api_request(http.get(&url), tok)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_github_response(resp, Some(&hint)).await
        }
        "update" => {
            let alert_number = require_u64(args, "alert_number")?;
            let mut body = serde_json::Map::new();
            if let Some(state) = opt_str(args, "state") {
                body.insert("state".into(), json!(state));
            }
            if let Some(dismissed_reason) = opt_str(args, "dismissed_reason") {
                body.insert("dismissed_reason".into(), json!(dismissed_reason));
            }
            if let Some(dismissed_comment) = opt_str(args, "dismissed_comment") {
                body.insert("dismissed_comment".into(), json!(dismissed_comment));
            }
            if let Some(resolution) = opt_str(args, "resolution") {
                body.insert("resolution".into(), json!(resolution));
            }
            if let Some(resolution_comment) = opt_str(args, "resolution_comment") {
                body.insert("resolution_comment".into(), json!(resolution_comment));
            }
            if body.is_empty() {
                return Err(MarketplaceDriverError::Validation(
                    "Provide at least one update field (state, dismissed_reason, resolution, etc.)"
                        .into(),
                ));
            }
            let url = repo_url(base, &owner, &repo, &format!("{base_path}/{alert_number}"));
            let resp = github_api_request(http.patch(&url), tok)
                .json(&JsonValue::Object(body))
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_github_response(resp, Some(&hint)).await
        }
        other => Err(MarketplaceDriverError::Validation(format!(
            "Unsupported github_security_alerts method '{other}'"
        ))),
    }
}
