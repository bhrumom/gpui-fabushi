#![forbid(unsafe_code)]

//! MiniApp Repository, Versioning, Channel Rollback, GitHub Sync, Remix/Fork, and
//! E2EE Developer Key Vault Sync CLI commands (`fabushi app pull|push|history|diff|revert|bump|channel|fork|github-init|key-sync`).

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use fabushi_harness::apps::manifest::FabushiAppManifestV1;
use fabushi_harness::apps::{
    AppStoreListingSpec, DeveloperSigningKeyStore, DeveloperSigningKeyVaultRecord, MANIFEST_PATH,
    MiniAppRevisionTree, RepoError, SemVerBumpKind, configure_and_push_github_remote,
    create_git_checkpoint, default_miniapp_studio_root, export_developer_key_for_vault,
    generate_github_publish_workflow, import_developer_key_from_vault, init_miniapp_git_repo,
    list_git_checkpoints, revert_git_to_checkpoint, sha256_hex, tag_git_release,
    unpack_tree_to_workspace, validate_github_https_repo_url, validate_manifest,
};
use fabushi_harness::vault::{KeyringBackend, OsKeyringProvider};
use gpui_telegram_client::net::http_client::HttpClient;
use gpui_telegram_proto::miniapp_repo_contracts::{
    DeveloperKeyVaultPayloadDto, MiniAppChannelUpdateRequest, MiniAppCommitRequest,
    MiniAppDiffResponse, MiniAppFileUpsertDto, MiniAppForkRequest, MiniAppGitHubLinkRequest,
    MiniAppReleaseChannel, MiniAppRepoAuthorKind, MiniAppRevertRequest, MiniAppRevisionsResponse,
    MiniAppTreeResponse, USER_VAULT_CATEGORY_DEVELOPER_KEYS,
    USER_VAULT_ITEM_DEVELOPER_SIGNING_KEY_V1,
};
use serde_json::json;

use crate::app_parser::FappCliOp;
use crate::app_store_commands::{
    map_store_http_err, render_store_outcome, resolve_cli_data_dir, resolve_developer_user_id,
    validate_server_http_url,
};
use crate::cli_parser::GlobalOptions;
use crate::envelope::CliOutcome;
use crate::error::CliError;
use crate::ipc_client::FabushiBackendClient;

const REPO_HTTP_TIMEOUT_SECS: u64 = 60;
const MAX_VAULT_KEY_FILE_BYTES: u64 = 1024;
const PRIMARY_USER_VAULT_KEYRING_SERVICE: &str = "com.fabushi.user-vault";
const LEGACY_USER_VAULT_KEYRING_SERVICE: &str = "com.gpui-telegram.user-vault";

struct VaultRootKeyBytes([u8; 32]);

impl VaultRootKeyBytes {
    fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl Drop for VaultRootKeyBytes {
    fn drop(&mut self) {
        for b in &mut self.0 {
            *b = 0;
        }
    }
}

fn map_repo_err(err: RepoError) -> CliError {
    match err {
        RepoError::InvalidSemVer(_)
        | RepoError::InvalidBumpKind(_)
        | RepoError::VersionRegression { .. }
        | RepoError::InvalidPath { .. }
        | RepoError::MissingManifest
        | RepoError::InvalidManifest(_)
        | RepoError::Manifest(_)
        | RepoError::Package(_)
        | RepoError::WorkspaceConfinement(_)
        | RepoError::InvalidCommitRef(_)
        | RepoError::InvalidRemoteUrl(_) => CliError::Validation(err.to_string()),
        other => CliError::Execution(other.to_string()),
    }
}

fn build_repo_http_client(backend: &FabushiBackendClient) -> Result<HttpClient, CliError> {
    let server_url = backend.server_url();
    validate_server_http_url(server_url)?;
    Ok(HttpClient::new_with_timeout(
        server_url.to_string(),
        Duration::from_secs(REPO_HTTP_TIMEOUT_SECS),
    ))
}

/// Converts a cloud [`MiniAppTreeResponse`] into a validated [`MiniAppRevisionTree`],
/// verifying SHA-256 digests fail-closed when declared by the server.
pub fn tree_from_wire_response(
    resp: &MiniAppTreeResponse,
) -> Result<MiniAppRevisionTree, CliError> {
    let mut files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for file in &resp.files {
        let bytes = if let Some(ref b64) = file.base64_content {
            BASE64_STANDARD.decode(b64.trim()).map_err(|e| {
                CliError::Validation(format!("Invalid base64 content for '{}': {e}", file.path))
            })?
        } else if let Some(ref text) = file.text_content {
            text.as_bytes().to_vec()
        } else {
            return Err(CliError::Validation(format!(
                "Cloud tree file '{}' is missing both textContent and base64Content",
                file.path
            )));
        };
        if !file.sha256.trim().is_empty() {
            let actual = sha256_hex(&bytes);
            if !actual.eq_ignore_ascii_case(file.sha256.trim()) {
                return Err(CliError::Validation(format!(
                    "Cloud tree file '{}' SHA-256 mismatch (expected {}, got {actual})",
                    file.path, file.sha256
                )));
            }
        }
        files.insert(file.path.clone(), bytes);
    }
    if !files.contains_key(MANIFEST_PATH) {
        if let Some(ref manifest_json) = resp.manifest_json {
            files.insert(
                MANIFEST_PATH.to_string(),
                manifest_json.as_bytes().to_vec(),
            );
        }
    }
    MiniAppRevisionTree::new(files).map_err(map_repo_err)
}

/// Entrypoint dispatching all MiniApp repository, versioning, channel, GitHub, fork, and key-sync commands.
pub async fn execute_app_repo_op(
    opts: &GlobalOptions,
    backend: &FabushiBackendClient,
    op: FappCliOp,
) -> Result<CliOutcome, CliError> {
    match op {
        FappCliOp::Pull { app_id, dir, rev } => {
            execute_pull(opts, backend, &app_id, dir.as_deref(), rev.as_deref()).await
        }
        FappCliOp::Push {
            dir,
            message,
            app_id,
            expected_parent,
        } => {
            execute_push(
                opts,
                backend,
                &dir,
                message.as_deref(),
                app_id.as_deref(),
                expected_parent.as_deref(),
            )
            .await
        }
        FappCliOp::History {
            app_id,
            local_dir,
            limit,
        } => {
            execute_history(
                opts,
                backend,
                app_id.as_deref(),
                local_dir.as_deref(),
                limit,
            )
            .await
        }
        FappCliOp::Diff { app_id, from, to } => {
            execute_diff(opts, backend, &app_id, from.as_deref(), to.as_deref()).await
        }
        FappCliOp::Revert {
            app_id,
            rev_id,
            message,
            expected_parent,
            local_dir,
        } => {
            execute_revert(
                opts,
                backend,
                &app_id,
                &rev_id,
                message.as_deref(),
                expected_parent.as_deref(),
                local_dir.as_deref(),
            )
            .await
        }
        FappCliOp::Bump {
            dir,
            bump,
            version,
            notes,
            tag,
        } => execute_bump(
            opts,
            &dir,
            bump.as_deref(),
            version.as_deref(),
            notes.as_deref(),
            tag,
        ),
        FappCliOp::Channel {
            app_id,
            channel,
            version,
            reason,
        } => {
            execute_channel(
                opts,
                backend,
                &app_id,
                &channel,
                &version,
                reason.as_deref(),
            )
            .await
        }
        FappCliOp::Fork {
            app_id,
            slug,
            name,
            description,
            pull_dir,
        } => {
            execute_fork(
                opts,
                backend,
                &app_id,
                &slug,
                name.as_deref(),
                description.as_deref(),
                pull_dir.as_deref(),
            )
            .await
        }
        FappCliOp::GithubInit {
            dir,
            repo,
            allow_remix,
            push,
        } => execute_github_init(opts, backend, &dir, repo.as_deref(), allow_remix, push).await,
        FappCliOp::KeySync {
            direction,
            vault_key,
            data_dir,
        } => {
            execute_key_sync(
                opts,
                backend,
                &direction,
                vault_key.as_deref(),
                data_dir.as_deref(),
            )
            .await
        }
        _ => Err(CliError::Execution(
            "Internal dispatch error: non-repo FappCliOp routed to execute_app_repo_op".into(),
        )),
    }
}

async fn execute_pull(
    opts: &GlobalOptions,
    backend: &FabushiBackendClient,
    app_id: &str,
    dir: Option<&str>,
    rev_id: Option<&str>,
) -> Result<CliOutcome, CliError> {
    let http = build_repo_http_client(backend)?;
    let token = backend.token();

    let (tree, source, resolved_rev_id, resolved_version) =
        match http.get_fapp_repo_tree(token, app_id, rev_id).await {
            Ok(tree_resp) => {
                let tree = tree_from_wire_response(&tree_resp)?;
                let manifest = tree.manifest().map_err(map_repo_err)?;
                (
                    tree,
                    "cloud_repo",
                    Some(tree_resp.rev_id),
                    Some(manifest.version),
                )
            }
            Err(repo_err) if rev_id.is_none() => {
                let catalog_item = http
                    .get_fapp_catalog_item(token, app_id)
                    .await
                    .map_err(|_| map_store_http_err(repo_err))?;
                let downloaded = http
                    .download_fapp_package(token, app_id, &catalog_item.version)
                    .await
                    .map_err(map_store_http_err)?;
                let tree =
                    MiniAppRevisionTree::from_fapp_bytes(&downloaded.bytes).map_err(map_repo_err)?;
                (tree, "store_package", None, Some(catalog_item.version))
            }
            Err(err) => return Err(map_store_http_err(err)),
        };

    let manifest = tree.manifest().map_err(map_repo_err)?;
    let workspace_root = match dir.map(str::trim).filter(|s| !s.is_empty()) {
        Some(custom) => PathBuf::from(custom),
        None => default_miniapp_studio_root().map_err(|e| {
            CliError::Execution(format!("resolve default MiniApp studio root: {e}"))
        })?,
    };
    let commit_msg = match resolved_rev_id.as_deref() {
        Some(rev) => format!("chore: pull {} ({rev})", manifest.id),
        None => format!("chore: pull {} v{}", manifest.id, manifest.version),
    };
    let project_dir = unpack_tree_to_workspace(&tree, &workspace_root, &manifest.slug, &commit_msg)
        .map_err(map_repo_err)?;

    let data = json!({
        "pulled": true,
        "source": source,
        "appId": manifest.id,
        "slug": manifest.slug,
        "version": resolved_version.unwrap_or(manifest.version),
        "revId": resolved_rev_id,
        "treeSha256": tree.tree_sha256(),
        "fileCount": tree.files.len(),
        "projectDir": project_dir.display().to_string(),
    });
    render_store_outcome(opts, data, 0, None, |v| {
        format!(
            "Pulled {} ({}) -> {} ({} files)\n",
            v["appId"].as_str().unwrap_or(app_id),
            v["source"].as_str().unwrap_or(source),
            v["projectDir"].as_str().unwrap_or("-"),
            v["fileCount"].as_u64().unwrap_or(0),
        )
    })
}

async fn execute_push(
    opts: &GlobalOptions,
    backend: &FabushiBackendClient,
    dir: &str,
    message: Option<&str>,
    explicit_app_id: Option<&str>,
    explicit_parent: Option<&str>,
) -> Result<CliOutcome, CliError> {
    let token = backend.require_token()?;
    let http = build_repo_http_client(backend)?;
    let project_dir = PathBuf::from(dir);

    let local_tree = MiniAppRevisionTree::from_directory(&project_dir).map_err(map_repo_err)?;
    let manifest = local_tree.manifest().map_err(map_repo_err)?;
    let app_id = explicit_app_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&manifest.id)
        .to_string();

    let (expected_parent_rev_id, remote_hashes) = match http.get_fapp_repo(Some(token), &app_id).await
    {
        Ok(repo) => {
            let parent = explicit_parent
                .map(str::to_string)
                .or(repo.head_rev_id.clone());
            let mut hashes: HashMap<String, String> = HashMap::new();
            if let Some(ref head_id) = repo.head_rev_id {
                if let Ok(remote_tree) = http
                    .get_fapp_repo_tree(Some(token), &app_id, Some(head_id))
                    .await
                {
                    for entry in remote_tree.entries {
                        hashes.insert(entry.path, entry.sha256);
                    }
                    for file in remote_tree.files {
                        hashes.entry(file.path).or_insert(file.sha256);
                    }
                }
            }
            (parent, hashes)
        }
        Err(_) => (explicit_parent.map(str::to_string), HashMap::new()),
    };

    let entries = local_tree.entries();
    let mut upserts = Vec::new();
    for entry in &entries {
        let unchanged = remote_hashes
            .get(&entry.path)
            .is_some_and(|h| h.eq_ignore_ascii_case(&entry.sha256));
        if unchanged {
            continue;
        }
        upserts.push(encode_file_upsert(entry));
    }

    let mut deletes: Vec<String> = remote_hashes
        .keys()
        .filter(|path| !local_tree.files.contains_key(*path))
        .cloned()
        .collect();
    deletes.sort();

    // If the cloud tree had no known entries or all files matched but caller explicitly pushed,
    // send manifest.json so the commit request remains well-formed if the server accepts no-op pushes.
    if upserts.is_empty() && deletes.is_empty() {
        if let Some(manifest_entry) = entries.iter().find(|e| e.path == MANIFEST_PATH) {
            upserts.push(encode_file_upsert(manifest_entry));
        }
    }

    let commit_msg = message
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("chore: push {} v{} from CLI", manifest.slug, manifest.version));

    let req = MiniAppCommitRequest {
        expected_parent_rev_id,
        branch: Some("main".to_string()),
        message: commit_msg.clone(),
        author_kind: MiniAppRepoAuthorKind::User,
        upserts,
        deletes,
    };

    let resp = http
        .commit_fapp_repo(token, &app_id, &req)
        .await
        .map_err(map_store_http_err)?;

    let local_checkpoint = ensure_local_git_checkpoint(&project_dir, &manifest.version, &commit_msg);

    let data = json!({
        "pushed": true,
        "appId": app_id,
        "dir": project_dir.display().to_string(),
        "upsertedFiles": req.upserts.len(),
        "deletedFiles": req.deletes.len(),
        "revision": resp.revision,
        "repo": resp.repo,
        "previewUrl": resp.preview_url,
        "localCheckpoint": local_checkpoint,
    });
    render_store_outcome(opts, data, 0, None, |v| {
        format!(
            "Pushed {} -> rev {} ({} upserts, {} deletes)\n  Preview: {}\n",
            app_id,
            v["revision"]["revId"].as_str().unwrap_or("-"),
            req.upserts.len(),
            req.deletes.len(),
            resp.preview_url,
        )
    })
}

fn encode_file_upsert(entry: &fabushi_harness::apps::MiniAppFileEntry) -> MiniAppFileUpsertDto {
    if entry.is_binary {
        MiniAppFileUpsertDto {
            path: entry.path.clone(),
            text_content: None,
            base64_content: Some(BASE64_STANDARD.encode(&entry.bytes)),
        }
    } else {
        match String::from_utf8(entry.bytes.clone()) {
            Ok(text) => MiniAppFileUpsertDto {
                path: entry.path.clone(),
                text_content: Some(text),
                base64_content: None,
            },
            Err(_) => MiniAppFileUpsertDto {
                path: entry.path.clone(),
                text_content: None,
                base64_content: Some(BASE64_STANDARD.encode(&entry.bytes)),
            },
        }
    }
}

fn ensure_local_git_checkpoint(
    project_dir: &Path,
    version: &str,
    message: &str,
) -> Option<fabushi_harness::apps::GitCheckpointEntry> {
    if !project_dir.join(".git").exists() {
        let _ = init_miniapp_git_repo(project_dir, version);
    }
    create_git_checkpoint(project_dir, message).ok().flatten()
}

async fn execute_history(
    opts: &GlobalOptions,
    backend: &FabushiBackendClient,
    app_id: Option<&str>,
    local_dir: Option<&str>,
    limit: usize,
) -> Result<CliOutcome, CliError> {
    if let Some(dir) = local_dir {
        let path = PathBuf::from(dir);
        let inferred_app_id = app_id.map(str::to_string).or_else(|| {
            fs::read_to_string(path.join(MANIFEST_PATH))
                .ok()
                .and_then(|raw| serde_json::from_str::<FabushiAppManifestV1>(&raw).ok())
                .map(|m| m.id)
        });
        let checkpoints = list_git_checkpoints(&path, limit).map_err(map_repo_err)?;
        let data = json!({
            "mode": "local",
            "appId": inferred_app_id,
            "dir": path.display().to_string(),
            "count": checkpoints.len(),
            "checkpoints": checkpoints,
        });
        return render_store_outcome(opts, data, 0, None, |_| {
            let mut out = String::new();
            if checkpoints.is_empty() {
                let _ = writeln!(out, "No local Git checkpoints found in {}", path.display());
            } else {
                let _ = writeln!(out, "Local Git Checkpoints ({}):", path.display());
                for cp in &checkpoints {
                    let tags = if cp.tags.is_empty() {
                        String::new()
                    } else {
                        format!(" [{}]", cp.tags.join(", "))
                    };
                    let _ = writeln!(
                        out,
                        "  {}  {}{}  ({})",
                        cp.short_id, cp.message, tags, cp.timestamp_rfc3339
                    );
                }
            }
            out
        });
    }

    let app_id = app_id.ok_or_else(|| {
        CliError::Usage("'app history' requires <APP_ID> or --local <DIR>".into())
    })?;
    let http = build_repo_http_client(backend)?;
    let resp = http
        .list_fapp_repo_revisions(backend.token(), app_id)
        .await
        .map_err(map_store_http_err)?;
    let data = json!({
        "mode": "cloud",
        "appId": resp.app_id,
        "headRevId": resp.head_rev_id,
        "count": resp.revisions.len(),
        "revisions": resp.revisions,
    });
    render_store_outcome(opts, data, 0, None, |_| format_cloud_history_text(&resp))
}

async fn execute_diff(
    opts: &GlobalOptions,
    backend: &FabushiBackendClient,
    app_id: &str,
    from: Option<&str>,
    to: Option<&str>,
) -> Result<CliOutcome, CliError> {
    let http = build_repo_http_client(backend)?;
    let diff = http
        .get_fapp_repo_diff(backend.token(), app_id, from, to)
        .await
        .map_err(map_store_http_err)?;
    let data = serde_json::to_value(&diff).map_err(|e| CliError::Execution(e.to_string()))?;
    render_store_outcome(opts, data, 0, None, |_| format_diff_text(&diff))
}

#[allow(clippy::too_many_arguments)]
async fn execute_revert(
    opts: &GlobalOptions,
    backend: &FabushiBackendClient,
    app_id: &str,
    rev_id: &str,
    message: Option<&str>,
    expected_parent: Option<&str>,
    local_dir: Option<&str>,
) -> Result<CliOutcome, CliError> {
    if let Some(dir) = local_dir {
        let path = PathBuf::from(dir);
        let cp = revert_git_to_checkpoint(&path, rev_id).map_err(map_repo_err)?;
        let data = json!({
            "reverted": true,
            "mode": "local",
            "appId": app_id,
            "targetRevId": rev_id,
            "checkpoint": cp,
        });
        return render_store_outcome(opts, data, 0, None, |_| {
            format!(
                "Reverted local workspace {} to {} -> new checkpoint {} ({})\n",
                path.display(),
                rev_id,
                cp.short_id,
                cp.message
            )
        });
    }

    let token = backend.require_token()?;
    let http = build_repo_http_client(backend)?;
    let req = MiniAppRevertRequest {
        target_rev_id: rev_id.to_string(),
        expected_parent_rev_id: expected_parent.map(str::to_string),
        message: message.map(str::to_string),
    };
    let resp = http
        .revert_fapp_repo(token, app_id, &req)
        .await
        .map_err(map_store_http_err)?;
    let data = json!({
        "reverted": true,
        "mode": "cloud",
        "appId": app_id,
        "targetRevId": rev_id,
        "revision": resp.revision,
        "repo": resp.repo,
        "previewUrl": resp.preview_url,
    });
    render_store_outcome(opts, data, 0, None, |v| {
        format!(
            "Reverted {} to {} -> new head revision {}\n",
            app_id,
            rev_id,
            v["revision"]["revId"].as_str().unwrap_or("-")
        )
    })
}

fn execute_bump(
    opts: &GlobalOptions,
    dir: &str,
    bump_raw: Option<&str>,
    explicit_version: Option<&str>,
    notes: Option<&str>,
    create_tag: bool,
) -> Result<CliOutcome, CliError> {
    let project_dir = PathBuf::from(dir);
    let bump_kind = match bump_raw {
        Some(raw) => SemVerBumpKind::parse(raw).ok_or_else(|| {
            CliError::Validation(format!(
                "Invalid bump kind '{raw}' (expected: patch, minor, or major)"
            ))
        })?,
        None if explicit_version.is_some() => SemVerBumpKind::Patch,
        None => {
            return Err(CliError::Usage(
                "'app bump' requires --patch, --minor, --major, or --version <SEMVER>".into(),
            ));
        }
    };

    let mut tree = MiniAppRevisionTree::from_directory(&project_dir).map_err(map_repo_err)?;
    let (previous_version, new_version, final_notes) = tree
        .bump_version(bump_kind, explicit_version, notes)
        .map_err(map_repo_err)?;
    let manifest = tree.manifest().map_err(map_repo_err)?;
    let manifest_bytes = tree
        .files
        .get(MANIFEST_PATH)
        .ok_or_else(|| CliError::Execution("manifest.json missing after bump_version".into()))?;
    fs::write(project_dir.join(MANIFEST_PATH), manifest_bytes).map_err(|e| {
        CliError::Execution(format!(
            "write updated '{}/{MANIFEST_PATH}': {e}",
            project_dir.display()
        ))
    })?;

    let checkpoint_msg = format!("chore(release): bump version to v{new_version}");
    let checkpoint = ensure_local_git_checkpoint(&project_dir, &new_version, &checkpoint_msg);
    let git_tag = if create_tag && project_dir.join(".git").exists() {
        Some(tag_git_release(&project_dir, &new_version, Some(&final_notes)).map_err(map_repo_err)?)
    } else {
        None
    };

    let data = json!({
        "bumped": true,
        "dir": project_dir.display().to_string(),
        "appId": manifest.id,
        "slug": manifest.slug,
        "previousVersion": previous_version,
        "newVersion": new_version,
        "releaseNotes": final_notes,
        "checkpoint": checkpoint,
        "tag": git_tag,
    });
    render_store_outcome(opts, data, 0, None, |_| {
        format!(
            "Bumped {} ({}) {} -> {}\n  Release notes: {}\n",
            manifest.id, manifest.slug, previous_version, new_version, final_notes
        )
    })
}

async fn execute_channel(
    opts: &GlobalOptions,
    backend: &FabushiBackendClient,
    app_id: &str,
    channel_raw: &str,
    version: &str,
    reason: Option<&str>,
) -> Result<CliOutcome, CliError> {
    let channel = MiniAppReleaseChannel::from_str(channel_raw).map_err(CliError::Validation)?;
    let token = backend.require_token()?;
    let http = build_repo_http_client(backend)?;
    let req = MiniAppChannelUpdateRequest {
        channel,
        version: version.trim().to_string(),
        reason: reason
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
    };
    let resp = http
        .update_fapp_channel(token, app_id, &req)
        .await
        .map_err(map_store_http_err)?;
    let data = json!({
        "updated": true,
        "appId": resp.app_id,
        "channel": resp.channel,
        "activeVersion": resp.active_version,
        "previousVersion": resp.previous_version,
        "message": resp.message,
    });
    render_store_outcome(opts, data, 0, None, |_| {
        format!(
            "Channel '{}' for {} -> v{} (previous: {})\n  {}\n",
            resp.channel,
            resp.app_id,
            resp.active_version,
            resp.previous_version.as_deref().unwrap_or("none"),
            resp.message,
        )
    })
}

async fn execute_fork(
    opts: &GlobalOptions,
    backend: &FabushiBackendClient,
    app_id: &str,
    slug: &str,
    name: Option<&str>,
    description: Option<&str>,
    pull_dir: Option<&str>,
) -> Result<CliOutcome, CliError> {
    let token = backend.require_token()?;
    let http = build_repo_http_client(backend)?;
    let req = MiniAppForkRequest {
        new_slug: slug.trim().to_string(),
        new_name: name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        description: description
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
    };
    let resp = http
        .fork_fapp_app(token, app_id, &req)
        .await
        .map_err(map_store_http_err)?;

    let pulled_dir = if let Some(target_root) = pull_dir.map(str::trim).filter(|s| !s.is_empty()) {
        let tree_resp = http
            .get_fapp_repo_tree(Some(token), &resp.new_app_id, Some(&resp.head_rev_id))
            .await
            .map_err(map_store_http_err)?;
        let tree = tree_from_wire_response(&tree_resp)?;
        let unpacked = unpack_tree_to_workspace(
            &tree,
            Path::new(target_root),
            &resp.new_slug,
            &format!(
                "chore: fork from {} v{}",
                resp.forked_from.app_id, resp.forked_from.version
            ),
        )
        .map_err(map_repo_err)?;
        Some(unpacked.display().to_string())
    } else {
        None
    };

    let data = json!({
        "forked": true,
        "newAppId": resp.new_app_id,
        "newSlug": resp.new_slug,
        "forkedFrom": resp.forked_from,
        "repo": resp.repo,
        "headRevId": resp.head_rev_id,
        "pulledDir": pulled_dir,
    });
    render_store_outcome(opts, data, 0, None, |_| {
        let mut out = format!(
            "Forked {} -> {} (slug={}, head={})\n",
            app_id, resp.new_app_id, resp.new_slug, resp.head_rev_id
        );
        if let Some(ref p) = pulled_dir {
            let _ = writeln!(out, "  Pulled workspace: {p}");
        }
        out
    })
}

async fn execute_github_init(
    opts: &GlobalOptions,
    backend: &FabushiBackendClient,
    dir: &str,
    repo_url: Option<&str>,
    allow_remix: bool,
    push: bool,
) -> Result<CliOutcome, CliError> {
    let project_dir = PathBuf::from(dir);
    let manifest_path = project_dir.join(MANIFEST_PATH);
    let raw_manifest = fs::read_to_string(&manifest_path).map_err(|e| {
        CliError::Validation(format!("read '{}': {e}", manifest_path.display()))
    })?;
    let mut manifest: FabushiAppManifestV1 = serde_json::from_str(&raw_manifest)
        .map_err(|e| CliError::Validation(format!("invalid manifest.json: {e}")))?;

    let validated_repo = match repo_url.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => Some(validate_github_https_repo_url(raw).map_err(map_repo_err)?),
        None => None,
    };

    // 1. Write `.github/workflows/fabushi-publish.yml`
    let workflow_dir = project_dir.join(".github").join("workflows");
    fs::create_dir_all(&workflow_dir).map_err(|e| {
        CliError::Execution(format!(
            "create workflow directory '{}': {e}",
            workflow_dir.display()
        ))
    })?;
    let workflow_path = workflow_dir.join("fabushi-publish.yml");
    let workflow_yaml = generate_github_publish_workflow(&manifest.slug, &manifest.id);
    fs::write(&workflow_path, &workflow_yaml).map_err(|e| {
        CliError::Execution(format!(
            "write workflow file '{}': {e}",
            workflow_path.display()
        ))
    })?;

    // 2. Persist `repositoryUrl` / `allowRemix` in `manifest.json`
    if validated_repo.is_some() || allow_remix {
        let listing = manifest
            .listing
            .get_or_insert_with(AppStoreListingSpec::default);
        if let Some(ref url) = validated_repo {
            listing.repository_url = Some(url.clone());
        }
        if allow_remix {
            listing.allow_remix = true;
        }
        validate_manifest(&manifest).map_err(|e| CliError::Validation(e.to_string()))?;
        let pretty = serde_json::to_string_pretty(&manifest)
            .map_err(|e| CliError::Execution(e.to_string()))?;
        fs::write(&manifest_path, format!("{pretty}\n"))
            .map_err(|e| CliError::Execution(format!("write manifest.json: {e}")))?;
    }

    let checkpoint = ensure_local_git_checkpoint(
        &project_dir,
        &manifest.version,
        "chore: configure GitHub Actions Fabushi publish workflow",
    );

    // 3. Link repository metadata on server when authenticated & requested
    let mut server_linked = false;
    let mut server_link_warning: Option<String> = None;
    let effective_repo = validated_repo
        .clone()
        .or_else(|| manifest.listing.as_ref().and_then(|l| l.repository_url.clone()));
    if let Some(token) = backend.token() {
        if effective_repo.is_some() || allow_remix {
            let link_req = MiniAppGitHubLinkRequest {
                repository_url: effective_repo.clone(),
                allow_remix: allow_remix.then_some(true),
            };
            let explicit_remote = opts.token.is_some() || opts.server_explicit;
            match build_repo_http_client(backend) {
                Ok(http) => match http
                    .update_fapp_github_settings(token, &manifest.id, &link_req)
                    .await
                {
                    Ok(_) => server_linked = true,
                    Err(err) if explicit_remote => return Err(map_store_http_err(err)),
                    Err(err) => server_link_warning = Some(err.to_string()),
                },
                Err(err) if explicit_remote => return Err(err),
                Err(err) => server_link_warning = Some(err.to_string()),
            }
        }
    }

    // 4. Optional git remote configuration & push
    let mut push_output: Option<String> = None;
    if push {
        let remote_url = effective_repo.as_deref().ok_or_else(|| {
            CliError::Usage("'app github-init --push' requires --repo <HTTPS_URL>".into())
        })?;
        let out = configure_and_push_github_remote(&project_dir, remote_url, true)
            .map_err(map_repo_err)?;
        push_output = Some(out);
    }

    let data = json!({
        "initialized": true,
        "dir": project_dir.display().to_string(),
        "appId": manifest.id,
        "slug": manifest.slug,
        "workflowPath": workflow_path.display().to_string(),
        "repositoryUrl": effective_repo,
        "allowRemix": manifest.listing.as_ref().is_some_and(|l| l.allow_remix),
        "serverLinked": server_linked,
        "serverLinkWarning": server_link_warning,
        "pushed": push,
        "pushOutput": push_output,
        "checkpoint": checkpoint,
    });
    render_store_outcome(opts, data, 0, None, |_| {
        format!(
            "Configured GitHub Actions publishing for {} ({})\n  Workflow: {}\n  Server linked: {}\n",
            manifest.id,
            manifest.slug,
            workflow_path.display(),
            server_linked
        )
    })
}

async fn execute_key_sync(
    opts: &GlobalOptions,
    backend: &FabushiBackendClient,
    direction: &str,
    vault_key_arg: Option<&str>,
    explicit_data_dir: Option<&str>,
) -> Result<CliOutcome, CliError> {
    let dir_norm = direction.trim().to_ascii_lowercase();
    if !matches!(dir_norm.as_str(), "push" | "pull") {
        return Err(CliError::Validation(format!(
            "Invalid --direction '{direction}' (expected: push or pull)"
        )));
    }
    let token = backend.require_token()?;
    let http = build_repo_http_client(backend)?;
    let numeric_user_id = resolve_numeric_user_id(opts, backend)?;
    let data_dir = resolve_cli_data_dir(explicit_data_dir)?;
    let isolated = explicit_data_dir.is_some();
    let dev_user_id = resolve_developer_user_id(opts, backend);
    let vault_root_key =
        resolve_vault_root_key(vault_key_arg, &data_dir, numeric_user_id, isolated)?;

    let store = if isolated {
        DeveloperSigningKeyStore::with_isolated_keyfile_dir(data_dir.join("keys"))
    } else {
        DeveloperSigningKeyStore::open_default()
            .map_err(|e| CliError::Execution(format!("open developer signing key store: {e}")))?
    };

    if dir_norm == "push" {
        let record = export_developer_key_for_vault(&store, &dev_user_id).map_err(map_repo_err)?;
        let payload = DeveloperKeyVaultPayloadDto {
            schema_version: record.schema_version,
            key_id: record.key_id.clone(),
            public_key_hex: record.public_key_hex.clone(),
            signing_key_hex: record.signing_key_hex.clone(),
            created_at: record.created_at.clone(),
        };
        let resp = http
            .backup_developer_signing_key_to_vault(
                token,
                numeric_user_id,
                vault_root_key.as_bytes(),
                &payload,
            )
            .await
            .map_err(map_store_http_err)?;

        let data = json!({
            "synced": true,
            "direction": "push",
            "category": USER_VAULT_CATEGORY_DEVELOPER_KEYS,
            "itemKey": USER_VAULT_ITEM_DEVELOPER_SIGNING_KEY_V1,
            "keyId": record.key_id,
            "publicKeyHex": record.public_key_hex,
            "revision": resp.revision,
            "updatedAtMs": resp.updated_at_ms,
        });
        return render_store_outcome(opts, data, 0, None, |_| {
            format!(
                "Backed up developer Ed25519 key '{}' to E2EE UserVault (rev {}, zero server plaintext)\n",
                record.key_id, resp.revision
            )
        });
    }

    let Some(payload) = http
        .restore_developer_signing_key_from_vault(token, numeric_user_id, vault_root_key.as_bytes())
        .await
        .map_err(map_store_http_err)?
    else {
        return Err(CliError::UnknownCommand(format!(
            "No E2EE developer signing key found in UserVault ('{USER_VAULT_CATEGORY_DEVELOPER_KEYS}/{USER_VAULT_ITEM_DEVELOPER_SIGNING_KEY_V1}'). Push from your primary device first via `fabushi app key-sync --direction push`."
        )));
    };

    let record = DeveloperSigningKeyVaultRecord {
        schema_version: payload.schema_version,
        key_id: payload.key_id,
        public_key_hex: payload.public_key_hex,
        signing_key_hex: payload.signing_key_hex,
        created_at: payload.created_at,
    };
    let imported =
        import_developer_key_from_vault(&store, &dev_user_id, &record).map_err(map_repo_err)?;
    let data = json!({
        "synced": true,
        "direction": "pull",
        "category": USER_VAULT_CATEGORY_DEVELOPER_KEYS,
        "itemKey": USER_VAULT_ITEM_DEVELOPER_SIGNING_KEY_V1,
        "keyId": imported.key_id,
        "publicKeyHex": imported.public_key_hex,
    });
    render_store_outcome(opts, data, 0, None, |_| {
        format!(
            "Restored developer Ed25519 key '{}' from E2EE UserVault into local secure key store\n",
            imported.key_id
        )
    })
}

fn resolve_numeric_user_id(
    opts: &GlobalOptions,
    backend: &FabushiBackendClient,
) -> Result<u64, CliError> {
    if let Some(uid) = opts.user_id.filter(|&u| u > 0) {
        return Ok(uid);
    }
    if let Some(uid) = backend.saved_session().and_then(|s| s.user_id).filter(|&u| u > 0) {
        return Ok(uid);
    }
    if let Ok(raw) = std::env::var("FABUSHI_USER_ID") {
        if let Ok(uid) = raw.trim().parse::<u64>() {
            if uid > 0 {
                return Ok(uid);
            }
        }
    }
    Err(CliError::Validation(
        "Numeric user_id is required for E2EE UserVault AAD binding (pass --user-id <U64>, set FABUSHI_USER_ID, or sign in via `fabushi auth login`).".into(),
    ))
}

fn read_bounded_key_file(path: &Path) -> Result<Vec<u8>, CliError> {
    let file = fs::File::open(path).map_err(|e| {
        CliError::Validation(format!("read UserVault key file '{}': {e}", path.display()))
    })?;
    let mut raw = Vec::new();
    file.take(MAX_VAULT_KEY_FILE_BYTES + 1)
        .read_to_end(&mut raw)
        .map_err(|e| {
            CliError::Validation(format!("read UserVault key file '{}': {e}", path.display()))
        })?;
    if raw.len() as u64 > MAX_VAULT_KEY_FILE_BYTES {
        return Err(CliError::Validation(format!(
            "UserVault root key file '{}' exceeds {MAX_VAULT_KEY_FILE_BYTES} bytes",
            path.display()
        )));
    }
    Ok(raw)
}

fn decode_vault_root_key_material(raw: &[u8], source: &str) -> Result<VaultRootKeyBytes, CliError> {
    if raw.len() == 32 {
        let mut arr = [0u8; 32];
        arr.copy_from_slice(raw);
        return Ok(VaultRootKeyBytes(arr));
    }
    let as_str = std::str::from_utf8(raw).map_err(|_| {
        CliError::Validation(format!(
            "Invalid UserVault root key from {source}: expected 32 raw bytes or 64 hex characters"
        ))
    })?;
    let decoded = hex::decode(as_str.trim()).map_err(|e| {
        CliError::Validation(format!(
            "Invalid hex UserVault root key from {source}: {e}"
        ))
    })?;
    if decoded.len() != 32 {
        return Err(CliError::Validation(format!(
            "Invalid UserVault root key length from {source}: {} bytes (expected 32)",
            decoded.len()
        )));
    }
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&decoded);
    Ok(VaultRootKeyBytes(arr))
}

/// Fail-closed resolution of the 256-bit `UserVault` root key.
/// Never synthesizes an ephemeral or in-memory key when unavailable.
fn resolve_vault_root_key(
    explicit_arg: Option<&str>,
    data_dir: &Path,
    numeric_user_id: u64,
    isolated_data_dir: bool,
) -> Result<VaultRootKeyBytes, CliError> {
    if let Some(arg) = explicit_arg.map(str::trim).filter(|s| !s.is_empty()) {
        let p = Path::new(arg);
        if p.is_file() {
            let bytes = read_bounded_key_file(p)?;
            return decode_vault_root_key_material(&bytes, "--vault-key file");
        }
        return decode_vault_root_key_material(arg.as_bytes(), "--vault-key");
    }
    if let Ok(hex_env) = std::env::var("FABUSHI_USER_VAULT_KEY_HEX") {
        let trimmed = hex_env.trim();
        if !trimmed.is_empty() {
            return decode_vault_root_key_material(
                trimmed.as_bytes(),
                "FABUSHI_USER_VAULT_KEY_HEX",
            );
        }
    }
    if let Ok(file_env) = std::env::var("FABUSHI_USER_VAULT_KEY_FILE") {
        let trimmed = file_env.trim();
        if !trimmed.is_empty() {
            let bytes = read_bounded_key_file(Path::new(trimmed))?;
            return decode_vault_root_key_material(&bytes, "FABUSHI_USER_VAULT_KEY_FILE");
        }
    }
    let local_key_path = data_dir.join("user_vault_root.key");
    if local_key_path.is_file() {
        let bytes = read_bounded_key_file(&local_key_path)?;
        return decode_vault_root_key_material(&bytes, "user_vault_root.key");
    }
    if !isolated_data_dir {
        let keyring = OsKeyringProvider::new();
        let account = format!("user-{numeric_user_id}-root-key-v1");
        for service in [
            PRIMARY_USER_VAULT_KEYRING_SERVICE,
            LEGACY_USER_VAULT_KEYRING_SERVICE,
        ] {
            if let Ok(Some(secret)) = keyring.get_secret(service, &account) {
                return decode_vault_root_key_material(secret.as_bytes(), service);
            }
        }
    }
    Err(CliError::Validation(
        "Unlocked UserVault root key is unavailable (fail-closed; never falls back to ephemeral keys). Remediation: pass --vault-key <64-hex-or-file>, set FABUSHI_USER_VAULT_KEY_HEX / FABUSHI_USER_VAULT_KEY_FILE, or unlock UserVault in Fabushi Desktop.".into(),
    ))
}

fn format_cloud_history_text(resp: &MiniAppRevisionsResponse) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Cloud Revisions for {} (head: {}):",
        resp.app_id,
        resp.head_rev_id.as_deref().unwrap_or("none")
    );
    if resp.revisions.is_empty() {
        let _ = writeln!(out, "  (no revisions yet)");
    }
    for rev in &resp.revisions {
        let rel = rev
            .release_version
            .as_deref()
            .map(|v| format!(" [v{v}]"))
            .unwrap_or_default();
        let _ = writeln!(
            out,
            "  {}  [{}] {}{}  ({})",
            rev.rev_id, rev.author_kind, rev.message, rel, rev.created_at
        );
    }
    out
}

fn format_diff_text(diff: &MiniAppDiffResponse) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Diff for {} ({} -> {}): +{} / -{} across {} file(s)",
        diff.app_id,
        diff.from_rev_id.as_deref().unwrap_or("<empty>"),
        diff.to_rev_id,
        diff.total_added,
        diff.total_removed,
        diff.files.len()
    );
    if diff.requires_permission_approval {
        let _ = writeln!(
            out,
            "  PERMISSION APPROVAL REQUIRED: +caps=[{}] +hosts=[{}]",
            diff.added_capabilities.join(", "),
            diff.added_hosts.join(", ")
        );
    }
    for f in &diff.files {
        let _ = writeln!(
            out,
            "  [{:<8}] {} (+{}/-{})",
            f.kind.as_str(),
            f.path,
            f.lines_added,
            f.lines_removed
        );
        if let Some(ref ud) = f.unified_diff {
            for line in ud.lines().take(24) {
                let _ = writeln!(out, "    {line}");
            }
        }
    }
    if !diff.suggested_release_notes.trim().is_empty() {
        let _ = writeln!(out, "Suggested Release Notes:\n  {}", diff.suggested_release_notes);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli_parser::parse_args;
    use crate::registry::{build_default_registry, default_cli_schema};
    use crate::unified_parser::{AppOp, UnifiedCommand};
    use gpui_telegram_proto::miniapp_repo_contracts::MiniAppFileContentDto;

    #[test]
    fn parse_all_ten_new_app_repo_subcommands() {
        let registry = build_default_registry();
        let schema = default_cli_schema(&registry);
        let to_args = |items: &[&str]| items.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();

        let p_pull = parse_args(
            &to_args(&[
                "app",
                "pull",
                "com.fabushi.zen-timer",
                "--dir",
                "/tmp/studio",
                "--rev",
                "rev_002",
            ]),
            &registry,
            &schema,
            None,
        )
        .unwrap();
        assert!(matches!(
            p_pull.command,
            crate::cli_parser::CliCommand::Unified(UnifiedCommand::App {
                op: AppOp::Fapp(FappCliOp::Pull {
                    ref app_id,
                    dir: Some(ref d),
                    rev: Some(ref r),
                })
            }) if app_id == "com.fabushi.zen-timer" && d == "/tmp/studio" && r == "rev_002"
        ));

        let p_push = parse_args(
            &to_args(&[
                "app",
                "push",
                "./zen-timer",
                "-m",
                "feat: add bell",
                "--app-id",
                "com.fabushi.zen-timer",
            ]),
            &registry,
            &schema,
            None,
        )
        .unwrap();
        assert!(matches!(
            p_push.command,
            crate::cli_parser::CliCommand::Unified(UnifiedCommand::App {
                op: AppOp::Fapp(FappCliOp::Push {
                    ref dir,
                    message: Some(ref m),
                    app_id: Some(ref id),
                    ..
                })
            }) if dir == "./zen-timer" && m == "feat: add bell" && id == "com.fabushi.zen-timer"
        ));

        let p_hist = parse_args(
            &to_args(&["app", "history", "com.fabushi.zen-timer", "--local", "./zen"]),
            &registry,
            &schema,
            None,
        )
        .unwrap();
        assert!(matches!(
            p_hist.command,
            crate::cli_parser::CliCommand::Unified(UnifiedCommand::App {
                op: AppOp::Fapp(FappCliOp::History {
                    app_id: Some(ref id),
                    local_dir: Some(ref d),
                    ..
                })
            }) if id == "com.fabushi.zen-timer" && d == "./zen"
        ));

        let p_hist_local_only = parse_args(
            &to_args(&["app", "history", "--local", "./zen", "--json"]),
            &registry,
            &schema,
            None,
        )
        .unwrap();
        assert!(matches!(
            p_hist_local_only.command,
            crate::cli_parser::CliCommand::Unified(UnifiedCommand::App {
                op: AppOp::Fapp(FappCliOp::History {
                    app_id: None,
                    local_dir: Some(ref d),
                    ..
                })
            }) if d == "./zen"
        ));

        let p_diff = parse_args(
            &to_args(&[
                "app",
                "diff",
                "com.fabushi.zen-timer",
                "--from",
                "rev_001",
                "--to",
                "rev_002",
            ]),
            &registry,
            &schema,
            None,
        )
        .unwrap();
        assert!(matches!(
            p_diff.command,
            crate::cli_parser::CliCommand::Unified(UnifiedCommand::App {
                op: AppOp::Fapp(FappCliOp::Diff {
                    ref app_id,
                    from: Some(ref f),
                    to: Some(ref t),
                })
            }) if app_id == "com.fabushi.zen-timer" && f == "rev_001" && t == "rev_002"
        ));

        let p_revert = parse_args(
            &to_args(&[
                "app",
                "revert",
                "com.fabushi.zen-timer",
                "rev_001",
                "-m",
                "rollback broken css",
            ]),
            &registry,
            &schema,
            None,
        )
        .unwrap();
        assert!(matches!(
            p_revert.command,
            crate::cli_parser::CliCommand::Unified(UnifiedCommand::App {
                op: AppOp::Fapp(FappCliOp::Revert {
                    ref app_id,
                    ref rev_id,
                    message: Some(ref m),
                    ..
                })
            }) if app_id == "com.fabushi.zen-timer" && rev_id == "rev_001" && m == "rollback broken css"
        ));

        let p_bump = parse_args(
            &to_args(&[
                "app",
                "bump",
                "./zen-timer",
                "--minor",
                "--notes",
                "Add sound toggle",
            ]),
            &registry,
            &schema,
            None,
        )
        .unwrap();
        assert!(matches!(
            p_bump.command,
            crate::cli_parser::CliCommand::Unified(UnifiedCommand::App {
                op: AppOp::Fapp(FappCliOp::Bump {
                    ref dir,
                    bump: Some(ref b),
                    version: None,
                    notes: Some(ref n),
                    ..
                })
            }) if dir == "./zen-timer" && b == "minor" && n == "Add sound toggle"
        ));

        let p_bump_ver = parse_args(
            &to_args(&["app", "bump", "./zen-timer", "--version", "2.0.0"]),
            &registry,
            &schema,
            None,
        )
        .unwrap();
        assert!(matches!(
            p_bump_ver.command,
            crate::cli_parser::CliCommand::Unified(UnifiedCommand::App {
                op: AppOp::Fapp(FappCliOp::Bump {
                    version: Some(ref v),
                    ..
                })
            }) if v == "2.0.0"
        ));

        let p_chan = parse_args(
            &to_args(&[
                "app",
                "channel",
                "com.fabushi.zen-timer",
                "--channel",
                "stable",
                "--version",
                "1.0.0",
                "--reason",
                "instant rollback",
            ]),
            &registry,
            &schema,
            None,
        )
        .unwrap();
        assert!(matches!(
            p_chan.command,
            crate::cli_parser::CliCommand::Unified(UnifiedCommand::App {
                op: AppOp::Fapp(FappCliOp::Channel {
                    ref app_id,
                    ref channel,
                    ref version,
                    reason: Some(ref r),
                })
            }) if app_id == "com.fabushi.zen-timer"
                && channel == "stable"
                && version == "1.0.0"
                && r == "instant rollback"
        ));

        let p_fork = parse_args(
            &to_args(&[
                "app",
                "fork",
                "com.fabushi.zen-timer",
                "--slug",
                "my-zen",
                "--name",
                "My Zen",
                "--pull-dir",
                "/tmp/studio",
            ]),
            &registry,
            &schema,
            None,
        )
        .unwrap();
        assert!(matches!(
            p_fork.command,
            crate::cli_parser::CliCommand::Unified(UnifiedCommand::App {
                op: AppOp::Fapp(FappCliOp::Fork {
                    ref app_id,
                    ref slug,
                    name: Some(ref n),
                    pull_dir: Some(ref d),
                    ..
                })
            }) if app_id == "com.fabushi.zen-timer" && slug == "my-zen" && n == "My Zen" && d == "/tmp/studio"
        ));

        let p_gh = parse_args(
            &to_args(&[
                "app",
                "github-init",
                "./zen-timer",
                "--repo",
                "https://github.com/alice/zen-timer",
                "--allow-remix",
                "--push",
            ]),
            &registry,
            &schema,
            None,
        )
        .unwrap();
        assert!(matches!(
            p_gh.command,
            crate::cli_parser::CliCommand::Unified(UnifiedCommand::App {
                op: AppOp::Fapp(FappCliOp::GithubInit {
                    ref dir,
                    repo: Some(ref r),
                    allow_remix: true,
                    push: true,
                })
            }) if dir == "./zen-timer" && r == "https://github.com/alice/zen-timer"
        ));

        let p_key = parse_args(
            &to_args(&["app", "key-sync", "--direction", "pull"]),
            &registry,
            &schema,
            None,
        )
        .unwrap();
        assert!(matches!(
            p_key.command,
            crate::cli_parser::CliCommand::Unified(UnifiedCommand::App {
                op: AppOp::Fapp(FappCliOp::KeySync { ref direction, .. })
            }) if direction == "pull"
        ));
    }

    #[test]
    fn tree_from_wire_response_verifies_sha256_fail_closed() {
        let html = "<h1>Zen</h1>";
        let ok_tree = MiniAppTreeResponse {
            app_id: "com.fabushi.zen".to_string(),
            rev_id: "rev_1".to_string(),
            tree_sha256: "a".repeat(64),
            manifest_json: Some("{\"id\":\"com.fabushi.zen\"}".to_string()),
            entries: vec![],
            files: vec![MiniAppFileContentDto {
                path: "ui/web/index.html".to_string(),
                sha256: sha256_hex(html.as_bytes()),
                size_bytes: html.len() as u64,
                is_binary: false,
                text_content: Some(html.to_string()),
                base64_content: None,
            }],
        };
        let parsed = tree_from_wire_response(&ok_tree).expect("valid tree");
        assert!(parsed.files.contains_key("manifest.json"));
        assert_eq!(parsed.files["ui/web/index.html"], html.as_bytes());

        let mut bad_tree = ok_tree;
        bad_tree.files[0].sha256 = "0".repeat(64);
        assert!(tree_from_wire_response(&bad_tree).is_err());
    }
}
