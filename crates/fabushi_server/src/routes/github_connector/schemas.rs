//! Canonical MCP tool schema catalog for Fabushi's native `connector:github`.

use fabushi_harness::marketplace::McpDiscoveredTool;
use serde_json::json;

use crate::routes::marketplace_support::tool_def;

/// Returns the complete official-parity GitHub MCP tool catalog (47 tools).
/// All 16 original `github_*` tool names and required parameters are preserved verbatim.
pub fn github_connector_tools() -> Vec<McpDiscoveredTool> {
    let s = || json!({ "type": "string" });
    let i = || json!({ "type": "integer" });
    let b = || json!({ "type": "boolean" });
    let sa = || json!({ "type": "array", "items": { "type": "string" } });

    vec![
        // ====================================================================
        // 1. Context, User, Repositories & Git (Original + Official Parity)
        // ====================================================================
        tool_def(
            "github_get_user",
            "Fetch the authenticated GitHub user profile (login, name, avatar, html_url).",
            &[],
            json!({}),
        ),
        tool_def(
            "github_list_repos",
            "List GitHub repositories accessible to the connected account (merges GitHub App authorized installation repositories and /user/repos) with compact projected fields and pagination.",
            &[],
            json!({
                "per_page": { "type": "integer", "description": "Maximum repositories per page (1-100, default 100)" },
                "page": { "type": "integer", "description": "1-based page index (default 1)" },
                "query": { "type": "string", "description": "Optional case-insensitive substring filter on owner/repo or description" },
                "compact": { "type": "boolean", "description": "When true, return only {full_name, private} per repo for ultra-compact counting/listing" }
            }),
        ),
        tool_def(
            "github_get_repo",
            "Get repository metadata (default_branch, description, private, permissions, merge settings, html_url, clone_url).",
            &["owner", "repo"],
            json!({ "owner": s(), "repo": s() }),
        ),
        tool_def(
            "github_create_repository",
            "Create a new GitHub repository in the authenticated user's account or an organization.",
            &["name"],
            json!({
                "name": { "type": "string", "description": "Repository name" },
                "organization": { "type": "string", "description": "Optional organization login (omit to create in personal account)" },
                "description": s(),
                "private": { "type": "boolean", "description": "Whether the repository is private (default true)" },
                "auto_init": { "type": "boolean", "description": "Initialize repository with a README (default false)" }
            }),
        ),
        tool_def(
            "github_fork_repository",
            "Fork a GitHub repository into your account or an organization.",
            &["owner", "repo"],
            json!({
                "owner": s(),
                "repo": s(),
                "organization": { "type": "string", "description": "Optional target organization login" },
                "name": { "type": "string", "description": "Optional new name for the forked repository" },
                "default_branch_only": b()
            }),
        ),
        tool_def(
            "github_delete_repository",
            "Permanently delete a GitHub repository (requires explicit confirm: true and delete_repo scope).",
            &["owner", "repo", "confirm"],
            json!({
                "owner": s(),
                "repo": s(),
                "confirm": { "type": "boolean", "description": "Must be true to confirm permanent repository deletion" }
            }),
        ),
        tool_def(
            "github_get_file_contents",
            "Read a file (UTF-8 decoded content + blob sha) or list a directory inside owner/repo at path (empty string lists repo root).",
            &["owner", "repo"],
            json!({
                "owner": s(),
                "repo": s(),
                "path": { "type": "string", "description": "File or directory path inside the repository (omit or '' for root)" },
                "ref": { "type": "string", "description": "Optional branch, tag, or commit SHA" },
                "sha": { "type": "string", "description": "Optional explicit commit SHA (takes precedence over ref)" }
            }),
        ),
        tool_def(
            "github_create_or_update_file",
            "Create a new file or update an existing file in owner/repo with a commit message (automatically resolves existing file sha if omitted).",
            &["owner", "repo", "path", "content", "message"],
            json!({
                "owner": s(),
                "repo": s(),
                "path": s(),
                "content": { "type": "string", "description": "Plain UTF-8 file content" },
                "message": { "type": "string", "description": "Git commit message" },
                "branch": { "type": "string", "description": "Target branch (defaults to repository default branch)" },
                "sha": { "type": "string", "description": "Optional blob SHA of the file being replaced" }
            }),
        ),
        tool_def(
            "github_delete_file",
            "Delete a file from a branch in owner/repo (automatically resolves existing file sha if omitted).",
            &["owner", "repo", "path", "message", "branch"],
            json!({
                "owner": s(),
                "repo": s(),
                "path": { "type": "string", "description": "Path to the file to delete" },
                "message": { "type": "string", "description": "Git commit message" },
                "branch": { "type": "string", "description": "Branch name to delete the file from" },
                "sha": { "type": "string", "description": "Optional blob SHA of the file being deleted" }
            }),
        ),
        tool_def(
            "github_push_files",
            "Atomically push multiple files to a branch in owner/repo in a single Git commit using the Git Data API.",
            &["owner", "repo", "branch", "files", "message"],
            json!({
                "owner": s(),
                "repo": s(),
                "branch": { "type": "string", "description": "Target branch name (must already exist)" },
                "message": { "type": "string", "description": "Commit message" },
                "files": {
                    "type": "array",
                    "description": "Array of {path, content} file objects to commit atomically (set delete: true to remove a path)",
                    "items": {
                        "type": "object",
                        "properties": {
                            "path": s(),
                            "content": s(),
                            "delete": b()
                        },
                        "required": ["path"]
                    }
                }
            }),
        ),
        tool_def(
            "github_list_branches",
            "List branches in owner/repo.",
            &["owner", "repo"],
            json!({ "owner": s(), "repo": s(), "per_page": i(), "page": i() }),
        ),
        tool_def(
            "github_create_branch",
            "Create a new git branch in owner/repo from a base branch (default branch if omitted) or commit SHA.",
            &["owner", "repo", "branch"],
            json!({
                "owner": s(),
                "repo": s(),
                "branch": { "type": "string", "description": "New branch name (without refs/heads/)" },
                "from_branch": { "type": "string", "description": "Optional base branch name (defaults to repository default branch)" },
                "sha": { "type": "string", "description": "Optional explicit base commit SHA" }
            }),
        ),
        tool_def(
            "github_delete_branch",
            "Delete a git branch in owner/repo.",
            &["owner", "repo", "branch"],
            json!({
                "owner": s(),
                "repo": s(),
                "branch": { "type": "string", "description": "Branch name to delete (without refs/heads/)" }
            }),
        ),
        tool_def(
            "github_list_commits",
            "List recent commits on a branch or path in owner/repo.",
            &["owner", "repo"],
            json!({
                "owner": s(),
                "repo": s(),
                "sha": { "type": "string", "description": "Optional branch name, tag, or commit SHA" },
                "path": { "type": "string", "description": "Optional file path filter" },
                "author": { "type": "string", "description": "Optional GitHub login or email address filter" },
                "since": { "type": "string", "description": "Optional ISO 8601 start timestamp" },
                "until": { "type": "string", "description": "Optional ISO 8601 end timestamp" },
                "per_page": i(),
                "page": i()
            }),
        ),
        tool_def(
            "github_get_commit",
            "Inspect a commit's metadata, stats, and changed file patches in owner/repo.",
            &["owner", "repo", "ref"],
            json!({
                "owner": s(),
                "repo": s(),
                "ref": { "type": "string", "description": "Commit SHA, branch, or tag" },
                "detail": { "type": "string", "description": "File detail level: 'full_patch' (default), 'stats', or 'none'" },
                "per_page": i(),
                "page": i()
            }),
        ),
        tool_def(
            "github_compare_commits",
            "Compare two commits, branches, or tags (base...head) in owner/repo, returning status, ahead/behind counts, commits, and changed files.",
            &["owner", "repo", "base", "head"],
            json!({
                "owner": s(),
                "repo": s(),
                "base": { "type": "string", "description": "Base branch, tag, or commit SHA" },
                "head": { "type": "string", "description": "Head branch, tag, or commit SHA" },
                "per_page": i(),
                "page": i()
            }),
        ),
        tool_def(
            "github_get_repository_tree",
            "Get the Git tree (file/directory listing) of owner/repo at a branch, tag, or tree SHA, with optional recursive traversal and path prefix filter.",
            &["owner", "repo"],
            json!({
                "owner": s(),
                "repo": s(),
                "tree_sha": { "type": "string", "description": "Branch, tag, or tree SHA (defaults to default branch)" },
                "recursive": { "type": "boolean", "description": "Return all nested files recursively (default false)" },
                "path_filter": { "type": "string", "description": "Optional path prefix filter (e.g. 'src/')" }
            }),
        ),
        tool_def(
            "github_releases_and_tags",
            "List or inspect repository releases and tags, or create a new release.",
            &["owner", "repo", "method"],
            json!({
                "owner": s(),
                "repo": s(),
                "method": {
                    "type": "string",
                    "enum": ["list_releases", "get_latest_release", "get_release_by_tag", "create_release", "list_tags", "get_tag"],
                    "description": "Operation to perform"
                },
                "tag": { "type": "string", "description": "Tag name (required for get_release_by_tag, create_release, get_tag)" },
                "target_commitish": { "type": "string", "description": "Branch or commit SHA for create_release" },
                "name": { "type": "string", "description": "Release title for create_release" },
                "body": { "type": "string", "description": "Release notes markdown for create_release" },
                "draft": b(),
                "prerelease": b(),
                "generate_release_notes": b(),
                "per_page": i(),
                "page": i()
            }),
        ),
        tool_def(
            "github_list_repository_collaborators",
            "List collaborators on owner/repo with their permissions.",
            &["owner", "repo"],
            json!({
                "owner": s(),
                "repo": s(),
                "affiliation": { "type": "string", "description": "Filter: 'all' (default), 'direct', or 'outside'" },
                "per_page": i(),
                "page": i()
            }),
        ),
        tool_def(
            "github_search_code",
            "Search source code across GitHub repositories (e.g. 'repo:owner/name query') with compact projected matches.",
            &["q"],
            json!({
                "q": s(),
                "sort": s(),
                "order": s(),
                "per_page": { "type": "integer", "description": "Maximum hits per page (1-50, default 20)" },
                "page": { "type": "integer", "description": "1-based page index (default 1)" }
            }),
        ),
        tool_def(
            "github_search",
            "Search GitHub repositories, commits, users, or organizations.",
            &["target", "query"],
            json!({
                "target": {
                    "type": "string",
                    "enum": ["repositories", "commits", "users", "orgs"],
                    "description": "Entity type to search"
                },
                "query": { "type": "string", "description": "GitHub search query syntax" },
                "sort": s(),
                "order": { "type": "string", "description": "'desc' or 'asc'" },
                "per_page": i(),
                "page": i()
            }),
        ),

        // ====================================================================
        // 2. Pull Requests (Original + Full Official Parity)
        // ====================================================================
        tool_def(
            "github_list_pull_requests",
            "List pull requests in owner/repo with optional state, base, head, and sort filters.",
            &["owner", "repo"],
            json!({
                "owner": s(),
                "repo": s(),
                "state": { "type": "string", "description": "open, closed, or all (default open)" },
                "base": { "type": "string", "description": "Filter by target base branch" },
                "head": { "type": "string", "description": "Filter by head user:branch" },
                "sort": { "type": "string", "description": "created, updated, popularity, or long-running" },
                "direction": { "type": "string", "description": "asc or desc" },
                "per_page": i(),
                "page": i()
            }),
        ),
        tool_def(
            "github_get_pull_request",
            "Get pull request details, mergeability status, head/base SHAs, and changed files in owner/repo.",
            &["owner", "repo", "pull_number"],
            json!({ "owner": s(), "repo": s(), "pull_number": i() }),
        ),
        tool_def(
            "github_create_pull_request",
            "Create a new pull request in owner/repo (optionally requesting reviewers).",
            &["owner", "repo", "title", "head", "base"],
            json!({
                "owner": s(),
                "repo": s(),
                "title": s(),
                "head": { "type": "string", "description": "Source branch name" },
                "base": { "type": "string", "description": "Target branch name (e.g. main)" },
                "body": s(),
                "draft": b(),
                "maintainer_can_modify": b(),
                "reviewers": { "type": "array", "items": { "type": "string" }, "description": "Optional GitHub usernames or org/team-slug reviewers" }
            }),
        ),
        tool_def(
            "github_merge_pull_request",
            "Merge an open pull request in owner/repo using merge, squash, or rebase.",
            &["owner", "repo", "pull_number"],
            json!({
                "owner": s(),
                "repo": s(),
                "pull_number": i(),
                "merge_method": { "type": "string", "enum": ["merge", "squash", "rebase"], "description": "Merge strategy (default: merge)" },
                "commit_title": { "type": "string", "description": "Optional custom merge commit title" },
                "commit_message": { "type": "string", "description": "Optional extra merge commit message" },
                "sha": { "type": "string", "description": "Optional expected head commit SHA to guard against race conditions" }
            }),
        ),
        tool_def(
            "github_update_pull_request",
            "Update an existing pull request's title, body, state (open/closed), base branch, draft status, or reviewers.",
            &["owner", "repo", "pull_number"],
            json!({
                "owner": s(),
                "repo": s(),
                "pull_number": i(),
                "title": s(),
                "body": s(),
                "state": { "type": "string", "enum": ["open", "closed"] },
                "base": { "type": "string", "description": "New base branch name" },
                "maintainer_can_modify": b(),
                "draft": { "type": "boolean", "description": "Set true to convert to draft or false to mark ready for review" },
                "reviewers": { "type": "array", "items": { "type": "string" }, "description": "Optional usernames or org/team-slug to request reviews from" }
            }),
        ),
        tool_def(
            "github_update_pull_request_branch",
            "Update a pull request branch with the latest changes from its base branch.",
            &["owner", "repo", "pull_number"],
            json!({
                "owner": s(),
                "repo": s(),
                "pull_number": i(),
                "expected_head_sha": { "type": "string", "description": "Optional expected HEAD SHA of the pull request" }
            }),
        ),
        tool_def(
            "github_pull_request_read",
            "Read detailed pull request data: full details, unified diff, changed files with patches, commits, combined status, CI check runs, reviews, review comments, or conversation comments.",
            &["owner", "repo", "pull_number", "method"],
            json!({
                "owner": s(),
                "repo": s(),
                "pull_number": i(),
                "method": {
                    "type": "string",
                    "enum": ["get", "get_diff", "get_files", "get_commits", "get_status", "get_check_runs", "get_reviews", "get_review_comments", "get_comments"],
                    "description": "Pull request data to retrieve"
                },
                "per_page": i(),
                "page": i()
            }),
        ),
        tool_def(
            "github_pull_request_review",
            "Write operations on pull request reviews and review threads: create/submit/delete reviews, add inline review comments, reply to review comments, or resolve/unresolve review threads.",
            &["owner", "repo", "pull_number", "method"],
            json!({
                "owner": s(),
                "repo": s(),
                "pull_number": i(),
                "method": {
                    "type": "string",
                    "enum": ["create", "submit", "delete", "add_comment", "reply_comment", "resolve_thread", "unresolve_thread"],
                    "description": "Review write operation"
                },
                "event": { "type": "string", "enum": ["APPROVE", "REQUEST_CHANGES", "COMMENT"], "description": "Review verdict for create/submit (omit on create to open a pending review)" },
                "body": { "type": "string", "description": "Review or comment body text" },
                "commit_id": { "type": "string", "description": "Optional commit SHA to review" },
                "review_id": { "type": "integer", "description": "Pending review ID (required for submit/delete)" },
                "path": { "type": "string", "description": "File path for add_comment" },
                "line": { "type": "integer", "description": "Diff line number for add_comment" },
                "side": { "type": "string", "enum": ["LEFT", "RIGHT"], "description": "Diff side for add_comment (default RIGHT)" },
                "start_line": { "type": "integer", "description": "Start line for multi-line add_comment" },
                "start_side": { "type": "string", "enum": ["LEFT", "RIGHT"] },
                "comment_id": { "type": "integer", "description": "Numeric review comment ID for reply_comment" },
                "thread_id": { "type": "string", "description": "GraphQL PRRT_... review thread node ID for resolve_thread / unresolve_thread" }
            }),
        ),
        tool_def(
            "github_enable_pull_request_auto_merge",
            "Enable or disable GitHub auto-merge on a pull request (requires repository auto-merge enabled).",
            &["owner", "repo", "pull_number"],
            json!({
                "owner": s(),
                "repo": s(),
                "pull_number": i(),
                "enabled": { "type": "boolean", "description": "true to enable auto-merge (default), false to disable" },
                "merge_method": { "type": "string", "enum": ["MERGE", "SQUASH", "REBASE"], "description": "Merge strategy when enabling auto-merge (default MERGE)" },
                "commit_headline": s(),
                "commit_body": s()
            }),
        ),
        tool_def(
            "github_search_pull_requests",
            "Search pull requests across GitHub or within a specific owner/repo using GitHub search syntax.",
            &["query"],
            json!({
                "query": { "type": "string", "description": "Search query (is:pr is added automatically)" },
                "owner": s(),
                "repo": s(),
                "sort": s(),
                "order": { "type": "string", "description": "'desc' or 'asc'" },
                "per_page": i(),
                "page": i()
            }),
        ),

        // ====================================================================
        // 3. Issues & Labels (Original + Full Official Parity)
        // ====================================================================
        tool_def(
            "github_list_issues",
            "List issues or pull requests for owner/repo with compact projected fields and pagination.",
            &["owner", "repo"],
            json!({
                "owner": s(),
                "repo": s(),
                "state": { "type": "string", "description": "open, closed, or all (default open)" },
                "labels": { "type": "string", "description": "Optional comma-separated label names filter" },
                "since": { "type": "string", "description": "Optional ISO 8601 timestamp filter" },
                "sort": { "type": "string", "description": "created, updated, or comments" },
                "direction": { "type": "string", "description": "asc or desc" },
                "per_page": { "type": "integer", "description": "Maximum issues per page (1-100, default 30)" },
                "page": { "type": "integer", "description": "1-based page index (default 1)" }
            }),
        ),
        tool_def(
            "github_create_issue",
            "Create a new GitHub issue in owner/repo.",
            &["owner", "repo", "title"],
            json!({
                "owner": s(),
                "repo": s(),
                "title": s(),
                "body": s(),
                "labels": sa(),
                "assignees": sa(),
                "milestone": i()
            }),
        ),
        tool_def(
            "github_add_comment",
            "Add a comment (or emoji reaction) to an issue or pull request in owner/repo.",
            &["owner", "repo", "issue_number", "body"],
            json!({
                "owner": s(),
                "repo": s(),
                "issue_number": i(),
                "body": s(),
                "reaction": { "type": "string", "description": "Optional emoji reaction (+1, -1, laugh, confused, heart, hooray, rocket, eyes)" },
                "comment_id": { "type": "integer", "description": "Optional comment ID when adding a reaction to a specific comment" }
            }),
        ),
        tool_def(
            "github_issue_read",
            "Read a single issue's details, comments, labels, sub-issues, or parent issue.",
            &["owner", "repo", "issue_number", "method"],
            json!({
                "owner": s(),
                "repo": s(),
                "issue_number": i(),
                "method": {
                    "type": "string",
                    "enum": ["get", "get_comments", "get_labels", "get_sub_issues", "get_parent"],
                    "description": "Issue read operation"
                },
                "per_page": i(),
                "page": i()
            }),
        ),
        tool_def(
            "github_issue_write",
            "Create or update an issue (title, body, state, state_reason, labels, assignees, milestone) or update an existing issue comment.",
            &["owner", "repo", "method"],
            json!({
                "owner": s(),
                "repo": s(),
                "method": {
                    "type": "string",
                    "enum": ["create", "update", "update_comment"],
                    "description": "Write operation to perform"
                },
                "issue_number": { "type": "integer", "description": "Required for method='update'" },
                "comment_id": { "type": "integer", "description": "Required for method='update_comment'" },
                "title": s(),
                "body": s(),
                "state": { "type": "string", "enum": ["open", "closed"] },
                "state_reason": { "type": "string", "enum": ["completed", "not_planned", "reopened", "duplicate"] },
                "labels": sa(),
                "assignees": sa(),
                "milestone": i()
            }),
        ),
        tool_def(
            "github_labels",
            "Manage repository labels and issue/PR label assignments.",
            &["owner", "repo", "method"],
            json!({
                "owner": s(),
                "repo": s(),
                "method": {
                    "type": "string",
                    "enum": ["list", "get", "create", "update", "delete", "add_to_issue", "remove_from_issue"],
                    "description": "Label operation"
                },
                "name": { "type": "string", "description": "Label name (for get, create, update, delete, remove_from_issue)" },
                "new_name": { "type": "string", "description": "New label name when renaming via update" },
                "color": { "type": "string", "description": "6-char hex color without '#' (e.g. 'f29513')" },
                "description": s(),
                "issue_number": { "type": "integer", "description": "Issue or PR number for add_to_issue / remove_from_issue" },
                "labels": { "type": "array", "items": { "type": "string" }, "description": "Labels to attach for add_to_issue" },
                "per_page": i(),
                "page": i()
            }),
        ),
        tool_def(
            "github_search_issues",
            "Search issues across GitHub or within a specific owner/repo using GitHub search syntax.",
            &["query"],
            json!({
                "query": { "type": "string", "description": "Search query (is:issue is added automatically unless is:pr is specified)" },
                "owner": s(),
                "repo": s(),
                "sort": s(),
                "order": { "type": "string", "description": "'desc' or 'asc'" },
                "per_page": i(),
                "page": i()
            }),
        ),

        // ====================================================================
        // 4. GitHub Actions CI/CD (Official Parity)
        // ====================================================================
        tool_def(
            "github_actions_list",
            "List GitHub Actions workflows, workflow runs, workflow jobs, or run artifacts in owner/repo.",
            &["owner", "repo", "method"],
            json!({
                "owner": s(),
                "repo": s(),
                "method": {
                    "type": "string",
                    "enum": ["list_workflows", "list_workflow_runs", "list_workflow_jobs", "list_workflow_run_artifacts"],
                    "description": "Actions list operation"
                },
                "resource_id": { "type": "string", "description": "Workflow ID/filename (optional for list_workflow_runs) or run_id (required for list_workflow_jobs & list_workflow_run_artifacts)" },
                "branch": s(),
                "status": s(),
                "event": s(),
                "actor": s(),
                "filter": { "type": "string", "description": "For list_workflow_jobs: 'latest' or 'all'" },
                "per_page": i(),
                "page": i()
            }),
        ),
        tool_def(
            "github_actions_get",
            "Get details for a GitHub Actions workflow, workflow run, run usage, job, logs download URL, or artifact download URL.",
            &["owner", "repo", "method", "resource_id"],
            json!({
                "owner": s(),
                "repo": s(),
                "method": {
                    "type": "string",
                    "enum": ["get_workflow", "get_workflow_run", "get_workflow_run_usage", "get_workflow_job", "get_workflow_run_logs_url", "download_workflow_run_artifact"],
                    "description": "Actions get operation"
                },
                "resource_id": { "type": "string", "description": "Workflow ID/filename, run_id, job_id, or artifact_id" }
            }),
        ),
        tool_def(
            "github_actions_run_trigger",
            "Trigger or control GitHub Actions workflows: dispatch workflow_dispatch, rerun a workflow run, rerun failed jobs, cancel a run, or delete run logs.",
            &["owner", "repo", "method"],
            json!({
                "owner": s(),
                "repo": s(),
                "method": {
                    "type": "string",
                    "enum": ["run_workflow", "rerun_workflow_run", "rerun_failed_jobs", "cancel_workflow_run", "delete_workflow_run_logs"],
                    "description": "Actions trigger operation"
                },
                "workflow_id": { "type": "string", "description": "Workflow ID or filename (e.g. ci.yml) — required for run_workflow" },
                "ref": { "type": "string", "description": "Git branch or tag — required for run_workflow" },
                "inputs": { "type": "object", "description": "Optional workflow_dispatch inputs object" },
                "run_id": { "type": "integer", "description": "Workflow run ID — required for all methods except run_workflow" }
            }),
        ),
        tool_def(
            "github_get_job_logs",
            "Fetch GitHub Actions workflow job logs for a single job_id or all failed jobs in a run_id (supports tail_lines).",
            &["owner", "repo"],
            json!({
                "owner": s(),
                "repo": s(),
                "job_id": { "type": "integer", "description": "Specific job ID to fetch logs for" },
                "run_id": { "type": "integer", "description": "Workflow run ID (required when failed_only is true)" },
                "failed_only": { "type": "boolean", "description": "When true, fetch logs for all failed jobs in run_id" },
                "tail_lines": { "type": "integer", "description": "Return only the last N lines of each log (default 200, max 2000)" }
            }),
        ),

        // ====================================================================
        // 5. Gists, Notifications, Stargazers, Teams & Security Alerts
        // ====================================================================
        tool_def(
            "github_gists",
            "List, read, create, or update GitHub Gists.",
            &["method"],
            json!({
                "method": { "type": "string", "enum": ["list", "get", "create", "update"] },
                "gist_id": { "type": "string", "description": "Gist ID (required for get and update)" },
                "username": { "type": "string", "description": "Optional username for list (defaults to authenticated user)" },
                "filename": { "type": "string", "description": "Filename for create/update" },
                "content": { "type": "string", "description": "File content for create/update" },
                "description": s(),
                "public": b(),
                "since": s(),
                "per_page": i(),
                "page": i()
            }),
        ),
        tool_def(
            "github_notifications",
            "List, inspect, mark read/done, or manage subscriptions for GitHub notifications.",
            &["method"],
            json!({
                "method": {
                    "type": "string",
                    "enum": ["list", "get", "mark_read", "mark_done", "mark_all_read", "manage_subscription", "manage_repo_subscription"]
                },
                "thread_id": { "type": "string", "description": "Notification thread ID (for get, mark_read, mark_done, manage_subscription)" },
                "owner": s(),
                "repo": s(),
                "all": { "type": "boolean", "description": "Include already-read notifications when listing" },
                "participating": { "type": "boolean", "description": "Only notifications where the user is participating" },
                "since": s(),
                "before": s(),
                "last_read_at": s(),
                "action": { "type": "string", "enum": ["watch", "ignore", "delete"], "description": "Subscription action for manage_subscription / manage_repo_subscription" },
                "per_page": i(),
                "page": i()
            }),
        ),
        tool_def(
            "github_stargazers",
            "List starred repositories or star/unstar a repository.",
            &["method"],
            json!({
                "method": { "type": "string", "enum": ["list_starred", "star", "unstar"] },
                "owner": { "type": "string", "description": "Repository owner (required for star/unstar)" },
                "repo": { "type": "string", "description": "Repository name (required for star/unstar)" },
                "username": { "type": "string", "description": "Optional username for list_starred (defaults to authenticated user)" },
                "sort": { "type": "string", "description": "'created' or 'updated'" },
                "direction": { "type": "string", "description": "'asc' or 'desc'" },
                "per_page": i(),
                "page": i()
            }),
        ),
        tool_def(
            "github_teams",
            "List teams for the authenticated user or an organization, or list members of a specific team.",
            &["method"],
            json!({
                "method": { "type": "string", "enum": ["list_user_teams", "list_org_teams", "get_team_members"] },
                "org": { "type": "string", "description": "Organization login (required for list_org_teams and get_team_members)" },
                "team_slug": { "type": "string", "description": "Team slug (required for get_team_members)" },
                "per_page": i(),
                "page": i()
            }),
        ),
        tool_def(
            "github_security_alerts",
            "List, inspect, or update repository Dependabot, Code Scanning, or Secret Scanning alerts.",
            &["owner", "repo", "domain", "method"],
            json!({
                "owner": s(),
                "repo": s(),
                "domain": { "type": "string", "enum": ["dependabot", "code_scanning", "secret_scanning"] },
                "method": { "type": "string", "enum": ["list", "get", "update"] },
                "alert_number": { "type": "integer", "description": "Alert number (required for get and update)" },
                "state": s(),
                "severity": s(),
                "dismissed_reason": s(),
                "dismissed_comment": s(),
                "resolution": s(),
                "resolution_comment": s(),
                "tool_name": s(),
                "ref": s(),
                "per_page": i(),
                "page": i()
            }),
        ),
    ]
}
