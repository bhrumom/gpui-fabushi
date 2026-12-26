//! Unit & mock-HTTP tests for the official-parity GitHub connector driver.

use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex};

use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{delete, get, patch, post, put},
};
use serde_json::{Value as JsonValue, json};
use tokio::net::TcpListener;

use super::{execute_github_connector_tool, github_connector_tools, graphql_endpoint};

#[derive(Default)]
struct MockState {
    calls: Mutex<Vec<String>>,
}

async fn spawn_mock_github() -> (String, Arc<MockState>) {
    let state = Arc::new(MockState::default());

    let app = Router::new()
        // Merge PR
        .route(
            "/repos/{owner}/{repo}/pulls/{num}/merge",
            put(|State(st): State<Arc<MockState>>, Path((owner, repo, num)): Path<(String, String, u64)>, Json(body): Json<JsonValue>| async move {
                st.calls.lock().unwrap().push(format!("PUT /repos/{owner}/{repo}/pulls/{num}/merge"));
                Json(json!({
                    "sha": "merged_sha_123",
                    "merged": true,
                    "message": format!("Pull Request successfully merged via {}", body["merge_method"].as_str().unwrap_or("merge"))
                }))
            }),
        )
        // Update PR & Get PR
        .route(
            "/repos/{owner}/{repo}/pulls/{num}",
            get(|State(st): State<Arc<MockState>>, Path((owner, repo, num)): Path<(String, String, u64)>| async move {
                st.calls.lock().unwrap().push(format!("GET /repos/{owner}/{repo}/pulls/{num}"));
                Json(json!({
                    "number": num,
                    "node_id": "PR_kwDO_test_node",
                    "title": "Promote beta to production",
                    "state": "open",
                    "mergeable": true,
                    "mergeable_state": "clean"
                }))
            })
            .patch(|State(st): State<Arc<MockState>>, Path((owner, repo, num)): Path<(String, String, u64)>, Json(body): Json<JsonValue>| async move {
                st.calls.lock().unwrap().push(format!("PATCH /repos/{owner}/{repo}/pulls/{num}"));
                Json(json!({
                    "number": num,
                    "title": body.get("title").cloned().unwrap_or(json!("Updated")),
                    "state": body.get("state").cloned().unwrap_or(json!("open"))
                }))
            }),
        )
        // Update PR branch
        .route(
            "/repos/{owner}/{repo}/pulls/{num}/update-branch",
            put(|State(st): State<Arc<MockState>>, Path((owner, repo, num)): Path<(String, String, u64)>| async move {
                st.calls.lock().unwrap().push(format!("PUT /repos/{owner}/{repo}/pulls/{num}/update-branch"));
                (StatusCode::ACCEPTED, Json(json!({ "message": "Updating pull request branch.", "url": "https://api.github.com/..." })))
            }),
        )
        // PR diff & files & reviews
        .route(
            "/repos/{owner}/{repo}/pulls/{num}/files",
            get(|State(st): State<Arc<MockState>>, Path((owner, repo, num)): Path<(String, String, u64)>| async move {
                st.calls.lock().unwrap().push(format!("GET /repos/{owner}/{repo}/pulls/{num}/files"));
                Json(json!([{ "filename": "src/main.rs", "status": "modified", "additions": 10, "deletions": 2 }]))
            }),
        )
        .route(
            "/repos/{owner}/{repo}/pulls/{num}/reviews",
            post(|State(st): State<Arc<MockState>>, Path((owner, repo, num)): Path<(String, String, u64)>, Json(body): Json<JsonValue>| async move {
                st.calls.lock().unwrap().push(format!("POST /repos/{owner}/{repo}/pulls/{num}/reviews"));
                Json(json!({ "id": 77, "state": body.get("event").cloned().unwrap_or(json!("PENDING")), "body": body.get("body").cloned().unwrap_or(json!("")) }))
            }),
        )
        // Git Data API for push_files (5-step atomic commit)
        .route(
            "/repos/{owner}/{repo}/git/ref/heads/{branch}",
            get(|State(st): State<Arc<MockState>>, Path((owner, repo, branch)): Path<(String, String, String)>| async move {
                st.calls.lock().unwrap().push(format!("GET /repos/{owner}/{repo}/git/ref/heads/{branch}"));
                Json(json!({ "ref": format!("refs/heads/{branch}"), "object": { "sha": "base_commit_sha" } }))
            }),
        )
        .route(
            "/repos/{owner}/{repo}/git/commits/{sha}",
            get(|State(st): State<Arc<MockState>>, Path((owner, repo, sha)): Path<(String, String, String)>| async move {
                st.calls.lock().unwrap().push(format!("GET /repos/{owner}/{repo}/git/commits/{sha}"));
                Json(json!({ "sha": sha, "tree": { "sha": "base_tree_sha" } }))
            }),
        )
        .route(
            "/repos/{owner}/{repo}/git/trees",
            post(|State(st): State<Arc<MockState>>, Path((owner, repo)): Path<(String, String)>, Json(body): Json<JsonValue>| async move {
                st.calls.lock().unwrap().push(format!("POST /repos/{owner}/{repo}/git/trees"));
                assert_eq!(body["base_tree"], "base_tree_sha");
                Json(json!({ "sha": "new_tree_sha" }))
            }),
        )
        .route(
            "/repos/{owner}/{repo}/git/commits",
            post(|State(st): State<Arc<MockState>>, Path((owner, repo)): Path<(String, String)>, Json(body): Json<JsonValue>| async move {
                st.calls.lock().unwrap().push(format!("POST /repos/{owner}/{repo}/git/commits"));
                assert_eq!(body["tree"], "new_tree_sha");
                Json(json!({ "sha": "new_commit_sha", "html_url": "https://github.com/o/r/commit/new_commit_sha" }))
            }),
        )
        .route(
            "/repos/{owner}/{repo}/git/refs/heads/{branch}",
            patch(|State(st): State<Arc<MockState>>, Path((owner, repo, branch)): Path<(String, String, String)>, Json(body): Json<JsonValue>| async move {
                st.calls.lock().unwrap().push(format!("PATCH /repos/{owner}/{repo}/git/refs/heads/{branch}"));
                assert_eq!(body["sha"], "new_commit_sha");
                Json(json!({ "ref": format!("refs/heads/{branch}"), "object": { "sha": "new_commit_sha" } }))
            }),
        )
        // Delete file
        .route(
            "/repos/{owner}/{repo}/contents/{path}",
            delete(|State(st): State<Arc<MockState>>, Path((owner, repo, path)): Path<(String, String, String)>| async move {
                st.calls.lock().unwrap().push(format!("DELETE /repos/{owner}/{repo}/contents/{path}"));
                Json(json!({ "commit": { "sha": "del_sha_99" } }))
            }),
        )
        // GraphQL endpoint
        .route(
            "/graphql",
            post(|State(st): State<Arc<MockState>>, Json(body): Json<JsonValue>| async move {
                st.calls.lock().unwrap().push("POST /graphql".into());
                let q = body["query"].as_str().unwrap_or("");
                if q.contains("enablePullRequestAutoMerge") {
                    Json(json!({
                        "data": {
                            "enablePullRequestAutoMerge": {
                                "pullRequest": {
                                    "number": 10,
                                    "autoMergeRequest": { "mergeMethod": "SQUASH", "enabledAt": "2026-12-25T00:00:00Z" }
                                }
                            }
                        }
                    }))
                } else {
                    Json(json!({ "data": { "ok": true } }))
                }
            }),
        )
        // Issues & Labels
        .route(
            "/repos/{owner}/{repo}/issues/{num}",
            patch(|State(st): State<Arc<MockState>>, Path((owner, repo, num)): Path<(String, String, u64)>, Json(body): Json<JsonValue>| async move {
                st.calls.lock().unwrap().push(format!("PATCH /repos/{owner}/{repo}/issues/{num}"));
                Json(json!({ "number": num, "state": body["state"] }))
            }),
        )
        .route(
            "/repos/{owner}/{repo}/labels",
            post(|State(st): State<Arc<MockState>>, Path((owner, repo)): Path<(String, String)>, Json(body): Json<JsonValue>| async move {
                st.calls.lock().unwrap().push(format!("POST /repos/{owner}/{repo}/labels"));
                Json(json!({ "name": body["name"], "color": body["color"] }))
            }),
        )
        // Actions dispatch & job logs
        .route(
            "/repos/{owner}/{repo}/actions/workflows/{wf}/dispatches",
            post(|State(st): State<Arc<MockState>>, Path((owner, repo, wf)): Path<(String, String, String)>| async move {
                st.calls.lock().unwrap().push(format!("POST /repos/{owner}/{repo}/actions/workflows/{wf}/dispatches"));
                StatusCode::NO_CONTENT
            }),
        )
        .route(
            "/repos/{owner}/{repo}/actions/jobs/{job_id}/logs",
            get(|State(st): State<Arc<MockState>>, Path((owner, repo, job_id)): Path<(String, String, u64)>| async move {
                st.calls.lock().unwrap().push(format!("GET /repos/{owner}/{repo}/actions/jobs/{job_id}/logs"));
                (StatusCode::OK, "line1\nline2\nline3\nline4\nline5")
            }),
        )
        // Gists, Notifications, Stargazers, Teams, Security
        .route(
            "/gists",
            post(|State(st): State<Arc<MockState>>, Json(body): Json<JsonValue>| async move {
                st.calls.lock().unwrap().push("POST /gists".into());
                Json(json!({ "id": "gist_1", "public": body["public"] }))
            }),
        )
        .route(
            "/notifications/threads/{tid}",
            patch(|State(st): State<Arc<MockState>>, Path(tid): Path<String>| async move {
                st.calls.lock().unwrap().push(format!("PATCH /notifications/threads/{tid}"));
                StatusCode::RESET_CONTENT.into_response()
            }),
        )
        .route(
            "/user/starred/{owner}/{repo}",
            put(|State(st): State<Arc<MockState>>, Path((owner, repo)): Path<(String, String)>, _headers: HeaderMap| async move {
                st.calls.lock().unwrap().push(format!("PUT /user/starred/{owner}/{repo}"));
                StatusCode::NO_CONTENT
            }),
        )
        .route(
            "/orgs/{org}/teams",
            get(|State(st): State<Arc<MockState>>, Path(org): Path<String>| async move {
                st.calls.lock().unwrap().push(format!("GET /orgs/{org}/teams"));
                Json(json!([{ "slug": "core", "name": "Core Team" }]))
            }),
        )
        .route(
            "/repos/{owner}/{repo}/dependabot/alerts",
            get(|State(st): State<Arc<MockState>>, Path((owner, repo)): Path<(String, String)>| async move {
                st.calls.lock().unwrap().push(format!("GET /repos/{owner}/{repo}/dependabot/alerts"));
                Json(json!([{ "number": 1, "state": "open" }]))
            }),
        )
        .with_state(state.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}"), state)
}

fn meta_with_base(base: &str) -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    m.insert("api_base_url".into(), base.into());
    m
}

#[test]
fn catalog_preserves_all_16_legacy_tools_and_enforces_mcp_constraints() {
    let tools = github_connector_tools();
    assert_eq!(tools.len(), 47, "expected 47 official-parity GitHub tools");

    let mut seen = HashSet::new();
    for t in &tools {
        assert!(
            t.name.starts_with("github_"),
            "tool {} must start with github_",
            t.name
        );
        assert!(
            t.name.len() <= 64,
            "tool {} exceeds 64-char MCP limit",
            t.name
        );
        assert!(seen.insert(t.name.as_str()), "duplicate tool {}", t.name);
        assert!(
            !t.description.trim().is_empty(),
            "tool {} missing description",
            t.name
        );
        assert_eq!(
            t.input_schema.get("type").and_then(JsonValue::as_str),
            Some("object"),
            "tool {} schema must be object",
            t.name
        );
    }

    let legacy_16 = [
        "github_get_user",
        "github_list_repos",
        "github_get_repo",
        "github_list_issues",
        "github_create_issue",
        "github_add_comment",
        "github_list_pull_requests",
        "github_get_pull_request",
        "github_create_pull_request",
        "github_get_file_contents",
        "github_create_or_update_file",
        "github_list_branches",
        "github_create_branch",
        "github_list_commits",
        "github_get_commit",
        "github_search_code",
    ];
    for name in legacy_16 {
        assert!(
            seen.contains(name),
            "backward compatibility broken: missing legacy tool {name}"
        );
    }
}

#[test]
fn graphql_endpoint_derives_correctly_for_dotcom_and_ghes() {
    assert_eq!(
        graphql_endpoint("https://api.github.com"),
        "https://api.github.com/graphql"
    );
    assert_eq!(
        graphql_endpoint("https://ghe.example.com/api/v3"),
        "https://ghe.example.com/api/graphql"
    );
}

#[tokio::test]
async fn mock_http_covers_pr_merge_automerge_push_files_actions_and_collab() {
    let (base, state) = spawn_mock_github().await;
    let http = reqwest::Client::new();
    let meta = meta_with_base(&base);

    // 1. Merge Pull Request
    let merged = execute_github_connector_tool(
        &http,
        "ghp_test_token",
        &meta,
        "github_merge_pull_request",
        &json!({
            "owner": "fabushiios",
            "repo": "sarva-dharani-kosa",
            "pull_number": 10,
            "merge_method": "squash",
            "commit_title": "Release beta to production"
        }),
    )
    .await
    .expect("merge PR should succeed");
    assert_eq!(merged["merged"], true);
    assert_eq!(merged["sha"], "merged_sha_123");

    // 2. Enable Auto-Merge via GraphQL (resolves node_id from PR then calls /graphql)
    let auto_merge = execute_github_connector_tool(
        &http,
        "ghp_test_token",
        &meta,
        "github_enable_pull_request_auto_merge",
        &json!({
            "owner": "fabushiios",
            "repo": "sarva-dharani-kosa",
            "pull_number": 10,
            "merge_method": "SQUASH"
        }),
    )
    .await
    .expect("enable auto-merge should succeed");
    assert_eq!(
        auto_merge["data"]["enablePullRequestAutoMerge"]["pullRequest"]["autoMergeRequest"]["mergeMethod"],
        "SQUASH"
    );

    // 3. Multi-file atomic push_files (5-step Git Data API)
    let pushed = execute_github_connector_tool(
        &http,
        "ghp_test_token",
        &meta,
        "github_push_files",
        &json!({
            "owner": "bhrumom",
            "repo": "gpui-fabushi",
            "branch": "feat-parity",
            "message": "Atomic commit",
            "files": [
                { "path": "a.rs", "content": "fn a() {}" },
                { "path": "b.rs", "content": "fn b() {}" }
            ]
        }),
    )
    .await
    .expect("push_files should succeed");
    assert_eq!(pushed["commit_sha"], "new_commit_sha");
    assert_eq!(pushed["files_count"], 2);

    // 4. PR read (files) & PR review (create) & update branch
    let files = execute_github_connector_tool(
        &http,
        "ghp_test_token",
        &meta,
        "github_pull_request_read",
        &json!({ "owner": "o", "repo": "r", "pull_number": 5, "method": "get_files" }),
    )
    .await
    .expect("pr read files");
    assert_eq!(files["returned"], 1);

    let rev = execute_github_connector_tool(
        &http,
        "ghp_test_token",
        &meta,
        "github_pull_request_review",
        &json!({ "owner": "o", "repo": "r", "pull_number": 5, "method": "create", "event": "APPROVE", "body": "LGTM" }),
    )
    .await
    .expect("pr review create");
    assert_eq!(rev["state"], "APPROVE");

    let upd_branch = execute_github_connector_tool(
        &http,
        "ghp_test_token",
        &meta,
        "github_update_pull_request_branch",
        &json!({ "owner": "o", "repo": "r", "pull_number": 5 }),
    )
    .await
    .expect("pr update branch");
    assert!(upd_branch["message"].as_str().unwrap().contains("Updating"));

    // 5. Issue write + Label create + Delete file
    let issue_upd = execute_github_connector_tool(
        &http,
        "ghp_test_token",
        &meta,
        "github_issue_write",
        &json!({ "owner": "o", "repo": "r", "method": "update", "issue_number": 3, "state": "closed" }),
    )
    .await
    .expect("issue update");
    assert_eq!(issue_upd["state"], "closed");

    let lbl = execute_github_connector_tool(
        &http,
        "ghp_test_token",
        &meta,
        "github_labels",
        &json!({ "owner": "o", "repo": "r", "method": "create", "name": "mcp", "color": "#0e8a16" }),
    )
    .await
    .expect("label create");
    assert_eq!(lbl["color"], "0e8a16");

    let del = execute_github_connector_tool(
        &http,
        "ghp_test_token",
        &meta,
        "github_delete_file",
        &json!({ "owner": "o", "repo": "r", "path": "old.txt", "message": "rm old", "branch": "main", "sha": "abc" }),
    )
    .await
    .expect("delete file");
    assert_eq!(del["commit_sha"], "del_sha_99");

    // 6. GitHub Actions workflow dispatch & tailed job logs
    let dispatched = execute_github_connector_tool(
        &http,
        "ghp_test_token",
        &meta,
        "github_actions_run_trigger",
        &json!({ "owner": "o", "repo": "r", "method": "run_workflow", "workflow_id": "ci.yml", "ref": "main" }),
    )
    .await
    .expect("workflow dispatch");
    assert_eq!(dispatched["dispatched"], true);

    let logs = execute_github_connector_tool(
        &http,
        "ghp_test_token",
        &meta,
        "github_get_job_logs",
        &json!({ "owner": "o", "repo": "r", "job_id": 42, "tail_lines": 2 }),
    )
    .await
    .expect("job logs");
    assert_eq!(logs["truncated"], true);
    assert_eq!(logs["logs"], "line4\nline5");

    // 7. Gists, Stargazers, Teams, Security Alerts
    let gist = execute_github_connector_tool(
        &http,
        "ghp_test_token",
        &meta,
        "github_gists",
        &json!({ "method": "create", "filename": "note.md", "content": "hi", "public": false }),
    )
    .await
    .expect("gist create");
    assert_eq!(gist["id"], "gist_1");

    let star = execute_github_connector_tool(
        &http,
        "ghp_test_token",
        &meta,
        "github_stargazers",
        &json!({ "method": "star", "owner": "o", "repo": "r" }),
    )
    .await
    .expect("star repo");
    assert_eq!(star["starred"], true);

    let teams = execute_github_connector_tool(
        &http,
        "ghp_test_token",
        &meta,
        "github_teams",
        &json!({ "method": "list_org_teams", "org": "fabushiios" }),
    )
    .await
    .expect("list org teams");
    assert_eq!(teams["count"], 1);

    let alerts = execute_github_connector_tool(
        &http,
        "ghp_test_token",
        &meta,
        "github_security_alerts",
        &json!({ "owner": "o", "repo": "r", "domain": "dependabot", "method": "list" }),
    )
    .await
    .expect("dependabot alerts");
    assert_eq!(alerts["count"], 1);

    let calls = state.calls.lock().unwrap();
    assert!(calls.iter().any(|c| c == "PUT /repos/fabushiios/sarva-dharani-kosa/pulls/10/merge"));
    assert!(calls.iter().any(|c| c == "POST /graphql"));
    assert!(calls.iter().any(|c| c == "PATCH /repos/bhrumom/gpui-fabushi/git/refs/heads/feat-parity"));
}
