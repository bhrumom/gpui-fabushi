//! GitHub Issues & Labels tool implementations.
//!
//! Covers:
//! - Original backward-compatible tools: `github_list_issues`, `github_create_issue`,
//!   `github_add_comment`
//! - Official parity tools: `github_issue_read`, `github_issue_write`, `github_labels`,
//!   `github_search_issues`

use serde_json::{Value as JsonValue, json};

use crate::routes::marketplace_support::{
    DriverResult, MarketplaceDriverError, cap_preview_chars, encode_github_path_segment,
    github_api_request, parse_github_response, redact_secrets, require_gh_owner_repo,
};

use super::{
    opt_str, opt_string_vec, opt_u64, page_params, parse_github_empty_or_json, repo_url,
    require_str, require_u64,
};

pub(super) async fn execute(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    tool_name: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    match tool_name {
        "github_list_issues" => list_issues(http, base, tok, args).await,
        "github_create_issue" => create_issue(http, base, tok, args).await,
        "github_add_comment" => add_comment(http, base, tok, args).await,
        "github_issue_read" => issue_read(http, base, tok, args).await,
        "github_issue_write" => issue_write(http, base, tok, args).await,
        "github_labels" => labels(http, base, tok, args).await,
        "github_search_issues" => search_issues(http, base, tok, args).await,
        _ => Err(MarketplaceDriverError::NotFound(format!(
            "Unknown issues tool '{tool_name}'"
        ))),
    }
}

fn compact_issue(it: &JsonValue) -> JsonValue {
    let labels: Vec<&str> = it
        .get("labels")
        .and_then(JsonValue::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|l| l.get("name").and_then(JsonValue::as_str))
                .collect()
        })
        .unwrap_or_default();
    let assignees: Vec<&str> = it
        .get("assignees")
        .and_then(JsonValue::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|a| a.get("login").and_then(JsonValue::as_str))
                .collect()
        })
        .unwrap_or_default();
    json!({
        "number": it.get("number").cloned().unwrap_or(JsonValue::Null),
        "title": it.get("title").cloned().unwrap_or(JsonValue::Null),
        "state": it.get("state").cloned().unwrap_or(JsonValue::Null),
        "state_reason": it.get("state_reason").cloned().unwrap_or(JsonValue::Null),
        "is_pull_request": it.get("pull_request").is_some(),
        "author": it.get("user").and_then(|u| u.get("login")).cloned().unwrap_or(JsonValue::Null),
        "labels": labels,
        "assignees": assignees,
        "comments": it.get("comments").cloned().unwrap_or(JsonValue::Null),
        "created_at": it.get("created_at").cloned().unwrap_or(JsonValue::Null),
        "updated_at": it.get("updated_at").cloned().unwrap_or(JsonValue::Null),
        "html_url": it.get("html_url").cloned().unwrap_or(JsonValue::Null),
        "body_preview": it.get("body").and_then(JsonValue::as_str).map(|b| cap_preview_chars(b, 400)),
    })
}

async fn list_issues(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let (owner, repo, _full) = require_gh_owner_repo(args)?;
    let state = opt_str(args, "state").unwrap_or("open");
    let (page, per_page) = page_params(args, 30, 100);
    let url = repo_url(base, &owner, &repo, "/issues");
    let mut query = vec![
        ("state", state.to_string()),
        ("per_page", per_page.to_string()),
        ("page", page.to_string()),
    ];
    if let Some(labels) = opt_str(args, "labels") {
        query.push(("labels", labels.to_string()));
    }
    if let Some(since) = opt_str(args, "since") {
        query.push(("since", since.to_string()));
    }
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
    let val = parse_github_response(resp, Some(&format!("{owner}/{repo}"))).await?;
    let issues: Vec<JsonValue> = val
        .as_array()
        .map(|arr| arr.iter().map(compact_issue).collect())
        .unwrap_or_default();
    Ok(json!({
        "owner": owner,
        "repo": repo,
        "state": state,
        "page": page,
        "per_page": per_page,
        "count": issues.len(),
        "has_more": has_more,
        "issues": issues,
    }))
}

async fn create_issue(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let (owner, repo, _full) = require_gh_owner_repo(args)?;
    let title = require_str(args, "title")?;
    let mut body = json!({ "title": title });
    if let Some(b) = args.get("body").and_then(JsonValue::as_str) {
        body["body"] = JsonValue::String(b.to_string());
    }
    if let Some(labels) = opt_string_vec(args, "labels") {
        body["labels"] = json!(labels);
    }
    if let Some(assignees) = opt_string_vec(args, "assignees") {
        body["assignees"] = json!(assignees);
    }
    if let Some(milestone) = opt_u64(args, "milestone") {
        body["milestone"] = json!(milestone);
    }
    let url = repo_url(base, &owner, &repo, "/issues");
    let resp = github_api_request(http.post(&url), tok)
        .json(&body)
        .send()
        .await
        .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
    parse_github_response(resp, Some(&format!("{owner}/{repo}"))).await
}

async fn add_comment(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let (owner, repo, _full) = require_gh_owner_repo(args)?;
    let issue_number = require_u64(args, "issue_number")?;
    let hint = format!("{owner}/{repo}");

    if let Some(reaction) = opt_str(args, "reaction") {
        let reaction_url = if let Some(comment_id) = opt_u64(args, "comment_id") {
            repo_url(
                base,
                &owner,
                &repo,
                &format!("/issues/comments/{comment_id}/reactions"),
            )
        } else {
            repo_url(
                base,
                &owner,
                &repo,
                &format!("/issues/{issue_number}/reactions"),
            )
        };
        let resp = github_api_request(http.post(&reaction_url), tok)
            .json(&json!({ "content": reaction }))
            .send()
            .await
            .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
        let reaction_val = parse_github_response(resp, Some(&hint)).await?;
        let has_body = opt_str(args, "body").is_some();
        if !has_body {
            return Ok(reaction_val);
        }
        let body_text = require_str(args, "body")?;
        let comment_url = repo_url(
            base,
            &owner,
            &repo,
            &format!("/issues/{issue_number}/comments"),
        );
        let c_resp = github_api_request(http.post(&comment_url), tok)
            .json(&json!({ "body": body_text }))
            .send()
            .await
            .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
        let comment_val = parse_github_response(c_resp, Some(&hint)).await?;
        return Ok(json!({
            "comment": comment_val,
            "reaction": reaction_val,
        }));
    }

    let body_text = require_str(args, "body")?;
    let url = repo_url(
        base,
        &owner,
        &repo,
        &format!("/issues/{issue_number}/comments"),
    );
    let resp = github_api_request(http.post(&url), tok)
        .json(&json!({ "body": body_text }))
        .send()
        .await
        .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
    parse_github_response(resp, Some(&hint)).await
}

async fn issue_read(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let (owner, repo, _full) = require_gh_owner_repo(args)?;
    let issue_number = require_u64(args, "issue_number")?;
    let method = require_str(args, "method")?;
    let (page, per_page) = page_params(args, 30, 100);
    let hint = format!("{owner}/{repo}");

    match method {
        "get" => {
            let url = repo_url(base, &owner, &repo, &format!("/issues/{issue_number}"));
            let resp = github_api_request(http.get(&url), tok)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_github_response(resp, Some(&hint)).await
        }
        "get_comments" => {
            let url = repo_url(
                base,
                &owner,
                &repo,
                &format!("/issues/{issue_number}/comments"),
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
            let val = parse_github_response(resp, Some(&hint)).await?;
            let count = val.as_array().map(|a| a.len()).unwrap_or(0);
            Ok(json!({
                "owner": owner,
                "repo": repo,
                "issue_number": issue_number,
                "page": page,
                "per_page": per_page,
                "count": count,
                "has_more": has_more,
                "comments": val,
            }))
        }
        "get_labels" => {
            let url = repo_url(
                base,
                &owner,
                &repo,
                &format!("/issues/{issue_number}/labels"),
            );
            let resp = github_api_request(http.get(&url), tok)
                .query(&[
                    ("per_page", per_page.to_string()),
                    ("page", page.to_string()),
                ])
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_github_response(resp, Some(&hint)).await
        }
        "get_sub_issues" => {
            let url = repo_url(
                base,
                &owner,
                &repo,
                &format!("/issues/{issue_number}/sub_issues"),
            );
            let resp = github_api_request(http.get(&url), tok)
                .query(&[
                    ("per_page", per_page.to_string()),
                    ("page", page.to_string()),
                ])
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_github_response(resp, Some(&hint)).await
        }
        "get_parent" => {
            let url = repo_url(
                base,
                &owner,
                &repo,
                &format!("/issues/{issue_number}/parent"),
            );
            let resp = github_api_request(http.get(&url), tok)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_github_response(resp, Some(&hint)).await
        }
        other => Err(MarketplaceDriverError::Validation(format!(
            "Unsupported github_issue_read method '{other}'"
        ))),
    }
}

async fn issue_write(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let (owner, repo, _full) = require_gh_owner_repo(args)?;
    let method = require_str(args, "method")?;
    let hint = format!("{owner}/{repo}");

    match method {
        "create" => create_issue(http, base, tok, args).await,
        "update" => {
            let issue_number = require_u64(args, "issue_number")?;
            let mut body = serde_json::Map::new();
            if let Some(title) = opt_str(args, "title") {
                body.insert("title".into(), json!(title));
            }
            if let Some(b) = args.get("body").and_then(JsonValue::as_str) {
                body.insert("body".into(), json!(b));
            }
            if let Some(state) = opt_str(args, "state") {
                body.insert("state".into(), json!(state));
            }
            if let Some(state_reason) = opt_str(args, "state_reason") {
                body.insert("state_reason".into(), json!(state_reason));
            }
            if let Some(labels) = opt_string_vec(args, "labels") {
                body.insert("labels".into(), json!(labels));
            }
            if let Some(assignees) = opt_string_vec(args, "assignees") {
                body.insert("assignees".into(), json!(assignees));
            }
            if let Some(milestone) = opt_u64(args, "milestone") {
                body.insert("milestone".into(), json!(milestone));
            }
            if body.is_empty() {
                return Err(MarketplaceDriverError::Validation(
                    "Provide at least one field to update (title, body, state, state_reason, labels, assignees, milestone)".into(),
                ));
            }
            let url = repo_url(base, &owner, &repo, &format!("/issues/{issue_number}"));
            let resp = github_api_request(http.patch(&url), tok)
                .json(&JsonValue::Object(body))
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_github_response(resp, Some(&hint)).await
        }
        "update_comment" => {
            let comment_id = require_u64(args, "comment_id")?;
            let body_text = require_str(args, "body")?;
            let url = repo_url(
                base,
                &owner,
                &repo,
                &format!("/issues/comments/{comment_id}"),
            );
            let resp = github_api_request(http.patch(&url), tok)
                .json(&json!({ "body": body_text }))
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_github_response(resp, Some(&hint)).await
        }
        other => Err(MarketplaceDriverError::Validation(format!(
            "Unsupported github_issue_write method '{other}'"
        ))),
    }
}

async fn labels(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let (owner, repo, _full) = require_gh_owner_repo(args)?;
    let method = require_str(args, "method")?;
    let (page, per_page) = page_params(args, 30, 100);
    let hint = format!("{owner}/{repo}");

    match method {
        "list" => {
            let url = repo_url(base, &owner, &repo, "/labels");
            let resp = github_api_request(http.get(&url), tok)
                .query(&[
                    ("per_page", per_page.to_string()),
                    ("page", page.to_string()),
                ])
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let has_more = super::has_next_page(&resp);
            let val = parse_github_response(resp, Some(&hint)).await?;
            let count = val.as_array().map(|a| a.len()).unwrap_or(0);
            Ok(json!({
                "owner": owner,
                "repo": repo,
                "page": page,
                "per_page": per_page,
                "count": count,
                "has_more": has_more,
                "labels": val,
            }))
        }
        "get" => {
            let name = require_str(args, "name")?;
            let url = repo_url(
                base,
                &owner,
                &repo,
                &format!("/labels/{}", encode_github_path_segment(name)),
            );
            let resp = github_api_request(http.get(&url), tok)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_github_response(resp, Some(&hint)).await
        }
        "create" => {
            let name = require_str(args, "name")?;
            let mut body = json!({ "name": name });
            if let Some(color) = opt_str(args, "color") {
                body["color"] = json!(color.trim_start_matches('#'));
            }
            if let Some(desc) = opt_str(args, "description") {
                body["description"] = json!(desc);
            }
            let url = repo_url(base, &owner, &repo, "/labels");
            let resp = github_api_request(http.post(&url), tok)
                .json(&body)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_github_response(resp, Some(&hint)).await
        }
        "update" => {
            let name = require_str(args, "name")?;
            let mut body = serde_json::Map::new();
            if let Some(new_name) = opt_str(args, "new_name") {
                body.insert("new_name".into(), json!(new_name));
            }
            if let Some(color) = opt_str(args, "color") {
                body.insert("color".into(), json!(color.trim_start_matches('#')));
            }
            if let Some(desc) = opt_str(args, "description") {
                body.insert("description".into(), json!(desc));
            }
            let url = repo_url(
                base,
                &owner,
                &repo,
                &format!("/labels/{}", encode_github_path_segment(name)),
            );
            let resp = github_api_request(http.patch(&url), tok)
                .json(&JsonValue::Object(body))
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_github_response(resp, Some(&hint)).await
        }
        "delete" => {
            let name = require_str(args, "name")?;
            let url = repo_url(
                base,
                &owner,
                &repo,
                &format!("/labels/{}", encode_github_path_segment(name)),
            );
            let resp = github_api_request(http.delete(&url), tok)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let mut out = parse_github_empty_or_json(resp, Some(&hint)).await?;
            if let Some(obj) = out.as_object_mut() {
                obj.insert("deleted_label".into(), json!(name));
            }
            Ok(out)
        }
        "add_to_issue" => {
            let issue_number = require_u64(args, "issue_number")?;
            let labels = opt_string_vec(args, "labels").unwrap_or_default();
            if labels.is_empty() {
                return Err(MarketplaceDriverError::Validation(
                    "labels array is required for add_to_issue".into(),
                ));
            }
            let url = repo_url(
                base,
                &owner,
                &repo,
                &format!("/issues/{issue_number}/labels"),
            );
            let resp = github_api_request(http.post(&url), tok)
                .json(&json!({ "labels": labels }))
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_github_response(resp, Some(&hint)).await
        }
        "remove_from_issue" => {
            let issue_number = require_u64(args, "issue_number")?;
            let name = require_str(args, "name")?;
            let url = repo_url(
                base,
                &owner,
                &repo,
                &format!(
                    "/issues/{issue_number}/labels/{}",
                    encode_github_path_segment(name)
                ),
            );
            let resp = github_api_request(http.delete(&url), tok)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_github_empty_or_json(resp, Some(&hint)).await
        }
        other => Err(MarketplaceDriverError::Validation(format!(
            "Unsupported github_labels method '{other}'"
        ))),
    }
}

async fn search_issues(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let raw_query = require_str(args, "query")?;
    let mut parts = Vec::new();
    if !raw_query.contains("is:issue") && !raw_query.contains("is:pr") {
        parts.push("is:issue".to_string());
    }
    if let (Some(owner), Some(repo)) = (opt_str(args, "owner"), opt_str(args, "repo")) {
        parts.push(format!("repo:{owner}/{repo}"));
    }
    parts.push(raw_query.to_string());
    let full_query = parts.join(" ");

    let (page, per_page) = page_params(args, 20, 100);
    let url = format!("{base}/search/issues");
    let mut query = vec![
        ("q", full_query.clone()),
        ("per_page", per_page.to_string()),
        ("page", page.to_string()),
    ];
    if let Some(sort) = opt_str(args, "sort") {
        query.push(("sort", sort.to_string()));
    }
    if let Some(order) = opt_str(args, "order") {
        query.push(("order", order.to_string()));
    }
    let resp = github_api_request(http.get(&url), tok)
        .query(&query)
        .send()
        .await
        .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
    let val = parse_github_response(resp, None).await?;
    let items: Vec<JsonValue> = val
        .get("items")
        .and_then(JsonValue::as_array)
        .map(|arr| arr.iter().map(compact_issue).collect())
        .unwrap_or_default();
    Ok(json!({
        "query": full_query,
        "total_count": val.get("total_count").cloned().unwrap_or(json!(items.len())),
        "incomplete_results": val.get("incomplete_results").cloned().unwrap_or(json!(false)),
        "page": page,
        "per_page": per_page,
        "items": items,
    }))
}
