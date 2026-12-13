//! Tier-0 deterministic zero-LLM watchers and host probe bridge (`ProactiveProbeBackend`).
//!
//! All built-in watchers (`None`, `FilePath`, `HttpEndpoint`, `WorkflowRun`, `ActivityTopic`)
//! consume 0 LLM tokens, enforce SSRF & path-traversal safety, and short-circuit unchanged
//! checks via deterministic SHA-256 fingerprints.

use std::io::SeekFrom;
use std::path::{Component, Path};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use async_trait::async_trait;
use reqwest::Method;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

use crate::activity::BotActivityStore;
use crate::proactive::types::{
    InterventionAction, ProactiveCommitment, ProbeOutcome, Tier0ProbeKind,
};
use crate::security::http_client::SafeHttpClient;
use crate::security::policy::HttpPolicyError;
use crate::storage::FabushiStateDb;
use crate::workflows::{WorkflowRunStatus, WorkflowStateStore};

const MAX_FILE_PROBE_SLICE_BYTES: usize = 32 * 1024;
const MAX_DIR_ENTRIES: usize = 256;
const MAX_HTTP_PROBE_BYTES: usize = 64 * 1024;
const MAX_HTTP_PROBE_REDIRECTS: usize = 3;

/// Host-provided probe bridge for terminal processes, browser tabs, and custom runtime watchers.
/// Unconfigured methods honestly return [`ProbeOutcome::Unavailable`] (never fake success).
#[async_trait]
pub trait ProactiveProbeBackend: Send + Sync {
    async fn probe_terminal_process(&self, _commitment: &ProactiveCommitment) -> ProbeOutcome {
        ProbeOutcome::Unavailable {
            reason: "terminal_process probe backend is not configured on this host".to_string(),
        }
    }

    async fn probe_browser_tab(&self, _commitment: &ProactiveCommitment) -> ProbeOutcome {
        ProbeOutcome::Unavailable {
            reason: "browser_tab probe backend is not configured on this host".to_string(),
        }
    }

    async fn probe_custom_host(&self, _commitment: &ProactiveCommitment) -> ProbeOutcome {
        ProbeOutcome::Unavailable {
            reason: "custom_host probe backend is not configured on this host".to_string(),
        }
    }
}

/// Runs the commitment's deterministic Tier-0 probe at 0 LLM tokens.
pub async fn run_tier0_probe(
    commitment: &ProactiveCommitment,
    state_db: &Arc<FabushiStateDb>,
    backend: Option<&Arc<dyn ProactiveProbeBackend>>,
    now_ms: i64,
) -> ProbeOutcome {
    match commitment.probe.kind {
        Tier0ProbeKind::None => probe_time_only(commitment, now_ms),
        Tier0ProbeKind::FilePath => probe_file_path(commitment).await,
        Tier0ProbeKind::HttpEndpoint => probe_http_endpoint(commitment).await,
        Tier0ProbeKind::WorkflowRun => probe_workflow_run(commitment, state_db),
        Tier0ProbeKind::ActivityTopic => probe_activity_topic(commitment, state_db),
        Tier0ProbeKind::TerminalProcess => match backend {
            Some(b) => b.probe_terminal_process(commitment).await,
            None => ProbeOutcome::Unavailable {
                reason: "terminal_process probe backend is not configured".to_string(),
            },
        },
        Tier0ProbeKind::BrowserTab => match backend {
            Some(b) => b.probe_browser_tab(commitment).await,
            None => ProbeOutcome::Unavailable {
                reason: "browser_tab probe backend is not configured".to_string(),
            },
        },
        Tier0ProbeKind::CustomHost => match backend {
            Some(b) => b.probe_custom_host(commitment).await,
            None => ProbeOutcome::Unavailable {
                reason: "custom_host probe backend is not configured".to_string(),
            },
        },
    }
}

fn probe_time_only(commitment: &ProactiveCommitment, now_ms: i64) -> ProbeOutcome {
    let fingerprint = format!("due:{}:{}", commitment.id, commitment.next_check_at_ms);
    if now_ms < commitment.next_check_at_ms {
        return ProbeOutcome::NoChange {
            fingerprint,
            detail: Some("commitment not due yet".to_string()),
        };
    }
    if commitment.last_seen_fingerprint.as_deref() == Some(fingerprint.as_str()) {
        return ProbeOutcome::NoChange {
            fingerprint,
            detail: Some("due checkpoint already evaluated".to_string()),
        };
    }
    ProbeOutcome::MaterialDelta {
        fingerprint,
        summary: commitment.goal.clone(),
        urgency_hint: commitment.priority.clamp(1, 5),
        evidence: vec![format!("due_at_ms={}", commitment.next_check_at_ms)],
    }
}

async fn probe_file_path(commitment: &ProactiveCommitment) -> ProbeOutcome {
    let raw_target = commitment.probe.target.trim();
    if raw_target.is_empty() || raw_target.contains('\0') {
        return ProbeOutcome::Unavailable {
            reason: "file_path probe target is empty or contains NUL bytes".to_string(),
        };
    }
    let path = Path::new(raw_target);
    if path
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return ProbeOutcome::Unavailable {
            reason: "file_path probe rejected path traversal (`..`)".to_string(),
        };
    }

    let meta = match tokio::fs::metadata(path).await {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let fp = sha256_hex(format!("missing:{raw_target}").as_bytes());
            if commitment.last_seen_fingerprint.as_deref() == Some(fp.as_str()) {
                return ProbeOutcome::NoChange {
                    fingerprint: fp,
                    detail: Some("target path still absent".to_string()),
                };
            }
            return ProbeOutcome::MaterialDelta {
                fingerprint: fp,
                summary: format!("Tracked path `{raw_target}` is currently absent"),
                urgency_hint: commitment.priority.clamp(1, 4),
                evidence: vec![format!("path={raw_target}"), "state=missing".to_string()],
            };
        }
        Err(err) => {
            return ProbeOutcome::TransientError {
                reason: format!("failed inspecting `{raw_target}`: {err}"),
            };
        }
    };

    if meta.is_dir() {
        return probe_directory(commitment, path, raw_target).await;
    }

    let len = meta.len();
    let mtime_ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis())
        .unwrap_or(0);

    let mut file = match tokio::fs::File::open(path).await {
        Ok(f) => f,
        Err(err) => {
            return ProbeOutcome::TransientError {
                reason: format!("failed opening `{raw_target}`: {err}"),
            };
        }
    };
    let mut prefix = vec![0u8; (len as usize).min(MAX_FILE_PROBE_SLICE_BYTES)];
    let prefix_read = match file.read(&mut prefix).await {
        Ok(n) => n,
        Err(err) => {
            return ProbeOutcome::TransientError {
                reason: format!("failed reading `{raw_target}`: {err}"),
            };
        }
    };
    prefix.truncate(prefix_read);

    let mut tail = Vec::new();
    if len > (MAX_FILE_PROBE_SLICE_BYTES as u64) * 2 {
        let seek_pos = len.saturating_sub(MAX_FILE_PROBE_SLICE_BYTES as u64);
        if file.seek(SeekFrom::Start(seek_pos)).await.is_ok() {
            let mut buf = vec![0u8; MAX_FILE_PROBE_SLICE_BYTES];
            if let Ok(n) = file.read(&mut buf).await {
                buf.truncate(n);
                tail = buf;
            }
        }
    }

    let mut hasher = Sha256::new();
    hasher.update(len.to_le_bytes());
    hasher.update(mtime_ms.to_le_bytes());
    hasher.update(&prefix);
    hasher.update(&tail);
    let fp = hex::encode(hasher.finalize());

    if let Some(pattern) = commitment
        .probe
        .expected_pattern
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let prefix_text = String::from_utf8_lossy(&prefix);
        let tail_text = String::from_utf8_lossy(&tail);
        if prefix_text.contains(pattern) || tail_text.contains(pattern) {
            return ProbeOutcome::Completed {
                fingerprint: fp,
                summary: format!(
                    "Matched expected marker `{pattern}` in `{raw_target}` ({len} bytes)"
                ),
                artifact_paths: vec![raw_target.to_string()],
            };
        }
    }

    if commitment.last_seen_fingerprint.as_deref() == Some(fp.as_str()) {
        return ProbeOutcome::NoChange {
            fingerprint: fp,
            detail: Some(format!("file unchanged ({len} bytes)")),
        };
    }

    ProbeOutcome::MaterialDelta {
        fingerprint: fp,
        summary: format!("Detected update in `{raw_target}` ({len} bytes)"),
        urgency_hint: commitment.priority.clamp(1, 5),
        evidence: vec![format!("path={raw_target}"), format!("bytes={len}")],
    }
}

async fn probe_directory(
    commitment: &ProactiveCommitment,
    path: &Path,
    raw_target: &str,
) -> ProbeOutcome {
    let mut rd = match tokio::fs::read_dir(path).await {
        Ok(r) => r,
        Err(err) => {
            return ProbeOutcome::TransientError {
                reason: format!("failed reading directory `{raw_target}`: {err}"),
            };
        }
    };
    let mut entries = Vec::new();
    while entries.len() < MAX_DIR_ENTRIES {
        match rd.next_entry().await {
            Ok(Some(entry)) => {
                let name = entry.file_name().to_string_lossy().to_string();
                let size = entry.metadata().await.map(|m| m.len()).unwrap_or(0);
                entries.push((name, size));
            }
            Ok(None) => break,
            Err(err) => {
                return ProbeOutcome::TransientError {
                    reason: format!("directory entry error in `{raw_target}`: {err}"),
                };
            }
        }
    }
    entries.sort();
    let mut hasher = Sha256::new();
    for (name, size) in &entries {
        hasher.update(name.as_bytes());
        hasher.update(b":");
        hasher.update(size.to_le_bytes());
        hasher.update(b"\n");
    }
    let fp = hex::encode(hasher.finalize());

    if let Some(pattern) = commitment
        .probe
        .expected_pattern
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some((matched, _)) = entries.iter().find(|(n, _)| n.contains(pattern)) {
            let artifact = path.join(matched).to_string_lossy().to_string();
            return ProbeOutcome::Completed {
                fingerprint: fp,
                summary: format!("Found expected artifact `{matched}` in `{raw_target}`"),
                artifact_paths: vec![artifact],
            };
        }
    }

    if commitment.last_seen_fingerprint.as_deref() == Some(fp.as_str()) {
        return ProbeOutcome::NoChange {
            fingerprint: fp,
            detail: Some(format!("directory unchanged ({} entries)", entries.len())),
        };
    }
    ProbeOutcome::MaterialDelta {
        fingerprint: fp,
        summary: format!(
            "Directory `{raw_target}` changed ({} entries observed)",
            entries.len()
        ),
        urgency_hint: commitment.priority.clamp(1, 5),
        evidence: vec![
            format!("dir={raw_target}"),
            format!("entries={}", entries.len()),
        ],
    }
}

async fn probe_http_endpoint(commitment: &ProactiveCommitment) -> ProbeOutcome {
    let url = commitment.probe.target.trim();
    if url.is_empty() {
        return ProbeOutcome::Unavailable {
            reason: "http_endpoint probe target URL is empty".to_string(),
        };
    }
    let client = match SafeHttpClient::default_pooled() {
        Ok(c) => c,
        Err(err) => {
            return ProbeOutcome::Unavailable {
                reason: format!("SSRF-safe HTTP client unavailable: {err}"),
            };
        }
    };
    let resp = match client
        .send_with_redirects(
            Method::GET,
            url,
            None,
            None,
            MAX_HTTP_PROBE_REDIRECTS,
            MAX_HTTP_PROBE_BYTES,
        )
        .await
    {
        Ok(r) => r,
        Err(err @ (HttpPolicyError::UrlNotPublic { .. }
            | HttpPolicyError::InvalidUrl { .. }
            | HttpPolicyError::MissingHostOrPort { .. }
            | HttpPolicyError::NonPublicResolvedIp { .. })) => {
            return ProbeOutcome::Unavailable {
                reason: format!("HTTP probe blocked by SSRF policy: {err}"),
            };
        }
        Err(err) => {
            return ProbeOutcome::TransientError {
                reason: format!("HTTP probe request error: {err}"),
            };
        }
    };

    let status_u16 = resp.status.as_u16();
    let etag = resp
        .headers
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .or_else(|| {
            resp.headers
                .get("last-modified")
                .and_then(|v| v.to_str().ok())
        })
        .unwrap_or("")
        .to_string();

    if status_u16 == 401 || status_u16 == 403 {
        let fp = sha256_hex(format!("auth:{status_u16}:{url}").as_bytes());
        return ProbeOutcome::NeedsUserIntervention {
            fingerprint: fp,
            last_verified_state: format!(
                "Endpoint `{}` returned HTTP {status_u16} (authentication required)",
                resp.final_url
            ),
            reason: format!(
                "HTTP {status_u16} authorization failure while monitoring `{}` — paused without blind retry",
                commitment.title
            ),
            recommendation:
                "Re-authenticate or refresh credentials for this endpoint before resuming monitoring."
                    .to_string(),
            actions: InterventionAction::default_reauth_actions(&commitment.id),
        };
    }

    if status_u16 >= 500 {
        return ProbeOutcome::TransientError {
            reason: format!("HTTP {status_u16} server error from `{}`", resp.final_url),
        };
    }

    let mut hasher = Sha256::new();
    hasher.update(status_u16.to_le_bytes());
    hasher.update(etag.as_bytes());
    hasher.update(&resp.body);
    let fp = hex::encode(hasher.finalize());

    if let Some(pattern) = commitment
        .probe
        .expected_pattern
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let body_text = String::from_utf8_lossy(&resp.body);
        if body_text.contains(pattern) {
            return ProbeOutcome::Completed {
                fingerprint: fp,
                summary: format!(
                    "HTTP {status_u16} matched expected pattern `{pattern}` at `{}`",
                    resp.final_url
                ),
                artifact_paths: vec![resp.final_url.to_string()],
            };
        }
    }

    if commitment.last_seen_fingerprint.as_deref() == Some(fp.as_str()) {
        return ProbeOutcome::NoChange {
            fingerprint: fp,
            detail: Some(format!("HTTP {status_u16} unchanged")),
        };
    }

    let mut evidence = vec![
        format!("url={}", resp.final_url),
        format!("status={status_u16}"),
    ];
    if !etag.is_empty() {
        evidence.push(format!("etag={etag}"));
    }
    ProbeOutcome::MaterialDelta {
        fingerprint: fp,
        summary: format!(
            "Observed HTTP {status_u16} content change at `{}` ({} bytes)",
            resp.final_url,
            resp.body.len()
        ),
        urgency_hint: commitment.priority.clamp(1, 5),
        evidence,
    }
}

fn probe_workflow_run(
    commitment: &ProactiveCommitment,
    state_db: &Arc<FabushiStateDb>,
) -> ProbeOutcome {
    let target = commitment.probe.target.trim();
    if target.is_empty() {
        return ProbeOutcome::Unavailable {
            reason: "workflow_run probe target run_id/workflow_id is empty".to_string(),
        };
    }
    let wf_store = WorkflowStateStore::new(Arc::clone(state_db));
    let run_opt = match wf_store.load_run(target) {
        Ok(Some(run)) => Some(run),
        Ok(None) => match wf_store.list_runs(Some(target), 1) {
            Ok(mut runs) => runs.pop(),
            Err(err) => {
                return ProbeOutcome::TransientError {
                    reason: format!("workflow_runs lookup failed: {err}"),
                };
            }
        },
        Err(err) => {
            return ProbeOutcome::TransientError {
                reason: format!("workflow_run load failed: {err}"),
            };
        }
    };

    let Some(run) = run_opt else {
        return ProbeOutcome::Unavailable {
            reason: format!("workflow run `{target}` not found in SQLite"),
        };
    };

    let fp = format!(
        "wf:{}:{}:{}:{}",
        run.run_id,
        run.status.as_str(),
        run.next_node_index,
        run.updated_at_ms
    );

    match run.status {
        WorkflowRunStatus::Completed => ProbeOutcome::Completed {
            fingerprint: fp,
            summary: format!(
                "Workflow `{}` run `{}` completed ({} steps)",
                run.workflow_id,
                run.run_id,
                run.traces.len()
            ),
            artifact_paths: Vec::new(),
        },
        WorkflowRunStatus::PausedForApproval | WorkflowRunStatus::PausedForTakeover => {
            let reason = run
                .pending_approval_reason
                .clone()
                .or_else(|| run.pending_takeover.as_ref().map(|t| t.reason.clone()))
                .unwrap_or_else(|| {
                    format!(
                        "Workflow `{}` paused at `{}` awaiting human confirmation",
                        run.workflow_id,
                        run.status.as_str()
                    )
                });
            ProbeOutcome::NeedsUserIntervention {
                fingerprint: fp,
                last_verified_state: format!(
                    "Workflow `{}` run `{}` paused at node {} ({})",
                    run.workflow_id,
                    run.run_id,
                    run.next_node_index,
                    run.status.as_str()
                ),
                reason,
                recommendation:
                    "Review the paused checkpoint and approve or complete login takeover to resume."
                        .to_string(),
                actions: InterventionAction::default_reauth_actions(&commitment.id),
            }
        }
        WorkflowRunStatus::Failed
        | WorkflowRunStatus::InterruptedRecovered
        | WorkflowRunStatus::Cancelled => {
            if commitment.last_seen_fingerprint.as_deref() == Some(fp.as_str()) {
                return ProbeOutcome::NoChange {
                    fingerprint: fp,
                    detail: Some("workflow terminal failure already observed".to_string()),
                };
            }
            let err_text = run
                .last_error
                .unwrap_or_else(|| format!("status={}", run.status.as_str()));
            ProbeOutcome::MaterialDelta {
                fingerprint: fp,
                summary: format!(
                    "Workflow `{}` run `{}` ended with {}: {err_text}",
                    run.workflow_id,
                    run.run_id,
                    run.status.as_str()
                ),
                urgency_hint: 4,
                evidence: vec![
                    format!("workflow_id={}", run.workflow_id),
                    format!("run_id={}", run.run_id),
                    format!("status={}", run.status.as_str()),
                ],
            }
        }
        WorkflowRunStatus::Running
        | WorkflowRunStatus::PausedForSleep
        | WorkflowRunStatus::PausedForEvent
        | WorkflowRunStatus::Skipped => {
            if commitment.last_seen_fingerprint.as_deref() == Some(fp.as_str()) {
                return ProbeOutcome::NoChange {
                    fingerprint: fp,
                    detail: Some(format!("workflow still {}", run.status.as_str())),
                };
            }
            ProbeOutcome::NoChange {
                fingerprint: fp,
                detail: Some(format!(
                    "workflow `{}` in steady state `{}` (node {})",
                    run.workflow_id,
                    run.status.as_str(),
                    run.next_node_index
                )),
            }
        }
    }
}

fn probe_activity_topic(
    commitment: &ProactiveCommitment,
    state_db: &Arc<FabushiStateDb>,
) -> ProbeOutcome {
    let target = commitment.probe.target.trim();
    let store = BotActivityStore::new(Arc::clone(state_db));
    let events = match store.list_for_bot(&commitment.bot_id, 25) {
        Ok(list) => list,
        Err(err) => {
            return ProbeOutcome::TransientError {
                reason: format!("bot activity lookup failed: {err}"),
            };
        }
    };
    let latest = events.into_iter().find(|ev| {
        target.is_empty()
            || target == "*"
            || ev.topic_id.as_deref() == Some(target)
            || ev.source_ref.as_deref() == Some(target)
            || ev.title.contains(target)
    });

    let Some(ev) = latest else {
        let fp = sha256_hex(format!("activity:empty:{}:{target}", commitment.bot_id).as_bytes());
        return ProbeOutcome::NoChange {
            fingerprint: fp,
            detail: Some("no matching bot activity events yet".to_string()),
        };
    };

    let fp = sha256_hex(
        format!(
            "activity:{}:{}:{}:{}",
            ev.event_id,
            ev.status.as_str(),
            ev.created_at_ms,
            ev.title
        )
        .as_bytes(),
    );
    if commitment.last_seen_fingerprint.as_deref() == Some(fp.as_str()) {
        return ProbeOutcome::NoChange {
            fingerprint: fp,
            detail: Some("latest activity event unchanged".to_string()),
        };
    }
    ProbeOutcome::MaterialDelta {
        fingerprint: fp,
        summary: format!("{} ({})", ev.title, ev.status.as_str()),
        urgency_hint: commitment.priority.clamp(1, 5),
        evidence: vec![
            format!("event_id={}", ev.event_id),
            format!("status={}", ev.status.as_str()),
        ],
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}
