//! SQLite persistence (Migration v61) for Fabushi Cloud Content-Addressed MiniApp
//! Repositories, Revisions, Deduplicated Blobs, and Release Channel Pointers (`stable` / `beta`).
//!
//! Enables Desktop, CLI, Mobile (iOS/Android UniFFI, zero `git`), Web, and Chrome MV3 Extension
//! hosts to collaboratively author, diff, non-destructively revert, bump SemVer, preflight,
//! manage release channels (including instant zero-re-review rollback), bind GitHub metadata,
//! and fork/remix MiniApps with strict optimistic concurrency (`expectedParentRevId`).

use std::collections::{BTreeMap, BTreeSet};

use base64::Engine as _;
use chrono::Utc;
use fabushi_harness::apps::{
    AppForkSourceSpec as HarnessForkSourceSpec, AppStoreListingSpec as HarnessStoreListingSpec,
    AppTrustTier as HarnessTrustTier, FabushiAppManifestV1 as HarnessManifest, INTEGRITY_PATH,
    MANIFEST_PATH, MAX_FAPP_FILES, MAX_FAPP_SINGLE_FILE_BYTES, MiniAppFileChangeKind as HarnessChangeKind,
    MiniAppRevisionTree, MiniAppUpgradeDiffReport, RepoError, SIGNATURE_PATH,
    SemVer, SemVerBumpKind as HarnessBumpKind, compute_tree_diff, is_valid_app_id,
    is_valid_app_slug, validate_github_https_repo_url, validate_manifest,
};
use fabushi_proto::miniapp_package_contracts::{
    AppDistributionKind, AppForkSourceSpec, FabushiAppManifestV1,
};
use fabushi_proto::miniapp_repo_contracts::{
    MiniAppBumpVersionRequest, MiniAppBumpVersionResponse, MiniAppChannelUpdateRequest,
    MiniAppChannelUpdateResponse, MiniAppCommitRequest, MiniAppCommitResponse,
    MiniAppDiffResponse, MiniAppFileChangeKind, MiniAppFileContentDto, MiniAppFileDiffDto,
    MiniAppFileUpsertDto, MiniAppForkRequest, MiniAppForkResponse, MiniAppGitHubLinkRequest,
    MiniAppReleaseChannel, MiniAppRepoAuthorKind, MiniAppRepoInfoDto, MiniAppRevertRequest,
    MiniAppRevisionDto, MiniAppRevisionsResponse, MiniAppTreeEntryDto, MiniAppTreeResponse,
    SemVerBumpKind,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::db::ServerDatabase;
use crate::db::fapp_store::{APP_STATUS_PUBLISHED, FappStoreError, ms_to_rfc3339};

/// Maximum encoded base64 length accepted for a single uploaded repository file (32 MiB raw).
const MAX_BASE64_SINGLE_FILE_LEN: usize = (MAX_FAPP_SINGLE_FILE_BYTES / 3 + 2) * 4;
const DEFAULT_REVISIONS_LIMIT: usize = 50;
const MAX_REVISIONS_LIMIT: usize = 200;
const MAX_COMMIT_MESSAGE_BYTES: usize = 4096;
const MAX_BRANCH_NAME_LEN: usize = 64;
const MAX_CHANNEL_REASON_BYTES: usize = 512;

/// Additive SQLite migration v61 creating Cloud MiniApp Repo, Content-Addressed Blobs,
/// Immutable Revision History, and Release Channel Pointer (`stable` / `beta`) `STRICT` tables.
pub const MIGRATION_V61_MINIAPP_REPOS_AND_CHANNELS: &str = r#"
CREATE TABLE IF NOT EXISTS miniapp_repos (
    app_id TEXT PRIMARY KEY,
    slug TEXT NOT NULL,
    owner_user_id INTEGER NOT NULL,
    default_branch TEXT NOT NULL DEFAULT 'main',
    head_rev_id TEXT,
    repository_url TEXT,
    allow_remix INTEGER NOT NULL DEFAULT 0,
    forked_from_json TEXT,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS idx_miniapp_repos_owner
    ON miniapp_repos(owner_user_id, updated_at_ms DESC);

CREATE TABLE IF NOT EXISTS miniapp_blobs (
    sha256 TEXT PRIMARY KEY,
    size_bytes INTEGER NOT NULL,
    is_binary INTEGER NOT NULL DEFAULT 0,
    mime_type TEXT NOT NULL DEFAULT 'application/octet-stream',
    content BLOB NOT NULL,
    created_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS miniapp_revisions (
    rev_id TEXT PRIMARY KEY,
    app_id TEXT NOT NULL,
    parent_rev_id TEXT,
    branch TEXT NOT NULL DEFAULT 'main',
    message TEXT NOT NULL,
    author_kind TEXT NOT NULL DEFAULT 'user',
    tree_json TEXT NOT NULL,
    tree_sha256 TEXT NOT NULL,
    file_count INTEGER NOT NULL DEFAULT 0,
    release_version TEXT,
    release_channel TEXT,
    created_at_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS idx_miniapp_revisions_app_created
    ON miniapp_revisions(app_id, created_at_ms DESC);

CREATE TABLE IF NOT EXISTS miniapp_channel_pointers (
    app_id TEXT NOT NULL,
    channel TEXT NOT NULL,
    version TEXT NOT NULL,
    updated_by_user_id INTEGER NOT NULL,
    reason TEXT,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (app_id, channel)
) STRICT;
CREATE INDEX IF NOT EXISTS idx_miniapp_channel_pointers_app
    ON miniapp_channel_pointers(app_id, updated_at_ms DESC);
"#;

/// Single channel pointer record returned by `GET /api/v1/fabushi/apps/{app_id}/channels`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MiniAppChannelPointerRecord {
    pub channel: MiniAppReleaseChannel,
    pub version: String,
    pub updated_by_user_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub updated_at: String,
}

/// Response body for `GET /api/v1/fabushi/apps/{app_id}/channels`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct MiniAppChannelsResponse {
    pub app_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_stable_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_beta_version: Option<String>,
    #[serde(default)]
    pub channels: Vec<MiniAppChannelPointerRecord>,
    #[serde(default)]
    pub published_versions: Vec<String>,
}

/// Bulk repo & channel metadata projected onto catalog items and `submissions/mine`.
#[derive(Debug, Clone, Default)]
pub struct AppRepoCatalogMetadata {
    pub has_repo_row: bool,
    pub active_stable_version: Option<String>,
    pub active_beta_version: Option<String>,
    pub head_rev_id: Option<String>,
    pub repository_url: Option<String>,
    pub allow_remix: bool,
    pub forked_from: Option<AppForkSourceSpec>,
}

/// Summary row for a cloud-only MiniApp repository owned by a user (not yet submitted to store).
#[derive(Debug, Clone)]
pub struct OwnedDraftRepoSummary {
    pub app_id: String,
    pub slug: String,
    pub head_rev_id: Option<String>,
    pub repository_url: Option<String>,
    pub allow_remix: bool,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub manifest: Option<FabushiAppManifestV1>,
}

#[derive(Debug, Clone)]
struct RepoRow {
    app_id: String,
    slug: String,
    owner_user_id: i64,
    default_branch: String,
    head_rev_id: Option<String>,
    repository_url: Option<String>,
    allow_remix: bool,
    forked_from: Option<AppForkSourceSpec>,
    updated_at_ms: i64,
}

#[derive(Debug, Clone)]
struct RevisionRow {
    rev_id: String,
    app_id: String,
    parent_rev_id: Option<String>,
    branch: String,
    message: String,
    author_kind: MiniAppRepoAuthorKind,
    tree_json: String,
    tree_sha256: String,
    file_count: u32,
    release_version: Option<String>,
    release_channel: Option<MiniAppReleaseChannel>,
    created_at_ms: i64,
}

impl RevisionRow {
    fn to_dto(&self) -> MiniAppRevisionDto {
        MiniAppRevisionDto {
            rev_id: self.rev_id.clone(),
            app_id: self.app_id.clone(),
            parent_rev_id: self.parent_rev_id.clone(),
            branch: self.branch.clone(),
            message: self.message.clone(),
            author_kind: self.author_kind,
            tree_sha256: self.tree_sha256.clone(),
            file_count: self.file_count,
            release_version: self.release_version.clone(),
            release_channel: self.release_channel,
            created_at: ms_to_rfc3339(self.created_at_ms),
        }
    }
}

pub(crate) fn preview_fapp_url(app_id: &str, rev_id: &str) -> String {
    format!("/api/v1/fabushi/apps/{app_id}/repo/preview.zip?rev_id={rev_id}")
}

/// Converts a Layer-1 [`MiniAppUpgradeDiffReport`] into a wire [`MiniAppDiffResponse`].
pub fn harness_diff_to_proto(
    app_id: &str,
    from_rev_id: Option<String>,
    to_rev_id: String,
    report: MiniAppUpgradeDiffReport,
) -> MiniAppDiffResponse {
    let files = report
        .files
        .into_iter()
        .map(|f| MiniAppFileDiffDto {
            path: f.path,
            kind: match f.kind {
                HarnessChangeKind::Added => MiniAppFileChangeKind::Added,
                HarnessChangeKind::Modified => MiniAppFileChangeKind::Modified,
                HarnessChangeKind::Removed => MiniAppFileChangeKind::Removed,
            },
            old_sha256: f.old_sha256,
            new_sha256: f.new_sha256,
            is_binary: f.is_binary,
            unified_diff: f.unified_diff,
            lines_added: f.lines_added,
            lines_removed: f.lines_removed,
        })
        .collect();

    let (added_capabilities, removed_capabilities, added_hosts, requires_permission_approval) =
        match report.permission_diff {
            Some(diff) => {
                let mut added: BTreeSet<String> = BTreeSet::new();
                for c in diff.added_required {
                    added.insert(c);
                }
                for c in diff.added_optional {
                    added.insert(c);
                }
                (
                    added.into_iter().collect(),
                    diff.removed_capabilities,
                    diff.added_hosts,
                    diff.requires_user_approval,
                )
            }
            None => (Vec::new(), Vec::new(), Vec::new(), false),
        };

    MiniAppDiffResponse {
        app_id: app_id.to_string(),
        from_rev_id,
        to_rev_id,
        files,
        total_added: report.total_lines_added,
        total_removed: report.total_lines_removed,
        added_capabilities,
        removed_capabilities,
        added_hosts,
        requires_permission_approval,
        suggested_release_notes: report.suggested_release_notes,
    }
}

fn map_repo_err(err: RepoError) -> FappStoreError {
    match err {
        RepoError::Package(fabushi_harness::apps::PackageError::SingleFileTooLarge { .. })
        | RepoError::Package(fabushi_harness::apps::PackageError::TotalUncompressedTooLarge { .. })
        | RepoError::Package(fabushi_harness::apps::PackageError::TooManyFiles { .. }) => {
            FappStoreError::QuotaExceeded(err.to_string())
        }
        other => FappStoreError::InvalidArgument(other.to_string()),
    }
}

fn normalize_opt_str(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn validate_branch_name(raw: Option<&str>) -> Result<String, FappStoreError> {
    let branch = raw.map(str::trim).filter(|s| !s.is_empty()).unwrap_or("main");
    if branch.len() > MAX_BRANCH_NAME_LEN
        || branch.contains("..")
        || branch.starts_with('/')
        || branch.ends_with('/')
        || branch.starts_with('-')
        || !branch
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'/' | b'.'))
    {
        return Err(FappStoreError::InvalidArgument(format!(
            "invalid branch name `{branch}`"
        )));
    }
    Ok(branch.to_string())
}

fn validate_commit_message(raw: &str) -> Result<String, FappStoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(FappStoreError::InvalidArgument(
            "commit message cannot be empty".to_string(),
        ));
    }
    if trimmed.len() > MAX_COMMIT_MESSAGE_BYTES {
        return Err(FappStoreError::InvalidArgument(format!(
            "commit message exceeds {MAX_COMMIT_MESSAGE_BYTES} byte limit"
        )));
    }
    if trimmed.chars().any(|c| c == '\0') {
        return Err(FappStoreError::InvalidArgument(
            "commit message cannot contain NUL bytes".to_string(),
        ));
    }
    Ok(trimmed.to_string())
}

fn decode_commit_upserts(
    upserts: &[MiniAppFileUpsertDto],
    deletes: &[String],
) -> Result<Vec<(String, Vec<u8>)>, FappStoreError> {
    if upserts.len() > MAX_FAPP_FILES || deletes.len() > MAX_FAPP_FILES {
        return Err(FappStoreError::QuotaExceeded(format!(
            "commit touches more than {MAX_FAPP_FILES} files"
        )));
    }
    let mut out = Vec::with_capacity(upserts.len());
    for item in upserts {
        if item.path.trim().is_empty() {
            return Err(FappStoreError::InvalidArgument(
                "file path cannot be empty".to_string(),
            ));
        }
        let bytes = match (&item.text_content, &item.base64_content) {
            (Some(_), Some(_)) => {
                return Err(FappStoreError::InvalidArgument(format!(
                    "file `{}` cannot specify both textContent and base64Content",
                    item.path
                )));
            }
            (Some(text), None) => {
                if text.len() > MAX_FAPP_SINGLE_FILE_BYTES {
                    return Err(FappStoreError::QuotaExceeded(format!(
                        "file `{}` exceeds {} byte single-file limit",
                        item.path, MAX_FAPP_SINGLE_FILE_BYTES
                    )));
                }
                text.as_bytes().to_vec()
            }
            (None, Some(b64)) => {
                let clean = b64.trim();
                if clean.len() > MAX_BASE64_SINGLE_FILE_LEN {
                    return Err(FappStoreError::QuotaExceeded(format!(
                        "encoded file `{}` exceeds {} byte single-file limit",
                        item.path, MAX_FAPP_SINGLE_FILE_BYTES
                    )));
                }
                let decoded = base64::engine::general_purpose::STANDARD
                    .decode(clean)
                    .map_err(|e| {
                        FappStoreError::InvalidArgument(format!(
                            "invalid base64Content for `{}`: {e}",
                            item.path
                        ))
                    })?;
                if decoded.len() > MAX_FAPP_SINGLE_FILE_BYTES {
                    return Err(FappStoreError::QuotaExceeded(format!(
                        "decoded file `{}` exceeds {} byte single-file limit",
                        item.path, MAX_FAPP_SINGLE_FILE_BYTES
                    )));
                }
                decoded
            }
            (None, None) => {
                return Err(FappStoreError::InvalidArgument(format!(
                    "file `{}` must include either textContent or base64Content",
                    item.path
                )));
            }
        };
        out.push((item.path.clone(), bytes));
    }
    Ok(out)
}

fn parse_forked_from_json(raw: Option<String>) -> Option<AppForkSourceSpec> {
    raw.as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| serde_json::from_str::<AppForkSourceSpec>(s).ok())
}

fn convert_harness_fork_source(src: &HarnessForkSourceSpec) -> AppForkSourceSpec {
    AppForkSourceSpec {
        app_id: src.app_id.clone(),
        version: src.version.clone(),
        author_name: src.author_name.clone(),
    }
}

fn row_to_repo(row: &rusqlite::Row<'_>) -> rusqlite::Result<RepoRow> {
    let forked_json: Option<String> = row.get(7)?;
    Ok(RepoRow {
        app_id: row.get(0)?,
        slug: row.get(1)?,
        owner_user_id: row.get(2)?,
        default_branch: row.get(3)?,
        head_rev_id: row.get(4)?,
        repository_url: row.get(5)?,
        allow_remix: row.get::<_, i64>(6)? != 0,
        forked_from: parse_forked_from_json(forked_json),
        updated_at_ms: row.get(9)?,
    })
}

fn row_to_revision(row: &rusqlite::Row<'_>) -> rusqlite::Result<RevisionRow> {
    let author_raw: String = row.get(5)?;
    let channel_raw: Option<String> = row.get(10)?;
    Ok(RevisionRow {
        rev_id: row.get(0)?,
        app_id: row.get(1)?,
        parent_rev_id: row.get(2)?,
        branch: row.get(3)?,
        message: row.get(4)?,
        author_kind: author_raw.parse().unwrap_or(MiniAppRepoAuthorKind::User),
        tree_json: row.get(6)?,
        tree_sha256: row.get(7)?,
        file_count: row.get::<_, i64>(8)?.max(0) as u32,
        release_version: row.get(9)?,
        release_channel: channel_raw.and_then(|s| s.parse().ok()),
        created_at_ms: row.get(11)?,
    })
}

fn fetch_repo_row_conn(conn: &Connection, app_id: &str) -> Result<Option<RepoRow>, FappStoreError> {
    conn.query_row(
        "SELECT app_id, slug, owner_user_id, default_branch, head_rev_id, repository_url,
                allow_remix, forked_from_json, created_at_ms, updated_at_ms
         FROM miniapp_repos
         WHERE app_id = ?1",
        params![app_id],
        row_to_repo,
    )
    .optional()
    .map_err(FappStoreError::from)
}

fn fetch_revision_row_conn(
    conn: &Connection,
    app_id: &str,
    rev_id: &str,
) -> Result<Option<RevisionRow>, FappStoreError> {
    conn.query_row(
        "SELECT rev_id, app_id, parent_rev_id, branch, message, author_kind,
                tree_json, tree_sha256, file_count, release_version, release_channel, created_at_ms
         FROM miniapp_revisions
         WHERE app_id = ?1 AND rev_id = ?2",
        params![app_id, rev_id],
        row_to_revision,
    )
    .optional()
    .map_err(FappStoreError::from)
}

fn build_repo_info_conn(
    conn: &Connection,
    repo: &RepoRow,
) -> Result<MiniAppRepoInfoDto, FappStoreError> {
    let revision_count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM miniapp_revisions WHERE app_id = ?1",
        params![&repo.app_id],
        |row| row.get(0),
    )?;
    let (active_stable_version, active_beta_version) =
        resolve_effective_channel_versions_conn(conn, &repo.app_id)?;
    Ok(MiniAppRepoInfoDto {
        app_id: repo.app_id.clone(),
        slug: repo.slug.clone(),
        owner_user_id: repo.owner_user_id,
        default_branch: repo.default_branch.clone(),
        head_rev_id: repo.head_rev_id.clone(),
        active_stable_version,
        active_beta_version,
        repository_url: repo.repository_url.clone(),
        allow_remix: repo.allow_remix,
        forked_from: repo.forked_from.clone(),
        revision_count: revision_count.max(0) as u64,
        updated_at: ms_to_rfc3339(repo.updated_at_ms),
    })
}

fn list_published_versions_desc_conn(
    conn: &Connection,
    app_id: &str,
) -> Result<Vec<String>, FappStoreError> {
    let mut stmt = conn.prepare_cached(
        "SELECT version, published_at_ms FROM fapp_packages
         WHERE app_id = ?1 AND status = 'published'",
    )?;
    let mut rows: Vec<(String, i64)> = stmt
        .query_map(params![app_id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    rows.sort_by(|a, b| {
        let va = SemVer::parse(&a.0);
        let vb = SemVer::parse(&b.0);
        vb.cmp(&va)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| b.0.cmp(&a.0))
    });
    Ok(rows.into_iter().map(|(v, _)| v).collect())
}

fn resolve_effective_channel_versions_conn(
    conn: &Connection,
    app_id: &str,
) -> Result<(Option<String>, Option<String>), FappStoreError> {
    let published = list_published_versions_desc_conn(conn, app_id)?;
    let mut stable_ptr: Option<String> = None;
    let mut beta_ptr: Option<String> = None;
    let mut stmt = conn.prepare_cached(
        "SELECT channel, version FROM miniapp_channel_pointers WHERE app_id = ?1",
    )?;
    let ptrs = stmt
        .query_map(params![app_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for (ch, ver) in ptrs {
        if !published.iter().any(|p| p == &ver) {
            continue;
        }
        match ch.as_str() {
            "stable" => stable_ptr = Some(ver),
            "beta" => beta_ptr = Some(ver),
            _ => {}
        }
    }
    let effective_stable = stable_ptr.or_else(|| published.first().cloned());
    Ok((effective_stable, beta_ptr))
}

fn app_is_published_non_quarantined_conn(
    conn: &Connection,
    app_id: &str,
) -> Result<bool, FappStoreError> {
    let quarantined: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM fapp_packages WHERE app_id = ?1 AND status = 'quarantined')",
        params![app_id],
        |r| r.get::<_, i64>(0),
    )? != 0;
    if quarantined {
        return Ok(false);
    }
    let published: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM fapp_packages WHERE app_id = ?1 AND status = 'published')",
        params![app_id],
        |r| r.get::<_, i64>(0),
    )? != 0;
    Ok(published)
}

fn fetch_latest_fapp_package_for_hydration_conn(
    conn: &Connection,
    app_id: &str,
    published_only: bool,
) -> Result<Option<(String, String, i64, String, Vec<u8>)>, FappStoreError> {
    let sql = if published_only {
        "SELECT version, slug, publisher_user_id, status, package_bytes, published_at_ms
         FROM fapp_packages
         WHERE app_id = ?1 AND distribution_kind = 'fappBundle' AND status = 'published'
           AND LENGTH(package_bytes) > 0"
    } else {
        "SELECT version, slug, publisher_user_id, status, package_bytes, published_at_ms
         FROM fapp_packages
         WHERE app_id = ?1 AND distribution_kind = 'fappBundle'
           AND LENGTH(package_bytes) > 0"
    };
    let mut stmt = conn.prepare(sql)?;
    let mut rows: Vec<(String, String, i64, String, Vec<u8>, i64)> = stmt
        .query_map(params![app_id], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    if rows.is_empty() {
        return Ok(None);
    }
    rows.sort_by(|a, b| {
        let a_pub = a.3 == APP_STATUS_PUBLISHED;
        let b_pub = b.3 == APP_STATUS_PUBLISHED;
        b_pub
            .cmp(&a_pub)
            .then_with(|| SemVer::parse(&b.0).cmp(&SemVer::parse(&a.0)))
            .then_with(|| b.5.cmp(&a.5))
    });
    let (version, slug, owner_uid, status, bytes, _) = rows.remove(0);
    Ok(Some((version, slug, owner_uid, status, bytes)))
}

fn fetch_fapp_package_bytes_by_version_conn(
    conn: &Connection,
    app_id: &str,
    version: &str,
) -> Result<Option<Vec<u8>>, FappStoreError> {
    let opt: Option<Vec<u8>> = conn
        .query_row(
            "SELECT package_bytes FROM fapp_packages
             WHERE app_id = ?1 AND version = ?2
               AND distribution_kind = 'fappBundle' AND LENGTH(package_bytes) > 0",
            params![app_id, version],
            |r| r.get(0),
        )
        .optional()?;
    Ok(opt)
}

fn persist_tree_blobs_and_entries_conn(
    conn: &Connection,
    tree: &MiniAppRevisionTree,
    now_ms: i64,
) -> Result<(Vec<MiniAppTreeEntryDto>, String, String), FappStoreError> {
    let entries_raw = tree.entries();
    let mut dto_entries = Vec::with_capacity(entries_raw.len());
    for entry in entries_raw {
        if entry.bytes.len() > MAX_FAPP_SINGLE_FILE_BYTES {
            return Err(FappStoreError::QuotaExceeded(format!(
                "file `{}` exceeds {} byte limit",
                entry.path, MAX_FAPP_SINGLE_FILE_BYTES
            )));
        }
        conn.execute(
            "INSERT OR IGNORE INTO miniapp_blobs (
                sha256, size_bytes, is_binary, mime_type, content, created_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                &entry.sha256,
                entry.bytes.len() as i64,
                i64::from(entry.is_binary),
                &entry.mime_type,
                entry.bytes.as_slice(),
                now_ms,
            ],
        )?;
        dto_entries.push(MiniAppTreeEntryDto {
            path: entry.path,
            sha256: entry.sha256,
            size_bytes: entry.bytes.len() as u64,
            mime_type: entry.mime_type,
            is_binary: entry.is_binary,
        });
    }
    let tree_json = serde_json::to_string(&dto_entries)
        .map_err(|e| FappStoreError::Database(format!("failed serializing tree_json: {e}")))?;
    let tree_sha256 = tree.tree_sha256();
    Ok((dto_entries, tree_json, tree_sha256))
}

fn load_tree_from_revision_conn(
    conn: &Connection,
    rev: &RevisionRow,
) -> Result<(Vec<MiniAppTreeEntryDto>, MiniAppRevisionTree), FappStoreError> {
    let entries: Vec<MiniAppTreeEntryDto> = serde_json::from_str(&rev.tree_json)
        .map_err(|e| FappStoreError::Database(format!("corrupt tree_json in {}: {e}", rev.rev_id)))?;
    let mut files = BTreeMap::new();
    for entry in &entries {
        let content: Vec<u8> = conn
            .query_row(
                "SELECT content FROM miniapp_blobs WHERE sha256 = ?1",
                params![&entry.sha256],
                |r| r.get(0),
            )
            .optional()?
            .ok_or_else(|| {
                FappStoreError::Database(format!(
                    "missing content blob `{}` referenced by revision `{}`",
                    entry.sha256, rev.rev_id
                ))
            })?;
        files.insert(entry.path.clone(), content);
    }
    let tree = MiniAppRevisionTree::new(files).map_err(map_repo_err)?;
    Ok((entries, tree))
}

/// Lazily hydrates a `miniapp_repos` + initial `miniapp_revisions` entry from the latest
/// `.fapp` archive in `fapp_packages` if no repo row exists yet.
fn try_hydrate_repo_in_tx(
    conn: &Connection,
    app_id: &str,
    actor_user_id: Option<i64>,
    is_admin: bool,
) -> Result<Option<RepoRow>, FappStoreError> {
    if let Some(existing) = fetch_repo_row_conn(conn, app_id)? {
        return Ok(Some(existing));
    }
    let Some((version, pkg_slug, owner_uid, status, package_bytes)) =
        fetch_latest_fapp_package_for_hydration_conn(conn, app_id, false)?
    else {
        return Ok(None);
    };

    let tree = MiniAppRevisionTree::from_fapp_bytes(&package_bytes).map_err(map_repo_err)?;
    let manifest = tree.manifest().map_err(map_repo_err)?;
    let listing_allow_remix = manifest.listing.as_ref().is_some_and(|l| l.allow_remix);
    let is_owner = actor_user_id.is_some_and(|uid| uid == owner_uid && owner_uid > 0);
    let can_public_read = listing_allow_remix && status == APP_STATUS_PUBLISHED;
    if !is_owner && !is_admin && !can_public_read {
        return Err(FappStoreError::Forbidden(format!(
            "repository for `{app_id}` is private to its owner"
        )));
    }

    let now_ms = Utc::now().timestamp_millis();
    let rev_id = format!("rev_{}", Uuid::new_v4().simple());
    let (entries, tree_json, tree_sha256) = persist_tree_blobs_and_entries_conn(conn, &tree, now_ms)?;
    let repository_url = manifest
        .listing
        .as_ref()
        .and_then(|l| l.repository_url.as_deref())
        .and_then(|u| validate_github_https_repo_url(u).ok());
    let forked_from = manifest
        .listing
        .as_ref()
        .and_then(|l| l.forked_from.as_ref())
        .map(convert_harness_fork_source);
    let forked_from_json = forked_from
        .as_ref()
        .and_then(|f| serde_json::to_string(f).ok());
    let slug = if is_valid_app_slug(&manifest.slug) {
        manifest.slug.clone()
    } else {
        pkg_slug
    };
    let release_channel = (status == APP_STATUS_PUBLISHED).then_some("stable");

    conn.execute(
        "INSERT INTO miniapp_repos (
            app_id, slug, owner_user_id, default_branch, head_rev_id, repository_url,
            allow_remix, forked_from_json, created_at_ms, updated_at_ms
         ) VALUES (?1, ?2, ?3, 'main', ?4, ?5, ?6, ?7, ?8, ?8)",
        params![
            app_id,
            &slug,
            owner_uid,
            &rev_id,
            repository_url.as_deref(),
            i64::from(listing_allow_remix),
            forked_from_json.as_deref(),
            now_ms,
        ],
    )?;
    conn.execute(
        "INSERT INTO miniapp_revisions (
            rev_id, app_id, parent_rev_id, branch, message, author_kind,
            tree_json, tree_sha256, file_count, release_version, release_channel, created_at_ms
         ) VALUES (?1, ?2, NULL, 'main', ?3, 'system', ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            &rev_id,
            app_id,
            format!("Hydrated initial revision from published v{version}"),
            &tree_json,
            &tree_sha256,
            entries.len() as i64,
            &version,
            release_channel,
            now_ms,
        ],
    )?;

    Ok(Some(RepoRow {
        app_id: app_id.to_string(),
        slug,
        owner_user_id: owner_uid,
        default_branch: "main".to_string(),
        head_rev_id: Some(rev_id),
        repository_url,
        allow_remix: listing_allow_remix,
        forked_from,
        updated_at_ms: now_ms,
    }))
}

fn enforce_repo_read_access_conn(
    conn: &Connection,
    repo: &RepoRow,
    actor_user_id: Option<i64>,
    is_admin: bool,
) -> Result<(), FappStoreError> {
    if is_admin {
        return Ok(());
    }
    if actor_user_id.is_some_and(|uid| uid == repo.owner_user_id && repo.owner_user_id > 0) {
        return Ok(());
    }
    if repo.allow_remix && app_is_published_non_quarantined_conn(conn, &repo.app_id)? {
        return Ok(());
    }
    Err(FappStoreError::Forbidden(format!(
        "repository `{}` is private; only the owner or published allowRemix apps can be read",
        repo.app_id
    )))
}

fn enforce_repo_write_access(
    repo: &RepoRow,
    actor_user_id: i64,
    is_admin: bool,
) -> Result<(), FappStoreError> {
    if is_admin || (repo.owner_user_id > 0 && repo.owner_user_id == actor_user_id) {
        return Ok(());
    }
    Err(FappStoreError::Forbidden(format!(
        "only the owner or a server administrator may modify repository `{}`",
        repo.app_id
    )))
}

fn resolve_diff_ref_tree_conn(
    conn: &Connection,
    app_id: &str,
    ref_str: &str,
) -> Result<(String, Option<String>, MiniAppRevisionTree), FappStoreError> {
    if let Some(rev) = fetch_revision_row_conn(conn, app_id, ref_str)? {
        let (_, tree) = load_tree_from_revision_conn(conn, &rev)?;
        return Ok((rev.rev_id, rev.parent_rev_id, tree));
    }
    if SemVer::parse(ref_str).is_some() {
        let rev_by_ver: Option<RevisionRow> = conn
            .query_row(
                "SELECT rev_id, app_id, parent_rev_id, branch, message, author_kind,
                        tree_json, tree_sha256, file_count, release_version, release_channel, created_at_ms
                 FROM miniapp_revisions
                 WHERE app_id = ?1 AND release_version = ?2
                 ORDER BY created_at_ms DESC, rowid DESC
                 LIMIT 1",
                params![app_id, ref_str],
                row_to_revision,
            )
            .optional()?;
        if let Some(rev) = rev_by_ver {
            let (_, tree) = load_tree_from_revision_conn(conn, &rev)?;
            return Ok((rev.rev_id, rev.parent_rev_id, tree));
        }
        if let Some(pkg_bytes) = fetch_fapp_package_bytes_by_version_conn(conn, app_id, ref_str)? {
            let tree = MiniAppRevisionTree::from_fapp_bytes(&pkg_bytes).map_err(map_repo_err)?;
            return Ok((format!("v{ref_str}"), None, tree));
        }
    }
    Err(FappStoreError::NotFound(format!(
        "revision or version `{ref_str}` not found for app `{app_id}`"
    )))
}

impl ServerDatabase {
    /// Bulk-loads repo metadata & channel pointers across all apps for catalog & submissions views.
    pub fn get_app_repo_catalog_metadata_map(
        &self,
    ) -> Result<BTreeMap<String, AppRepoCatalogMetadata>, FappStoreError> {
        let mut outcome: Result<BTreeMap<String, AppRepoCatalogMetadata>, FappStoreError> =
            Err(FappStoreError::Database("query did not run".into()));
        let db_res = self.pool.with_reader(|conn| {
            let mut map: BTreeMap<String, AppRepoCatalogMetadata> = BTreeMap::new();
            let repo_res = (|| -> Result<(), FappStoreError> {
                let mut stmt = conn.prepare_cached(
                    "SELECT app_id, head_rev_id, repository_url, allow_remix, forked_from_json
                     FROM miniapp_repos",
                )?;
                let rows = stmt
                    .query_map([], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, Option<String>>(1)?,
                            r.get::<_, Option<String>>(2)?,
                            r.get::<_, i64>(3)? != 0,
                            r.get::<_, Option<String>>(4)?,
                        ))
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                for (app_id, head_rev_id, repository_url, allow_remix, forked_json) in rows {
                    let entry = map.entry(app_id).or_default();
                    entry.has_repo_row = true;
                    entry.head_rev_id = head_rev_id;
                    entry.repository_url = repository_url;
                    entry.allow_remix = allow_remix;
                    entry.forked_from = parse_forked_from_json(forked_json);
                }

                let mut ch_stmt = conn.prepare_cached(
                    "SELECT app_id, channel, version FROM miniapp_channel_pointers",
                )?;
                let ch_rows = ch_stmt
                    .query_map([], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                        ))
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                for (app_id, channel, version) in ch_rows {
                    let entry = map.entry(app_id).or_default();
                    match channel.as_str() {
                        "stable" => entry.active_stable_version = Some(version),
                        "beta" => entry.active_beta_version = Some(version),
                        _ => {}
                    }
                }
                Ok(())
            })();
            outcome = repo_res.map(|()| map);
            Ok(())
        });
        if let Err(e) = db_res {
            return Err(FappStoreError::Database(e.to_string()));
        }
        outcome
    }

    /// Loads repo metadata & channel pointers for a single `app_id`.
    pub fn get_app_repo_catalog_metadata(
        &self,
        app_id: &str,
    ) -> Result<AppRepoCatalogMetadata, FappStoreError> {
        let mut outcome: Result<AppRepoCatalogMetadata, FappStoreError> =
            Err(FappStoreError::Database("query did not run".into()));
        let db_res = self.pool.with_reader(|conn| {
            let res = (|| -> Result<AppRepoCatalogMetadata, FappStoreError> {
                let mut meta = AppRepoCatalogMetadata::default();
                if let Some(repo) = fetch_repo_row_conn(conn, app_id)? {
                    meta.has_repo_row = true;
                    meta.head_rev_id = repo.head_rev_id;
                    meta.repository_url = repo.repository_url;
                    meta.allow_remix = repo.allow_remix;
                    meta.forked_from = repo.forked_from;
                }
                let mut stmt = conn.prepare_cached(
                    "SELECT channel, version FROM miniapp_channel_pointers WHERE app_id = ?1",
                )?;
                let rows = stmt
                    .query_map(params![app_id], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                for (ch, ver) in rows {
                    match ch.as_str() {
                        "stable" => meta.active_stable_version = Some(ver),
                        "beta" => meta.active_beta_version = Some(ver),
                        _ => {}
                    }
                }
                Ok(meta)
            })();
            outcome = res;
            Ok(())
        });
        if let Err(e) = db_res {
            return Err(FappStoreError::Database(e.to_string()));
        }
        outcome
    }

    /// Lists cloud-only MiniApp repositories owned by `user_id` that do not yet have any
    /// `fapp_packages` submission row (e.g., freshly forked or cloud-authored drafts).
    pub fn list_owned_draft_repos(
        &self,
        user_id: i64,
    ) -> Result<Vec<OwnedDraftRepoSummary>, FappStoreError> {
        let mut outcome: Result<Vec<OwnedDraftRepoSummary>, FappStoreError> =
            Err(FappStoreError::Database("query did not run".into()));
        let db_res = self.pool.with_reader(|conn| {
            let res = (|| -> Result<Vec<OwnedDraftRepoSummary>, FappStoreError> {
                let mut stmt = conn.prepare_cached(
                    "SELECT r.app_id, r.slug, r.head_rev_id, r.repository_url, r.allow_remix,
                            r.created_at_ms, r.updated_at_ms
                     FROM miniapp_repos r
                     WHERE r.owner_user_id = ?1
                       AND NOT EXISTS (
                           SELECT 1 FROM fapp_packages p WHERE p.app_id = r.app_id
                       )
                     ORDER BY r.updated_at_ms DESC",
                )?;
                let rows = stmt
                    .query_map(params![user_id], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, Option<String>>(2)?,
                            r.get::<_, Option<String>>(3)?,
                            r.get::<_, i64>(4)? != 0,
                            r.get::<_, i64>(5)?,
                            r.get::<_, i64>(6)?,
                        ))
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                let mut out = Vec::with_capacity(rows.len());
                for (
                    app_id,
                    slug,
                    head_rev_id,
                    repository_url,
                    allow_remix,
                    created_at_ms,
                    updated_at_ms,
                ) in rows
                {
                    let manifest = head_rev_id
                        .as_deref()
                        .and_then(|rev| fetch_revision_row_conn(conn, &app_id, rev).ok().flatten())
                        .and_then(|rev| load_tree_from_revision_conn(conn, &rev).ok())
                        .and_then(|(_, tree)| tree.files.get(MANIFEST_PATH).cloned())
                        .and_then(|bytes| serde_json::from_slice::<FabushiAppManifestV1>(&bytes).ok());
                    out.push(OwnedDraftRepoSummary {
                        app_id,
                        slug,
                        head_rev_id,
                        repository_url,
                        allow_remix,
                        created_at_ms,
                        updated_at_ms,
                        manifest,
                    });
                }
                Ok(out)
            })();
            outcome = res;
            Ok(())
        });
        if let Err(e) = db_res {
            return Err(FappStoreError::Database(e.to_string()));
        }
        outcome
    }

    /// Reads the current `head_rev_id` of `app_id` (best-effort helper for 409 conflict responses).
    pub fn get_miniapp_repo_head_rev_id(&self, app_id: &str) -> Option<String> {
        self.pool
            .with_reader(|conn| {
                conn.query_row(
                    "SELECT head_rev_id FROM miniapp_repos WHERE app_id = ?1",
                    params![app_id],
                    |r| r.get::<_, Option<String>>(0),
                )
                .optional()
                .map_err(|e| fabushi_core::error::TelegramError::Database(e.to_string()))
            })
            .ok()
            .flatten()
            .flatten()
    }

    /// Fetches (and lazily auto-hydrates from latest published `.fapp` when absent) repo metadata.
    pub fn get_or_hydrate_miniapp_repo(
        &self,
        app_id: &str,
        actor_user_id: Option<i64>,
        is_admin: bool,
    ) -> Result<MiniAppRepoInfoDto, FappStoreError> {
        if !is_valid_app_id(app_id) {
            return Err(FappStoreError::InvalidArgument(format!(
                "invalid appId `{app_id}`"
            )));
        }
        let mut outcome: Result<MiniAppRepoInfoDto, FappStoreError> =
            Err(FappStoreError::Database("transaction did not run".into()));
        let db_res = self.pool.with_conn(|conn| {
            let tx = match conn.transaction_with_behavior(TransactionBehavior::Immediate) {
                Ok(tx) => tx,
                Err(e) => {
                    outcome = Err(FappStoreError::from(e));
                    return Ok(());
                }
            };
            let res = (|| -> Result<MiniAppRepoInfoDto, FappStoreError> {
                let Some(repo) = try_hydrate_repo_in_tx(&tx, app_id, actor_user_id, is_admin)?
                else {
                    return Err(FappStoreError::NotFound(format!(
                        "MiniApp repository `{app_id}` not found"
                    )));
                };
                enforce_repo_read_access_conn(&tx, &repo, actor_user_id, is_admin)?;
                build_repo_info_conn(&tx, &repo)
            })();
            match res {
                Ok(info) => match tx.commit() {
                    Ok(()) => outcome = Ok(info),
                    Err(e) => outcome = Err(FappStoreError::from(e)),
                },
                Err(e) => outcome = Err(e),
            }
            Ok(())
        });
        if let Err(e) = db_res {
            return Err(FappStoreError::Database(e.to_string()));
        }
        outcome
    }

    /// Lists revisions for `app_id` ordered newest-first (`created_at_ms DESC, rowid DESC`).
    pub fn list_miniapp_revisions(
        &self,
        app_id: &str,
        actor_user_id: Option<i64>,
        is_admin: bool,
        branch: Option<&str>,
        limit: Option<usize>,
    ) -> Result<MiniAppRevisionsResponse, FappStoreError> {
        let info = self.get_or_hydrate_miniapp_repo(app_id, actor_user_id, is_admin)?;
        let capped_limit = limit
            .unwrap_or(DEFAULT_REVISIONS_LIMIT)
            .clamp(1, MAX_REVISIONS_LIMIT) as i64;
        let branch_filter = normalize_opt_str(branch);

        let mut outcome: Result<MiniAppRevisionsResponse, FappStoreError> =
            Err(FappStoreError::Database("query did not run".into()));
        let db_res = self.pool.with_reader(|conn| {
            let res = (|| -> Result<MiniAppRevisionsResponse, FappStoreError> {
                let revisions = if let Some(ref br) = branch_filter {
                    let mut stmt = conn.prepare_cached(
                        "SELECT rev_id, app_id, parent_rev_id, branch, message, author_kind,
                                tree_json, tree_sha256, file_count, release_version, release_channel, created_at_ms
                         FROM miniapp_revisions
                         WHERE app_id = ?1 AND branch = ?2
                         ORDER BY created_at_ms DESC, rowid DESC
                         LIMIT ?3",
                    )?;
                    let rows = stmt
                        .query_map(params![app_id, br, capped_limit], row_to_revision)?
                        .collect::<Result<Vec<_>, _>>()?;
                    rows.into_iter().map(|r| r.to_dto()).collect()
                } else {
                    let mut stmt = conn.prepare_cached(
                        "SELECT rev_id, app_id, parent_rev_id, branch, message, author_kind,
                                tree_json, tree_sha256, file_count, release_version, release_channel, created_at_ms
                         FROM miniapp_revisions
                         WHERE app_id = ?1
                         ORDER BY created_at_ms DESC, rowid DESC
                         LIMIT ?2",
                    )?;
                    let rows = stmt
                        .query_map(params![app_id, capped_limit], row_to_revision)?
                        .collect::<Result<Vec<_>, _>>()?;
                    rows.into_iter().map(|r| r.to_dto()).collect()
                };
                Ok(MiniAppRevisionsResponse {
                    app_id: info.app_id.clone(),
                    head_rev_id: info.head_rev_id.clone(),
                    revisions,
                })
            })();
            outcome = res;
            Ok(())
        });
        if let Err(e) = db_res {
            return Err(FappStoreError::Database(e.to_string()));
        }
        outcome
    }

    /// Loads a full [`MiniAppRevisionTree`] for `rev_id` (or `head_rev_id`), enforcing access control.
    pub fn load_miniapp_revision_tree(
        &self,
        app_id: &str,
        rev_id: Option<&str>,
        actor_user_id: Option<i64>,
        is_admin: bool,
        require_owner: bool,
    ) -> Result<(MiniAppRepoInfoDto, String, Vec<MiniAppTreeEntryDto>, MiniAppRevisionTree), FappStoreError> {
        let info = self.get_or_hydrate_miniapp_repo(app_id, actor_user_id, is_admin)?;
        if require_owner {
            let is_owner =
                actor_user_id.is_some_and(|uid| uid == info.owner_user_id && info.owner_user_id > 0);
            if !is_owner && !is_admin {
                return Err(FappStoreError::Forbidden(format!(
                    "only the owner or an administrator may access draft operations on `{app_id}`"
                )));
            }
        }
        let target_rev_id = normalize_opt_str(rev_id)
            .or_else(|| info.head_rev_id.clone())
            .ok_or_else(|| {
                FappStoreError::NotFound(format!("repository `{app_id}` has no revisions yet"))
            })?;

        let mut outcome: Result<(Vec<MiniAppTreeEntryDto>, MiniAppRevisionTree), FappStoreError> =
            Err(FappStoreError::Database("query did not run".into()));
        let db_res = self.pool.with_reader(|conn| {
            let res = (|| -> Result<(Vec<MiniAppTreeEntryDto>, MiniAppRevisionTree), FappStoreError> {
                let Some(rev) = fetch_revision_row_conn(conn, app_id, &target_rev_id)? else {
                    return Err(FappStoreError::NotFound(format!(
                        "revision `{target_rev_id}` not found for app `{app_id}`"
                    )));
                };
                load_tree_from_revision_conn(conn, &rev)
            })();
            outcome = res;
            Ok(())
        });
        if let Err(e) = db_res {
            return Err(FappStoreError::Database(e.to_string()));
        }
        let (entries, tree) = outcome?;
        Ok((info, target_rev_id, entries, tree))
    }

    /// Returns the wire [`MiniAppTreeResponse`] (entries + optional file contents) for a revision.
    pub fn get_miniapp_tree_response(
        &self,
        app_id: &str,
        rev_id: Option<&str>,
        include_content: bool,
        actor_user_id: Option<i64>,
        is_admin: bool,
    ) -> Result<MiniAppTreeResponse, FappStoreError> {
        let (_info, resolved_rev_id, entries, tree) =
            self.load_miniapp_revision_tree(app_id, rev_id, actor_user_id, is_admin, false)?;
        let manifest_json = tree
            .files
            .get(MANIFEST_PATH)
            .and_then(|b| std::str::from_utf8(b).ok())
            .map(ToOwned::to_owned);
        let files = if include_content {
            entries
                .iter()
                .filter_map(|entry| {
                    let bytes = tree.files.get(&entry.path)?;
                    let (text_content, base64_content) = if entry.is_binary {
                        (
                            None,
                            Some(base64::engine::general_purpose::STANDARD.encode(bytes)),
                        )
                    } else {
                        match std::str::from_utf8(bytes) {
                            Ok(s) => (Some(s.to_string()), None),
                            Err(_) => (
                                None,
                                Some(base64::engine::general_purpose::STANDARD.encode(bytes)),
                            ),
                        }
                    };
                    Some(MiniAppFileContentDto {
                        path: entry.path.clone(),
                        sha256: entry.sha256.clone(),
                        size_bytes: entry.size_bytes,
                        is_binary: entry.is_binary,
                        text_content,
                        base64_content,
                    })
                })
                .collect()
        } else {
            Vec::new()
        };

        Ok(MiniAppTreeResponse {
            app_id: app_id.to_string(),
            rev_id: resolved_rev_id,
            tree_sha256: tree.tree_sha256(),
            manifest_json,
            entries,
            files,
        })
    }

    /// Computes a full file + permission diff between two revisions or published SemVer versions.
    pub fn diff_miniapp_revisions(
        &self,
        app_id: &str,
        from_ref: Option<&str>,
        to_ref: Option<&str>,
        actor_user_id: Option<i64>,
        is_admin: bool,
    ) -> Result<MiniAppDiffResponse, FappStoreError> {
        let info = self.get_or_hydrate_miniapp_repo(app_id, actor_user_id, is_admin)?;
        let target_to_ref = normalize_opt_str(to_ref)
            .or_else(|| info.head_rev_id.clone())
            .ok_or_else(|| {
                FappStoreError::NotFound(format!("repository `{app_id}` has no revisions to diff"))
            })?;
        let explicit_from = normalize_opt_str(from_ref);

        let mut outcome: Result<MiniAppDiffResponse, FappStoreError> =
            Err(FappStoreError::Database("query did not run".into()));
        let db_res = self.pool.with_reader(|conn| {
            let res = (|| -> Result<MiniAppDiffResponse, FappStoreError> {
                let (to_id, to_parent_id, to_tree) =
                    resolve_diff_ref_tree_conn(conn, app_id, &target_to_ref)?;
                let (from_id, from_tree) = match explicit_from.as_deref() {
                    Some(fr) => {
                        let (fid, _, ftree) = resolve_diff_ref_tree_conn(conn, app_id, fr)?;
                        (Some(fid), ftree)
                    }
                    None => match to_parent_id {
                        Some(pid) => {
                            let (fid, _, ftree) = resolve_diff_ref_tree_conn(conn, app_id, &pid)?;
                            (Some(fid), ftree)
                        }
                        None => (None, MiniAppRevisionTree::default()),
                    },
                };
                let report = compute_tree_diff(&from_tree, &to_tree);
                Ok(harness_diff_to_proto(app_id, from_id, to_id, report))
            })();
            outcome = res;
            Ok(())
        });
        if let Err(e) = db_res {
            return Err(FappStoreError::Database(e.to_string()));
        }
        outcome
    }

    /// Atomically commits file upserts & deletes with strict optimistic concurrency (`expectedParentRevId`).
    pub fn commit_miniapp_revision(
        &self,
        app_id: &str,
        actor_user_id: i64,
        is_admin: bool,
        req: &MiniAppCommitRequest,
    ) -> Result<MiniAppCommitResponse, FappStoreError> {
        if !is_valid_app_id(app_id) {
            return Err(FappStoreError::InvalidArgument(format!(
                "invalid appId `{app_id}`"
            )));
        }
        if !is_admin && (app_id == "com.fabushi" || app_id.starts_with("com.fabushi.")) {
            return Err(FappStoreError::Forbidden(
                "Only server administrators may create or edit repos under reserved `com.fabushi.*`"
                    .to_string(),
            ));
        }
        let message = validate_commit_message(&req.message)?;
        let branch = validate_branch_name(req.branch.as_deref())?;
        let decoded_upserts = decode_commit_upserts(&req.upserts, &req.deletes)?;
        let expected_parent = normalize_opt_str(req.expected_parent_rev_id.as_deref());

        let mut outcome: Result<MiniAppCommitResponse, FappStoreError> =
            Err(FappStoreError::Database("transaction did not run".into()));
        let db_res = self.pool.with_conn(|conn| {
            let tx = match conn.transaction_with_behavior(TransactionBehavior::Immediate) {
                Ok(tx) => tx,
                Err(e) => {
                    outcome = Err(FappStoreError::from(e));
                    return Ok(());
                }
            };
            let res = (|| -> Result<MiniAppCommitResponse, FappStoreError> {
                let existing_repo =
                    try_hydrate_repo_in_tx(&tx, app_id, Some(actor_user_id), is_admin)?;

                let (mut repo_row, base_tree) = match existing_repo {
                    Some(repo) => {
                        enforce_repo_write_access(&repo, actor_user_id, is_admin)?;
                        if repo.head_rev_id != expected_parent {
                            return Err(FappStoreError::Conflict(format!(
                                "revision conflict: expected parent {:?}, but current head is {:?}",
                                expected_parent, repo.head_rev_id
                            )));
                        }
                        let base = match repo.head_rev_id.as_deref() {
                            Some(head_id) => {
                                let rev = fetch_revision_row_conn(&tx, app_id, head_id)?
                                    .ok_or_else(|| {
                                        FappStoreError::Database(format!(
                                            "head revision `{head_id}` missing for `{app_id}`"
                                        ))
                                    })?;
                                load_tree_from_revision_conn(&tx, &rev)?.1
                            }
                            None => MiniAppRevisionTree::default(),
                        };
                        (repo, base)
                    }
                    None => {
                        // Also check if a non-.fapp hostedUrl package already claims ownership.
                        let existing_pkg_owner: Option<i64> = tx
                            .query_row(
                                "SELECT publisher_user_id FROM fapp_packages
                                 WHERE app_id = ?1 ORDER BY published_at_ms ASC, id ASC LIMIT 1",
                                params![app_id],
                                |r| r.get(0),
                            )
                            .optional()?;
                        if let Some(owner_uid) = existing_pkg_owner {
                            if owner_uid != actor_user_id && !is_admin {
                                return Err(FappStoreError::Forbidden(format!(
                                    "app `{app_id}` is already owned by another publisher"
                                )));
                            }
                        }
                        if expected_parent.is_some() {
                            return Err(FappStoreError::Conflict(format!(
                                "revision conflict: expected parent {:?}, but repository `{app_id}` has no revisions yet",
                                expected_parent
                            )));
                        }
                        let now_ms = Utc::now().timestamp_millis();
                        let fallback_slug = app_id
                            .rsplit('.')
                            .next()
                            .filter(|s| is_valid_app_slug(s))
                            .unwrap_or("miniapp")
                            .to_string();
                        (
                            RepoRow {
                                app_id: app_id.to_string(),
                                slug: fallback_slug,
                                owner_user_id: actor_user_id,
                                default_branch: branch.clone(),
                                head_rev_id: None,
                                repository_url: None,
                                allow_remix: false,
                                forked_from: None,
                                updated_at_ms: now_ms,
                            },
                            MiniAppRevisionTree::default(),
                        )
                    }
                };

                let next_tree = base_tree
                    .apply_changes(&decoded_upserts, &req.deletes)
                    .map_err(map_repo_err)?;
                let manifest = next_tree.manifest().map_err(map_repo_err)?;
                if manifest.id != app_id {
                    return Err(FappStoreError::InvalidArgument(format!(
                        "manifest.json id `{}` does not match repository appId `{app_id}`",
                        manifest.id
                    )));
                }
                validate_manifest(&manifest)
                    .map_err(|e| FappStoreError::InvalidArgument(format!("invalid manifest: {e}")))?;

                let now_ms = Utc::now().timestamp_millis();
                let new_rev_id = format!("rev_{}", Uuid::new_v4().simple());
                let parent_rev_id = repo_row.head_rev_id.clone();
                let (entries, tree_json, tree_sha256) =
                    persist_tree_blobs_and_entries_conn(&tx, &next_tree, now_ms)?;

                if is_valid_app_slug(&manifest.slug) {
                    repo_row.slug = manifest.slug.clone();
                }
                let is_new_repo = parent_rev_id.is_none()
                    && fetch_repo_row_conn(&tx, app_id)?.is_none();
                if is_new_repo {
                    if let Some(ref listing) = manifest.listing {
                        repo_row.repository_url = listing
                            .repository_url
                            .as_deref()
                            .and_then(|u| validate_github_https_repo_url(u).ok());
                        repo_row.allow_remix = listing.allow_remix;
                        repo_row.forked_from =
                            listing.forked_from.as_ref().map(convert_harness_fork_source);
                    }
                    let forked_json = repo_row
                        .forked_from
                        .as_ref()
                        .and_then(|f| serde_json::to_string(f).ok());
                    tx.execute(
                        "INSERT INTO miniapp_repos (
                            app_id, slug, owner_user_id, default_branch, head_rev_id, repository_url,
                            allow_remix, forked_from_json, created_at_ms, updated_at_ms
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)",
                        params![
                            app_id,
                            &repo_row.slug,
                            repo_row.owner_user_id,
                            &repo_row.default_branch,
                            &new_rev_id,
                            repo_row.repository_url.as_deref(),
                            i64::from(repo_row.allow_remix),
                            forked_json.as_deref(),
                            now_ms,
                        ],
                    )?;
                } else {
                    tx.execute(
                        "UPDATE miniapp_repos
                         SET slug = ?1, head_rev_id = ?2, updated_at_ms = ?3
                         WHERE app_id = ?4",
                        params![&repo_row.slug, &new_rev_id, now_ms, app_id],
                    )?;
                }

                tx.execute(
                    "INSERT INTO miniapp_revisions (
                        rev_id, app_id, parent_rev_id, branch, message, author_kind,
                        tree_json, tree_sha256, file_count, release_version, release_channel, created_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, NULL, NULL, ?10)",
                    params![
                        &new_rev_id,
                        app_id,
                        parent_rev_id.as_deref(),
                        &branch,
                        &message,
                        req.author_kind.as_str(),
                        &tree_json,
                        &tree_sha256,
                        entries.len() as i64,
                        now_ms,
                    ],
                )?;

                repo_row.head_rev_id = Some(new_rev_id.clone());
                repo_row.updated_at_ms = now_ms;
                let repo_info = build_repo_info_conn(&tx, &repo_row)?;
                let revision = MiniAppRevisionDto {
                    rev_id: new_rev_id.clone(),
                    app_id: app_id.to_string(),
                    parent_rev_id,
                    branch,
                    message,
                    author_kind: req.author_kind,
                    tree_sha256,
                    file_count: entries.len() as u32,
                    release_version: None,
                    release_channel: None,
                    created_at: ms_to_rfc3339(now_ms),
                };
                Ok(MiniAppCommitResponse {
                    preview_url: preview_fapp_url(app_id, &new_rev_id),
                    repo: repo_info,
                    revision,
                })
            })();
            match res {
                Ok(resp) => match tx.commit() {
                    Ok(()) => outcome = Ok(resp),
                    Err(e) => outcome = Err(FappStoreError::from(e)),
                },
                Err(e) => outcome = Err(e),
            }
            Ok(())
        });
        if let Err(e) = db_res {
            return Err(FappStoreError::Database(e.to_string()));
        }
        outcome
    }

    /// Non-destructively reverts `app_id` to `req.target_rev_id` by appending a new head revision
    /// with the exact tree of `target_rev_id` (preserving full history).
    pub fn revert_miniapp_revision(
        &self,
        app_id: &str,
        actor_user_id: i64,
        is_admin: bool,
        req: &MiniAppRevertRequest,
    ) -> Result<MiniAppCommitResponse, FappStoreError> {
        if !is_valid_app_id(app_id) {
            return Err(FappStoreError::InvalidArgument(format!(
                "invalid appId `{app_id}`"
            )));
        }
        let target_rev_id = req.target_rev_id.trim();
        if target_rev_id.is_empty() {
            return Err(FappStoreError::InvalidArgument(
                "targetRevId cannot be empty".to_string(),
            ));
        }
        let expected_parent = normalize_opt_str(req.expected_parent_rev_id.as_deref());
        let message = match normalize_opt_str(req.message.as_deref()) {
            Some(m) => validate_commit_message(&m)?,
            None => format!("Revert to {target_rev_id}"),
        };

        let mut outcome: Result<MiniAppCommitResponse, FappStoreError> =
            Err(FappStoreError::Database("transaction did not run".into()));
        let db_res = self.pool.with_conn(|conn| {
            let tx = match conn.transaction_with_behavior(TransactionBehavior::Immediate) {
                Ok(tx) => tx,
                Err(e) => {
                    outcome = Err(FappStoreError::from(e));
                    return Ok(());
                }
            };
            let res = (|| -> Result<MiniAppCommitResponse, FappStoreError> {
                let Some(mut repo) =
                    try_hydrate_repo_in_tx(&tx, app_id, Some(actor_user_id), is_admin)?
                else {
                    return Err(FappStoreError::NotFound(format!(
                        "MiniApp repository `{app_id}` not found"
                    )));
                };
                enforce_repo_write_access(&repo, actor_user_id, is_admin)?;
                if let Some(ref exp) = expected_parent {
                    if repo.head_rev_id.as_deref() != Some(exp.as_str()) {
                        return Err(FappStoreError::Conflict(format!(
                            "revision conflict: expected parent `{exp}`, current head is {:?}",
                            repo.head_rev_id
                        )));
                    }
                }

                let Some(target) = fetch_revision_row_conn(&tx, app_id, target_rev_id)? else {
                    return Err(FappStoreError::NotFound(format!(
                        "target revision `{target_rev_id}` not found in repository `{app_id}`"
                    )));
                };

                let now_ms = Utc::now().timestamp_millis();
                let new_rev_id = format!("rev_{}", Uuid::new_v4().simple());
                let parent_rev_id = repo.head_rev_id.clone();
                let branch = repo.default_branch.clone();

                tx.execute(
                    "INSERT INTO miniapp_revisions (
                        rev_id, app_id, parent_rev_id, branch, message, author_kind,
                        tree_json, tree_sha256, file_count, release_version, release_channel, created_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, 'user', ?6, ?7, ?8, NULL, NULL, ?9)",
                    params![
                        &new_rev_id,
                        app_id,
                        parent_rev_id.as_deref(),
                        &branch,
                        &message,
                        &target.tree_json,
                        &target.tree_sha256,
                        i64::from(target.file_count),
                        now_ms,
                    ],
                )?;
                tx.execute(
                    "UPDATE miniapp_repos SET head_rev_id = ?1, updated_at_ms = ?2 WHERE app_id = ?3",
                    params![&new_rev_id, now_ms, app_id],
                )?;

                repo.head_rev_id = Some(new_rev_id.clone());
                repo.updated_at_ms = now_ms;
                let repo_info = build_repo_info_conn(&tx, &repo)?;
                let revision = MiniAppRevisionDto {
                    rev_id: new_rev_id.clone(),
                    app_id: app_id.to_string(),
                    parent_rev_id,
                    branch,
                    message,
                    author_kind: MiniAppRepoAuthorKind::User,
                    tree_sha256: target.tree_sha256,
                    file_count: target.file_count,
                    release_version: None,
                    release_channel: None,
                    created_at: ms_to_rfc3339(now_ms),
                };
                Ok(MiniAppCommitResponse {
                    preview_url: preview_fapp_url(app_id, &new_rev_id),
                    repo: repo_info,
                    revision,
                })
            })();
            match res {
                Ok(resp) => match tx.commit() {
                    Ok(()) => outcome = Ok(resp),
                    Err(e) => outcome = Err(FappStoreError::from(e)),
                },
                Err(e) => outcome = Err(e),
            }
            Ok(())
        });
        if let Err(e) = db_res {
            return Err(FappStoreError::Database(e.to_string()));
        }
        outcome
    }

    /// Bumps SemVer in `manifest.json` using [`MiniAppRevisionTree::bump_version`] and commits
    /// the updated revision atomically with optional optimistic lock.
    pub fn bump_miniapp_version(
        &self,
        app_id: &str,
        actor_user_id: i64,
        is_admin: bool,
        req: &MiniAppBumpVersionRequest,
    ) -> Result<MiniAppBumpVersionResponse, FappStoreError> {
        if !is_valid_app_id(app_id) {
            return Err(FappStoreError::InvalidArgument(format!(
                "invalid appId `{app_id}`"
            )));
        }
        let expected_parent = normalize_opt_str(req.expected_parent_rev_id.as_deref());
        let harness_bump = match req.bump {
            SemVerBumpKind::Patch => HarnessBumpKind::Patch,
            SemVerBumpKind::Minor => HarnessBumpKind::Minor,
            SemVerBumpKind::Major => HarnessBumpKind::Major,
        };

        let mut outcome: Result<MiniAppBumpVersionResponse, FappStoreError> =
            Err(FappStoreError::Database("transaction did not run".into()));
        let db_res = self.pool.with_conn(|conn| {
            let tx = match conn.transaction_with_behavior(TransactionBehavior::Immediate) {
                Ok(tx) => tx,
                Err(e) => {
                    outcome = Err(FappStoreError::from(e));
                    return Ok(());
                }
            };
            let res = (|| -> Result<MiniAppBumpVersionResponse, FappStoreError> {
                let Some(repo) =
                    try_hydrate_repo_in_tx(&tx, app_id, Some(actor_user_id), is_admin)?
                else {
                    return Err(FappStoreError::NotFound(format!(
                        "MiniApp repository `{app_id}` not found"
                    )));
                };
                enforce_repo_write_access(&repo, actor_user_id, is_admin)?;
                if let Some(ref exp) = expected_parent {
                    if repo.head_rev_id.as_deref() != Some(exp.as_str()) {
                        return Err(FappStoreError::Conflict(format!(
                            "revision conflict: expected parent `{exp}`, current head is {:?}",
                            repo.head_rev_id
                        )));
                    }
                }
                let Some(head_rev_id) = repo.head_rev_id.clone() else {
                    return Err(FappStoreError::NotFound(format!(
                        "repository `{app_id}` has no revisions to bump"
                    )));
                };
                let head_rev = fetch_revision_row_conn(&tx, app_id, &head_rev_id)?.ok_or_else(
                    || FappStoreError::Database(format!("head revision `{head_rev_id}` missing")),
                )?;
                let (_, mut tree) = load_tree_from_revision_conn(&tx, &head_rev)?;

                // Auto-draft helpful release notes from diff against latest published version if omitted.
                let effective_notes = match normalize_opt_str(req.release_notes.as_deref()) {
                    Some(notes) => Some(notes),
                    None => {
                        let baseline_tree =
                            fetch_latest_fapp_package_for_hydration_conn(&tx, app_id, true)?
                                .and_then(|(_, _, _, _, bytes)| {
                                    MiniAppRevisionTree::from_fapp_bytes(&bytes).ok()
                                });
                        baseline_tree.and_then(|old_t| {
                            let report = compute_tree_diff(&old_t, &tree);
                            (!report.files.is_empty()).then_some(report.suggested_release_notes)
                        })
                    }
                };

                let (previous_version, new_version, final_release_notes) = tree
                    .bump_version(
                        harness_bump,
                        req.explicit_version.as_deref(),
                        effective_notes.as_deref(),
                    )
                    .map_err(map_repo_err)?;

                let already_published: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM fapp_packages WHERE app_id = ?1 AND version = ?2)",
                    params![app_id, &new_version],
                    |r| r.get::<_, i64>(0),
                )? != 0;
                if already_published {
                    return Err(FappStoreError::Conflict(format!(
                        "version `{new_version}` already exists in store packages for `{app_id}`; specify an explicitVersion higher than existing versions"
                    )));
                }

                let now_ms = Utc::now().timestamp_millis();
                let new_rev_id = format!("rev_{}", Uuid::new_v4().simple());
                let (entries, tree_json, tree_sha256) =
                    persist_tree_blobs_and_entries_conn(&tx, &tree, now_ms)?;
                let message = format!("chore(release): bump version v{previous_version} -> v{new_version}");
                let branch = repo.default_branch.clone();

                tx.execute(
                    "INSERT INTO miniapp_revisions (
                        rev_id, app_id, parent_rev_id, branch, message, author_kind,
                        tree_json, tree_sha256, file_count, release_version, release_channel, created_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, 'user', ?6, ?7, ?8, NULL, NULL, ?9)",
                    params![
                        &new_rev_id,
                        app_id,
                        &head_rev_id,
                        &branch,
                        &message,
                        &tree_json,
                        &tree_sha256,
                        entries.len() as i64,
                        now_ms,
                    ],
                )?;
                tx.execute(
                    "UPDATE miniapp_repos SET head_rev_id = ?1, updated_at_ms = ?2 WHERE app_id = ?3",
                    params![&new_rev_id, now_ms, app_id],
                )?;

                let revision = MiniAppRevisionDto {
                    rev_id: new_rev_id,
                    app_id: app_id.to_string(),
                    parent_rev_id: Some(head_rev_id),
                    branch,
                    message,
                    author_kind: MiniAppRepoAuthorKind::User,
                    tree_sha256,
                    file_count: entries.len() as u32,
                    release_version: None,
                    release_channel: None,
                    created_at: ms_to_rfc3339(now_ms),
                };
                Ok(MiniAppBumpVersionResponse {
                    app_id: app_id.to_string(),
                    previous_version,
                    new_version,
                    release_notes: final_release_notes,
                    revision,
                })
            })();
            match res {
                Ok(resp) => match tx.commit() {
                    Ok(()) => outcome = Ok(resp),
                    Err(e) => outcome = Err(FappStoreError::from(e)),
                },
                Err(e) => outcome = Err(e),
            }
            Ok(())
        });
        if let Err(e) = db_res {
            return Err(FappStoreError::Database(e.to_string()));
        }
        outcome
    }

    /// Loads the latest published `.fapp` revision tree for `app_id` (used for upgrade diffs in preflight).
    pub fn load_latest_published_fapp_tree(
        &self,
        app_id: &str,
    ) -> Result<Option<(String, MiniAppRevisionTree)>, FappStoreError> {
        let mut outcome: Result<Option<(String, MiniAppRevisionTree)>, FappStoreError> =
            Err(FappStoreError::Database("query did not run".into()));
        let db_res = self.pool.with_reader(|conn| {
            let res = (|| -> Result<Option<(String, MiniAppRevisionTree)>, FappStoreError> {
                let (stable_ver, _) = resolve_effective_channel_versions_conn(conn, app_id)?;
                if let Some(ver) = stable_ver {
                    if let Some(bytes) = fetch_fapp_package_bytes_by_version_conn(conn, app_id, &ver)? {
                        let tree = MiniAppRevisionTree::from_fapp_bytes(&bytes).map_err(map_repo_err)?;
                        return Ok(Some((format!("v{ver}"), tree)));
                    }
                }
                if let Some((ver, _, _, _, bytes)) =
                    fetch_latest_fapp_package_for_hydration_conn(conn, app_id, true)?
                {
                    let tree = MiniAppRevisionTree::from_fapp_bytes(&bytes).map_err(map_repo_err)?;
                    return Ok(Some((format!("v{ver}"), tree)));
                }
                Ok(None)
            })();
            outcome = res;
            Ok(())
        });
        if let Err(e) = db_res {
            return Err(FappStoreError::Database(e.to_string()));
        }
        outcome
    }

    /// Reads channel pointers and published versions for `app_id`.
    pub fn get_miniapp_channels(
        &self,
        app_id: &str,
        actor_user_id: Option<i64>,
        is_admin: bool,
    ) -> Result<MiniAppChannelsResponse, FappStoreError> {
        if !is_valid_app_id(app_id) {
            return Err(FappStoreError::InvalidArgument(format!(
                "invalid appId `{app_id}`"
            )));
        }
        let mut outcome: Result<MiniAppChannelsResponse, FappStoreError> =
            Err(FappStoreError::Database("query did not run".into()));
        let db_res = self.pool.with_reader(|conn| {
            let res = (|| -> Result<MiniAppChannelsResponse, FappStoreError> {
                let repo = fetch_repo_row_conn(conn, app_id)?;
                let pkg_owner: Option<i64> = conn
                    .query_row(
                        "SELECT publisher_user_id FROM fapp_packages
                         WHERE app_id = ?1 ORDER BY published_at_ms ASC, id ASC LIMIT 1",
                        params![app_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                if repo.is_none() && pkg_owner.is_none() {
                    return Err(FappStoreError::NotFound(format!(
                        "app `{app_id}` not found"
                    )));
                }
                let owner_uid = repo
                    .as_ref()
                    .map(|r| r.owner_user_id)
                    .or(pkg_owner)
                    .unwrap_or(0);
                let can_view_private = is_admin
                    || actor_user_id.is_some_and(|uid| uid == owner_uid && owner_uid > 0);
                let published_versions = list_published_versions_desc_conn(conn, app_id)?;
                if published_versions.is_empty() && !can_view_private {
                    return Err(FappStoreError::NotFound(format!(
                        "app `{app_id}` has no published versions"
                    )));
                }

                let (active_stable_version, active_beta_version) =
                    resolve_effective_channel_versions_conn(conn, app_id)?;
                let mut stmt = conn.prepare_cached(
                    "SELECT channel, version, updated_by_user_id, reason, updated_at_ms
                     FROM miniapp_channel_pointers
                     WHERE app_id = ?1
                     ORDER BY channel ASC",
                )?;
                let channels = stmt
                    .query_map(params![app_id], |r| {
                        let ch_str: String = r.get(0)?;
                        Ok((
                            ch_str,
                            r.get::<_, String>(1)?,
                            r.get::<_, i64>(2)?,
                            r.get::<_, Option<String>>(3)?,
                            r.get::<_, i64>(4)?,
                        ))
                    })?
                    .collect::<Result<Vec<_>, _>>()?
                    .into_iter()
                    .filter_map(|(ch_str, version, updated_by_user_id, reason, updated_at_ms)| {
                        let channel = ch_str.parse::<MiniAppReleaseChannel>().ok()?;
                        if !published_versions.iter().any(|p| p == &version) {
                            return None;
                        }
                        Some(MiniAppChannelPointerRecord {
                            channel,
                            version,
                            updated_by_user_id,
                            reason,
                            updated_at: ms_to_rfc3339(updated_at_ms),
                        })
                    })
                    .collect();

                Ok(MiniAppChannelsResponse {
                    app_id: app_id.to_string(),
                    active_stable_version,
                    active_beta_version,
                    channels,
                    published_versions,
                })
            })();
            outcome = res;
            Ok(())
        });
        if let Err(e) = db_res {
            return Err(FappStoreError::Database(e.to_string()));
        }
        outcome
    }

    /// Atomically updates `stable` or `beta` channel pointer ONLY to an already-verified,
    /// immutable `published` version in `fapp_packages` owned by the caller — enabling instant
    /// zero-re-review promotion and rollback.
    pub fn set_miniapp_channel(
        &self,
        app_id: &str,
        actor_user_id: i64,
        is_admin: bool,
        req: &MiniAppChannelUpdateRequest,
    ) -> Result<MiniAppChannelUpdateResponse, FappStoreError> {
        if !is_valid_app_id(app_id) {
            return Err(FappStoreError::InvalidArgument(format!(
                "invalid appId `{app_id}`"
            )));
        }
        let target_version = req.version.trim();
        if SemVer::parse(target_version).is_none() {
            return Err(FappStoreError::InvalidArgument(format!(
                "invalid SemVer `{target_version}`"
            )));
        }
        let clean_reason = normalize_opt_str(req.reason.as_deref()).map(|r| {
            r.chars().take(MAX_CHANNEL_REASON_BYTES).collect::<String>()
        });

        let mut outcome: Result<MiniAppChannelUpdateResponse, FappStoreError> =
            Err(FappStoreError::Database("transaction did not run".into()));
        let db_res = self.pool.with_conn(|conn| {
            let tx = match conn.transaction_with_behavior(TransactionBehavior::Immediate) {
                Ok(tx) => tx,
                Err(e) => {
                    outcome = Err(FappStoreError::from(e));
                    return Ok(());
                }
            };
            let res = (|| -> Result<MiniAppChannelUpdateResponse, FappStoreError> {
                let owner_uid: Option<i64> = tx
                    .query_row(
                        "SELECT publisher_user_id FROM fapp_packages
                         WHERE app_id = ?1 ORDER BY published_at_ms ASC, id ASC LIMIT 1",
                        params![app_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                let Some(owner_uid) = owner_uid else {
                    return Err(FappStoreError::NotFound(format!(
                        "no store packages found for app `{app_id}`"
                    )));
                };
                if !is_admin && (owner_uid <= 0 || owner_uid != actor_user_id) {
                    return Err(FappStoreError::Forbidden(format!(
                        "only the publisher or an administrator may update channels for `{app_id}`"
                    )));
                }

                let app_quarantined: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM fapp_packages WHERE app_id = ?1 AND status = 'quarantined')",
                    params![app_id],
                    |r| r.get::<_, i64>(0),
                )? != 0;
                if app_quarantined && !is_admin {
                    return Err(FappStoreError::Unprocessable(format!(
                        "app `{app_id}` is quarantined and channels cannot be modified"
                    )));
                }

                let target_row: Option<(String, Option<String>)> = tx
                    .query_row(
                        "SELECT status, review_attestation_json FROM fapp_packages
                         WHERE app_id = ?1 AND version = ?2",
                        params![app_id, target_version],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                let Some((pkg_status, review_att_json)) = target_row else {
                    return Err(FappStoreError::Unprocessable(format!(
                        "version `{app_id}@{target_version}` does not exist in verified store packages"
                    )));
                };
                if pkg_status != APP_STATUS_PUBLISHED {
                    return Err(FappStoreError::Unprocessable(format!(
                        "version `{app_id}@{target_version}` has status `{pkg_status}`; only `published` immutable versions can be assigned to a channel"
                    )));
                }

                // If submitted via AI review track, verify an approved audit record exists (non-admin).
                if !is_admin && review_att_json.is_some() {
                    let has_approve_audit: bool = tx.query_row(
                        "SELECT EXISTS(
                             SELECT 1 FROM fapp_review_audits
                             WHERE app_id = ?1 AND version = ?2 AND decision = 'approve'
                         )",
                        params![app_id, target_version],
                        |r| r.get::<_, i64>(0),
                    )? != 0;
                    if !has_approve_audit {
                        return Err(FappStoreError::Unprocessable(format!(
                            "version `{app_id}@{target_version}` lacks an approved review audit record"
                        )));
                    }
                }

                let previous_version: Option<String> = tx
                    .query_row(
                        "SELECT version FROM miniapp_channel_pointers
                         WHERE app_id = ?1 AND channel = ?2",
                        params![app_id, req.channel.as_str()],
                        |r| r.get(0),
                    )
                    .optional()?;
                let effective_prev = match (&previous_version, req.channel) {
                    (Some(v), _) => Some(v.clone()),
                    (None, MiniAppReleaseChannel::Stable) => {
                        list_published_versions_desc_conn(&tx, app_id)?
                            .into_iter()
                            .next()
                    }
                    (None, MiniAppReleaseChannel::Beta) => None,
                };

                let now_ms = Utc::now().timestamp_millis();
                tx.execute(
                    "INSERT INTO miniapp_channel_pointers (
                        app_id, channel, version, updated_by_user_id, reason, updated_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT(app_id, channel) DO UPDATE SET
                        version = excluded.version,
                        updated_by_user_id = excluded.updated_by_user_id,
                        reason = excluded.reason,
                        updated_at_ms = excluded.updated_at_ms",
                    params![
                        app_id,
                        req.channel.as_str(),
                        target_version,
                        actor_user_id,
                        clean_reason.as_deref(),
                        now_ms,
                    ],
                )?;

                let message = match (&effective_prev, clean_reason.as_deref()) {
                    (Some(prev), Some(r)) => format!(
                        "Channel `{}` for `{app_id}` switched from v{prev} to v{target_version} ({r})",
                        req.channel
                    ),
                    (Some(prev), None) => format!(
                        "Channel `{}` for `{app_id}` switched from v{prev} to v{target_version}",
                        req.channel
                    ),
                    (None, Some(r)) => format!(
                        "Channel `{}` for `{app_id}` set to v{target_version} ({r})",
                        req.channel
                    ),
                    (None, None) => format!(
                        "Channel `{}` for `{app_id}` set to v{target_version}",
                        req.channel
                    ),
                };

                Ok(MiniAppChannelUpdateResponse {
                    app_id: app_id.to_string(),
                    channel: req.channel,
                    active_version: target_version.to_string(),
                    previous_version: effective_prev,
                    message,
                })
            })();
            match res {
                Ok(resp) => match tx.commit() {
                    Ok(()) => outcome = Ok(resp),
                    Err(e) => outcome = Err(FappStoreError::from(e)),
                },
                Err(e) => outcome = Err(e),
            }
            Ok(())
        });
        if let Err(e) = db_res {
            return Err(FappStoreError::Database(e.to_string()));
        }
        outcome
    }

    /// Updates `repositoryUrl` (validated via `validate_github_https_repo_url` + SSRF checks)
    /// and/or `allowRemix` on a MiniApp repository.
    pub fn update_miniapp_github_settings(
        &self,
        app_id: &str,
        actor_user_id: i64,
        is_admin: bool,
        req: &MiniAppGitHubLinkRequest,
    ) -> Result<MiniAppRepoInfoDto, FappStoreError> {
        if !is_valid_app_id(app_id) {
            return Err(FappStoreError::InvalidArgument(format!(
                "invalid appId `{app_id}`"
            )));
        }
        let validated_url_change: Option<Option<String>> = match &req.repository_url {
            Some(raw) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    Some(None)
                } else {
                    let clean = validate_github_https_repo_url(trimmed).map_err(|e| {
                        FappStoreError::InvalidArgument(format!("invalid repositoryUrl: {e}"))
                    })?;
                    Some(Some(clean))
                }
            }
            None => None,
        };

        let mut outcome: Result<MiniAppRepoInfoDto, FappStoreError> =
            Err(FappStoreError::Database("transaction did not run".into()));
        let db_res = self.pool.with_conn(|conn| {
            let tx = match conn.transaction_with_behavior(TransactionBehavior::Immediate) {
                Ok(tx) => tx,
                Err(e) => {
                    outcome = Err(FappStoreError::from(e));
                    return Ok(());
                }
            };
            let res = (|| -> Result<MiniAppRepoInfoDto, FappStoreError> {
                let Some(mut repo) =
                    try_hydrate_repo_in_tx(&tx, app_id, Some(actor_user_id), is_admin)?
                else {
                    return Err(FappStoreError::NotFound(format!(
                        "MiniApp repository `{app_id}` not found"
                    )));
                };
                enforce_repo_write_access(&repo, actor_user_id, is_admin)?;

                if let Some(new_url) = validated_url_change.clone() {
                    repo.repository_url = new_url;
                }
                if let Some(remix) = req.allow_remix {
                    repo.allow_remix = remix;
                }
                let now_ms = Utc::now().timestamp_millis();
                repo.updated_at_ms = now_ms;
                tx.execute(
                    "UPDATE miniapp_repos
                     SET repository_url = ?1, allow_remix = ?2, updated_at_ms = ?3
                     WHERE app_id = ?4",
                    params![
                        repo.repository_url.as_deref(),
                        i64::from(repo.allow_remix),
                        now_ms,
                        app_id,
                    ],
                )?;
                build_repo_info_conn(&tx, &repo)
            })();
            match res {
                Ok(info) => match tx.commit() {
                    Ok(()) => outcome = Ok(info),
                    Err(e) => outcome = Err(FappStoreError::from(e)),
                },
                Err(e) => outcome = Err(e),
            }
            Ok(())
        });
        if let Err(e) = db_res {
            return Err(FappStoreError::Database(e.to_string()));
        }
        outcome
    }

    /// Forks/remixes a MiniApp into a brand-new `community.fabushi-studio.<new_slug>` repository
    /// owned by `actor_user_id`, stripping signatures/badges/secrets, resetting version to `0.1.0`,
    /// and stamping `listing.forkedFrom`.
    pub fn fork_miniapp_repo(
        &self,
        source_app_id: &str,
        actor_user_id: i64,
        is_admin: bool,
        req: &MiniAppForkRequest,
    ) -> Result<MiniAppForkResponse, FappStoreError> {
        if !is_valid_app_id(source_app_id) {
            return Err(FappStoreError::InvalidArgument(format!(
                "invalid source appId `{source_app_id}`"
            )));
        }
        let new_slug = req.new_slug.trim().to_ascii_lowercase();
        if !is_valid_app_slug(&new_slug) {
            return Err(FappStoreError::InvalidArgument(format!(
                "invalid newSlug `{new_slug}` (must be 2..=64 lowercase alphanumeric/hyphen chars)"
            )));
        }
        let new_app_id = format!("community.fabushi-studio.{new_slug}");
        if !is_valid_app_id(&new_app_id) {
            return Err(FappStoreError::InvalidArgument(format!(
                "derived appId `{new_app_id}` is invalid"
            )));
        }

        let caller_author_name: String = self
            .get_user(fabushi_core::types::UserId(actor_user_id.max(0) as u64))
            .ok()
            .flatten()
            .map(|u| {
                let name = u.first_name.trim().to_string();
                if !name.is_empty() {
                    name
                } else {
                    u.username.unwrap_or_else(|| format!("Creator {actor_user_id}"))
                }
            })
            .unwrap_or_else(|| format!("Creator {actor_user_id}"));

        let mut outcome: Result<MiniAppForkResponse, FappStoreError> =
            Err(FappStoreError::Database("transaction did not run".into()));
        let db_res = self.pool.with_conn(|conn| {
            let tx = match conn.transaction_with_behavior(TransactionBehavior::Immediate) {
                Ok(tx) => tx,
                Err(e) => {
                    outcome = Err(FappStoreError::from(e));
                    return Ok(());
                }
            };
            let res = (|| -> Result<MiniAppForkResponse, FappStoreError> {
                let target_exists: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM miniapp_repos WHERE app_id = ?1)
                         OR EXISTS(SELECT 1 FROM fapp_packages WHERE app_id = ?1)",
                    params![&new_app_id],
                    |r| r.get::<_, i64>(0),
                )? != 0;
                if target_exists {
                    return Err(FappStoreError::Conflict(format!(
                        "fork target `{new_app_id}` already exists; choose a different newSlug"
                    )));
                }

                let repo_opt = fetch_repo_row_conn(&tx, source_app_id)?;
                let pkg_owner: Option<i64> = tx
                    .query_row(
                        "SELECT publisher_user_id FROM fapp_packages
                         WHERE app_id = ?1 ORDER BY published_at_ms ASC, id ASC LIMIT 1",
                        params![source_app_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                if repo_opt.is_none() && pkg_owner.is_none() {
                    return Err(FappStoreError::NotFound(format!(
                        "source MiniApp `{source_app_id}` not found"
                    )));
                }
                let source_owner = repo_opt
                    .as_ref()
                    .map(|r| r.owner_user_id)
                    .or(pkg_owner)
                    .unwrap_or(0);
                let is_owner_or_admin =
                    is_admin || (source_owner > 0 && source_owner == actor_user_id);

                let source_quarantined: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM fapp_packages WHERE app_id = ?1 AND status = 'quarantined')",
                    params![source_app_id],
                    |r| r.get::<_, i64>(0),
                )? != 0;
                if source_quarantined && !is_admin {
                    return Err(FappStoreError::Forbidden(format!(
                        "source MiniApp `{source_app_id}` is quarantined and cannot be forked"
                    )));
                }

                let source_published = app_is_published_non_quarantined_conn(&tx, source_app_id)?;
                let latest_pub_pkg =
                    fetch_latest_fapp_package_for_hydration_conn(&tx, source_app_id, true)?;
                let manifest_allow_remix = latest_pub_pkg
                    .as_ref()
                    .and_then(|(_, _, _, _, bytes)| MiniAppRevisionTree::from_fapp_bytes(bytes).ok())
                    .and_then(|t| t.manifest().ok())
                    .and_then(|m| m.listing)
                    .is_some_and(|l| l.allow_remix);
                let allow_remix = match &repo_opt {
                    Some(r) => r.allow_remix,
                    None => manifest_allow_remix,
                };
                if !is_owner_or_admin && !(allow_remix && source_published) {
                    return Err(FappStoreError::Forbidden(format!(
                        "MiniApp `{source_app_id}` does not allow remixing/forking"
                    )));
                }

                // Non-owners strictly fork from the active stable published `.fapp` bundle so private
                // unpublished WIP drafts in `miniapp_repos` are never exposed.
                let mut source_tree = if !is_owner_or_admin {
                    let (stable_ver, _) =
                        resolve_effective_channel_versions_conn(&tx, source_app_id)?;
                    let pkg_bytes = stable_ver
                        .as_deref()
                        .and_then(|v| {
                            fetch_fapp_package_bytes_by_version_conn(&tx, source_app_id, v)
                                .ok()
                                .flatten()
                        })
                        .or_else(|| latest_pub_pkg.map(|(_, _, _, _, b)| b))
                        .ok_or_else(|| {
                            FappStoreError::InvalidArgument(format!(
                                "source MiniApp `{source_app_id}` has no forkable `.fapp` bundle"
                            ))
                        })?;
                    MiniAppRevisionTree::from_fapp_bytes(&pkg_bytes).map_err(map_repo_err)?
                } else if let Some(ref repo) = repo_opt {
                    if let Some(ref head_id) = repo.head_rev_id {
                        let rev = fetch_revision_row_conn(&tx, source_app_id, head_id)?
                            .ok_or_else(|| {
                                FappStoreError::NotFound(format!(
                                    "head revision `{head_id}` missing for `{source_app_id}`"
                                ))
                            })?;
                        load_tree_from_revision_conn(&tx, &rev)?.1
                    } else if let Some((_, _, _, _, bytes)) =
                        fetch_latest_fapp_package_for_hydration_conn(&tx, source_app_id, false)?
                    {
                        MiniAppRevisionTree::from_fapp_bytes(&bytes).map_err(map_repo_err)?
                    } else {
                        return Err(FappStoreError::InvalidArgument(format!(
                            "source MiniApp `{source_app_id}` has no source files to fork"
                        )));
                    }
                } else if let Some((_, _, _, _, bytes)) =
                    fetch_latest_fapp_package_for_hydration_conn(&tx, source_app_id, false)?
                {
                    MiniAppRevisionTree::from_fapp_bytes(&bytes).map_err(map_repo_err)?
                } else {
                    return Err(FappStoreError::InvalidArgument(format!(
                        "source MiniApp `{source_app_id}` is not a forkable `.fapp` bundle"
                    )));
                };

                // Explicitly strip any signature/integrity files (defense in depth).
                source_tree.files.remove(SIGNATURE_PATH);
                source_tree.files.remove(INTEGRITY_PATH);

                let mut manifest: HarnessManifest = source_tree.manifest().map_err(map_repo_err)?;
                let source_version = manifest.version.clone();
                let source_author_name = (!manifest.author.name.trim().is_empty())
                    .then(|| manifest.author.name.clone());
                let forked_from_harness = HarnessForkSourceSpec {
                    app_id: source_app_id.to_string(),
                    version: source_version.clone(),
                    author_name: source_author_name.clone(),
                };
                let forked_from_proto = AppForkSourceSpec {
                    app_id: source_app_id.to_string(),
                    version: source_version.clone(),
                    author_name: source_author_name,
                };

                manifest.id = new_app_id.clone();
                manifest.slug = new_slug.clone();
                manifest.name = match normalize_opt_str(req.new_name.as_deref()) {
                    Some(name) => name,
                    None => format!("{} (Remix)", manifest.name),
                };
                if let Some(desc) = normalize_opt_str(req.description.as_deref()) {
                    manifest.description = desc;
                }
                manifest.version = "0.1.0".to_string();
                manifest.trust_tier = HarnessTrustTier::LocalDev;
                manifest.author.name = caller_author_name.clone();
                manifest.author.url = None;
                manifest.author.public_key_id = None;
                manifest.author.creator_bot_user_id = None;
                manifest
                    .capabilities
                    .required
                    .retain(|c| c != "vault.secrets");
                manifest
                    .capabilities
                    .optional
                    .retain(|c| c != "vault.secrets");

                let listing = manifest
                    .listing
                    .get_or_insert_with(HarnessStoreListingSpec::default);
                listing.review_badge = None;
                listing.repository_url = None;
                listing.allow_remix = false;
                listing.forked_from = Some(forked_from_harness);
                listing.release_notes = Some(format!(
                    "Forked from `{source_app_id}` v{source_version}"
                ));

                validate_manifest(&manifest).map_err(|e| {
                    FappStoreError::InvalidArgument(format!("forked manifest invalid: {e}"))
                })?;
                let manifest_bytes = serde_json::to_vec_pretty(&manifest).map_err(|e| {
                    FappStoreError::Database(format!("failed serializing forked manifest: {e}"))
                })?;
                source_tree
                    .files
                    .insert(MANIFEST_PATH.to_string(), manifest_bytes);

                let now_ms = Utc::now().timestamp_millis();
                let head_rev_id = format!("rev_{}", Uuid::new_v4().simple());
                let (entries, tree_json, tree_sha256) =
                    persist_tree_blobs_and_entries_conn(&tx, &source_tree, now_ms)?;
                let forked_from_json = serde_json::to_string(&forked_from_proto).map_err(|e| {
                    FappStoreError::Database(format!("failed serializing forked_from: {e}"))
                })?;
                let msg = format!("Forked from {source_app_id} v{source_version}");

                tx.execute(
                    "INSERT INTO miniapp_repos (
                        app_id, slug, owner_user_id, default_branch, head_rev_id, repository_url,
                        allow_remix, forked_from_json, created_at_ms, updated_at_ms
                     ) VALUES (?1, ?2, ?3, 'main', ?4, NULL, 0, ?5, ?6, ?6)",
                    params![
                        &new_app_id,
                        &new_slug,
                        actor_user_id,
                        &head_rev_id,
                        &forked_from_json,
                        now_ms,
                    ],
                )?;
                tx.execute(
                    "INSERT INTO miniapp_revisions (
                        rev_id, app_id, parent_rev_id, branch, message, author_kind,
                        tree_json, tree_sha256, file_count, release_version, release_channel, created_at_ms
                     ) VALUES (?1, ?2, NULL, 'main', ?3, 'user', ?4, ?5, ?6, NULL, NULL, ?7)",
                    params![
                        &head_rev_id,
                        &new_app_id,
                        &msg,
                        &tree_json,
                        &tree_sha256,
                        entries.len() as i64,
                        now_ms,
                    ],
                )?;

                let new_repo_row = RepoRow {
                    app_id: new_app_id.clone(),
                    slug: new_slug.clone(),
                    owner_user_id: actor_user_id,
                    default_branch: "main".to_string(),
                    head_rev_id: Some(head_rev_id.clone()),
                    repository_url: None,
                    allow_remix: false,
                    forked_from: Some(forked_from_proto.clone()),
                    updated_at_ms: now_ms,
                };
                let repo_info = build_repo_info_conn(&tx, &new_repo_row)?;
                Ok(MiniAppForkResponse {
                    new_app_id: new_app_id.clone(),
                    new_slug: new_slug.clone(),
                    forked_from: forked_from_proto,
                    repo: repo_info,
                    head_rev_id,
                })
            })();
            match res {
                Ok(resp) => match tx.commit() {
                    Ok(()) => outcome = Ok(resp),
                    Err(e) => outcome = Err(FappStoreError::from(e)),
                },
                Err(e) => outcome = Err(e),
            }
            Ok(())
        });
        if let Err(e) = db_res {
            return Err(FappStoreError::Database(e.to_string()));
        }
        outcome
    }

    /// Synchronizes a verified store submission into `miniapp_channel_pointers` (when `published`)
    /// and records a tagged release revision inside `miniapp_repos` / `miniapp_revisions` for `.fapp` bundles.
    #[allow(clippy::too_many_arguments)]
    pub fn record_submission_in_repo_and_channel(
        &self,
        app_id: &str,
        version: &str,
        slug: &str,
        owner_user_id: i64,
        distribution_kind: AppDistributionKind,
        status: &str,
        channel: MiniAppReleaseChannel,
        package_bytes: &[u8],
        source_rev_id: Option<&str>,
    ) -> Result<(), FappStoreError> {
        let now_ms = Utc::now().timestamp_millis();
        let source_rev = normalize_opt_str(source_rev_id);
        let mut outcome: Result<(), FappStoreError> =
            Err(FappStoreError::Database("transaction did not run".into()));
        let db_res = self.pool.with_conn(|conn| {
            let tx = match conn.transaction_with_behavior(TransactionBehavior::Immediate) {
                Ok(tx) => tx,
                Err(e) => {
                    outcome = Err(FappStoreError::from(e));
                    return Ok(());
                }
            };
            let res = (|| -> Result<(), FappStoreError> {
                // 1. Update target release channel pointer when published (beta leaves stable untouched!).
                if status == APP_STATUS_PUBLISHED {
                    let reason = format!("Published v{version} to {} channel", channel.as_str());
                    tx.execute(
                        "INSERT INTO miniapp_channel_pointers (
                            app_id, channel, version, updated_by_user_id, reason, updated_at_ms
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                         ON CONFLICT(app_id, channel) DO UPDATE SET
                            version = excluded.version,
                            updated_by_user_id = excluded.updated_by_user_id,
                            reason = excluded.reason,
                            updated_at_ms = excluded.updated_at_ms",
                        params![
                            app_id,
                            channel.as_str(),
                            version,
                            owner_user_id,
                            &reason,
                            now_ms,
                        ],
                    )?;
                }

                // 2. For `.fapp` bundles, sync a tagged release revision into `miniapp_repos`.
                if distribution_kind == AppDistributionKind::FappBundle && !package_bytes.is_empty()
                {
                    if let Ok(tree) = MiniAppRevisionTree::from_fapp_bytes(package_bytes) {
                        let manifest_opt = tree.manifest().ok();
                        let existing_repo = fetch_repo_row_conn(&tx, app_id)?;
                        let (entries, tree_json, tree_sha256) =
                            persist_tree_blobs_and_entries_conn(&tx, &tree, now_ms)?;
                        let rel_channel_opt =
                            (status == APP_STATUS_PUBLISHED).then_some(channel.as_str());

                        match existing_repo {
                            Some(repo) => {
                                // If `source_rev_id` or current head already matches this exact tree, tag it in-place.
                                let matched_rev_id = if let Some(ref srev) = source_rev {
                                    fetch_revision_row_conn(&tx, app_id, srev)?
                                        .filter(|r| r.tree_sha256 == tree_sha256)
                                        .map(|r| r.rev_id)
                                } else {
                                    None
                                }
                                .or_else(|| {
                                    repo.head_rev_id.as_deref().and_then(|hid| {
                                        fetch_revision_row_conn(&tx, app_id, hid)
                                            .ok()
                                            .flatten()
                                            .filter(|r| {
                                                r.tree_sha256 == tree_sha256
                                                    && r.release_version.is_none()
                                            })
                                            .map(|r| r.rev_id)
                                    })
                                });

                                if let Some(tag_rev_id) = matched_rev_id {
                                    tx.execute(
                                        "UPDATE miniapp_revisions
                                         SET release_version = ?1, release_channel = ?2
                                         WHERE rev_id = ?3 AND app_id = ?4",
                                        params![version, rel_channel_opt, &tag_rev_id, app_id],
                                    )?;
                                    tx.execute(
                                        "UPDATE miniapp_repos SET updated_at_ms = ?1 WHERE app_id = ?2",
                                        params![now_ms, app_id],
                                    )?;
                                } else {
                                    let new_rev_id = format!("rev_{}", Uuid::new_v4().simple());
                                    tx.execute(
                                        "INSERT INTO miniapp_revisions (
                                            rev_id, app_id, parent_rev_id, branch, message, author_kind,
                                            tree_json, tree_sha256, file_count, release_version, release_channel, created_at_ms
                                         ) VALUES (?1, ?2, ?3, ?4, ?5, 'system', ?6, ?7, ?8, ?9, ?10, ?11)",
                                        params![
                                            &new_rev_id,
                                            app_id,
                                            repo.head_rev_id.as_deref(),
                                            &repo.default_branch,
                                            format!("Release v{version} ({})", channel.as_str()),
                                            &tree_json,
                                            &tree_sha256,
                                            entries.len() as i64,
                                            version,
                                            rel_channel_opt,
                                            now_ms,
                                        ],
                                    )?;
                                    tx.execute(
                                        "UPDATE miniapp_repos
                                         SET slug = ?1, head_rev_id = ?2, updated_at_ms = ?3
                                         WHERE app_id = ?4",
                                        params![slug, &new_rev_id, now_ms, app_id],
                                    )?;
                                }
                            }
                            None => {
                                let listing_opt =
                                    manifest_opt.as_ref().and_then(|m| m.listing.as_ref());
                                let repo_url = listing_opt
                                    .and_then(|l| l.repository_url.as_deref())
                                    .and_then(|u| validate_github_https_repo_url(u).ok());
                                let allow_remix = listing_opt.is_some_and(|l| l.allow_remix);
                                let forked_from_json = listing_opt
                                    .and_then(|l| l.forked_from.as_ref())
                                    .map(convert_harness_fork_source)
                                    .and_then(|f| serde_json::to_string(&f).ok());
                                let new_rev_id = format!("rev_{}", Uuid::new_v4().simple());

                                tx.execute(
                                    "INSERT INTO miniapp_repos (
                                        app_id, slug, owner_user_id, default_branch, head_rev_id, repository_url,
                                        allow_remix, forked_from_json, created_at_ms, updated_at_ms
                                     ) VALUES (?1, ?2, ?3, 'main', ?4, ?5, ?6, ?7, ?8, ?8)",
                                    params![
                                        app_id,
                                        slug,
                                        owner_user_id,
                                        &new_rev_id,
                                        repo_url.as_deref(),
                                        i64::from(allow_remix),
                                        forked_from_json.as_deref(),
                                        now_ms,
                                    ],
                                )?;
                                tx.execute(
                                    "INSERT INTO miniapp_revisions (
                                        rev_id, app_id, parent_rev_id, branch, message, author_kind,
                                        tree_json, tree_sha256, file_count, release_version, release_channel, created_at_ms
                                     ) VALUES (?1, ?2, NULL, 'main', ?3, 'system', ?4, ?5, ?6, ?7, ?8, ?9)",
                                    params![
                                        &new_rev_id,
                                        app_id,
                                        format!("Release v{version} ({})", channel.as_str()),
                                        &tree_json,
                                        &tree_sha256,
                                        entries.len() as i64,
                                        version,
                                        rel_channel_opt,
                                        now_ms,
                                    ],
                                )?;
                            }
                        }
                    }
                }

                Ok(())
            })();
            match res {
                Ok(()) => match tx.commit() {
                    Ok(()) => outcome = Ok(()),
                    Err(e) => outcome = Err(FappStoreError::from(e)),
                },
                Err(e) => outcome = Err(e),
            }
            Ok(())
        });
        if let Err(e) = db_res {
            return Err(FappStoreError::Database(e.to_string()));
        }
        outcome
    }
}
