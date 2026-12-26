//! Pull Request tools: list, get, create, merge, update, update-branch, read, review, auto-merge, search.

use serde_json::{Value as JsonValue, json};

use crate::routes::marketplace_support::{
    DriverResult, MarketplaceDriverError, cap_preview_chars, github_api_request,
    parse_github_response, redact_secrets, require_gh_owner_repo, response_has_next_link,
};

use super::{
    execute_github_graphql, opt_bool, opt_str, opt_string_vec, opt_u64, page_params,
    parse_github_empty_or_json, repo_url, require_str, require_u64,
};

pub(super) async fn execute(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    tool_name: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    match tool_name {
        "github_list_pull_requests" => handle_list_prs(http, base, tok, args).await,
        "github_get_pull_request" => handle_get_pr(http, base, tok, args).await,
        "github_create_pull_request" => handle_create_pr(http, base, tok, args).await,
        "github_merge_pull_request" => handle_merge_pr(http, base, tok, args).await,
        "github_update_pull_request" => handle_update_pr(http, base, tok, args).await,
        "github_update_pull_request_branch" => handle_update_pr_branch(http, base, tok, args).await,
        "github_pull_request_read" => handle_pr_read(http, base, tok, args).await,
        "github_pull_request_review" => handle_pr_review(http, base, tok, args).await,
        "github_enable_pull_request_auto_merge" => handle_auto_merge(http, base, tok, args).await,
        "github_search_pull_requests" => handle_search_prs(http, base, tok, args).await,
        _ => Err(MarketplaceDriverError::NotFound(format!(
            "Unknown pull request tool '{tool_name}'"
        ))),
    }
}

async fn request_reviewers_best_effort(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    owner: &str,
    repo: &str,
    pull_number: u64,
    reviewers: &[String],
) -> Option<String> {
    if reviewers.is_empty() {
        return None;
    }
    let mut users = Vec::new();
    let mut teams = Vec::new();
    for entry in reviewers {
        if let Some((_org, slug)) = entry.split_once('/') {
            let clean = slug.trim();
            if !clean.is_empty() {
                teams.push(clean.to_string());
            }
        } else {
            users.push(entry.clone());
        }
    }
    let url = repo_url(base, owner, repo, &format!("/pulls/{pull_number}/requested_reviewers"));
    let mut body = serde_json::Map::new();
    if !users.is_empty() {
        body.insert("reviewers".into(), json!(users));
    }
    if !teams.is_empty() {
        body.insert("team_reviewers".into(), json!(teams));
    }
    match github_api_request(http.post(&url), tok)
        .json(&JsonValue::Object(body))
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => None,
        Ok(r) => Some(format!("requested_reviewers HTTP {}", r.status().as_u16())),
        Err(e) => Some(redact_secrets(&e.to_string())),
    }
}

async fn handle_list_prs(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let (owner, repo, full) = require_gh_owner_repo(args)?;
    let state = opt_str(args, "state").unwrap_or("open");
    let (page, per_page) = page_params(args, 30, 100);
    let url = repo_url(base, owner, repo, "/pulls");
    let mut params = vec![
        ("state", state.to_string()),
        ("per_page", per_page.to_string()),
        ("page", page.to_string()),
    ];
    for key in ["base", "head", "sort", "direction"] {
        if let Some(v) = opt_str(args, key) {
            params.push((key, v.to_string()));
        }
    }
    let resp = github_api_request(http.get(&url), tok)
        .query(&params)
        .send()
        .await
        .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
    let has_more = response_has_next_link(resp.headers());
    let val = parse_github_response(resp, Some(&full)).await?;
    let pulls: Vec<JsonValue> = val
        .as_array()
        .map(|arr| {
            arr.iter()
                .map(|p| {
                    json!({
                        "number": p.get("number").and_then(JsonValue::as_u64),
                        "title": p.get("title").and_then(JsonValue::as_str),
                        "state": p.get("state").and_then(JsonValue::as_str),
                        "draft": p.get("draft").and_then(JsonValue::as_bool),
                        "head": p.pointer("/head/ref").and_then(JsonValue::as_str),
                        "base": p.pointer("/base/ref").and_then(JsonValue::as_str),
                        "user": p.pointer("/user/login").and_then(JsonValue::as_str),
                        "html_url": p.get("html_url").and_then(JsonValue::as_str),
                        "updated_at": p.get("updated_at").and_then(JsonValue::as_str),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let returned = pulls.len();
    Ok(json!({
        "repository": full,
        "page": page,
        "per_page": per_page,
        "returned": returned,
        "has_more": has_more.unwrap_or(returned >= per_page as usize),
        "pull_requests": pulls,
    }))
}

async fn handle_get_pr(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let (owner, repo, full) = require_gh_owner_repo(args)?;
    let pull_number = require_u64(args, "pull_number")?;
    let url = repo_url(base, owner, repo, &format!("/pulls/{pull_number}"));
    let resp = github_api_request(http.get(&url), tok)
        .send()
        .await
        .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
    let val = parse_github_response(resp, Some(&full)).await?;

    let files_url = format!("{url}/files?per_page=50");
    let files: Vec<JsonValue> = match github_api_request(http.get(&files_url), tok).send().await {
        Ok(r) if r.status().is_success() => r
            .json::<JsonValue>()
            .await
            .ok()
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default()
            .into_iter()
            .map(|f| {
                json!({
                    "filename": f.get("filename").and_then(JsonValue::as_str),
                    "status": f.get("status").and_then(JsonValue::as_str),
                    "additions": f.get("additions").and_then(JsonValue::as_u64),
                    "deletions": f.get("deletions").and_then(JsonValue::as_u64),
                })
            })
            .collect(),
        _ => Vec::new(),
    };
    Ok(json!({
        "number": val.get("number").and_then(JsonValue::as_u64),
        "node_id": val.get("node_id").and_then(JsonValue::as_str),
        "title": val.get("title").and_then(JsonValue::as_str),
        "body": val.get("body").and_then(JsonValue::as_str),
        "state": val.get("state").and_then(JsonValue::as_str),
        "draft": val.get("draft").and_then(JsonValue::as_bool),
        "merged": val.get("merged").and_then(JsonValue::as_bool),
        "mergeable": val.get("mergeable").and_then(JsonValue::as_bool),
        "mergeable_state": val.get("mergeable_state").and_then(JsonValue::as_str),
        "head": val.pointer("/head/ref").and_then(JsonValue::as_str),
        "head_sha": val.pointer("/head/sha").and_then(JsonValue::as_str),
        "base": val.pointer("/base/ref").and_then(JsonValue::as_str),
        "base_sha": val.pointer("/base/sha").and_then(JsonValue::as_str),
        "user": val.pointer("/user/login").and_then(JsonValue::as_str),
        "html_url": val.get("html_url").and_then(JsonValue::as_str),
        "changed_files": files,
    }))
}

async fn handle_create_pr(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let (owner, repo, full) = require_gh_owner_repo(args)?;
    let title = require_str(args, "title")?;
    let head = require_str(args, "head")?;
    let base_branch = require_str(args, "base")?;
    let body = args.get("body").and_then(JsonValue::as_str).unwrap_or("");
    let draft = opt_bool(args, "draft").unwrap_or(false);
    let mut payload = json!({
        "title": title,
        "head": head,
        "base": base_branch,
        "body": body,
        "draft": draft,
    });
    if let Some(mcm) = opt_bool(args, "maintainer_can_modify") {
        payload["maintainer_can_modify"] = JsonValue::Bool(mcm);
    }
    let url = repo_url(base, owner, repo, "/pulls");
    let resp = github_api_request(http.post(&url), tok)
        .json(&payload)
        .send()
        .await
        .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
    let val = parse_github_response(resp, Some(&full)).await?;
    let number = val.get("number").and_then(JsonValue::as_u64);
    let mut out = json!({
        "number": number,
        "title": val.get("title").and_then(JsonValue::as_str),
        "state": val.get("state").and_then(JsonValue::as_str),
        "draft": val.get("draft").and_then(JsonValue::as_bool),
        "html_url": val.get("html_url").and_then(JsonValue::as_str),
    });
    if let (Some(pr_num), Some(reviewers)) = (number, opt_string_vec(args, "reviewers")) {
        if let Some(warn) =
            request_reviewers_best_effort(http, base, tok, owner, repo, pr_num, &reviewers).await
        {
            out["reviewer_warning"] = JsonValue::String(warn);
        }
    }
    Ok(out)
}

async fn handle_merge_pr(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let (owner, repo, full) = require_gh_owner_repo(args)?;
    let pull_number = require_u64(args, "pull_number")?;
    let merge_method = opt_str(args, "merge_method").unwrap_or("merge");
    if !matches!(merge_method, "merge" | "squash" | "rebase") {
        return Err(MarketplaceDriverError::Validation(format!(
            "Invalid merge_method '{merge_method}'. Must be 'merge', 'squash', or 'rebase'."
        )));
    }
    let mut payload = json!({ "merge_method": merge_method });
    if let Some(title) = opt_str(args, "commit_title") {
        payload["commit_title"] = JsonValue::String(title.to_string());
    }
    if let Some(msg) = opt_str(args, "commit_message") {
        payload["commit_message"] = JsonValue::String(msg.to_string());
    }
    if let Some(sha) = opt_str(args, "sha").or_else(|| opt_str(args, "expected_head_sha")) {
        payload["sha"] = JsonValue::String(sha.to_string());
    }
    let url = repo_url(base, owner, repo, &format!("/pulls/{pull_number}/merge"));
    let resp = github_api_request(http.put(&url), tok)
        .json(&payload)
        .send()
        .await
        .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
    let val = parse_github_response(resp, Some(&full)).await?;
    Ok(json!({
        "repository": full,
        "pull_number": pull_number,
        "merged": val.get("merged").and_then(JsonValue::as_bool).unwrap_or(true),
        "merge_method": merge_method,
        "sha": val.get("sha").and_then(JsonValue::as_str),
        "message": val.get("message").and_then(JsonValue::as_str),
    }))
}

async fn handle_update_pr(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let (owner, repo, full) = require_gh_owner_repo(args)?;
    let pull_number = require_u64(args, "pull_number")?;
    let mut patch = serde_json::Map::new();
    if let Some(title) = opt_str(args, "title") {
        patch.insert("title".into(), JsonValue::String(title.to_string()));
    }
    if let Some(body) = args.get("body").and_then(JsonValue::as_str) {
        patch.insert("body".into(), JsonValue::String(body.to_string()));
    }
    if let Some(state) = opt_str(args, "state") {
        if !matches!(state, "open" | "closed") {
            return Err(MarketplaceDriverError::Validation(
                "state must be 'open' or 'closed'".into(),
            ));
        }
        patch.insert("state".into(), JsonValue::String(state.to_string()));
    }
    if let Some(base_branch) = opt_str(args, "base") {
        patch.insert("base".into(), JsonValue::String(base_branch.to_string()));
    }
    if let Some(mcm) = opt_bool(args, "maintainer_can_modify") {
        patch.insert("maintainer_can_modify".into(), JsonValue::Bool(mcm));
    }

    let url = repo_url(base, owner, repo, &format!("/pulls/{pull_number}"));
    let val = if !patch.is_empty() {
        let resp = github_api_request(http.patch(&url), tok)
            .json(&JsonValue::Object(patch))
            .send()
            .await
            .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
        parse_github_response(resp, Some(&full)).await?
    } else {
        let resp = github_api_request(http.get(&url), tok)
            .send()
            .await
            .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
        parse_github_response(resp, Some(&full)).await?
    };

    // Toggle draft / ready-for-review via GraphQL if requested
    let mut final_draft = val.get("draft").and_then(JsonValue::as_bool);
    if let Some(want_draft) = opt_bool(args, "draft") {
        if let Some(node_id) = val.get("node_id").and_then(JsonValue::as_str) {
            let query = if want_draft {
                "mutation($id: ID!) { convertPullRequestToDraft(input: { pullRequestId: $id }) { pullRequest { isDraft } } }"
            } else {
                "mutation($id: ID!) { markPullRequestReadyForReview(input: { pullRequestId: $id }) { pullRequest { isDraft } } }"
            };
            let _ = execute_github_graphql(
                http,
                base,
                tok,
                query,
                json!({ "id": node_id }),
                Some(&full),
            )
            .await?;
            final_draft = Some(want_draft);
        }
    }

    let mut out = json!({
        "repository": full,
        "number": val.get("number").and_then(JsonValue::as_u64),
        "title": val.get("title").and_then(JsonValue::as_str),
        "state": val.get("state").and_then(JsonValue::as_str),
        "draft": final_draft,
        "base": val.pointer("/base/ref").and_then(JsonValue::as_str),
        "html_url": val.get("html_url").and_then(JsonValue::as_str),
    });
    if let Some(reviewers) = opt_string_vec(args, "reviewers") {
        if let Some(warn) =
            request_reviewers_best_effort(http, base, tok, owner, repo, pull_number, &reviewers)
                .await
        {
            out["reviewer_warning"] = JsonValue::String(warn);
        }
    }
    Ok(out)
}

async fn handle_update_pr_branch(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let (owner, repo, full) = require_gh_owner_repo(args)?;
    let pull_number = require_u64(args, "pull_number")?;
    let mut payload = serde_json::Map::new();
    if let Some(sha) = opt_str(args, "expected_head_sha") {
        payload.insert("expected_head_sha".into(), JsonValue::String(sha.to_string()));
    }
    let url = repo_url(base, owner, repo, &format!("/pulls/{pull_number}/update-branch"));
    let resp = github_api_request(http.put(&url), tok)
        .json(&JsonValue::Object(payload))
        .send()
        .await
        .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
    let val = parse_github_empty_or_json(resp, Some(&full)).await?;
    Ok(json!({
        "repository": full,
        "pull_number": pull_number,
        "message": val.get("message").and_then(JsonValue::as_str).unwrap_or("Branch update triggered"),
        "url": val.get("url").and_then(JsonValue::as_str),
    }))
}

async fn handle_pr_read(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let (owner, repo, full) = require_gh_owner_repo(args)?;
    let pull_number = require_u64(args, "pull_number")?;
    let method = require_str(args, "method")?;
    let (page, per_page) = page_params(args, 30, 100);
    let pr_base = repo_url(base, owner, repo, &format!("/pulls/{pull_number}"));

    match method {
        "get" => handle_get_pr(http, base, tok, args).await,
        "get_diff" => {
            let resp = http
                .get(&pr_base)
                .bearer_auth(tok)
                .header("User-Agent", "Fabushi")
                .header("Accept", "application/vnd.github.v3.diff")
                .header("X-GitHub-Api-Version", "2022-11-28")
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let status = resp.status();
            let text = resp
                .text()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            if !status.is_success() {
                return Err(MarketplaceDriverError::Execution(format!(
                    "GitHub diff HTTP {}: {}",
                    status.as_u16(),
                    cap_preview_chars(&redact_secrets(&text), 400)
                )));
            }
            const MAX_DIFF_CHARS: usize = 60_000;
            let total_chars = text.chars().count();
            let truncated = total_chars > MAX_DIFF_CHARS;
            Ok(json!({
                "repository": full,
                "pull_number": pull_number,
                "truncated": truncated,
                "total_chars": total_chars,
                "diff": if truncated { cap_preview_chars(&text, MAX_DIFF_CHARS) } else { text },
            }))
        }
        "get_files" => {
            let url = format!("{pr_base}/files?per_page={per_page}&page={page}");
            let resp = github_api_request(http.get(&url), tok)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let has_more = response_has_next_link(resp.headers());
            let val = parse_github_response(resp, Some(&full)).await?;
            let files: Vec<JsonValue> = val
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .map(|f| {
                            json!({
                                "filename": f.get("filename").and_then(JsonValue::as_str),
                                "status": f.get("status").and_then(JsonValue::as_str),
                                "additions": f.get("additions").and_then(JsonValue::as_u64),
                                "deletions": f.get("deletions").and_then(JsonValue::as_u64),
                                "changes": f.get("changes").and_then(JsonValue::as_u64),
                                "patch": f.get("patch").and_then(JsonValue::as_str).map(|p| cap_preview_chars(p, 8000)),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            let returned = files.len();
            Ok(json!({
                "repository": full,
                "pull_number": pull_number,
                "page": page,
                "per_page": per_page,
                "returned": returned,
                "has_more": has_more.unwrap_or(returned >= per_page as usize),
                "files": files,
            }))
        }
        "get_commits" => {
            let url = format!("{pr_base}/commits?per_page={per_page}&page={page}");
            let resp = github_api_request(http.get(&url), tok)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let has_more = response_has_next_link(resp.headers());
            let val = parse_github_response(resp, Some(&full)).await?;
            let commits: Vec<JsonValue> = val
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .map(|c| {
                            json!({
                                "sha": c.get("sha").and_then(JsonValue::as_str),
                                "message": c.pointer("/commit/message").and_then(JsonValue::as_str).map(|m| cap_preview_chars(m.trim(), 240)),
                                "author": c.pointer("/commit/author/name").and_then(JsonValue::as_str),
                                "date": c.pointer("/commit/author/date").and_then(JsonValue::as_str),
                                "html_url": c.get("html_url").and_then(JsonValue::as_str),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            let returned = commits.len();
            Ok(json!({
                "repository": full,
                "pull_number": pull_number,
                "page": page,
                "per_page": per_page,
                "returned": returned,
                "has_more": has_more.unwrap_or(returned >= per_page as usize),
                "commits": commits,
            }))
        }
        "get_status" | "get_check_runs" => {
            let pr_resp = github_api_request(http.get(&pr_base), tok)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let pr_val = parse_github_response(pr_resp, Some(&full)).await?;
            let head_sha = pr_val
                .pointer("/head/sha")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| {
                    MarketplaceDriverError::Execution("Could not resolve PR head SHA".into())
                })?;
            if method == "get_status" {
                let st_url = repo_url(base, owner, repo, &format!("/commits/{head_sha}/status"));
                let resp = github_api_request(http.get(&st_url), tok)
                    .send()
                    .await
                    .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
                let val = parse_github_response(resp, Some(&full)).await?;
                Ok(json!({
                    "repository": full,
                    "pull_number": pull_number,
                    "head_sha": head_sha,
                    "state": val.get("state").and_then(JsonValue::as_str),
                    "total_count": val.get("total_count").and_then(JsonValue::as_u64),
                    "statuses": val.get("statuses").cloned().unwrap_or_else(|| json!([])),
                }))
            } else {
                let cr_url = repo_url(
                    base,
                    owner,
                    repo,
                    &format!("/commits/{head_sha}/check-runs?per_page={per_page}&page={page}"),
                );
                let resp = github_api_request(http.get(&cr_url), tok)
                    .send()
                    .await
                    .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
                let val = parse_github_response(resp, Some(&full)).await?;
                let runs: Vec<JsonValue> = val
                    .get("check_runs")
                    .and_then(JsonValue::as_array)
                    .map(|arr| {
                        arr.iter()
                            .map(|r| {
                                json!({
                                    "id": r.get("id").and_then(JsonValue::as_u64),
                                    "name": r.get("name").and_then(JsonValue::as_str),
                                    "status": r.get("status").and_then(JsonValue::as_str),
                                    "conclusion": r.get("conclusion").and_then(JsonValue::as_str),
                                    "started_at": r.get("started_at").and_then(JsonValue::as_str),
                                    "completed_at": r.get("completed_at").and_then(JsonValue::as_str),
                                    "html_url": r.get("html_url").and_then(JsonValue::as_str),
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                Ok(json!({
                    "repository": full,
                    "pull_number": pull_number,
                    "head_sha": head_sha,
                    "total_count": val.get("total_count").and_then(JsonValue::as_u64),
                    "check_runs": runs,
                }))
            }
        }
        "get_reviews" => {
            let url = format!("{pr_base}/reviews?per_page={per_page}&page={page}");
            let resp = github_api_request(http.get(&url), tok)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let val = parse_github_response(resp, Some(&full)).await?;
            let reviews: Vec<JsonValue> = val
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .map(|r| {
                            json!({
                                "id": r.get("id").and_then(JsonValue::as_u64),
                                "user": r.pointer("/user/login").and_then(JsonValue::as_str),
                                "state": r.get("state").and_then(JsonValue::as_str),
                                "body": r.get("body").and_then(JsonValue::as_str),
                                "submitted_at": r.get("submitted_at").and_then(JsonValue::as_str),
                                "commit_id": r.get("commit_id").and_then(JsonValue::as_str),
                                "html_url": r.get("html_url").and_then(JsonValue::as_str),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            Ok(json!({ "repository": full, "pull_number": pull_number, "reviews": reviews }))
        }
        "get_review_comments" => {
            let url = format!("{pr_base}/comments?per_page={per_page}&page={page}");
            let resp = github_api_request(http.get(&url), tok)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let val = parse_github_response(resp, Some(&full)).await?;
            let comments: Vec<JsonValue> = val
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .map(|c| {
                            json!({
                                "id": c.get("id").and_then(JsonValue::as_u64),
                                "path": c.get("path").and_then(JsonValue::as_str),
                                "line": c.get("line").and_then(JsonValue::as_u64),
                                "original_line": c.get("original_line").and_then(JsonValue::as_u64),
                                "side": c.get("side").and_then(JsonValue::as_str),
                                "user": c.pointer("/user/login").and_then(JsonValue::as_str),
                                "body": c.get("body").and_then(JsonValue::as_str),
                                "in_reply_to_id": c.get("in_reply_to_id").and_then(JsonValue::as_u64),
                                "created_at": c.get("created_at").and_then(JsonValue::as_str),
                                "html_url": c.get("html_url").and_then(JsonValue::as_str),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            Ok(json!({ "repository": full, "pull_number": pull_number, "review_comments": comments }))
        }
        "get_comments" => {
            let url = repo_url(
                base,
                owner,
                repo,
                &format!("/issues/{pull_number}/comments?per_page={per_page}&page={page}"),
            );
            let resp = github_api_request(http.get(&url), tok)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let val = parse_github_response(resp, Some(&full)).await?;
            let comments: Vec<JsonValue> = val
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .map(|c| {
                            json!({
                                "id": c.get("id").and_then(JsonValue::as_u64),
                                "user": c.pointer("/user/login").and_then(JsonValue::as_str),
                                "body": c.get("body").and_then(JsonValue::as_str),
                                "created_at": c.get("created_at").and_then(JsonValue::as_str),
                                "html_url": c.get("html_url").and_then(JsonValue::as_str),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            Ok(json!({ "repository": full, "pull_number": pull_number, "comments": comments }))
        }
        _ => Err(MarketplaceDriverError::Validation(format!(
            "Unsupported pull_request_read method '{method}'"
        ))),
    }
}

async fn handle_pr_review(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let (owner, repo, full) = require_gh_owner_repo(args)?;
    let pull_number = require_u64(args, "pull_number")?;
    let method = require_str(args, "method")?;
    let pr_base = repo_url(base, owner, repo, &format!("/pulls/{pull_number}"));

    match method {
        "create" => {
            let mut payload = serde_json::Map::new();
            if let Some(event) = opt_str(args, "event") {
                payload.insert("event".into(), JsonValue::String(event.to_string()));
            }
            if let Some(body) = args.get("body").and_then(JsonValue::as_str) {
                payload.insert("body".into(), JsonValue::String(body.to_string()));
            }
            if let Some(commit_id) = opt_str(args, "commit_id") {
                payload.insert("commit_id".into(), JsonValue::String(commit_id.to_string()));
            }
            let resp = github_api_request(http.post(format!("{pr_base}/reviews")), tok)
                .json(&JsonValue::Object(payload))
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let val = parse_github_response(resp, Some(&full)).await?;
            Ok(json!({
                "id": val.get("id").and_then(JsonValue::as_u64),
                "state": val.get("state").and_then(JsonValue::as_str),
                "html_url": val.get("html_url").and_then(JsonValue::as_str),
            }))
        }
        "submit" => {
            let review_id = require_u64(args, "review_id")?;
            let event = require_str(args, "event")?;
            let mut payload = json!({ "event": event });
            if let Some(body) = args.get("body").and_then(JsonValue::as_str) {
                payload["body"] = JsonValue::String(body.to_string());
            }
            let resp = github_api_request(
                http.post(format!("{pr_base}/reviews/{review_id}/events")),
                tok,
            )
            .json(&payload)
            .send()
            .await
            .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let val = parse_github_response(resp, Some(&full)).await?;
            Ok(json!({
                "id": val.get("id").and_then(JsonValue::as_u64),
                "state": val.get("state").and_then(JsonValue::as_str),
                "html_url": val.get("html_url").and_then(JsonValue::as_str),
            }))
        }
        "delete" => {
            let review_id = require_u64(args, "review_id")?;
            let resp = github_api_request(http.delete(format!("{pr_base}/reviews/{review_id}")), tok)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let _ = parse_github_empty_or_json(resp, Some(&full)).await?;
            Ok(json!({ "deleted": true, "review_id": review_id }))
        }
        "add_comment" => {
            let body = require_str(args, "body")?;
            let path = require_str(args, "path")?;
            let commit_id = match opt_str(args, "commit_id") {
                Some(c) => c.to_string(),
                None => {
                    let r = github_api_request(http.get(&pr_base), tok)
                        .send()
                        .await
                        .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
                    let pr_val = parse_github_response(r, Some(&full)).await?;
                    pr_val
                        .pointer("/head/sha")
                        .and_then(JsonValue::as_str)
                        .ok_or_else(|| {
                            MarketplaceDriverError::Execution("Could not resolve PR head SHA".into())
                        })?
                        .to_string()
                }
            };
            let mut payload = json!({
                "body": body,
                "path": path,
                "commit_id": commit_id,
                "side": opt_str(args, "side").unwrap_or("RIGHT"),
            });
            if let Some(line) = opt_u64(args, "line") {
                payload["line"] = json!(line);
            }
            if let Some(start_line) = opt_u64(args, "start_line") {
                payload["start_line"] = json!(start_line);
            }
            if let Some(start_side) = opt_str(args, "start_side") {
                payload["start_side"] = JsonValue::String(start_side.to_string());
            }
            let resp = github_api_request(http.post(format!("{pr_base}/comments")), tok)
                .json(&payload)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let val = parse_github_response(resp, Some(&full)).await?;
            Ok(json!({
                "id": val.get("id").and_then(JsonValue::as_u64),
                "path": val.get("path").and_then(JsonValue::as_str),
                "line": val.get("line").and_then(JsonValue::as_u64),
                "html_url": val.get("html_url").and_then(JsonValue::as_str),
            }))
        }
        "reply_comment" => {
            let comment_id = require_u64(args, "comment_id")?;
            let body = require_str(args, "body")?;
            let resp = github_api_request(
                http.post(format!("{pr_base}/comments/{comment_id}/replies")),
                tok,
            )
            .json(&json!({ "body": body }))
            .send()
            .await
            .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let val = parse_github_response(resp, Some(&full)).await?;
            Ok(json!({
                "id": val.get("id").and_then(JsonValue::as_u64),
                "in_reply_to_id": comment_id,
                "html_url": val.get("html_url").and_then(JsonValue::as_str),
            }))
        }
        "resolve_thread" | "unresolve_thread" => {
            let thread_id = require_str(args, "thread_id")?;
            let query = if method == "resolve_thread" {
                "mutation($id: ID!) { resolveReviewThread(input: { threadId: $id }) { thread { id isResolved } } }"
            } else {
                "mutation($id: ID!) { unresolveReviewThread(input: { threadId: $id }) { thread { id isResolved } } }"
            };
            let data = execute_github_graphql(
                http,
                base,
                tok,
                query,
                json!({ "id": thread_id }),
                Some(&full),
            )
            .await?;
            Ok(json!({ "method": method, "thread_id": thread_id, "data": data }))
        }
        _ => Err(MarketplaceDriverError::Validation(format!(
            "Unsupported pull_request_review method '{method}'"
        ))),
    }
}

async fn handle_auto_merge(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let (owner, repo, full) = require_gh_owner_repo(args)?;
    let pull_number = require_u64(args, "pull_number")?;
    let enabled = opt_bool(args, "enabled").unwrap_or(true);
    let url = repo_url(base, owner, repo, &format!("/pulls/{pull_number}"));
    let resp = github_api_request(http.get(&url), tok)
        .send()
        .await
        .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
    let pr_val = parse_github_response(resp, Some(&full)).await?;
    let node_id = pr_val
        .get("node_id")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| MarketplaceDriverError::Execution("PR node_id missing".into()))?;

    if enabled {
        let merge_method = opt_str(args, "merge_method").unwrap_or("MERGE");
        let query = "mutation($input: EnablePullRequestAutoMergeInput!) { enablePullRequestAutoMerge(input: $input) { pullRequest { number autoMergeRequest { enabledAt mergeMethod } } } }";
        let mut input = json!({ "pullRequestId": node_id, "mergeMethod": merge_method });
        if let Some(headline) = opt_str(args, "commit_headline") {
            input["commitHeadline"] = JsonValue::String(headline.to_string());
        }
        if let Some(body) = opt_str(args, "commit_body") {
            input["commitBody"] = JsonValue::String(body.to_string());
        }
        let data = execute_github_graphql(
            http,
            base,
            tok,
            query,
            json!({ "input": input }),
            Some(&full),
        )
        .await?;
        Ok(json!({
            "repository": full,
            "pull_number": pull_number,
            "auto_merge_enabled": true,
            "merge_method": merge_method,
            "data": data,
        }))
    } else {
        let query = "mutation($id: ID!) { disablePullRequestAutoMerge(input: { pullRequestId: $id }) { pullRequest { number } } }";
        let data = execute_github_graphql(
            http,
            base,
            tok,
            query,
            json!({ "id": node_id }),
            Some(&full),
        )
        .await?;
        Ok(json!({
            "repository": full,
            "pull_number": pull_number,
            "auto_merge_enabled": false,
            "data": data,
        }))
    }
}

async fn handle_search_prs(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let raw_query = require_str(args, "query")?;
    let (page, per_page) = page_params(args, 30, 100);
    let mut q = raw_query.to_string();
    if !q.contains("is:pr") && !q.contains("type:pr") {
        q.push_str(" is:pr");
    }
    if let (Some(owner), Some(repo)) = (opt_str(args, "owner"), opt_str(args, "repo")) {
        if !q.contains("repo:") {
            q.push_str(&format!(" repo:{owner}/{repo}"));
        }
    }
    let mut params = vec![
        ("q", q),
        ("per_page", per_page.to_string()),
        ("page", page.to_string()),
    ];
    if let Some(sort) = opt_str(args, "sort") {
        params.push(("sort", sort.to_string()));
    }
    if let Some(order) = opt_str(args, "order") {
        params.push(("order", order.to_string()));
    }
    let resp = github_api_request(http.get(format!("{base}/search/issues")), tok)
        .query(&params)
        .send()
        .await
        .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
    let val = parse_github_response(resp, None).await?;
    let total_count = val.get("total_count").and_then(JsonValue::as_u64).unwrap_or(0);
    let items: Vec<JsonValue> = val
        .get("items")
        .and_then(JsonValue::as_array)
        .map(|arr| {
            arr.iter()
                .map(|it| {
                    json!({
                        "number": it.get("number").and_then(JsonValue::as_u64),
                        "title": it.get("title").and_then(JsonValue::as_str),
                        "state": it.get("state").and_then(JsonValue::as_str),
                        "draft": it.get("draft").and_then(JsonValue::as_bool),
                        "user": it.pointer("/user/login").and_then(JsonValue::as_str),
                        "html_url": it.get("html_url").and_then(JsonValue::as_str),
                        "updated_at": it.get("updated_at").and_then(JsonValue::as_str),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let returned = items.len();
    Ok(json!({
        "total_count": total_count,
        "page": page,
        "per_page": per_page,
        "returned": returned,
        "has_more": (page.saturating_sub(1) * per_page + returned as u64) < total_count,
        "pull_requests": items,
    }))
}
