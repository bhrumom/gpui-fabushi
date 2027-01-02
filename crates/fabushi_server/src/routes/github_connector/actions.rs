//! GitHub Actions CI/CD tool implementations (Official GitHub MCP v2 parity).
//!
//! Covers:
//! - `github_actions_list` (`list_workflows`, `list_workflow_runs`, `list_workflow_jobs`,
//!   `list_workflow_run_artifacts`)
//! - `github_actions_get` (`get_workflow`, `get_workflow_run`, `get_workflow_run_usage`,
//!   `get_workflow_job`, `get_workflow_run_logs_url`, `download_workflow_run_artifact`)
//! - `github_actions_run_trigger` (`run_workflow`, `rerun_workflow_run`, `rerun_failed_jobs`,
//!   `cancel_workflow_run`, `delete_workflow_run_logs`)
//! - `github_get_job_logs` (single job or all failed jobs in a run, with `tail_lines`)

use serde_json::{Value as JsonValue, json};

use crate::routes::marketplace_support::{
    DriverResult, MarketplaceDriverError, encode_github_path_segment, github_api_request,
    parse_github_response, redact_secrets, require_gh_owner_repo,
};

use super::{
    opt_bool, opt_str, opt_u64, page_params, parse_github_empty_or_json, repo_url, require_str,
    require_u64,
};

pub(super) async fn execute(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    tool_name: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    match tool_name {
        "github_actions_list" => actions_list(http, base, tok, args).await,
        "github_actions_get" => actions_get(http, base, tok, args).await,
        "github_actions_run_trigger" => actions_run_trigger(http, base, tok, args).await,
        "github_get_job_logs" => get_job_logs(http, base, tok, args).await,
        _ => Err(MarketplaceDriverError::NotFound(format!(
            "Unknown actions tool '{tool_name}'"
        ))),
    }
}

async fn actions_list(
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
        "list_workflows" => {
            let url = repo_url(base, &owner, &repo, "/actions/workflows");
            let resp = github_api_request(http.get(&url), tok)
                .query(&[
                    ("per_page", per_page.to_string()),
                    ("page", page.to_string()),
                ])
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let has_more = super::has_next_page(&resp);
            let mut val = parse_github_response(resp, Some(&hint)).await?;
            if let Some(obj) = val.as_object_mut() {
                obj.insert("page".into(), json!(page));
                obj.insert("per_page".into(), json!(per_page));
                obj.insert("has_more".into(), json!(has_more));
            }
            Ok(val)
        }
        "list_workflow_runs" => {
            let suffix = if let Some(resource_id) = opt_str(args, "resource_id") {
                format!(
                    "/actions/workflows/{}/runs",
                    encode_github_path_segment(resource_id)
                )
            } else {
                "/actions/runs".to_string()
            };
            let url = repo_url(base, &owner, &repo, &suffix);
            let mut query = vec![
                ("per_page", per_page.to_string()),
                ("page", page.to_string()),
            ];
            if let Some(branch) = opt_str(args, "branch") {
                query.push(("branch", branch.to_string()));
            }
            if let Some(status) = opt_str(args, "status") {
                query.push(("status", status.to_string()));
            }
            if let Some(event) = opt_str(args, "event") {
                query.push(("event", event.to_string()));
            }
            if let Some(actor) = opt_str(args, "actor") {
                query.push(("actor", actor.to_string()));
            }
            let resp = github_api_request(http.get(&url), tok)
                .query(&query)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let has_more = super::has_next_page(&resp);
            let val = parse_github_response(resp, Some(&hint)).await?;
            let runs: Vec<JsonValue> = val
                .get("workflow_runs")
                .and_then(JsonValue::as_array)
                .map(|arr| {
                    arr.iter()
                        .map(|r| {
                            json!({
                                "id": r.get("id").cloned().unwrap_or(JsonValue::Null),
                                "name": r.get("name").cloned().unwrap_or(JsonValue::Null),
                                "display_title": r.get("display_title").cloned().unwrap_or(JsonValue::Null),
                                "workflow_id": r.get("workflow_id").cloned().unwrap_or(JsonValue::Null),
                                "run_number": r.get("run_number").cloned().unwrap_or(JsonValue::Null),
                                "event": r.get("event").cloned().unwrap_or(JsonValue::Null),
                                "status": r.get("status").cloned().unwrap_or(JsonValue::Null),
                                "conclusion": r.get("conclusion").cloned().unwrap_or(JsonValue::Null),
                                "head_branch": r.get("head_branch").cloned().unwrap_or(JsonValue::Null),
                                "head_sha": r.get("head_sha").cloned().unwrap_or(JsonValue::Null),
                                "actor": r.get("actor").and_then(|a| a.get("login")).cloned().unwrap_or(JsonValue::Null),
                                "created_at": r.get("created_at").cloned().unwrap_or(JsonValue::Null),
                                "updated_at": r.get("updated_at").cloned().unwrap_or(JsonValue::Null),
                                "html_url": r.get("html_url").cloned().unwrap_or(JsonValue::Null),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            Ok(json!({
                "owner": owner,
                "repo": repo,
                "total_count": val.get("total_count").cloned().unwrap_or(json!(runs.len())),
                "page": page,
                "per_page": per_page,
                "has_more": has_more,
                "workflow_runs": runs,
            }))
        }
        "list_workflow_jobs" => {
            let run_id = require_str(args, "resource_id")?;
            let url = repo_url(
                base,
                &owner,
                &repo,
                &format!("/actions/runs/{}/jobs", encode_github_path_segment(run_id)),
            );
            let mut query = vec![
                ("per_page", per_page.to_string()),
                ("page", page.to_string()),
            ];
            if let Some(filter) = opt_str(args, "filter") {
                query.push(("filter", filter.to_string()));
            }
            let resp = github_api_request(http.get(&url), tok)
                .query(&query)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let has_more = super::has_next_page(&resp);
            let mut val = parse_github_response(resp, Some(&hint)).await?;
            if let Some(obj) = val.as_object_mut() {
                obj.insert("page".into(), json!(page));
                obj.insert("per_page".into(), json!(per_page));
                obj.insert("has_more".into(), json!(has_more));
            }
            Ok(val)
        }
        "list_workflow_run_artifacts" => {
            let run_id = require_str(args, "resource_id")?;
            let url = repo_url(
                base,
                &owner,
                &repo,
                &format!(
                    "/actions/runs/{}/artifacts",
                    encode_github_path_segment(run_id)
                ),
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
            let mut val = parse_github_response(resp, Some(&hint)).await?;
            if let Some(obj) = val.as_object_mut() {
                obj.insert("page".into(), json!(page));
                obj.insert("per_page".into(), json!(per_page));
                obj.insert("has_more".into(), json!(has_more));
            }
            Ok(val)
        }
        other => Err(MarketplaceDriverError::Validation(format!(
            "Unsupported github_actions_list method '{other}'"
        ))),
    }
}

async fn actions_get(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let (owner, repo, _full) = require_gh_owner_repo(args)?;
    let method = require_str(args, "method")?;
    let resource_id = require_str(args, "resource_id")?;
    let encoded_id = encode_github_path_segment(resource_id);
    let hint = format!("{owner}/{repo}");

    match method {
        "get_workflow" => {
            let url = repo_url(base, &owner, &repo, &format!("/actions/workflows/{encoded_id}"));
            let resp = github_api_request(http.get(&url), tok)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_github_response(resp, Some(&hint)).await
        }
        "get_workflow_run" => {
            let url = repo_url(base, &owner, &repo, &format!("/actions/runs/{encoded_id}"));
            let resp = github_api_request(http.get(&url), tok)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_github_response(resp, Some(&hint)).await
        }
        "get_workflow_run_usage" => {
            let url = repo_url(
                base,
                &owner,
                &repo,
                &format!("/actions/runs/{encoded_id}/timing"),
            );
            let resp = github_api_request(http.get(&url), tok)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_github_response(resp, Some(&hint)).await
        }
        "get_workflow_job" => {
            let url = repo_url(base, &owner, &repo, &format!("/actions/jobs/{encoded_id}"));
            let resp = github_api_request(http.get(&url), tok)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_github_response(resp, Some(&hint)).await
        }
        "get_workflow_run_logs_url" | "download_workflow_run_artifact" => {
            let suffix = if method == "get_workflow_run_logs_url" {
                format!("/actions/runs/{encoded_id}/logs")
            } else {
                format!("/actions/artifacts/{encoded_id}/zip")
            };
            let url = repo_url(base, &owner, &repo, &suffix);
            // Use a pooled non-redirecting client so GitHub's 302 Location header is returned
            // directly without downloading potentially huge binary archives into memory.
            static NO_REDIRECT_CLIENT: std::sync::OnceLock<Result<reqwest::Client, String>> =
                std::sync::OnceLock::new();
            let no_redirect = NO_REDIRECT_CLIENT
                .get_or_init(|| {
                    reqwest::Client::builder()
                        .redirect(reqwest::redirect::Policy::none())
                        .build()
                        .map_err(|e| redact_secrets(&e.to_string()))
                })
                .as_ref()
                .map_err(|e| MarketplaceDriverError::Http(e.clone()))?;
            let resp = github_api_request(no_redirect.get(&url), tok)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            if resp.status().is_redirection() {
                let location = resp
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                return Ok(json!({
                    "owner": owner,
                    "repo": repo,
                    "method": method,
                    "resource_id": resource_id,
                    "download_url": location,
                }));
            }
            parse_github_response(resp, Some(&hint)).await
        }
        other => Err(MarketplaceDriverError::Validation(format!(
            "Unsupported github_actions_get method '{other}'"
        ))),
    }
}

async fn actions_run_trigger(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let (owner, repo, _full) = require_gh_owner_repo(args)?;
    let method = require_str(args, "method")?;
    let hint = format!("{owner}/{repo}");

    match method {
        "run_workflow" => {
            let workflow_id = require_str(args, "workflow_id")?;
            let git_ref = require_str(args, "ref")?;
            let mut body = json!({ "ref": git_ref });
            if let Some(inputs) = args.get("inputs").filter(|v| v.is_object()) {
                body["inputs"] = inputs.clone();
            }
            let url = repo_url(
                base,
                &owner,
                &repo,
                &format!(
                    "/actions/workflows/{}/dispatches",
                    encode_github_path_segment(workflow_id)
                ),
            );
            let resp = github_api_request(http.post(&url), tok)
                .json(&body)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let mut out = parse_github_empty_or_json(resp, Some(&hint)).await?;
            if let Some(obj) = out.as_object_mut() {
                obj.insert("workflow_id".into(), json!(workflow_id));
                obj.insert("ref".into(), json!(git_ref));
                obj.insert("dispatched".into(), json!(true));
            }
            Ok(out)
        }
        "rerun_workflow_run" => {
            let run_id = require_u64(args, "run_id")?;
            let url = repo_url(
                base,
                &owner,
                &repo,
                &format!("/actions/runs/{run_id}/rerun"),
            );
            let resp = github_api_request(http.post(&url), tok)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_github_empty_or_json(resp, Some(&hint)).await
        }
        "rerun_failed_jobs" => {
            let run_id = require_u64(args, "run_id")?;
            let url = repo_url(
                base,
                &owner,
                &repo,
                &format!("/actions/runs/{run_id}/rerun-failed-jobs"),
            );
            let resp = github_api_request(http.post(&url), tok)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_github_empty_or_json(resp, Some(&hint)).await
        }
        "cancel_workflow_run" => {
            let run_id = require_u64(args, "run_id")?;
            let url = repo_url(
                base,
                &owner,
                &repo,
                &format!("/actions/runs/{run_id}/cancel"),
            );
            let resp = github_api_request(http.post(&url), tok)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_github_empty_or_json(resp, Some(&hint)).await
        }
        "delete_workflow_run_logs" => {
            let run_id = require_u64(args, "run_id")?;
            let url = repo_url(
                base,
                &owner,
                &repo,
                &format!("/actions/runs/{run_id}/logs"),
            );
            let resp = github_api_request(http.delete(&url), tok)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_github_empty_or_json(resp, Some(&hint)).await
        }
        other => Err(MarketplaceDriverError::Validation(format!(
            "Unsupported github_actions_run_trigger method '{other}'"
        ))),
    }
}

fn tail_text_lines(raw: &str, tail_lines: usize) -> (String, usize, bool) {
    let lines: Vec<&str> = raw.lines().collect();
    let total = lines.len();
    if total <= tail_lines {
        return (raw.to_string(), total, false);
    }
    let slice = &lines[total - tail_lines..];
    (slice.join("\n"), total, true)
}

async fn fetch_single_job_log(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    owner: &str,
    repo: &str,
    job_id: u64,
    tail_lines: usize,
) -> DriverResult<JsonValue> {
    let url = repo_url(base, owner, repo, &format!("/actions/jobs/{job_id}/logs"));
    let resp = github_api_request(http.get(&url), tok)
        .send()
        .await
        .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(MarketplaceDriverError::Execution(format!(
            "Failed to fetch job {job_id} logs (HTTP {}): {}",
            status.as_u16(),
            redact_secrets(&body)
        )));
    }
    let raw = resp.text().await.unwrap_or_default();
    let (tailed, total_lines, truncated) = tail_text_lines(&raw, tail_lines);
    Ok(json!({
        "job_id": job_id,
        "total_lines": total_lines,
        "tail_lines": tail_lines,
        "truncated": truncated,
        "logs": tailed,
    }))
}

async fn get_job_logs(
    http: &reqwest::Client,
    base: &str,
    tok: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let (owner, repo, _full) = require_gh_owner_repo(args)?;
    let tail_lines = opt_u64(args, "tail_lines").unwrap_or(200).clamp(1, 2000) as usize;
    let failed_only = opt_bool(args, "failed_only").unwrap_or(false);
    let hint = format!("{owner}/{repo}");

    if failed_only {
        let run_id = require_u64(args, "run_id")?;
        let jobs_url = repo_url(
            base,
            &owner,
            &repo,
            &format!("/actions/runs/{run_id}/jobs"),
        );
        let resp = github_api_request(http.get(&jobs_url), tok)
            .query(&[("per_page", "100")])
            .send()
            .await
            .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
        let val = parse_github_response(resp, Some(&hint)).await?;
        let failed_jobs: Vec<(u64, String)> = val
            .get("jobs")
            .and_then(JsonValue::as_array)
            .map(|arr| {
                arr.iter()
                    .filter(|j| {
                        matches!(
                            j.get("conclusion").and_then(JsonValue::as_str),
                            Some("failure" | "timed_out" | "action_required")
                        )
                    })
                    .filter_map(|j| {
                        let id = j.get("id").and_then(JsonValue::as_u64)?;
                        let name = j
                            .get("name")
                            .and_then(JsonValue::as_str)
                            .unwrap_or("job")
                            .to_string();
                        Some((id, name))
                    })
                    .collect()
            })
            .unwrap_or_default();

        let mut results = Vec::with_capacity(failed_jobs.len());
        for (job_id, job_name) in failed_jobs.into_iter().take(10) {
            let mut log_obj =
                fetch_single_job_log(http, base, tok, &owner, &repo, job_id, tail_lines).await?;
            if let Some(obj) = log_obj.as_object_mut() {
                obj.insert("job_name".into(), json!(job_name));
            }
            results.push(log_obj);
        }
        return Ok(json!({
            "owner": owner,
            "repo": repo,
            "run_id": run_id,
            "failed_only": true,
            "failed_job_count": results.len(),
            "jobs": results,
        }));
    }

    let job_id = require_u64(args, "job_id")?;
    fetch_single_job_log(http, base, tok, &owner, &repo, job_id, tail_lines).await
}
