//! Multi-Account Manager state (switch/activate, rename, revoke-with-confirmation & fallback)
//! plus Well-Known URL (`/.well-known/opencode`), `magpie://import`, and OpenCode `auth.json`
//! parsing helpers (`OC-F28`).

use fabushi_harness::gateway::{
    ImportedProviderSpec,
    oauth::{normalize_wellknown_origin, parse_legacy_opencode_auth_json},
    parse_magpie_import_link,
};
use gpui_telegram_client::{CredentialSummaryDto, DeleteCredentialResponse};
use serde_json::Value;

/// Pure Multi-Account Manager UI state backing the Accounts tab of `ConnectProviderModal`.
#[derive(Debug, Clone, Default)]
pub struct MultiAccountState {
    pub credentials: Vec<CredentialSummaryDto>,
    pub filter_integration_id: Option<String>,
    pub renaming_credential_id: Option<String>,
    pub rename_draft: String,
    /// Credential awaiting explicit confirmation prior to revoke/delete (always required for
    /// active accounts so removing the active account never happens accidentally).
    pub pending_remove_credential_id: Option<String>,
    pub confirming_remove_is_active: bool,
    pub busy_credential_id: Option<String>,
    pub last_revoke_notice: Option<String>,
}

impl MultiAccountState {
    /// Replaces the cached credential list from live backend state while pruning stale edit/confirm IDs.
    pub fn sync_credentials(&mut self, credentials: Vec<CredentialSummaryDto>) {
        self.credentials = credentials;
        if let Some(ref rid) = self.renaming_credential_id {
            if !self
                .credentials
                .iter()
                .any(|c| c.credential_id == *rid || c.id == *rid)
            {
                self.renaming_credential_id = None;
                self.rename_draft.clear();
            }
        }
        if let Some(ref pid) = self.pending_remove_credential_id {
            if !self
                .credentials
                .iter()
                .any(|c| c.credential_id == *pid || c.id == *pid)
            {
                self.pending_remove_credential_id = None;
                self.confirming_remove_is_active = false;
            }
        }
    }

    /// Returns credentials filtered by optional `integration_id` (matching canonical provider
    /// family aliases like `codex` <-> `openai`/`chatgpt`), sorted with active first then newest.
    pub fn accounts_for_integration(
        &self,
        integration_id: Option<&str>,
    ) -> Vec<&CredentialSummaryDto> {
        let mut items: Vec<&CredentialSummaryDto> = self
            .credentials
            .iter()
            .filter(|c| match integration_id {
                Some(target) if !target.trim().is_empty() => {
                    super::catalog::integration_matches_builtin(&c.integration_id, target)
                }
                _ => true,
            })
            .collect();
        items.sort_by(|a, b| {
            a.integration_id
                .cmp(&b.integration_id)
                .then_with(|| b.active.cmp(&a.active))
                .then_with(|| b.updated_at_ms.cmp(&a.updated_at_ms))
        });
        items
    }

    /// Returns the credential matching `credential_id` (matching either `credential_id` or `id`).
    pub fn find_credential(&self, credential_id: &str) -> Option<&CredentialSummaryDto> {
        self.credentials
            .iter()
            .find(|c| c.credential_id == credential_id || c.id == credential_id)
    }

    /// Enters inline rename mode for `credential_id`.
    pub fn begin_rename(&mut self, credential_id: &str) -> bool {
        let Some((cid, label)) = self
            .find_credential(credential_id)
            .map(|c| (c.credential_id.clone(), c.label.clone()))
        else {
            return false;
        };
        self.pending_remove_credential_id = None;
        self.confirming_remove_is_active = false;
        self.renaming_credential_id = Some(cid);
        self.rename_draft = label;
        true
    }

    /// Exits inline rename mode without saving.
    pub fn cancel_rename(&mut self) {
        self.renaming_credential_id = None;
        self.rename_draft.clear();
    }

    /// Initiates a remove/revoke action.
    ///
    /// Always requires explicit confirmation via [`Self::confirm_remove_account`] (with extra
    /// active-account fallback warning when removing the currently active credential).
    pub fn request_remove_account(&mut self, credential_id: &str) -> bool {
        let Some((cid, is_active)) = self
            .find_credential(credential_id)
            .map(|c| (c.credential_id.clone(), c.active))
        else {
            return false;
        };
        self.renaming_credential_id = None;
        self.rename_draft.clear();
        self.confirming_remove_is_active = is_active;
        self.pending_remove_credential_id = Some(cid);
        true
    }

    /// Cancels an active remove/revoke confirmation prompt.
    pub fn cancel_remove_account(&mut self) {
        self.pending_remove_credential_id = None;
        self.confirming_remove_is_active = false;
    }

    /// Confirms removal of the pending credential and returns its `credential_id` for API execution.
    pub fn confirm_remove_account(&mut self) -> Option<String> {
        self.confirming_remove_is_active = false;
        self.pending_remove_credential_id.take()
    }

    /// Finds the next best fallback account for `integration_id` excluding `excluded_id`
    /// (newest remaining credential by `updated_at_ms`).
    pub fn next_fallback_credential_id(
        &self,
        integration_id: &str,
        excluded_id: &str,
    ) -> Option<String> {
        self.credentials
            .iter()
            .filter(|c| {
                c.integration_id.eq_ignore_ascii_case(integration_id)
                    && c.credential_id != excluded_id
                    && c.id != excluded_id
            })
            .max_by_key(|c| (c.updated_at_ms, c.created_at_ms))
            .map(|c| c.credential_id.clone())
    }

    /// Applies a `POST /api/v1/credentials/{id}/activate` response to local account state.
    pub fn apply_activated(&mut self, updated: CredentialSummaryDto) {
        let target_int = updated.integration_id.clone();
        let target_id = updated.credential_id.clone();
        let mut found = false;
        for cred in &mut self.credentials {
            if cred.integration_id.eq_ignore_ascii_case(&target_int) {
                if cred.credential_id == target_id || cred.id == target_id {
                    *cred = updated.clone();
                    cred.active = true;
                    found = true;
                } else {
                    cred.active = false;
                }
            }
        }
        if !found {
            self.credentials.push(updated);
        }
        self.busy_credential_id = None;
    }

    /// Applies a `PATCH /api/v1/credentials/{id}` rename/update response to local account state.
    pub fn apply_renamed(&mut self, updated: CredentialSummaryDto) {
        let target_id = updated.credential_id.clone();
        if let Some(existing) = self
            .credentials
            .iter_mut()
            .find(|c| c.credential_id == target_id || c.id == target_id)
        {
            *existing = updated;
        } else {
            self.credentials.push(updated);
        }
        self.renaming_credential_id = None;
        self.rename_draft.clear();
        self.busy_credential_id = None;
    }

    /// Applies a `DELETE /api/v1/credentials/{id}` response, promoting either the server's
    /// `fallback_active_credential_id` or the newest remaining account when an active account
    /// was removed. Returns `Some(fallback_id)` when a remaining account became active.
    pub fn apply_delete_result(&mut self, resp: &DeleteCredentialResponse) -> Option<String> {
        self.credentials.retain(|c| {
            c.credential_id != resp.deleted_credential_id && c.id != resp.deleted_credential_id
        });
        self.pending_remove_credential_id = None;
        self.confirming_remove_is_active = false;
        self.busy_credential_id = None;

        let fallback_id = resp
            .fallback_active_credential_id
            .clone()
            .filter(|id| !id.trim().is_empty())
            .or_else(|| {
                if resp.was_active {
                    self.next_fallback_credential_id(
                        &resp.integration_id,
                        &resp.deleted_credential_id,
                    )
                } else {
                    None
                }
            });

        if let Some(ref next_active) = fallback_id {
            for cred in &mut self.credentials {
                if cred
                    .integration_id
                    .eq_ignore_ascii_case(&resp.integration_id)
                {
                    cred.active = cred.credential_id == *next_active || cred.id == *next_active;
                }
            }
        }

        if let Some(ref revoke) = resp.revoke {
            if let Some(ref warn) = revoke.warning {
                self.last_revoke_notice = Some(warn.clone());
            } else if revoke.attempted && revoke.succeeded {
                self.last_revoke_notice = Some(format!(
                    "Revoked remote token for {}",
                    revoke.integration_id
                ));
            }
        }

        fallback_id
    }
}

/// Parsed preview of a user-pasted import string (`magpie://import?...`, OpenCode export JSON,
/// or legacy `auth.json`).
#[derive(Debug, Clone)]
pub enum ImportPayloadPreview {
    MagpieImportLink(ImportedProviderSpec),
    OpenCodeCredentialsJson {
        format_label: &'static str,
        credential_count: usize,
        payload: Value,
    },
}

/// Validates and normalizes an enterprise Well-Known origin (`https://org.example.com` or
/// `https://org.example.com/.well-known/opencode`), strictly rejecting non-HTTP(S) schemes
/// such as `file://`, `javascript:`, or `data:`.
pub fn normalize_wellknown_url_input(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Enter an organization URL (e.g. https://ai.company.com)".to_string());
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("://") && !lower.starts_with("http://") && !lower.starts_with("https://") {
        return Err("Only http:// and https:// organization URLs are allowed".to_string());
    }
    if lower.starts_with("file:") || lower.starts_with("javascript:") || lower.starts_with("data:")
    {
        return Err("Only http:// and https:// organization URLs are allowed".to_string());
    }
    let stripped = trimmed
        .strip_suffix("/.well-known/opencode")
        .or_else(|| trimmed.strip_suffix("/.well-known/fabushi"))
        .unwrap_or(trimmed);
    let normalized = normalize_wellknown_origin(stripped).map_err(|e| e.to_string())?;
    let parsed =
        reqwest::Url::parse(&normalized).map_err(|e| format!("Invalid organization URL: {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err("Only http:// and https:// organization URLs are allowed".to_string());
    }
    Ok(normalized)
}

/// Parses a `magpie://import?...` deep-link, Fabushi credentials export JSON (OpenCode compat),
/// or legacy `auth.json` into a validated [`ImportPayloadPreview`] ready for live backend submission.
pub fn parse_import_input(raw: &str) -> Result<ImportPayloadPreview, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(
            "Paste a magpie://import link or Fabushi credentials JSON (OpenCode auth.json compat)"
                .to_string(),
        );
    }

    if trimmed.starts_with("magpie://import")
        || trimmed.starts_with("magpie:///import")
        || trimmed.starts_with("magpie:import")
        || trimmed.starts_with("https://usemagpie.ai/import")
        || trimmed.starts_with("https://www.usemagpie.ai/import")
        || trimmed.starts_with("http://usemagpie.ai/import")
    {
        let spec = parse_magpie_import_link(trimmed).map_err(|e| e.to_string())?;
        return Ok(ImportPayloadPreview::MagpieImportLink(spec));
    }

    let parsed: Value = serde_json::from_str(trimmed)
        .map_err(|e| format!("Expected magpie://import link or valid JSON: {e}"))?;

    if let Some(arr) = parsed.get("credentials").and_then(Value::as_array) {
        return Ok(ImportPayloadPreview::OpenCodeCredentialsJson {
            format_label: "Fabushi Credentials JSON (OpenCode compat)",
            credential_count: arr.len(),
            payload: parsed,
        });
    }

    let legacy = parse_legacy_opencode_auth_json(trimmed).map_err(|e| e.to_string())?;
    if legacy.is_empty() {
        return Err("No valid credentials found in Fabushi / OpenCode JSON payload".to_string());
    }
    Ok(ImportPayloadPreview::OpenCodeCredentialsJson {
        format_label: "Fabushi 凭据 JSON (兼容 OpenCode 格式)",
        credential_count: legacy.len(),
        payload: parsed,
    })
}
