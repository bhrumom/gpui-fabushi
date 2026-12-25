//! Canonical Wire Contracts for Fabushi Cross-Platform MiniApp Repositories,
//! Cloud Content-Addressed Revision Trees, Semantic Versioning, Release Channels,
//! Diff-Aware Preflight, GitHub Sync, Community Remix/Fork, and E2EE Developer Key Sync.
//!
//! All types use `#[serde(rename_all = "camelCase")]` with backward-compatible
//! `#[serde(default)]` annotations on additive/optional fields and align 1:1 with
//! `/api/v1/fabushi/apps/*` across Desktop, Server, CLI, Mobile (UniFFI), Web, and
//! Chrome Extension hosts.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::miniapp_package_contracts::AppForkSourceSpec;
use crate::miniapp_submission_contracts::{PreflightReportDto, UpgradeDiffSummaryDto};

/// Canonical `UserVault` category used for E2EE developer Ed25519 signing keys.
pub const USER_VAULT_CATEGORY_DEVELOPER_KEYS: &str = "developer_keys";

/// Canonical `UserVault` item key used for the primary MiniApp Ed25519 signing key.
pub const USER_VAULT_ITEM_DEVELOPER_SIGNING_KEY_V1: &str = "fabushi_miniapp_ed25519_v1";

/// Canonical schema version for [`DeveloperKeyVaultPayloadDto`].
pub const DEVELOPER_KEY_VAULT_SCHEMA_V1: u32 = 1;

fn default_branch_main() -> String {
    "main".to_string()
}

fn default_developer_key_vault_schema_v1() -> u32 {
    DEVELOPER_KEY_VAULT_SCHEMA_V1
}

// ---------------------------------------------------------------------------
// Core Repository, Versioning & Channel Enums
// ---------------------------------------------------------------------------

/// Release channel pointer for a published MiniApp version (`stable` or `beta`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum MiniAppReleaseChannel {
    #[default]
    Stable,
    Beta,
}

impl MiniAppReleaseChannel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Beta => "beta",
        }
    }
}

impl fmt::Display for MiniAppReleaseChannel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for MiniAppReleaseChannel {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "stable" => Ok(Self::Stable),
            "beta" => Ok(Self::Beta),
            other => Err(format!("invalid MiniApp release channel: {other}")),
        }
    }
}

/// Semantic version bump granularity (`patch`, `minor`, `major`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum SemVerBumpKind {
    #[default]
    Patch,
    Minor,
    Major,
}

impl SemVerBumpKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Patch => "patch",
            Self::Minor => "minor",
            Self::Major => "major",
        }
    }
}

impl fmt::Display for SemVerBumpKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for SemVerBumpKind {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "patch" => Ok(Self::Patch),
            "minor" => Ok(Self::Minor),
            "major" => Ok(Self::Major),
            other => Err(format!("invalid SemVer bump kind: {other}")),
        }
    }
}

/// Origin actor of a MiniApp repository revision (`user`, `bot`, `github`, `system`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum MiniAppRepoAuthorKind {
    #[default]
    User,
    Bot,
    #[serde(alias = "gitHub")]
    Github,
    System,
}

impl MiniAppRepoAuthorKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Bot => "bot",
            Self::Github => "github",
            Self::System => "system",
        }
    }
}

impl fmt::Display for MiniAppRepoAuthorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for MiniAppRepoAuthorKind {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "user" => Ok(Self::User),
            "bot" => Ok(Self::Bot),
            "github" => Ok(Self::Github),
            "system" => Ok(Self::System),
            other => Err(format!("invalid MiniApp repo author kind: {other}")),
        }
    }
}

/// File-level diff operation kind (`added`, `modified`, `removed`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MiniAppFileChangeKind {
    Added,
    Modified,
    Removed,
}

impl MiniAppFileChangeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Modified => "modified",
            Self::Removed => "removed",
        }
    }
}

impl fmt::Display for MiniAppFileChangeKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for MiniAppFileChangeKind {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "added" => Ok(Self::Added),
            "modified" => Ok(Self::Modified),
            "removed" => Ok(Self::Removed),
            other => Err(format!("invalid MiniApp file change kind: {other}")),
        }
    }
}

// ---------------------------------------------------------------------------
// Tree Entries, File Content, Repository & Revision DTOs
// ---------------------------------------------------------------------------

/// Metadata entry for a single file inside a MiniApp revision tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct MiniAppTreeEntryDto {
    pub path: String,
    pub sha256: String,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default)]
    pub mime_type: String,
    #[serde(default)]
    pub is_binary: bool,
}

/// File content payload returned inside a MiniApp revision tree snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct MiniAppFileContentDto {
    pub path: String,
    pub sha256: String,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default)]
    pub is_binary: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base64_content: Option<String>,
}

/// Summary metadata for a cloud-hosted MiniApp repository (`GET /api/v1/fabushi/apps/{app_id}/repo`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MiniAppRepoInfoDto {
    pub app_id: String,
    pub slug: String,
    #[serde(default)]
    pub owner_user_id: i64,
    #[serde(default = "default_branch_main")]
    pub default_branch: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_rev_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_stable_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_beta_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository_url: Option<String>,
    #[serde(default)]
    pub allow_remix: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forked_from: Option<AppForkSourceSpec>,
    #[serde(default)]
    pub revision_count: u64,
    #[serde(default)]
    pub updated_at: String,
}

impl Default for MiniAppRepoInfoDto {
    fn default() -> Self {
        Self {
            app_id: String::new(),
            slug: String::new(),
            owner_user_id: 0,
            default_branch: default_branch_main(),
            head_rev_id: None,
            active_stable_version: None,
            active_beta_version: None,
            repository_url: None,
            allow_remix: false,
            forked_from: None,
            revision_count: 0,
            updated_at: String::new(),
        }
    }
}

/// Single immutable revision node in a MiniApp's revision graph.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MiniAppRevisionDto {
    pub rev_id: String,
    pub app_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_rev_id: Option<String>,
    #[serde(default = "default_branch_main")]
    pub branch: String,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub author_kind: MiniAppRepoAuthorKind,
    pub tree_sha256: String,
    #[serde(default)]
    pub file_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_channel: Option<MiniAppReleaseChannel>,
    pub created_at: String,
}

/// Response body for `GET /api/v1/fabushi/apps/{app_id}/repo/revisions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct MiniAppRevisionsResponse {
    pub app_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_rev_id: Option<String>,
    #[serde(default)]
    pub revisions: Vec<MiniAppRevisionDto>,
}

/// Response body for `GET /api/v1/fabushi/apps/{app_id}/repo/tree`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct MiniAppTreeResponse {
    pub app_id: String,
    pub rev_id: String,
    pub tree_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_json: Option<String>,
    #[serde(default)]
    pub entries: Vec<MiniAppTreeEntryDto>,
    #[serde(default)]
    pub files: Vec<MiniAppFileContentDto>,
}

// ---------------------------------------------------------------------------
// Diff DTOs
// ---------------------------------------------------------------------------

/// Per-file diff entry between two MiniApp revisions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MiniAppFileDiffDto {
    pub path: String,
    pub kind: MiniAppFileChangeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_sha256: Option<String>,
    #[serde(default)]
    pub is_binary: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unified_diff: Option<String>,
    #[serde(default)]
    pub lines_added: u32,
    #[serde(default)]
    pub lines_removed: u32,
}

/// Response body for `GET /api/v1/fabushi/apps/{app_id}/repo/diff`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct MiniAppDiffResponse {
    pub app_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_rev_id: Option<String>,
    pub to_rev_id: String,
    #[serde(default)]
    pub files: Vec<MiniAppFileDiffDto>,
    #[serde(default)]
    pub total_added: u32,
    #[serde(default)]
    pub total_removed: u32,
    #[serde(default)]
    pub added_capabilities: Vec<String>,
    #[serde(default)]
    pub removed_capabilities: Vec<String>,
    #[serde(default)]
    pub added_hosts: Vec<String>,
    #[serde(default)]
    pub requires_permission_approval: bool,
    #[serde(default)]
    pub suggested_release_notes: String,
}

impl MiniAppDiffResponse {
    /// Projects this full revision diff into a compact [`UpgradeDiffSummaryDto`] for submissions.
    pub fn to_upgrade_diff_summary(
        &self,
        previous_version: impl Into<String>,
    ) -> UpgradeDiffSummaryDto {
        let mut changed_files = Vec::new();
        let mut added_files = Vec::new();
        let mut removed_files = Vec::new();
        for f in &self.files {
            match f.kind {
                MiniAppFileChangeKind::Added => added_files.push(f.path.clone()),
                MiniAppFileChangeKind::Modified => changed_files.push(f.path.clone()),
                MiniAppFileChangeKind::Removed => removed_files.push(f.path.clone()),
            }
        }
        UpgradeDiffSummaryDto {
            previous_version: previous_version.into(),
            changed_files,
            added_files,
            removed_files,
            added_capabilities: self.added_capabilities.clone(),
            added_hosts: self.added_hosts.clone(),
            lines_added: self.total_added,
            lines_removed: self.total_removed,
        }
    }
}

// ---------------------------------------------------------------------------
// Commit, Revert, Bump Version, Channels, GitHub Sync, Fork & Preflight DTOs
// ---------------------------------------------------------------------------

/// Single file creation/update mutation inside [`MiniAppCommitRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct MiniAppFileUpsertDto {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base64_content: Option<String>,
}

/// Request body for `POST /api/v1/fabushi/apps/{app_id}/repo/commits`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct MiniAppCommitRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_parent_rev_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub message: String,
    #[serde(default)]
    pub author_kind: MiniAppRepoAuthorKind,
    #[serde(default)]
    pub upserts: Vec<MiniAppFileUpsertDto>,
    #[serde(default)]
    pub deletes: Vec<String>,
}

/// Response body for `POST /api/v1/fabushi/apps/{app_id}/repo/commits` and `.../repo/revert`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MiniAppCommitResponse {
    pub repo: MiniAppRepoInfoDto,
    pub revision: MiniAppRevisionDto,
    pub preview_url: String,
}

/// Request body for `POST /api/v1/fabushi/apps/{app_id}/repo/revert`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct MiniAppRevertRequest {
    pub target_rev_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_parent_rev_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Request body for `POST /api/v1/fabushi/apps/{app_id}/repo/bump-version`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct MiniAppBumpVersionRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_parent_rev_id: Option<String>,
    #[serde(default)]
    pub bump: SemVerBumpKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explicit_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_notes: Option<String>,
}

/// Response body for `POST /api/v1/fabushi/apps/{app_id}/repo/bump-version`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MiniAppBumpVersionResponse {
    pub app_id: String,
    pub previous_version: String,
    pub new_version: String,
    #[serde(default)]
    pub release_notes: String,
    pub revision: MiniAppRevisionDto,
}

/// Request body for `PUT /api/v1/fabushi/apps/{app_id}/channels`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MiniAppChannelUpdateRequest {
    #[serde(default)]
    pub channel: MiniAppReleaseChannel,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Response body for `PUT /api/v1/fabushi/apps/{app_id}/channels`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MiniAppChannelUpdateResponse {
    pub app_id: String,
    pub channel: MiniAppReleaseChannel,
    pub active_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_version: Option<String>,
    #[serde(default)]
    pub message: String,
}

/// Request body for `PUT /api/v1/fabushi/apps/{app_id}/repo/github`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct MiniAppGitHubLinkRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_remix: Option<bool>,
}

/// Request body for `POST /api/v1/fabushi/apps/{app_id}/fork`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct MiniAppForkRequest {
    pub new_slug: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Response body for `POST /api/v1/fabushi/apps/{app_id}/fork`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MiniAppForkResponse {
    pub new_app_id: String,
    pub new_slug: String,
    pub forked_from: AppForkSourceSpec,
    pub repo: MiniAppRepoInfoDto,
    pub head_rev_id: String,
}

/// Response body for `POST /api/v1/fabushi/apps/{app_id}/repo/preflight`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MiniAppRepoPreflightResponse {
    pub app_id: String,
    pub rev_id: String,
    pub preflight_report: PreflightReportDto,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upgrade_diff: Option<MiniAppDiffResponse>,
}

// ---------------------------------------------------------------------------
// E2EE Developer Signing Key Sync Payload (`UserVault`)
// ---------------------------------------------------------------------------

/// Client-side E2EE payload storing a developer's Ed25519 signing key inside `UserVault`.
///
/// The private `signing_key_hex` is redacted in [`fmt::Debug`] and MUST only leave the
/// device inside `UserVault` AEAD ciphertext.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeveloperKeyVaultPayloadDto {
    #[serde(default = "default_developer_key_vault_schema_v1")]
    pub schema_version: u32,
    pub key_id: String,
    pub public_key_hex: String,
    pub signing_key_hex: String,
    pub created_at: String,
}

impl fmt::Debug for DeveloperKeyVaultPayloadDto {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeveloperKeyVaultPayloadDto")
            .field("schema_version", &self.schema_version)
            .field("key_id", &self.key_id)
            .field("public_key_hex", &self.public_key_hex)
            .field("signing_key_hex", &"[REDACTED]")
            .field("created_at", &self.created_at)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::miniapp_package_contracts::AppDistributionKind;
    use serde::de::DeserializeOwned;

    fn assert_roundtrip<T>(value: &T) -> serde_json::Value
    where
        T: Serialize + DeserializeOwned + PartialEq + fmt::Debug,
    {
        let wire = serde_json::to_value(value).expect("serialize wire dto");
        let decoded: T = serde_json::from_value(wire.clone()).expect("deserialize wire dto");
        assert_eq!(&decoded, value);
        wire
    }

    fn sample_revision() -> MiniAppRevisionDto {
        MiniAppRevisionDto {
            rev_id: "rev_01j8z".into(),
            app_id: "com.fabushi.zen-timer".into(),
            parent_rev_id: Some("rev_01j8y".into()),
            branch: "main".into(),
            message: "feat: add bell sound toggle".into(),
            author_kind: MiniAppRepoAuthorKind::Bot,
            tree_sha256: "a".repeat(64),
            file_count: 5,
            release_version: Some("1.2.0".into()),
            release_channel: Some(MiniAppReleaseChannel::Beta),
            created_at: "2026-12-08T03:00:00Z".into(),
        }
    }

    fn sample_repo_info() -> MiniAppRepoInfoDto {
        MiniAppRepoInfoDto {
            app_id: "com.fabushi.zen-timer".into(),
            slug: "zen-timer".into(),
            owner_user_id: 42,
            default_branch: "main".into(),
            head_rev_id: Some("rev_01j8z".into()),
            active_stable_version: Some("1.1.0".into()),
            active_beta_version: Some("1.2.0".into()),
            repository_url: Some("https://github.com/fabushi-labs/zen-timer".into()),
            allow_remix: true,
            forked_from: Some(AppForkSourceSpec {
                app_id: "com.fabushi.base-timer".into(),
                version: "1.0.0".into(),
                author_name: Some("Fabushi Studio".into()),
            }),
            revision_count: 7,
            updated_at: "2026-12-08T03:00:00Z".into(),
        }
    }

    #[test]
    fn repo_enums_roundtrip_and_parse_camel_case() {
        assert_eq!(serde_json::to_string(&MiniAppReleaseChannel::Stable).unwrap(), "\"stable\"");
        assert_eq!(serde_json::to_string(&MiniAppReleaseChannel::Beta).unwrap(), "\"beta\"");
        assert_eq!("BETA".parse::<MiniAppReleaseChannel>().unwrap(), MiniAppReleaseChannel::Beta);

        assert_eq!(serde_json::to_string(&SemVerBumpKind::Patch).unwrap(), "\"patch\"");
        assert_eq!(serde_json::to_string(&SemVerBumpKind::Minor).unwrap(), "\"minor\"");
        assert_eq!(serde_json::to_string(&SemVerBumpKind::Major).unwrap(), "\"major\"");
        assert_eq!("minor".parse::<SemVerBumpKind>().unwrap(), SemVerBumpKind::Minor);

        assert_eq!(serde_json::to_string(&MiniAppRepoAuthorKind::Github).unwrap(), "\"github\"");
        assert_eq!(
            serde_json::from_str::<MiniAppRepoAuthorKind>("\"gitHub\"").unwrap(),
            MiniAppRepoAuthorKind::Github
        );
        assert_eq!("bot".parse::<MiniAppRepoAuthorKind>().unwrap(), MiniAppRepoAuthorKind::Bot);

        assert_eq!(serde_json::to_string(&MiniAppFileChangeKind::Modified).unwrap(), "\"modified\"");
        assert_eq!("removed".parse::<MiniAppFileChangeKind>().unwrap(), MiniAppFileChangeKind::Removed);
    }

    #[test]
    fn repo_tree_revisions_and_diff_dtos_roundtrip_camel_case() {
        let repo = sample_repo_info();
        let rev = sample_revision();

        let repo_wire = assert_roundtrip(&repo);
        assert_eq!(repo_wire["appId"], "com.fabushi.zen-timer");
        assert_eq!(repo_wire["ownerUserId"], 42);
        assert_eq!(repo_wire["activeStableVersion"], "1.1.0");
        assert_eq!(repo_wire["activeBetaVersion"], "1.2.0");
        assert_eq!(repo_wire["allowRemix"], true);
        assert_eq!(repo_wire["forkedFrom"]["appId"], "com.fabushi.base-timer");

        let rev_wire = assert_roundtrip(&MiniAppRevisionsResponse {
            app_id: repo.app_id.clone(),
            head_rev_id: repo.head_rev_id.clone(),
            revisions: vec![rev.clone()],
        });
        assert_eq!(rev_wire["revisions"][0]["parentRevId"], "rev_01j8y");
        assert_eq!(rev_wire["revisions"][0]["authorKind"], "bot");
        assert_eq!(rev_wire["revisions"][0]["releaseChannel"], "beta");

        let tree_wire = assert_roundtrip(&MiniAppTreeResponse {
            app_id: repo.app_id.clone(),
            rev_id: rev.rev_id.clone(),
            tree_sha256: "b".repeat(64),
            manifest_json: Some("{\"id\":\"com.fabushi.zen-timer\"}".into()),
            entries: vec![MiniAppTreeEntryDto {
                path: "web/index.html".into(),
                sha256: "c".repeat(64),
                size_bytes: 512,
                mime_type: "text/html".into(),
                is_binary: false,
            }],
            files: vec![MiniAppFileContentDto {
                path: "web/index.html".into(),
                sha256: "c".repeat(64),
                size_bytes: 512,
                is_binary: false,
                text_content: Some("<h1>Zen</h1>".into()),
                base64_content: None,
            }],
        });
        assert_eq!(tree_wire["entries"][0]["sizeBytes"], 512);
        assert!(tree_wire["files"][0].get("base64Content").is_none());

        let diff = MiniAppDiffResponse {
            app_id: repo.app_id.clone(),
            from_rev_id: Some("rev_01j8y".into()),
            to_rev_id: "rev_01j8z".into(),
            files: vec![
                MiniAppFileDiffDto {
                    path: "web/app.js".into(),
                    kind: MiniAppFileChangeKind::Modified,
                    old_sha256: Some("1".repeat(64)),
                    new_sha256: Some("2".repeat(64)),
                    is_binary: false,
                    unified_diff: Some("@@ -1 +1,2 @@\n-old\n+new\n+bell".into()),
                    lines_added: 2,
                    lines_removed: 1,
                },
                MiniAppFileDiffDto {
                    path: "assets/bell.ogg".into(),
                    kind: MiniAppFileChangeKind::Added,
                    old_sha256: None,
                    new_sha256: Some("3".repeat(64)),
                    is_binary: true,
                    unified_diff: None,
                    lines_added: 0,
                    lines_removed: 0,
                },
            ],
            total_added: 2,
            total_removed: 1,
            added_capabilities: vec!["ui.haptics".into()],
            removed_capabilities: Vec::new(),
            added_hosts: vec!["api.example.com".into()],
            requires_permission_approval: true,
            suggested_release_notes: "Add bell audio toggle and haptic feedback.".into(),
        };
        let diff_wire = assert_roundtrip(&diff);
        assert_eq!(diff_wire["requiresPermissionApproval"], true);
        assert_eq!(diff_wire["files"][1]["isBinary"], true);

        let summary = diff.to_upgrade_diff_summary("1.1.0");
        assert_eq!(summary.previous_version, "1.1.0");
        assert_eq!(summary.changed_files, vec!["web/app.js"]);
        assert_eq!(summary.added_files, vec!["assets/bell.ogg"]);
        assert!(summary.removed_files.is_empty());
        assert_eq!(summary.lines_added, 2);
        assert_eq!(summary.lines_removed, 1);
    }

    #[test]
    fn mutation_channel_fork_preflight_and_vault_dtos_roundtrip() {
        let repo = sample_repo_info();
        let rev = sample_revision();

        let commit_wire = assert_roundtrip(&MiniAppCommitRequest {
            expected_parent_rev_id: Some("rev_01j8y".into()),
            branch: Some("main".into()),
            message: "feat: add bell toggle".into(),
            author_kind: MiniAppRepoAuthorKind::User,
            upserts: vec![MiniAppFileUpsertDto {
                path: "web/app.js".into(),
                text_content: Some("console.log('bell');".into()),
                base64_content: None,
            }],
            deletes: vec!["web/legacy.js".into()],
        });
        assert_eq!(commit_wire["expectedParentRevId"], "rev_01j8y");

        assert_roundtrip(&MiniAppCommitResponse {
            repo: repo.clone(),
            revision: rev.clone(),
            preview_url: "/api/v1/fabushi/apps/com.fabushi.zen-timer/repo/preview.fapp?rev=rev_01j8z"
                .into(),
        });
        assert_roundtrip(&MiniAppRevertRequest {
            target_rev_id: "rev_01j8x".into(),
            expected_parent_rev_id: Some("rev_01j8z".into()),
            message: Some("revert broken CSS".into()),
        });
        let bump_wire = assert_roundtrip(&MiniAppBumpVersionRequest {
            expected_parent_rev_id: Some("rev_01j8z".into()),
            bump: SemVerBumpKind::Minor,
            explicit_version: None,
            release_notes: Some("Add bell sound toggle".into()),
        });
        assert_eq!(bump_wire["bump"], "minor");
        assert!(bump_wire.get("explicitVersion").is_none());

        assert_roundtrip(&MiniAppBumpVersionResponse {
            app_id: repo.app_id.clone(),
            previous_version: "1.1.0".into(),
            new_version: "1.2.0".into(),
            release_notes: "Add bell sound toggle".into(),
            revision: rev.clone(),
        });
        assert_roundtrip(&MiniAppChannelUpdateRequest {
            channel: MiniAppReleaseChannel::Stable,
            version: "1.1.0".into(),
            reason: Some("Instant rollback".into()),
        });
        assert_roundtrip(&MiniAppChannelUpdateResponse {
            app_id: repo.app_id.clone(),
            channel: MiniAppReleaseChannel::Stable,
            active_version: "1.1.0".into(),
            previous_version: Some("1.2.0".into()),
            message: "Rolled back stable channel to 1.1.0".into(),
        });
        assert_roundtrip(&MiniAppGitHubLinkRequest {
            repository_url: Some("https://github.com/fabushi-labs/zen-timer".into()),
            allow_remix: Some(true),
        });
        assert_roundtrip(&MiniAppForkRequest {
            new_slug: "zen-timer-remix".into(),
            new_name: Some("Zen Timer Remix".into()),
            description: Some("Community fork".into()),
        });
        assert_roundtrip(&MiniAppForkResponse {
            new_app_id: "com.community.zen-timer-remix".into(),
            new_slug: "zen-timer-remix".into(),
            forked_from: AppForkSourceSpec {
                app_id: "com.fabushi.zen-timer".into(),
                version: "1.1.0".into(),
                author_name: Some("Fabushi Studio".into()),
            },
            repo: repo.clone(),
            head_rev_id: "rev_01j90".into(),
        });
        let pf_wire = assert_roundtrip(&MiniAppRepoPreflightResponse {
            app_id: repo.app_id.clone(),
            rev_id: rev.rev_id.clone(),
            preflight_report: PreflightReportDto {
                passed: true,
                distribution_kind: AppDistributionKind::FappBundle,
                content_sha256: "d".repeat(64),
                report_hash: "e".repeat(64),
                ..PreflightReportDto::default()
            },
            upgrade_diff: None,
        });
        assert!(pf_wire.get("upgradeDiff").is_none());

        let vault_payload = DeveloperKeyVaultPayloadDto {
            schema_version: DEVELOPER_KEY_VAULT_SCHEMA_V1,
            key_id: "devkey-01".into(),
            public_key_hex: "aa".repeat(32),
            signing_key_hex: "bb".repeat(32),
            created_at: "2026-12-08T03:00:00Z".into(),
        };
        let debug_str = format!("{vault_payload:?}");
        assert!(debug_str.contains("[REDACTED]") && !debug_str.contains(&"bb".repeat(32)));
        let vault_wire = assert_roundtrip(&vault_payload);
        assert_eq!(vault_wire["schemaVersion"], 1);
    }

    #[test]
    fn minimal_legacy_json_deserializes_with_safe_defaults() {
        let minimal_repo: MiniAppRepoInfoDto =
            serde_json::from_str(r#"{"appId":"com.example.app","slug":"app"}"#).unwrap();
        assert_eq!(minimal_repo.default_branch, "main");
        assert!(minimal_repo.head_rev_id.is_none());
        assert!(!minimal_repo.allow_remix);

        let minimal_bump: MiniAppBumpVersionRequest = serde_json::from_str("{}").unwrap();
        assert_eq!(minimal_bump.bump, SemVerBumpKind::Patch);

        let minimal_vault: DeveloperKeyVaultPayloadDto = serde_json::from_str(
            r#"{"keyId":"k1","publicKeyHex":"aa","signingKeyHex":"bb","createdAt":"2026-12-08T00:00:00Z"}"#,
        )
        .unwrap();
        assert_eq!(minimal_vault.schema_version, DEVELOPER_KEY_VAULT_SCHEMA_V1);
    }
}

