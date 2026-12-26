//! Repository, Git Data API, Branch, Commit, Release, Tag, Collaborator & Search tools.

use std::collections::{BTreeMap, HashSet};

use base64::Engine as _;
use serde_json::{Value as JsonValue, json};

use crate::routes::marketplace_support::{
    DriverResult, MarketplaceDriverError, cap_preview_chars, encode_github_path_segment,
    encode_github_repo_path, fetch_github_repositories_from_base, github_api_request,
    parse_github_response, redact_secrets, require_gh_owner_repo, response_has_next_link,
};

use super::{
    encode_ref_path, opt_bool, opt_str, page_params, parse_github_empty_or_json, repo_url,
    require_str,
};

pub(super) async fn execute(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    tool_name: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    match tool_name {
        "github_get_user" => handle_get_user(http, base, tok).await,
        "github_list_repos" => handle_list_repos(http, base, tok, args).await,
        "github_get_repo" => handle_get_repo(http, base, tok, args).await,
        "github_create_repository" => handle_create_repository(http, base, tok, args).await,
        "github_fork_repository" => handle_fork_repository(http, base, tok, args).await,
        "github_delete_repository" => handle_delete_repository(http, base, tok, args).await,
        "github_get_file_contents" => handle_get_file_contents(http, base, tok, args).await,
        "github_create_or_update_file" => handle_create_or_update_file(http, base, tok, args).await,
        "github_delete_file" => handle_delete_file(http, base, tok, args).await,
        "github_push_files" => handle_push_files(http, base, tok, args).await,
        "github_list_branches" => handle_list_branches(http, base, tok, args).await,
        "github_create_branch" => handle_create_branch(http, base, tok, args).await,
        "github_delete_branch" => handle_delete_branch(http, base, tok, args).await,
        "github_list_commits" => handle_list_commits(http, base, tok, args).await,
        "github_get_commit" => handle_get_commit(http, base, tok, args).await,
        "github_compare_commits" => handle_compare_commits(http, base, tok, args).await,
        "github_get_repository_tree" => handle_get_repository_tree(http, base, tok, args).await,
        "github_releases_and_tags" => handle_releases_and_tags(http, base, tok, args).await,
        "github_list_repository_collaborators" => {
            handle_list_collaborators(http, base, tok, args).await
        }
        "github_search_code" => handle_search_code(http, base, tok, args).await,
        "github_search" => handle_search(http, base, tok, args).await,
        _ => Err(MarketplaceDriverError::NotFound(format!(
            "Unknown repo tool '{tool_name}'"
        ))),
    }
}

async fn handle_get_user(http: &reqwest::Client, base: &str, tok: &str) -> DriverResult<JsonValue> {
    let resp = github_api_request(http.get(format!("{base}/user")), tok)
        .send()
        .await
        .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
    let val = parse_github_response(resp, None).await?;
    Ok(json!({
        "login": val.get("login").and_then(JsonValue::as_str).unwrap_or(""),
        "id": val.get("id").and_then(JsonValue::as_u64),
        "name": val.get("name").and_then(JsonValue::as_str),
        "html_url": val.get("html_url").and_then(JsonValue::as_str),
        "avatar_url": val.get("avatar_url").and_then(JsonValue::as_str),
        "public_repos": val.get("public_repos").and_then(JsonValue::as_u64),
        "total_private_repos": val.get("total_private_repos").and_then(JsonValue::as_u64),
    }))
}

async fn handle_list_repos(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let (page_u64, per_page_u64) = page_params(args, 100, 100);
    let page = page_u64 as usize;
    let per_page = per_page_u64 as usize;
    let compact = opt_bool(args, "compact").unwrap_or(false);
    let query_filter = opt_str(args, "query").map(str::to_ascii_lowercase);

    let inst_res = fetch_github_repositories_from_base(http, base, tok).await;
    let inst_repos = inst_res.as_ref().cloned().unwrap_or_default();

    let mut meta_by_name: BTreeMap<String, JsonValue> = BTreeMap::new();
    let mut user_repos_err: Option<MarketplaceDriverError> = None;
    const MAX_USER_REPO_PAGES: usize = 5;
    for rp_page in 1..=MAX_USER_REPO_PAGES {
        let user_repos_res = github_api_request(
            http.get(format!(
                "{base}/user/repos?per_page=100&sort=updated&page={rp_page}"
            )),
            tok,
        )
        .send()
        .await;

        match user_repos_res {
            Ok(resp) if resp.status().is_success() => {
                let has_next = response_has_next_link(resp.headers());
                if let Ok(JsonValue::Array(arr)) = resp.json::<JsonValue>().await {
                    let page_len = arr.len();
                    for item in arr {
                        if let Some(full) = item.get("full_name").and_then(JsonValue::as_str) {
                            meta_by_name.insert(full.to_ascii_lowercase(), item);
                        }
                    }
                    if page_len < 100 || has_next == Some(false) {
                        break;
                    }
                } else {
                    break;
                }
            }
            Ok(resp) => {
                if rp_page == 1 {
                    if let Err(err) = parse_github_response(resp, None).await {
                        user_repos_err = Some(err);
                    }
                }
                break;
            }
            Err(e) => {
                if rp_page == 1 {
                    user_repos_err =
                        Some(MarketplaceDriverError::Http(redact_secrets(&e.to_string())));
                }
                break;
            }
        }
    }

    if let Err(MarketplaceDriverError::Unauthorized(msg)) = &inst_res {
        return Err(MarketplaceDriverError::Unauthorized(msg.clone()));
    }
    if inst_repos.is_empty() && meta_by_name.is_empty() {
        if let Some(MarketplaceDriverError::Unauthorized(msg)) = &user_repos_err {
            return Err(MarketplaceDriverError::Unauthorized(msg.clone()));
        }
        if let Err(err) = inst_res {
            return Err(err);
        }
        if let Some(err) = user_repos_err {
            return Err(err);
        }
    }

    let project_repo = |full_name: &str, private: bool, rich: Option<&JsonValue>| -> JsonValue {
        if compact {
            return json!({ "full_name": full_name, "private": private });
        }
        let mut obj = serde_json::Map::new();
        obj.insert("full_name".into(), JsonValue::String(full_name.to_string()));
        obj.insert("private".into(), JsonValue::Bool(private));
        if let Some(branch) = rich
            .and_then(|v| v.get("default_branch"))
            .and_then(JsonValue::as_str)
            .filter(|s| !s.is_empty())
        {
            obj.insert("default_branch".into(), JsonValue::String(branch.to_string()));
        }
        if let Some(desc) = rich
            .and_then(|v| v.get("description"))
            .and_then(JsonValue::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            obj.insert(
                "description".into(),
                JsonValue::String(cap_preview_chars(desc, 200)),
            );
        }
        if let Some(lang) = rich
            .and_then(|v| v.get("language"))
            .and_then(JsonValue::as_str)
            .filter(|s| !s.is_empty())
        {
            obj.insert("language".into(), JsonValue::String(lang.to_string()));
        }
        if let Some(updated) = rich
            .and_then(|v| v.get("updated_at"))
            .and_then(JsonValue::as_str)
            .filter(|s| !s.is_empty())
        {
            obj.insert("updated_at".into(), JsonValue::String(updated.to_string()));
        }
        if let Some(perms) = rich
            .and_then(|v| v.get("permissions"))
            .and_then(JsonValue::as_object)
        {
            let mut granted: Vec<JsonValue> = Vec::new();
            for key in ["admin", "push", "pull"] {
                if perms.get(key).and_then(JsonValue::as_bool) == Some(true) {
                    granted.push(JsonValue::String(key.to_string()));
                }
            }
            if !granted.is_empty() {
                obj.insert("permissions".into(), JsonValue::Array(granted));
            }
        }
        JsonValue::Object(obj)
    };

    let mut merged: Vec<JsonValue> = Vec::new();
    let mut seen = HashSet::new();
    for r in inst_repos {
        let key = r.full_name.to_ascii_lowercase();
        if !seen.insert(key.clone()) {
            continue;
        }
        merged.push(project_repo(&r.full_name, r.private, meta_by_name.get(&key)));
    }
    for (key, item) in meta_by_name {
        if !seen.insert(key) {
            continue;
        }
        let full_name = item.get("full_name").and_then(JsonValue::as_str).unwrap_or("");
        if full_name.is_empty() {
            continue;
        }
        let private = item.get("private").and_then(JsonValue::as_bool).unwrap_or(false);
        merged.push(project_repo(full_name, private, Some(&item)));
    }

    if let Some(ref q) = query_filter {
        merged.retain(|item| {
            let name_hit = item
                .get("full_name")
                .and_then(JsonValue::as_str)
                .is_some_and(|n| n.to_ascii_lowercase().contains(q));
            let desc_hit = item
                .get("description")
                .and_then(JsonValue::as_str)
                .is_some_and(|d| d.to_ascii_lowercase().contains(q));
            name_hit || desc_hit
        });
    }

    let total = merged.len();
    let offset = (page - 1).saturating_mul(per_page);
    let page_items: Vec<JsonValue> = if offset < total {
        merged.into_iter().skip(offset).take(per_page).collect()
    } else {
        Vec::new()
    };
    let returned = page_items.len();
    let has_more = offset + returned < total;
    let mut result = json!({
        "total": total,
        "returned": returned,
        "page": page,
        "per_page": per_page,
        "has_more": has_more,
        "repositories": page_items,
    });
    if total == 0 {
        result["hint"] = json!(
            "No repositories were returned for this GitHub token. Ask the user to grant repository access in Marketplace > Apps > GitHub > Choose repositories, then click Refresh."
        );
    }
    Ok(result)
}

async fn handle_get_repo(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let (owner, repo, full) = require_gh_owner_repo(args)?;
    let url = repo_url(base, owner, repo, "");
    let resp = github_api_request(http.get(&url), tok)
        .send()
        .await
        .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
    let val = parse_github_response(resp, Some(&full)).await?;
    Ok(json!({
        "full_name": val.get("full_name").and_then(JsonValue::as_str),
        "private": val.get("private").and_then(JsonValue::as_bool),
        "default_branch": val.get("default_branch").and_then(JsonValue::as_str),
        "description": val.get("description").and_then(JsonValue::as_str),
        "language": val.get("language").and_then(JsonValue::as_str),
        "html_url": val.get("html_url").and_then(JsonValue::as_str),
        "clone_url": val.get("clone_url").and_then(JsonValue::as_str),
        "permissions": val.get("permissions").cloned(),
        "open_issues_count": val.get("open_issues_count").and_then(JsonValue::as_u64),
        "allow_merge_commit": val.get("allow_merge_commit").and_then(JsonValue::as_bool),
        "allow_squash_merge": val.get("allow_squash_merge").and_then(JsonValue::as_bool),
        "allow_rebase_merge": val.get("allow_rebase_merge").and_then(JsonValue::as_bool),
        "allow_auto_merge": val.get("allow_auto_merge").and_then(JsonValue::as_bool),
        "archived": val.get("archived").and_then(JsonValue::as_bool),
        "updated_at": val.get("updated_at").and_then(JsonValue::as_str),
    }))
}

async fn handle_create_repository(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let name = require_str(args, "name")?;
    let org = opt_str(args, "organization");
    let url = match org {
        Some(o) => format!("{base}/orgs/{}/repos", encode_github_path_segment(o)),
        None => format!("{base}/user/repos"),
    };
    let mut body = json!({
        "name": name,
        "private": opt_bool(args, "private").unwrap_or(true),
        "auto_init": opt_bool(args, "auto_init").unwrap_or(false),
    });
    if let Some(desc) = opt_str(args, "description") {
        body["description"] = JsonValue::String(desc.to_string());
    }
    let resp = github_api_request(http.post(&url), tok)
        .json(&body)
        .send()
        .await
        .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
    let val = parse_github_response(resp, None).await?;
    Ok(json!({
        "full_name": val.get("full_name").and_then(JsonValue::as_str),
        "private": val.get("private").and_then(JsonValue::as_bool),
        "default_branch": val.get("default_branch").and_then(JsonValue::as_str),
        "html_url": val.get("html_url").and_then(JsonValue::as_str),
        "clone_url": val.get("clone_url").and_then(JsonValue::as_str),
    }))
}

async fn handle_fork_repository(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let (owner, repo, full) = require_gh_owner_repo(args)?;
    let url = repo_url(base, owner, repo, "/forks");
    let mut payload = serde_json::Map::new();
    if let Some(org) = opt_str(args, "organization") {
        payload.insert("organization".into(), JsonValue::String(org.to_string()));
    }
    if let Some(name) = opt_str(args, "name") {
        payload.insert("name".into(), JsonValue::String(name.to_string()));
    }
    if let Some(dbo) = opt_bool(args, "default_branch_only") {
        payload.insert("default_branch_only".into(), JsonValue::Bool(dbo));
    }
    let resp = github_api_request(http.post(&url), tok)
        .json(&JsonValue::Object(payload))
        .send()
        .await
        .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
    let val = parse_github_response(resp, Some(&full)).await?;
    Ok(json!({
        "full_name": val.get("full_name").and_then(JsonValue::as_str),
        "private": val.get("private").and_then(JsonValue::as_bool),
        "default_branch": val.get("default_branch").and_then(JsonValue::as_str),
        "html_url": val.get("html_url").and_then(JsonValue::as_str),
        "clone_url": val.get("clone_url").and_then(JsonValue::as_str),
    }))
}

async fn handle_delete_repository(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let (owner, repo, full) = require_gh_owner_repo(args)?;
    if opt_bool(args, "confirm") != Some(true) {
        return Err(MarketplaceDriverError::Validation(
            "confirm=true is required to permanently delete a repository".into(),
        ));
    }
    let url = repo_url(base, owner, repo, "");
    let resp = github_api_request(http.delete(&url), tok)
        .send()
        .await
        .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
    let _ = parse_github_empty_or_json(resp, Some(&full)).await?;
    Ok(json!({ "deleted": true, "repository": full }))
}

async fn handle_get_file_contents(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let (owner, repo, full) = require_gh_owner_repo(args)?;
    let raw_path = args.get("path").and_then(JsonValue::as_str).unwrap_or("");
    let encoded_path = encode_github_repo_path(raw_path);
    let mut url = repo_url(base, owner, repo, "/contents");
    if !encoded_path.is_empty() {
        url.push('/');
        url.push_str(&encoded_path);
    }
    let mut req = github_api_request(http.get(&url), tok);
    if let Some(git_ref) = opt_str(args, "sha").or_else(|| opt_str(args, "ref")) {
        req = req.query(&[("ref", git_ref)]);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
    let val = parse_github_response(resp, Some(&full)).await?;
    if let JsonValue::Array(items) = val {
        let entries: Vec<JsonValue> = items
            .into_iter()
            .map(|it| {
                json!({
                    "name": it.get("name").and_then(JsonValue::as_str),
                    "path": it.get("path").and_then(JsonValue::as_str),
                    "type": it.get("type").and_then(JsonValue::as_str),
                    "size": it.get("size").and_then(JsonValue::as_u64),
                    "sha": it.get("sha").and_then(JsonValue::as_str),
                })
            })
            .collect();
        return Ok(json!({
            "type": "dir",
            "repository": full,
            "path": raw_path.trim_start_matches('/'),
            "count": entries.len(),
            "entries": entries,
        }));
    }
    let encoding = val.get("encoding").and_then(JsonValue::as_str).unwrap_or("");
    let decoded_content = if encoding.eq_ignore_ascii_case("base64") {
        let b64_clean: String = val
            .get("content")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        base64::engine::general_purpose::STANDARD
            .decode(b64_clean.as_bytes())
            .ok()
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
    } else {
        val.get("content").and_then(JsonValue::as_str).map(str::to_string)
    };
    Ok(json!({
        "type": val.get("type").and_then(JsonValue::as_str).unwrap_or("file"),
        "repository": full,
        "name": val.get("name").and_then(JsonValue::as_str),
        "path": val.get("path").and_then(JsonValue::as_str),
        "sha": val.get("sha").and_then(JsonValue::as_str),
        "size": val.get("size").and_then(JsonValue::as_u64),
        "html_url": val.get("html_url").and_then(JsonValue::as_str),
        "content": decoded_content,
    }))
}

async fn resolve_existing_file_sha(
    http: &reqwest::Client,
    url: &str,
    tok: &str,
    branch: Option<&str>,
) -> Option<String> {
    let mut probe_req = github_api_request(http.get(url), tok);
    if let Some(br) = branch {
        probe_req = probe_req.query(&[("ref", br)]);
    }
    if let Ok(r) = probe_req.send().await {
        if r.status().is_success() {
            if let Ok(existing) = r.json::<JsonValue>().await {
                return existing
                    .get("sha")
                    .and_then(JsonValue::as_str)
                    .map(str::to_string);
            }
        }
    }
    None
}

async fn handle_create_or_update_file(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let (owner, repo, full) = require_gh_owner_repo(args)?;
    let raw_path = require_str(args, "path")?;
    let content = args
        .get("content")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| MarketplaceDriverError::Validation("content is required".into()))?;
    let message = require_str(args, "message")?;
    let branch = opt_str(args, "branch");

    let encoded_path = encode_github_repo_path(raw_path);
    let url = repo_url(base, owner, repo, &format!("/contents/{encoded_path}"));

    let mut sha = opt_str(args, "sha").map(str::to_string);
    if sha.is_none() {
        sha = resolve_existing_file_sha(http, &url, tok, branch).await;
    }

    let encoded_content = base64::engine::general_purpose::STANDARD.encode(content.as_bytes());
    let mut payload = json!({ "message": message, "content": encoded_content });
    if let Some(br) = branch {
        payload["branch"] = JsonValue::String(br.to_string());
    }
    if let Some(ref s) = sha {
        payload["sha"] = JsonValue::String(s.clone());
    }

    let resp = github_api_request(http.put(&url), tok)
        .json(&payload)
        .send()
        .await
        .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
    let val = parse_github_response(resp, Some(&full)).await?;
    Ok(json!({
        "repository": full,
        "path": val.pointer("/content/path").and_then(JsonValue::as_str).unwrap_or(raw_path),
        "sha": val.pointer("/content/sha").and_then(JsonValue::as_str),
        "commit_sha": val.pointer("/commit/sha").and_then(JsonValue::as_str),
        "commit_url": val.pointer("/commit/html_url").and_then(JsonValue::as_str),
        "message": val.pointer("/commit/message").and_then(JsonValue::as_str).unwrap_or(message),
    }))
}

async fn handle_delete_file(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let (owner, repo, full) = require_gh_owner_repo(args)?;
    let raw_path = require_str(args, "path")?;
    let message = require_str(args, "message")?;
    let branch = require_str(args, "branch")?;

    let encoded_path = encode_github_repo_path(raw_path);
    let url = repo_url(base, owner, repo, &format!("/contents/{encoded_path}"));

    let sha = match opt_str(args, "sha").map(str::to_string) {
        Some(s) => s,
        None => resolve_existing_file_sha(http, &url, tok, Some(branch))
            .await
            .ok_or_else(|| {
                MarketplaceDriverError::NotFound(format!(
                    "File '{raw_path}' not found on branch '{branch}' in {full}."
                ))
            })?,
    };

    let resp = github_api_request(http.delete(&url), tok)
        .json(&json!({ "message": message, "sha": sha, "branch": branch }))
        .send()
        .await
        .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
    let val = parse_github_response(resp, Some(&full)).await?;
    Ok(json!({
        "deleted": true,
        "repository": full,
        "path": raw_path,
        "branch": branch,
        "commit_sha": val.pointer("/commit/sha").and_then(JsonValue::as_str),
        "commit_url": val.pointer("/commit/html_url").and_then(JsonValue::as_str),
    }))
}

/// Atomically commits multiple files to a branch using the Git Data API:
/// 1) GET ref -> base commit SHA
/// 2) GET commit -> base tree SHA
/// 3) POST trees -> new tree SHA
/// 4) POST commits -> new commit SHA
/// 5) PATCH ref -> advance branch head
async fn handle_push_files(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let (owner, repo, full) = require_gh_owner_repo(args)?;
    let branch = require_str(args, "branch")?.trim_start_matches("refs/heads/");
    let message = require_str(args, "message")?;
    let files = args
        .get("files")
        .and_then(JsonValue::as_array)
        .filter(|arr| !arr.is_empty())
        .ok_or_else(|| {
            MarketplaceDriverError::Validation("files must be a non-empty array".into())
        })?;

    let mut tree_entries = Vec::with_capacity(files.len());
    let mut paths = Vec::with_capacity(files.len());
    for entry in files {
        let path = entry
            .get("path")
            .and_then(JsonValue::as_str)
            .map(|p| p.trim().trim_start_matches('/'))
            .filter(|p| !p.is_empty())
            .ok_or_else(|| {
                MarketplaceDriverError::Validation("each file entry requires a non-empty path".into())
            })?;
        let is_delete = entry.get("delete").and_then(JsonValue::as_bool).unwrap_or(false);
        if is_delete {
            tree_entries.push(json!({
                "path": path,
                "mode": "100644",
                "type": "blob",
                "sha": JsonValue::Null,
            }));
        } else {
            let content = entry
                .get("content")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| {
                    MarketplaceDriverError::Validation(format!(
                        "file '{path}' requires content unless delete=true"
                    ))
                })?;
            tree_entries.push(json!({
                "path": path,
                "mode": "100644",
                "type": "blob",
                "content": content,
            }));
        }
        paths.push(path.to_string());
    }

    // 1. Resolve branch head commit SHA
    let ref_url = repo_url(
        base,
        owner,
        repo,
        &format!("/git/ref/heads/{}", encode_ref_path(branch)),
    );
    let ref_resp = github_api_request(http.get(&ref_url), tok)
        .send()
        .await
        .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
    let ref_val = parse_github_response(ref_resp, Some(&full)).await?;
    let parent_commit_sha = ref_val
        .pointer("/object/sha")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| {
            MarketplaceDriverError::Execution("Could not resolve branch HEAD commit SHA".into())
        })?;

    // 2. Resolve base tree SHA from parent commit
    let commit_get_url = repo_url(base, owner, repo, &format!("/git/commits/{parent_commit_sha}"));
    let commit_resp = github_api_request(http.get(&commit_get_url), tok)
        .send()
        .await
        .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
    let commit_val = parse_github_response(commit_resp, Some(&full)).await?;
    let base_tree_sha = commit_val
        .pointer("/tree/sha")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| {
            MarketplaceDriverError::Execution("Could not resolve base tree SHA".into())
        })?;

    // 3. Create new Git tree
    let trees_url = repo_url(base, owner, repo, "/git/trees");
    let tree_resp = github_api_request(http.post(&trees_url), tok)
        .json(&json!({ "base_tree": base_tree_sha, "tree": tree_entries }))
        .send()
        .await
        .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
    let tree_val = parse_github_response(tree_resp, Some(&full)).await?;
    let new_tree_sha = tree_val
        .get("sha")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| MarketplaceDriverError::Execution("Git tree creation returned no SHA".into()))?;

    // 4. Create new commit
    let commits_url = repo_url(base, owner, repo, "/git/commits");
    let new_commit_resp = github_api_request(http.post(&commits_url), tok)
        .json(&json!({
            "message": message,
            "tree": new_tree_sha,
            "parents": [parent_commit_sha],
        }))
        .send()
        .await
        .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
    let new_commit_val = parse_github_response(new_commit_resp, Some(&full)).await?;
    let new_commit_sha = new_commit_val
        .get("sha")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| {
            MarketplaceDriverError::Execution("Git commit creation returned no SHA".into())
        })?;

    // 5. Update branch reference
    let update_ref_url = repo_url(
        base,
        owner,
        repo,
        &format!("/git/refs/heads/{}", encode_ref_path(branch)),
    );
    let update_resp = github_api_request(http.patch(&update_ref_url), tok)
        .json(&json!({ "sha": new_commit_sha, "force": false }))
        .send()
        .await
        .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
    let _ = parse_github_response(update_resp, Some(&full)).await?;

    Ok(json!({
        "repository": full,
        "branch": branch,
        "commit_sha": new_commit_sha,
        "tree_sha": new_tree_sha,
        "parent_sha": parent_commit_sha,
        "files_count": paths.len(),
        "files": paths,
        "html_url": new_commit_val.get("html_url").and_then(JsonValue::as_str),
        "message": message,
    }))
}

async fn handle_list_branches(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let (owner, repo, full) = require_gh_owner_repo(args)?;
    let (page, per_page) = page_params(args, 50, 100);
    let url = repo_url(
        base,
        owner,
        repo,
        &format!("/branches?per_page={per_page}&page={page}"),
    );
    let resp = github_api_request(http.get(&url), tok)
        .send()
        .await
        .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
    let has_more = response_has_next_link(resp.headers());
    let val = parse_github_response(resp, Some(&full)).await?;
    let branches: Vec<JsonValue> = val
        .as_array()
        .map(|arr| {
            arr.iter()
                .map(|b| {
                    json!({
                        "name": b.get("name").and_then(JsonValue::as_str),
                        "sha": b.pointer("/commit/sha").and_then(JsonValue::as_str),
                        "protected": b.get("protected").and_then(JsonValue::as_bool),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let returned = branches.len();
    Ok(json!({
        "repository": full,
        "page": page,
        "per_page": per_page,
        "returned": returned,
        "has_more": has_more.unwrap_or(returned >= per_page as usize),
        "branches": branches,
    }))
}

async fn handle_create_branch(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let (owner, repo, full) = require_gh_owner_repo(args)?;
    let branch = require_str(args, "branch")?.trim_start_matches("refs/heads/");
    let mut target_sha = opt_str(args, "sha").map(str::to_string);

    if target_sha.is_none() {
        let from_branch = match opt_str(args, "from_branch") {
            Some(b) => b.to_string(),
            None => {
                let r_url = repo_url(base, owner, repo, "");
                let r = github_api_request(http.get(&r_url), tok)
                    .send()
                    .await
                    .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
                let rv = parse_github_response(r, Some(&full)).await?;
                rv.get("default_branch")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("main")
                    .to_string()
            }
        };
        let ref_url = repo_url(
            base,
            owner,
            repo,
            &format!("/git/ref/heads/{}", encode_ref_path(&from_branch)),
        );
        let ref_resp = github_api_request(http.get(&ref_url), tok)
            .send()
            .await
            .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
        let ref_val = parse_github_response(ref_resp, Some(&full)).await?;
        target_sha = ref_val
            .pointer("/object/sha")
            .and_then(JsonValue::as_str)
            .map(str::to_string);
    }

    let sha = target_sha.ok_or_else(|| {
        MarketplaceDriverError::Execution("Could not resolve base branch commit SHA.".into())
    })?;

    let create_url = repo_url(base, owner, repo, "/git/refs");
    let resp = github_api_request(http.post(&create_url), tok)
        .json(&json!({ "ref": format!("refs/heads/{branch}"), "sha": sha }))
        .send()
        .await
        .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
    parse_github_response(resp, Some(&full)).await
}

async fn handle_delete_branch(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let (owner, repo, full) = require_gh_owner_repo(args)?;
    let branch = require_str(args, "branch")?.trim_start_matches("refs/heads/");
    let url = repo_url(
        base,
        owner,
        repo,
        &format!("/git/refs/heads/{}", encode_ref_path(branch)),
    );
    let resp = github_api_request(http.delete(&url), tok)
        .send()
        .await
        .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
    let _ = parse_github_empty_or_json(resp, Some(&full)).await?;
    Ok(json!({ "deleted": true, "repository": full, "branch": branch }))
}

async fn handle_list_commits(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let (owner, repo, full) = require_gh_owner_repo(args)?;
    let (page, per_page) = page_params(args, 20, 100);
    let url = repo_url(base, owner, repo, "/commits");
    let mut params: Vec<(&str, String)> = vec![
        ("per_page", per_page.to_string()),
        ("page", page.to_string()),
    ];
    for key in ["sha", "path", "author", "since", "until"] {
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
    let commits: Vec<JsonValue> = val
        .as_array()
        .map(|arr| {
            arr.iter()
                .map(|c| {
                    let msg = c
                        .pointer("/commit/message")
                        .and_then(JsonValue::as_str)
                        .map(|m| cap_preview_chars(m.trim(), 240));
                    json!({
                        "sha": c.get("sha").and_then(JsonValue::as_str),
                        "message": msg,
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
        "page": page,
        "per_page": per_page,
        "returned": returned,
        "has_more": has_more.unwrap_or(returned >= per_page as usize),
        "commits": commits,
    }))
}

async fn handle_get_commit(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let (owner, repo, full) = require_gh_owner_repo(args)?;
    let git_ref = opt_str(args, "ref")
        .or_else(|| opt_str(args, "sha"))
        .ok_or_else(|| MarketplaceDriverError::Validation("ref is required".into()))?;
    let detail = opt_str(args, "detail").unwrap_or("full_patch");
    let (page, per_page) = page_params(args, 50, 100);
    let url = repo_url(base, owner, repo, &format!("/commits/{}", encode_ref_path(git_ref)));
    let resp = github_api_request(http.get(&url), tok)
        .query(&[("per_page", per_page.to_string()), ("page", page.to_string())])
        .send()
        .await
        .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
    let val = parse_github_response(resp, Some(&full)).await?;

    if detail.eq_ignore_ascii_case("none") {
        return Ok(json!({
            "sha": val.get("sha").and_then(JsonValue::as_str),
            "message": val.pointer("/commit/message").and_then(JsonValue::as_str),
            "author": val.pointer("/commit/author/name").and_then(JsonValue::as_str),
            "date": val.pointer("/commit/author/date").and_then(JsonValue::as_str),
            "html_url": val.get("html_url").and_then(JsonValue::as_str),
        }));
    }

    const MAX_COMMIT_FILE_PATCH_CHARS: usize = 8_000;
    let include_patch = !detail.eq_ignore_ascii_case("stats");
    let total_files = val.get("files").and_then(JsonValue::as_array).map(Vec::len).unwrap_or(0);
    let files: Vec<JsonValue> = val
        .get("files")
        .and_then(JsonValue::as_array)
        .map(|arr| {
            arr.iter()
                .take(per_page as usize)
                .map(|f| {
                    let mut obj = serde_json::Map::new();
                    if let Some(name) = f.get("filename").and_then(JsonValue::as_str) {
                        obj.insert("filename".into(), JsonValue::String(name.to_string()));
                    }
                    if let Some(st) = f.get("status").and_then(JsonValue::as_str) {
                        obj.insert("status".into(), JsonValue::String(st.to_string()));
                    }
                    if let Some(a) = f.get("additions").and_then(JsonValue::as_u64) {
                        obj.insert("additions".into(), json!(a));
                    }
                    if let Some(d) = f.get("deletions").and_then(JsonValue::as_u64) {
                        obj.insert("deletions".into(), json!(d));
                    }
                    if include_patch {
                        if let Some(patch) = f.get("patch").and_then(JsonValue::as_str) {
                            let patch_len = patch.chars().count();
                            if patch_len > MAX_COMMIT_FILE_PATCH_CHARS {
                                obj.insert(
                                    "patch".into(),
                                    JsonValue::String(cap_preview_chars(patch, MAX_COMMIT_FILE_PATCH_CHARS)),
                                );
                                obj.insert("patch_truncated".into(), JsonValue::Bool(true));
                                obj.insert("patch_total_chars".into(), json!(patch_len));
                            } else {
                                obj.insert("patch".into(), JsonValue::String(patch.to_string()));
                            }
                        }
                    }
                    JsonValue::Object(obj)
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(json!({
        "sha": val.get("sha").and_then(JsonValue::as_str),
        "message": val.pointer("/commit/message").and_then(JsonValue::as_str),
        "author": val.pointer("/commit/author/name").and_then(JsonValue::as_str),
        "date": val.pointer("/commit/author/date").and_then(JsonValue::as_str),
        "stats": val.get("stats").cloned(),
        "total_files": total_files,
        "files": files,
        "html_url": val.get("html_url").and_then(JsonValue::as_str),
    }))
}

async fn handle_compare_commits(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let (owner, repo, full) = require_gh_owner_repo(args)?;
    let base_ref = require_str(args, "base")?;
    let head_ref = require_str(args, "head")?;
    let (page, per_page) = page_params(args, 50, 100);
    let url = repo_url(
        base,
        owner,
        repo,
        &format!(
            "/compare/{}...{}",
            encode_ref_path(base_ref),
            encode_ref_path(head_ref)
        ),
    );
    let resp = github_api_request(http.get(&url), tok)
        .query(&[("per_page", per_page.to_string()), ("page", page.to_string())])
        .send()
        .await
        .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
    let val = parse_github_response(resp, Some(&full)).await?;

    let commits: Vec<JsonValue> = val
        .get("commits")
        .and_then(JsonValue::as_array)
        .map(|arr| {
            arr.iter()
                .take(50)
                .map(|c| {
                    json!({
                        "sha": c.get("sha").and_then(JsonValue::as_str),
                        "message": c.pointer("/commit/message").and_then(JsonValue::as_str).map(|m| cap_preview_chars(m.trim(), 200)),
                        "author": c.pointer("/commit/author/name").and_then(JsonValue::as_str),
                        "date": c.pointer("/commit/author/date").and_then(JsonValue::as_str),
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    let files: Vec<JsonValue> = val
        .get("files")
        .and_then(JsonValue::as_array)
        .map(|arr| {
            arr.iter()
                .take(100)
                .map(|f| {
                    json!({
                        "filename": f.get("filename").and_then(JsonValue::as_str),
                        "status": f.get("status").and_then(JsonValue::as_str),
                        "additions": f.get("additions").and_then(JsonValue::as_u64),
                        "deletions": f.get("deletions").and_then(JsonValue::as_u64),
                        "changes": f.get("changes").and_then(JsonValue::as_u64),
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    Ok(json!({
        "repository": full,
        "status": val.get("status").and_then(JsonValue::as_str),
        "ahead_by": val.get("ahead_by").and_then(JsonValue::as_u64),
        "behind_by": val.get("behind_by").and_then(JsonValue::as_u64),
        "total_commits": val.get("total_commits").and_then(JsonValue::as_u64),
        "html_url": val.get("html_url").and_then(JsonValue::as_str),
        "commits": commits,
        "files": files,
    }))
}

async fn handle_get_repository_tree(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let (owner, repo, full) = require_gh_owner_repo(args)?;
    let tree_sha = match opt_str(args, "tree_sha") {
        Some(s) => s.to_string(),
        None => {
            let r_url = repo_url(base, owner, repo, "");
            let r = github_api_request(http.get(&r_url), tok)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let rv = parse_github_response(r, Some(&full)).await?;
            rv.get("default_branch")
                .and_then(JsonValue::as_str)
                .unwrap_or("main")
                .to_string()
        }
    };
    let recursive = opt_bool(args, "recursive").unwrap_or(false);
    let path_filter = opt_str(args, "path_filter").map(|p| p.trim_start_matches('/'));
    let url = repo_url(
        base,
        owner,
        repo,
        &format!("/git/trees/{}", encode_ref_path(&tree_sha)),
    );
    let mut req = github_api_request(http.get(&url), tok);
    if recursive {
        req = req.query(&[("recursive", "1")]);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
    let val = parse_github_response(resp, Some(&full)).await?;
    let mut entries: Vec<JsonValue> = val
        .get("tree")
        .and_then(JsonValue::as_array)
        .map(|arr| {
            arr.iter()
                .filter(|it| {
                    path_filter.is_none_or(|prefix| {
                        it.get("path")
                            .and_then(JsonValue::as_str)
                            .is_some_and(|p| p.starts_with(prefix))
                    })
                })
                .map(|it| {
                    json!({
                        "path": it.get("path").and_then(JsonValue::as_str),
                        "type": it.get("type").and_then(JsonValue::as_str),
                        "mode": it.get("mode").and_then(JsonValue::as_str),
                        "size": it.get("size").and_then(JsonValue::as_u64),
                        "sha": it.get("sha").and_then(JsonValue::as_str),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let total = entries.len();
    const MAX_TREE_ENTRIES: usize = 500;
    let truncated_by_cap = total > MAX_TREE_ENTRIES;
    if truncated_by_cap {
        entries.truncate(MAX_TREE_ENTRIES);
    }
    Ok(json!({
        "repository": full,
        "sha": val.get("sha").and_then(JsonValue::as_str),
        "truncated": val.get("truncated").and_then(JsonValue::as_bool).unwrap_or(false) || truncated_by_cap,
        "total_matched": total,
        "returned": entries.len(),
        "tree": entries,
    }))
}

async fn handle_releases_and_tags(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let (owner, repo, full) = require_gh_owner_repo(args)?;
    let method = require_str(args, "method")?;
    let (page, per_page) = page_params(args, 30, 100);

    let project_release = |r: &JsonValue| -> JsonValue {
        json!({
            "id": r.get("id").and_then(JsonValue::as_u64),
            "tag_name": r.get("tag_name").and_then(JsonValue::as_str),
            "name": r.get("name").and_then(JsonValue::as_str),
            "draft": r.get("draft").and_then(JsonValue::as_bool),
            "prerelease": r.get("prerelease").and_then(JsonValue::as_bool),
            "published_at": r.get("published_at").and_then(JsonValue::as_str),
            "author": r.pointer("/author/login").and_then(JsonValue::as_str),
            "body": r.get("body").and_then(JsonValue::as_str).map(|b| cap_preview_chars(b, 2000)),
            "html_url": r.get("html_url").and_then(JsonValue::as_str),
        })
    };

    match method {
        "list_releases" => {
            let url = repo_url(
                base,
                owner,
                repo,
                &format!("/releases?per_page={per_page}&page={page}"),
            );
            let resp = github_api_request(http.get(&url), tok)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let has_more = response_has_next_link(resp.headers());
            let val = parse_github_response(resp, Some(&full)).await?;
            let releases: Vec<JsonValue> = val
                .as_array()
                .map(|arr| arr.iter().map(project_release).collect())
                .unwrap_or_default();
            let returned = releases.len();
            Ok(json!({
                "repository": full,
                "page": page,
                "per_page": per_page,
                "returned": returned,
                "has_more": has_more.unwrap_or(returned >= per_page as usize),
                "releases": releases,
            }))
        }
        "get_latest_release" => {
            let url = repo_url(base, owner, repo, "/releases/latest");
            let resp = github_api_request(http.get(&url), tok)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let val = parse_github_response(resp, Some(&full)).await?;
            Ok(project_release(&val))
        }
        "get_release_by_tag" => {
            let tag = require_str(args, "tag")?;
            let url = repo_url(
                base,
                owner,
                repo,
                &format!("/releases/tags/{}", encode_ref_path(tag)),
            );
            let resp = github_api_request(http.get(&url), tok)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let val = parse_github_response(resp, Some(&full)).await?;
            Ok(project_release(&val))
        }
        "create_release" => {
            let tag = require_str(args, "tag")?;
            let mut payload = json!({ "tag_name": tag });
            if let Some(target) = opt_str(args, "target_commitish") {
                payload["target_commitish"] = JsonValue::String(target.to_string());
            }
            if let Some(name) = opt_str(args, "name") {
                payload["name"] = JsonValue::String(name.to_string());
            }
            if let Some(body) = args.get("body").and_then(JsonValue::as_str) {
                payload["body"] = JsonValue::String(body.to_string());
            }
            if let Some(draft) = opt_bool(args, "draft") {
                payload["draft"] = JsonValue::Bool(draft);
            }
            if let Some(pre) = opt_bool(args, "prerelease") {
                payload["prerelease"] = JsonValue::Bool(pre);
            }
            if let Some(generate_notes) = opt_bool(args, "generate_release_notes") {
                payload["generate_release_notes"] = JsonValue::Bool(generate_notes);
            }
            let url = repo_url(base, owner, repo, "/releases");
            let resp = github_api_request(http.post(&url), tok)
                .json(&payload)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let val = parse_github_response(resp, Some(&full)).await?;
            Ok(project_release(&val))
        }
        "list_tags" => {
            let url = repo_url(
                base,
                owner,
                repo,
                &format!("/tags?per_page={per_page}&page={page}"),
            );
            let resp = github_api_request(http.get(&url), tok)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let has_more = response_has_next_link(resp.headers());
            let val = parse_github_response(resp, Some(&full)).await?;
            let tags: Vec<JsonValue> = val
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .map(|t| {
                            json!({
                                "name": t.get("name").and_then(JsonValue::as_str),
                                "sha": t.pointer("/commit/sha").and_then(JsonValue::as_str),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            let returned = tags.len();
            Ok(json!({
                "repository": full,
                "page": page,
                "per_page": per_page,
                "returned": returned,
                "has_more": has_more.unwrap_or(returned >= per_page as usize),
                "tags": tags,
            }))
        }
        "get_tag" => {
            let tag = require_str(args, "tag")?;
            let ref_url = repo_url(
                base,
                owner,
                repo,
                &format!("/git/ref/tags/{}", encode_ref_path(tag)),
            );
            let ref_resp = github_api_request(http.get(&ref_url), tok)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let ref_val = parse_github_response(ref_resp, Some(&full)).await?;
            let obj_type = ref_val
                .pointer("/object/type")
                .and_then(JsonValue::as_str)
                .unwrap_or("commit");
            let obj_sha = ref_val
                .pointer("/object/sha")
                .and_then(JsonValue::as_str)
                .unwrap_or("");
            if obj_type == "tag" && !obj_sha.is_empty() {
                let tag_url = repo_url(base, owner, repo, &format!("/git/tags/{obj_sha}"));
                let tag_resp = github_api_request(http.get(&tag_url), tok)
                    .send()
                    .await
                    .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
                return parse_github_response(tag_resp, Some(&full)).await;
            }
            Ok(json!({
                "repository": full,
                "ref": ref_val.get("ref").and_then(JsonValue::as_str),
                "object_type": obj_type,
                "sha": obj_sha,
            }))
        }
        _ => Err(MarketplaceDriverError::Validation(format!(
            "Unsupported releases_and_tags method '{method}'"
        ))),
    }
}

async fn handle_list_collaborators(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let (owner, repo, full) = require_gh_owner_repo(args)?;
    let (page, per_page) = page_params(args, 30, 100);
    let affiliation = opt_str(args, "affiliation").unwrap_or("all");
    let url = repo_url(base, owner, repo, "/collaborators");
    let resp = github_api_request(http.get(&url), tok)
        .query(&[
            ("affiliation", affiliation),
            ("per_page", &per_page.to_string()),
            ("page", &page.to_string()),
        ])
        .send()
        .await
        .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
    let has_more = response_has_next_link(resp.headers());
    let val = parse_github_response(resp, Some(&full)).await?;
    let collaborators: Vec<JsonValue> = val
        .as_array()
        .map(|arr| {
            arr.iter()
                .map(|u| {
                    json!({
                        "login": u.get("login").and_then(JsonValue::as_str),
                        "role_name": u.get("role_name").and_then(JsonValue::as_str),
                        "permissions": u.get("permissions").cloned(),
                        "html_url": u.get("html_url").and_then(JsonValue::as_str),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let returned = collaborators.len();
    Ok(json!({
        "repository": full,
        "page": page,
        "per_page": per_page,
        "returned": returned,
        "has_more": has_more.unwrap_or(returned >= per_page as usize),
        "collaborators": collaborators,
    }))
}

async fn handle_search_code(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let q = opt_str(args, "q")
        .or_else(|| opt_str(args, "query"))
        .ok_or_else(|| MarketplaceDriverError::Validation("q is required".into()))?;
    let (page, per_page) = page_params(args, 20, 50);
    let mut params = vec![
        ("q", q.to_string()),
        ("per_page", per_page.to_string()),
        ("page", page.to_string()),
    ];
    if let Some(sort) = opt_str(args, "sort") {
        params.push(("sort", sort.to_string()));
    }
    if let Some(order) = opt_str(args, "order") {
        params.push(("order", order.to_string()));
    }
    let resp = github_api_request(http.get(format!("{base}/search/code")), tok)
        .query(&params)
        .send()
        .await
        .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
    let val = parse_github_response(resp, None).await?;
    let total_count = val.get("total_count").and_then(JsonValue::as_u64).unwrap_or(0);
    let incomplete_results = val
        .get("incomplete_results")
        .and_then(JsonValue::as_bool)
        .unwrap_or(false);
    let items: Vec<JsonValue> = val
        .get("items")
        .and_then(JsonValue::as_array)
        .map(|arr| {
            arr.iter()
                .map(|it| {
                    let mut obj = serde_json::Map::new();
                    if let Some(repo_full) = it.pointer("/repository/full_name").and_then(JsonValue::as_str) {
                        obj.insert("repository".into(), JsonValue::String(repo_full.to_string()));
                    }
                    if let Some(priv_flag) = it.pointer("/repository/private").and_then(JsonValue::as_bool) {
                        obj.insert("private".into(), JsonValue::Bool(priv_flag));
                    }
                    for key in ["path", "name", "sha", "html_url"] {
                        if let Some(v) = it.get(key).and_then(JsonValue::as_str) {
                            obj.insert(key.into(), JsonValue::String(v.to_string()));
                        }
                    }
                    JsonValue::Object(obj)
                })
                .collect()
        })
        .unwrap_or_default();
    let returned = items.len();
    Ok(json!({
        "total_count": total_count,
        "incomplete_results": incomplete_results,
        "page": page,
        "per_page": per_page,
        "returned": returned,
        "has_more": (page.saturating_sub(1) * per_page + returned as u64) < total_count,
        "items": items,
    }))
}

async fn handle_search(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let target = require_str(args, "target")?;
    let raw_query = require_str(args, "query")?;
    let (page, per_page) = page_params(args, 30, 100);

    let (endpoint, effective_query) = match target {
        "repositories" => ("repositories", raw_query.to_string()),
        "commits" => ("commits", raw_query.to_string()),
        "users" => {
            let q = if raw_query.contains("type:") {
                raw_query.to_string()
            } else {
                format!("{raw_query} type:user")
            };
            ("users", q)
        }
        "orgs" => {
            let q = if raw_query.contains("type:") {
                raw_query.to_string()
            } else {
                format!("{raw_query} type:org")
            };
            ("users", q)
        }
        _ => {
            return Err(MarketplaceDriverError::Validation(format!(
                "Unsupported search target '{target}'. Expected repositories, commits, users, or orgs."
            )));
        }
    };

    let mut params = vec![
        ("q", effective_query),
        ("per_page", per_page.to_string()),
        ("page", page.to_string()),
    ];
    if let Some(sort) = opt_str(args, "sort") {
        params.push(("sort", sort.to_string()));
    }
    if let Some(order) = opt_str(args, "order") {
        params.push(("order", order.to_string()));
    }
    let resp = github_api_request(http.get(format!("{base}/search/{endpoint}")), tok)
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
                .map(|it| match target {
                    "repositories" => json!({
                        "full_name": it.get("full_name").and_then(JsonValue::as_str),
                        "private": it.get("private").and_then(JsonValue::as_bool),
                        "description": it.get("description").and_then(JsonValue::as_str).map(|d| cap_preview_chars(d, 200)),
                        "language": it.get("language").and_then(JsonValue::as_str),
                        "stargazers_count": it.get("stargazers_count").and_then(JsonValue::as_u64),
                        "default_branch": it.get("default_branch").and_then(JsonValue::as_str),
                        "html_url": it.get("html_url").and_then(JsonValue::as_str),
                    }),
                    "commits" => json!({
                        "sha": it.get("sha").and_then(JsonValue::as_str),
                        "repository": it.pointer("/repository/full_name").and_then(JsonValue::as_str),
                        "message": it.pointer("/commit/message").and_then(JsonValue::as_str).map(|m| cap_preview_chars(m.trim(), 200)),
                        "author": it.pointer("/commit/author/name").and_then(JsonValue::as_str),
                        "date": it.pointer("/commit/author/date").and_then(JsonValue::as_str),
                        "html_url": it.get("html_url").and_then(JsonValue::as_str),
                    }),
                    _ => json!({
                        "login": it.get("login").and_then(JsonValue::as_str),
                        "id": it.get("id").and_then(JsonValue::as_u64),
                        "type": it.get("type").and_then(JsonValue::as_str),
                        "html_url": it.get("html_url").and_then(JsonValue::as_str),
                    }),
                })
                .collect()
        })
        .unwrap_or_default();
    let returned = items.len();
    Ok(json!({
        "target": target,
        "total_count": total_count,
        "page": page,
        "per_page": per_page,
        "returned": returned,
        "has_more": (page.saturating_sub(1) * per_page + returned as u64) < total_count,
        "items": items,
    }))
}
